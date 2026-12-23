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

/// Runs `f` with mutable access to context `id`, failing for a lost context.
fn with_mut<R>(id: usize, f: impl FnOnce(&Fns, &mut gl::Context) -> R) -> anyhow::Result<R> {
    gl::with_context_mut(id, f).ok_or_else(|| anyhow::anyhow!("the WebGL context is lost"))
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
    with_mut(context(args)?, |fns, ctx| {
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
        match kind {
            0 => ctx.on_delete_buffer(name),
            4 => ctx.on_delete_vertex_array(name),
            _ => {}
        }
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
            let mut log = vec![0u8; length.clamp(1, 1_048_576) as usize];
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

/// Maximum active uniform indices returned for one uniform block.
const MAX_UNIFORM_BLOCK_INDICES: usize = 65_536;
/// Maximum byte span of a single pixel transfer (256 MiB).
const MAX_TRANSFER_BYTES: usize = 256 * 1024 * 1024;

/// Allowlisted WebGL `glGetIntegerv` pnames (all write <= 4 ints).
fn allowed_get_integer(pname: u32) -> bool {
    matches!(
        pname,
        0x0BA2 // VIEWPORT (4)
            | 0x0B45 // CULL_FACE_MODE
            | 0x0B46 // FRONT_FACE
            | 0x0B74 // DEPTH_FUNC
            | 0x0B91 // STENCIL_CLEAR_VALUE
            | 0x0B92 // STENCIL_FUNC
            | 0x0B93 // STENCIL_VALUE_MASK
            | 0x0B94 // STENCIL_FAIL
            | 0x0B95 // STENCIL_PASS_DEPTH_FAIL
            | 0x0B96 // STENCIL_PASS_DEPTH_PASS
            | 0x0B97 // STENCIL_REF
            | 0x0B98 // STENCIL_WRITEMASK
            | 0x0C02 // READ_BUFFER
            | 0x0C10 // SCISSOR_BOX (4)
            | 0x0CF2 // UNPACK_ROW_LENGTH
            | 0x0CF3 // UNPACK_SKIP_ROWS
            | 0x0CF4 // UNPACK_SKIP_PIXELS
            | 0x0CF5 // UNPACK_ALIGNMENT
            | 0x0D02 // PACK_ROW_LENGTH
            | 0x0D03 // PACK_SKIP_ROWS
            | 0x0D04 // PACK_SKIP_PIXELS
            | 0x0D05 // PACK_ALIGNMENT
            | 0x0D33 // MAX_TEXTURE_SIZE
            | 0x0D3A // MAX_VIEWPORT_DIMS (2)
            | 0x0D50 // SUBPIXEL_BITS
            | 0x0D52 // RED_BITS
            | 0x0D53 // GREEN_BITS
            | 0x0D54 // BLUE_BITS
            | 0x0D55 // ALPHA_BITS
            | 0x0D56 // DEPTH_BITS
            | 0x0D57 // STENCIL_BITS
            | 0x8009 // BLEND_EQUATION_RGB
            | 0x8069 // TEXTURE_BINDING_2D
            | 0x806A // TEXTURE_BINDING_3D
            | 0x806D // UNPACK_SKIP_IMAGES
            | 0x806E // UNPACK_IMAGE_HEIGHT
            | 0x8073 // MAX_3D_TEXTURE_SIZE
            | 0x80A8 // SAMPLE_BUFFERS
            | 0x80A9 // SAMPLES
            | 0x80C8 // BLEND_DST_RGB
            | 0x80C9 // BLEND_SRC_RGB
            | 0x80CA // BLEND_DST_ALPHA
            | 0x80CB // BLEND_SRC_ALPHA
            | 0x80E8 // MAX_ELEMENTS_VERTICES
            | 0x80E9 // MAX_ELEMENTS_INDICES
            | 0x8192 // GENERATE_MIPMAP_HINT
            | 0x84E0 // ACTIVE_TEXTURE
            | 0x84E8 // MAX_RENDERBUFFER_SIZE
            | 0x8514 // TEXTURE_BINDING_CUBE_MAP
            | 0x851C // MAX_CUBE_MAP_TEXTURE_SIZE
            | 0x85B5 // VERTEX_ARRAY_BINDING
            | 0x8800 // STENCIL_BACK_FUNC
            | 0x8801 // STENCIL_BACK_FAIL
            | 0x8802 // STENCIL_BACK_PASS_DEPTH_FAIL
            | 0x8803 // STENCIL_BACK_PASS_DEPTH_PASS
            | 0x8824 // MAX_DRAW_BUFFERS
            | 0x8825
            ..=0x8834 // DRAW_BUFFER0..=DRAW_BUFFER15
            | 0x883D // BLEND_EQUATION_ALPHA
            | 0x8869 // MAX_VERTEX_ATTRIBS
            | 0x8872 // MAX_TEXTURE_IMAGE_UNITS
            | 0x8894 // ARRAY_BUFFER_BINDING
            | 0x8895 // ELEMENT_ARRAY_BUFFER_BINDING
            | 0x88ED // PIXEL_PACK_BUFFER_BINDING
            | 0x88EF // PIXEL_UNPACK_BUFFER_BINDING
            | 0x88FF // MAX_ARRAY_TEXTURE_LAYERS
            | 0x8904 // MIN_PROGRAM_TEXEL_OFFSET
            | 0x8905 // MAX_PROGRAM_TEXEL_OFFSET
            | 0x8919 // SAMPLER_BINDING
            | 0x8A28 // UNIFORM_BUFFER_BINDING
            | 0x8A2B // MAX_VERTEX_UNIFORM_BLOCKS
            | 0x8A2D // MAX_FRAGMENT_UNIFORM_BLOCKS
            | 0x8A2E // MAX_COMBINED_UNIFORM_BLOCKS
            | 0x8A2F // MAX_UNIFORM_BUFFER_BINDINGS
            | 0x8A30 // MAX_UNIFORM_BLOCK_SIZE
            | 0x8A31 // MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS
            | 0x8A33 // MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS
            | 0x8A34 // UNIFORM_BUFFER_OFFSET_ALIGNMENT
            | 0x8B49 // MAX_FRAGMENT_UNIFORM_COMPONENTS
            | 0x8B4A // MAX_VERTEX_UNIFORM_COMPONENTS
            | 0x8B4B // MAX_VARYING_COMPONENTS
            | 0x8B4C // MAX_VERTEX_TEXTURE_IMAGE_UNITS
            | 0x8B4D // MAX_COMBINED_TEXTURE_IMAGE_UNITS
            | 0x8B8B // FRAGMENT_SHADER_DERIVATIVE_HINT
            | 0x8B8D // CURRENT_PROGRAM
            | 0x8B9A // IMPLEMENTATION_COLOR_READ_TYPE
            | 0x8B9B // IMPLEMENTATION_COLOR_READ_FORMAT
            | 0x8C1D // TEXTURE_BINDING_2D_ARRAY
            | 0x8C80 // MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS
            | 0x8C8A // MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS
            | 0x8C8B // MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS
            | 0x8C8F // TRANSFORM_FEEDBACK_BUFFER_BINDING
            | 0x8CA3 // STENCIL_BACK_REF
            | 0x8CA4 // STENCIL_BACK_VALUE_MASK
            | 0x8CA5 // STENCIL_BACK_WRITEMASK
            | 0x8CA6 // FRAMEBUFFER_BINDING / DRAW_FRAMEBUFFER_BINDING
            | 0x8CA7 // RENDERBUFFER_BINDING
            | 0x8CAA // READ_FRAMEBUFFER_BINDING
            | 0x8CDF // MAX_COLOR_ATTACHMENTS
            | 0x8D57 // MAX_SAMPLES
            | 0x8D6B // MAX_ELEMENT_INDEX
            | 0x8DFB // MAX_VERTEX_UNIFORM_VECTORS
            | 0x8DFC // MAX_VARYING_VECTORS
            | 0x8DFD // MAX_FRAGMENT_UNIFORM_VECTORS
            | 0x8E25 // TRANSFORM_FEEDBACK_BINDING
            | 0x8F36 // COPY_READ_BUFFER_BINDING
            | 0x8F37 // COPY_WRITE_BUFFER_BINDING
            | 0x9111 // MAX_SERVER_WAIT_TIMEOUT
            | 0x9122 // MAX_VERTEX_OUTPUT_COMPONENTS
            | 0x9125 // MAX_FRAGMENT_INPUT_COMPONENTS
    )
}

/// Allowlisted WebGL `glGetFloatv` pnames (all write <= 4 floats).
fn allowed_get_float(pname: u32) -> bool {
    matches!(
        pname,
        0x0B21 // LINE_WIDTH
            | 0x0B70 // DEPTH_RANGE (2)
            | 0x0B73 // DEPTH_CLEAR_VALUE
            | 0x0C22 // COLOR_CLEAR_VALUE (4)
            | 0x2A00 // POLYGON_OFFSET_UNITS
            | 0x8005 // BLEND_COLOR (4)
            | 0x8038 // POLYGON_OFFSET_FACTOR
            | 0x80AA // SAMPLE_COVERAGE_VALUE
            | 0x846D // ALIASED_POINT_SIZE_RANGE (2)
            | 0x846E // ALIASED_LINE_WIDTH_RANGE (2)
            | 0x84FD // MAX_TEXTURE_LOD_BIAS
            | 0x84FF // MAX_TEXTURE_MAX_ANISOTROPY_EXT
    )
}

/// Allowlisted WebGL `glGetBooleanv` pnames (all write <= 4 booleans).
fn allowed_get_boolean(pname: u32) -> bool {
    matches!(
        pname,
        0x0B44 // CULL_FACE
            | 0x0B71 // DEPTH_TEST
            | 0x0B72 // DEPTH_WRITEMASK
            | 0x0B90 // STENCIL_TEST
            | 0x0BD0 // DITHER
            | 0x0BE2 // BLEND
            | 0x0C11 // SCISSOR_TEST
            | 0x0C23 // COLOR_WRITEMASK (4)
            | 0x8037 // POLYGON_OFFSET_FILL
            | 0x809E // SAMPLE_ALPHA_TO_COVERAGE
            | 0x80A0 // SAMPLE_COVERAGE
            | 0x80AB // SAMPLE_COVERAGE_INVERT
            | 0x8C89 // RASTERIZER_DISCARD
            | 0x8DFA // SHADER_COMPILER
            | 0x8E23 // TRANSFORM_FEEDBACK_PAUSED
            | 0x8E24 // TRANSFORM_FEEDBACK_ACTIVE
    )
}

// `webglGet(id, what, a, b, c, count)`: `count` values of a GLES query
// (see below), a number when `count` is 1 and an array otherwise (except
// `UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES`, which always returns an array or
// null).
webgl_native!(webgl_get, |cx, args| {
    let what = uint(args, 1);
    let (a, b, c) = (uint(args, 2), uint(args, 3), uint(args, 4));
    let count = (uint(args, 5) as usize).clamp(1, 64);

    // Variable-length query: query UNIFORM_BLOCK_ACTIVE_UNIFORMS first and
    // allocate an appropriately sized buffer before calling GLES.
    if what == 13 && c == 0x8A43 {
        let indices = with_mut(context(args)?, |fns, ctx| {
            let mut active = -1i32;
            // SAFETY: the context is current; 0x8A42 writes one integer.
            unsafe { (fns.GetActiveUniformBlockiv)(a, b, 0x8A42, &mut active) };
            if active < 0 {
                return None;
            }
            let active = active as usize;
            if active > MAX_UNIFORM_BLOCK_INDICES {
                ctx.record_error(gl::GL_INVALID_OPERATION);
                return None;
            }
            if active == 0 {
                return Some(Vec::new());
            }
            let mut out = vec![0i32; active];
            // SAFETY: `out` has room for all `active` uniform indices.
            unsafe { (fns.GetActiveUniformBlockiv)(a, b, 0x8A43, out.as_mut_ptr()) };
            Some(
                out.into_iter()
                    .map(|v| v as u32 as f32)
                    .collect::<Vec<f32>>(),
            )
        })?;
        return match indices {
            Some(values) => unsafe { number_array(cx, &values) },
            None => Ok(NullValue()),
        };
    }

    let values = with_mut(context(args)?, |fns, ctx| {
        // Room for the largest single fixed-size result (a mat4 uniform),
        // whatever `count` the caller asked for.
        let room = count.max(16);
        let mut ints = vec![0i32; room];
        let mut floats = vec![0f32; room];
        let mut flags = vec![0u8; room];
        // SAFETY: every branch allowlists pnames whose output fits in `room`.
        unsafe {
            match what {
                0 => {
                    if allowed_get_integer(a) {
                        (fns.GetIntegerv)(a, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                1 => {
                    if allowed_get_float(a) {
                        (fns.GetFloatv)(a, floats.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                2 => {
                    if allowed_get_boolean(a) {
                        (fns.GetBooleanv)(a, flags.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                3 => {
                    if matches!(b, 0x8B4F | 0x8B80 | 0x8B81 | 0x8B84 | 0x8B88) {
                        (fns.GetShaderiv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                4 => {
                    if matches!(
                        b,
                        0x8A35 | 0x8A36 | 0x8B80 | 0x8B82
                            ..=0x8B87 | 0x8B89 | 0x8B8A | 0x8C76 | 0x8C7F | 0x8C83
                    ) {
                        (fns.GetProgramiv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                5 => {
                    if matches!(b, 0x8764 | 0x8765) {
                        (fns.GetBufferParameteriv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                6 => {
                    if matches!(b, 0x8D42..=0x8D44 | 0x8D50..=0x8D55 | 0x8CAB) {
                        (fns.GetRenderbufferParameteriv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                7 => {
                    if matches!(
                        b,
                        0x2800
                            ..=0x2803
                                | 0x8072
                                | 0x813C
                                | 0x813D
                                | 0x82DF
                                | 0x884C
                                | 0x884D
                                | 0x912F
                    ) {
                        (fns.GetTexParameteriv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                8 => {
                    if matches!(b, 0x813A | 0x813B | 0x84FE) {
                        (fns.GetTexParameterfv)(a, b, floats.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                9 => {
                    if matches!(c, 0x8210..=0x8217 | 0x8CD0..=0x8CD4) {
                        (fns.GetFramebufferAttachmentParameteriv)(a, b, c, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                10 => {
                    if matches!(b, 0x8622..=0x8625 | 0x886A | 0x889F | 0x88FD | 0x88FE) {
                        (fns.GetVertexAttribiv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                11 => {
                    if b == 0x8626 {
                        (fns.GetVertexAttribfv)(a, b, floats.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                12 => {
                    if matches!(a, 0x8A28..=0x8A2A | 0x8C84 | 0x8C85 | 0x8C8F) {
                        (fns.GetIntegeri_v)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                13 => {
                    if matches!(c, 0x8A3F | 0x8A40 | 0x8A41 | 0x8A42 | 0x8A44 | 0x8A46) {
                        (fns.GetActiveUniformBlockiv)(a, b, c, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                14 => {
                    if matches!(b, 0x8866 | 0x8867) {
                        (fns.GetQueryObjectuiv)(a, b, ints.as_mut_ptr().cast());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                15 => {
                    if matches!(
                        b,
                        0x2800..=0x2803 | 0x8072 | 0x813A | 0x813B | 0x884C | 0x884D
                    ) {
                        (fns.GetSamplerParameteriv)(a, b, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                16 => {
                    if matches!(c, 0x80A9 | 0x9380) {
                        (fns.GetInternalformativ)(a, b, c, count as i32, ints.as_mut_ptr());
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                17 => {
                    if matches!(a, 0x8B30 | 0x8B31) && matches!(b, 0x8DF0..=0x8DF5) {
                        let mut range = [0i32; 2];
                        let mut precision = 0;
                        (fns.GetShaderPrecisionFormat)(a, b, range.as_mut_ptr(), &mut precision);
                        ints[..3.min(count)]
                            .copy_from_slice(&[range[0], range[1], precision][..3.min(count)]);
                    } else {
                        ctx.record_error(gl::GL_INVALID_ENUM);
                    }
                }
                18 => (fns.GetUniformfv)(a, b as i32, floats.as_mut_ptr()),
                19 => (fns.GetUniformiv)(a, b as i32, ints.as_mut_ptr()),
                _ => ctx.record_error(gl::GL_INVALID_ENUM),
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
    let size_arg = args.num(2);
    with_mut(context(args)?, |fns, ctx| unsafe {
        let Some(buf_id) = ctx.bound_buffer(target) else {
            ctx.record_error(gl::GL_INVALID_ENUM);
            return;
        };
        if !gl::Context::is_valid_buffer_usage(usage) {
            ctx.record_error(gl::GL_INVALID_ENUM);
            return;
        }
        if buf_id == 0 {
            ctx.record_error(gl::GL_INVALID_OPERATION);
            return;
        }
        let (len, ptr) = match data {
            Some(data) => {
                if data.len() > gl::MAX_BUFFER_SIZE {
                    ctx.record_error(gl::GL_OUT_OF_MEMORY);
                    return;
                }
                (data.len(), data.as_ptr().cast())
            }
            None => {
                let Some(len) = gl::non_negative_offset(size_arg) else {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                };
                if len > gl::MAX_BUFFER_SIZE {
                    ctx.record_error(gl::GL_OUT_OF_MEMORY);
                    return;
                }
                (len, std::ptr::null())
            }
        };
        (fns.BufferData)(target, len as isize, ptr, usage);
        let mut actual = 0i32;
        (fns.GetBufferParameteriv)(target, 0x8764, &mut actual); // GL_BUFFER_SIZE
        ctx.set_buffer_size(buf_id, actual.max(0) as usize);
    })?;
    Ok(UndefinedValue())
});

// `webglBufferSubData(id, target, offset, data)`.
webgl_native!(webgl_buffer_sub_data, |cx, args| {
    let target = uint(args, 1);
    let offset_arg = args.num(2);
    let Some(data) = (unsafe { bytes(args, 3) }) else {
        anyhow::bail!("bufferSubData: expected buffer data");
    };
    with_mut(context(args)?, |fns, ctx| unsafe {
        let Some(buf_id) = ctx.bound_buffer(target) else {
            ctx.record_error(gl::GL_INVALID_ENUM);
            return;
        };
        let Some(offset) = gl::non_negative_offset(offset_arg) else {
            ctx.record_error(gl::GL_INVALID_VALUE);
            return;
        };
        if buf_id == 0 {
            ctx.record_error(gl::GL_INVALID_OPERATION);
            return;
        }
        let buf_size = ctx.buffer_size(buf_id);
        let Some(end) = offset.checked_add(data.len()) else {
            ctx.record_error(gl::GL_INVALID_VALUE);
            return;
        };
        if end > buf_size {
            ctx.record_error(gl::GL_INVALID_VALUE);
            return;
        }
        (fns.BufferSubData)(
            target,
            offset as isize,
            data.len() as isize,
            data.as_ptr().cast(),
        );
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

/// Bytes per pixel of `format` and `kind` in client memory, or `None` when
/// either enum is not a valid WebGL pixel transfer format/type.
fn pixel_bytes(format: u32, kind: u32) -> Option<usize> {
    let components: usize = match format {
        0x1908 | 0x8D99 | 0x8C42 => 4, // RGBA, RGBA_INTEGER, SRGB_ALPHA
        0x1907 | 0x8D98 | 0x8C40 => 3, // RGB, RGB_INTEGER, SRGB
        0x190A | 0x8227 | 0x8228 | 0x84F9 => 2, // LUMINANCE_ALPHA, RG, RG_INTEGER, DEPTH_STENCIL
        0x1902 | 0x1903 | 0x1906 | 0x1909 | 0x8D94 => 1, // DEPTH_COMPONENT, RED, ALPHA, LUMINANCE, RED_INTEGER
        _ => return None,
    };
    let packed = match kind {
        0x8363 | 0x8033 | 0x8034 => Some(2), // UNSIGNED_SHORT_5_6_5, _4_4_4_4, _5_5_5_1
        0x8368 | 0x8C3B | 0x8C3E | 0x84FA => Some(4), // _2_10_10_10_REV, 10F_11F_11F_REV, 5_9_9_9_REV, UNSIGNED_INT_24_8
        0x8DAD => Some(8),                            // FLOAT_32_UNSIGNED_INT_24_8_REV
        _ => None,
    };
    if let Some(bytes) = packed {
        return Some(bytes);
    }
    let size: usize = match kind {
        0x1400 | 0x1401 => 1,                   // BYTE, UNSIGNED_BYTE
        0x1402 | 0x1403 | 0x140B | 0x8D61 => 2, // SHORT, UNSIGNED_SHORT, HALF_FLOAT(_OES)
        0x1404..=0x1406 => 4,                   // INT, UNSIGNED_INT, FLOAT
        _ => return None,
    };
    size.checked_mul(components)
}

/// Required client memory bytes for a pixel transfer of `width` x `height` x
/// `depth` pixels given the pixel store state of the current context (unpack
/// when `unpack`, else pack). Returns `Err(gl_error)` on negative dimensions,
/// invalid enums, arithmetic overflow, or absurd transfer sizes.
///
/// # Safety
/// The context must be current.
unsafe fn transfer_size(
    fns: &gl::Fns,
    unpack: bool,
    [width, height, depth]: [i32; 3],
    format: u32,
    kind: u32,
) -> Result<usize, u32> {
    if width < 0 || height < 0 || depth < 0 {
        return Err(gl::GL_INVALID_VALUE);
    }
    let bytes = pixel_bytes(format, kind).ok_or(gl::GL_INVALID_ENUM)?;
    let get = |pname: u32| -> i32 {
        let mut value = 0;
        // SAFETY: the caller made the context current.
        unsafe { (fns.GetIntegerv)(pname, &mut value) };
        value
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
    if !matches!(alignment, 1 | 2 | 4 | 8)
        || row_length < 0
        || skip_rows < 0
        || skip_pixels < 0
        || image_height < 0
        || skip_images < 0
    {
        return Err(gl::GL_INVALID_VALUE);
    }
    if width == 0 || height == 0 || depth == 0 {
        return Ok(0);
    }
    let (width, height, depth) = (width as usize, height as usize, depth as usize);
    let (alignment, row_length, skip_rows, skip_pixels, image_height, skip_images) = (
        alignment as usize,
        row_length as usize,
        skip_rows as usize,
        skip_pixels as usize,
        image_height as usize,
        skip_images as usize,
    );
    let row_pixels = if row_length > 0 { row_length } else { width };
    let unpadded_row = width.checked_mul(bytes).ok_or(gl::GL_INVALID_OPERATION)?;
    let stride_base = row_pixels
        .checked_mul(bytes)
        .ok_or(gl::GL_INVALID_OPERATION)?;
    let rem = stride_base % alignment;
    let row_stride = if rem == 0 {
        stride_base
    } else {
        stride_base
            .checked_add(alignment - rem)
            .ok_or(gl::GL_INVALID_OPERATION)?
    };
    let rows_per_image = if image_height > 0 {
        image_height
    } else {
        height
    };
    let image_stride = rows_per_image
        .checked_mul(row_stride)
        .ok_or(gl::GL_INVALID_OPERATION)?;
    if row_stride > MAX_TRANSFER_BYTES || image_stride > MAX_TRANSFER_BYTES {
        return Err(gl::GL_INVALID_OPERATION);
    }
    let skip_bytes = skip_images
        .checked_mul(image_stride)
        .and_then(|n| n.checked_add(skip_rows.checked_mul(row_stride)?))
        .and_then(|n| n.checked_add(skip_pixels.checked_mul(bytes)?))
        .ok_or(gl::GL_INVALID_OPERATION)?;
    let span = (depth - 1)
        .checked_mul(image_stride)
        .and_then(|n| n.checked_add((height - 1).checked_mul(row_stride)?))
        .and_then(|n| n.checked_add(unpadded_row))
        .ok_or(gl::GL_INVALID_OPERATION)?;
    let total = skip_bytes
        .checked_add(span)
        .ok_or(gl::GL_INVALID_OPERATION)?;
    if total > MAX_TRANSFER_BYTES {
        return Err(gl::GL_INVALID_OPERATION);
    }
    Ok(total)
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
    let offset_arg = args.num(2);
    let i = |n: u32| int(args, n + 3);
    let u = |n: u32| uint(args, n + 3);
    // The extent and client format of the uncompressed calls.
    let extent = match function {
        0 => Some(([i(3), i(4), 1], u(6), u(7))),
        1 => Some(([i(4), i(5), 1], u(6), u(7))),
        2 => Some(([i(3), i(4), i(5)], u(7), u(8))),
        3 => Some(([i(5), i(6), i(7)], u(8), u(9))),
        _ => None,
    };
    with_mut(context(args)?, |fns, ctx| unsafe {
        let unpack_buf = ctx.bound_buffer(gl::GL_PIXEL_UNPACK_BUFFER).unwrap_or(0);
        // Client memory goes to GLES only with no unpack buffer bound, an
        // offset only with one.
        if (unpack_buf != 0) != offset && (offset || data.is_some()) {
            ctx.record_error(gl::GL_INVALID_OPERATION);
            return;
        }
        let mut size = 0i32;
        let pointer: *const c_void = match (&data, extent) {
            (Some(data), Some((dims, format, kind))) => {
                let need = match transfer_size(fns, true, dims, format, kind) {
                    Ok(n) => n,
                    Err(code) => {
                        ctx.record_error(code);
                        return;
                    }
                };
                if data.len() < need {
                    ctx.record_error(gl::GL_INVALID_OPERATION);
                    return;
                }
                data.as_ptr().cast()
            }
            (None, Some((dims, format, kind))) if offset => {
                let Some(off) = gl::non_negative_offset(offset_arg) else {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                };
                let need = match transfer_size(fns, true, dims, format, kind) {
                    Ok(n) => n,
                    Err(code) => {
                        ctx.record_error(code);
                        return;
                    }
                };
                let buf_size = ctx.buffer_size(unpack_buf);
                if off.checked_add(need).is_none_or(|end| end > buf_size) {
                    ctx.record_error(gl::GL_INVALID_OPERATION);
                    return;
                }
                off as *const c_void
            }
            (None, Some(([w, h, d], format, kind))) => {
                if w < 0 || h < 0 || d < 0 {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                }
                let Some(bytes) = pixel_bytes(format, kind) else {
                    ctx.record_error(gl::GL_INVALID_ENUM);
                    return;
                };
                let total = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|n| n.checked_mul(d as usize))
                    .and_then(|n| n.checked_mul(bytes));
                if total.is_none_or(|n| n > MAX_TRANSFER_BYTES) {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                }
                std::ptr::null()
            }
            (Some(data), None) => {
                let (w, h) = if function == 4 {
                    (i(3), i(4))
                } else {
                    (i(4), i(5))
                };
                if w < 0 || h < 0 {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                }
                let Ok(len) = i32::try_from(data.len()) else {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                };
                size = len;
                data.as_ptr().cast()
            }
            (None, None) if offset => {
                let Some(off) = gl::non_negative_offset(offset_arg) else {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                };
                if off > ctx.buffer_size(unpack_buf) {
                    ctx.record_error(gl::GL_INVALID_OPERATION);
                    return;
                }
                off as *const c_void
            }
            (None, None) => {
                ctx.record_error(gl::GL_INVALID_VALUE);
                return;
            }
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
        let (mut alignment, mut unpack) = (0, 0);
        let (mut row_length, mut skip_rows, mut skip_pixels) = (0, 0, 0);
        let (mut image_height, mut skip_images) = (0, 0);
        (fns.GetIntegerv)(0x0CF5, &mut alignment); // UNPACK_ALIGNMENT
        (fns.GetIntegerv)(0x88EF, &mut unpack); // PIXEL_UNPACK_BUFFER_BINDING
        (fns.GetIntegerv)(0x0CF2, &mut row_length); // UNPACK_ROW_LENGTH
        (fns.GetIntegerv)(0x0CF3, &mut skip_rows); // UNPACK_SKIP_ROWS
        (fns.GetIntegerv)(0x0CF4, &mut skip_pixels); // UNPACK_SKIP_PIXELS
        (fns.GetIntegerv)(0x806E, &mut image_height); // UNPACK_IMAGE_HEIGHT
        (fns.GetIntegerv)(0x806D, &mut skip_images); // UNPACK_SKIP_IMAGES
        (fns.PixelStorei)(0x0CF5, 1);
        (fns.PixelStorei)(0x0CF2, 0);
        (fns.PixelStorei)(0x0CF3, 0);
        (fns.PixelStorei)(0x0CF4, 0);
        (fns.PixelStorei)(0x806E, 0);
        (fns.PixelStorei)(0x806D, 0);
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
        (fns.PixelStorei)(0x0CF2, row_length);
        (fns.PixelStorei)(0x0CF3, skip_rows);
        (fns.PixelStorei)(0x0CF4, skip_pixels);
        (fns.PixelStorei)(0x806E, image_height);
        (fns.PixelStorei)(0x806D, skip_images);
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
    let is_number = args.value(7).is_number();
    let offset_arg = args.num(7);
    with_mut(context(args)?, |fns, ctx| unsafe {
        let pack_buf = ctx.bound_buffer(gl::GL_PIXEL_PACK_BUFFER).unwrap_or(0);
        let packing = pack_buf != 0;
        let need = match transfer_size(fns, false, [w, h, 1], format, kind) {
            Ok(n) => n,
            Err(code) => {
                ctx.record_error(code);
                return;
            }
        };
        match data {
            Some(data) if !packing => {
                if data.len() < need {
                    ctx.record_error(gl::GL_INVALID_OPERATION);
                    return;
                }
                if w == 0 || h == 0 {
                    return;
                }
                (fns.ReadPixels)(x, y, w, h, format, kind, data.as_mut_ptr().cast());
            }
            None if packing && is_number => {
                let Some(off) = gl::non_negative_offset(offset_arg) else {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                };
                let buf_size = ctx.buffer_size(pack_buf);
                if off.checked_add(need).is_none_or(|end| end > buf_size) {
                    ctx.record_error(gl::GL_INVALID_OPERATION);
                    return;
                }
                (fns.ReadPixels)(x, y, w, h, format, kind, off as *mut c_void);
            }
            _ => {
                ctx.record_error(gl::GL_INVALID_OPERATION);
            }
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
    with_mut(context(args)?, |fns, ctx| unsafe {
        match pname {
            0x0CF5 | 0x0D05 => {
                if !matches!(value, 1 | 2 | 4 | 8) {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                }
            }
            0x0CF2 | 0x0CF3 | 0x0CF4 | 0x806D | 0x806E | 0x0D02 | 0x0D03 | 0x0D04 => {
                if value < 0 {
                    ctx.record_error(gl::GL_INVALID_VALUE);
                    return;
                }
            }
            _ => {
                ctx.record_error(gl::GL_INVALID_ENUM);
                return;
            }
        }
        (fns.PixelStorei)(pname, value)
    })?;
    Ok(UndefinedValue())
});
