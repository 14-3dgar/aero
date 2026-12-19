
    // WebGL: WebGLRenderingContext, WebGL2RenderingContext, their object
    // types and extensions, over OpenGL ES 3 in the renderer (script/webgl.rs,
    // script/bindings/canvas/webgl.rs). A context draws into a framebuffer
    // that stands in for the default one; what it drew shows when the next
    // frame is painted. State script reads back (bindings, pixel storage
    // flags, synthesized errors) is mirrored here; the rest lives in GLES.
    // Reference: https://registry.khronos.org/webgl/specs/latest/
    const webgl = (() => {
      if (typeof N.webglOps !== 'function') return null;
      const OP = {};
      N.webglOps().forEach((name, index) => { OP[name] = index; });
      const call = N.webglCall;
      // WebGL 1 constants, then the ones WebGL 2 adds (values as in GLES).
      const GL1 = {DEPTH_BUFFER_BIT: 0x00000100, STENCIL_BUFFER_BIT: 0x00000400, COLOR_BUFFER_BIT: 0x00004000, POINTS: 0x0000, LINES: 0x0001, LINE_LOOP: 0x0002, LINE_STRIP: 0x0003, TRIANGLES: 0x0004, TRIANGLE_STRIP: 0x0005, TRIANGLE_FAN: 0x0006, ZERO: 0, ONE: 1, SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301, SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303, DST_ALPHA: 0x0304, ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307, SRC_ALPHA_SATURATE: 0x0308, FUNC_ADD: 0x8006, BLEND_EQUATION: 0x8009, BLEND_EQUATION_RGB: 0x8009, BLEND_EQUATION_ALPHA: 0x883D, FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B, BLEND_DST_RGB: 0x80C8, BLEND_SRC_RGB: 0x80C9, BLEND_DST_ALPHA: 0x80CA, BLEND_SRC_ALPHA: 0x80CB, CONSTANT_COLOR: 0x8001, ONE_MINUS_CONSTANT_COLOR: 0x8002, CONSTANT_ALPHA: 0x8003, ONE_MINUS_CONSTANT_ALPHA: 0x8004, BLEND_COLOR: 0x8005, ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893, ARRAY_BUFFER_BINDING: 0x8894, ELEMENT_ARRAY_BUFFER_BINDING: 0x8895, STREAM_DRAW: 0x88E0, STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8, BUFFER_SIZE: 0x8764, BUFFER_USAGE: 0x8765, CURRENT_VERTEX_ATTRIB: 0x8626, FRONT: 0x0404, BACK: 0x0405, FRONT_AND_BACK: 0x0408, CULL_FACE: 0x0B44, BLEND: 0x0BE2, DITHER: 0x0BD0, STENCIL_TEST: 0x0B90, DEPTH_TEST: 0x0B71, SCISSOR_TEST: 0x0C11, POLYGON_OFFSET_FILL: 0x8037, SAMPLE_ALPHA_TO_COVERAGE: 0x809E, SAMPLE_COVERAGE: 0x80A0, NO_ERROR: 0, INVALID_ENUM: 0x0500, INVALID_VALUE: 0x0501, INVALID_OPERATION: 0x0502, OUT_OF_MEMORY: 0x0505, CW: 0x0900, CCW: 0x0901, LINE_WIDTH: 0x0B21, ALIASED_POINT_SIZE_RANGE: 0x846D, ALIASED_LINE_WIDTH_RANGE: 0x846E, CULL_FACE_MODE: 0x0B45, FRONT_FACE: 0x0B46, DEPTH_RANGE: 0x0B70, DEPTH_WRITEMASK: 0x0B72, DEPTH_CLEAR_VALUE: 0x0B73, DEPTH_FUNC: 0x0B74, STENCIL_CLEAR_VALUE: 0x0B91, STENCIL_FUNC: 0x0B92, STENCIL_FAIL: 0x0B94, STENCIL_PASS_DEPTH_FAIL: 0x0B95, STENCIL_PASS_DEPTH_PASS: 0x0B96, STENCIL_REF: 0x0B97, STENCIL_VALUE_MASK: 0x0B93, STENCIL_WRITEMASK: 0x0B98, STENCIL_BACK_FUNC: 0x8800, STENCIL_BACK_FAIL: 0x8801, STENCIL_BACK_PASS_DEPTH_FAIL: 0x8802, STENCIL_BACK_PASS_DEPTH_PASS: 0x8803, STENCIL_BACK_REF: 0x8CA3, STENCIL_BACK_VALUE_MASK: 0x8CA4, STENCIL_BACK_WRITEMASK: 0x8CA5, VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10, COLOR_CLEAR_VALUE: 0x0C22, COLOR_WRITEMASK: 0x0C23, UNPACK_ALIGNMENT: 0x0CF5, PACK_ALIGNMENT: 0x0D05, MAX_TEXTURE_SIZE: 0x0D33, MAX_VIEWPORT_DIMS: 0x0D3A, SUBPIXEL_BITS: 0x0D50, RED_BITS: 0x0D52, GREEN_BITS: 0x0D53, BLUE_BITS: 0x0D54, ALPHA_BITS: 0x0D55, DEPTH_BITS: 0x0D56, STENCIL_BITS: 0x0D57, POLYGON_OFFSET_UNITS: 0x2A00, POLYGON_OFFSET_FACTOR: 0x8038, TEXTURE_BINDING_2D: 0x8069, SAMPLE_BUFFERS: 0x80A8, SAMPLES: 0x80A9, SAMPLE_COVERAGE_VALUE: 0x80AA, SAMPLE_COVERAGE_INVERT: 0x80AB, COMPRESSED_TEXTURE_FORMATS: 0x86A3, DONT_CARE: 0x1100, FASTEST: 0x1101, NICEST: 0x1102, GENERATE_MIPMAP_HINT: 0x8192, BYTE: 0x1400, UNSIGNED_BYTE: 0x1401, SHORT: 0x1402, UNSIGNED_SHORT: 0x1403, INT: 0x1404, UNSIGNED_INT: 0x1405, FLOAT: 0x1406, DEPTH_COMPONENT: 0x1902, ALPHA: 0x1906, RGB: 0x1907, RGBA: 0x1908, LUMINANCE: 0x1909, LUMINANCE_ALPHA: 0x190A, UNSIGNED_SHORT_4_4_4_4: 0x8033, UNSIGNED_SHORT_5_5_5_1: 0x8034, UNSIGNED_SHORT_5_6_5: 0x8363, FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, MAX_VERTEX_ATTRIBS: 0x8869, MAX_VERTEX_UNIFORM_VECTORS: 0x8DFB, MAX_VARYING_VECTORS: 0x8DFC, MAX_COMBINED_TEXTURE_IMAGE_UNITS: 0x8B4D, MAX_VERTEX_TEXTURE_IMAGE_UNITS: 0x8B4C, MAX_TEXTURE_IMAGE_UNITS: 0x8872, MAX_FRAGMENT_UNIFORM_VECTORS: 0x8DFD, SHADER_TYPE: 0x8B4F, DELETE_STATUS: 0x8B80, LINK_STATUS: 0x8B82, VALIDATE_STATUS: 0x8B83, ATTACHED_SHADERS: 0x8B85, ACTIVE_UNIFORMS: 0x8B86, ACTIVE_ATTRIBUTES: 0x8B89, SHADING_LANGUAGE_VERSION: 0x8B8C, CURRENT_PROGRAM: 0x8B8D, NEVER: 0x0200, LESS: 0x0201, EQUAL: 0x0202, LEQUAL: 0x0203, GREATER: 0x0204, NOTEQUAL: 0x0205, GEQUAL: 0x0206, ALWAYS: 0x0207, KEEP: 0x1E00, REPLACE: 0x1E01, INCR: 0x1E02, DECR: 0x1E03, INVERT: 0x150A, INCR_WRAP: 0x8507, DECR_WRAP: 0x8508, VENDOR: 0x1F00, RENDERER: 0x1F01, VERSION: 0x1F02, NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_NEAREST: 0x2700, LINEAR_MIPMAP_NEAREST: 0x2701, NEAREST_MIPMAP_LINEAR: 0x2702, LINEAR_MIPMAP_LINEAR: 0x2703, TEXTURE_MAG_FILTER: 0x2800, TEXTURE_MIN_FILTER: 0x2801, TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803, TEXTURE_2D: 0x0DE1, TEXTURE: 0x1702, TEXTURE_CUBE_MAP: 0x8513, TEXTURE_BINDING_CUBE_MAP: 0x8514, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515, TEXTURE_CUBE_MAP_NEGATIVE_X: 0x8516, TEXTURE_CUBE_MAP_POSITIVE_Y: 0x8517, TEXTURE_CUBE_MAP_NEGATIVE_Y: 0x8518, TEXTURE_CUBE_MAP_POSITIVE_Z: 0x8519, TEXTURE_CUBE_MAP_NEGATIVE_Z: 0x851A, MAX_CUBE_MAP_TEXTURE_SIZE: 0x851C, TEXTURE0: 0x84C0, TEXTURE1: 0x84C1, TEXTURE2: 0x84C2, TEXTURE3: 0x84C3, TEXTURE4: 0x84C4, TEXTURE5: 0x84C5, TEXTURE6: 0x84C6, TEXTURE7: 0x84C7, TEXTURE8: 0x84C8, TEXTURE9: 0x84C9, TEXTURE10: 0x84CA, TEXTURE11: 0x84CB, TEXTURE12: 0x84CC, TEXTURE13: 0x84CD, TEXTURE14: 0x84CE, TEXTURE15: 0x84CF, TEXTURE16: 0x84D0, TEXTURE17: 0x84D1, TEXTURE18: 0x84D2, TEXTURE19: 0x84D3, TEXTURE20: 0x84D4, TEXTURE21: 0x84D5, TEXTURE22: 0x84D6, TEXTURE23: 0x84D7, TEXTURE24: 0x84D8, TEXTURE25: 0x84D9, TEXTURE26: 0x84DA, TEXTURE27: 0x84DB, TEXTURE28: 0x84DC, TEXTURE29: 0x84DD, TEXTURE30: 0x84DE, TEXTURE31: 0x84DF, ACTIVE_TEXTURE: 0x84E0, REPEAT: 0x2901, CLAMP_TO_EDGE: 0x812F, MIRRORED_REPEAT: 0x8370, FLOAT_VEC2: 0x8B50, FLOAT_VEC3: 0x8B51, FLOAT_VEC4: 0x8B52, INT_VEC2: 0x8B53, INT_VEC3: 0x8B54, INT_VEC4: 0x8B55, BOOL: 0x8B56, BOOL_VEC2: 0x8B57, BOOL_VEC3: 0x8B58, BOOL_VEC4: 0x8B59, FLOAT_MAT2: 0x8B5A, FLOAT_MAT3: 0x8B5B, FLOAT_MAT4: 0x8B5C, SAMPLER_2D: 0x8B5E, SAMPLER_CUBE: 0x8B60, VERTEX_ATTRIB_ARRAY_ENABLED: 0x8622, VERTEX_ATTRIB_ARRAY_SIZE: 0x8623, VERTEX_ATTRIB_ARRAY_STRIDE: 0x8624, VERTEX_ATTRIB_ARRAY_TYPE: 0x8625, VERTEX_ATTRIB_ARRAY_NORMALIZED: 0x886A, VERTEX_ATTRIB_ARRAY_POINTER: 0x8645, VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: 0x889F, IMPLEMENTATION_COLOR_READ_TYPE: 0x8B9A, IMPLEMENTATION_COLOR_READ_FORMAT: 0x8B9B, COMPILE_STATUS: 0x8B81, LOW_FLOAT: 0x8DF0, MEDIUM_FLOAT: 0x8DF1, HIGH_FLOAT: 0x8DF2, LOW_INT: 0x8DF3, MEDIUM_INT: 0x8DF4, HIGH_INT: 0x8DF5, FRAMEBUFFER: 0x8D40, RENDERBUFFER: 0x8D41, RGBA4: 0x8056, RGB5_A1: 0x8057, RGB565: 0x8D62, DEPTH_COMPONENT16: 0x81A5, STENCIL_INDEX8: 0x8D48, DEPTH_STENCIL: 0x84F9, RENDERBUFFER_WIDTH: 0x8D42, RENDERBUFFER_HEIGHT: 0x8D43, RENDERBUFFER_INTERNAL_FORMAT: 0x8D44, RENDERBUFFER_RED_SIZE: 0x8D50, RENDERBUFFER_GREEN_SIZE: 0x8D51, RENDERBUFFER_BLUE_SIZE: 0x8D52, RENDERBUFFER_ALPHA_SIZE: 0x8D53, RENDERBUFFER_DEPTH_SIZE: 0x8D54, RENDERBUFFER_STENCIL_SIZE: 0x8D55, FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE: 0x8CD0, FRAMEBUFFER_ATTACHMENT_OBJECT_NAME: 0x8CD1, FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL: 0x8CD2, FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE: 0x8CD3, COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00, STENCIL_ATTACHMENT: 0x8D20, DEPTH_STENCIL_ATTACHMENT: 0x821A, NONE: 0, FRAMEBUFFER_COMPLETE: 0x8CD5, FRAMEBUFFER_INCOMPLETE_ATTACHMENT: 0x8CD6, FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: 0x8CD7, FRAMEBUFFER_INCOMPLETE_DIMENSIONS: 0x8CD9, FRAMEBUFFER_UNSUPPORTED: 0x8CDD, FRAMEBUFFER_BINDING: 0x8CA6, RENDERBUFFER_BINDING: 0x8CA7, MAX_RENDERBUFFER_SIZE: 0x84E8, INVALID_FRAMEBUFFER_OPERATION: 0x0506, UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241, CONTEXT_LOST_WEBGL: 0x9242, UNPACK_COLORSPACE_CONVERSION_WEBGL: 0x9243, BROWSER_DEFAULT_WEBGL: 0x9244};
      const GL2 = {READ_BUFFER: 0x0C02, UNPACK_ROW_LENGTH: 0x0CF2, UNPACK_SKIP_ROWS: 0x0CF3, UNPACK_SKIP_PIXELS: 0x0CF4, PACK_ROW_LENGTH: 0x0D02, PACK_SKIP_ROWS: 0x0D03, PACK_SKIP_PIXELS: 0x0D04, COLOR: 0x1800, DEPTH: 0x1801, STENCIL: 0x1802, RED: 0x1903, RGB8: 0x8051, RGBA8: 0x8058, RGB10_A2: 0x8059, TEXTURE_BINDING_3D: 0x806A, UNPACK_SKIP_IMAGES: 0x806D, UNPACK_IMAGE_HEIGHT: 0x806E, TEXTURE_3D: 0x806F, TEXTURE_WRAP_R: 0x8072, MAX_3D_TEXTURE_SIZE: 0x8073, UNSIGNED_INT_2_10_10_10_REV: 0x8368, MAX_ELEMENTS_VERTICES: 0x80E8, MAX_ELEMENTS_INDICES: 0x80E9, TEXTURE_MIN_LOD: 0x813A, TEXTURE_MAX_LOD: 0x813B, TEXTURE_BASE_LEVEL: 0x813C, TEXTURE_MAX_LEVEL: 0x813D, MIN: 0x8007, MAX: 0x8008, DEPTH_COMPONENT24: 0x81A6, MAX_TEXTURE_LOD_BIAS: 0x84FD, TEXTURE_COMPARE_MODE: 0x884C, TEXTURE_COMPARE_FUNC: 0x884D, CURRENT_QUERY: 0x8865, QUERY_RESULT: 0x8866, QUERY_RESULT_AVAILABLE: 0x8867, STREAM_READ: 0x88E1, STREAM_COPY: 0x88E2, STATIC_READ: 0x88E5, STATIC_COPY: 0x88E6, DYNAMIC_READ: 0x88E9, DYNAMIC_COPY: 0x88EA, MAX_DRAW_BUFFERS: 0x8824, DRAW_BUFFER0: 0x8825, DRAW_BUFFER1: 0x8826, DRAW_BUFFER2: 0x8827, DRAW_BUFFER3: 0x8828, DRAW_BUFFER4: 0x8829, DRAW_BUFFER5: 0x882A, DRAW_BUFFER6: 0x882B, DRAW_BUFFER7: 0x882C, DRAW_BUFFER8: 0x882D, DRAW_BUFFER9: 0x882E, DRAW_BUFFER10: 0x882F, DRAW_BUFFER11: 0x8830, DRAW_BUFFER12: 0x8831, DRAW_BUFFER13: 0x8832, DRAW_BUFFER14: 0x8833, DRAW_BUFFER15: 0x8834, MAX_FRAGMENT_UNIFORM_COMPONENTS: 0x8B49, MAX_VERTEX_UNIFORM_COMPONENTS: 0x8B4A, SAMPLER_3D: 0x8B5F, SAMPLER_2D_SHADOW: 0x8B62, FRAGMENT_SHADER_DERIVATIVE_HINT: 0x8B8B, PIXEL_PACK_BUFFER: 0x88EB, PIXEL_UNPACK_BUFFER: 0x88EC, PIXEL_PACK_BUFFER_BINDING: 0x88ED, PIXEL_UNPACK_BUFFER_BINDING: 0x88EF, FLOAT_MAT2x3: 0x8B65, FLOAT_MAT2x4: 0x8B66, FLOAT_MAT3x2: 0x8B67, FLOAT_MAT3x4: 0x8B68, FLOAT_MAT4x2: 0x8B69, FLOAT_MAT4x3: 0x8B6A, SRGB: 0x8C40, SRGB8: 0x8C41, SRGB8_ALPHA8: 0x8C43, COMPARE_REF_TO_TEXTURE: 0x884E, RGBA32F: 0x8814, RGB32F: 0x8815, RGBA16F: 0x881A, RGB16F: 0x881B, VERTEX_ATTRIB_ARRAY_INTEGER: 0x88FD, MAX_ARRAY_TEXTURE_LAYERS: 0x88FF, MIN_PROGRAM_TEXEL_OFFSET: 0x8904, MAX_PROGRAM_TEXEL_OFFSET: 0x8905, MAX_VARYING_COMPONENTS: 0x8B4B, TEXTURE_2D_ARRAY: 0x8C1A, TEXTURE_BINDING_2D_ARRAY: 0x8C1D, R11F_G11F_B10F: 0x8C3A, UNSIGNED_INT_10F_11F_11F_REV: 0x8C3B, RGB9_E5: 0x8C3D, UNSIGNED_INT_5_9_9_9_REV: 0x8C3E, TRANSFORM_FEEDBACK_BUFFER_MODE: 0x8C7F, MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: 0x8C80, TRANSFORM_FEEDBACK_VARYINGS: 0x8C83, TRANSFORM_FEEDBACK_BUFFER_START: 0x8C84, TRANSFORM_FEEDBACK_BUFFER_SIZE: 0x8C85, TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: 0x8C88, RASTERIZER_DISCARD: 0x8C89, MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: 0x8C8A, MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: 0x8C8B, INTERLEAVED_ATTRIBS: 0x8C8C, SEPARATE_ATTRIBS: 0x8C8D, TRANSFORM_FEEDBACK_BUFFER: 0x8C8E, TRANSFORM_FEEDBACK_BUFFER_BINDING: 0x8C8F, RGBA32UI: 0x8D70, RGB32UI: 0x8D71, RGBA16UI: 0x8D76, RGB16UI: 0x8D77, RGBA8UI: 0x8D7C, RGB8UI: 0x8D7D, RGBA32I: 0x8D82, RGB32I: 0x8D83, RGBA16I: 0x8D88, RGB16I: 0x8D89, RGBA8I: 0x8D8E, RGB8I: 0x8D8F, RED_INTEGER: 0x8D94, RGB_INTEGER: 0x8D98, RGBA_INTEGER: 0x8D99, SAMPLER_2D_ARRAY: 0x8DC1, SAMPLER_2D_ARRAY_SHADOW: 0x8DC4, SAMPLER_CUBE_SHADOW: 0x8DC5, UNSIGNED_INT_VEC2: 0x8DC6, UNSIGNED_INT_VEC3: 0x8DC7, UNSIGNED_INT_VEC4: 0x8DC8, INT_SAMPLER_2D: 0x8DCA, INT_SAMPLER_3D: 0x8DCB, INT_SAMPLER_CUBE: 0x8DCC, INT_SAMPLER_2D_ARRAY: 0x8DCF, UNSIGNED_INT_SAMPLER_2D: 0x8DD2, UNSIGNED_INT_SAMPLER_3D: 0x8DD3, UNSIGNED_INT_SAMPLER_CUBE: 0x8DD4, UNSIGNED_INT_SAMPLER_2D_ARRAY: 0x8DD7, DEPTH_COMPONENT32F: 0x8CAC, DEPTH32F_STENCIL8: 0x8CAD, FLOAT_32_UNSIGNED_INT_24_8_REV: 0x8DAD, FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: 0x8210, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE: 0x8211, FRAMEBUFFER_ATTACHMENT_RED_SIZE: 0x8212, FRAMEBUFFER_ATTACHMENT_GREEN_SIZE: 0x8213, FRAMEBUFFER_ATTACHMENT_BLUE_SIZE: 0x8214, FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE: 0x8215, FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE: 0x8216, FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE: 0x8217, FRAMEBUFFER_DEFAULT: 0x8218, UNSIGNED_INT_24_8: 0x84FA, DEPTH24_STENCIL8: 0x88F0, UNSIGNED_NORMALIZED: 0x8C17, DRAW_FRAMEBUFFER_BINDING: 0x8CA6, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9, READ_FRAMEBUFFER_BINDING: 0x8CAA, RENDERBUFFER_SAMPLES: 0x8CAB, FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER: 0x8CD4, MAX_COLOR_ATTACHMENTS: 0x8CDF, COLOR_ATTACHMENT1: 0x8CE1, COLOR_ATTACHMENT2: 0x8CE2, COLOR_ATTACHMENT3: 0x8CE3, COLOR_ATTACHMENT4: 0x8CE4, COLOR_ATTACHMENT5: 0x8CE5, COLOR_ATTACHMENT6: 0x8CE6, COLOR_ATTACHMENT7: 0x8CE7, COLOR_ATTACHMENT8: 0x8CE8, COLOR_ATTACHMENT9: 0x8CE9, COLOR_ATTACHMENT10: 0x8CEA, COLOR_ATTACHMENT11: 0x8CEB, COLOR_ATTACHMENT12: 0x8CEC, COLOR_ATTACHMENT13: 0x8CED, COLOR_ATTACHMENT14: 0x8CEE, COLOR_ATTACHMENT15: 0x8CEF, FRAMEBUFFER_INCOMPLETE_MULTISAMPLE: 0x8D56, MAX_SAMPLES: 0x8D57, HALF_FLOAT: 0x140B, RG: 0x8227, RG_INTEGER: 0x8228, R8: 0x8229, RG8: 0x822B, R16F: 0x822D, R32F: 0x822E, RG16F: 0x822F, RG32F: 0x8230, R8I: 0x8231, R8UI: 0x8232, R16I: 0x8233, R16UI: 0x8234, R32I: 0x8235, R32UI: 0x8236, RG8I: 0x8237, RG8UI: 0x8238, RG16I: 0x8239, RG16UI: 0x823A, RG32I: 0x823B, RG32UI: 0x823C, VERTEX_ARRAY_BINDING: 0x85B5, R8_SNORM: 0x8F94, RG8_SNORM: 0x8F95, RGB8_SNORM: 0x8F96, RGBA8_SNORM: 0x8F97, SIGNED_NORMALIZED: 0x8F9C, COPY_READ_BUFFER: 0x8F36, COPY_WRITE_BUFFER: 0x8F37, COPY_READ_BUFFER_BINDING: 0x8F36, COPY_WRITE_BUFFER_BINDING: 0x8F37, UNIFORM_BUFFER: 0x8A11, UNIFORM_BUFFER_BINDING: 0x8A28, UNIFORM_BUFFER_START: 0x8A29, UNIFORM_BUFFER_SIZE: 0x8A2A, MAX_VERTEX_UNIFORM_BLOCKS: 0x8A2B, MAX_FRAGMENT_UNIFORM_BLOCKS: 0x8A2D, MAX_COMBINED_UNIFORM_BLOCKS: 0x8A2E, MAX_UNIFORM_BUFFER_BINDINGS: 0x8A2F, MAX_UNIFORM_BLOCK_SIZE: 0x8A30, MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: 0x8A31, MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: 0x8A33, UNIFORM_BUFFER_OFFSET_ALIGNMENT: 0x8A34, ACTIVE_UNIFORM_BLOCKS: 0x8A36, UNIFORM_TYPE: 0x8A37, UNIFORM_SIZE: 0x8A38, UNIFORM_BLOCK_INDEX: 0x8A3A, UNIFORM_OFFSET: 0x8A3B, UNIFORM_ARRAY_STRIDE: 0x8A3C, UNIFORM_MATRIX_STRIDE: 0x8A3D, UNIFORM_IS_ROW_MAJOR: 0x8A3E, UNIFORM_BLOCK_BINDING: 0x8A3F, UNIFORM_BLOCK_DATA_SIZE: 0x8A40, UNIFORM_BLOCK_ACTIVE_UNIFORMS: 0x8A42, UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES: 0x8A43, UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER: 0x8A44, UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER: 0x8A46, INVALID_INDEX: 0xFFFFFFFF, MAX_VERTEX_OUTPUT_COMPONENTS: 0x9122, MAX_FRAGMENT_INPUT_COMPONENTS: 0x9125, MAX_SERVER_WAIT_TIMEOUT: 0x9111, OBJECT_TYPE: 0x9112, SYNC_CONDITION: 0x9113, SYNC_STATUS: 0x9114, SYNC_FLAGS: 0x9115, SYNC_FENCE: 0x9116, SYNC_GPU_COMMANDS_COMPLETE: 0x9117, UNSIGNALED: 0x9118, SIGNALED: 0x9119, ALREADY_SIGNALED: 0x911A, TIMEOUT_EXPIRED: 0x911B, CONDITION_SATISFIED: 0x911C, WAIT_FAILED: 0x911D, SYNC_FLUSH_COMMANDS_BIT: 0x00000001, VERTEX_ATTRIB_ARRAY_DIVISOR: 0x88FE, ANY_SAMPLES_PASSED: 0x8C2F, ANY_SAMPLES_PASSED_CONSERVATIVE: 0x8D6A, SAMPLER_BINDING: 0x8919, RGB10_A2UI: 0x906F, INT_2_10_10_10_REV: 0x8D9F, TRANSFORM_FEEDBACK: 0x8E22, TRANSFORM_FEEDBACK_PAUSED: 0x8E23, TRANSFORM_FEEDBACK_ACTIVE: 0x8E24, TRANSFORM_FEEDBACK_BINDING: 0x8E25, TEXTURE_IMMUTABLE_FORMAT: 0x912F, MAX_ELEMENT_INDEX: 0x8D6B, TEXTURE_IMMUTABLE_LEVELS: 0x82DF, TIMEOUT_IGNORED: -1, MAX_CLIENT_WAIT_TIMEOUT_WEBGL: 0x9247};

      const GL = Object.assign({}, GL1, GL2);
      const STATE = new WeakMap();
      const OBJECT = Symbol('webgl object');
      const S = context => {
        const state = STATE.get(context);
        if (state === undefined) throw new TypeError('Illegal invocation');
        return state;
      };
      const fail = (st, code) => { if (st.errors.length < 8 && !st.errors.includes(code)) st.errors.push(code); };

      // Object types: script cannot construct them.
      const objectType = tag => {
        const Type = {[tag]: class { constructor(token) { if (token !== TOKEN) throw new TypeError('Illegal constructor'); } }}[tag];
        finish(Type, tag);
        return Type;
      };
      const WebGLBuffer = objectType('WebGLBuffer'), WebGLTexture = objectType('WebGLTexture');
      const WebGLProgram = objectType('WebGLProgram'), WebGLShader = objectType('WebGLShader');
      const WebGLFramebuffer = objectType('WebGLFramebuffer'), WebGLRenderbuffer = objectType('WebGLRenderbuffer');
      const WebGLUniformLocation = objectType('WebGLUniformLocation');
      const WebGLVertexArrayObject = objectType('WebGLVertexArrayObject');
      const WebGLVertexArrayObjectOES = objectType('WebGLVertexArrayObjectOES');
      const WebGLQuery = objectType('WebGLQuery'), WebGLSampler = objectType('WebGLSampler');
      const WebGLSync = objectType('WebGLSync'), WebGLTransformFeedback = objectType('WebGLTransformFeedback');
      class WebGLActiveInfo {
        #size; #type; #name;
        constructor(token, size, type, name) {
          if (token !== TOKEN) throw new TypeError('Illegal constructor');
          this.#size = size; this.#type = type; this.#name = name;
        }
        get size() { return this.#size; }
        get type() { return this.#type; }
        get name() { return this.#name; }
      }
      finish(WebGLActiveInfo, 'WebGLActiveInfo');
      class WebGLShaderPrecisionFormat {
        #min; #max; #precision;
        constructor(token, min, max, precision) {
          if (token !== TOKEN) throw new TypeError('Illegal constructor');
          this.#min = min; this.#max = max; this.#precision = precision;
        }
        get rangeMin() { return this.#min; }
        get rangeMax() { return this.#max; }
        get precision() { return this.#precision; }
      }
      finish(WebGLShaderPrecisionFormat, 'WebGLShaderPrecisionFormat');
      class WebGLContextEvent extends Event {
        #message;
        constructor(type, init = undefined) {
          super(type, init);
          this.#message = init != null && init.statusMessage !== undefined ? String(init.statusMessage) : '';
        }
        get statusMessage() { return this.#message; }
      }
      finish(WebGLContextEvent, 'WebGLContextEvent');

      // GL object kinds of webglGen and webglDelete.
      const BUFFER = 0, TEXTURE = 1, FRAMEBUFFER = 2, RENDERBUFFER = 3, VERTEX_ARRAY = 4, QUERY = 5, SAMPLER = 6, FEEDBACK = 7;
      const make = (Type, st, name, extra = undefined) => {
        const object = new Type(TOKEN);
        Object.defineProperty(object, OBJECT, {value: Object.assign({st, name, deleted: false}, extra)});
        return object;
      };
      // The GL name of 'object' (0 for null), or undefined (after an
      // INVALID_OPERATION) when it belongs to another context or is deleted.
      const nameOf = (st, object, Type) => {
        if (object === null || object === undefined) return 0;
        const record = object[OBJECT];
        if (!(object instanceof Type) || record === undefined) throw new TypeError('Argument is not a ' + Type.name);
        if (record.st !== st || record.deleted) { fail(st, GL.INVALID_OPERATION); return undefined; }
        return record.name;
      };
      const create = (st, Type, kind) => make(Type, st, N.webglGen(st.id, kind));
      const remove = (st, object, Type, kind) => {
        if (object === null || object === undefined) return false;
        const name = nameOf(st, object, Type);
        if (name === undefined || name === 0) return false;
        object[OBJECT].deleted = true;
        N.webglDelete(st.id, kind, name);
        return true;
      };
      const op = (st, name, ...args) => call(st.id, OP[name], ...args);

      // A Uint8Array view of buffer data (an ArrayBuffer or ArrayBufferView,
      // from element 'offset', 'length' elements or the rest).
      const bytesOf = (data, offset = 0, length = 0) => {
        if (data instanceof ArrayBuffer || (typeof SharedArrayBuffer === 'function' && data instanceof SharedArrayBuffer)) return new Uint8Array(data);
        if (!ArrayBuffer.isView(data)) throw new TypeError('Argument is not an ArrayBuffer or ArrayBufferView');
        const size = data.BYTES_PER_ELEMENT || 1;
        const start = data.byteOffset + (offset >>> 0) * size;
        const count = length ? (length >>> 0) * size : data.byteLength - (offset >>> 0) * size;
        return new Uint8Array(data.buffer, start, Math.max(0, count));
      };
      const typed = (Type, data, offset = 0, length = 0) => {
        if (!(data instanceof Type)) data = Type.from(data);
        if (offset || length) data = data.subarray(offset >>> 0, length ? (offset >>> 0) + (length >>> 0) : undefined);
        return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      };
      // Bytes per pixel of a format and type.
      const pixelBytes = (format, type) => {
        switch (type) {
          case GL.UNSIGNED_SHORT_5_6_5: case GL.UNSIGNED_SHORT_4_4_4_4: case GL.UNSIGNED_SHORT_5_5_5_1: return 2;
          case GL.UNSIGNED_INT_2_10_10_10_REV: case GL.UNSIGNED_INT_10F_11F_11F_REV: case GL.UNSIGNED_INT_5_9_9_9_REV: case GL.UNSIGNED_INT_24_8: case 0x84FA: return 4;
          case GL.FLOAT_32_UNSIGNED_INT_24_8_REV: return 8;
        }
        const size = type === GL.UNSIGNED_BYTE || type === GL.BYTE ? 1 : type === GL.FLOAT || type === GL.INT || type === GL.UNSIGNED_INT ? 4 : 2;
        switch (format) {
          case GL.RGBA: case GL.RGBA_INTEGER: case GL.SRGB8_ALPHA8: return 4 * size;
          case GL.RGB: case GL.RGB_INTEGER: case GL.SRGB: return 3 * size;
          case GL.LUMINANCE_ALPHA: case GL.RG: case GL.RG_INTEGER: return 2 * size;
          default: return size;
        }
      };
      // 'pixels' (width x height rows, padded to 'alignment') bottom row first.
      const flipRows = (pixels, width, height, format, type, alignment) => {
        if (width <= 0 || height < 2 || alignment <= 0) return pixels;
        const row = Math.ceil(width * pixelBytes(format, type) / alignment) * alignment;
        if (!Number.isFinite(row) || row <= 0 || pixels.length < row * height) return pixels;
        const out = new Uint8Array(pixels.length);
        for (let y = 0; y < height; y++) out.set(pixels.subarray(y * row, (y + 1) * row), (height - 1 - y) * row);
        return out;
      };

      const vaoRecord = st => st.vao === null ? st.defaultVao : st.vao[OBJECT];
      const unitRecord = st => st.units[st.unit] || (st.units[st.unit] = {});
      // Buffer binding slots kept per context (the element array one is the
      // vertex array object's).
      const BUFFER_SLOTS = {
        [GL.ARRAY_BUFFER]: 'array', [GL.COPY_READ_BUFFER]: 'copyRead', [GL.COPY_WRITE_BUFFER]: 'copyWrite',
        [GL.PIXEL_PACK_BUFFER]: 'pixelPack', [GL.PIXEL_UNPACK_BUFFER]: 'pixelUnpack', [GL.UNIFORM_BUFFER]: 'uniform',
        [GL.TRANSFORM_FEEDBACK_BUFFER]: 'feedback',
      };
      const BOOLEANS = new Set([GL.BLEND, GL.CULL_FACE, GL.DEPTH_TEST, GL.DEPTH_WRITEMASK, GL.DITHER, GL.POLYGON_OFFSET_FILL,
        GL.SAMPLE_ALPHA_TO_COVERAGE, GL.SAMPLE_COVERAGE, GL.SAMPLE_COVERAGE_INVERT, GL.SCISSOR_TEST, GL.STENCIL_TEST,
        GL.RASTERIZER_DISCARD, GL.TRANSFORM_FEEDBACK_ACTIVE, GL.TRANSFORM_FEEDBACK_PAUSED]);
      const FLOATS = {[GL.DEPTH_CLEAR_VALUE]: 1, [GL.LINE_WIDTH]: 1, [GL.POLYGON_OFFSET_FACTOR]: 1, [GL.POLYGON_OFFSET_UNITS]: 1,
        [GL.SAMPLE_COVERAGE_VALUE]: 1, [GL.MAX_TEXTURE_LOD_BIAS]: 1, 0x84FF: 1, [GL.ALIASED_LINE_WIDTH_RANGE]: 2,
        [GL.ALIASED_POINT_SIZE_RANGE]: 2, [GL.DEPTH_RANGE]: 2, [GL.BLEND_COLOR]: 4, [GL.COLOR_CLEAR_VALUE]: 4};
      const INT_ARRAYS = {[GL.MAX_VIEWPORT_DIMS]: 2, [GL.SCISSOR_BOX]: 4, [GL.VIEWPORT]: 4};
      const UNSIGNED = new Set([GL.STENCIL_VALUE_MASK, GL.STENCIL_WRITEMASK, GL.STENCIL_BACK_VALUE_MASK, GL.STENCIL_BACK_WRITEMASK]);

      // Extensions: name -> [versions offering it, constants, methods (given
      // the context state)].
      const DRAW_BUFFERS_WEBGL = {MAX_COLOR_ATTACHMENTS_WEBGL: 0x8CDF, MAX_DRAW_BUFFERS_WEBGL: 0x8824};
      for (let i = 0; i < 16; i++) { DRAW_BUFFERS_WEBGL['COLOR_ATTACHMENT' + i + '_WEBGL'] = 0x8CE0 + i; DRAW_BUFFERS_WEBGL['DRAW_BUFFER' + i + '_WEBGL'] = 0x8825 + i; }
      const EXTENSIONS = {
        ANGLE_instanced_arrays: [1, {VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88FE}, st => ({
          drawArraysInstancedANGLE: (mode, first, count, instances) => { op(st, 'DrawArraysInstanced', mode, first, count, instances); },
          drawElementsInstancedANGLE: (mode, count, type, offset, instances) => { op(st, 'DrawElementsInstanced', mode, count, type, offset, instances); },
          vertexAttribDivisorANGLE: (index, divisor) => { op(st, 'VertexAttribDivisor', index, divisor); },
        })],
        OES_vertex_array_object: [1, {VERTEX_ARRAY_BINDING_OES: 0x85B5}, st => ({
          createVertexArrayOES: () => make(WebGLVertexArrayObjectOES, st, N.webglGen(st.id, VERTEX_ARRAY), {element: null}),
          deleteVertexArrayOES: vao => { if (vao !== null && vao === st.vao) bindVertexArray(st, null); remove(st, vao, WebGLVertexArrayObjectOES, VERTEX_ARRAY); },
          isVertexArrayOES: vao => vao instanceof WebGLVertexArrayObjectOES && vao[OBJECT].st === st && !vao[OBJECT].deleted,
          bindVertexArrayOES: vao => bindVertexArray(st, vao, WebGLVertexArrayObjectOES),
        })],
        WEBGL_draw_buffers: [1, DRAW_BUFFERS_WEBGL, st => ({drawBuffersWEBGL: buffers => drawBuffers(st, buffers)})],
        OES_element_index_uint: [1, {}],
        OES_standard_derivatives: [1, {FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B}],
        OES_texture_float: [1, {}],
        OES_texture_half_float: [1, {HALF_FLOAT_OES: 0x8D61}],
        OES_texture_half_float_linear: [1, {}],
        OES_texture_float_linear: [3, {}],
        OES_fbo_render_mipmap: [1, {}],
        WEBGL_depth_texture: [1, {UNSIGNED_INT_24_8_WEBGL: 0x84FA}],
        EXT_blend_minmax: [1, {MIN_EXT: 0x8007, MAX_EXT: 0x8008}],
        EXT_frag_depth: [1, {}],
        EXT_shader_texture_lod: [1, {}],
        EXT_color_buffer_half_float: [3, {RGBA16F_EXT: 0x881A, RGB16F_EXT: 0x881B, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211, UNSIGNED_NORMALIZED_EXT: 0x8C17}],
        WEBGL_color_buffer_float: [1, {RGBA32F_EXT: 0x8814, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT: 0x8211, UNSIGNED_NORMALIZED_EXT: 0x8C17}],
        EXT_color_buffer_float: [2, {}],
        EXT_float_blend: [3, {}],
        EXT_texture_filter_anisotropic: [3, {TEXTURE_MAX_ANISOTROPY_EXT: 0x84FE, MAX_TEXTURE_MAX_ANISOTROPY_EXT: 0x84FF}],
        KHR_parallel_shader_compile: [3, {COMPLETION_STATUS_KHR: 0x91B1}],
        WEBGL_debug_renderer_info: [3, {UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246}],
        WEBGL_lose_context: [3, {}, () => ({loseContext() {}, restoreContext() {}})],
      };

      const bindVertexArray = (st, vao, Type = WebGLVertexArrayObject) => {
        const name = nameOf(st, vao, Type);
        if (name === undefined) return;
        st.vao = vao === undefined ? null : vao;
        op(st, 'BindVertexArray', name);
      };
      // drawBuffers with BACK meaning the default framebuffer's color buffer.
      const drawBuffers = (st, buffers) => {
        const list = Uint32Array.from(buffers, value => st.draw === null && value === GL.BACK ? GL.COLOR_ATTACHMENT0 : value);
        N.webglDrawBuffers(st.id, new Uint8Array(list.buffer));
      };
      const uniformLocation = (st, location) => {
        if (location === null || location === undefined) return undefined;
        if (!(location instanceof WebGLUniformLocation)) throw new TypeError('Argument is not a WebGLUniformLocation');
        const record = location[OBJECT];
        if (record.st !== st || record.program !== st.program) { fail(st, GL.INVALID_OPERATION); return undefined; }
        return record.name;
      };
      // texImage2D / texSubImage2D from an image source; sub with x, y.
      const texFromSource = (st, sub, target, level, a, b, format, type, source) => {
        if (source !== null && typeof source === 'object' && source.data instanceof Uint8ClampedArray && typeof source.width === 'number' && !(source instanceof Element)) {
          const width = source.width, height = source.height;
          let pixels = new Uint8Array(source.data.buffer, source.data.byteOffset, source.data.byteLength);
          if (st.flipY) pixels = flipRows(pixels, width, height, GL.RGBA, GL.UNSIGNED_BYTE, 4);
          N.webglPixelStore(st.id, GL.UNPACK_ALIGNMENT, 1);
          if (sub) N.webglTexImage(st.id, 1, pixels, target, level, a, b, width, height, format, type);
          else N.webglTexImage(st.id, 0, pixels, target, level, a, width, height, 0, format, type);
          N.webglPixelStore(st.id, GL.UNPACK_ALIGNMENT, st.unpackAlignment);
          return;
        }
        if (source instanceof Element && source.localName === 'canvas' && STATE.has(contexts.get(source))) return;
        const image = imageSource(source, sub ? 'texSubImage2D' : 'texImage2D');
        if (image === null) return;
        if (image.source === null) {
          if (!sub) N.webglTexImage(st.id, 0, null, target, level, a, image.width, image.height, 0, format, type);
          return;
        }
        N.webglTexImageSource(st.id, sub, image.source, target, level, a, b, format, type, st.flipY, st.premultiply);
      };

      // Members of WebGLRenderingContext (and WebGL2RenderingContext).
      const members1 = {
        get canvas() { return S(this).canvas; },
        get drawingBufferWidth() { return N.webglSize(S(this).id)[0]; },
        get drawingBufferHeight() { return N.webglSize(S(this).id)[1]; },
        get drawingBufferColorSpace() { S(this); return 'srgb'; },
        set drawingBufferColorSpace(value) { S(this); },
        getContextAttributes() { return Object.assign({}, S(this).attributes); },
        isContextLost() { return N.webglSize(S(this).id)[0] === 0; },
        getSupportedExtensions() {
          const st = S(this);
          return Object.keys(EXTENSIONS).filter(name => EXTENSIONS[name][0] & st.version);
        },
        getExtension(name) {
          const st = S(this);
          name = String(name);
          const key = Object.keys(EXTENSIONS).find(known => known.toLowerCase() === name.toLowerCase());
          if (key === undefined || !(EXTENSIONS[key][0] & st.version)) return null;
          if (!(key in st.extensions)) {
            const [, constants, methods] = EXTENSIONS[key];
            const extension = Object.assign({}, constants, methods === undefined ? {} : methods(st));
            Object.defineProperty(extension, Symbol.toStringTag, {value: key});
            st.extensions[key] = extension;
          }
          return st.extensions[key];
        },
        activeTexture(texture) { const st = S(this); st.unit = (texture >>> 0) - GL.TEXTURE0; op(st, 'ActiveTexture', texture); },
        attachShader(program, shader) {
          const st = S(this), p = nameOf(st, program, WebGLProgram), s = nameOf(st, shader, WebGLShader);
          if (p === undefined || s === undefined) return;
          program[OBJECT].shaders.add(shader);
          op(st, 'AttachShader', p, s);
        },
        bindAttribLocation(program, index, name) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (p !== undefined) N.webglBindAttribLocation(st.id, p, index >>> 0, String(name));
        },
        bindBuffer(target, buffer) {
          const st = S(this), name = nameOf(st, buffer, WebGLBuffer);
          if (name === undefined) return;
          target >>>= 0;
          buffer = buffer === undefined ? null : buffer;
          if (target === GL.ELEMENT_ARRAY_BUFFER) vaoRecord(st).element = buffer;
          else if (target in BUFFER_SLOTS) st.buffers[BUFFER_SLOTS[target]] = buffer;
          op(st, 'BindBuffer', target, name);
        },
        bindFramebuffer(target, framebuffer) {
          const st = S(this), name = nameOf(st, framebuffer, WebGLFramebuffer);
          if (name === undefined) return;
          framebuffer = framebuffer === undefined ? null : framebuffer;
          target >>>= 0;
          if (target !== GL.READ_FRAMEBUFFER) st.draw = framebuffer;
          if (target !== GL.DRAW_FRAMEBUFFER) st.read = framebuffer;
          op(st, 'BindFramebuffer', target, name);
        },
        bindRenderbuffer(target, renderbuffer) {
          const st = S(this), name = nameOf(st, renderbuffer, WebGLRenderbuffer);
          if (name === undefined) return;
          st.renderbuffer = renderbuffer === undefined ? null : renderbuffer;
          op(st, 'BindRenderbuffer', target, name);
        },
        bindTexture(target, texture) {
          const st = S(this), name = nameOf(st, texture, WebGLTexture);
          if (name === undefined) return;
          unitRecord(st)[target >>> 0] = texture === undefined ? null : texture;
          op(st, 'BindTexture', target, name);
        },
        blendColor(r, g, b, a) { op(S(this), 'BlendColor', r, g, b, a); },
        blendEquation(mode) { op(S(this), 'BlendEquation', mode); },
        blendEquationSeparate(rgb, alpha) { op(S(this), 'BlendEquationSeparate', rgb, alpha); },
        blendFunc(source, destination) { op(S(this), 'BlendFunc', source, destination); },
        blendFuncSeparate(a, b, c, d) { op(S(this), 'BlendFuncSeparate', a, b, c, d); },
        bufferData(target, data, usage, offset = 0, length = 0) {
          const st = S(this);
          if (typeof data === 'number') return N.webglBufferData(st.id, target, data, usage);
          if (data === null || data === undefined) return fail(st, GL.INVALID_VALUE);
          N.webglBufferData(st.id, target, bytesOf(data, offset, length), usage);
        },
        bufferSubData(target, dstOffset, data, offset = 0, length = 0) {
          const st = S(this);
          if (data === null || data === undefined) return fail(st, GL.INVALID_VALUE);
          N.webglBufferSubData(st.id, target, +dstOffset, bytesOf(data, offset, length));
        },
        checkFramebufferStatus(target) { return op(S(this), 'CheckFramebufferStatus', target); },
        clear(mask) { op(S(this), 'Clear', mask); },
        clearColor(r, g, b, a) { op(S(this), 'ClearColor', r, g, b, a); },
        clearDepth(depth) { op(S(this), 'ClearDepthf', depth); },
        clearStencil(stencil) { op(S(this), 'ClearStencil', stencil); },
        colorMask(r, g, b, a) { op(S(this), 'ColorMask', !!r, !!g, !!b, !!a); },
        compileShader(shader) { const st = S(this), s = nameOf(st, shader, WebGLShader); if (s) op(st, 'CompileShader', s); },
        compressedTexImage2D(target, level, internal, width, height, border, data, offset = 0, length = 0) {
          const st = S(this);
          N.webglTexImage(st.id, 4, typeof data === 'number' ? data : bytesOf(data, offset, length), target, level, internal, width, height, border);
        },
        compressedTexSubImage2D(target, level, x, y, width, height, format, data, offset = 0, length = 0) {
          const st = S(this);
          N.webglTexImage(st.id, 5, typeof data === 'number' ? data : bytesOf(data, offset, length), target, level, x, y, width, height, format);
        },
        copyTexImage2D(target, level, internal, x, y, width, height, border) { op(S(this), 'CopyTexImage2D', target, level, internal, x, y, width, height, border); },
        copyTexSubImage2D(target, level, xoffset, yoffset, x, y, width, height) { op(S(this), 'CopyTexSubImage2D', target, level, xoffset, yoffset, x, y, width, height); },
        createBuffer() { return create(S(this), WebGLBuffer, BUFFER); },
        createFramebuffer() { return create(S(this), WebGLFramebuffer, FRAMEBUFFER); },
        createRenderbuffer() { return create(S(this), WebGLRenderbuffer, RENDERBUFFER); },
        createTexture() { return create(S(this), WebGLTexture, TEXTURE); },
        createProgram() { const st = S(this); return make(WebGLProgram, st, op(st, 'CreateProgram'), {shaders: new Set()}); },
        createShader(type) {
          const st = S(this), name = op(st, 'CreateShader', type);
          if (!name) { fail(st, GL.INVALID_ENUM); return null; }
          return make(WebGLShader, st, name, {type: type >>> 0, source: ''});
        },
        cullFace(mode) { op(S(this), 'CullFace', mode); },
        deleteBuffer(buffer) {
          const st = S(this);
          if (!remove(st, buffer, WebGLBuffer, BUFFER)) return;
          for (const slot of Object.values(BUFFER_SLOTS)) if (st.buffers[slot] === buffer) st.buffers[slot] = null;
          if (vaoRecord(st).element === buffer) vaoRecord(st).element = null;
        },
        deleteFramebuffer(framebuffer) {
          const st = S(this);
          if (!remove(st, framebuffer, WebGLFramebuffer, FRAMEBUFFER)) return;
          if (st.draw === framebuffer) { st.draw = null; op(st, 'BindFramebuffer', GL.DRAW_FRAMEBUFFER, 0); }
          if (st.read === framebuffer) { st.read = null; op(st, 'BindFramebuffer', GL.READ_FRAMEBUFFER, 0); }
        },
        deleteRenderbuffer(renderbuffer) {
          const st = S(this);
          if (remove(st, renderbuffer, WebGLRenderbuffer, RENDERBUFFER) && st.renderbuffer === renderbuffer) st.renderbuffer = null;
        },
        deleteTexture(texture) {
          const st = S(this);
          if (!remove(st, texture, WebGLTexture, TEXTURE)) return;
          for (const unit of st.units) if (unit) for (const key of Object.keys(unit)) if (unit[key] === texture) unit[key] = null;
        },
        deleteProgram(program) {
          const st = S(this), name = nameOf(st, program, WebGLProgram);
          if (!name) return;
          program[OBJECT].deleted = true;
          op(st, 'DeleteProgram', name);
        },
        deleteShader(shader) {
          const st = S(this), name = nameOf(st, shader, WebGLShader);
          if (!name) return;
          shader[OBJECT].deleted = true;
          op(st, 'DeleteShader', name);
        },
        depthFunc(func) { op(S(this), 'DepthFunc', func); },
        depthMask(flag) { op(S(this), 'DepthMask', !!flag); },
        depthRange(near, far) { op(S(this), 'DepthRangef', near, far); },
        detachShader(program, shader) {
          const st = S(this), p = nameOf(st, program, WebGLProgram), s = nameOf(st, shader, WebGLShader);
          if (p === undefined || s === undefined) return;
          program[OBJECT].shaders.delete(shader);
          op(st, 'DetachShader', p, s);
        },
        disable(cap) { op(S(this), 'Disable', cap); },
        disableVertexAttribArray(index) { op(S(this), 'DisableVertexAttribArray', index); },
        drawArrays(mode, first, count) { op(S(this), 'DrawArrays', mode, first, count); },
        drawElements(mode, count, type, offset) { op(S(this), 'DrawElements', mode, count, type, offset); },
        enable(cap) { op(S(this), 'Enable', cap); },
        enableVertexAttribArray(index) { op(S(this), 'EnableVertexAttribArray', index); },
        finish() { op(S(this), 'Finish'); },
        flush() { op(S(this), 'Flush'); },
        framebufferRenderbuffer(target, attachment, renderbufferTarget, renderbuffer) {
          const st = S(this), name = nameOf(st, renderbuffer, WebGLRenderbuffer);
          if (name !== undefined) op(st, 'FramebufferRenderbuffer', target, attachment, renderbufferTarget, name);
        },
        framebufferTexture2D(target, attachment, textarget, texture, level) {
          const st = S(this), name = nameOf(st, texture, WebGLTexture);
          if (name !== undefined) op(st, 'FramebufferTexture2D', target, attachment, textarget, name, level);
        },
        frontFace(mode) { op(S(this), 'FrontFace', mode); },
        generateMipmap(target) { op(S(this), 'GenerateMipmap', target); },
        getActiveAttrib(program, index) { return activeInfo(S(this), program, index, false); },
        getActiveUniform(program, index) { return activeInfo(S(this), program, index, true); },
        getAttachedShaders(program) {
          const st = S(this);
          return nameOf(st, program, WebGLProgram) ? [...program[OBJECT].shaders] : null;
        },
        getAttribLocation(program, name) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          return p ? N.webglLocation(st.id, 0, p, String(name)) : -1;
        },
        getBufferParameter(target, pname) { return N.webglGet(S(this).id, 5, target, pname, 0, 1); },
        getError() {
          const st = S(this);
          return st.errors.length ? st.errors.shift() : op(st, 'GetError');
        },
        getFramebufferAttachmentParameter(target, attachment, pname) {
          const st = S(this);
          if (pname === GL.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) return null;
          return N.webglGet(st.id, 9, target, attachment, pname, 1);
        },
        getParameter(pname) { return parameter(S(this), pname >>> 0); },
        getProgramParameter(program, pname) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (!p) return null;
          pname >>>= 0;
          if (pname === 0x91B1) return true;
          if (pname === GL.DELETE_STATUS) return program[OBJECT].deleted;
          const value = N.webglGet(st.id, 4, p, pname, 0, 1);
          return pname === GL.LINK_STATUS || pname === GL.VALIDATE_STATUS ? !!value : value;
        },
        getProgramInfoLog(program) { const st = S(this), p = nameOf(st, program, WebGLProgram); return p ? N.webglInfoLog(st.id, true, p) : null; },
        getRenderbufferParameter(target, pname) { return N.webglGet(S(this).id, 6, target, pname, 0, 1); },
        getShaderParameter(shader, pname) {
          const st = S(this), s = nameOf(st, shader, WebGLShader);
          if (!s) return null;
          pname >>>= 0;
          if (pname === 0x91B1) return true;
          if (pname === GL.DELETE_STATUS) return shader[OBJECT].deleted;
          const value = N.webglGet(st.id, 3, s, pname, 0, 1);
          return pname === GL.COMPILE_STATUS ? !!value : value;
        },
        getShaderPrecisionFormat(shaderType, precisionType) {
          const st = S(this), [min, max, precision] = N.webglGet(st.id, 17, shaderType, precisionType, 0, 3);
          return new WebGLShaderPrecisionFormat(TOKEN, min, max, precision);
        },
        getShaderInfoLog(shader) { const st = S(this), s = nameOf(st, shader, WebGLShader); return s ? N.webglInfoLog(st.id, false, s) : null; },
        getShaderSource(shader) { const st = S(this); return nameOf(st, shader, WebGLShader) ? shader[OBJECT].source : null; },
        getTexParameter(target, pname) {
          const st = S(this);
          pname >>>= 0;
          const float = pname === 0x84FE || pname === GL.TEXTURE_MIN_LOD || pname === GL.TEXTURE_MAX_LOD;
          const value = N.webglGet(st.id, float ? 8 : 7, target, pname, 0, 1);
          return pname === GL.TEXTURE_IMMUTABLE_FORMAT ? !!value : value;
        },
        getUniform(program, location) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (!p || !(location instanceof WebGLUniformLocation)) return null;
          return N.webglGet(st.id, 18, p, location[OBJECT].name, 0, 1);
        },
        getUniformLocation(program, name) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (!p) return null;
          const location = N.webglLocation(st.id, 1, p, String(name));
          return location < 0 ? null : make(WebGLUniformLocation, st, location, {program});
        },
        getVertexAttrib(index, pname) {
          const st = S(this);
          pname >>>= 0;
          if (pname === GL.CURRENT_VERTEX_ATTRIB) return new Float32Array(N.webglGet(st.id, 11, index, pname, 0, 4));
          if (pname === GL.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) return null;
          const value = N.webglGet(st.id, 10, index, pname, 0, 1);
          return pname === GL.VERTEX_ATTRIB_ARRAY_ENABLED || pname === GL.VERTEX_ATTRIB_ARRAY_NORMALIZED || pname === GL.VERTEX_ATTRIB_ARRAY_INTEGER ? !!value : value;
        },
        getVertexAttribOffset(index, pname) { S(this); return 0; },
        hint(target, mode) { op(S(this), 'Hint', target, mode); },
        isBuffer(buffer) { const st = S(this); return buffer instanceof WebGLBuffer && buffer[OBJECT].st === st && !buffer[OBJECT].deleted && !!op(st, 'IsBuffer', buffer[OBJECT].name); },
        isEnabled(cap) { return !!op(S(this), 'IsEnabled', cap); },
        isFramebuffer(framebuffer) { const st = S(this); return framebuffer instanceof WebGLFramebuffer && framebuffer[OBJECT].st === st && !framebuffer[OBJECT].deleted && !!op(st, 'IsFramebuffer', framebuffer[OBJECT].name); },
        isProgram(program) { const st = S(this); return program instanceof WebGLProgram && program[OBJECT].st === st && !program[OBJECT].deleted; },
        isRenderbuffer(renderbuffer) { const st = S(this); return renderbuffer instanceof WebGLRenderbuffer && renderbuffer[OBJECT].st === st && !renderbuffer[OBJECT].deleted && !!op(st, 'IsRenderbuffer', renderbuffer[OBJECT].name); },
        isShader(shader) { const st = S(this); return shader instanceof WebGLShader && shader[OBJECT].st === st && !shader[OBJECT].deleted; },
        isTexture(texture) { const st = S(this); return texture instanceof WebGLTexture && texture[OBJECT].st === st && !texture[OBJECT].deleted && !!op(st, 'IsTexture', texture[OBJECT].name); },
        lineWidth(width) { op(S(this), 'LineWidth', width); },
        linkProgram(program) { const st = S(this), p = nameOf(st, program, WebGLProgram); if (p) op(st, 'LinkProgram', p); },
        pixelStorei(pname, param) {
          const st = S(this);
          switch (pname >>> 0) {
            case GL.UNPACK_FLIP_Y_WEBGL: st.flipY = !!param; return;
            case GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL: st.premultiply = !!param; return;
            case GL.UNPACK_COLORSPACE_CONVERSION_WEBGL: st.colorspace = param >>> 0; return;
            case GL.UNPACK_ALIGNMENT:
              if (param === 1 || param === 2 || param === 4 || param === 8) st.unpackAlignment = param | 0;
              break;
          }
          N.webglPixelStore(st.id, pname, param);
        },
        polygonOffset(factor, units) { op(S(this), 'PolygonOffset', factor, units); },
        readPixels(x, y, width, height, format, type, pixels, offset = 0) {
          const st = S(this);
          if (pixels === null || pixels === undefined) return fail(st, GL.INVALID_VALUE);
          N.webglReadPixels(st.id, x, y, width, height, format, type, typeof pixels === 'number' ? pixels : bytesOf(pixels, offset));
        },
        renderbufferStorage(target, format, width, height) { op(S(this), 'RenderbufferStorage', target, format, width, height); },
        sampleCoverage(value, invert) { op(S(this), 'SampleCoverage', value, !!invert); },
        scissor(x, y, width, height) { op(S(this), 'Scissor', x, y, width, height); },
        shaderSource(shader, source) {
          const st = S(this), s = nameOf(st, shader, WebGLShader);
          if (!s) return;
          shader[OBJECT].source = String(source);
          N.webglShaderSource(st.id, s, shader[OBJECT].source);
        },
        stencilFunc(func, ref, mask) { op(S(this), 'StencilFunc', func, ref, mask); },
        stencilFuncSeparate(face, func, ref, mask) { op(S(this), 'StencilFuncSeparate', face, func, ref, mask); },
        stencilMask(mask) { op(S(this), 'StencilMask', mask); },
        stencilMaskSeparate(face, mask) { op(S(this), 'StencilMaskSeparate', face, mask); },
        stencilOp(fail, zfail, zpass) { op(S(this), 'StencilOp', fail, zfail, zpass); },
        stencilOpSeparate(face, fail, zfail, zpass) { op(S(this), 'StencilOpSeparate', face, fail, zfail, zpass); },
        texImage2D(target, level, internal, a, b, c, d, e, f, g) {
          const st = S(this);
          if (arguments.length < 9) return texFromSource(st, false, target, level, internal, 0, a, b, c);
          const [width, height, border, format, type, pixels] = [a, b, c, d, e, f];
          if (typeof pixels === 'number') return N.webglTexImage(st.id, 0, pixels, target, level, internal, width, height, border, format, type);
          if (pixels === null || pixels === undefined) return N.webglTexImage(st.id, 0, null, target, level, internal, width, height, border, format, type);
          if (!ArrayBuffer.isView(pixels)) return texFromSource(st, false, target, level, internal, 0, format, type, pixels);
          let data = bytesOf(pixels, g || 0);
          if (st.flipY) data = flipRows(data, width, height, format, type, st.unpackAlignment);
          N.webglTexImage(st.id, 0, data, target, level, internal, width, height, border, format, type);
        },
        texParameterf(target, pname, param) { op(S(this), 'TexParameterf', target, pname, param); },
        texParameteri(target, pname, param) { op(S(this), 'TexParameteri', target, pname, param); },
        texSubImage2D(target, level, x, y, a, b, c, d, e, f) {
          const st = S(this);
          if (arguments.length < 9) return texFromSource(st, true, target, level, x, y, a, b, c);
          const [width, height, format, type, pixels] = [a, b, c, d, e];
          if (typeof pixels === 'number') return N.webglTexImage(st.id, 1, pixels, target, level, x, y, width, height, format, type);
          if (pixels === null || pixels === undefined) return fail(st, GL.INVALID_VALUE);
          if (!ArrayBuffer.isView(pixels)) return texFromSource(st, true, target, level, x, y, format, type, pixels);
          let data = bytesOf(pixels, f || 0);
          if (st.flipY) data = flipRows(data, width, height, format, type, st.unpackAlignment);
          N.webglTexImage(st.id, 1, data, target, level, x, y, width, height, format, type);
        },
        useProgram(program) {
          const st = S(this), name = nameOf(st, program, WebGLProgram);
          if (name === undefined) return;
          st.program = program === undefined ? null : program;
          op(st, 'UseProgram', name);
        },
        validateProgram(program) { const st = S(this), p = nameOf(st, program, WebGLProgram); if (p) op(st, 'ValidateProgram', p); },
        vertexAttrib1f(index, x) { op(S(this), 'VertexAttrib1f', index, x); },
        vertexAttrib2f(index, x, y) { op(S(this), 'VertexAttrib2f', index, x, y); },
        vertexAttrib3f(index, x, y, z) { op(S(this), 'VertexAttrib3f', index, x, y, z); },
        vertexAttrib4f(index, x, y, z, w) { op(S(this), 'VertexAttrib4f', index, x, y, z, w); },
        vertexAttrib1fv(index, v) { op(S(this), 'VertexAttrib4f', index, v[0], 0, 0, 1); },
        vertexAttrib2fv(index, v) { op(S(this), 'VertexAttrib4f', index, v[0], v[1], 0, 1); },
        vertexAttrib3fv(index, v) { op(S(this), 'VertexAttrib4f', index, v[0], v[1], v[2], 1); },
        vertexAttrib4fv(index, v) { op(S(this), 'VertexAttrib4f', index, v[0], v[1], v[2], v[3]); },
        vertexAttribPointer(index, size, type, normalized, stride, offset) { op(S(this), 'VertexAttribPointer', index, size, type, !!normalized, stride, offset); },
        viewport(x, y, width, height) { op(S(this), 'Viewport', x, y, width, height); },
      };
      // uniform{1,2,3,4}{f,i}[v] and uniformMatrix{2,3,4}fv.
      const scalarUniform = name => function (location, ...values) {
        const st = S(this), l = uniformLocation(st, location);
        if (l !== undefined) call(st.id, OP[name], l, ...values);
      };
      const vectorUniform = (kind, Type) => function (location, data, offset = 0, length = 0) {
        const st = S(this), l = uniformLocation(st, location);
        if (l !== undefined) N.webglUniform(st.id, kind, l, false, typed(Type, data, offset, length));
      };
      const matrixUniform = kind => function (location, transpose, data, offset = 0, length = 0) {
        const st = S(this), l = uniformLocation(st, location);
        if (l !== undefined) N.webglUniform(st.id, kind, l, !!transpose, typed(Float32Array, data, offset, length));
      };
      for (let n = 1; n <= 4; n++) {
        members1['uniform' + n + 'f'] = scalarUniform('Uniform' + n + 'f');
        members1['uniform' + n + 'i'] = scalarUniform('Uniform' + n + 'i');
        members1['uniform' + n + 'fv'] = vectorUniform(n - 1, Float32Array);
        members1['uniform' + n + 'iv'] = vectorUniform(n + 3, Int32Array);
      }
      members1.uniformMatrix2fv = matrixUniform(12);
      members1.uniformMatrix3fv = matrixUniform(13);
      members1.uniformMatrix4fv = matrixUniform(14);

      const activeInfo = (st, program, index, uniform) => {
        const p = nameOf(st, program, WebGLProgram);
        if (!p) return null;
        const info = N.webglActiveInfo(st.id, uniform, p, index >>> 0);
        return info === null ? null : new WebGLActiveInfo(TOKEN, info[0], info[1], info[2]);
      };
      const parameter = (st, pname) => {
        switch (pname) {
          case GL.VENDOR: return 'WebKit';
          case GL.RENDERER: return 'WebKit WebGL';
          case GL.VERSION: return st.version === 2 ? 'WebGL 2.0 (OpenGL ES 3.0 Aero)' : 'WebGL 1.0 (OpenGL ES 2.0 Aero)';
          case GL.SHADING_LANGUAGE_VERSION: return st.version === 2 ? 'WebGL GLSL ES 3.00 (OpenGL ES GLSL ES 3.0 Aero)' : 'WebGL GLSL ES 1.0 (OpenGL ES GLSL ES 1.0 Aero)';
          case 0x9245: return N.webglString(st.id, GL.VENDOR, -1);
          case 0x9246: return N.webglString(st.id, GL.RENDERER, -1);
          case GL.UNPACK_FLIP_Y_WEBGL: return st.flipY;
          case GL.UNPACK_PREMULTIPLY_ALPHA_WEBGL: return st.premultiply;
          case GL.UNPACK_COLORSPACE_CONVERSION_WEBGL: return st.colorspace;
          case GL.ARRAY_BUFFER_BINDING: return st.buffers.array;
          case GL.ELEMENT_ARRAY_BUFFER_BINDING: return vaoRecord(st).element;
          case GL.COPY_READ_BUFFER_BINDING: return st.buffers.copyRead;
          case GL.COPY_WRITE_BUFFER_BINDING: return st.buffers.copyWrite;
          case GL.PIXEL_PACK_BUFFER_BINDING: return st.buffers.pixelPack;
          case GL.PIXEL_UNPACK_BUFFER_BINDING: return st.buffers.pixelUnpack;
          case GL.UNIFORM_BUFFER_BINDING: return st.buffers.uniform;
          case GL.TRANSFORM_FEEDBACK_BUFFER_BINDING: return st.buffers.feedback;
          case GL.CURRENT_PROGRAM: return st.program;
          case GL.FRAMEBUFFER_BINDING: return st.draw;
          case GL.READ_FRAMEBUFFER_BINDING: return st.read;
          case GL.RENDERBUFFER_BINDING: return st.renderbuffer;
          case GL.TEXTURE_BINDING_2D: return unitRecord(st)[GL.TEXTURE_2D] || null;
          case GL.TEXTURE_BINDING_CUBE_MAP: return unitRecord(st)[GL.TEXTURE_CUBE_MAP] || null;
          case GL.TEXTURE_BINDING_3D: return unitRecord(st)[GL.TEXTURE_3D] || null;
          case GL.TEXTURE_BINDING_2D_ARRAY: return unitRecord(st)[GL.TEXTURE_2D_ARRAY] || null;
          case GL.SAMPLER_BINDING: return st.samplers[st.unit] || null;
          case GL.VERTEX_ARRAY_BINDING: return st.vao;
          case GL.TRANSFORM_FEEDBACK_BINDING: return st.feedback;
          case GL.COMPRESSED_TEXTURE_FORMATS: return new Uint32Array(0);
          case GL.COLOR_WRITEMASK: return N.webglGet(st.id, 2, pname, 0, 0, 4).map(Boolean);
        }
        if (BOOLEANS.has(pname)) return !!N.webglGet(st.id, 2, pname, 0, 0, 1);
        if (pname in FLOATS) {
          const count = FLOATS[pname];
          const value = N.webglGet(st.id, 1, pname, 0, 0, count);
          return count === 1 ? value : new Float32Array(value);
        }
        if (pname in INT_ARRAYS) return new Int32Array(N.webglGet(st.id, 0, pname, 0, 0, INT_ARRAYS[pname]));
        const value = N.webglGet(st.id, 0, pname, 0, 0, 1);
        return UNSIGNED.has(pname) ? value >>> 0 : value;
      };

      // Members WebGL2RenderingContext adds.
      const members2 = {
        bindVertexArray(vao) { bindVertexArray(S(this), vao); },
        createVertexArray() { const st = S(this); return make(WebGLVertexArrayObject, st, N.webglGen(st.id, VERTEX_ARRAY), {element: null}); },
        deleteVertexArray(vao) {
          const st = S(this);
          if (vao !== null && vao === st.vao) bindVertexArray(st, null);
          remove(st, vao, WebGLVertexArrayObject, VERTEX_ARRAY);
        },
        isVertexArray(vao) { const st = S(this); return vao instanceof WebGLVertexArrayObject && vao[OBJECT].st === st && !vao[OBJECT].deleted; },
        drawArraysInstanced(mode, first, count, instances) { op(S(this), 'DrawArraysInstanced', mode, first, count, instances); },
        drawElementsInstanced(mode, count, type, offset, instances) { op(S(this), 'DrawElementsInstanced', mode, count, type, offset, instances); },
        drawRangeElements(mode, start, end, count, type, offset) { op(S(this), 'DrawRangeElements', mode, start, end, count, type, offset); },
        vertexAttribDivisor(index, divisor) { op(S(this), 'VertexAttribDivisor', index, divisor); },
        vertexAttribIPointer(index, size, type, stride, offset) { op(S(this), 'VertexAttribIPointer', index, size, type, stride, offset); },
        vertexAttribI4i(index, x, y, z, w) { op(S(this), 'VertexAttribI4i', index, x, y, z, w); },
        vertexAttribI4ui(index, x, y, z, w) { op(S(this), 'VertexAttribI4ui', index, x, y, z, w); },
        vertexAttribI4iv(index, v) { op(S(this), 'VertexAttribI4i', index, v[0], v[1], v[2], v[3]); },
        vertexAttribI4uiv(index, v) { op(S(this), 'VertexAttribI4ui', index, v[0], v[1], v[2], v[3]); },
        blitFramebuffer(x0, y0, x1, y1, dx0, dy0, dx1, dy1, mask, filter) { op(S(this), 'BlitFramebuffer', x0, y0, x1, y1, dx0, dy0, dx1, dy1, mask, filter); },
        renderbufferStorageMultisample(target, samples, format, width, height) { op(S(this), 'RenderbufferStorageMultisample', target, samples, format, width, height); },
        framebufferTextureLayer(target, attachment, texture, level, layer) {
          const st = S(this), name = nameOf(st, texture, WebGLTexture);
          if (name !== undefined) op(st, 'FramebufferTextureLayer', target, attachment, name, level, layer);
        },
        readBuffer(source) { const st = S(this); op(st, 'ReadBuffer', st.read === null && source === GL.BACK ? GL.COLOR_ATTACHMENT0 : source); },
        drawBuffers(buffers) { drawBuffers(S(this), buffers); },
        texStorage2D(target, levels, format, width, height) { op(S(this), 'TexStorage2D', target, levels, format, width, height); },
        texStorage3D(target, levels, format, width, height, depth) { op(S(this), 'TexStorage3D', target, levels, format, width, height, depth); },
        texImage3D(target, level, internal, width, height, depth, border, format, type, pixels, offset = 0) {
          const st = S(this);
          const data = typeof pixels === 'number' || pixels === null || pixels === undefined ? (pixels === undefined ? null : pixels) : ArrayBuffer.isView(pixels) ? bytesOf(pixels, offset) : null;
          N.webglTexImage(st.id, 2, data, target, level, internal, width, height, depth, border, format, type);
        },
        texSubImage3D(target, level, x, y, z, width, height, depth, format, type, pixels, offset = 0) {
          const st = S(this);
          const data = typeof pixels === 'number' ? pixels : ArrayBuffer.isView(pixels) ? bytesOf(pixels, offset) : null;
          if (data === null) return;
          N.webglTexImage(st.id, 3, data, target, level, x, y, z, width, height, depth, format, type);
        },
        copyTexSubImage3D(target, level, xoffset, yoffset, zoffset, x, y, width, height) { op(S(this), 'CopyTexSubImage3D', target, level, xoffset, yoffset, zoffset, x, y, width, height); },
        bindBufferBase(target, index, buffer) {
          const st = S(this), name = nameOf(st, buffer, WebGLBuffer);
          if (name === undefined) return;
          if ((target >>> 0) in BUFFER_SLOTS) st.buffers[BUFFER_SLOTS[target >>> 0]] = buffer === undefined ? null : buffer;
          op(st, 'BindBufferBase', target, index, name);
        },
        bindBufferRange(target, index, buffer, offset, size) {
          const st = S(this), name = nameOf(st, buffer, WebGLBuffer);
          if (name === undefined) return;
          if ((target >>> 0) in BUFFER_SLOTS) st.buffers[BUFFER_SLOTS[target >>> 0]] = buffer === undefined ? null : buffer;
          op(st, 'BindBufferRange', target, index, name, offset, size);
        },
        getIndexedParameter(target, index) { return N.webglGet(S(this).id, 12, target, index, 0, 1); },
        getUniformBlockIndex(program, name) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          return p ? N.webglLocation(st.id, 2, p, String(name)) >>> 0 : GL.INVALID_INDEX;
        },
        uniformBlockBinding(program, index, binding) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (p) op(st, 'UniformBlockBinding', p, index, binding);
        },
        getActiveUniformBlockParameter(program, index, pname) {
          const st = S(this), p = nameOf(st, program, WebGLProgram);
          if (!p) return null;
          pname >>>= 0;
          const value = N.webglGet(st.id, 13, p, index, pname, 1);
          if (pname === GL.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES) return value === null ? null : new Uint32Array(value);
          return pname === GL.UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER || pname === GL.UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER ? !!value : value;
        },
        getActiveUniformBlockName(program, index) { S(this); return null; },
        getActiveUniforms(program, indices, pname) { S(this); return null; },
        getUniformIndices(program, names) { S(this); return null; },
        getFragDataLocation(program, name) { S(this); return -1; },
        copyBufferSubData(readTarget, writeTarget, readOffset, writeOffset, size) { op(S(this), 'CopyBufferSubData', readTarget, writeTarget, readOffset, writeOffset, size); },
        getBufferSubData(target, offset, destination) { S(this); },
        createSampler() { return create(S(this), WebGLSampler, SAMPLER); },
        deleteSampler(sampler) { remove(S(this), sampler, WebGLSampler, SAMPLER); },
        bindSampler(unit, sampler) {
          const st = S(this), name = nameOf(st, sampler, WebGLSampler);
          if (name === undefined) return;
          st.samplers[unit >>> 0] = sampler === undefined ? null : sampler;
          op(st, 'BindSampler', unit, name);
        },
        isSampler(sampler) { const st = S(this); return sampler instanceof WebGLSampler && sampler[OBJECT].st === st && !sampler[OBJECT].deleted; },
        samplerParameteri(sampler, pname, param) { const st = S(this), name = nameOf(st, sampler, WebGLSampler); if (name) op(st, 'SamplerParameteri', name, pname, param); },
        samplerParameterf(sampler, pname, param) { const st = S(this), name = nameOf(st, sampler, WebGLSampler); if (name) op(st, 'SamplerParameterf', name, pname, param); },
        getSamplerParameter(sampler, pname) { const st = S(this), name = nameOf(st, sampler, WebGLSampler); return name ? N.webglGet(st.id, 15, name, pname, 0, 1) : null; },
        createQuery() { return create(S(this), WebGLQuery, QUERY); },
        deleteQuery(query) { remove(S(this), query, WebGLQuery, QUERY); },
        isQuery(query) { const st = S(this); return query instanceof WebGLQuery && query[OBJECT].st === st && !query[OBJECT].deleted; },
        beginQuery(target, query) {
          const st = S(this), name = nameOf(st, query, WebGLQuery);
          if (!name) return;
          st.queries[target >>> 0] = query;
          op(st, 'BeginQuery', target, name);
        },
        endQuery(target) { const st = S(this); st.queries[target >>> 0] = null; op(st, 'EndQuery', target); },
        getQuery(target, pname) { return S(this).queries[target >>> 0] || null; },
        getQueryParameter(query, pname) {
          const st = S(this), name = nameOf(st, query, WebGLQuery);
          if (!name) return null;
          const value = N.webglGet(st.id, 14, name, pname, 0, 1);
          return (pname >>> 0) === GL.QUERY_RESULT_AVAILABLE ? !!value : value;
        },
        fenceSync(condition, flags) { return make(WebGLSync, S(this), 0); },
        isSync(sync) { return sync instanceof WebGLSync && sync[OBJECT].st === S(this) && !sync[OBJECT].deleted; },
        deleteSync(sync) { S(this); if (sync instanceof WebGLSync) sync[OBJECT].deleted = true; },
        clientWaitSync(sync, flags, timeout) { op(S(this), 'Finish'); return GL.ALREADY_SIGNALED; },
        waitSync(sync, flags, timeout) { S(this); },
        getSyncParameter(sync, pname) {
          S(this);
          switch (pname >>> 0) {
            case GL.OBJECT_TYPE: return GL.SYNC_FENCE;
            case GL.SYNC_STATUS: return GL.SIGNALED;
            case GL.SYNC_CONDITION: return GL.SYNC_GPU_COMMANDS_COMPLETE;
            default: return 0;
          }
        },
        createTransformFeedback() { return create(S(this), WebGLTransformFeedback, FEEDBACK); },
        deleteTransformFeedback(feedback) { remove(S(this), feedback, WebGLTransformFeedback, FEEDBACK); },
        isTransformFeedback(feedback) { const st = S(this); return feedback instanceof WebGLTransformFeedback && feedback[OBJECT].st === st && !feedback[OBJECT].deleted; },
        bindTransformFeedback(target, feedback) {
          const st = S(this), name = nameOf(st, feedback, WebGLTransformFeedback);
          if (name === undefined) return;
          st.feedback = feedback === undefined ? null : feedback;
          op(st, 'BindTransformFeedback', target, name);
        },
        beginTransformFeedback(mode) { op(S(this), 'BeginTransformFeedback', mode); },
        endTransformFeedback() { op(S(this), 'EndTransformFeedback'); },
        pauseTransformFeedback() { op(S(this), 'PauseTransformFeedback'); },
        resumeTransformFeedback() { op(S(this), 'ResumeTransformFeedback'); },
        transformFeedbackVaryings(program, varyings, mode) { S(this); },
        getTransformFeedbackVarying(program, index) { S(this); return null; },
        clearBufferfv(buffer, drawbuffer, values, offset = 0) { const st = S(this); N.webglClearBuffer(st.id, 0, buffer, drawbuffer, typed(Float32Array, values, offset)); },
        clearBufferiv(buffer, drawbuffer, values, offset = 0) { const st = S(this); N.webglClearBuffer(st.id, 1, buffer, drawbuffer, typed(Int32Array, values, offset)); },
        clearBufferuiv(buffer, drawbuffer, values, offset = 0) { const st = S(this); N.webglClearBuffer(st.id, 2, buffer, drawbuffer, typed(Uint32Array, values, offset)); },
        clearBufferfi(buffer, drawbuffer, depth, stencil) { op(S(this), 'ClearBufferfi', buffer, drawbuffer, depth, stencil); },
        invalidateFramebuffer(target, attachments) { S(this); },
        invalidateSubFramebuffer(target, attachments, x, y, width, height) { S(this); },
        getInternalformatParameter(target, format, pname) { S(this); return new Int32Array([4]); },
        uniformMatrix2x3fv: matrixUniform(15),
        uniformMatrix3x2fv: matrixUniform(16),
        uniformMatrix2x4fv: matrixUniform(17),
        uniformMatrix4x2fv: matrixUniform(18),
        uniformMatrix3x4fv: matrixUniform(19),
        uniformMatrix4x3fv: matrixUniform(20),
      };
      for (let n = 1; n <= 4; n++) {
        members2['uniform' + n + 'ui'] = scalarUniform('Uniform' + n + 'ui');
        members2['uniform' + n + 'uiv'] = vectorUniform(n + 7, Uint32Array);
      }

      class WebGLRenderingContext {
        constructor(token) { if (token !== TOKEN) throw new TypeError('Illegal constructor'); }
      }
      class WebGL2RenderingContext {
        constructor(token) { if (token !== TOKEN) throw new TypeError('Illegal constructor'); }
      }
      for (const [Context, members, constants] of [[WebGLRenderingContext, members1, GL1], [WebGL2RenderingContext, Object.defineProperties(Object.defineProperties({}, Object.getOwnPropertyDescriptors(members1)), Object.getOwnPropertyDescriptors(members2)), GL]]) {
        defineMembers(Context.prototype, members);
        for (const [name, value] of Object.entries(constants)) {
          Object.defineProperty(Context, name, {value, enumerable: true});
          Object.defineProperty(Context.prototype, name, {value, enumerable: true});
        }
      }
      finish(WebGLRenderingContext, 'WebGLRenderingContext');
      finish(WebGL2RenderingContext, 'WebGL2RenderingContext');

      const flag = (options, name, fallback) => options != null && options[name] !== undefined ? !!options[name] : fallback;
      return {
        // A new context for 'canvas', or null when none can be made.
        create(canvas, version, options) {
          const attributes = {
            alpha: flag(options, 'alpha', true), depth: flag(options, 'depth', true), stencil: flag(options, 'stencil', false),
            antialias: false, premultipliedAlpha: flag(options, 'premultipliedAlpha', true),
            preserveDrawingBuffer: flag(options, 'preserveDrawingBuffer', false), powerPreference: 'default',
            failIfMajorPerformanceCaveat: false, desynchronized: false, xrCompatible: false,
          };
          const id = N.webglCreate(canvas === null ? null : handleOf(canvas), canvas.width, canvas.height, attributes.alpha,
            attributes.depth, attributes.stencil, attributes.premultipliedAlpha, attributes.preserveDrawingBuffer);
          if (id === null) return null;
          const context = new (version === 2 ? WebGL2RenderingContext : WebGLRenderingContext)(TOKEN);
          STATE.set(context, {
            id, canvas, version, attributes, errors: [], extensions: Object.create(null),
            buffers: {array: null, copyRead: null, copyWrite: null, pixelPack: null, pixelUnpack: null, uniform: null, feedback: null},
            defaultVao: {element: null}, vao: null, program: null, draw: null, read: null, renderbuffer: null,
            unit: 0, units: [], samplers: [], queries: {}, feedback: null,
            flipY: false, premultiply: false, colorspace: GL.BROWSER_DEFAULT_WEBGL, unpackAlignment: 4,
          });
          return context;
        },
        // The WebGL version (1 or 2) of 'context', or 0 when it is not a WebGL context.
        version: context => { const st = STATE.get(context); return st === undefined ? 0 : st.version; },
        resize(context, width, height) { const st = STATE.get(context); if (st !== undefined) N.webglResize(st.id, width, height); },
      };
    })();
