//! `CanvasRenderingContext2D` natives (canvas.js) over the rasterizer in
//! `render/canvas.rs`. Each context, `Path2D`, `CanvasGradient` and
//! `CanvasPattern` owns a native backing: a small VM object of a private class
//! whose reserved slot holds the Rust value and whose finalizer frees it, so
//! the bitmap lives exactly as long as the script object that refers to it.
//! The natives trust their callers (only canvas.js holds them) for argument
//! kinds, but every backing is checked to be of the private class.
//! Reference: https://html.spec.whatwg.org/multipage/canvas.html
use super::{new_string, read_string, throw};
use crate::dom::NodeId;
use crate::render::canvas::{
    self as raster, Align, Baseline, Context2d, Gradient, GradientKind, Path, Pattern, Style,
};
use mozjs::{
    context::{JSContext, RawJSContext},
    glue,
    jsapi::{self, CallArgs, GCContext, HandleValueArray, JSClass, JSClassOps, JSObject, Value},
    jsval::{
        BooleanValue, DoubleValue, JSVal, NullValue, ObjectValue, PrivateValue, StringValue,
        UndefinedValue,
    },
    rust::wrappers2::{JS_NewObject, NewArrayObject},
};
use resvg::tiny_skia as sk;
use std::{cell::RefCell, collections::HashMap, ptr::NonNull, rc::Rc, sync::Arc};

/// WebGL contexts' natives (webgl.js).
pub(super) mod webgl;

/// A context and the canvas element whose bitmap it draws (for paint).
pub(in crate::script) struct ContextEntry {
    ctx: Context2d,
    node: Option<NodeId>,
    /// Bitmap bytes reported to the GC for the backing object
    /// (`AddAssociatedMemory`), so big canvases make collection sooner.
    reported: usize,
}

/// Bitmap bytes of all canvas contexts that are still alive (not finalized).
static BITMAP_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Bitmap bytes held by live canvas contexts.
pub(crate) fn bitmap_bytes_live() -> usize {
    BITMAP_BYTES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Bitmap bytes of a canvas of this size (0 when it is too big to have one).
fn bitmap_bytes(width: u32, height: u32) -> usize {
    (u64::from(width) * u64::from(height) * 4).min(1 << 30) as usize
}

/// Moves the GC's account of `object`'s canvas bitmap from `old` to `new`
/// bytes.
unsafe fn report_bitmap(object: *mut JSObject, old: usize, new: usize) {
    use jsapi::JS::MemoryUse::DOMBinding;
    use std::sync::atomic::Ordering::Relaxed;
    BITMAP_BYTES.fetch_sub(old, Relaxed);
    BITMAP_BYTES.fetch_add(new, Relaxed);
    unsafe {
        if old > 0 {
            jsapi::JS::RemoveAssociatedMemory(object, old, DOMBinding);
        }
        if new > 0 {
            jsapi::JS::AddAssociatedMemory(object, new, DOMBinding);
        }
    }
}

impl Drop for ContextEntry {
    fn drop(&mut self) {
        if let Some(node) = self.node {
            raster::detach(node, &self.ctx.surface);
        }
    }
}

enum Backing {
    Context(RefCell<ContextEntry>),
    Path(RefCell<Path>),
    Gradient(Rc<RefCell<Gradient>>),
    Pattern(Rc<Pattern>),
}

unsafe extern "C" fn finalize(_gcx: *mut GCContext, object: *mut JSObject) {
    unsafe {
        let mut slot = UndefinedValue();
        glue::JS_GetReservedSlot(object, 0, &mut slot);
        if !slot.is_undefined() {
            let backing = Box::from_raw(slot.to_private() as *mut Backing);
            if let Backing::Context(entry) = &*backing {
                report_bitmap(object, entry.borrow().reported, 0);
            }
            drop(backing);
        }
    }
}

static OPS: JSClassOps = JSClassOps {
    addProperty: None,
    delProperty: None,
    enumerate: None,
    newEnumerate: None,
    resolve: None,
    mayResolve: None,
    finalize: Some(finalize),
    call: None,
    construct: None,
    trace: None,
};

static CLASS: JSClass = JSClass {
    name: c"AeroCanvasBacking".as_ptr(),
    flags: jsapi::JSCLASS_FOREGROUND_FINALIZE | (1 << jsapi::JSCLASS_RESERVED_SLOTS_SHIFT),
    cOps: &OPS as *const JSClassOps,
    spec: std::ptr::null(),
    ext: std::ptr::null(),
    oOps: std::ptr::null(),
};

/// The arguments of one native call.
struct Args {
    raw: *mut RawJSContext,
    call: CallArgs,
}

impl Args {
    fn len(&self) -> u32 {
        self.call.argc_
    }
    fn value(&self, i: u32) -> JSVal {
        if i < self.len() {
            self.call.get(i).get()
        } else {
            UndefinedValue()
        }
    }
    /// A number argument (canvas.js converts first); NaN otherwise.
    fn num(&self, i: u32) -> f64 {
        let value = self.value(i);
        if value.is_number() {
            value.to_number()
        } else {
            f64::NAN
        }
    }
    fn f(&self, i: u32) -> f32 {
        self.num(i) as f32
    }
    fn nums<const N: usize>(&self, from: u32) -> [f32; N] {
        std::array::from_fn(|i| self.f(from + i as u32))
    }
    fn flag(&self, i: u32) -> bool {
        let value = self.value(i);
        value.is_boolean() && value.to_boolean()
    }
    fn string(&self, cx: &JSContext, i: u32) -> anyhow::Result<String> {
        let value = self.value(i);
        anyhow::ensure!(value.is_string(), "expected string argument");
        unsafe { read_string(cx, value.to_string()) }
    }
    /// The backing in argument `i`, if it is one.
    fn backing<'a>(&self, i: u32) -> Option<&'a Backing> {
        let value = self.value(i);
        if !value.is_object() {
            return None;
        }
        let object = value.to_object();
        // SAFETY: The object is rooted by the call frame; the backing it
        // holds lives until its finalizer, which cannot run during the call.
        unsafe {
            let handle = jsapi::JS::Handle::from_marked_location(&object);
            if !jsapi::JS_InstanceOf(self.raw, handle, &CLASS, std::ptr::null_mut()) {
                return None;
            }
            let mut slot = UndefinedValue();
            glue::JS_GetReservedSlot(object, 0, &mut slot);
            (!slot.is_undefined()).then(|| &*(slot.to_private() as *const Backing))
        }
    }
    fn context(&self, i: u32) -> anyhow::Result<std::cell::RefMut<'_, ContextEntry>> {
        match self.backing(i) {
            Some(Backing::Context(entry)) => entry
                .try_borrow_mut()
                .map_err(|_| anyhow::anyhow!("canvas context in use")),
            _ => anyhow::bail!("expected a canvas context"),
        }
    }
    fn path(&self, i: u32) -> Option<&RefCell<Path>> {
        match self.backing(i) {
            Some(Backing::Path(path)) => Some(path),
            _ => None,
        }
    }
}

unsafe fn new_backing(cx: &mut JSContext, backing: Backing) -> anyhow::Result<JSVal> {
    unsafe {
        let object = JS_NewObject(cx, &CLASS);
        anyhow::ensure!(!object.is_null(), "out of memory");
        let pointer = Box::into_raw(Box::new(backing));
        jsapi::JS_SetReservedSlot(object, 0, &PrivateValue(pointer as *const _));
        Ok(ObjectValue(object))
    }
}

unsafe fn string_value(cx: &mut JSContext, text: &str) -> anyhow::Result<JSVal> {
    unsafe {
        let string = new_string(cx, text);
        anyhow::ensure!(!string.is_null(), "out of memory");
        Ok(StringValue(&*string))
    }
}

unsafe fn number_array(cx: &mut JSContext, values: &[f32]) -> anyhow::Result<JSVal> {
    let values: Vec<Value> = values.iter().map(|v| DoubleValue(f64::from(*v))).collect();
    let contents = HandleValueArray {
        length_: values.len(),
        elements_: values.as_ptr(),
    };
    // Doubles are not GC things, so the vector needs no root.
    unsafe {
        let array = NewArrayObject(cx, &contents);
        anyhow::ensure!(!array.is_null(), "out of memory");
        Ok(ObjectValue(array))
    }
}

/// Runs a native body; errors become TypeErrors (or named DOMExceptions).
unsafe fn run(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    body: impl FnOnce(&mut JSContext, &Args) -> anyhow::Result<JSVal>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(pointer) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(pointer);
        let args = Args {
            raw,
            call: CallArgs::from_vp(vp, argc),
        };
        match body(&mut cx, &args) {
            Ok(value) => {
                args.call.rval().set(value);
                true
            }
            Err(error) => throw(&mut cx, &error, false),
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

macro_rules! canvas_native {
    ($name:ident, |$cx:ident, $args:ident| $body:expr) => {
        pub(super) unsafe extern "C" fn $name(
            raw: *mut RawJSContext,
            argc: u32,
            vp: *mut Value,
        ) -> bool {
            #[allow(unused_variables)]
            unsafe {
                run(raw, argc, vp, |$cx, $args| $body)
            }
        }
    };
}

fn size(args: &Args, i: u32) -> u32 {
    let v = args.num(i);
    if v.is_finite() && v > 0. {
        v.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// The finite numbers of `values`, or None when one is not finite (the
/// operation is then a no-op, as for every canvas method taking doubles).
fn finite<const N: usize>(values: [f32; N]) -> Option<[f32; N]> {
    values.iter().all(|v| v.is_finite()).then_some(values)
}

// `canvasNew(canvas, width, height)`: a context drawing a width x height
// bitmap; `canvas` (a node handle) paints it, unless it is null.
canvas_native!(canvas_new, |cx, args| {
    let (width, height) = (size(args, 1), size(args, 2));
    let node = {
        let value = args.value(0);
        if value.is_int32() {
            let handle = u32::try_from(value.to_int32()).unwrap_or(u32::MAX);
            super::super::host::with_agent(|agent| agent.node(handle)).ok()
        } else {
            None
        }
    };
    let ctx = Context2d::new(width, height);
    if let Some(node) = node {
        raster::attach(node, &ctx.surface);
    }
    let reported = bitmap_bytes(width, height);
    let value = new_backing(
        cx,
        Backing::Context(RefCell::new(ContextEntry {
            ctx,
            node,
            reported,
        })),
    )?;
    report_bitmap(value.to_object(), 0, reported);
    Ok(value)
});

// `canvasReset(ctx, width, height)`: a new transparent bitmap of that size and
// the initial drawing state.
canvas_native!(canvas_reset, |cx, args| {
    let (width, height) = (size(args, 1), size(args, 2));
    let mut entry = args.context(0)?;
    entry.ctx.reset(width, height);
    let reported = bitmap_bytes(width, height);
    if reported != entry.reported {
        report_bitmap(args.value(0).to_object(), entry.reported, reported);
        entry.reported = reported;
    }
    Ok(UndefinedValue())
});

canvas_native!(canvas_save, |cx, args| {
    args.context(0)?.ctx.save();
    Ok(UndefinedValue())
});

canvas_native!(canvas_restore, |cx, args| {
    args.context(0)?.ctx.restore();
    Ok(UndefinedValue())
});

// `canvasSetTransform(ctx, a, b, c, d, e, f)` (finite, checked by the caller).
canvas_native!(canvas_set_transform, |cx, args| {
    if let Some(m) = finite(args.nums::<6>(1)) {
        args.context(0)?.ctx.set_transform(m);
    }
    Ok(UndefinedValue())
});

// `canvasSetNumber(ctx, code, value)`: a numeric or enumerated state member
// (validated by the caller).
canvas_native!(canvas_set_number, |cx, args| {
    let mut entry = args.context(0)?;
    let state = &mut entry.ctx.state;
    let value = args.f(2);
    let code = args.num(1) as i32;
    match code {
        0 => state.line_width = value,
        1 => state.miter = value,
        2 => state.alpha = value.clamp(0., 1.),
        3 => state.dash_offset = value,
        4 => state.smoothing = value != 0.,
        5 => {
            state.cap = match value as i32 {
                1 => sk::LineCap::Round,
                2 => sk::LineCap::Square,
                _ => sk::LineCap::Butt,
            }
        }
        6 => {
            state.join = match value as i32 {
                1 => sk::LineJoin::Round,
                2 => sk::LineJoin::Bevel,
                _ => sk::LineJoin::Miter,
            }
        }
        7 => {
            state.align = match value as i32 {
                1 => Align::End,
                2 => Align::Left,
                3 => Align::Right,
                4 => Align::Center,
                _ => Align::Start,
            }
        }
        8 => {
            state.baseline = match value as i32 {
                0 => Baseline::Top,
                1 => Baseline::Hanging,
                2 => Baseline::Middle,
                4 => Baseline::Ideographic,
                5 => Baseline::Bottom,
                _ => Baseline::Alphabetic,
            }
        }
        9 => state.rtl = value != 0.,
        _ => anyhow::bail!("unknown canvas state member"),
    }
    Ok(UndefinedValue())
});

// `canvasSetDash(ctx, ...segments)`: the line dash list (even length, every
// value finite and non-negative; checked by the caller).
canvas_native!(canvas_set_dash, |cx, args| {
    let dash: Vec<f32> = (1..args.len()).map(|i| args.f(i)).collect();
    let mut entry = args.context(0)?;
    // An all-zero dash pattern draws as a solid line.
    entry.ctx.state.dash = if dash.iter().all(|v| *v == 0.) {
        Vec::new()
    } else {
        dash
    };
    Ok(UndefinedValue())
});

// `canvasSetFont(ctx, value, parentSize)`: the serialized font, or null when
// `value` is not a CSS font value. Relative sizes resolve against
// `parentSize` (NaN for the default 10px).
canvas_native!(canvas_set_font, |cx, args| {
    let text = args.string(cx, 1)?;
    let Some((font, serialized)) = raster::parse_font(&text, args.f(2)) else {
        return Ok(NullValue());
    };
    args.context(0)?.ctx.state.font = font;
    string_value(cx, &serialized)
});

// `canvasSetComposite(ctx, value)`: false for an unknown operator.
canvas_native!(canvas_set_composite, |cx, args| {
    let text = args.string(cx, 1)?;
    let Some(mode) = raster::blend_mode(&text) else {
        return Ok(BooleanValue(false));
    };
    args.context(0)?.ctx.state.blend = mode;
    Ok(BooleanValue(true))
});

// `canvasParseColor(text)`: the serialized color, or null if `text` is not
// a CSS color.
canvas_native!(canvas_parse_color, |cx, args| {
    let text = args.string(cx, 0)?;
    match raster::parse_color(&text) {
        Some(color) => string_value(cx, &raster::serialize_color(color)),
        None => Ok(NullValue()),
    }
});

// `canvasSetStyle(ctx, stroke, value)`: the fill (or stroke) style, from a
// color string or a gradient or pattern backing. False when it is neither.
canvas_native!(canvas_set_style, |cx, args| {
    let style = match args.backing(2) {
        Some(Backing::Gradient(gradient)) => Style::Gradient(gradient.clone()),
        Some(Backing::Pattern(pattern)) => Style::Pattern(pattern.clone()),
        Some(_) => return Ok(BooleanValue(false)),
        None => match raster::parse_color(&args.string(cx, 2)?) {
            Some(color) => Style::Color(color),
            None => return Ok(BooleanValue(false)),
        },
    };
    let mut entry = args.context(0)?;
    if args.flag(1) {
        entry.ctx.state.stroke = style;
    } else {
        entry.ctx.state.fill = style;
    }
    Ok(BooleanValue(true))
});

/// Runs `f` on the path of argument 0 (a context's default path, whose new
/// points take the current transform, or a Path2D's).
fn with_path(args: &Args, f: impl FnOnce(&mut Path, &sk::Transform)) -> anyhow::Result<JSVal> {
    match args.backing(0) {
        Some(Backing::Context(entry)) => {
            let mut entry = entry
                .try_borrow_mut()
                .map_err(|_| anyhow::anyhow!("canvas context in use"))?;
            let (path, transform) = entry.ctx.path_mut();
            f(path, &transform);
        }
        Some(Backing::Path(path)) => f(&mut path.borrow_mut(), &sk::Transform::identity()),
        _ => anyhow::bail!("expected a path"),
    }
    Ok(UndefinedValue())
}

canvas_native!(canvas_begin_path, |cx, args| with_path(args, |path, _| {
    path.clear()
}));

canvas_native!(canvas_move_to, |cx, args| {
    let Some([x, y]) = finite(args.nums(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.move_to(x, y, t))
});

canvas_native!(canvas_line_to, |cx, args| {
    let Some([x, y]) = finite(args.nums(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.line_to(x, y, t))
});

canvas_native!(canvas_quad_to, |cx, args| {
    let Some([cpx, cpy, x, y]) = finite(args.nums(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.quad_to(cpx, cpy, x, y, t))
});

canvas_native!(canvas_cubic_to, |cx, args| {
    let Some(points) = finite(args.nums::<6>(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.cubic_to(points, t))
});

// `canvasEllipse(path, x, y, rx, ry, rotation, start, end, ccw)`; arc() is
// an ellipse with equal radii. Radii are non-negative (checked by the caller).
canvas_native!(canvas_ellipse, |cx, args| {
    let Some(e) = finite(args.nums::<7>(1)) else {
        return Ok(UndefinedValue());
    };
    let ccw = args.flag(8);
    with_path(args, |path, t| path.ellipse(e, ccw, t))
});

canvas_native!(canvas_arc_to, |cx, args| {
    let Some(a) = finite(args.nums::<5>(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.arc_to(a, t))
});

canvas_native!(canvas_rect, |cx, args| {
    let Some([x, y, w, h]) = finite(args.nums(1)) else {
        return Ok(UndefinedValue());
    };
    with_path(args, |path, t| path.rect(x, y, w, h, t))
});

// `canvasRoundRect(path, x, y, w, h, ...8 radii)`: corner radii (upper left,
// upper right, lower right, lower left) as horizontal, vertical pairs.
canvas_native!(canvas_round_rect, |cx, args| {
    let Some(rect) = finite(args.nums::<4>(1)) else {
        return Ok(UndefinedValue());
    };
    let Some(r) = finite(args.nums::<8>(5)) else {
        return Ok(UndefinedValue());
    };
    let radii = [(r[0], r[1]), (r[2], r[3]), (r[4], r[5]), (r[6], r[7])];
    with_path(args, |path, t| path.round_rect(rect, radii, t))
});

canvas_native!(canvas_close_path, |cx, args| with_path(args, |path, _| {
    path.close()
}));

// `canvasPath2D(init)`: a Path2D backing, empty, a copy of another Path2D's
// backing, or parsed from SVG path data.
canvas_native!(canvas_path2d, |cx, args| {
    let path = if let Some(other) = args.path(0) {
        other.borrow().clone()
    } else if args.value(0).is_string() {
        Path::from_svg(&args.string(cx, 0)?)
    } else {
        Path::default()
    };
    new_backing(cx, Backing::Path(RefCell::new(path)))
});

// `canvasAddPath(path, other, a, b, c, d, e, f)`.
canvas_native!(canvas_add_path, |cx, args| {
    let Some(other) = args.path(1) else {
        anyhow::bail!("expected a Path2D");
    };
    let Some(m) = finite(args.nums::<6>(2)) else {
        return Ok(UndefinedValue());
    };
    let other = other.borrow().clone();
    let transform = sk::Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]);
    let Some(target) = args.path(0) else {
        anyhow::bail!("expected a Path2D");
    };
    target.borrow_mut().add_path(&other, &transform);
    Ok(UndefinedValue())
});

/// The Path2D argument `i` (cloned, so the context can be borrowed), or None
/// for the default path.
fn path_arg(args: &Args, i: u32) -> Option<Path> {
    args.path(i).map(|path| path.borrow().clone())
}

// `canvasFill(ctx, path | null, evenOdd)`.
canvas_native!(canvas_fill, |cx, args| {
    let path = path_arg(args, 1);
    args.context(0)?.ctx.fill(path.as_ref(), args.flag(2));
    Ok(UndefinedValue())
});

canvas_native!(canvas_stroke, |cx, args| {
    let path = path_arg(args, 1);
    args.context(0)?.ctx.stroke(path.as_ref());
    Ok(UndefinedValue())
});

canvas_native!(canvas_clip, |cx, args| {
    let path = path_arg(args, 1);
    args.context(0)?.ctx.clip(path.as_ref(), args.flag(2));
    Ok(UndefinedValue())
});

// `canvasRectOp(ctx, op, x, y, w, h)`: fillRect (0), strokeRect (1) or
// clearRect (2).
canvas_native!(canvas_rect_op, |cx, args| {
    let Some([x, y, w, h]) = finite(args.nums(2)) else {
        return Ok(UndefinedValue());
    };
    let mut entry = args.context(0)?;
    match args.num(1) as i32 {
        0 => entry.ctx.fill_rect(x, y, w, h),
        1 => entry.ctx.stroke_rect(x, y, w, h),
        _ => entry.ctx.clear_rect(x, y, w, h),
    }
    Ok(UndefinedValue())
});

// `canvasText(ctx, text, x, y, maxWidth, stroke)`: maxWidth NaN for none.
canvas_native!(canvas_text, |cx, args| {
    let text = args.string(cx, 1)?;
    let Some([x, y]) = finite(args.nums(2)) else {
        return Ok(UndefinedValue());
    };
    let max = args.f(4);
    let max = if max.is_nan() {
        None
    } else if max.is_finite() {
        Some(max)
    } else if max > 0. {
        None
    } else {
        return Ok(UndefinedValue());
    };
    args.context(0)?
        .ctx
        .fill_text(&text, x, y, max, args.flag(5));
    Ok(UndefinedValue())
});

// `canvasMeasure(ctx, text)`: the TextMetrics members, in IDL order.
canvas_native!(canvas_measure, |cx, args| {
    let text = args.string(cx, 1)?;
    let metrics = args.context(0)?.ctx.measure_text(&text);
    number_array(cx, &metrics)
});

// `canvasHit(ctx, path | null, x, y, evenOdd, stroke)`: isPointInPath or
// isPointInStroke.
canvas_native!(canvas_hit, |cx, args| {
    let path = path_arg(args, 1);
    let (x, y) = (args.f(2), args.f(3));
    let entry = args.context(0)?;
    let hit = if args.flag(5) {
        entry.ctx.is_point_in_stroke(path.as_ref(), x, y)
    } else {
        entry
            .ctx
            .is_point_in_path(path.as_ref(), x, y, args.flag(4))
    };
    Ok(BooleanValue(hit))
});

/// Decoded `<img>` sources by absolute URL (premultiplied), or None for one
/// that is not available or does not decode.
type Images = HashMap<String, Option<Arc<sk::Pixmap>>>;
thread_local! { static IMAGES: RefCell<Images> = RefCell::default(); }
const MAX_IMAGES: usize = 64;

/// Forgets decoded images: each document starts with an empty cache, so a
/// reload sees the image's current bytes.
pub(crate) fn reset_images() {
    IMAGES.with(|images| images.borrow_mut().clear());
}

/// The pixels of the image at `url` among the calling realm's resources.
fn image(raw: *mut RawJSContext, url: &str) -> Option<Arc<sk::Pixmap>> {
    if let Some(found) = IMAGES.with(|images| images.borrow().get(url).cloned()) {
        return found;
    }
    let realm = super::super::host::current_realm(raw);
    let bytes = super::super::host::with_agent(|agent| {
        let entry = agent.entry(realm)?;
        let view = entry.view.borrow();
        let mut resources =
            crate::subresource::Subresources::new(view.resource_url(), &view.inputs.resources);
        let url = url::Url::parse(url)?;
        Ok(resources.get(&url).map(|bytes| bytes.into_owned()))
    })
    .ok()
    .flatten();
    let pixmap = bytes
        .as_deref()
        .and_then(crate::render::decode_image)
        .and_then(|image| raster::pixmap_from_rgba(&image))
        .map(Arc::new);
    IMAGES.with(|images| {
        let mut images = images.borrow_mut();
        if images.len() >= MAX_IMAGES {
            images.clear();
        }
        // Unavailable images are not remembered: they may arrive later.
        if pixmap.is_some() {
            images.insert(url.to_owned(), pixmap.clone());
        }
    });
    pixmap
}

/// An image source argument: a context backing (a canvas), a blank canvas
/// (an array of its width and height) or an image URL.
enum Source<'a> {
    Canvas(&'a RefCell<ContextEntry>),
    Image(Arc<sk::Pixmap>),
}

/// The image source argument `i`; Ok(None) for a source with nothing to draw.
fn source<'a>(cx: &JSContext, args: &Args, i: u32) -> anyhow::Result<Option<Source<'a>>> {
    if let Some(backing) = args.backing(i) {
        return match backing {
            Backing::Context(entry) => Ok(Some(Source::Canvas(entry))),
            _ => anyhow::bail!("expected an image source"),
        };
    }
    if args.value(i).is_number() {
        // A canvas without a context: transparent black of its size.
        let pixmap = sk::Pixmap::new(size(args, i), size(args, i + 1));
        return Ok(pixmap.map(|pixmap| Source::Image(Arc::new(pixmap))));
    }
    Ok(image(args.raw, &args.string(cx, i)?).map(Source::Image))
}

/// Runs `f` on the pixels of `source` without copying a canvas bitmap; None
/// when the canvas has no bitmap.
fn with_source<R>(source: &Source, f: impl FnOnce(&sk::Pixmap) -> R) -> anyhow::Result<Option<R>> {
    match source {
        Source::Image(pixmap) => Ok(Some(f(pixmap))),
        Source::Canvas(entry) => {
            let entry = entry
                .try_borrow()
                .map_err(|_| anyhow::anyhow!("canvas context in use"))?;
            Ok(entry.ctx.with_pixmap(f))
        }
    }
}

// `canvasImageSize(url)`: [width, height] of an available image, else null.
canvas_native!(canvas_image_size, |cx, args| {
    let url = args.string(cx, 0)?;
    match image(args.raw, &url) {
        Some(pixmap) => number_array(cx, &[pixmap.width() as f32, pixmap.height() as f32]),
        None => Ok(NullValue()),
    }
});

// `canvasDrawImage(ctx, source, sx, sy, sw, sh, dx, dy, dw, dh)`.
canvas_native!(canvas_draw_image, |cx, args| {
    let Some(rects) = finite(args.nums::<8>(2)) else {
        return Ok(UndefinedValue());
    };
    let Some(source) = source(cx, args, 1)? else {
        return Ok(UndefinedValue());
    };
    let [sx, sy, sw, sh, dx, dy, dw, dh] = rects;
    let (src, dst) = ([sx, sy, sw, sh], [dx, dy, dw, dh]);
    let target = match args.backing(0) {
        Some(Backing::Context(entry)) => entry,
        _ => anyhow::bail!("expected a canvas context"),
    };
    if let Source::Canvas(entry) = source
        && std::ptr::eq(entry, target)
    {
        // A canvas drawn onto itself reads a copy of its bitmap.
        let mut entry = args.context(0)?;
        if let Some(pixels) = entry.ctx.pixmap() {
            entry.ctx.draw_image(pixels, src, dst);
        }
        return Ok(UndefinedValue());
    }
    let pixels = match source {
        Source::Image(pixmap) => Some(pixmap),
        Source::Canvas(entry) => entry
            .try_borrow()
            .map_err(|_| anyhow::anyhow!("canvas context in use"))?
            .ctx
            .pixmap(),
    };
    if let Some(pixels) = pixels {
        args.context(0)?.ctx.draw_image(pixels, src, dst);
    }
    Ok(UndefinedValue())
});

// `canvasPattern(source, repeatX, repeatY)` or `canvasPattern(width, height,
// repeatX, repeatY)` for a canvas with no context: a pattern backing, or null
// for a source with no pixels.
canvas_native!(canvas_pattern, |cx, args| {
    let at = if args.value(0).is_number() { 2 } else { 1 };
    let (repeat_x, repeat_y) = (args.flag(at), args.flag(at + 1));
    let Some(source) = source(cx, args, 0)? else {
        return Ok(NullValue());
    };
    match with_source(&source, |pixels| Pattern::new(pixels, repeat_x, repeat_y))?.flatten() {
        Some(pattern) => new_backing(cx, Backing::Pattern(Rc::new(pattern))),
        None => Ok(NullValue()),
    }
});

canvas_native!(canvas_pattern_transform, |cx, args| {
    let Some(Backing::Pattern(pattern)) = args.backing(0) else {
        anyhow::bail!("expected a CanvasPattern");
    };
    if let Some(m) = finite(args.nums::<6>(1)) {
        pattern
            .transform
            .set(sk::Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]));
    }
    Ok(UndefinedValue())
});

// `canvasGradient(kind, ...)`: linear (0: x0, y0, x1, y1), radial (1: x0, y0,
// r0, x1, y1, r1) or conic (2: angle, x, y).
canvas_native!(canvas_gradient, |cx, args| {
    let kind = match args.num(0) as i32 {
        0 => GradientKind::Linear(args.nums(1)),
        1 => GradientKind::Radial(args.nums(1)),
        _ => GradientKind::Conic(args.nums(1)),
    };
    let gradient = Gradient {
        kind,
        stops: Vec::new(),
    };
    new_backing(cx, Backing::Gradient(Rc::new(RefCell::new(gradient))))
});

// `canvasAddStop(gradient, offset, color)`: false for an invalid color.
canvas_native!(canvas_add_stop, |cx, args| {
    let Some(Backing::Gradient(gradient)) = args.backing(0) else {
        anyhow::bail!("expected a CanvasGradient");
    };
    let Some(color) = raster::parse_color(&args.string(cx, 2)?) else {
        return Ok(BooleanValue(false));
    };
    gradient.borrow_mut().add_stop(args.f(1), color);
    Ok(BooleanValue(true))
});

/// The Uint8ClampedArray argument `i` as bytes.
unsafe fn bytes<'a>(args: &Args, i: u32) -> anyhow::Result<&'a mut [u8]> {
    let value = args.value(i);
    anyhow::ensure!(value.is_object(), "expected a Uint8ClampedArray");
    let (mut length, mut shared, mut data) = (0usize, false, std::ptr::null_mut());
    unsafe {
        let object = jsapi::JS_GetObjectAsUint8ClampedArray(
            value.to_object(),
            &mut length,
            &mut shared,
            &mut data,
        );
        anyhow::ensure!(!object.is_null(), "expected a Uint8ClampedArray");
        if length == 0 || data.is_null() {
            return Ok(&mut []);
        }
        Ok(std::slice::from_raw_parts_mut(data, length))
    }
}

// `canvasGetImageData(ctx, x, y, w, h, data)`: fills `data` (w * h * 4 bytes).
canvas_native!(canvas_get_image_data, |cx, args| {
    let (x, y) = (args.num(1) as i64, args.num(2) as i64);
    let (w, h) = (size(args, 3), size(args, 4));
    let out = bytes(args, 5)?;
    anyhow::ensure!(
        out.len() as u64 >= u64::from(w) * u64::from(h) * 4,
        "image data too small"
    );
    args.context(0)?.ctx.get_image_data(x, y, w, h, out);
    Ok(UndefinedValue())
});

// `canvasPutImageData(ctx, data, w, h, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH)`.
canvas_native!(canvas_put_image_data, |cx, args| {
    let (w, h) = (size(args, 2), size(args, 3));
    let at = (args.num(4) as i64, args.num(5) as i64);
    let dirty = [6, 7, 8, 9].map(|i| args.num(i) as i64);
    // Borrowed in place: nothing below can run script or collect garbage.
    let data = bytes(args, 1)?;
    args.context(0)?.ctx.put_image_data(data, w, h, at, dirty);
    Ok(UndefinedValue())
});

// `canvasEncode(ctx, jpeg, quality)`: the bitmap as a data: URL (PNG, or
// JPEG when `jpeg`), or "data:," without a bitmap.
canvas_native!(canvas_encode, |cx, args| {
    use base64::Engine as _;
    let jpeg = args.flag(1).then(|| {
        let quality = args.f(2);
        if (0. ..=1.).contains(&quality) {
            quality
        } else {
            0.92
        }
    });
    let encoded = args.context(0)?.ctx.encode(jpeg);
    let url = match encoded {
        Some(bytes) => format!(
            "data:image/{};base64,{}",
            if jpeg.is_some() { "jpeg" } else { "png" },
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ),
        None => "data:,".to_owned(),
    };
    string_value(cx, &url)
});
