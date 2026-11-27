//! WebGL natives (webgl.js) over the GLES backend in script/webgl.rs. Contexts
//! are numbered; GL object names pass through as numbers. Byte data arrives as
//! Uint8Array views (webgl.js views every ArrayBufferView that way), read in
//! place: nothing below runs script or collects garbage while it is borrowed.
use super::{Args, Backing, number_array, run, string_value};
use crate::script::webgl::{self as gl, Fns};
use mozjs::{
    context::{JSContext, RawJSContext},
    jsapi::{self, Value},
    jsval::{DoubleValue, JSVal, NullValue, UndefinedValue},
};
use resvg::tiny_skia as sk;
use std::ffi::c_void;

macro_rules! webgl_native {
    ($name:ident, |$cx:ident, $args:ident| $body:expr) => {
        pub(in crate::script) unsafe extern "C" fn $name(
            raw: *mut RawJSContext,
            argc: u32,
            vp: *mut Value,
        ) -> bool {
            // The body is safe code: each unsafe operation in it says so.
            #[allow(unused_variables)]
            let body = |$cx: &mut JSContext, $args: &Args| -> anyhow::Result<JSVal> { $body };
            // SAFETY: the VM calls natives with a valid context and arguments.
            unsafe { run(raw, argc, vp, body) }
        }
    };
}

/// The context id in argument 0.
fn context(args: &Args) -> anyhow::Result<usize> {
    let id = args.num(0);
    anyhow::ensure!(id.is_finite() && id >= 0., "expected a WebGL context");
    Ok(id as usize)
}

fn int(args: &Args, i: u32) -> i32 {
    let v = args.num(i);
    if v.is_finite() { v as i64 as i32 } else { 0 }
}

fn uint(args: &Args, i: u32) -> u32 {
    let v = args.num(i);
    if v.is_finite() { v as i64 as u32 } else { 0 }
}

/// The Uint8Array argument `i` as bytes, or None when it is not one.
unsafe fn bytes<'a>(args: &Args, i: u32) -> Option<&'a mut [u8]> {
    let value = args.value(i);
    if !value.is_object() {
        return None;
    }
    let (mut length, mut shared, mut data) = (0usize, false, std::ptr::null_mut());
    unsafe {
        let object =
            jsapi::JS_GetObjectAsUint8Array(value.to_object(), &mut length, &mut shared, &mut data);
        if object.is_null() {
            return None;
        }
        if length == 0 || data.is_null() {
            return Some(&mut []);
        }
        Some(std::slice::from_raw_parts_mut(data, length))
    }
}

/// A NUL-terminated copy of string argument `i`.
fn c_string(cx: &JSContext, args: &Args, i: u32) -> anyhow::Result<Vec<u8>> {
    let mut text = args.string(cx, i)?.into_bytes();
    text.retain(|b| *b != 0);
    text.push(0);
    Ok(text)
}

/// Runs `f` in context `id`, failing for a lost context.
fn with<R>(id: usize, f: impl FnOnce(&Fns, u32) -> R) -> anyhow::Result<R> {
    gl::with_context(id, f).ok_or_else(|| anyhow::anyhow!("the WebGL context is lost"))
}

// `webglOps()`: the names of the numeric calls, by op number.
webgl_native!(webgl_ops, |cx, args| {
    let names: Vec<JSVal> = gl::OPS
        .iter()
        .map(|name| unsafe { string_value(cx, name) })
        .collect::<anyhow::Result<_>>()?;
    let contents = jsapi::HandleValueArray {
        length_: names.len(),
        elements_: names.as_ptr(),
    };
    // SAFETY: the strings are rooted by the native's frame until stored.
    unsafe {
        let array = mozjs::rust::wrappers2::NewArrayObject(cx, &contents);
        anyhow::ensure!(!array.is_null(), "out of memory");
        Ok(mozjs::jsval::ObjectValue(array))
    }
});

// `webglCreate(canvas, width, height, alpha, depth, stencil, premultipliedAlpha,
// preserveDrawingBuffer)`: a context id, or null when none can be made.
webgl_native!(webgl_create, |cx, args| {
    let node = {
        let value = args.value(0);
        if value.is_int32() {
            let handle = u32::try_from(value.to_int32()).unwrap_or(u32::MAX);
            crate::script::host::with_agent(|agent| agent.node(handle)).ok()
        } else {
            None
        }
    };
    let attributes = gl::Attributes {
        alpha: args.flag(3),
        depth: args.flag(4),
        stencil: args.flag(5),
        premultiplied_alpha: args.flag(6),
        preserve_drawing_buffer: args.flag(7),
    };
    Ok(
        match gl::create(node, uint(args, 1), uint(args, 2), attributes) {
            Some(id) => DoubleValue(id as f64),
            None => NullValue(),
        },
    )
});

// `webglCall(id, op, ...args)`: numeric call `op` (see `gl::OPS`).
webgl_native!(webgl_call, |cx, args| {
    let id = context(args)?;
    let op = uint(args, 1) as usize;
    let count = args.call.argc_.saturating_sub(2).min(12);
    let mut values = [0f64; 12];
    for (i, value) in values.iter_mut().enumerate().take(count as usize) {
        // Booleans (colorMask, depthMask, vertexAttribPointer's normalized)
        // and null count as numbers, as WebGL's argument conversion does.
        let raw = args.value(i as u32 + 2);
        *value = if raw.is_boolean() {
            f64::from(u8::from(raw.to_boolean()))
        } else if raw.is_null() {
            0.
        } else {
            args.num(i as u32 + 2)
        };
    }
    Ok(DoubleValue(gl::call(id, op, &values[..count as usize])))
});

// `webglResize(id, width, height)`.
webgl_native!(webgl_resize, |cx, args| {
    gl::resize(context(args)?, uint(args, 1), uint(args, 2));
    Ok(UndefinedValue())
});

// `webglSize(id)`: [width, height] of the drawing buffer.
webgl_native!(webgl_size, |cx, args| {
    let (width, height) = gl::size(context(args)?);
    unsafe { number_array(cx, &[width as f32, height as f32]) }
});

// `webglGen(id, kind)`: a new object name of `kind` (0 buffer, 1 texture,
// 2 framebuffer, 3 renderbuffer, 4 vertex array, 5 query, 6 sampler, 7
// transform feedback).
webgl_native!(webgl_gen, |cx, args| {
    let kind = uint(args, 1);
    let name = with(context(args)?, |fns, _| {
        let mut name = 0u32;
        let generate = match kind {
            0 => fns.GenBuffers,
            1 => fns.GenTextures,
            2 => fns.GenFramebuffers,
            3 => fns.GenRenderbuffers,
            4 => fns.GenVertexArrays,
            5 => fns.GenQueries,
            6 => fns.GenSamplers,
            _ => fns.GenTransformFeedbacks,
        };
        // SAFETY: the context is current; one name is written.
        unsafe { generate(1, &mut name) };
        name
    })?;
    Ok(DoubleValue(f64::from(name)))
});

// `webglDelete(id, kind, name)` (kinds as for `webglGen`).
webgl_native!(webgl_delete, |cx, args| {
    let (kind, name) = (uint(args, 1), uint(args, 2));
    with(context(args)?, |fns, _| {
        let delete = match kind {
            0 => fns.DeleteBuffers,
            1 => fns.DeleteTextures,
            2 => fns.DeleteFramebuffers,
            3 => fns.DeleteRenderbuffers,
            4 => fns.DeleteVertexArrays,
            5 => fns.DeleteQueries,
            6 => fns.DeleteSamplers,
            _ => fns.DeleteTransformFeedbacks,
        };
        // SAFETY: the context is current; one name is read.
        unsafe { delete(1, &name) };
    })?;
    Ok(UndefinedValue())
});

// `webglShaderSource(id, shader, source)`.
webgl_native!(webgl_shader_source, |cx, args| {
    let shader = uint(args, 1);
    let source = args.string(cx, 2)?;
    with(context(args)?, |fns, _| {
        let pointer = source.as_ptr();
        let length = source.len() as i32;
        // SAFETY: one source of `length` bytes.
        unsafe { (fns.ShaderSource)(shader, 1, &pointer, &length) };
    })?;
    Ok(UndefinedValue())
});

// `webglInfoLog(id, program, name)`: the info log of a program (when
// `program`) or shader.
webgl_native!(webgl_info_log, |cx, args| {
    let (program, name) = (args.flag(1), uint(args, 2));
    let log = with(context(args)?, |fns, _| {
        let mut length = 0i32;
        // SAFETY: INFO_LOG_LENGTH is one integer; the log fits the buffer.
        unsafe {
            if program {
                (fns.GetProgramiv)(name, 0x8B84, &mut length);
            } else {
                (fns.GetShaderiv)(name, 0x8B84, &mut length);
            }
            let mut log = vec![0u8; length.max(1) as usize];
            let mut written = 0i32;
            if program {
                (fns.GetProgramInfoLog)(name, log.len() as i32, &mut written, log.as_mut_ptr());
            } else {
                (fns.GetShaderInfoLog)(name, log.len() as i32, &mut written, log.as_mut_ptr());
            }
            log.truncate(written.max(0) as usize);
            String::from_utf8_lossy(&log).into_owned()
        }
    })?;
    unsafe { string_value(cx, &log) }
});

// `webglLocation(id, kind, program, name)`: an attribute (kind 0) or uniform
// (1) location, or a uniform block index (2).
webgl_native!(webgl_location, |cx, args| {
    let (kind, program) = (uint(args, 1), uint(args, 2));
    let name = c_string(cx, args, 3)?;
    let location = with(context(args)?, |fns, _| {
        // SAFETY: `name` is NUL-terminated.
        unsafe {
            match kind {
                0 => f64::from((fns.GetAttribLocation)(program, name.as_ptr())),
                1 => f64::from((fns.GetUniformLocation)(program, name.as_ptr())),
                _ => f64::from((fns.GetUniformBlockIndex)(program, name.as_ptr())),
            }
        }
    })?;
    Ok(DoubleValue(location))
});

// `webglBindAttribLocation(id, program, index, name)`.
webgl_native!(webgl_bind_attrib_location, |cx, args| {
    let (program, index) = (uint(args, 1), uint(args, 2));
    let name = c_string(cx, args, 3)?;
    with(context(args)?, |fns, _| unsafe {
        (fns.BindAttribLocation)(program, index, name.as_ptr())
    })?;
    Ok(UndefinedValue())
});

// `webglActiveInfo(id, uniform, program, index)`: [size, type, name] of an
// active uniform (or attribute), or null.
webgl_native!(webgl_active_info, |cx, args| {
    let (uniform, program, index) = (args.flag(1), uint(args, 2), uint(args, 3));
    let info = with(context(args)?, |fns, _| {
        let mut name = vec![0u8; 512];
        let (mut length, mut size, mut kind) = (0i32, 0i32, 0u32);
        // SAFETY: the name buffer holds 512 bytes.
        unsafe {
            let get = if uniform {
                fns.GetActiveUniform
            } else {
                fns.GetActiveAttrib
            };
            get(
                program,
                index,
                512,
                &mut length,
                &mut size,
                &mut kind,
                name.as_mut_ptr(),
            );
        }
        name.truncate(length.max(0) as usize);
        (kind != 0).then(|| (size, kind, String::from_utf8_lossy(&name).into_owned()))
    })?;
    let Some((size, kind, name)) = info else {
        return Ok(NullValue());
    };
    let values = [
        DoubleValue(f64::from(size)),
        DoubleValue(f64::from(kind)),
        unsafe { string_value(cx, &name)? },
    ];
    let contents = jsapi::HandleValueArray {
        length_: values.len(),
        elements_: values.as_ptr(),
    };
    // SAFETY: the values are rooted by the native's frame until stored.
    unsafe {
        let array = mozjs::rust::wrappers2::NewArrayObject(cx, &contents);
        anyhow::ensure!(!array.is_null(), "out of memory");
        Ok(mozjs::jsval::ObjectValue(array))
    }
});

// `webglGet(id, what, a, b, c, count)`: `count` values of a GLES query
// (see below), a number when `count` is 1 and an array otherwise.
webgl_native!(webgl_get, |cx, args| {
    let what = uint(args, 1);
    let (a, b, c) = (uint(args, 2), uint(args, 3), uint(args, 4));
    let count = (uint(args, 5) as usize).clamp(1, 64);
    // Lists of implementation-dependent length are not WebGL parameters.
    const LISTS: [u32; 3] = [0x86A3, 0x87FF, 0x8DF8];
    if what <= 2 && LISTS.contains(&a) {
        return Ok(DoubleValue(0.));
    }
    let values = with(context(args)?, |fns, _| {
        // Room for the largest single result (a mat4 uniform), whatever
        // `count` the caller asked for.
        let room = count.max(16);
        let mut ints = vec![0i32; room];
        let mut floats = vec![0f32; room];
        let mut flags = vec![0u8; room];
        // SAFETY: no query writes more than `room` values.
        unsafe {
            match what {
                0 => (fns.GetIntegerv)(a, ints.as_mut_ptr()),
                1 => (fns.GetFloatv)(a, floats.as_mut_ptr()),
                2 => (fns.GetBooleanv)(a, flags.as_mut_ptr()),
                3 => (fns.GetShaderiv)(a, b, ints.as_mut_ptr()),
                4 => (fns.GetProgramiv)(a, b, ints.as_mut_ptr()),
                5 => (fns.GetBufferParameteriv)(a, b, ints.as_mut_ptr()),
                6 => (fns.GetRenderbufferParameteriv)(a, b, ints.as_mut_ptr()),
                7 => (fns.GetTexParameteriv)(a, b, ints.as_mut_ptr()),
                8 => (fns.GetTexParameterfv)(a, b, floats.as_mut_ptr()),
                9 => (fns.GetFramebufferAttachmentParameteriv)(a, b, c, ints.as_mut_ptr()),
                10 => (fns.GetVertexAttribiv)(a, b, ints.as_mut_ptr()),
                11 => (fns.GetVertexAttribfv)(a, b, floats.as_mut_ptr()),
                12 => (fns.GetIntegeri_v)(a, b, ints.as_mut_ptr()),
                13 => (fns.GetActiveUniformBlockiv)(a, b, c, ints.as_mut_ptr()),
                14 => (fns.GetQueryObjectuiv)(a, b, ints.as_mut_ptr().cast()),
                15 => (fns.GetSamplerParameteriv)(a, b, ints.as_mut_ptr()),
                16 => (fns.GetInternalformativ)(a, b, c, count as i32, ints.as_mut_ptr()),
                17 => {
                    let mut range = [0i32; 2];
                    let mut precision = 0;
                    (fns.GetShaderPrecisionFormat)(a, b, range.as_mut_ptr(), &mut precision);
                    ints[..3.min(count)]
                        .copy_from_slice(&[range[0], range[1], precision][..3.min(count)]);
                }
                18 => (fns.GetUniformfv)(a, b as i32, floats.as_mut_ptr()),
                _ => (fns.GetUniformiv)(a, b as i32, ints.as_mut_ptr()),
            }
        }
        match what {
            1 | 8 | 11 | 18 => floats[..count]
                .iter()
                .map(|v| *v as f64)
                .collect::<Vec<f64>>(),
            2 => flags[..count].iter().map(|v| f64::from(*v)).collect(),
            14 => ints[..count].iter().map(|v| f64::from(*v as u32)).collect(),
            _ => ints[..count].iter().map(|v| f64::from(*v)).collect(),
        }
    })?;
    if count == 1 {
        return Ok(DoubleValue(values[0]));
    }
    let values: Vec<f32> = values.iter().map(|v| *v as f32).collect();
    unsafe { number_array(cx, &values) }
});

// `webglString(id, name, index)`: a GLES string (`index` < 0: glGetString),
// or null.
webgl_native!(webgl_string, |cx, args| {
    let (name, index) = (uint(args, 1), args.num(2));
    let text = with(context(args)?, |fns, _| {
        // SAFETY: GLES returns NUL-terminated static strings or null.
        unsafe {
            let pointer = if index < 0. {
                (fns.GetString)(name)
            } else {
                (fns.GetStringi)(name, index as u32)
            };
            (!pointer.is_null()).then(|| {
                std::ffi::CStr::from_ptr(pointer.cast())
                    .to_string_lossy()
                    .into_owned()
            })
        }
    })?;
    match text {
        Some(text) => unsafe { string_value(cx, &text) },
        None => Ok(NullValue()),
    }
});

// `webglBufferData(id, target, data | size, usage)`.
webgl_native!(webgl_buffer_data, |cx, args| {
    let (target, usage) = (uint(args, 1), uint(args, 3));
    let data = unsafe { bytes(args, 2) };
    let size = args.num(2);
    with(context(args)?, |fns, _| unsafe {
        match data {
            Some(data) => {
                (fns.BufferData)(target, data.len() as isize, data.as_ptr().cast(), usage)
            }
            None => (fns.BufferData)(target, size.max(0.) as isize, std::ptr::null(), usage),
        }
    })?;
    Ok(UndefinedValue())
});

// `webglBufferSubData(id, target, offset, data)`.
webgl_native!(webgl_buffer_sub_data, |cx, args| {
    let (target, offset) = (uint(args, 1), args.num(2) as isize);
    let Some(data) = (unsafe { bytes(args, 3) }) else {
        anyhow::bail!("bufferSubData: expected buffer data");
    };
    with(context(args)?, |fns, _| unsafe {
        (fns.BufferSubData)(target, offset, data.len() as isize, data.as_ptr().cast())
    })?;
    Ok(UndefinedValue())
});

/// WebGL 1 unsized float formats as the sized ones GLES 3 needs.
fn sized_format(internal: i32, format: u32, kind: u32) -> (i32, u32) {
    const FLOAT: u32 = 0x1406;
    const HALF_FLOAT: u32 = 0x140B;
    const HALF_FLOAT_OES: u32 = 0x8D61;
    let kind = if kind == HALF_FLOAT_OES {
        HALF_FLOAT
    } else {
        kind
    };
    let internal = match (internal as u32, format, kind) {
        (0x1908, 0x1908, FLOAT) => 0x8814,      // RGBA32F
        (0x1907, 0x1907, FLOAT) => 0x8815,      // RGB32F
        (0x1908, 0x1908, HALF_FLOAT) => 0x881A, // RGBA16F
        (0x1907, 0x1907, HALF_FLOAT) => 0x881B, // RGB16F
        // WEBGL_depth_texture's unsized depth formats.
        (0x1902, 0x1902, 0x1403) => 0x81A5, // DEPTH_COMPONENT16
        (0x1902, 0x1902, 0x1405) => 0x81A6, // DEPTH_COMPONENT24
        (0x84F9, 0x84F9, 0x84FA) => 0x88F0, // DEPTH24_STENCIL8
        _ => internal as u32,
    };
    (internal as i32, kind)
}

/// Bytes per pixel of `format` and `kind` in client memory (16, the
/// largest, for combinations GLES does not have).
fn pixel_bytes(format: u32, kind: u32) -> usize {
    let packed = match kind {
        0x8363 | 0x8033 | 0x8034 => Some(2), // UNSIGNED_SHORT_5_6_5, _4_4_4_4, _5_5_5_1
        0x8368 | 0x8C3B | 0x8C3E | 0x84FA => Some(4), // _2_10_10_10_REV, 10F_11F_11F_REV, 5_9_9_9_REV, UNSIGNED_INT_24_8
        0x8DAD => Some(8),                            // FLOAT_32_UNSIGNED_INT_24_8_REV
        _ => None,
    };
    if let Some(bytes) = packed {
        return bytes;
    }
    let size = match kind {
        0x1400 | 0x1401 => 1,                   // BYTE, UNSIGNED_BYTE
        0x1402 | 0x1403 | 0x140B | 0x8D61 => 2, // SHORT, UNSIGNED_SHORT, HALF_FLOAT(_OES)
        0x1404..=0x1406 => 4,                   // INT, UNSIGNED_INT, FLOAT
        _ => return 16,
    };
    let components = match format {
        0x1908 | 0x8D99 | 0x8C42 => 4, // RGBA, RGBA_INTEGER, SRGB_ALPHA
        0x1907 | 0x8D98 | 0x8C40 => 3, // RGB, RGB_INTEGER, SRGB
        0x190A | 0x8227 | 0x8228 | 0x84F9 => 2, // LUMINANCE_ALPHA, RG, RG_INTEGER, DEPTH_STENCIL
        _ => 1,
    };
    size * components
}

/// An upper bound of the client memory bytes a pixel transfer of `width` x
/// `height` x `depth` pixels touches, given the pixel store state of the
/// current context (the unpack state when `unpack`, else the pack state).
///
/// # Safety
/// The context must be current.
unsafe fn transfer_size(
    fns: &gl::Fns,
    unpack: bool,
    [width, height, depth]: [i32; 3],
    format: u32,
    kind: u32,
) -> usize {
    let get = |pname: u32| {
        let mut value = 0;
        // SAFETY: the caller made the context current.
        unsafe { (fns.GetIntegerv)(pname, &mut value) };
        value.max(0) as usize
    };
    let (alignment, row_length, skip_rows, skip_pixels) = if unpack {
        (get(0x0CF5), get(0x0CF2), get(0x0CF3), get(0x0CF4))
    } else {
        (get(0x0D05), get(0x0D02), get(0x0D03), get(0x0D04))
    };
    let (image_height, skip_images) = if unpack {
        (get(0x806E), get(0x806D))
    } else {
        (0, 0)
    };
    let [width, height, depth] = [width, height, depth].map(|n| n.max(0) as usize);
    let bytes = pixel_bytes(format, kind);
    let row_pixels = if row_length > 0 { row_length } else { width };
    let alignment = alignment.max(1);
    let row = (row_pixels * bytes).div_ceil(alignment) * alignment;
    let rows = if image_height > 0 {
        image_height
    } else {
        height
    };
    (skip_images + depth)
        .saturating_mul(rows)
        .saturating_add(skip_rows)
        .saturating_mul(row)
        .saturating_add(skip_pixels * bytes)
        .saturating_add(row)
}

/// The buffer bound to `binding` (PIXEL_PACK_BUFFER_BINDING and the like).
///
/// # Safety
/// The context must be current.
unsafe fn bound_buffer(fns: &gl::Fns, binding: u32) -> i32 {
    let mut name = 0;
    // SAFETY: the caller made the context current.
    unsafe { (fns.GetIntegerv)(binding, &mut name) };
    name
}

// `webglTexImage(id, fn, data, ...args)`: fn 0 texImage2D(target, level,
// internal, width, height, border, format, type), 1 texSubImage2D(target, level,
// x, y, width, height, format, type), 2 texImage3D(target, level, internal,
// width, height, depth, border, format, type), 3 texSubImage3D(target, level, x,
// y, z, width, height, depth, format, type), 4 compressedTexImage2D(target,
// level, internal, width, height, border), 5 compressedTexSubImage2D(target,
// level, x, y, width, height, format). `data` is a Uint8Array, null, or an
// offset into the bound pixel unpack buffer.
webgl_native!(webgl_tex_image, |cx, args| {
    let function = uint(args, 1);
    let data = unsafe { bytes(args, 2) };
    let offset = data.is_none() && args.value(2).is_number();
    let size = data.as_ref().map_or(0, |data| data.len() as i32);
    let i = |n: u32| int(args, n + 3);
    let u = |n: u32| uint(args, n + 3);
    // The extent and client format of the uncompressed calls.
    let extent = match function {
        0 | 1 => Some(([i(3), i(4), 1], u(6), u(7))),
        2 => Some(([i(3), i(4), i(5)], u(7), u(8))),
        3 => Some(([i(5), i(6), i(7)], u(8), u(9))),
        _ => None,
    };
    with(context(args)?, |fns, _| unsafe {
        // Client memory goes to GLES only with no unpack buffer bound, an
        // offset only with one (WebGL's INVALID_OPERATION cases do nothing).
        if (bound_buffer(fns, 0x88EF) != 0) != offset && (offset || data.is_some()) {
            return;
        }
        // Data shorter than the transfer reads is padded with zeros.
        let padded;
        let pointer: *const c_void = match (&data, extent) {
            (Some(data), Some((extent, format, kind)))
                if data.len() < transfer_size(fns, true, extent, format, kind) =>
            {
                let mut copy = data.to_vec();
                copy.resize(transfer_size(fns, true, extent, format, kind), 0);
                padded = copy;
                padded.as_ptr().cast()
            }
            (Some(data), _) => data.as_ptr().cast(),
            (None, _) if offset => args.num(2) as usize as *const c_void,
            (None, _) => std::ptr::null(),
        };
        match function {
            0 => {
                let (internal, kind) = sized_format(i(2), u(6), u(7));
                (fns.TexImage2D)(u(0), i(1), internal, i(3), i(4), i(5), u(6), kind, pointer)
            }
            1 => {
                let (_, kind) = sized_format(0, u(6), u(7));
                (fns.TexSubImage2D)(u(0), i(1), i(2), i(3), i(4), i(5), u(6), kind, pointer)
            }
            2 => (fns.TexImage3D)(
                u(0),
                i(1),
                i(2),
                i(3),
                i(4),
                i(5),
                i(6),
                u(7),
                u(8),
                pointer,
            ),
            3 => (fns.TexSubImage3D)(
                u(0),
                i(1),
                i(2),
                i(3),
                i(4),
                i(5),
                i(6),
                i(7),
                u(8),
                u(9),
                pointer,
            ),
            4 => (fns.CompressedTexImage2D)(u(0), i(1), u(2), i(3), i(4), i(5), size, pointer),
            _ => (fns.CompressedTexSubImage2D)(
                u(0),
                i(1),
                i(2),
                i(3),
                i(4),
                i(5),
                u(6),
                size,
                pointer,
            ),
        }
    })?;
    Ok(UndefinedValue())
});

/// The pixels of an image source (an image URL or a 2D canvas backing), not
/// premultiplied unless `premultiply`, top row first unless `flip`.
fn source_pixels(
    cx: &JSContext,
    args: &Args,
    i: u32,
    premultiply: bool,
    flip: bool,
) -> anyhow::Result<Option<(u32, u32, Vec<u8>)>> {
    let pixmap: Option<sk::Pixmap> = match args.backing(i) {
        Some(Backing::Context(entry)) => {
            let entry = entry
                .try_borrow()
                .map_err(|_| anyhow::anyhow!("canvas context in use"))?;
            entry.ctx.with_pixmap(|pixmap| pixmap.clone())
        }
        Some(_) => anyhow::bail!("expected an image source"),
        None if args.value(i).is_string() => {
            super::image(args.raw, &args.string(cx, i)?).map(|pixmap| (*pixmap).clone())
        }
        None => None,
    };
    let Some(pixmap) = pixmap else {
        return Ok(None);
    };
    let (width, height) = (pixmap.width(), pixmap.height());
    let row = width as usize * 4;
    let mut out = vec![0u8; row * height as usize];
    for (y, line) in pixmap.data().chunks_exact(row).enumerate() {
        let target = if flip { height as usize - 1 - y } else { y };
        let dest = &mut out[target * row..(target + 1) * row];
        for (o, p) in dest.chunks_exact_mut(4).zip(line.chunks_exact(4)) {
            let (r, g, b, a) = (p[0], p[1], p[2], p[3]);
            if premultiply || a == 255 || a == 0 {
                o.copy_from_slice(&[r, g, b, a]);
            } else {
                let un =
                    |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                o.copy_from_slice(&[un(r), un(g), un(b), a]);
            }
        }
    }
    Ok(Some((width, height, out)))
}

/// RGBA bytes as `format` (unsigned bytes per channel).
fn convert(rgba: Vec<u8>, format: u32) -> Vec<u8> {
    let pick = |channels: &[usize]| {
        rgba.chunks_exact(4)
            .flat_map(|p| channels.iter().map(move |c| p[*c]))
            .collect()
    };
    match format {
        0x1907 | 0x8C40 => pick(&[0, 1, 2]), // RGB, SRGB
        0x1909 | 0x1903 => pick(&[0]),       // LUMINANCE, RED
        0x190A | 0x8227 => pick(&[0, 3]),    // LUMINANCE_ALPHA, RG (approximate)
        0x1906 => pick(&[3]),                // ALPHA
        _ => rgba,
    }
}

// `webglTexImageSource(id, sub, source, target, level, internal | x, y, format,
// type, flipY, premultiply)`: texImage2D / texSubImage2D from an image source;
// [width, height] of the source, or null when it has no pixels.
webgl_native!(webgl_tex_image_source, |cx, args| {
    let sub = args.flag(1);
    let (target, level) = (uint(args, 3), int(args, 4));
    let (a, b) = (int(args, 5), int(args, 6));
    let (format, kind) = (uint(args, 7), uint(args, 8));
    let Some((width, height, rgba)) = source_pixels(cx, args, 2, args.flag(10), args.flag(9))?
    else {
        return Ok(NullValue());
    };
    let pixels = convert(rgba, format);
    let id = context(args)?;
    with(id, |fns, _| unsafe {
        let mut alignment = 0;
        let mut unpack = 0;
        (fns.GetIntegerv)(0x0CF5, &mut alignment); // UNPACK_ALIGNMENT
        (fns.GetIntegerv)(0x88EF, &mut unpack); // PIXEL_UNPACK_BUFFER_BINDING
        (fns.PixelStorei)(0x0CF5, 1);
        (fns.BindBuffer)(0x88EC, 0);
        let pointer = pixels.as_ptr().cast();
        if sub {
            (fns.TexSubImage2D)(
                target,
                level,
                a,
                b,
                width as i32,
                height as i32,
                format,
                kind,
                pointer,
            );
        } else {
            let (internal, kind) = sized_format(a, format, kind);
            (fns.TexImage2D)(
                target,
                level,
                internal,
                width as i32,
                height as i32,
                0,
                format,
                kind,
                pointer,
            );
        }
        (fns.PixelStorei)(0x0CF5, alignment);
        (fns.BindBuffer)(0x88EC, unpack as u32);
    })?;
    unsafe { number_array(cx, &[width as f32, height as f32]) }
});

// `webglUniform(id, kind, location, transpose, data)`: uniform*v with `data`
// (a Uint8Array view of the values). Kinds: 0-3 1fv-4fv, 4-7 1iv-4iv, 8-11
// 1uiv-4uiv, 12-14 Matrix2fv-Matrix4fv, 15 2x3, 16 3x2, 17 2x4, 18 4x2, 19 3x4,
// 20 4x3.
webgl_native!(webgl_uniform, |cx, args| {
    let kind = uint(args, 1) as usize;
    let (location, transpose) = (int(args, 2), u8::from(args.flag(3)));
    let Some(data) = (unsafe { bytes(args, 4) }) else {
        anyhow::bail!("uniform: expected values");
    };
    const WIDTHS: [usize; 21] = [
        1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 4, 9, 16, 6, 6, 8, 8, 12, 12,
    ];
    let width = *WIDTHS
        .get(kind)
        .ok_or_else(|| anyhow::anyhow!("bad uniform kind"))?;
    let count = (data.len() / 4 / width) as i32;
    if count == 0 {
        return Ok(UndefinedValue());
    }
    let p = data.as_ptr();
    with(context(args)?, |fns, _| unsafe {
        let f = p.cast::<f32>();
        let i = p.cast::<i32>();
        let u = p.cast::<u32>();
        match kind {
            0 => (fns.Uniform1fv)(location, count, f),
            1 => (fns.Uniform2fv)(location, count, f),
            2 => (fns.Uniform3fv)(location, count, f),
            3 => (fns.Uniform4fv)(location, count, f),
            4 => (fns.Uniform1iv)(location, count, i),
            5 => (fns.Uniform2iv)(location, count, i),
            6 => (fns.Uniform3iv)(location, count, i),
            7 => (fns.Uniform4iv)(location, count, i),
            8 => (fns.Uniform1uiv)(location, count, u),
            9 => (fns.Uniform2uiv)(location, count, u),
            10 => (fns.Uniform3uiv)(location, count, u),
            11 => (fns.Uniform4uiv)(location, count, u),
            12 => (fns.UniformMatrix2fv)(location, count, transpose, f),
            13 => (fns.UniformMatrix3fv)(location, count, transpose, f),
            14 => (fns.UniformMatrix4fv)(location, count, transpose, f),
            15 => (fns.UniformMatrix2x3fv)(location, count, transpose, f),
            16 => (fns.UniformMatrix3x2fv)(location, count, transpose, f),
            17 => (fns.UniformMatrix2x4fv)(location, count, transpose, f),
            18 => (fns.UniformMatrix4x2fv)(location, count, transpose, f),
            19 => (fns.UniformMatrix3x4fv)(location, count, transpose, f),
            _ => (fns.UniformMatrix4x3fv)(location, count, transpose, f),
        }
    })?;
    Ok(UndefinedValue())
});

// `webglReadPixels(id, x, y, width, height, format, type, data | offset)`.
webgl_native!(webgl_read_pixels, |cx, args| {
    let [x, y, w, h] = [1, 2, 3, 4].map(|i| int(args, i));
    let (format, kind) = (uint(args, 5), uint(args, 6));
    let data = unsafe { bytes(args, 7) };
    with(context(args)?, |fns, _| unsafe {
        let packing = bound_buffer(fns, 0x88ED) != 0;
        match data {
            // Read into memory sized for the pack state, then copy what fits.
            Some(data) if !packing => {
                let mut pixels = vec![0u8; transfer_size(fns, false, [w, h, 1], format, kind)];
                (fns.ReadPixels)(x, y, w, h, format, kind, pixels.as_mut_ptr().cast());
                let length = data.len().min(pixels.len());
                data[..length].copy_from_slice(&pixels[..length]);
            }
            None if packing => {
                let offset = args.num(7) as usize as *mut c_void;
                (fns.ReadPixels)(x, y, w, h, format, kind, offset);
            }
            // WebGL's INVALID_OPERATION cases do nothing.
            _ => {}
        }
    })?;
    Ok(UndefinedValue())
});

// `webglDrawBuffers(id, buffers)` (a Uint8Array view of GLenums).
webgl_native!(webgl_draw_buffers, |cx, args| {
    let Some(data) = (unsafe { bytes(args, 1) }) else {
        anyhow::bail!("drawBuffers: expected buffers");
    };
    let count = (data.len() / 4) as i32;
    let p = data.as_ptr().cast::<u32>();
    with(context(args)?, |fns, _| unsafe {
        (fns.DrawBuffers)(count, p)
    })?;
    Ok(UndefinedValue())
});

// `webglClearBuffer(id, kind, buffer, drawbuffer, data)`: clearBufferfv (kind
// 0), iv (1) or uiv (2).
webgl_native!(webgl_clear_buffer, |cx, args| {
    let (kind, buffer, index) = (uint(args, 1), uint(args, 2), int(args, 3));
    let Some(data) = (unsafe { bytes(args, 4) }) else {
        anyhow::bail!("clearBuffer: expected values");
    };
    // GLES reads four values for a color buffer.
    let mut values = [0u8; 16];
    let length = data.len().min(16);
    values[..length].copy_from_slice(&data[..length]);
    let p = values.as_ptr();
    let id = context(args)?;
    with(id, |fns, _| unsafe {
        match kind {
            0 => (fns.ClearBufferfv)(buffer, index, p.cast()),
            1 => (fns.ClearBufferiv)(buffer, index, p.cast()),
            _ => (fns.ClearBufferuiv)(buffer, index, p.cast()),
        }
    })?;
    gl::touch(id);
    Ok(UndefinedValue())
});

// `webglPixelStore(id, pname, value)`.
webgl_native!(webgl_pixel_store, |cx, args| {
    let (pname, value) = (uint(args, 1), int(args, 2));
    with(context(args)?, |fns, _| unsafe {
        (fns.PixelStorei)(pname, value)
    })?;
    Ok(UndefinedValue())
});
