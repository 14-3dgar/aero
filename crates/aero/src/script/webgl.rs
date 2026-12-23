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
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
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

/// Ops that require state tracking or WebGL safety validation before calling
/// GLES.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpecialOp {
    BindFramebuffer,
    GetError,
    BindBuffer,
    BindBufferBase,
    BindBufferRange,
    BindVertexArray,
    EnableVertexAttribArray,
    DisableVertexAttribArray,
    VertexAttribDivisor,
    VertexAttribPointer,
    VertexAttribIPointer,
    DrawArrays,
    DrawArraysInstanced,
    DrawElements,
    DrawElementsInstanced,
    DrawRangeElements,
    CopyBufferSubData,
}

impl SpecialOp {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "BindFramebuffer" => Some(Self::BindFramebuffer),
            "GetError" => Some(Self::GetError),
            "BindBuffer" => Some(Self::BindBuffer),
            "BindBufferBase" => Some(Self::BindBufferBase),
            "BindBufferRange" => Some(Self::BindBufferRange),
            "BindVertexArray" => Some(Self::BindVertexArray),
            "EnableVertexAttribArray" => Some(Self::EnableVertexAttribArray),
            "DisableVertexAttribArray" => Some(Self::DisableVertexAttribArray),
            "VertexAttribDivisor" => Some(Self::VertexAttribDivisor),
            "VertexAttribPointer" => Some(Self::VertexAttribPointer),
            "VertexAttribIPointer" => Some(Self::VertexAttribIPointer),
            "DrawArrays" => Some(Self::DrawArrays),
            "DrawArraysInstanced" => Some(Self::DrawArraysInstanced),
            "DrawElements" => Some(Self::DrawElements),
            "DrawElementsInstanced" => Some(Self::DrawElementsInstanced),
            "DrawRangeElements" => Some(Self::DrawRangeElements),
            "CopyBufferSubData" => Some(Self::CopyBufferSubData),
            _ => None,
        }
    }
}

/// The EGL display and GLES entry points of this thread.
pub(crate) struct Backend {
    egl: egl::DynamicInstance<egl::EGL1_4>,
    display: egl::Display,
    config: egl::Config,
    pub(crate) fns: Fns,
    current: Option<usize>,
    special: Vec<Option<SpecialOp>>,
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

#[derive(Clone, Default)]
struct VertexAttrib {
    enabled: bool,
    buffer: u32,
    size: i32,
    kind: u32,
    stride: i32,
    offset: usize,
    divisor: u32,
}

#[derive(Clone, Default)]
struct VertexArrayState {
    element_array_buffer: u32,
    attribs: HashMap<u32, VertexAttrib>,
}

/// One WebGL context.
pub(crate) struct Context {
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
    /// Allocated byte size per live GL buffer name.
    buffer_sizes: HashMap<u32, usize>,
    /// Bound buffer name per non-VAO buffer target.
    bound_buffers: HashMap<u32, u32>,
    /// Currently bound VAO name (0 is the default VAO).
    bound_vao: u32,
    /// Per-VAO element array buffer and vertex attribute bindings.
    vaos: HashMap<u32, VertexArrayState>,
    /// Queried GL_MAX_VERTEX_ATTRIBS for this context.
    max_vertex_attribs: u32,
    /// Synthesized WebGL errors drained by GetError.
    errors: VecDeque<u32>,
}

impl Context {
    pub(crate) fn record_error(&mut self, code: u32) {
        if self.errors.len() < 8 && !self.errors.contains(&code) {
            self.errors.push_back(code);
        }
    }

    pub(crate) fn is_valid_buffer_target(target: u32) -> bool {
        matches!(
            target,
            GL_ARRAY_BUFFER
                | GL_ELEMENT_ARRAY_BUFFER
                | GL_COPY_READ_BUFFER
                | GL_COPY_WRITE_BUFFER
                | GL_PIXEL_PACK_BUFFER
                | GL_PIXEL_UNPACK_BUFFER
                | GL_TRANSFORM_FEEDBACK_BUFFER
                | GL_UNIFORM_BUFFER
        )
    }

    pub(crate) fn is_valid_buffer_usage(usage: u32) -> bool {
        matches!(
            usage,
            0x88E0 // STREAM_DRAW
                | 0x88E1 // STREAM_READ
                | 0x88E2 // STREAM_COPY
                | 0x88E4 // STATIC_DRAW
                | 0x88E5 // STATIC_READ
                | 0x88E6 // STATIC_COPY
                | 0x88E8 // DYNAMIC_DRAW
                | 0x88E9 // DYNAMIC_READ
                | 0x88EA // DYNAMIC_COPY
        )
    }

    /// The GL buffer name currently bound to `target`, or None when `target` is
    /// not a valid WebGL buffer target.
    pub(crate) fn bound_buffer(&self, target: u32) -> Option<u32> {
        if !Self::is_valid_buffer_target(target) {
            return None;
        }
        if target == GL_ELEMENT_ARRAY_BUFFER {
            Some(
                self.vaos
                    .get(&self.bound_vao)
                    .map_or(0, |vao| vao.element_array_buffer),
            )
        } else {
            Some(self.bound_buffers.get(&target).copied().unwrap_or(0))
        }
    }

    pub(crate) fn buffer_size(&self, buffer: u32) -> usize {
        self.buffer_sizes.get(&buffer).copied().unwrap_or(0)
    }

    pub(crate) fn set_buffer_size(&mut self, buffer: u32, size: usize) {
        if buffer != 0 {
            self.buffer_sizes.insert(buffer, size);
        }
    }

    pub(crate) fn on_delete_buffer(&mut self, name: u32) {
        if name == 0 {
            return;
        }
        self.buffer_sizes.remove(&name);
        for bound in self.bound_buffers.values_mut() {
            if *bound == name {
                *bound = 0;
            }
        }
        if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
            if vao.element_array_buffer == name {
                vao.element_array_buffer = 0;
            }
            for attr in vao.attribs.values_mut() {
                if attr.buffer == name {
                    attr.buffer = 0;
                }
            }
        }
    }

    pub(crate) fn on_delete_vertex_array(&mut self, name: u32) {
        if name == 0 {
            return;
        }
        self.vaos.remove(&name);
        if self.bound_vao == name {
            self.bound_vao = 0;
        }
    }

    fn bind_buffer_state(&mut self, target: u32, buffer: u32) {
        if !Self::is_valid_buffer_target(target) {
            return;
        }
        if target == GL_ELEMENT_ARRAY_BUFFER {
            self.vaos
                .entry(self.bound_vao)
                .or_default()
                .element_array_buffer = buffer;
        } else {
            self.bound_buffers.insert(target, buffer);
        }
    }

    /// Validates enabled vertex attribute buffers for an indexed or array draw.
    /// When `max_array_vertex` is `Some(max_v)`, non-instanced attributes must
    /// cover vertex `max_v`; otherwise they must cover at least vertex 0.
    fn validate_vertex_attribs(
        &self,
        max_array_vertex: Option<usize>,
        instances: usize,
    ) -> Result<(), u32> {
        let Some(vao) = self.vaos.get(&self.bound_vao) else {
            return Ok(());
        };
        for attr in vao.attribs.values() {
            if !attr.enabled {
                continue;
            }
            if attr.buffer == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let buf_size = self.buffer_size(attr.buffer);
            let elem_bytes = attrib_byte_size(attr.size, attr.kind);
            if elem_bytes == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let stride = if attr.stride == 0 {
                elem_bytes
            } else {
                attr.stride as usize
            };
            let max_vertex = if attr.divisor > 0 {
                instances.saturating_sub(1) / (attr.divisor as usize)
            } else {
                max_array_vertex.unwrap_or(0)
            };
            let needed = max_vertex
                .checked_mul(stride)
                .and_then(|n| n.checked_add(attr.offset))
                .and_then(|n| n.checked_add(elem_bytes))
                .ok_or(GL_INVALID_OPERATION)?;
            if needed > buf_size {
                return Err(GL_INVALID_OPERATION);
            }
        }
        Ok(())
    }
}

thread_local! {
    static BACKEND: RefCell<Option<Result<Backend, String>>> = const { RefCell::new(None) };
    static CONTEXTS: RefCell<BTreeMap<usize, Context>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT_ID: Cell<usize> = const { Cell::new(1) };
}

pub(crate) const GL_INVALID_ENUM: u32 = 0x0500;
pub(crate) const GL_INVALID_VALUE: u32 = 0x0501;
pub(crate) const GL_INVALID_OPERATION: u32 = 0x0502;
pub(crate) const GL_OUT_OF_MEMORY: u32 = 0x0505;

pub(crate) const GL_ARRAY_BUFFER: u32 = 0x8892;
pub(crate) const GL_ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
pub(crate) const GL_COPY_READ_BUFFER: u32 = 0x8F36;
pub(crate) const GL_COPY_WRITE_BUFFER: u32 = 0x8F37;
pub(crate) const GL_PIXEL_PACK_BUFFER: u32 = 0x88EB;
pub(crate) const GL_PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
pub(crate) const GL_TRANSFORM_FEEDBACK_BUFFER: u32 = 0x8C8E;
pub(crate) const GL_UNIFORM_BUFFER: u32 = 0x8A11;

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
const GL_PACK_ROW_LENGTH: u32 = 0x0D02;
const GL_PACK_SKIP_ROWS: u32 = 0x0D03;
const GL_PACK_SKIP_PIXELS: u32 = 0x0D04;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_RENDERBUFFER_BINDING: u32 = 0x8CA7;
const GL_MAX_VERTEX_ATTRIBS: u32 = 0x8869;
const GL_VERTEX_ARRAY_BINDING: u32 = 0x85B5;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_DEPTH_BUFFER_BIT: u32 = 0x100;
const GL_STENCIL_BUFFER_BIT: u32 = 0x400;
const GL_SCISSOR_TEST: u32 = 0x0C11;

/// Largest drawing buffer side.
const MAX_SIZE: u32 = 8192;
/// Maximum active WebGL contexts per thread before evicting the oldest.
const MAX_CONTEXTS: usize = 16;
/// Maximum single GL buffer allocation (256 MiB).
pub(crate) const MAX_BUFFER_SIZE: usize = 256 * 1024 * 1024;

/// Converts a JS number to a non-negative `i32`.
fn non_negative_i32(v: f64) -> Option<i32> {
    if !v.is_finite() || !(0.0..=f64::from(i32::MAX)).contains(&v) {
        return None;
    }
    Some(v as i32)
}

/// Converts a JS number to a non-negative `usize` safe to pass as `GLintptr`.
pub(crate) fn non_negative_offset(v: f64) -> Option<usize> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0; // 2^53 - 1
    if !v.is_finite() || !(0.0..=MAX_SAFE).contains(&v) {
        return None;
    }
    usize::try_from(v as u64)
        .ok()
        .filter(|&n| n <= isize::MAX as usize)
}

fn valid_draw_mode(mode: u32) -> bool {
    mode <= 0x0006
}

fn element_index_size(kind: u32) -> Option<usize> {
    match kind {
        0x1401 => Some(1), // UNSIGNED_BYTE
        0x1403 => Some(2), // UNSIGNED_SHORT
        0x1405 => Some(4), // UNSIGNED_INT
        _ => None,
    }
}

/// Component alignment / byte size for vertex attribute types.
fn attrib_component_size(kind: u32, integer_only: bool) -> Option<usize> {
    match kind {
        0x1400 | 0x1401 => Some(1),         // BYTE, UNSIGNED_BYTE
        0x1402 | 0x1403 => Some(2),         // SHORT, UNSIGNED_SHORT
        0x1404 | 0x1405 => Some(4),         // INT, UNSIGNED_INT
        0x140B if !integer_only => Some(2), // HALF_FLOAT
        0x1406 | 0x8D9F | 0x8368 if !integer_only => Some(4), // FLOAT, (UNSIGNED_)INT_2_10_10_10_REV
        _ => None,
    }
}

fn attrib_byte_size(size: i32, kind: u32) -> usize {
    if !(1..=4).contains(&size) {
        return 0;
    }
    match kind {
        0x8D9F | 0x8368 => 4,
        _ => attrib_component_size(kind, false).unwrap_or(0) * (size as usize),
    }
}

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
        Ok(Self {
            egl,
            display,
            config,
            fns: fns?,
            current: None,
            special: OPS.iter().map(|op| SpecialOp::from_name(op)).collect(),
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

/// Destroys a WebGL context's GLES framebuffer/renderbuffers and EGL context.
fn destroy_context(backend: &mut Backend, id: usize, context: Context) {
    if backend.make_current(id, &context) {
        let fns = &backend.fns;
        // SAFETY: `context` is current on this thread; these names were
        // generated in it.
        unsafe {
            if context.framebuffer != 0 {
                (fns.DeleteFramebuffers)(1, &context.framebuffer);
            }
            if context.color != 0 {
                (fns.DeleteRenderbuffers)(1, &context.color);
            }
            if context.depth_stencil != 0 {
                (fns.DeleteRenderbuffers)(1, &context.depth_stencil);
            }
        }
    }
    if backend.current == Some(id) {
        let _ = backend.egl.make_current(backend.display, None, None, None);
        backend.current = None;
    }
    let _ = backend.egl.destroy_context(backend.display, context.egl);
}

/// Destroys all active WebGL contexts, framebuffers, renderbuffers, and EGL
/// contexts on this thread and clears the context table (called on document
/// switch or teardown).
#[allow(dead_code)]
pub fn reset() {
    let drained: Vec<(usize, Context)> = CONTEXTS.with(|contexts| {
        let mut contexts = contexts.borrow_mut();
        std::mem::take(&mut *contexts).into_iter().collect()
    });
    if drained.is_empty() {
        return;
    }
    BACKEND.with(|backend| {
        let mut backend = backend.borrow_mut();
        if let Some(Ok(backend)) = backend.as_mut() {
            for (id, context) in drained {
                destroy_context(backend, id, context);
            }
            let _ = backend.egl.make_current(backend.display, None, None, None);
            backend.current = None;
        }
    });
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
        // Evict the oldest context(s) before creating a new one when the
        // concurrent context cap is reached.
        let evicted: Vec<(usize, Context)> = CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            let mut out = Vec::new();
            while contexts.len() >= MAX_CONTEXTS {
                let Some(entry) = contexts.pop_first() else {
                    break;
                };
                out.push(entry);
            }
            out
        });
        for (old_id, old_context) in evicted {
            destroy_context(backend, old_id, old_context);
        }

        let egl_context = backend
            .egl
            .create_context(
                backend.display,
                backend.config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
            )
            .ok()?;
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1).max(1));
            id
        });
        let mut context = Context {
            egl: egl_context,
            framebuffer: 0,
            color: 0,
            depth_stencil: 0,
            size: (0, 0),
            attributes,
            node,
            dirty: true,
            buffer_sizes: HashMap::new(),
            bound_buffers: HashMap::new(),
            bound_vao: 0,
            vaos: HashMap::new(),
            max_vertex_attribs: 16,
            errors: VecDeque::new(),
        };
        backend.current = None;
        if !backend.make_current(id, &context) {
            let _ = backend.egl.destroy_context(backend.display, egl_context);
            return None;
        }
        let fns = &backend.fns;
        // SAFETY: the context is current on this thread.
        unsafe {
            let mut max_attribs = 16i32;
            (fns.GetIntegerv)(GL_MAX_VERTEX_ATTRIBS, &mut max_attribs);
            context.max_vertex_attribs = max_attribs.max(16) as u32;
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
        CONTEXTS.with(|contexts| contexts.borrow_mut().insert(id, context));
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
            let context = contexts.get(&id)?;
            if !backend.make_current(id, context) {
                return None;
            }
            Some(f(&backend.fns, context.framebuffer))
        })
    })
    .flatten()
}

/// Runs `f` with mutable access to context `id` while it is current on this
/// thread; None for a context that is gone.
pub(crate) fn with_context_mut<R>(id: usize, f: impl FnOnce(&Fns, &mut Context) -> R) -> Option<R> {
    with_backend(|backend| {
        CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            let context = contexts.get_mut(&id)?;
            if !backend.make_current(id, context) {
                return None;
            }
            Some(f(&backend.fns, context))
        })
    })
    .flatten()
}

/// Marks context `id` as drawn.
pub(crate) fn touch(id: usize) {
    CONTEXTS.with(|contexts| {
        if let Some(context) = contexts.borrow_mut().get_mut(&id) {
            context.dirty = true;
        }
    });
    crate::render::canvas::bump_generation();
}

/// Validates and dispatches a special op that tracks GL state or guards raw
/// pointer / offset arguments. Returns `(result, did_draw)`.
fn dispatch_special(
    fns: &Fns,
    context: &mut Context,
    special: SpecialOp,
    op: usize,
    args: &[f64],
    drawing: bool,
) -> (Option<f64>, bool) {
    let arg = |i: usize| args.get(i).copied().unwrap_or(0.);
    match special {
        SpecialOp::BindFramebuffer => {
            if args.get(1).is_some_and(|name| *name == 0.) {
                // The default framebuffer is this context's own.
                let target = args.first().map_or(GL_FRAMEBUFFER, |t| *t as i64 as u32);
                // SAFETY: the context is current.
                unsafe { (fns.BindFramebuffer)(target, context.framebuffer) };
                return (Some(0.), false);
            }
            // SAFETY: the context is current.
            (unsafe { dispatch(fns, op, args) }, false)
        }
        SpecialOp::GetError => {
            if let Some(code) = context.errors.pop_front() {
                return (Some(f64::from(code)), false);
            }
            // SAFETY: the context is current.
            (unsafe { dispatch(fns, op, args) }, false)
        }
        SpecialOp::BindBuffer => {
            let target = arg(0) as i64 as u32;
            let buffer = arg(1) as i64 as u32;
            // SAFETY: the context is current.
            unsafe { (fns.BindBuffer)(target, buffer) };
            context.bind_buffer_state(target, buffer);
            (Some(0.), false)
        }
        SpecialOp::BindBufferBase => {
            let target = arg(0) as i64 as u32;
            let index = arg(1) as i64 as u32;
            let buffer = arg(2) as i64 as u32;
            // SAFETY: the context is current.
            unsafe { (fns.BindBufferBase)(target, index, buffer) };
            if matches!(target, GL_UNIFORM_BUFFER | GL_TRANSFORM_FEEDBACK_BUFFER) {
                context.bind_buffer_state(target, buffer);
            }
            (Some(0.), false)
        }
        SpecialOp::BindBufferRange => {
            let target = arg(0) as i64 as u32;
            let index = arg(1) as i64 as u32;
            let buffer = arg(2) as i64 as u32;
            let (Some(offset), Some(size)) =
                (non_negative_offset(arg(3)), non_negative_offset(arg(4)))
            else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            if buffer != 0 && size == 0 {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            // SAFETY: the context is current; offset and size are non-negative.
            unsafe { (fns.BindBufferRange)(target, index, buffer, offset as isize, size as isize) };
            if matches!(target, GL_UNIFORM_BUFFER | GL_TRANSFORM_FEEDBACK_BUFFER) {
                context.bind_buffer_state(target, buffer);
            }
            (Some(0.), false)
        }
        SpecialOp::BindVertexArray => {
            let array = arg(0) as i64 as u32;
            // SAFETY: the context is current.
            unsafe {
                (fns.BindVertexArray)(array);
                let mut bound = 0i32;
                (fns.GetIntegerv)(GL_VERTEX_ARRAY_BINDING, &mut bound);
                context.bound_vao = bound.max(0) as u32;
            }
            (Some(0.), false)
        }
        SpecialOp::EnableVertexAttribArray | SpecialOp::DisableVertexAttribArray => {
            let enable = special == SpecialOp::EnableVertexAttribArray;
            let Some(index_i) = non_negative_i32(arg(0)) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let index = index_i as u32;
            if index >= context.max_vertex_attribs {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            // SAFETY: the context is current.
            unsafe {
                if enable {
                    (fns.EnableVertexAttribArray)(index);
                } else {
                    (fns.DisableVertexAttribArray)(index);
                }
            }
            context
                .vaos
                .entry(context.bound_vao)
                .or_default()
                .attribs
                .entry(index)
                .or_default()
                .enabled = enable;
            (Some(0.), false)
        }
        SpecialOp::VertexAttribDivisor => {
            let Some(index_i) = non_negative_i32(arg(0)) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let index = index_i as u32;
            if index >= context.max_vertex_attribs {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            let divisor = arg(1) as i64 as u32;
            // SAFETY: the context is current.
            unsafe { (fns.VertexAttribDivisor)(index, divisor) };
            context
                .vaos
                .entry(context.bound_vao)
                .or_default()
                .attribs
                .entry(index)
                .or_default()
                .divisor = divisor;
            (Some(0.), false)
        }
        SpecialOp::VertexAttribPointer | SpecialOp::VertexAttribIPointer => {
            let integer = special == SpecialOp::VertexAttribIPointer;
            let Some(index_i) = non_negative_i32(arg(0)) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let index = index_i as u32;
            if index >= context.max_vertex_attribs {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            let size = arg(1) as i64 as i32;
            if !(1..=4).contains(&size) {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            let kind = arg(2) as i64 as u32;
            let Some(comp_size) = attrib_component_size(kind, integer) else {
                context.record_error(GL_INVALID_ENUM);
                return (Some(0.), false);
            };
            if matches!(kind, 0x8D9F | 0x8368) && size != 4 {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            let (stride_arg, offset_arg) = if integer {
                (arg(3), arg(4))
            } else {
                (arg(4), arg(5))
            };
            let Some(stride) = non_negative_i32(stride_arg).filter(|&s| s <= 255) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let Some(offset) = non_negative_offset(offset_arg) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            // Never pass a raw offset as a client pointer when no ARRAY_BUFFER
            // is bound.
            let array_buf = context.bound_buffer(GL_ARRAY_BUFFER).unwrap_or(0);
            if array_buf == 0 {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            if !offset.is_multiple_of(comp_size) || !(stride as usize).is_multiple_of(comp_size) {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            // SAFETY: a non-zero ARRAY_BUFFER is bound, so GLES interprets
            // `offset` as a byte offset inside the bound buffer rather than a
            // raw memory address.
            unsafe {
                if integer {
                    (fns.VertexAttribIPointer)(index, size, kind, stride, offset as isize);
                } else {
                    let norm_v = arg(3);
                    let normalized = u8::from(norm_v != 0. && !norm_v.is_nan());
                    (fns.VertexAttribPointer)(
                        index,
                        size,
                        kind,
                        normalized,
                        stride,
                        offset as isize,
                    );
                }
            }
            let attr = context
                .vaos
                .entry(context.bound_vao)
                .or_default()
                .attribs
                .entry(index)
                .or_default();
            attr.buffer = array_buf;
            attr.size = size;
            attr.kind = kind;
            attr.stride = stride;
            attr.offset = offset;
            (Some(0.), false)
        }
        SpecialOp::DrawArrays | SpecialOp::DrawArraysInstanced => {
            let instanced = special == SpecialOp::DrawArraysInstanced;
            let mode = arg(0) as i64 as u32;
            if !valid_draw_mode(mode) {
                context.record_error(GL_INVALID_ENUM);
                return (Some(0.), false);
            }
            let (Some(first), Some(count)) = (non_negative_i32(arg(1)), non_negative_i32(arg(2)))
            else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let instances = if instanced {
                let Some(n) = non_negative_i32(arg(3)) else {
                    context.record_error(GL_INVALID_VALUE);
                    return (Some(0.), false);
                };
                n
            } else {
                1
            };
            if count == 0 || instances == 0 {
                return (Some(0.), false);
            }
            let Some(max_vertex) = (first as usize).checked_add((count as usize) - 1) else {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            };
            if let Err(code) = context.validate_vertex_attribs(Some(max_vertex), instances as usize)
            {
                context.record_error(code);
                return (Some(0.), false);
            }
            // SAFETY: the context is current and enabled attribute buffers cover
            // the requested vertex and instance range.
            unsafe {
                if instanced {
                    (fns.DrawArraysInstanced)(mode, first, count, instances);
                } else {
                    (fns.DrawArrays)(mode, first, count);
                }
            }
            (Some(0.), drawing)
        }
        SpecialOp::DrawElements
        | SpecialOp::DrawElementsInstanced
        | SpecialOp::DrawRangeElements => {
            let mode = arg(0) as i64 as u32;
            if !valid_draw_mode(mode) {
                context.record_error(GL_INVALID_ENUM);
                return (Some(0.), false);
            }
            let (start, end, count_arg, kind_arg, offset_arg, instances_arg) = match special {
                SpecialOp::DrawElements => (0u32, 0u32, arg(1), arg(2), arg(3), None),
                SpecialOp::DrawElementsInstanced => {
                    (0u32, 0u32, arg(1), arg(2), arg(3), Some(arg(4)))
                }
                SpecialOp::DrawRangeElements => (
                    arg(1) as i64 as u32,
                    arg(2) as i64 as u32,
                    arg(3),
                    arg(4),
                    arg(5),
                    None,
                ),
                _ => unreachable!(),
            };
            if special == SpecialOp::DrawRangeElements && end < start {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            let Some(count) = non_negative_i32(count_arg) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let kind = kind_arg as i64 as u32;
            let Some(index_size) = element_index_size(kind) else {
                context.record_error(GL_INVALID_ENUM);
                return (Some(0.), false);
            };
            let Some(offset) = non_negative_offset(offset_arg) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            let instances = match instances_arg {
                Some(v) => {
                    let Some(n) = non_negative_i32(v) else {
                        context.record_error(GL_INVALID_VALUE);
                        return (Some(0.), false);
                    };
                    n
                }
                None => 1,
            };
            if !offset.is_multiple_of(index_size) {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            // Never pass a raw offset as a client pointer when no
            // ELEMENT_ARRAY_BUFFER is bound.
            let elem_buf = context.bound_buffer(GL_ELEMENT_ARRAY_BUFFER).unwrap_or(0);
            if elem_buf == 0 {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            let elem_size = context.buffer_size(elem_buf);
            let Some(end_bytes) = (count as usize)
                .checked_mul(index_size)
                .and_then(|bytes| offset.checked_add(bytes))
            else {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            };
            if end_bytes > elem_size {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            if count == 0 || instances == 0 {
                return (Some(0.), false);
            }
            if let Err(code) = context.validate_vertex_attribs(None, instances as usize) {
                context.record_error(code);
                return (Some(0.), false);
            }
            // SAFETY: a non-zero ELEMENT_ARRAY_BUFFER is bound and covers
            // `[offset, offset + count * index_size]`, and enabled attribute
            // buffers are bound.
            unsafe {
                match special {
                    SpecialOp::DrawElements => {
                        (fns.DrawElements)(mode, count, kind, offset as isize);
                    }
                    SpecialOp::DrawElementsInstanced => {
                        (fns.DrawElementsInstanced)(mode, count, kind, offset as isize, instances);
                    }
                    SpecialOp::DrawRangeElements => {
                        (fns.DrawRangeElements)(mode, start, end, count, kind, offset as isize);
                    }
                    _ => unreachable!(),
                }
            }
            (Some(0.), drawing)
        }
        SpecialOp::CopyBufferSubData => {
            let read_target = arg(0) as i64 as u32;
            let write_target = arg(1) as i64 as u32;
            let (Some(read_buf), Some(write_buf)) = (
                context.bound_buffer(read_target),
                context.bound_buffer(write_target),
            ) else {
                context.record_error(GL_INVALID_ENUM);
                return (Some(0.), false);
            };
            let (Some(read_offset), Some(write_offset), Some(size)) = (
                non_negative_offset(arg(2)),
                non_negative_offset(arg(3)),
                non_negative_offset(arg(4)),
            ) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            if read_buf == 0 || write_buf == 0 {
                context.record_error(GL_INVALID_OPERATION);
                return (Some(0.), false);
            }
            let read_size = context.buffer_size(read_buf);
            let write_size = context.buffer_size(write_buf);
            let (Some(read_end), Some(write_end)) = (
                read_offset.checked_add(size),
                write_offset.checked_add(size),
            ) else {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            };
            if read_end > read_size || write_end > write_size {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            if read_buf == write_buf && read_offset < write_end && write_offset < read_end {
                context.record_error(GL_INVALID_VALUE);
                return (Some(0.), false);
            }
            // SAFETY: both buffers are bound and the read/write ranges are
            // within bounds and non-overlapping.
            unsafe {
                (fns.CopyBufferSubData)(
                    read_target,
                    write_target,
                    read_offset as isize,
                    write_offset as isize,
                    size as isize,
                );
            }
            (Some(0.), false)
        }
    }
}

/// Numeric call `op` on context `id`; NaN for an unknown op or context.
pub(crate) fn call(id: usize, op: usize, args: &[f64]) -> f64 {
    let Some((special, drawing)) = with_backend(|backend| {
        (
            backend.special.get(op).copied().flatten(),
            backend.drawing.get(op).copied().unwrap_or(false),
        )
    }) else {
        return f64::NAN;
    };
    let Some((result, did_draw)) = with_context_mut(id, |fns, context| {
        if let Some(special) = special {
            return dispatch_special(fns, context, special, op, args, drawing);
        }
        // SAFETY: the context is current; webgl.js passes the arguments each
        // op declares, and all pointer-taking ops are handled in `special`.
        (unsafe { dispatch(fns, op, args) }, drawing)
    }) else {
        return f64::NAN;
    };
    if did_draw {
        touch(id);
    }
    result.unwrap_or(f64::NAN)
}

/// Resizes context `id`'s drawing buffer (its canvas changed size).
pub(crate) fn resize(id: usize, width: u32, height: u32) {
    with_backend(|backend| {
        CONTEXTS.with(|contexts| {
            let mut contexts = contexts.borrow_mut();
            let Some(context) = contexts.get_mut(&id) else {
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
            .get(&id)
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
            .filter(|(_, c)| c.dirty && c.node.is_some())
            .map(|(&id, _)| id)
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
        let context = contexts.get_mut(&id)?;
        context.dirty = false;
        Some((context.node?, context.size, context.attributes))
    })?;
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    with_context(id, |fns, framebuffer| {
        // SAFETY: the context is current; `pixels` holds width x height RGBA
        // and pack pixel-store parameters are reset for the readback.
        unsafe {
            let (mut read, mut pack, mut alignment) = (0, 0, 0);
            let (mut row_length, mut skip_rows, mut skip_pixels) = (0, 0, 0);
            (fns.GetIntegerv)(GL_READ_FRAMEBUFFER_BINDING, &mut read);
            (fns.GetIntegerv)(GL_PIXEL_PACK_BUFFER_BINDING, &mut pack);
            (fns.GetIntegerv)(GL_PACK_ALIGNMENT, &mut alignment);
            (fns.GetIntegerv)(GL_PACK_ROW_LENGTH, &mut row_length);
            (fns.GetIntegerv)(GL_PACK_SKIP_ROWS, &mut skip_rows);
            (fns.GetIntegerv)(GL_PACK_SKIP_PIXELS, &mut skip_pixels);
            (fns.BindFramebuffer)(GL_READ_FRAMEBUFFER, framebuffer);
            (fns.BindBuffer)(GL_PIXEL_PACK_BUFFER, 0);
            (fns.PixelStorei)(GL_PACK_ALIGNMENT, 4);
            (fns.PixelStorei)(GL_PACK_ROW_LENGTH, 0);
            (fns.PixelStorei)(GL_PACK_SKIP_ROWS, 0);
            (fns.PixelStorei)(GL_PACK_SKIP_PIXELS, 0);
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
            (fns.PixelStorei)(GL_PACK_ROW_LENGTH, row_length);
            (fns.PixelStorei)(GL_PACK_SKIP_ROWS, skip_rows);
            (fns.PixelStorei)(GL_PACK_SKIP_PIXELS, skip_pixels);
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

    fn default_attributes() -> Attributes {
        Attributes {
            alpha: true,
            depth: true,
            stencil: false,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
        }
    }

    /// Clears a context and reads its drawing buffer back (skipped where the
    /// machine has no GLES).
    #[test]
    fn contexts_clear_and_read_back() {
        if !available() {
            eprintln!("no GLES: skipped");
            return;
        }
        let id = create(None, 4, 3, default_attributes()).unwrap();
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
        reset();
    }

    #[test]
    fn reset_and_context_cap() {
        if !available() {
            eprintln!("no GLES: skipped");
            return;
        }
        reset();
        let mut ids = Vec::new();
        for _ in 0..(MAX_CONTEXTS + 3) {
            ids.push(create(None, 4, 4, default_attributes()).unwrap());
        }
        // Oldest 3 contexts were evicted cleanly; newest MAX_CONTEXTS remain.
        for &evicted in &ids[..3] {
            assert_eq!(size(evicted), (0, 0));
            assert!(call(evicted, op("GetError"), &[]).is_nan());
        }
        for &alive in &ids[3..] {
            assert_eq!(size(alive), (4, 4));
            assert_eq!(call(alive, op("GetError"), &[]), 0.);
        }
        reset();
        for &id in &ids {
            assert_eq!(size(id), (0, 0));
        }
        // A fresh context can be created after reset.
        let fresh = create(None, 8, 8, default_attributes()).unwrap();
        assert_eq!(size(fresh), (8, 8));
        reset();
    }

    #[test]
    fn rejects_unbound_buffer_pointers() {
        if !available() {
            eprintln!("no GLES: skipped");
            return;
        }
        reset();
        let id = create(None, 4, 4, default_attributes()).unwrap();
        // Unbound ARRAY_BUFFER with raw pointer-like offset must not reach GLES.
        call(
            id,
            op("VertexAttribPointer"),
            &[0., 3., f64::from(0x1406u32), 0., 0., 0x4141_4140u32 as f64],
        );
        assert_eq!(
            call(id, op("GetError"), &[]),
            f64::from(GL_INVALID_OPERATION)
        );
        // Unbound ELEMENT_ARRAY_BUFFER with raw pointer-like offset.
        call(
            id,
            op("DrawElements"),
            &[4., 3., f64::from(0x1403u32), 0x4141_4140u32 as f64],
        );
        assert_eq!(
            call(id, op("GetError"), &[]),
            f64::from(GL_INVALID_OPERATION)
        );
        reset();
    }
}
