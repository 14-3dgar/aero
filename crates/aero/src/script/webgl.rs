//! WebGL contexts (webgl.js) over OpenGL ES 3 in surfaceless EGL contexts on
//! the script thread. Each context renders into its own framebuffer object,
//! which stands in for the WebGL default framebuffer; before a frame is
//! painted, the contexts drawn since the last one are read back into the
//! canvas registry (render/canvas.rs) that layout paints canvases from.
//!
//! WebGL calls map onto GLES almost one to one: most go through `call`, a
//! dispatcher over numeric arguments, and the natives in bindings/webgl.rs
//! handle strings, buffers and images.
//! Reference: https://registry.khronos.org/webgl/specs/latest/
use crate::dom::NodeId;
use khronos_egl as egl;
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;

/// Declares GLES entry points: a struct of function pointers loaded by name
/// ("gl" + the field name).
macro_rules! gl_fns {
    ($($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        pub(crate) struct Fns {
            $(pub(crate) $name: unsafe extern "system" fn($($ty),*) $(-> $ret)?,)*
        }
        impl Fns {
            fn load(get: impl Fn(&str) -> *const c_void) -> Result<Self, String> {
                Ok(Self {
                    $($name: {
                        let name = concat!("gl", stringify!($name));
                        let pointer = get(name);
                        if pointer.is_null() {
                            return Err(format!("missing {name}"));
                        }
                        // SAFETY: EGL returned this entry point for this name; the
                        // declared signature is the one GLES specifies.
                        unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn($($ty),*) $(-> $ret)?>(pointer) }
                    },)*
                })
            }
        }
    };
}

/// Numeric calls script makes through `call`: their names (as webgl.js calls
/// them), GLES functions and argument types. Arguments arrive as f64: `u`
/// and `i` are 32-bit integers, `f` floats, `b` booleans and `p` byte
/// offsets.
macro_rules! gl_ops {
    ($($name:ident($($arg:ident: $kind:ident),*) $(-> $ret:ident)?;)*) => {
        /// The names of the numeric calls, by op number.
        pub(crate) const OPS: &[&str] = &[$(stringify!($name)),*];
        gl_fns! {
            $($name($($arg: gl_ops!(@ty $kind)),*) $(-> gl_ops!(@ty $ret))?;)*
            GenBuffers(n: i32, out: *mut u32);
            GenTextures(n: i32, out: *mut u32);
            GenFramebuffers(n: i32, out: *mut u32);
            GenRenderbuffers(n: i32, out: *mut u32);
            GenVertexArrays(n: i32, out: *mut u32);
            GenQueries(n: i32, out: *mut u32);
            GenSamplers(n: i32, out: *mut u32);
            GenTransformFeedbacks(n: i32, out: *mut u32);
            DeleteBuffers(n: i32, names: *const u32);
            DeleteTextures(n: i32, names: *const u32);
            DeleteFramebuffers(n: i32, names: *const u32);
            DeleteRenderbuffers(n: i32, names: *const u32);
            DeleteVertexArrays(n: i32, names: *const u32);
            DeleteQueries(n: i32, names: *const u32);
            DeleteSamplers(n: i32, names: *const u32);
            DeleteTransformFeedbacks(n: i32, names: *const u32);
            ShaderSource(shader: u32, count: i32, sources: *const *const u8, lengths: *const i32);
            GetShaderInfoLog(shader: u32, size: i32, length: *mut i32, log: *mut u8);
            GetProgramInfoLog(program: u32, size: i32, length: *mut i32, log: *mut u8);
            GetAttribLocation(program: u32, name: *const u8) -> i32;
            GetUniformLocation(program: u32, name: *const u8) -> i32;
            BindAttribLocation(program: u32, index: u32, name: *const u8);
            GetUniformBlockIndex(program: u32, name: *const u8) -> u32;
            GetActiveAttrib(program: u32, index: u32, size: i32, length: *mut i32, count: *mut i32, kind: *mut u32, name: *mut u8);
            GetActiveUniform(program: u32, index: u32, size: i32, length: *mut i32, count: *mut i32, kind: *mut u32, name: *mut u8);
            BufferData(target: u32, size: isize, data: *const c_void, usage: u32);
            BufferSubData(target: u32, offset: isize, size: isize, data: *const c_void);
            TexImage2D(target: u32, level: i32, internal: i32, width: i32, height: i32, border: i32, format: u32, kind: u32, data: *const c_void);
            TexSubImage2D(target: u32, level: i32, x: i32, y: i32, width: i32, height: i32, format: u32, kind: u32, data: *const c_void);
            TexImage3D(target: u32, level: i32, internal: i32, width: i32, height: i32, depth: i32, border: i32, format: u32, kind: u32, data: *const c_void);
            TexSubImage3D(target: u32, level: i32, x: i32, y: i32, z: i32, width: i32, height: i32, depth: i32, format: u32, kind: u32, data: *const c_void);
            CompressedTexImage2D(target: u32, level: i32, internal: u32, width: i32, height: i32, border: i32, size: i32, data: *const c_void);
            CompressedTexSubImage2D(target: u32, level: i32, x: i32, y: i32, width: i32, height: i32, format: u32, size: i32, data: *const c_void);
            ReadPixels(x: i32, y: i32, width: i32, height: i32, format: u32, kind: u32, data: *mut c_void);
            GetIntegerv(pname: u32, out: *mut i32);
            GetFloatv(pname: u32, out: *mut f32);
            GetBooleanv(pname: u32, out: *mut u8);
            GetIntegeri_v(pname: u32, index: u32, out: *mut i32);
            GetShaderiv(shader: u32, pname: u32, out: *mut i32);
            GetProgramiv(program: u32, pname: u32, out: *mut i32);
            GetBufferParameteriv(target: u32, pname: u32, out: *mut i32);
            GetRenderbufferParameteriv(target: u32, pname: u32, out: *mut i32);
            GetTexParameteriv(target: u32, pname: u32, out: *mut i32);
            GetTexParameterfv(target: u32, pname: u32, out: *mut f32);
            GetFramebufferAttachmentParameteriv(target: u32, attachment: u32, pname: u32, out: *mut i32);
            GetVertexAttribiv(index: u32, pname: u32, out: *mut i32);
            GetVertexAttribfv(index: u32, pname: u32, out: *mut f32);
            GetActiveUniformBlockiv(program: u32, index: u32, pname: u32, out: *mut i32);
            GetQueryObjectuiv(query: u32, pname: u32, out: *mut u32);
            GetSamplerParameteriv(sampler: u32, pname: u32, out: *mut i32);
            GetInternalformativ(target: u32, format: u32, pname: u32, size: i32, out: *mut i32);
            GetShaderPrecisionFormat(shader: u32, precision: u32, range: *mut i32, out: *mut i32);
            GetUniformfv(program: u32, location: i32, out: *mut f32);
            GetUniformiv(program: u32, location: i32, out: *mut i32);
            GetString(name: u32) -> *const u8;
            GetStringi(name: u32, index: u32) -> *const u8;
            Uniform1fv(location: i32, count: i32, data: *const f32);
            Uniform2fv(location: i32, count: i32, data: *const f32);
            Uniform3fv(location: i32, count: i32, data: *const f32);
            Uniform4fv(location: i32, count: i32, data: *const f32);
            Uniform1iv(location: i32, count: i32, data: *const i32);
            Uniform2iv(location: i32, count: i32, data: *const i32);
            Uniform3iv(location: i32, count: i32, data: *const i32);
            Uniform4iv(location: i32, count: i32, data: *const i32);
            Uniform1uiv(location: i32, count: i32, data: *const u32);
            Uniform2uiv(location: i32, count: i32, data: *const u32);
            Uniform3uiv(location: i32, count: i32, data: *const u32);
            Uniform4uiv(location: i32, count: i32, data: *const u32);
            UniformMatrix2fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix3fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix4fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix2x3fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix3x2fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix2x4fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix4x2fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix3x4fv(location: i32, count: i32, transpose: u8, data: *const f32);
            UniformMatrix4x3fv(location: i32, count: i32, transpose: u8, data: *const f32);
            DrawBuffers(count: i32, buffers: *const u32);
            ClearBufferfv(buffer: u32, index: i32, values: *const f32);
            ClearBufferiv(buffer: u32, index: i32, values: *const i32);
            ClearBufferuiv(buffer: u32, index: i32, values: *const u32);
            PixelStorei(pname: u32, value: i32);
        }
        /// Runs op `op` with `a` as its arguments; the result as a number.
        #[allow(unused_assignments, unused_mut, unused_variables)]
        unsafe fn dispatch(fns: &Fns, op: usize, a: &[f64]) -> Option<f64> {
            let mut index = 0usize;
            let mut next = || {
                let value = a.get(index).copied().unwrap_or(0.);
                index += 1;
                value
            };
            let mut number = 0usize;
            $(
                if op == number {
                    #[allow(clippy::unnecessary_cast)]
                    let result = unsafe { (fns.$name)($(gl_ops!(@arg $kind, next())),*) };
                    return Some(gl_ops!(@ret result $(, $ret)?));
                }
                number += 1;
            )*
            None
        }
    };
    (@ty u) => { u32 };
    (@ty i) => { i32 };
    (@ty f) => { f32 };
    (@ty b) => { u8 };
    (@ty p) => { isize };
    (@arg u, $v:expr) => { $v as i64 as u32 };
    (@arg i, $v:expr) => { $v as i64 as i32 };
    (@arg f, $v:expr) => { $v as f32 };
    (@arg b, $v:expr) => {{ let value: f64 = $v; u8::from(value != 0. && !value.is_nan()) }};
    (@arg p, $v:expr) => { $v as i64 as isize };
    (@ret $r:ident) => {{ let () = $r; 0. }};
    (@ret $r:ident, b) => { f64::from($r) };
    (@ret $r:ident, u) => { f64::from($r) };
    (@ret $r:ident, i) => { f64::from($r) };
}

gl_ops! {
    ActiveTexture(texture: u);
    AttachShader(program: u, shader: u);
    BindBuffer(target: u, buffer: u);
    BindFramebuffer(target: u, framebuffer: u);
    BindRenderbuffer(target: u, renderbuffer: u);
    BindTexture(target: u, texture: u);
    BlendColor(r: f, g: f, b: f, a: f);
    BlendEquation(mode: u);
    BlendEquationSeparate(rgb: u, alpha: u);
    BlendFunc(source: u, destination: u);
    BlendFuncSeparate(source_rgb: u, destination_rgb: u, source_alpha: u, destination_alpha: u);
    CheckFramebufferStatus(target: u) -> u;
    Clear(mask: u);
    ClearColor(r: f, g: f, b: f, a: f);
    ClearDepthf(depth: f);
    ClearStencil(stencil: i);
    ColorMask(r: b, g: b, b: b, a: b);
    CompileShader(shader: u);
    CopyTexImage2D(target: u, level: i, internal: u, x: i, y: i, width: i, height: i, border: i);
    CopyTexSubImage2D(target: u, level: i, xoffset: i, yoffset: i, x: i, y: i, width: i, height: i);
    CreateProgram() -> u;
    CreateShader(kind: u) -> u;
    CullFace(mode: u);
    DeleteProgram(program: u);
    DeleteShader(shader: u);
    DepthFunc(func: u);
    DepthMask(flag: b);
    DepthRangef(near: f, far: f);
    DetachShader(program: u, shader: u);
    Disable(cap: u);
    DisableVertexAttribArray(index: u);
    DrawArrays(mode: u, first: i, count: i);
    DrawElements(mode: u, count: i, kind: u, offset: p);
    Enable(cap: u);
    EnableVertexAttribArray(index: u);
    Finish();
    Flush();
    FramebufferRenderbuffer(target: u, attachment: u, renderbuffer_target: u, renderbuffer: u);
    FramebufferTexture2D(target: u, attachment: u, texture_target: u, texture: u, level: i);
    FrontFace(mode: u);
    GenerateMipmap(target: u);
    GetError() -> u;
    Hint(target: u, mode: u);
    IsEnabled(cap: u) -> b;
    LineWidth(width: f);
    LinkProgram(program: u);
    PolygonOffset(factor: f, units: f);
    RenderbufferStorage(target: u, format: u, width: i, height: i);
    SampleCoverage(value: f, invert: b);
    Scissor(x: i, y: i, width: i, height: i);
    StencilFunc(func: u, reference: i, mask: u);
    StencilFuncSeparate(face: u, func: u, reference: i, mask: u);
    StencilMask(mask: u);
    StencilMaskSeparate(face: u, mask: u);
    StencilOp(fail: u, zfail: u, zpass: u);
    StencilOpSeparate(face: u, fail: u, zfail: u, zpass: u);
    TexParameterf(target: u, pname: u, value: f);
    TexParameteri(target: u, pname: u, value: i);
    Uniform1f(location: i, x: f);
    Uniform2f(location: i, x: f, y: f);
    Uniform3f(location: i, x: f, y: f, z: f);
    Uniform4f(location: i, x: f, y: f, z: f, w: f);
    Uniform1i(location: i, x: i);
    Uniform2i(location: i, x: i, y: i);
    Uniform3i(location: i, x: i, y: i, z: i);
    Uniform4i(location: i, x: i, y: i, z: i, w: i);
    UseProgram(program: u);
    ValidateProgram(program: u);
    VertexAttrib1f(index: u, x: f);
    VertexAttrib2f(index: u, x: f, y: f);
    VertexAttrib3f(index: u, x: f, y: f, z: f);
    VertexAttrib4f(index: u, x: f, y: f, z: f, w: f);
    VertexAttribPointer(index: u, size: i, kind: u, normalized: b, stride: i, offset: p);
    Viewport(x: i, y: i, width: i, height: i);
    IsBuffer(name: u) -> b;
    IsFramebuffer(name: u) -> b;
    IsProgram(name: u) -> b;
    IsRenderbuffer(name: u) -> b;
    IsShader(name: u) -> b;
    IsTexture(name: u) -> b;
    BindVertexArray(array: u);
    IsVertexArray(name: u) -> b;
    DrawArraysInstanced(mode: u, first: i, count: i, instances: i);
    DrawElementsInstanced(mode: u, count: i, kind: u, offset: p, instances: i);
    DrawRangeElements(mode: u, start: u, end: u, count: i, kind: u, offset: p);
    VertexAttribDivisor(index: u, divisor: u);
    VertexAttribIPointer(index: u, size: i, kind: u, stride: i, offset: p);
    VertexAttribI4i(index: u, x: i, y: i, z: i, w: i);
    VertexAttribI4ui(index: u, x: u, y: u, z: u, w: u);
    Uniform1ui(location: i, x: u);
    Uniform2ui(location: i, x: u, y: u);
    Uniform3ui(location: i, x: u, y: u, z: u);
    Uniform4ui(location: i, x: u, y: u, z: u, w: u);
    BlitFramebuffer(x0: i, y0: i, x1: i, y1: i, dx0: i, dy0: i, dx1: i, dy1: i, mask: u, filter: u);
    RenderbufferStorageMultisample(target: u, samples: i, format: u, width: i, height: i);
    FramebufferTextureLayer(target: u, attachment: u, texture: u, level: i, layer: i);
    ReadBuffer(source: u);
    TexStorage2D(target: u, levels: i, format: u, width: i, height: i);
    TexStorage3D(target: u, levels: i, format: u, width: i, height: i, depth: i);
    CopyTexSubImage3D(target: u, level: i, xoffset: i, yoffset: i, zoffset: i, x: i, y: i, width: i, height: i);
    BindBufferBase(target: u, index: u, buffer: u);
    BindBufferRange(target: u, index: u, buffer: u, offset: p, size: p);
    UniformBlockBinding(program: u, index: u, binding: u);
    CopyBufferSubData(read: u, write: u, read_offset: p, write_offset: p, size: p);
    BindSampler(unit: u, sampler: u);
    SamplerParameteri(sampler: u, pname: u, value: i);
    SamplerParameterf(sampler: u, pname: u, value: f);
    IsSampler(name: u) -> b;
    BeginQuery(target: u, query: u);
    EndQuery(target: u);
    IsQuery(name: u) -> b;
    BindTransformFeedback(target: u, feedback: u);
    BeginTransformFeedback(mode: u);
    EndTransformFeedback();
    PauseTransformFeedback();
    ResumeTransformFeedback();
    IsTransformFeedback(name: u) -> b;
    ClearBufferfi(buffer: u, index: i, depth: f, stencil: i);
}

/// Ops that can draw into the default framebuffer: they mark the context for
/// readback.
const DRAWING: &[&str] = &[
    "Clear",
    "DrawArrays",
    "DrawElements",
    "DrawArraysInstanced",
    "DrawElementsInstanced",
    "DrawRangeElements",
    "BlitFramebuffer",
    "ClearBufferfi",
];

/// The EGL display and GLES entry points of this thread.
pub(crate) struct Backend {
    egl: egl::DynamicInstance<egl::EGL1_4>,
    display: egl::Display,
    config: egl::Config,
    pub(crate) fns: Fns,
    current: Option<usize>,
    bind_framebuffer: usize,
    drawing: Vec<bool>,
}

/// Creation attributes (WebGLContextAttributes) that change the drawing buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attributes {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub premultiplied_alpha: bool,
    pub preserve_drawing_buffer: bool,
}

/// One WebGL context.
struct Context {
    egl: egl::Context,
    /// The framebuffer standing in for the default one, and its renderbuffers.
    framebuffer: u32,
    color: u32,
    depth_stencil: u32,
    size: (u32, u32),
    attributes: Attributes,
    node: Option<NodeId>,
    /// Drawn since the last readback.
    dirty: bool,
}

thread_local! {
    static BACKEND: RefCell<Option<Result<Backend, String>>> = const { RefCell::new(None) };
    static CONTEXTS: RefCell<Vec<Option<Context>>> = const { RefCell::new(Vec::new()) };
}

const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_RENDERBUFFER: u32 = 0x8D41;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
const GL_RGBA8: u32 = 0x8058;
const GL_DEPTH24_STENCIL8: u32 = 0x88F0;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_PIXEL_PACK_BUFFER: u32 = 0x88EB;
const GL_PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_RENDERBUFFER_BINDING: u32 = 0x8CA7;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x100;
const GL_STENCIL_BUFFER_BIT: u32 = 0x400;
const GL_SCISSOR_TEST: u32 = 0x0C11;

/// Largest drawing buffer side.
const MAX_SIZE: u32 = 8192;

impl Backend {
    fn new() -> Result<Self, String> {
        // SAFETY: loading the system EGL library, whose entry points follow
        // the EGL specification.
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required() }
            .map_err(|e| format!("EGL unavailable: {e}"))?;
        // SAFETY: the default display needs no native display handle.
        let display = unsafe { egl.get_display(egl::DEFAULT_DISPLAY) }.ok_or("no EGL display")?;
        egl.initialize(display)
            .map_err(|e| format!("eglInitialize: {e}"))?;
        egl.bind_api(egl::OPENGL_ES_API)
            .map_err(|e| format!("eglBindAPI: {e}"))?;
        let config = egl
            .choose_first_config(
                display,
                &[egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::NONE],
            )
            .map_err(|e| format!("eglChooseConfig: {e}"))?
            .ok_or("no GLES 3 EGL config")?;
        // A first context to load the entry points with.
        let probe = egl
            .create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
            )
            .map_err(|e| format!("eglCreateContext: {e}"))?;
        egl.make_current(display, None, None, Some(probe))
            .map_err(|e| format!("eglMakeCurrent (surfaceless): {e}"))?;
        let fns = Fns::load(|name| {
            egl.get_proc_address(name)
                .map_or(std::ptr::null(), |f| f as *const c_void)
        });
        let _ = egl.make_current(display, None, None, None);
        let _ = egl.destroy_context(display, probe);
        let position = |name: &str| OPS.iter().position(|op| *op == name).unwrap_or(usize::MAX);
        Ok(Self {
            egl,
            display,
            config,
            fns: fns?,
            current: None,
            bind_framebuffer: position("BindFramebuffer"),
            drawing: OPS.iter().map(|op| DRAWING.contains(op)).collect(),
        })
    }

    fn make_current(&mut self, id: usize, context: &Context) -> bool {
        if self.current == Some(id) {
            return true;
        }
        let ok = self
            .egl
            .make_current(self.display, None, None, Some(context.egl))
            .is_ok();
        self.current = ok.then_some(id);
        ok
    }
}

/// Runs `f` with this thread's backend; None when GLES is unavailable.
fn with_backend<R>(f: impl FnOnce(&mut Backend) -> R) -> Option<R> {
    BACKEND.with(|backend| {
        let mut backend = backend.borrow_mut();
        let backend = backend.get_or_insert_with(|| {
            let backend = Backend::new();
            if let Err(error) = &backend {
                eprintln!("webgl: {error}");
            }
            backend
        });
        backend.as_mut().ok().map(f)
    })
}

/// Whether WebGL can be offered on this thread.
#[cfg(test)]
pub(crate) fn available() -> bool {
    with_backend(|_| ()).is_some()
}

/// Creates a context drawing a `width` x `height` buffer that the canvas
/// element `node` paints; its id, or None when no context can be made.
pub(crate) fn create(
    node: Option<NodeId>,
    width: u32,
    height: u32,
    attributes: Attributes,
) -> Option<usize> {
    with_backend(|backend| {
        let egl_context = backend
            .egl
            .create_context(
                backend.display,
                backend.config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
            )
            .ok()?;
        let mut context = Context {
            egl: egl_context,
            framebuffer: 0,
            color: 0,
            depth_stencil: 0,
            size: (0, 0),
            attributes,
            node,
            dirty: true,
        };
        let id = CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            let id = contexts
                .iter()
                .position(Option::is_none)
                .unwrap_or(contexts.len());
            if id == contexts.len() {
                contexts.push(None);
            }
            id
        });
        backend.current = None;
        if !backend.make_current(id, &context) {
            let _ = backend.egl.destroy_context(backend.display, egl_context);
            return None;
        }
        let fns = &backend.fns;
        // SAFETY: the context is current on this thread.
        unsafe {
            (fns.GenFramebuffers)(1, &mut context.framebuffer);
            (fns.GenRenderbuffers)(1, &mut context.color);
            (fns.GenRenderbuffers)(1, &mut context.depth_stencil);
        }
        allocate(fns, &mut context, width, height);
        let (w, h) = (context.size.0 as i32, context.size.1 as i32);
        // SAFETY: as above.
        unsafe {
            (fns.Viewport)(0, 0, w, h);
            (fns.Scissor)(0, 0, w, h);
        }
        CONTEXTS.with(|contexts| contexts.borrow_mut()[id] = Some(context));
        Some(id)
    })
    .flatten()
}

/// (Re)allocates the drawing buffer at `width` x `height`, cleared, and
/// leaves its framebuffer bound.
fn allocate(fns: &Fns, context: &mut Context, width: u32, height: u32) {
    let (width, height) = (width.clamp(1, MAX_SIZE), height.clamp(1, MAX_SIZE));
    context.size = (width, height);
    let depth = context.attributes.depth || context.attributes.stencil;
    // SAFETY: the context is current; the names were generated in it.
    unsafe {
        let mut renderbuffer = 0;
        (fns.GetIntegerv)(GL_RENDERBUFFER_BINDING, &mut renderbuffer);
        (fns.BindRenderbuffer)(GL_RENDERBUFFER, context.color);
        (fns.RenderbufferStorage)(GL_RENDERBUFFER, GL_RGBA8, width as i32, height as i32);
        if depth {
            (fns.BindRenderbuffer)(GL_RENDERBUFFER, context.depth_stencil);
            (fns.RenderbufferStorage)(
                GL_RENDERBUFFER,
                GL_DEPTH24_STENCIL8,
                width as i32,
                height as i32,
            );
        }
        (fns.BindRenderbuffer)(GL_RENDERBUFFER, renderbuffer as u32);
        (fns.BindFramebuffer)(GL_FRAMEBUFFER, context.framebuffer);
        (fns.FramebufferRenderbuffer)(
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_RENDERBUFFER,
            context.color,
        );
        if depth {
            (fns.FramebufferRenderbuffer)(
                GL_FRAMEBUFFER,
                GL_DEPTH_STENCIL_ATTACHMENT,
                GL_RENDERBUFFER,
                context.depth_stencil,
            );
        }
        clear_drawing_buffer(fns);
    }
    context.dirty = true;
}

/// Clears the bound drawing buffer to transparent black, depth 1 and stencil
/// 0, keeping the clear and mask state script set.
unsafe fn clear_drawing_buffer(fns: &Fns) {
    unsafe {
        let mut color = [0f32; 4];
        let mut depth = 0f32;
        let mut stencil = 0i32;
        let mut masks = [0u8; 4];
        let mut depth_mask = 0u8;
        let mut stencil_mask = 0i32;
        (fns.GetFloatv)(0x0C22, color.as_mut_ptr()); // COLOR_CLEAR_VALUE
        (fns.GetFloatv)(0x0B73, &mut depth); // DEPTH_CLEAR_VALUE
        (fns.GetIntegerv)(0x0B91, &mut stencil); // STENCIL_CLEAR_VALUE
        (fns.GetBooleanv)(0x0C23, masks.as_mut_ptr()); // COLOR_WRITEMASK
        (fns.GetBooleanv)(0x0B72, &mut depth_mask); // DEPTH_WRITEMASK
        (fns.GetIntegerv)(0x0B98, &mut stencil_mask); // STENCIL_WRITEMASK
        let scissor = (fns.IsEnabled)(GL_SCISSOR_TEST) != 0;
        (fns.Disable)(GL_SCISSOR_TEST);
        (fns.ColorMask)(1, 1, 1, 1);
        (fns.DepthMask)(1);
        (fns.StencilMask)(!0);
        (fns.ClearColor)(0., 0., 0., 0.);
        (fns.ClearDepthf)(1.);
        (fns.ClearStencil)(0);
        (fns.Clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
        (fns.ClearColor)(color[0], color[1], color[2], color[3]);
        (fns.ClearDepthf)(depth);
        (fns.ClearStencil)(stencil);
        (fns.ColorMask)(masks[0], masks[1], masks[2], masks[3]);
        (fns.DepthMask)(depth_mask);
        (fns.StencilMask)(stencil_mask as u32);
        if scissor {
            (fns.Enable)(GL_SCISSOR_TEST);
        }
    }
}

/// Runs `f` with context `id` current (given the GLES functions and the
/// framebuffer standing in for its default one); None for a context that is
/// gone.
pub(crate) fn with_context<R>(id: usize, f: impl FnOnce(&Fns, u32) -> R) -> Option<R> {
    with_backend(|backend| {
        CONTEXTS.with(|contexts| {
            let contexts = contexts.borrow();
            let context = contexts.get(id)?.as_ref()?;
            if !backend.make_current(id, context) {
                return None;
            }
            Some(f(&backend.fns, context.framebuffer))
        })
    })
    .flatten()
}

/// Marks context `id` as drawn.
pub(crate) fn touch(id: usize) {
    CONTEXTS.with(|contexts| {
        if let Some(Some(context)) = contexts.borrow_mut().get_mut(id) {
            context.dirty = true;
        }
    });
    crate::render::canvas::bump_generation();
}

/// Numeric call `op` on context `id`; NaN for an unknown op or context.
pub(crate) fn call(id: usize, op: usize, args: &[f64]) -> f64 {
    let Some((bind, drawing)) = with_backend(|backend| {
        (
            backend.bind_framebuffer,
            backend.drawing.get(op).copied().unwrap_or(false),
        )
    }) else {
        return f64::NAN;
    };
    let result = with_context(id, |fns, framebuffer| {
        if op == bind && args.get(1).is_some_and(|name| *name == 0.) {
            // The default framebuffer is this context's own.
            let target = args.first().map_or(GL_FRAMEBUFFER, |t| *t as u32);
            // SAFETY: the context is current.
            unsafe { (fns.BindFramebuffer)(target, framebuffer) };
            return Some(0.);
        }
        // SAFETY: the context is current; webgl.js passes the arguments each
        // op declares.
        unsafe { dispatch(fns, op, args) }
    })
    .flatten();
    if drawing {
        touch(id);
    }
    result.unwrap_or(f64::NAN)
}

/// Resizes context `id`'s drawing buffer (its canvas changed size).
pub(crate) fn resize(id: usize, width: u32, height: u32) {
    with_backend(|backend| {
        CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            let Some(Some(context)) = contexts.get_mut(id) else {
                return;
            };
            if !backend.make_current(id, context) {
                return;
            }
            let fns = &backend.fns;
            // SAFETY: the context is current.
            unsafe {
                let (mut draw, mut read) = (0, 0);
                (fns.GetIntegerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut draw);
                (fns.GetIntegerv)(GL_READ_FRAMEBUFFER_BINDING, &mut read);
                allocate(fns, context, width, height);
                (fns.BindFramebuffer)(GL_DRAW_FRAMEBUFFER, draw as u32);
                (fns.BindFramebuffer)(GL_READ_FRAMEBUFFER, read as u32);
            }
        });
    });
}

/// The drawing buffer size of context `id`.
pub(crate) fn size(id: usize) -> (u32, u32) {
    CONTEXTS.with(|contexts| {
        contexts
            .borrow()
            .get(id)
            .and_then(Option::as_ref)
            .map_or((0, 0), |context| context.size)
    })
}

/// Reads back every context drawn since the last frame into the canvas
/// registry; called before a frame is painted.
pub(crate) fn present() {
    let dirty: Vec<usize> = CONTEXTS.with(|contexts| {
        contexts
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, c)| c.as_ref().is_some_and(|c| c.dirty && c.node.is_some()))
            .map(|(id, _)| id)
            .collect()
    });
    for id in dirty {
        if let Some((node, image)) = read_back(id) {
            let image = crate::render::ImageData::decoded(image);
            crate::render::canvas::publish(node, Some(Arc::new(image)));
        }
    }
}

/// The pixels of context `id`'s drawing buffer, top row first and not
/// premultiplied, with its canvas element; the buffer is then cleared unless
/// the context preserves it.
fn read_back(id: usize) -> Option<(NodeId, image::RgbaImage)> {
    let (node, (width, height), attributes) = CONTEXTS.with(|contexts| {
        let mut contexts = contexts.borrow_mut();
        let context = contexts.get_mut(id)?.as_mut()?;
        context.dirty = false;
        Some((context.node?, context.size, context.attributes))
    })?;
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    with_context(id, |fns, framebuffer| {
        // SAFETY: the context is current; `pixels` holds width x height RGBA.
        unsafe {
            let (mut read, mut pack, mut alignment) = (0, 0, 0);
            (fns.GetIntegerv)(GL_READ_FRAMEBUFFER_BINDING, &mut read);
            (fns.GetIntegerv)(GL_PIXEL_PACK_BUFFER_BINDING, &mut pack);
            (fns.GetIntegerv)(GL_PACK_ALIGNMENT, &mut alignment);
            (fns.BindFramebuffer)(GL_READ_FRAMEBUFFER, framebuffer);
            (fns.BindBuffer)(GL_PIXEL_PACK_BUFFER, 0);
            (fns.PixelStorei)(GL_PACK_ALIGNMENT, 4);
            (fns.ReadPixels)(
                0,
                0,
                width as i32,
                height as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                pixels.as_mut_ptr().cast(),
            );
            (fns.PixelStorei)(GL_PACK_ALIGNMENT, alignment);
            (fns.BindBuffer)(GL_PIXEL_PACK_BUFFER, pack as u32);
            if !attributes.preserve_drawing_buffer {
                let mut draw = 0;
                (fns.GetIntegerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut draw);
                (fns.BindFramebuffer)(GL_DRAW_FRAMEBUFFER, framebuffer);
                clear_drawing_buffer(fns);
                (fns.BindFramebuffer)(GL_DRAW_FRAMEBUFFER, draw as u32);
            }
            (fns.BindFramebuffer)(GL_READ_FRAMEBUFFER, read as u32);
        }
    })?;
    let row = width as usize * 4;
    let mut image = image::RgbaImage::new(width, height);
    for (y, out) in image.chunks_exact_mut(row).enumerate() {
        let source = (height as usize - 1 - y) * row;
        out.copy_from_slice(&pixels[source..source + row]);
    }
    for pixel in image.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        pixel.0 = if !attributes.alpha {
            [r, g, b, 255]
        } else if attributes.premultiplied_alpha && a > 0 && a < 255 {
            let unmultiply =
                |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            [unmultiply(r), unmultiply(g), unmultiply(b), a]
        } else {
            [r, g, b, a]
        };
    }
    Some((node, image))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(name: &str) -> usize {
        OPS.iter().position(|op| *op == name).unwrap()
    }

    /// Clears a context and reads its drawing buffer back (skipped where the
    /// machine has no GLES).
    #[test]
    fn contexts_clear_and_read_back() {
        if !available() {
            eprintln!("no GLES: skipped");
            return;
        }
        let attributes = Attributes {
            alpha: true,
            depth: true,
            stencil: false,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
        };
        let id = create(None, 4, 3, attributes).unwrap();
        assert_eq!(size(id), (4, 3));
        call(id, op("ClearColor"), &[1., 0., 0., 1.]);
        call(id, op("Clear"), &[f64::from(GL_COLOR_BUFFER_BIT)]);
        assert_eq!(call(id, op("GetError"), &[]), 0.);
        let mut pixel = [0u8; 4];
        with_context(id, |fns, _| unsafe {
            (fns.ReadPixels)(
                1,
                1,
                1,
                1,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                pixel.as_mut_ptr().cast(),
            )
        });
        assert_eq!(pixel, [255, 0, 0, 255]);
    }
}
