//! The bitmap and drawing model of `CanvasRenderingContext2D` (HTML §4.12.5.1),
//! rasterized with tiny-skia. The script bindings (`script/bindings/canvas.rs`)
//! drive a `Context2d`; layout paints a `<canvas>` element from `snapshot`.
//!
//! The current default path is kept in output-bitmap coordinates: every point is
//! transformed by the current transformation matrix when it is added (§4.12.5.1.5).
//! Strokes map it back to user space, so the line width follows the transform at
//! the time of the stroke.
#![cfg_attr(not(feature = "script"), allow(dead_code))]

use super::images::ImageData;
use crate::dom::NodeId;
use resvg::tiny_skia as sk;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

/// Drawing operations across all canvases (part of the paint revision).
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub(crate) fn bump_generation() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Bitmap limits: larger canvases get no bitmap (drawing does nothing).
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;

/// A canvas element's output bitmap, shared by its context and layout.
pub(crate) struct Surface {
    pixmap: Option<sk::Pixmap>,
    /// The bitmap's size; None without one (`pixmap` is also None while the
    /// raster thread draws on it).
    size: Option<(u32, u32)>,
    /// The unpremultiplied copy layout paints, until the next drawing operation.
    snapshot: Option<Arc<ImageData>>,
    /// Cached premultiplied copy for repeated `drawImage(canvas, ...)` reads.
    pixmap_cache: Option<Arc<sk::Pixmap>>,
    /// Snapshots issued to layouts (`newer_snapshots` matches against these).
    issued: Vec<Weak<ImageData>>,
    /// Drawing operations not yet applied to `pixmap`, oldest first.
    queue: VecDeque<Op>,
    /// The raster thread has taken `pixmap` out to apply an operation.
    busy: bool,
    /// The raster thread has been sent this surface and not yet drained it.
    scheduled: bool,
    /// `queue` holds a snapshot's pixel copy (see [`SharedSurface::snapshot`]).
    copy_queued: bool,
}

/// A drawing operation recorded for the raster thread.
type Op = Box<dyn FnOnce(&mut sk::Pixmap) + Send>;

/// Recorded operations beyond which drawing applies them in place, so a
/// script that never yields cannot queue without bound.
const MAX_QUEUED: usize = 1 << 16;

/// A surface shared by a context, the raster thread and layout.
///
/// Like browsers' deferred canvas rasterization, the shapes the context
/// draws are queued and rasterized on the `aero-canvas` thread while script
/// keeps running. Everything that reads or writes the pixels directly goes
/// through [`SharedSurface::ready`], which waits for the operation in flight
/// and applies the rest in place, so results are those of drawing in order.
pub(crate) struct SharedSurface {
    surface: Mutex<Surface>,
    idle: Condvar,
}

impl SharedSurface {
    fn new(width: u32, height: u32) -> Self {
        Self {
            surface: Mutex::new(Surface::new(width, height)),
            idle: Condvar::new(),
        }
    }

    /// The surface with no operation in flight; queued ones stay queued.
    fn settled(&self) -> Option<MutexGuard<'_, Surface>> {
        let mut surface = self.surface.lock().ok()?;
        while surface.busy {
            surface = self.idle.wait(surface).ok()?;
        }
        Some(surface)
    }

    /// The surface with every recorded operation applied.
    pub(crate) fn ready(&self) -> Option<MutexGuard<'_, Surface>> {
        let mut guard = self.settled()?;
        let surface = &mut *guard;
        while let Some(op) = surface.queue.pop_front() {
            if let Some(pixmap) = surface.pixmap.as_mut() {
                op(pixmap);
            }
        }
        surface.copy_queued = false;
        Some(guard)
    }

    /// Records `op` for the raster thread.
    fn defer(self: &Arc<Self>, op: Op) {
        let Some(mut surface) = self.surface.lock().ok() else {
            return;
        };
        if surface.size.is_none() {
            return;
        }
        if surface.queue.len() >= MAX_QUEUED {
            drop(surface);
            if let Some(mut surface) = self.ready()
                && let Some(pixmap) = surface.pixmap_mut()
            {
                op(pixmap);
            }
            return;
        }
        surface.mark_dirty();
        self.enqueue(&mut surface, op);
    }

    fn enqueue(self: &Arc<Self>, surface: &mut Surface, op: Op) {
        surface.queue.push_back(op);
        if !surface.scheduled {
            surface.scheduled = true;
            if raster_thread().send(self.clone()).is_err() {
                surface.scheduled = false;
            }
        }
    }

    /// The bitmap layout paints. Its pixels are copied on the raster thread
    /// after the drawing queued so far, and waited for only when painting.
    fn snapshot(self: &Arc<Self>) -> Option<Arc<ImageData>> {
        let mut surface = self.surface.lock().ok()?;
        if let Some(snapshot) = &surface.snapshot {
            return Some(snapshot.clone());
        }
        let (width, height) = surface.size?;
        let slot = Arc::new(Mutex::new(None));
        let filled = slot.clone();
        let copy: Op = Box::new(move |pixmap| {
            let mut bytes = vec![0; pixmap.data().len()];
            demultiply(pixmap.pixels(), &mut bytes);
            if let Ok(mut slot) = filled.lock() {
                *slot = image::RgbaImage::from_raw(pixmap.width(), pixmap.height(), bytes);
            }
        });
        // Weak: the surface holds this snapshot; dropping the surface runs
        // the copy (see Drop).
        let shared = Arc::downgrade(self);
        let pixels = Box::new(move || {
            if let Some(shared) = shared.upgrade() {
                drop(shared.ready());
            }
            slot.lock().ok()?.take()
        });
        let snapshot = Arc::new(ImageData::pending(width, height, pixels));
        self.enqueue(&mut surface, copy);
        surface.copy_queued = true;
        surface.issued.retain(|weak| weak.strong_count() > 0);
        surface.issued.push(Arc::downgrade(&snapshot));
        surface.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }

    fn issued_snapshots(&self) -> Vec<Weak<ImageData>> {
        self.surface
            .lock()
            .map(|surface| surface.issued.clone())
            .unwrap_or_default()
    }

    /// Cached premultiplied bitmap copy, settled after queued operations.
    fn pixmap_arc(&self) -> Option<Arc<sk::Pixmap>> {
        let mut surface = self.ready()?;
        if let Some(cached) = &surface.pixmap_cache {
            return Some(cached.clone());
        }
        let pixmap = Arc::new(surface.pixmap.as_ref()?.clone());
        surface.pixmap_cache = Some(pixmap.clone());
        Some(pixmap)
    }

    /// The raster thread's side: applies `self`'s queue one operation at a
    /// time, with the lock released while it draws.
    fn drain(&self) {
        let Ok(mut surface) = self.surface.lock() else {
            return;
        };
        loop {
            let Some(op) = surface.queue.pop_front() else {
                surface.scheduled = false;
                surface.copy_queued = false;
                return;
            };
            let Some(mut pixmap) = surface.pixmap.take() else {
                continue;
            };
            surface.busy = true;
            drop(surface);
            // A panicking operation loses its drawing, not the thread.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op(&mut pixmap)));
            surface = match self.surface.lock() {
                Ok(surface) => surface,
                Err(poisoned) => poisoned.into_inner(),
            };
            surface.pixmap = Some(pixmap);
            surface.busy = false;
            self.idle.notify_all();
        }
    }
}

impl Drop for SharedSurface {
    /// Applies what is still queued: snapshots taken from it wait on it.
    fn drop(&mut self) {
        if let Ok(surface) = self.surface.get_mut() {
            while let Some(op) = surface.queue.pop_front() {
                if let Some(pixmap) = surface.pixmap.as_mut() {
                    op(pixmap);
                }
            }
        }
    }
}

fn raster_thread() -> &'static mpsc::Sender<Arc<SharedSurface>> {
    static SENDER: OnceLock<mpsc::Sender<Arc<SharedSurface>>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Arc<SharedSurface>>();
        let spawned = std::thread::Builder::new()
            .name("aero-canvas".into())
            .spawn(move || {
                for surface in receiver {
                    surface.drain();
                }
            });
        if spawned.is_err() {
            // Without the thread, sends fail and drawing happens in place.
            let (sender, _) = mpsc::channel();
            return sender;
        }
        sender
    })
}

impl Surface {
    fn new(width: u32, height: u32) -> Self {
        let fits = width > 0
            && height > 0
            && width <= MAX_DIMENSION
            && height <= MAX_DIMENSION
            && u64::from(width) * u64::from(height) <= MAX_PIXELS;
        let pixmap = fits.then(|| sk::Pixmap::new(width, height)).flatten();
        Self {
            size: pixmap.as_ref().map(|_| (width, height)),
            pixmap,
            snapshot: None,
            pixmap_cache: None,
            issued: Vec::new(),
            queue: VecDeque::new(),
            busy: false,
            scheduled: false,
            copy_queued: false,
        }
    }

    pub(crate) fn pixmap(&self) -> Option<&sk::Pixmap> {
        self.pixmap.as_ref()
    }

    fn mark_dirty(&mut self) {
        self.snapshot = None;
        self.pixmap_cache = None;
        bump_generation();
    }

    fn pixmap_mut(&mut self) -> Option<&mut sk::Pixmap> {
        self.mark_dirty();
        self.pixmap.as_mut()
    }
}

fn demultiply(pixels: &[sk::PremultipliedColorU8], out: &mut [u8]) {
    for (pixel, out) in pixels.iter().zip(out.chunks_exact_mut(4)) {
        // Most canvas pixels are clear (`out` starts zeroed) or opaque, which
        // demultiply to themselves.
        match pixel.alpha() {
            0 => {}
            255 => out.copy_from_slice(&[pixel.red(), pixel.green(), pixel.blue(), 255]),
            _ => {
                let color = pixel.demultiply();
                out.copy_from_slice(&[color.red(), color.green(), color.blue(), color.alpha()]);
            }
        }
    }
}

type Registry = HashMap<NodeId, Arc<SharedSurface>>;

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// Makes `surface` the bitmap layout paints for the canvas element `node`.
pub(crate) fn attach(node: NodeId, surface: &Arc<SharedSurface>) {
    if let Ok(mut registry) = registry().lock() {
        registry.insert(node, surface.clone());
    }
    bump_generation();
}

/// Forgets `node`'s bitmap if it is still `surface` (its context was collected).
pub(crate) fn detach(node: NodeId, surface: &Arc<SharedSurface>) {
    if let Ok(mut registry) = registry().lock()
        && registry
            .get(&node)
            .is_some_and(|current| Arc::ptr_eq(current, surface))
    {
        registry.remove(&node);
        bump_generation();
    }
}

#[derive(Default)]
struct PublishedEntry {
    image: Option<Arc<ImageData>>,
    issued: Vec<Weak<ImageData>>,
}

/// Frames of canvases drawn by other contexts (WebGL), by element.
fn published() -> &'static Mutex<HashMap<NodeId, PublishedEntry>> {
    static PUBLISHED: OnceLock<Mutex<HashMap<NodeId, PublishedEntry>>> = OnceLock::new();
    PUBLISHED.get_or_init(Default::default)
}

/// Makes `image` the bitmap layout paints for the canvas element `node`
/// (None: forgets it), for contexts that do not draw through a surface.
#[cfg_attr(not(feature = "script"), allow(dead_code))]
pub(crate) fn publish(node: NodeId, image: Option<Arc<ImageData>>) {
    if let Ok(mut published) = published().lock() {
        match image {
            Some(image) => {
                let entry = published.entry(node).or_default();
                entry.issued.retain(|weak| weak.strong_count() > 0);
                entry.issued.push(Arc::downgrade(&image));
                entry.image = Some(image);
            }
            None => {
                published.remove(&node);
            }
        }
        bump_generation();
    }
}

/// The current bitmap of the canvas element `node`, if it has a rendering context.
pub(crate) fn snapshot(node: NodeId) -> Option<Arc<ImageData>> {
    if let Some(image) = published()
        .lock()
        .ok()?
        .get(&node)
        .and_then(|entry| entry.image.clone())
    {
        return Some(image);
    }
    let surface = registry().lock().ok()?.get(&node)?.clone();
    surface.snapshot()
}

/// For a display list's images: the indices of canvas snapshots that have a
/// newer bitmap now, with that bitmap (paint can swap them in without layout).
pub(crate) fn newer_snapshots(images: &[Arc<ImageData>]) -> Vec<(usize, Arc<ImageData>)> {
    if images.is_empty() {
        return Vec::new();
    }
    let surfaces: Vec<(Arc<SharedSurface>, Vec<Weak<ImageData>>)> = match registry().lock() {
        Ok(registry) => registry
            .values()
            .map(|surface| (surface.clone(), surface.issued_snapshots()))
            .collect(),
        Err(_) => Vec::new(),
    };
    let published_entries: Vec<(Arc<ImageData>, Vec<Weak<ImageData>>)> = match published().lock() {
        Ok(published) => published
            .values()
            .filter_map(|entry| Some((entry.image.as_ref()?.clone(), entry.issued.clone())))
            .collect(),
        Err(_) => Vec::new(),
    };
    if surfaces.is_empty() && published_entries.is_empty() {
        return Vec::new();
    }
    let mut newer = Vec::new();
    for (index, image) in images.iter().enumerate() {
        let issued = |weak: &Weak<ImageData>| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(image));
        if let Some((surface, _)) = surfaces.iter().find(|(_, list)| list.iter().any(issued)) {
            if let Some(latest) = surface.snapshot()
                && !Arc::ptr_eq(&latest, image)
            {
                newer.push((index, latest));
            }
        } else if let Some((latest, _)) = published_entries
            .iter()
            .find(|(_, list)| list.iter().any(issued))
            && !Arc::ptr_eq(latest, image)
        {
            newer.push((index, latest.clone()));
        }
    }
    newer
}

/// The intrinsic size of a canvas element from its `width` and `height` content
/// attributes (HTML §4.12.5: non-negative integers, defaults 300 and 150).
pub(crate) fn attribute_size(width: Option<&str>, height: Option<&str>) -> (u32, u32) {
    (
        parse_dimension(width).unwrap_or(300),
        parse_dimension(height).unwrap_or(150),
    )
}

/// The rules for parsing non-negative integers.
pub(crate) fn parse_dimension(value: Option<&str>) -> Option<u32> {
    let value = value?.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
    let value = value.strip_prefix('+').unwrap_or(value);
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    value[..digits]
        .parse::<u64>()
        .ok()
        .filter(|v| *v <= i32::MAX as u64)
        .map(|v| v as u32)
}

/// A premultiplied copy of decoded image pixels, for `drawImage` and
/// `createPattern` sources.
pub(crate) fn pixmap_from_rgba(image: &image::RgbaImage) -> Option<sk::Pixmap> {
    let mut pixmap = sk::Pixmap::new(image.width(), image.height())?;
    for (out, pixel) in pixmap.pixels_mut().iter_mut().zip(image.pixels()) {
        let [r, g, b, a] = pixel.0;
        *out = sk::ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(pixmap)
}

// ------------------------------------------------------------------ paths

type P = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Seg {
    Move(P),
    Line(P),
    Quad(P, P),
    Cubic(P, P, P),
    Close,
}

/// A path: the context's default path (bitmap coordinates) or a `Path2D` (its own
/// coordinates). Methods take the transform applied to the points they add.
#[derive(Clone, Debug, Default)]
pub(crate) struct Path {
    segs: Vec<Seg>,
    start: P,
    current: Option<P>,
}

fn apply(t: &sk::Transform, (x, y): P) -> P {
    (t.sx * x + t.kx * y + t.tx, t.ky * x + t.sy * y + t.ty)
}

impl Path {
    pub(crate) fn clear(&mut self) {
        self.segs.clear();
        self.current = None;
    }

    pub(crate) fn move_to(&mut self, x: f32, y: f32, t: &sk::Transform) {
        let p = apply(t, (x, y));
        self.segs.push(Seg::Move(p));
        self.start = p;
        self.current = Some(p);
    }

    /// "Ensure there is a subpath" for (x, y).
    fn ensure(&mut self, x: f32, y: f32, t: &sk::Transform) {
        if self.current.is_none() {
            self.move_to(x, y, t);
        }
    }

    pub(crate) fn line_to(&mut self, x: f32, y: f32, t: &sk::Transform) {
        if self.current.is_none() {
            self.move_to(x, y, t);
            return;
        }
        let p = apply(t, (x, y));
        self.segs.push(Seg::Line(p));
        self.current = Some(p);
    }

    pub(crate) fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32, t: &sk::Transform) {
        self.ensure(cx, cy, t);
        let p = apply(t, (x, y));
        self.segs.push(Seg::Quad(apply(t, (cx, cy)), p));
        self.current = Some(p);
    }

    pub(crate) fn cubic_to(&mut self, c: [f32; 6], t: &sk::Transform) {
        self.ensure(c[0], c[1], t);
        let p = apply(t, (c[4], c[5]));
        self.segs.push(Seg::Cubic(
            apply(t, (c[0], c[1])),
            apply(t, (c[2], c[3])),
            p,
        ));
        self.current = Some(p);
    }

    pub(crate) fn close(&mut self) {
        if self.current.is_some() {
            self.segs.push(Seg::Close);
            self.current = Some(self.start);
        }
    }

    /// `ellipse(x, y, rx, ry, rotation, start, end, ccw)` as cubic Béziers.
    pub(crate) fn ellipse(&mut self, e: [f32; 7], ccw: bool, t: &sk::Transform) {
        let [cx, cy, rx, ry, rotation, start, end] = e;
        const TAU: f32 = std::f32::consts::TAU;
        let raw = end - start;
        let sweep = if !ccw {
            if raw >= TAU { TAU } else { raw.rem_euclid(TAU) }
        } else if -raw >= TAU {
            -TAU
        } else {
            -(-raw).rem_euclid(TAU)
        };
        let (sin_r, cos_r) = rotation.sin_cos();
        let point = |u: f32, v: f32| {
            (
                cx + rx * u * cos_r - ry * v * sin_r,
                cy + rx * u * sin_r + ry * v * cos_r,
            )
        };
        let (s0, c0) = start.sin_cos();
        let first = apply(t, point(c0, s0));
        if self.current.is_some() {
            self.segs.push(Seg::Line(first));
        } else {
            self.segs.push(Seg::Move(first));
            self.start = first;
        }
        self.current = Some(first);
        if sweep == 0. || rx == 0. || ry == 0. {
            if sweep != 0. {
                // A degenerate ellipse is a line through its end point.
                let (s1, c1) = (start + sweep).sin_cos();
                let last = apply(t, point(c1, s1));
                self.segs.push(Seg::Line(last));
                self.current = Some(last);
            }
            return;
        }
        let count = (sweep.abs() / std::f32::consts::FRAC_PI_2 - 1e-4)
            .ceil()
            .max(1.) as usize;
        let step = sweep / count as f32;
        let k = 4. / 3. * (step / 4.).tan();
        let mut angle = start;
        for _ in 0..count {
            let next = angle + step;
            let (sa, ca) = angle.sin_cos();
            let (sb, cb) = next.sin_cos();
            let c1 = point(ca - k * sa, sa + k * ca);
            let c2 = point(cb + k * sb, sb - k * cb);
            let end = apply(t, point(cb, sb));
            self.segs.push(Seg::Cubic(apply(t, c1), apply(t, c2), end));
            self.current = Some(end);
            angle = next;
        }
    }

    /// `arcTo(x1, y1, x2, y2, radius)` (§4.12.5.1.5).
    pub(crate) fn arc_to(&mut self, a: [f32; 5], t: &sk::Transform) {
        let [x1, y1, x2, y2, r] = a;
        self.ensure(x1, y1, t);
        let current = self.current.unwrap_or_default();
        let p0 = t
            .invert()
            .map_or(current, |inverse| apply(&inverse, current));
        let (p1, p2) = ((x1, y1), (x2, y2));
        let cross = (p1.0 - p0.0) * (p2.1 - p1.1) - (p1.1 - p0.1) * (p2.0 - p1.0);
        if p0 == p1 || p1 == p2 || r == 0. || cross.abs() < 1e-6 {
            self.line_to(x1, y1, t);
            return;
        }
        let unit = |v: P| {
            let len = (v.0 * v.0 + v.1 * v.1).sqrt();
            (v.0 / len, v.1 / len)
        };
        let v0 = unit((p0.0 - p1.0, p0.1 - p1.1));
        let v2 = unit((p2.0 - p1.0, p2.1 - p1.1));
        let cos = (v0.0 * v2.0 + v0.1 * v2.1).clamp(-1., 1.);
        let half = cos.acos() / 2.;
        let distance = r / half.tan();
        let t0 = (p1.0 + v0.0 * distance, p1.1 + v0.1 * distance);
        let t2 = (p1.0 + v2.0 * distance, p1.1 + v2.1 * distance);
        let bisector = unit((v0.0 + v2.0, v0.1 + v2.1));
        let center_distance = r / half.sin();
        let center = (
            p1.0 + bisector.0 * center_distance,
            p1.1 + bisector.1 * center_distance,
        );
        let a0 = (t0.1 - center.1).atan2(t0.0 - center.0);
        let a1 = (t2.1 - center.1).atan2(t2.0 - center.0);
        self.ellipse([center.0, center.1, r, r, 0., a0, a1], cross < 0., t);
    }

    pub(crate) fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, t: &sk::Transform) {
        self.move_to(x, y, t);
        self.line_to(x + w, y, t);
        self.line_to(x + w, y + h, t);
        self.line_to(x, y + h, t);
        self.close();
        self.move_to(x, y, t);
    }

    /// `roundRect` with resolved corner radii (upper left, upper right, lower
    /// right, lower left), each (horizontal, vertical).
    pub(crate) fn round_rect(&mut self, r: [f32; 4], radii: [P; 4], t: &sk::Transform) {
        let [mut x, mut y, mut w, mut h] = r;
        let [mut ul, mut ur, mut lr, mut ll] = radii;
        if w < 0. {
            x += w;
            w = -w;
            std::mem::swap(&mut ul, &mut ur);
            std::mem::swap(&mut ll, &mut lr);
        }
        if h < 0. {
            y += h;
            h = -h;
            std::mem::swap(&mut ul, &mut ll);
            std::mem::swap(&mut ur, &mut lr);
        }
        let scale = [
            w / (ul.0 + ur.0),
            h / (ur.1 + lr.1),
            w / (lr.0 + ll.0),
            h / (ul.1 + ll.1),
        ]
        .into_iter()
        .filter(|s| s.is_finite())
        .fold(1f32, f32::min);
        if scale < 1. {
            for corner in [&mut ul, &mut ur, &mut lr, &mut ll] {
                corner.0 *= scale;
                corner.1 *= scale;
            }
        }
        use std::f32::consts::{FRAC_PI_2, PI};
        self.move_to(x + ul.0, y, t);
        let corner = |path: &mut Self, c: P, (rx, ry): P, from: f32, corner: P| {
            if rx > 0. && ry > 0. {
                path.ellipse([c.0, c.1, rx, ry, 0., from, from + FRAC_PI_2], false, t);
            } else {
                path.line_to(corner.0, corner.1, t);
            }
        };
        self.line_to(x + w - ur.0, y, t);
        corner(self, (x + w - ur.0, y + ur.1), ur, -FRAC_PI_2, (x + w, y));
        self.line_to(x + w, y + h - lr.1, t);
        corner(self, (x + w - lr.0, y + h - lr.1), lr, 0., (x + w, y + h));
        self.line_to(x + ll.0, y + h, t);
        corner(self, (x + ll.0, y + h - ll.1), ll, FRAC_PI_2, (x, y + h));
        self.line_to(x, y + ul.1, t);
        corner(self, (x + ul.0, y + ul.1), ul, PI, (x, y));
        self.close();
        self.move_to(x, y, t);
    }

    /// Appends `other` with its points transformed by `t`.
    pub(crate) fn add_path(&mut self, other: &Path, t: &sk::Transform) {
        for seg in &other.segs {
            let seg = match *seg {
                Seg::Move(p) => Seg::Move(apply(t, p)),
                Seg::Line(p) => Seg::Line(apply(t, p)),
                Seg::Quad(a, p) => Seg::Quad(apply(t, a), apply(t, p)),
                Seg::Cubic(a, b, p) => Seg::Cubic(apply(t, a), apply(t, b), apply(t, p)),
                Seg::Close => Seg::Close,
            };
            match seg {
                Seg::Move(p) => {
                    self.start = p;
                    self.current = Some(p);
                }
                Seg::Line(p) | Seg::Quad(_, p) | Seg::Cubic(_, _, p) => {
                    if self.current.is_none() {
                        self.segs.push(Seg::Move(p));
                        self.start = p;
                    }
                    self.current = Some(p);
                }
                Seg::Close => self.current = Some(self.start),
            }
            self.segs.push(seg);
        }
    }

    fn transformed(&self, t: &sk::Transform) -> Path {
        let mut path = Path::default();
        path.add_path(self, t);
        path
    }

    fn to_sk(&self) -> Option<sk::Path> {
        let mut builder = sk::PathBuilder::with_capacity(self.segs.len(), self.segs.len() * 3);
        for seg in &self.segs {
            match *seg {
                Seg::Move(p) => builder.move_to(p.0, p.1),
                Seg::Line(p) => builder.line_to(p.0, p.1),
                Seg::Quad(a, p) => builder.quad_to(a.0, a.1, p.0, p.1),
                Seg::Cubic(a, b, p) => builder.cubic_to(a.0, a.1, b.0, b.1, p.0, p.1),
                Seg::Close => builder.close(),
            }
        }
        builder.finish()
    }

    fn from_sk(path: &sk::Path) -> Path {
        let mut out = Path::default();
        let id = sk::Transform::identity();
        for seg in path.segments() {
            match seg {
                sk::PathSegment::MoveTo(p) => out.move_to(p.x, p.y, &id),
                sk::PathSegment::LineTo(p) => out.line_to(p.x, p.y, &id),
                sk::PathSegment::QuadTo(a, p) => out.quad_to(a.x, a.y, p.x, p.y, &id),
                sk::PathSegment::CubicTo(a, b, p) => {
                    out.cubic_to([a.x, a.y, b.x, b.y, p.x, p.y], &id)
                }
                sk::PathSegment::Close => out.close(),
            }
        }
        out
    }

    /// Whether (x, y) is inside the path (subpaths implicitly closed). Points
    /// on the path itself count as inside (§4.12.5.1.15).
    fn contains(&self, x: f32, y: f32, even_odd: bool) -> bool {
        let mut winding = 0i32;
        let mut on_path = false;
        let mut edge = |a: P, b: P| {
            let (ex, ey) = (b.0 - a.0, b.1 - a.1);
            let length = (ex * ex + ey * ey).sqrt();
            if !on_path && length > 0. {
                let (px, py) = (x - a.0, y - a.1);
                let within = px.min(x - b.0) <= 1e-4
                    && px.max(x - b.0) >= -1e-4
                    && py.min(y - b.1) <= 1e-4
                    && py.max(y - b.1) >= -1e-4;
                on_path = within && (ex * py - ey * px).abs() / length <= 1e-4;
            }
            if (a.1 <= y) != (b.1 <= y) {
                let cross_x = a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0);
                if cross_x > x {
                    winding += if b.1 > a.1 { 1 } else { -1 };
                }
            }
        };
        let (mut start, mut last) = ((0., 0.), (0., 0.));
        const STEPS: usize = 16;
        for seg in &self.segs {
            match *seg {
                Seg::Move(p) => {
                    edge(last, start);
                    start = p;
                    last = p;
                }
                Seg::Line(p) => {
                    edge(last, p);
                    last = p;
                }
                Seg::Quad(c, p) => {
                    let a = last;
                    for i in 1..=STEPS {
                        let s = i as f32 / STEPS as f32;
                        let u = 1. - s;
                        let q = (
                            u * u * a.0 + 2. * u * s * c.0 + s * s * p.0,
                            u * u * a.1 + 2. * u * s * c.1 + s * s * p.1,
                        );
                        edge(last, q);
                        last = q;
                    }
                }
                Seg::Cubic(c1, c2, p) => {
                    let a = last;
                    for i in 1..=STEPS {
                        let s = i as f32 / STEPS as f32;
                        let u = 1. - s;
                        let (w0, w1, w2, w3) =
                            (u * u * u, 3. * u * u * s, 3. * u * s * s, s * s * s);
                        let q = (
                            w0 * a.0 + w1 * c1.0 + w2 * c2.0 + w3 * p.0,
                            w0 * a.1 + w1 * c1.1 + w2 * c2.1 + w3 * p.1,
                        );
                        edge(last, q);
                        last = q;
                    }
                }
                Seg::Close => {
                    edge(last, start);
                    last = start;
                }
            }
        }
        edge(last, start);
        if on_path {
            return true;
        }
        if even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }

    /// Parses SVG path data (SVG 2 §9.3.9), keeping the segments before an error.
    pub(crate) fn from_svg(data: &str) -> Path {
        let mut path = Path::default();
        svg_path(data, &mut path);
        path
    }
}

/// Appends the commands of SVG path data to `path` (Path2D coordinates).
fn svg_path(data: &str, path: &mut Path) {
    let id = sk::Transform::identity();
    let bytes = data.as_bytes();
    let mut i = 0;
    let skip = |i: &mut usize, comma: bool| {
        let mut seen = false;
        while *i < bytes.len() {
            match bytes[*i] {
                b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' => *i += 1,
                b',' if comma && !seen => {
                    seen = true;
                    *i += 1
                }
                _ => break,
            }
        }
    };
    let number = |i: &mut usize| -> Option<f32> {
        skip(i, true);
        let start = *i;
        let mut j = *i;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        let digits = |j: &mut usize| {
            let s = *j;
            while *j < bytes.len() && bytes[*j].is_ascii_digit() {
                *j += 1;
            }
            *j > s
        };
        let mut any = digits(&mut j);
        if j < bytes.len() && bytes[j] == b'.' {
            j += 1;
            any |= digits(&mut j);
        }
        if !any {
            return None;
        }
        if j < bytes.len() && matches!(bytes[j], b'e' | b'E') {
            let mut k = j + 1;
            if k < bytes.len() && matches!(bytes[k], b'+' | b'-') {
                k += 1;
            }
            if digits(&mut k) {
                j = k;
            }
        }
        let value = data[start..j].parse().ok()?;
        *i = j;
        Some(value)
    };
    let flag = |i: &mut usize| -> Option<bool> {
        skip(i, true);
        let value = match bytes.get(*i)? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        *i += 1;
        Some(value)
    };
    let mut command = 0u8;
    let (mut cur, mut start): (P, P) = ((0., 0.), (0., 0.));
    let mut last_control: Option<(u8, P)> = None;
    loop {
        skip(&mut i, false);
        if i >= bytes.len() {
            return;
        }
        let pass_start = i;
        if bytes[i].is_ascii_alphabetic() {
            command = bytes[i];
            i += 1;
        } else if command == 0 || command.eq_ignore_ascii_case(&b'Z') {
            // Z takes no arguments, so a number after it is an error.
            return;
        } else if command == b'M' {
            command = b'L';
        } else if command == b'm' {
            command = b'l';
        }
        let relative = command.is_ascii_lowercase();
        let base = if relative { cur } else { (0., 0.) };
        let point = |i: &mut usize| -> Option<P> {
            let x = number(i)?;
            let y = number(i)?;
            Some((base.0 + x, base.1 + y))
        };
        let upper = command.to_ascii_uppercase();
        let ok = (|| -> Option<()> {
            match upper {
                b'M' => {
                    let p = point(&mut i)?;
                    path.move_to(p.0, p.1, &id);
                    cur = p;
                    start = p;
                    last_control = None;
                }
                b'L' => {
                    let p = point(&mut i)?;
                    path.line_to(p.0, p.1, &id);
                    cur = p;
                    last_control = None;
                }
                b'H' => {
                    let x = number(&mut i)? + base.0;
                    path.line_to(x, cur.1, &id);
                    cur.0 = x;
                    last_control = None;
                }
                b'V' => {
                    let y = number(&mut i)? + base.1;
                    path.line_to(cur.0, y, &id);
                    cur.1 = y;
                    last_control = None;
                }
                b'C' | b'S' => {
                    let c1 = if upper == b'C' {
                        point(&mut i)?
                    } else {
                        match last_control {
                            Some((b'C', c)) => (2. * cur.0 - c.0, 2. * cur.1 - c.1),
                            _ => cur,
                        }
                    };
                    let c2 = point(&mut i)?;
                    let p = point(&mut i)?;
                    path.cubic_to([c1.0, c1.1, c2.0, c2.1, p.0, p.1], &id);
                    cur = p;
                    last_control = Some((b'C', c2));
                }
                b'Q' | b'T' => {
                    let c = if upper == b'Q' {
                        point(&mut i)?
                    } else {
                        match last_control {
                            Some((b'Q', c)) => (2. * cur.0 - c.0, 2. * cur.1 - c.1),
                            _ => cur,
                        }
                    };
                    let p = point(&mut i)?;
                    path.quad_to(c.0, c.1, p.0, p.1, &id);
                    cur = p;
                    last_control = Some((b'Q', c));
                }
                b'A' => {
                    let rx = number(&mut i)?.abs();
                    let ry = number(&mut i)?.abs();
                    let rotation = number(&mut i)?.to_radians();
                    let large = flag(&mut i)?;
                    let sweep = flag(&mut i)?;
                    let p = point(&mut i)?;
                    svg_arc(path, cur, p, (rx, ry), rotation, large, sweep);
                    cur = p;
                    last_control = None;
                }
                b'Z' => {
                    path.close();
                    cur = start;
                    last_control = None;
                }
                _ => return None,
            }
            Some(())
        })();
        if ok.is_none() || i == pass_start {
            return;
        }
    }
}

/// An SVG elliptical arc from `from` to `to` (SVG 2 Appendix B.2.4).
fn svg_arc(path: &mut Path, from: P, to: P, r: P, rotation: f32, large: bool, sweep: bool) {
    let id = sk::Transform::identity();
    let (mut rx, mut ry) = r;
    if from == to {
        return;
    }
    if rx == 0. || ry == 0. {
        path.line_to(to.0, to.1, &id);
        return;
    }
    let (sin, cos) = rotation.sin_cos();
    let dx = (from.0 - to.0) / 2.;
    let dy = (from.1 - to.1) / 2.;
    let x1 = cos * dx + sin * dy;
    let y1 = -sin * dx + cos * dy;
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1. {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut coef = (num / den).max(0.).sqrt();
    if large == sweep {
        coef = -coef;
    }
    let cx1 = coef * rx * y1 / ry;
    let cy1 = -coef * ry * x1 / rx;
    let cx = cos * cx1 - sin * cy1 + (from.0 + to.0) / 2.;
    let cy = sin * cx1 + cos * cy1 + (from.1 + to.1) / 2.;
    let angle = |ux: f32, uy: f32| uy.atan2(ux);
    let start = angle((x1 - cx1) / rx, (y1 - cy1) / ry);
    let end = angle((-x1 - cx1) / rx, (-y1 - cy1) / ry);
    let mut delta = end - start;
    const TAU: f32 = std::f32::consts::TAU;
    if sweep && delta < 0. {
        delta += TAU;
    } else if !sweep && delta > 0. {
        delta -= TAU;
    }
    path.ellipse(
        [cx, cy, rx, ry, rotation, start, start + delta],
        !sweep,
        &id,
    );
}

// ------------------------------------------------------------------ styles

/// A canvas gradient (`CanvasGradient`), shared with the script object.
#[derive(Debug)]
pub(crate) enum GradientKind {
    Linear([f32; 4]),
    Radial([f32; 6]),
    /// Painted with its first stop for now (tiny-skia has no sweep gradient).
    #[allow(dead_code)]
    Conic([f32; 3]),
}

#[derive(Debug)]
pub(crate) struct Gradient {
    pub kind: GradientKind,
    pub stops: Vec<(f32, [u8; 4])>,
}

impl Gradient {
    /// `addColorStop`: offsets are in 0..=1 (checked by the caller); stops at the
    /// same offset keep their insertion order.
    pub(crate) fn add_stop(&mut self, offset: f32, color: [u8; 4]) {
        let index = self.stops.partition_point(|(o, _)| *o <= offset);
        self.stops.insert(index, (offset, color));
    }
}

/// A `CanvasPattern`. `no-repeat` pads the image with a transparent border, so
/// the edge-extending pad mode paints nothing outside it; `repeat-x` and
/// `repeat-y` repeat on both axes and are masked to the tile's strip when
/// painted.
pub(crate) struct Pattern {
    pixmap: sk::Pixmap,
    repeat_x: bool,
    repeat_y: bool,
    pub transform: Cell<sk::Transform>,
}

impl Pattern {
    pub(crate) fn new(source: &sk::Pixmap, repeat_x: bool, repeat_y: bool) -> Option<Self> {
        let pixmap = if repeat_x || repeat_y {
            source.clone()
        } else {
            let mut padded = sk::Pixmap::new(source.width() + 2, source.height() + 2)?;
            padded.draw_pixmap(
                1,
                1,
                source.as_ref(),
                &sk::PixmapPaint {
                    blend_mode: sk::BlendMode::Source,
                    ..Default::default()
                },
                sk::Transform::identity(),
                None,
            );
            padded
        };
        Some(Self {
            pixmap,
            repeat_x,
            repeat_y,
            transform: Cell::new(sk::Transform::identity()),
        })
    }
}

#[derive(Clone)]
pub(crate) enum Style {
    Color([u8; 4]),
    Gradient(Rc<RefCell<Gradient>>),
    Pattern(Rc<Pattern>),
}

impl Style {
    /// A representative color (text is painted with one color).
    fn color(&self) -> [u8; 4] {
        match self {
            Style::Color(color) => *color,
            Style::Gradient(gradient) => gradient
                .borrow()
                .stops
                .first()
                .map_or([0; 4], |(_, color)| *color),
            Style::Pattern(_) => [0, 0, 0, 255],
        }
    }
}

fn sk_color([r, g, b, a]: [u8; 4], alpha: f32) -> sk::Color {
    let mut color = sk::Color::from_rgba8(r, g, b, a);
    color.apply_opacity(alpha);
    color
}

/// Where a paint is used: the transform from the style's user space to the
/// output bitmap (`full`), the bitmap size, and storage for a style rendered
/// per pixel (a two-circle radial gradient), which the paint then borrows.
/// `bounds` is the shape's device-space bounds when known, so a style rendered
/// per pixel covers only that area.
struct Target<'s> {
    full: sk::Transform,
    size: (u32, u32),
    bounds: Option<sk::Rect>,
    scratch: &'s mut Option<sk::Pixmap>,
}

/// `paint` with a `'static` shader, or itself when it borrows a pattern image.
fn owned_paint(paint: sk::Paint<'_>) -> Result<sk::Paint<'static>, sk::Paint<'_>> {
    let shader = match paint.shader {
        sk::Shader::SolidColor(color) => sk::Shader::SolidColor(color),
        sk::Shader::LinearGradient(g) => sk::Shader::LinearGradient(g),
        sk::Shader::RadialGradient(g) => sk::Shader::RadialGradient(g),
        sk::Shader::Pattern(_) => return Err(paint),
    };
    Ok(sk::Paint {
        shader,
        blend_mode: paint.blend_mode,
        anti_alias: paint.anti_alias,
        force_hq_pipeline: paint.force_hq_pipeline,
    })
}

/// Paints a shape with the composite operator `blend` (see [`Context2d::draw`]).
fn composite(
    pixmap: &mut sk::Pixmap,
    clip: Option<&sk::Mask>,
    blend: sk::BlendMode,
    bounds: Option<sk::Rect>,
    f: impl FnOnce(&mut sk::Pixmap, Option<&sk::Mask>, sk::BlendMode, sk::Transform),
) {
    let bounded = !matches!(
        blend,
        sk::BlendMode::Clear
            | sk::BlendMode::Source
            | sk::BlendMode::SourceIn
            | sk::BlendMode::SourceOut
            | sk::BlendMode::DestinationIn
            | sk::BlendMode::DestinationAtop
    );
    let id = sk::Transform::identity();
    if bounded {
        return f(pixmap, clip, blend, id);
    }
    let region = shape_region(bounds, pixmap.width(), pixmap.height());
    if let Some(region) = region {
        let Some(mut layer) = sk::Pixmap::new(region.width(), region.height()) else {
            return;
        };
        let (x, y) = (region.x(), region.y());
        let offset = sk::Transform::from_translate(-x as f32, -y as f32);
        f(&mut layer, None, sk::BlendMode::SourceOver, offset);
        let paint = sk::PixmapPaint {
            opacity: 1.,
            blend_mode: blend,
            quality: sk::FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(x, y, layer.as_ref(), &paint, id, clip);
    }
    clear_outside(pixmap, region, clip);
}

/// The device pixels a shape with device bounds `bounds` can touch (one pixel
/// of antialiasing included) within a `width` x `height` bitmap: the whole
/// bitmap without bounds, None when the shape lies outside it.
fn shape_region(bounds: Option<sk::Rect>, width: u32, height: u32) -> Option<sk::IntRect> {
    let full = sk::IntRect::from_xywh(0, 0, width.max(1), height.max(1))?;
    match bounds {
        None => Some(full),
        Some(bounds) => bounds.outset(1., 1.)?.round_out()?.intersect(&full),
    }
}

/// Zeroes the pixels outside `region` (all of them for None), weighted by the
/// clip coverage: what an unbounded composite operator leaves where the source
/// is transparent.
fn clear_outside(pixmap: &mut sk::Pixmap, region: Option<sk::IntRect>, clip: Option<&sk::Mask>) {
    let width = pixmap.width() as usize;
    let (x0, y0, x1, y1) = region.map_or((0, 0, 0, 0), |r| {
        (
            r.left() as usize,
            r.top() as usize,
            r.right() as usize,
            r.bottom() as usize,
        )
    });
    let clip = clip.map(|mask| mask.data());
    let transparent = sk::PremultipliedColorU8::TRANSPARENT;
    for (row, line) in pixmap.pixels_mut().chunks_mut(width).enumerate() {
        let spans: [(usize, usize); 2] = if row >= y0 && row < y1 {
            [(0, x0), (x1, width)]
        } else {
            [(0, width), (0, 0)]
        };
        for (start, end) in spans {
            let Some(pixels) = line.get_mut(start..end) else {
                continue;
            };
            let Some(clip) = clip else {
                pixels.fill(transparent);
                continue;
            };
            let coverage = &clip[row * width + start..row * width + end];
            for (pixel, &c) in pixels.iter_mut().zip(coverage) {
                if c == 0 {
                    continue;
                }
                let k = 255 - u16::from(c);
                let scale = |v: u8| ((u16::from(v) * k + 127) / 255) as u8;
                *pixel = sk::PremultipliedColorU8::from_rgba(
                    scale(pixel.red()),
                    scale(pixel.green()),
                    scale(pixel.blue()),
                    scale(pixel.alpha()),
                )
                .unwrap_or(transparent);
            }
        }
    }
}

/// The paint of `style` with its user space mapped by `ts`; `None` paints nothing.
fn paint<'a>(
    style: &'a Style,
    alpha: f32,
    blend: sk::BlendMode,
    ts: sk::Transform,
    target: Target<'a>,
) -> Option<sk::Paint<'a>> {
    let shader = match style {
        Style::Color(color) => sk::Shader::SolidColor(sk_color(*color, alpha)),
        Style::Gradient(gradient) => {
            let gradient = gradient.borrow();
            let stops = &gradient.stops;
            let (_, first) = *stops.first()?;
            let mut shader = if stops.len() == 1 {
                sk::Shader::SolidColor(sk_color(first, 1.))
            } else {
                let list = |map: &dyn Fn(f32) -> f32| {
                    stops
                        .iter()
                        .map(|(offset, color)| {
                            sk::GradientStop::new(map(*offset), sk_color(*color, 1.))
                        })
                        .collect::<Vec<_>>()
                };
                match gradient.kind {
                    GradientKind::Linear([x0, y0, x1, y1]) => {
                        if x0 == x1 && y0 == y1 {
                            return None;
                        }
                        sk::LinearGradient::new(
                            sk::Point::from_xy(x0, y0),
                            sk::Point::from_xy(x1, y1),
                            list(&|o| o),
                            sk::SpreadMode::Pad,
                            ts,
                        )?
                    }
                    GradientKind::Radial([x0, y0, r0, x1, y1, r1]) => {
                        if x0 == x1 && y0 == y1 && r0 == r1 {
                            return None;
                        }
                        if x0 == x1 && y0 == y1 {
                            // Concentric: offset o lies at radius r0 + o (r1 - r0),
                            // measured against the larger circle; a shrinking
                            // gradient lists its stops outside in.
                            let radius = r0.max(r1);
                            let map = |o: f32| (r0 + o * (r1 - r0)) / radius;
                            let mut stops = list(&map);
                            if r0 > r1 {
                                stops.reverse();
                            }
                            sk::RadialGradient::new(
                                sk::Point::from_xy(x0, y0),
                                sk::Point::from_xy(x1, y1),
                                radius,
                                stops,
                                sk::SpreadMode::Pad,
                                ts,
                            )?
                        } else if r0 == 0. {
                            // A focal gradient: tiny-skia's two-point form starts
                            // from a point.
                            sk::RadialGradient::new(
                                sk::Point::from_xy(x0, y0),
                                sk::Point::from_xy(x1, y1),
                                r1,
                                list(&|o| o),
                                sk::SpreadMode::Pad,
                                ts,
                            )?
                        } else {
                            // Two circles with distinct centers: rendered per
                            // output pixel, then painted as a device-space image.
                            let inverse = target.full.invert()?;
                            let (width, height) = target.size;
                            // Only the pixels the shape can touch.
                            let region = shape_region(target.bounds, width, height)
                                .or_else(|| sk::IntRect::from_xywh(0, 0, 1, 1))?;
                            let image = two_circle_gradient(
                                stops,
                                [x0, y0, r0, x1, y1, r1],
                                inverse,
                                region,
                            )?;
                            let scratch = target.scratch;
                            let image = scratch.insert(image);
                            sk::Pattern::new(
                                image.as_ref(),
                                sk::SpreadMode::Pad,
                                sk::FilterQuality::Nearest,
                                1.,
                                ts.pre_concat(inverse)
                                    .pre_translate(region.x() as f32, region.y() as f32),
                            )
                        }
                    }
                    GradientKind::Conic(_) => sk::Shader::SolidColor(sk_color(first, 1.)),
                }
            };
            shader.apply_opacity(alpha);
            shader
        }
        Style::Pattern(pattern) if pattern.repeat_x != pattern.repeat_y => {
            // One repeated axis: rendered into a device-space image of the
            // shape's pixels, masked to the strip the repeated tile covers.
            let inverse = target.full.invert()?;
            let (width, height) = target.size;
            let region = shape_region(target.bounds, width, height)
                .or_else(|| sk::IntRect::from_xywh(0, 0, 1, 1))?;
            let image = single_axis_pattern(pattern, alpha, target.full, region)?;
            let image = target.scratch.insert(image);
            sk::Pattern::new(
                image.as_ref(),
                sk::SpreadMode::Pad,
                sk::FilterQuality::Nearest,
                1.,
                ts.pre_concat(inverse)
                    .pre_translate(region.x() as f32, region.y() as f32),
            )
        }
        Style::Pattern(pattern) => {
            let repeat = pattern.repeat_x;
            let offset = if repeat { 0. } else { -1. };
            let local = ts
                .pre_concat(pattern.transform.get())
                .pre_translate(offset, offset);
            sk::Pattern::new(
                pattern.pixmap.as_ref(),
                if repeat {
                    sk::SpreadMode::Repeat
                } else {
                    sk::SpreadMode::Pad
                },
                sk::FilterQuality::Bilinear,
                alpha,
                local,
            )
        }
    };
    Some(sk::Paint {
        shader,
        blend_mode: blend,
        anti_alias: true,
        force_hq_pipeline: false,
    })
}

/// A `repeat-x` or `repeat-y` pattern painted over the device pixels of
/// `region` (`full` maps the pattern's user space to device space): the tile
/// repeats along one axis only, so pixels outside its strip stay transparent.
fn single_axis_pattern(
    pattern: &Pattern,
    alpha: f32,
    full: sk::Transform,
    region: sk::IntRect,
) -> Option<sk::Pixmap> {
    let to_device = full.pre_concat(pattern.transform.get());
    let to_pattern = to_device.invert()?;
    let offset = sk::Transform::from_translate(-region.x() as f32, -region.y() as f32);
    let to_image = offset.pre_concat(to_device);
    let mut image = sk::Pixmap::new(region.width(), region.height())?;
    let paint = sk::Paint {
        shader: sk::Pattern::new(
            pattern.pixmap.as_ref(),
            sk::SpreadMode::Repeat,
            sk::FilterQuality::Bilinear,
            alpha,
            to_image,
        ),
        ..Default::default()
    };
    let all = sk::Rect::from_xywh(0., 0., region.width() as f32, region.height() as f32)?;
    image.fill_rect(all, &paint, sk::Transform::identity(), None);
    // The strip in pattern space: the tile's extent across the repeated axis,
    // and along it the extent of the region mapped back to pattern space.
    let mut corners = [
        (region.left(), region.top()),
        (region.right(), region.top()),
        (region.left(), region.bottom()),
        (region.right(), region.bottom()),
    ]
    .map(|(x, y)| sk::Point::from_xy(x as f32, y as f32));
    to_pattern.map_points(&mut corners);
    let (tile_w, tile_h) = (
        pattern.pixmap.width() as f32,
        pattern.pixmap.height() as f32,
    );
    let strip = if pattern.repeat_x {
        let x0 = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min) - 1.;
        let x1 = corners
            .iter()
            .map(|p| p.x)
            .fold(f32::NEG_INFINITY, f32::max)
            + 1.;
        sk::Rect::from_ltrb(x0, 0., x1, tile_h)
    } else {
        let y0 = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min) - 1.;
        let y1 = corners
            .iter()
            .map(|p| p.y)
            .fold(f32::NEG_INFINITY, f32::max)
            + 1.;
        sk::Rect::from_ltrb(0., y0, tile_w, y1)
    };
    let mut mask = sk::Mask::new(region.width(), region.height())?;
    if let Some(strip) = strip {
        mask.fill_path(
            &sk::PathBuilder::from_rect(strip),
            sk::FillRule::Winding,
            true,
            to_image,
        );
    }
    image.apply_mask(&mask);
    Some(image)
}

/// The color of a gradient at offset `t` (clamped), interpolated between the
/// sorted `stops` in unpremultiplied RGBA.
fn stop_color(stops: &[(f32, [u8; 4])], t: f32) -> [f32; 4] {
    let to_f = |c: [u8; 4]| c.map(f32::from);
    let index = stops.partition_point(|(o, _)| *o <= t);
    if index == 0 {
        return to_f(stops[0].1);
    }
    if index == stops.len() {
        return to_f(stops[index - 1].1);
    }
    let (o0, c0) = stops[index - 1];
    let (o1, c1) = stops[index];
    let k = if o1 > o0 { (t - o0) / (o1 - o0) } else { 1. };
    let (c0, c1) = (to_f(c0), to_f(c1));
    std::array::from_fn(|i| c0[i] + (c1[i] - c0[i]) * k)
}

/// A radial gradient between two circles (HTML §4.12.5.1.10) rendered into an
/// image of the device pixels in `region`; `inverse` maps device pixels to
/// gradient space.
/// Each pixel takes the color of the largest ω with r(ω) >= 0 whose circle
/// passes through it, or stays transparent when there is none.
fn two_circle_gradient(
    stops: &[(f32, [u8; 4])],
    [x0, y0, r0, x1, y1, r1]: [f32; 6],
    inverse: sk::Transform,
    region: sk::IntRect,
) -> Option<sk::Pixmap> {
    let mut image = sk::Pixmap::new(region.width(), region.height())?;
    let (ox, oy) = (region.x() as f32, region.y() as f32);
    let (cdx, cdy, dr) = (f64::from(x1 - x0), f64::from(y1 - y0), f64::from(r1 - r0));
    let r0 = f64::from(r0);
    // |p - c(ω)|² = r(ω)²  =>  a ω² - 2 b ω + c = 0.
    let a = cdx * cdx + cdy * cdy - dr * dr;
    let w = image.width() as usize;
    let pixels = image.pixels_mut();
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let mut point =
            sk::Point::from_xy((index % w) as f32 + ox + 0.5, (index / w) as f32 + oy + 0.5);
        inverse.map_points(std::slice::from_mut(&mut point));
        let (px, py) = (f64::from(point.x - x0), f64::from(point.y - y0));
        let b = px * cdx + py * cdy + r0 * dr;
        let c = px * px + py * py - r0 * r0;
        let valid = |omega: f64| r0 + omega * dr >= 0.;
        let omega = if a.abs() < 1e-9 {
            (b.abs() > 1e-12)
                .then(|| c / (2. * b))
                .filter(|o| valid(*o))
        } else {
            let disc = b * b - a * c;
            if disc < 0. {
                None
            } else {
                let root = disc.sqrt();
                let (hi, lo) = {
                    let (p, q) = ((b + root) / a, (b - root) / a);
                    (p.max(q), p.min(q))
                };
                [hi, lo].into_iter().find(|o| valid(*o))
            }
        };
        let Some(omega) = omega else {
            continue;
        };
        let [r, g, b, alpha] = stop_color(stops, omega.clamp(0., 1.) as f32);
        let k = alpha / 255.;
        if let Some(color) = sk::PremultipliedColorU8::from_rgba(
            (r * k).round() as u8,
            (g * k).round() as u8,
            (b * k).round() as u8,
            alpha.round() as u8,
        ) {
            *pixel = color;
        }
    }
    Some(image)
}

/// Parses a CSS color for `fillStyle`, `strokeStyle`, `shadowColor` and
/// `addColorStop`; `currentcolor` is black (no element style is consulted).
pub(crate) fn parse_color(text: &str) -> Option<[u8; 4]> {
    let mut parser = cssparser::Parser::new(text);
    let color = aero_style::values::Color::parse(&mut parser).ok()?;
    parser.expect_exhausted().ok()?;
    Some(color.resolve(aero_style::Rgba::BLACK).to_array())
}

/// The serialization of a color value (HTML §4.12.5.1.10): `#rrggbb` when
/// opaque, else `rgba(r, g, b, a)` with the shortest alpha that round-trips.
pub(crate) fn serialize_color([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    let alpha = if a == 0 {
        "0".to_owned()
    } else {
        (1..=3)
            .map(|digits| format!("{:.*}", digits, f32::from(a) / 255.))
            .find(|text| {
                text.parse::<f32>()
                    .is_ok_and(|v| (v * 255.).round() as u8 == a)
            })
            .unwrap_or_else(|| format!("{:.3}", f32::from(a) / 255.))
    };
    let alpha = if alpha.contains('.') {
        alpha.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        alpha
    };
    format!("rgba({r}, {g}, {b}, {alpha})")
}

/// A resolved `font` value.
#[derive(Clone, Debug)]
pub(crate) struct Font {
    face: super::Face,
    size: f32,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            face: super::Face::Sans,
            size: 10.,
        }
    }
}

/// Parses the `font` attribute's value as the CSS `font` shorthand, with
/// relative sizes resolved against `parent_size` (the canvas element's font
/// size, or the default 10px). CSS-wide keywords and `var()` are not allowed.
/// Returns the font and its serialization (the `font` getter's value).
pub(crate) fn parse_font(text: &str, parent_size: f32) -> Option<(Font, String)> {
    use aero_style::{DeclValue, LonghandId};
    let declarations = aero_style::parse_declaration_str("font", text).ok()?;
    let mut winners: [Option<&DeclValue>; LonghandId::COUNT] = [None; LonghandId::COUNT];
    for declaration in &declarations {
        if !matches!(declaration.value, DeclValue::Value(_)) {
            return None;
        }
        winners[declaration.id as usize] = Some(&declaration.value);
    }
    let mut parent = aero_style::ComputedStyle::initial();
    parent.font_size = if parent_size.is_finite() && parent_size > 0. {
        parent_size
    } else {
        10.
    };
    let style = aero_style::computed::compute(
        &winners,
        &[],
        &parent,
        aero_style::computed::ComputeContext {
            root_font_size: 16.,
            viewport_width: 1280.,
            viewport_height: 720.,
            is_root: false,
        },
    );
    let font = Font {
        face: super::Face::for_style(&style),
        size: style.font_size,
    };
    Some((font, serialize_font(&style)))
}

/// The `font` getter's serialization: the shorthand's non-initial style,
/// variant and weight, then the size in px and the family list (CSS Fonts 4
/// §6.1, without line-height, which canvas fonts ignore).
fn serialize_font(style: &aero_style::ComputedStyle) -> String {
    use aero_style::{FontFamily, FontStyle, FontVariantCaps};
    let mut parts = Vec::new();
    if style.font_style != FontStyle::Normal {
        parts.push(style.font_style.as_str().to_owned());
    }
    if style.font_variant_caps == FontVariantCaps::SmallCaps {
        parts.push("small-caps".to_owned());
    }
    match style.font_weight {
        400 => {}
        700 => parts.push("bold".to_owned()),
        weight => parts.push(weight.to_string()),
    }
    let size = style.font_size;
    parts.push(if size.fract() == 0. {
        format!("{size}px")
    } else {
        format!("{}px", (size * 1000.).round() / 1000.)
    });
    let families = style
        .font_family
        .iter()
        .map(|family| match family {
            FontFamily::Named(name) => {
                let plain = !name.is_empty()
                    && !name.starts_with(|c: char| c.is_ascii_digit() || c == '-')
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
                if plain {
                    name.clone()
                } else {
                    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
                }
            }
            generic => generic.name().to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    parts.push(families);
    parts.join(" ")
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Align {
    #[default]
    Start,
    End,
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Baseline {
    Top,
    Hanging,
    Middle,
    #[default]
    Alphabetic,
    Ideographic,
    Bottom,
}

/// The drawing state (§4.12.5.1.2) the context needs for rasterization.
#[derive(Clone)]
pub(crate) struct State {
    pub transform: sk::Transform,
    pub fill: Style,
    pub stroke: Style,
    pub line_width: f32,
    pub cap: sk::LineCap,
    pub join: sk::LineJoin,
    pub miter: f32,
    pub dash: Vec<f32>,
    pub dash_offset: f32,
    pub alpha: f32,
    pub blend: sk::BlendMode,
    pub smoothing: bool,
    pub font: Font,
    pub align: Align,
    pub baseline: Baseline,
    pub rtl: bool,
    clip: Option<Arc<sk::Mask>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            transform: sk::Transform::identity(),
            fill: Style::Color([0, 0, 0, 255]),
            stroke: Style::Color([0, 0, 0, 255]),
            line_width: 1.,
            cap: sk::LineCap::Butt,
            join: sk::LineJoin::Miter,
            miter: 10.,
            dash: Vec::new(),
            dash_offset: 0.,
            alpha: 1.,
            blend: sk::BlendMode::SourceOver,
            smoothing: true,
            font: Font::default(),
            align: Align::Start,
            baseline: Baseline::Alphabetic,
            rtl: false,
            clip: None,
        }
    }
}

/// `globalCompositeOperation` keywords.
pub(crate) fn blend_mode(name: &str) -> Option<sk::BlendMode> {
    use sk::BlendMode as B;
    Some(match name {
        "source-over" => B::SourceOver,
        "source-in" => B::SourceIn,
        "source-out" => B::SourceOut,
        "source-atop" => B::SourceAtop,
        "destination-over" => B::DestinationOver,
        "destination-in" => B::DestinationIn,
        "destination-out" => B::DestinationOut,
        "destination-atop" => B::DestinationAtop,
        "lighter" | "plus-lighter" => B::Plus,
        "copy" => B::Source,
        "xor" => B::Xor,
        "multiply" => B::Multiply,
        "screen" => B::Screen,
        "overlay" => B::Overlay,
        "darken" => B::Darken,
        "lighten" => B::Lighten,
        "color-dodge" => B::ColorDodge,
        "color-burn" => B::ColorBurn,
        "hard-light" => B::HardLight,
        "soft-light" => B::SoftLight,
        "difference" => B::Difference,
        "exclusion" => B::Exclusion,
        "hue" => B::Hue,
        "saturation" => B::Saturation,
        "color" => B::Color,
        "luminosity" => B::Luminosity,
        _ => return None,
    })
}

/// `measureText` results, in `TextMetrics` attribute order.
pub(crate) type TextMetrics = [f32; 12];

// ------------------------------------------------------------------ context

/// A 2D rendering context: drawing state, the state stack and the default path.
pub(crate) struct Context2d {
    pub surface: Arc<SharedSurface>,
    pub state: State,
    stack: Vec<State>,
    pub path: Path,
    width: u32,
    height: u32,
}

impl Context2d {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            surface: Arc::new(SharedSurface::new(width, height)),
            state: State::default(),
            stack: Vec::new(),
            path: Path::default(),
            width,
            height,
        }
    }

    /// Resets the bitmap (to transparent black at the new size), the drawing
    /// state, the state stack and the path, as setting `width`/`height` does.
    pub(crate) fn reset(&mut self, width: u32, height: u32) {
        let surface = match self.surface.settled() {
            // A snapshot layout holds still needs the old bitmap's pixels.
            Some(surface) if surface.copy_queued => {
                drop(surface);
                self.surface.ready()
            }
            // Otherwise queued drawing is lost with the old bitmap.
            surface => surface,
        };
        if let Some(mut surface) = surface {
            let scheduled = surface.scheduled;
            let issued = std::mem::take(&mut surface.issued);
            *surface = Surface::new(width, height);
            surface.scheduled = scheduled;
            surface.issued = issued;
        }
        bump_generation();
        self.width = width;
        self.height = height;
        self.state = State::default();
        self.stack.clear();
        self.path.clear();
    }

    pub(crate) fn save(&mut self) {
        // The stack is bounded so a runaway save() loop cannot exhaust memory.
        if self.stack.len() < 1 << 16 {
            self.stack.push(self.state.clone());
        }
    }

    pub(crate) fn restore(&mut self) {
        if let Some(state) = self.stack.pop() {
            self.state = state;
        }
    }

    pub(crate) fn set_transform(&mut self, m: [f32; 6]) {
        self.state.transform = sk::Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]);
    }

    #[cfg(test)]
    pub(crate) fn transform(&mut self, m: [f32; 6]) {
        let t = sk::Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]);
        self.state.transform = self.state.transform.pre_concat(t);
    }

    /// The context's default path and the transform its new points take.
    pub(crate) fn path_mut(&mut self) -> (&mut Path, sk::Transform) {
        (&mut self.path, self.state.transform)
    }

    /// The path to draw in bitmap coordinates: the default path, or a Path2D
    /// transformed by the current transform.
    fn device_path(&self, path: Option<&Path>) -> Option<sk::Path> {
        match path {
            Some(path) => path.transformed(&self.state.transform).to_sk(),
            None => self.path.to_sk(),
        }
    }

    /// Runs `f` on the bitmap with the current clip, ignoring the composite
    /// operator (for `clearRect` and `putImageData`).
    fn draw_raw(&self, f: impl FnOnce(&mut sk::Pixmap, Option<&sk::Mask>)) {
        let Some(mut surface) = self.surface.ready() else {
            return;
        };
        if let Some(pixmap) = surface.pixmap_mut() {
            f(pixmap, self.state.clip.as_deref());
        }
    }

    /// Draws with the current composite operator: `f` paints the shape onto
    /// the pixmap it is given, with the clip and blend mode it is given.
    ///
    /// The spec composites a shape as an infinite transparent layer within the
    /// clip (§4.12.5.1.19), so operators that change the destination where the
    /// source is transparent also clear outside the shape. For those, `f`
    /// paints with source-over onto a transparent layer covering the shape's
    /// device `bounds` (the whole bitmap without bounds), placed by the device
    /// offset it is given (identity otherwise), and that layer is composited
    /// within the clip. Every such operator gives transparent black for a
    /// transparent source, so pixels outside the layer are zeroed.
    fn draw(
        &self,
        bounds: Option<sk::Rect>,
        f: impl FnOnce(&mut sk::Pixmap, Option<&sk::Mask>, sk::BlendMode, sk::Transform),
    ) {
        let blend = self.state.blend;
        self.draw_raw(|pixmap, clip| composite(pixmap, clip, blend, bounds, f));
    }

    /// [`Self::draw`] with `paint`, on the raster thread when the paint owns
    /// its shader (patterns borrow their image and draw in place). `f` gets
    /// the paint with the blend mode to use.
    fn draw_paint(
        &self,
        bounds: Option<sk::Rect>,
        paint: sk::Paint<'_>,
        f: impl FnOnce(&mut sk::Pixmap, Option<&sk::Mask>, sk::Transform, &sk::Paint) + Send + 'static,
    ) {
        match owned_paint(paint) {
            Ok(mut paint) => self.draw_owned(bounds, move |pixmap, clip, blend, offset| {
                paint.blend_mode = blend;
                f(pixmap, clip, offset, &paint)
            }),
            Err(mut paint) => self.draw(bounds, |pixmap, clip, blend, offset| {
                paint.blend_mode = blend;
                f(pixmap, clip, offset, &paint)
            }),
        }
    }

    /// [`Self::draw`] on the raster thread, for `f` owning what it draws.
    fn draw_owned(
        &self,
        bounds: Option<sk::Rect>,
        f: impl FnOnce(&mut sk::Pixmap, Option<&sk::Mask>, sk::BlendMode, sk::Transform)
        + Send
        + 'static,
    ) {
        let blend = self.state.blend;
        let clip = self.state.clip.clone();
        self.surface.defer(Box::new(move |pixmap| {
            composite(pixmap, clip.as_deref(), blend, bounds, f)
        }));
    }

    /// Where a style used under the current transform paints.
    fn target<'s>(
        &self,
        scratch: &'s mut Option<sk::Pixmap>,
        bounds: Option<sk::Rect>,
    ) -> Target<'s> {
        Target {
            full: self.state.transform,
            size: (self.width, self.height),
            bounds,
            scratch,
        }
    }

    pub(crate) fn fill(&mut self, path: Option<&Path>, even_odd: bool) {
        let Some(device) = self.device_path(path) else {
            return;
        };
        let mut scratch = None;
        let s = &self.state;
        let bounds = Some(device.bounds());
        let target = self.target(&mut scratch, bounds);
        let Some(paint) = paint(&s.fill, s.alpha, s.blend, s.transform, target) else {
            return;
        };
        let rule = fill_rule(even_odd);
        self.draw_paint(bounds, paint, move |pixmap, clip, offset, paint| {
            pixmap.fill_path(&device, paint, rule, offset, clip)
        });
    }

    fn sk_stroke(&self) -> Option<sk::Stroke> {
        let s = &self.state;
        let dash = if s.dash.is_empty() {
            None
        } else {
            Some(sk::StrokeDash::new(s.dash.clone(), s.dash_offset)?)
        };
        Some(sk::Stroke {
            width: s.line_width,
            miter_limit: s.miter,
            line_cap: s.cap,
            line_join: s.join,
            dash,
        })
    }

    /// The path to stroke in user space (the default path mapped back through the
    /// current transform).
    fn user_path(&self, path: Option<&Path>) -> Option<sk::Path> {
        match path {
            Some(path) => path.to_sk(),
            None => self.path.to_sk()?.transform(self.state.transform.invert()?),
        }
    }

    pub(crate) fn stroke(&mut self, path: Option<&Path>) {
        let Some(user) = self.user_path(path) else {
            return;
        };
        let Some(stroke) = self.sk_stroke() else {
            return;
        };
        let mut scratch = None;
        let s = &self.state;
        // Conservative device bounds: the path's bounds grown by the farthest a
        // miter join or square cap reaches.
        let reach = s.line_width / 2. * s.miter.max(std::f32::consts::SQRT_2);
        let bounds = user
            .bounds()
            .outset(reach, reach)
            .and_then(|r| r.transform(s.transform));
        let target = self.target(&mut scratch, bounds);
        let id = sk::Transform::identity();
        let Some(paint) = paint(&s.stroke, s.alpha, s.blend, id, target) else {
            return;
        };
        let transform = s.transform;
        self.draw_paint(bounds, paint, move |pixmap, clip, offset, paint| {
            pixmap.stroke_path(&user, paint, &stroke, offset.pre_concat(transform), clip)
        });
    }

    pub(crate) fn clip(&mut self, path: Option<&Path>, even_odd: bool) {
        let (width, height) = (self.width.max(1), self.height.max(1));
        let Some(mut mask) = self
            .state
            .clip
            .as_deref()
            .cloned()
            .or_else(|| sk::Mask::new(width, height))
        else {
            return;
        };
        match self.device_path(path) {
            Some(device) if self.state.clip.is_some() => mask.intersect_path(
                &device,
                fill_rule(even_odd),
                true,
                sk::Transform::identity(),
            ),
            Some(device) => mask.fill_path(
                &device,
                fill_rule(even_odd),
                true,
                sk::Transform::identity(),
            ),
            // An empty path clips everything away.
            None => mask.clear(),
        }
        self.state.clip = Some(Arc::new(mask));
    }

    fn rect_path(&self, x: f32, y: f32, w: f32, h: f32) -> Option<sk::Path> {
        let mut path = Path::default();
        path.rect(x, y, w, h, &sk::Transform::identity());
        path.to_sk()
    }

    /// `rect` in device space when the current transform maps it to an
    /// axis-aligned rectangle (no skew or rotation), for tiny-skia's
    /// rectangle fast path.
    fn device_rect(&self, rect: sk::Rect) -> Option<sk::Rect> {
        let t = self.state.transform;
        if t.has_skew() {
            return None;
        }
        let (x0, y0) = (rect.left() * t.sx + t.tx, rect.top() * t.sy + t.ty);
        let (x1, y1) = (rect.right() * t.sx + t.tx, rect.bottom() * t.sy + t.ty);
        sk::Rect::from_ltrb(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    pub(crate) fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0. || h == 0. {
            return;
        }
        if let Some(device) = sk::Rect::from_xywh(x.min(x + w), y.min(y + h), w.abs(), h.abs())
            .and_then(|r| self.device_rect(r))
        {
            let mut scratch = None;
            let s = &self.state;
            let target = self.target(&mut scratch, Some(device));
            let Some(paint) = paint(&s.fill, s.alpha, s.blend, s.transform, target) else {
                return;
            };
            self.draw_paint(Some(device), paint, move |pixmap, clip, offset, paint| {
                pixmap.fill_rect(device, paint, offset, clip)
            });
            return;
        }
        let Some(rect) = self.rect_path(x, y, w, h) else {
            return;
        };
        let mut scratch = None;
        let s = &self.state;
        let bounds = rect.bounds().transform(s.transform);
        let target = self.target(&mut scratch, bounds);
        let id = sk::Transform::identity();
        let Some(paint) = paint(&s.fill, s.alpha, s.blend, id, target) else {
            return;
        };
        let transform = s.transform;
        self.draw_paint(bounds, paint, move |pixmap, clip, offset, paint| {
            let ts = offset.pre_concat(transform);
            pixmap.fill_path(&rect, paint, sk::FillRule::Winding, ts, clip)
        });
    }

    pub(crate) fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let mut path = Path::default();
        let id = sk::Transform::identity();
        if w == 0. && h == 0. {
            return;
        }
        if w == 0. || h == 0. {
            // A degenerate rectangle strokes as a line.
            path.move_to(x, y, &id);
            path.line_to(x + w, y + h, &id);
        } else {
            path.rect(x, y, w, h, &id);
        }
        self.stroke(Some(&path));
    }

    pub(crate) fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0. || h == 0. {
            return;
        }
        if self.clear_aligned(x, y, w, h) {
            return;
        }
        let Some(rect) = self.rect_path(x, y, w, h) else {
            return;
        };
        let paint = sk::Paint {
            blend_mode: sk::BlendMode::Clear,
            anti_alias: true,
            ..Default::default()
        };
        let transform = self.state.transform;
        self.draw_raw(|pixmap, clip| {
            pixmap.fill_path(&rect, &paint, sk::FillRule::Winding, transform, clip)
        });
    }

    /// The `clearRect` fast path: with no clip and an axis-aligned transform
    /// that maps the rectangle onto whole pixels, zeroes those rows directly.
    /// False when the general path has to run.
    fn clear_aligned(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        let t = self.state.transform;
        if self.state.clip.is_some() || t.kx != 0. || t.ky != 0. {
            return false;
        }
        let (width, height) = (self.width as f32, self.height as f32);
        let span = |a: f32, b: f32, limit: f32| {
            let (lo, hi) = (a.min(b).clamp(0., limit), a.max(b).clamp(0., limit));
            let whole = |v: f32| (v - v.round()).abs() < 1e-3;
            (lo.is_finite() && hi.is_finite() && whole(lo) && whole(hi))
                .then(|| (lo.round() as usize, hi.round() as usize))
        };
        let Some((x0, x1)) = span(t.sx * x + t.tx, t.sx * (x + w) + t.tx, width) else {
            return false;
        };
        let Some((y0, y1)) = span(t.sy * y + t.ty, t.sy * (y + h) + t.ty, height) else {
            return false;
        };
        if x0 == x1 || y0 == y1 {
            return true;
        }
        self.surface.defer(Box::new(move |pixmap| {
            let stride = pixmap.width() as usize * 4;
            let height = pixmap.height() as usize;
            let (y0, y1) = (y0.min(height), y1.min(height));
            let (x0, x1) = (
                x0.min(pixmap.width() as usize),
                x1.min(pixmap.width() as usize),
            );
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let data = pixmap.data_mut();
            if x0 == 0 && x1 * 4 == stride {
                data[y0 * stride..y1 * stride].fill(0);
            } else {
                for row in y0..y1 {
                    data[row * stride + x0 * 4..row * stride + x1 * 4].fill(0);
                }
            }
        }));
        true
    }

    /// Ascent, descent and baseline shift (from the alphabetic baseline down to
    /// the `textBaseline` line) of the current font.
    fn font_metrics(&self) -> (f32, f32, f32) {
        let font = &self.state.font;
        let (ascent, descent) = super::text::font(font.face.font_id()).line_metrics(font.size);
        // `top`, `middle` and `bottom` use the em square (HTML §4.12.5.1.11),
        // split between ascent and descent in the font's proportions.
        let em_ascent = font.size * ascent / (ascent + descent).max(f32::EPSILON);
        let em_descent = font.size - em_ascent;
        let shift = match self.state.baseline {
            Baseline::Top => -em_ascent,
            Baseline::Hanging => -0.8 * ascent,
            Baseline::Middle => -(em_ascent - em_descent) / 2.,
            Baseline::Alphabetic => 0.,
            Baseline::Bottom => em_descent,
            Baseline::Ideographic => descent,
        };
        (ascent, descent, shift)
    }

    /// The horizontal offset of the text's left edge from the anchor point.
    fn align_offset(&self, width: f32) -> f32 {
        let rtl = self.state.rtl;
        match self.state.align {
            Align::Left => 0.,
            Align::Start if !rtl => 0.,
            Align::End if rtl => 0.,
            Align::Center => -width / 2.,
            _ => -width,
        }
    }

    pub(crate) fn measure_text(&self, text: &str) -> TextMetrics {
        let font = &self.state.font;
        let text = spaces(text);
        let width = if text.is_empty() {
            0.
        } else {
            super::text::shape(&text, font.face, font.size).width
        };
        let (ascent, descent, shift) = self.font_metrics();
        let left = -self.align_offset(width);
        let em_ascent = font.size * ascent / (ascent + descent).max(f32::EPSILON);
        [
            width,
            left,
            width - left,
            ascent + shift,
            descent - shift,
            ascent + shift,
            descent - shift,
            em_ascent + shift,
            font.size - em_ascent - shift,
            0.8 * ascent + shift,
            shift,
            shift - descent,
        ]
    }

    /// `fillText`/`strokeText`: glyph coverage painted with the style's color.
    pub(crate) fn fill_text(&mut self, text: &str, x: f32, y: f32, max: Option<f32>, stroke: bool) {
        let text = spaces(text);
        let font = self.state.font.clone();
        if text.is_empty() || font.size <= 0. || max.is_some_and(|max| max <= 0.) {
            return;
        }
        let shaped = super::text::shape(&text, font.face, font.size);
        if shaped.glyphs.is_empty() {
            return;
        }
        let t = self.state.transform;
        let scale = (t.sx * t.sy - t.kx * t.ky).abs().sqrt();
        if !(scale.is_finite() && scale > 0.) {
            return;
        }
        let size = font.size * scale;
        // Glyph bitmaps at device size, placed on one coverage pixmap.
        let glyphs: Vec<_> = shaped
            .glyphs
            .iter()
            .map(|g| {
                let bitmap = super::text::glyph(g.font, g.id, size);
                let gx = (g.x * scale).round() as i32 + bitmap.left;
                let gy = (-g.y * scale).round() as i32 + bitmap.top;
                (bitmap, gx, gy)
            })
            .filter(|(bitmap, ..)| bitmap.width > 0 && bitmap.height > 0)
            .collect();
        let Some(left) = glyphs.iter().map(|g| g.1).min() else {
            return;
        };
        let top = glyphs.iter().map(|g| g.2).min().unwrap_or(0);
        let right = glyphs
            .iter()
            .map(|g| g.1 + g.0.width as i32)
            .max()
            .unwrap_or(left);
        let bottom = glyphs
            .iter()
            .map(|g| g.2 + g.0.height as i32)
            .max()
            .unwrap_or(top);
        let (w, h) = ((right - left) as u32, (bottom - top) as u32);
        if u64::from(w) * u64::from(h) > MAX_PIXELS {
            return;
        }
        let Some(mut coverage) = sk::Pixmap::new(w.max(1), h.max(1)) else {
            return;
        };
        let style = if stroke {
            &self.state.stroke
        } else {
            &self.state.fill
        };
        // A gradient or pattern paints through the glyph coverage, so the
        // coverage pixmap then holds only alpha.
        let solid = matches!(style, Style::Color(_));
        let [r, g, b, a] = if solid { style.color() } else { [255; 4] };
        let premultiply = |c: u8, k: u16| ((u16::from(c) * k + 127) / 255) as u8;
        {
            let pixels = coverage.pixels_mut();
            for (bitmap, gx, gy) in &glyphs {
                for row in 0..bitmap.height {
                    for col in 0..bitmap.width {
                        let k = bitmap.coverage[row * bitmap.width + col];
                        if k == 0 {
                            continue;
                        }
                        let px = (gx - left) as usize + col;
                        let py = (gy - top) as usize + row;
                        let index = py * w as usize + px;
                        let alpha = premultiply(a, u16::from(k));
                        let existing = pixels[index].alpha();
                        if alpha <= existing {
                            continue;
                        }
                        let k = u16::from(alpha);
                        if let Some(color) = sk::PremultipliedColorU8::from_rgba(
                            premultiply(r, k),
                            premultiply(g, k),
                            premultiply(b, k),
                            alpha,
                        ) {
                            pixels[index] = color;
                        }
                    }
                }
            }
        }
        let width = shaped.width;
        let squeeze = match max {
            Some(max) if width > max => max / width,
            _ => 1.,
        };
        let (_, _, shift) = self.font_metrics();
        let origin_x = x + self.align_offset(width * squeeze);
        let origin_y = y - shift;
        let placement = t
            .pre_translate(origin_x, origin_y)
            .pre_scale(squeeze / scale, 1. / scale);
        let translate_only = placement.sx == 1. && placement.sy == 1. && !placement.has_skew();
        let (dx, dy, placement) = if translate_only {
            // Snap unscaled text to whole pixels so it stays crisp.
            let tx = (placement.tx + left as f32).round();
            let ty = (placement.ty + top as f32).round();
            (0, 0, sk::Transform::from_translate(tx, ty))
        } else {
            (left, top, placement)
        };
        let mut glyphs_paint = sk::PixmapPaint {
            opacity: self.state.alpha,
            blend_mode: self.state.blend,
            quality: if translate_only {
                sk::FilterQuality::Nearest
            } else {
                sk::FilterQuality::Bilinear
            },
        };
        if solid {
            let bounds = sk::Rect::from_xywh(dx as f32, dy as f32, w as f32, h as f32)
                .and_then(|r| r.transform(placement));
            self.draw_owned(bounds, move |pixmap, clip, blend, offset| {
                glyphs_paint.blend_mode = blend;
                let ts = offset.pre_concat(placement);
                pixmap.draw_pixmap(dx, dy, coverage.as_ref(), &glyphs_paint, ts, clip)
            });
            return;
        }
        // The glyph coverage as a mask over the bitmap, filled with the style.
        let (bw, bh) = (self.width, self.height);
        let Some(mut layer) = sk::Pixmap::new(bw.max(1), bh.max(1)) else {
            return;
        };
        glyphs_paint.opacity = 1.;
        glyphs_paint.blend_mode = sk::BlendMode::SourceOver;
        layer.draw_pixmap(dx, dy, coverage.as_ref(), &glyphs_paint, placement, None);
        let glyph_mask = sk::Mask::from_pixmap(layer.as_ref(), sk::MaskType::Alpha);
        drop(layer);
        let mut scratch = None;
        let s = &self.state;
        let target = self.target(&mut scratch, None);
        let Some(mut fill) = paint(style, s.alpha, s.blend, s.transform, target) else {
            return;
        };
        let Some(rect) = sk::Rect::from_xywh(0., 0., bw as f32, bh as f32) else {
            return;
        };
        // Without bounds the layer is the whole bitmap, so no offset applies.
        self.draw(None, |pixmap, clip, blend, _| {
            let mut mask = glyph_mask;
            if let Some(clip) = clip {
                for (m, c) in mask.data_mut().iter_mut().zip(clip.data()) {
                    *m = ((u16::from(*m) * u16::from(*c) + 127) / 255) as u8;
                }
            }
            fill.blend_mode = blend;
            pixmap.fill_rect(rect, &fill, sk::Transform::identity(), Some(&mask));
        });
    }

    pub(crate) fn is_point_in_path(
        &self,
        path: Option<&Path>,
        x: f32,
        y: f32,
        even_odd: bool,
    ) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        match path {
            Some(path) => path
                .transformed(&self.state.transform)
                .contains(x, y, even_odd),
            None => self.path.contains(x, y, even_odd),
        }
    }

    pub(crate) fn is_point_in_stroke(&self, path: Option<&Path>, x: f32, y: f32) -> bool {
        if !(x.is_finite() && y.is_finite()) {
            return false;
        }
        let Some(user) = self.user_path(path) else {
            return false;
        };
        let Some(mut stroke) = self.sk_stroke() else {
            return false;
        };
        stroke.width = stroke.width.max(f32::EPSILON);
        let Some(outline) = user.stroke(&stroke, 1.) else {
            return false;
        };
        Path::from_sk(&outline)
            .transformed(&self.state.transform)
            .contains(x, y, false)
    }

    /// `drawImage` of `source` (premultiplied pixels): `src` and `dst` are
    /// (x, y, width, height) with non-negative source sizes.
    pub(crate) fn draw_image(&mut self, source: Arc<sk::Pixmap>, src: [f32; 4], dst: [f32; 4]) {
        let [mut sx, mut sy, mut sw, mut sh] = src;
        let [mut dx, mut dy, mut dw, mut dh] = dst;
        if sw < 0. {
            sx += sw;
            sw = -sw;
        }
        if sh < 0. {
            sy += sh;
            sh = -sh;
        }
        if dw < 0. {
            dx += dw;
            dw = -dw;
        }
        if dh < 0. {
            dy += dh;
            dh = -dh;
        }
        if sw == 0. || sh == 0. || dw == 0. || dh == 0. {
            return;
        }
        // Clip the source rectangle to the image, adjusting the destination.
        let (iw, ih) = (source.width() as f32, source.height() as f32);
        let (scale_x, scale_y) = (dw / sw, dh / sh);
        let (x0, y0) = (sx.max(0.), sy.max(0.));
        let (x1, y1) = ((sx + sw).min(iw), (sy + sh).min(ih));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        dx += (x0 - sx) * scale_x;
        dy += (y0 - sy) * scale_y;
        dw = (x1 - x0) * scale_x;
        dh = (y1 - y0) * scale_y;
        let local = sk::Transform::from_row(
            scale_x,
            0.,
            0.,
            scale_y,
            dx - x0 * scale_x,
            dy - y0 * scale_y,
        );
        let Some(rect) = sk::Rect::from_xywh(dx, dy, dw, dh) else {
            return;
        };
        // Without skew or rotation, draw the device rectangle directly (the
        // pattern then carries the whole transform).
        let device = self.device_rect(rect);
        let (rect, local, transform) = match device {
            Some(device) => (
                device,
                local.post_concat(self.state.transform),
                sk::Transform::identity(),
            ),
            None => (rect, local, self.state.transform),
        };
        let filter = if self.state.smoothing {
            sk::FilterQuality::Bilinear
        } else {
            sk::FilterQuality::Nearest
        };
        let alpha = self.state.alpha;
        let bounds = device.or_else(|| rect.transform(transform));
        self.draw_owned(bounds, move |pixmap, clip, blend, offset| {
            let shader = sk::Pattern::new(
                source.as_ref().as_ref(),
                sk::SpreadMode::Pad,
                filter,
                alpha,
                local,
            );
            let paint = sk::Paint {
                shader,
                blend_mode: blend,
                anti_alias: true,
                force_hq_pipeline: false,
            };
            pixmap.fill_rect(rect, &paint, offset.pre_concat(transform), clip)
        });
    }

    /// A cached premultiplied copy of the bitmap, for drawing it onto itself or
    /// another canvas.
    pub(crate) fn pixmap(&self) -> Option<Arc<sk::Pixmap>> {
        self.surface.pixmap_arc()
    }

    /// Runs `f` on the bitmap without copying it (`f` must not draw on this
    /// context); None without a bitmap.
    pub(crate) fn with_pixmap<R>(&self, f: impl FnOnce(&sk::Pixmap) -> R) -> Option<R> {
        Some(f(self.surface.ready()?.pixmap()?))
    }

    /// `getImageData`: unpremultiplied RGBA of the rectangle (outside pixels
    /// are transparent black). `out` holds `w * h * 4` bytes.
    pub(crate) fn get_image_data(&self, x: i64, y: i64, w: u32, h: u32, out: &mut [u8]) {
        let Some(surface) = self.surface.ready() else {
            return;
        };
        let Some(pixmap) = surface.pixmap() else {
            return;
        };
        let (pw, ph) = (i64::from(pixmap.width()), i64::from(pixmap.height()));
        let pixels = pixmap.pixels();
        for row in 0..i64::from(h) {
            let sy = y + row;
            if sy < 0 || sy >= ph {
                continue;
            }
            let (from, to) = (x.max(0), (x + i64::from(w)).min(pw));
            if from >= to {
                continue;
            }
            let src = &pixels[(sy * pw + from) as usize..(sy * pw + to) as usize];
            let start = ((row * i64::from(w) + (from - x)) * 4) as usize;
            let end = start + src.len() * 4;
            if let Some(out) = out.get_mut(start..end) {
                demultiply(src, out);
            }
        }
    }

    /// `putImageData` of `data` (`w` x `h` unpremultiplied RGBA) at (dx, dy),
    /// limited to the dirty rectangle (in image data coordinates).
    pub(crate) fn put_image_data(
        &mut self,
        data: &[u8],
        w: u32,
        h: u32,
        at: (i64, i64),
        dirty: [i64; 4],
    ) {
        let [mut x, mut y, mut dw, mut dh] = dirty;
        if dw < 0 {
            x += dw;
            dw = -dw;
        }
        if dh < 0 {
            y += dh;
            dh = -dh;
        }
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + dw).min(i64::from(w)), (y + dh).min(i64::from(h)));
        let Some(mut surface) = self.surface.ready() else {
            return;
        };
        let Some(pixmap) = surface.pixmap_mut() else {
            return;
        };
        let (pw, ph) = (i64::from(pixmap.width()), i64::from(pixmap.height()));
        let pixels = pixmap.pixels_mut();
        for row in y0..y1 {
            let ty = at.1 + row;
            if ty < 0 || ty >= ph {
                continue;
            }
            for col in x0..x1 {
                let tx = at.0 + col;
                if tx < 0 || tx >= pw {
                    continue;
                }
                let index = ((row * i64::from(w) + col) * 4) as usize;
                let Some(&[r, g, b, a]) = data.get(index..index + 4) else {
                    continue;
                };
                pixels[(ty * pw + tx) as usize] = sk::ColorU8::from_rgba(r, g, b, a).premultiply();
            }
        }
    }

    /// The bitmap encoded as PNG (`jpeg`: JPEG at `quality` over black), or
    /// `None` without a bitmap.
    pub(crate) fn encode(&self, jpeg: Option<f32>) -> Option<Vec<u8>> {
        use image::ImageEncoder as _;
        let surface = self.surface.ready()?;
        let pixmap = surface.pixmap()?;
        let mut rgba = vec![0; pixmap.data().len()];
        demultiply(pixmap.pixels(), &mut rgba);
        let mut out = Vec::new();
        match jpeg {
            Some(quality) => {
                let rgb: Vec<u8> = pixmap
                    .pixels()
                    .iter()
                    .flat_map(|p| [p.red(), p.green(), p.blue()])
                    .collect();
                let quality = (quality.clamp(0., 1.) * 100.).round().max(1.) as u8;
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
                    .write_image(
                        &rgb,
                        pixmap.width(),
                        pixmap.height(),
                        image::ExtendedColorType::Rgb8,
                    )
                    .ok()?;
            }
            None => image::codecs::png::PngEncoder::new(&mut out)
                .write_image(
                    &rgba,
                    pixmap.width(),
                    pixmap.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .ok()?,
        }
        Some(out)
    }
}

/// The text preparation algorithm's whitespace step: ASCII whitespace becomes
/// U+0020 SPACE (§4.12.5.1.4).
fn spaces(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_whitespace() { ' ' } else { c })
        .collect()
}

fn fill_rule(even_odd: bool) -> sk::FillRule {
    if even_odd {
        sk::FillRule::EvenOdd
    } else {
        sk::FillRule::Winding
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(ctx: &Context2d, x: u32, y: u32) -> [u8; 4] {
        let mut out = [0; 4];
        ctx.get_image_data(i64::from(x), i64::from(y), 1, 1, &mut out);
        out
    }

    #[test]
    fn deferred_drawing_applies_in_order_before_every_read() {
        let mut ctx = Context2d::new(8, 8);
        // Queued fills interleave with in-place operations (clearRect with a
        // transform skew takes the general path; putImageData writes pixels).
        ctx.state.fill = Style::Color([255, 0, 0, 255]);
        ctx.fill_rect(0., 0., 8., 8.);
        ctx.put_image_data(&[0, 255, 0, 255], 1, 1, (0, 0), [0, 0, 1, 1]);
        ctx.state.fill = Style::Color([0, 0, 255, 255]);
        ctx.fill_rect(1., 0., 1., 1.);
        assert_eq!(pixel(&ctx, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&ctx, 1, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(&ctx, 5, 5), [255, 0, 0, 255]);
        // Layout's snapshot sees the drawing queued before it, not after it,
        // and is the same object until something draws.
        ctx.fill_rect(5., 5., 1., 1.);
        let snapshot = ctx.surface.snapshot().unwrap();
        assert!(Arc::ptr_eq(&snapshot, &ctx.surface.snapshot().unwrap()));
        ctx.fill_rect(6., 6., 1., 1.);
        let image = snapshot.pixels().unwrap();
        assert_eq!(image.get_pixel(5, 5).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(6, 6).0, [255, 0, 0, 255]);
        let later = ctx.surface.snapshot().unwrap();
        assert_eq!(later.pixels().unwrap().get_pixel(6, 6).0, [0, 0, 255, 255]);
        // A snapshot taken before a reset keeps the old pixels.
        ctx.fill_rect(7., 7., 1., 1.);
        let before_reset = ctx.surface.snapshot().unwrap();
        ctx.reset(8, 8);
        assert_eq!(
            before_reset.pixels().unwrap().get_pixel(7, 7).0,
            [0, 0, 255, 255]
        );
        // So does one whose context is gone.
        let mut gone = Context2d::new(2, 2);
        gone.fill_rect(0., 0., 1., 1.);
        let orphan = gone.surface.snapshot().unwrap();
        drop(gone);
        assert_eq!(orphan.pixels().unwrap().get_pixel(0, 0).0, [0, 0, 0, 255]);
        ctx.state.fill = Style::Color([0, 0, 255, 255]);
        ctx.fill_rect(0., 0., 8., 8.);
        // Past the queue limit drawing applies in place, still in order.
        for i in 0..MAX_QUEUED + 10 {
            ctx.state.fill = Style::Color([(i % 256) as u8, 0, 0, 255]);
            ctx.fill_rect(2., 2., 1., 1.);
        }
        assert_eq!(
            pixel(&ctx, 2, 2),
            [((MAX_QUEUED + 9) % 256) as u8, 0, 0, 255]
        );
        // Resetting drops drawing still queued with the old bitmap.
        for _ in 0..100 {
            ctx.fill_rect(0., 0., 8., 8.);
        }
        ctx.reset(4, 4);
        assert_eq!(pixel(&ctx, 1, 1), [0; 4]);
        ctx.fill_rect(0., 0., 1., 1.);
        assert_eq!(pixel(&ctx, 0, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn fill_rect_honors_transform_and_clip() {
        let mut ctx = Context2d::new(20, 20);
        ctx.state.fill = Style::Color([255, 0, 0, 255]);
        ctx.translate_for_test(5., 5.);
        ctx.fill_rect(0., 0., 4., 4.);
        assert_eq!(pixel(&ctx, 6, 6), [255, 0, 0, 255]);
        assert_eq!(pixel(&ctx, 1, 1), [0; 4]);
        ctx.set_transform([1., 0., 0., 1., 0., 0.]);
        let id = sk::Transform::identity();
        ctx.path.rect(0., 0., 10., 20., &id);
        ctx.clip(None, false);
        ctx.path.clear();
        ctx.state.fill = Style::Color([0, 0, 255, 255]);
        ctx.fill_rect(0., 0., 20., 20.);
        assert_eq!(pixel(&ctx, 2, 2), [0, 0, 255, 255]);
        assert_eq!(pixel(&ctx, 15, 2), [0; 4]);
    }

    #[test]
    fn arcs_and_hit_testing() {
        let mut ctx = Context2d::new(40, 40);
        let (path, t) = ctx.path_mut();
        path.ellipse(
            [20., 20., 10., 10., 0., 0., std::f32::consts::TAU],
            false,
            &t,
        );
        assert!(ctx.is_point_in_path(None, 20., 20., false));
        assert!(!ctx.is_point_in_path(None, 2., 2., false));
        ctx.fill(None, false);
        assert_eq!(pixel(&ctx, 20, 20), [0, 0, 0, 255]);
        assert_eq!(pixel(&ctx, 2, 2), [0; 4]);
    }

    #[test]
    fn svg_path_data() {
        let path = Path::from_svg("M10 10h10v10H10z m 5 5 a 2 2 0 1 0 4 0");
        assert!(path.contains(12., 12., false));
        assert!(!path.contains(25., 25., false));
        // Numbers after Z are an error; parsing must stop rather than loop.
        let path = Path::from_svg("M0 0 L10 10 Z 5 5");
        assert!(!path.contains(20., 20., false));
    }

    #[test]
    fn colors_serialize() {
        assert_eq!(serialize_color(parse_color("red").unwrap()), "#ff0000");
        assert_eq!(
            serialize_color(parse_color("rgba(0, 0, 255, 0.5)").unwrap()),
            "rgba(0, 0, 255, 0.5)"
        );
        assert_eq!(serialize_color([1, 2, 3, 0]), "rgba(1, 2, 3, 0)");
        assert!(parse_color("nonsense").is_none());
        assert!(parse_color("red blue").is_none());
    }

    impl Context2d {
        fn translate_for_test(&mut self, x: f32, y: f32) {
            self.transform([1., 0., 0., 1., x, y]);
        }
    }
}
