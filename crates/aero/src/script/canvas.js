  // The canvas 2D API: CanvasRenderingContext2D, Path2D, CanvasGradient,
  // CanvasPattern, TextMetrics, ImageData, and a 2D-only DOMMatrix for
  // getTransform. Contexts draw into a native bitmap (script/bindings/canvas.rs
  // over render/canvas.rs) that layout paints for the canvas element. The
  // drawing state readable from script is mirrored here (getters never call
  // into Rust); the native state follows every accepted change. Shadows and
  // `filter` are kept as state only and do not paint.
  // Reference: https://html.spec.whatwg.org/multipage/canvas.html
  {
    const TOKEN = Symbol('canvas');
    const isFinite = Number.isFinite;
    const CanvasElement = globalThis.HTMLCanvasElement, ElementProto = globalThis.Element.prototype;
    // The context of each canvas element that has one (by wrapper).
    const contexts = new WeakMap();
    const need = (count, length, name) => {
      if (length < count) throw new TypeError(`${name}: ${count} argument${count > 1 ? 's' : ''} required, but only ${length} present`);
    };
    const indexSize = message => new DOMException(message, 'IndexSizeError');
    const invalidState = message => new DOMException(message, 'InvalidStateError');
    // WebIDL `double` (not unrestricted): non-finite values throw.
    const double = (value, name) => {
      value = +value;
      if (!isFinite(value)) throw new TypeError(`${name}: the value is not a finite floating-point value`);
      return value;
    };
    // WebIDL `long` and `unsigned long` [EnforceRange].
    const long = value => (+value) | 0;
    const enforceUnsigned = (value, name) => {
      value = +value;
      if (!isFinite(value) || value < 0 || value > 4294967295) throw new TypeError(`${name}: value is out of range for unsigned long`);
      return Math.trunc(value);
    };

    // CSS colors, parsed once per distinct string (the serialized color, or null).
    const colors = new Map();
    const parseColor = text => {
      let parsed = colors.get(text);
      if (parsed === undefined) {
        parsed = N.canvasParseColor(text);
        if (colors.size >= 4096) colors.clear();
        colors.set(text, parsed);
      }
      return parsed;
    };

    // A 2D matrix [a, b, c, d, e, f] from a DOMMatrix2DInit dictionary.
    const matrixInit = (init, name) => {
      if (init === undefined || init === null) return [1, 0, 0, 1, 0, 0];
      if (typeof init !== 'object' && typeof init !== 'function') throw new TypeError(`${name}: the transform is not an object`);
      const pick = (short, long, fallback) => {
        const a = init[short], b = init[long];
        if (a !== undefined && b !== undefined && !Object.is(+a, +b) && !(isNaN(a) && isNaN(b)))
          throw new TypeError(`${name}: ${short} and ${long} differ`);
        const value = a !== undefined ? +a : b !== undefined ? +b : fallback;
        return value;
      };
      for (const key of ['m13', 'm14', 'm23', 'm24', 'm31', 'm32', 'm34', 'm43'])
        if (init[key] !== undefined && +init[key] !== 0) throw new TypeError(`${name}: not a 2D matrix`);
      for (const key of ['m33', 'm44'])
        if (init[key] !== undefined && +init[key] !== 1) throw new TypeError(`${name}: not a 2D matrix`);
      if (init.is2D === false) throw new TypeError(`${name}: not a 2D matrix`);
      return [pick('a', 'm11', 1), pick('b', 'm12', 0), pick('c', 'm21', 0), pick('d', 'm22', 1), pick('e', 'm41', 0), pick('f', 'm42', 0)];
    };
    const multiply = ([a, b, c, d, e, f], [na, nb, nc, nd, ne, nf]) =>
      [a * na + c * nb, b * na + d * nb, a * nc + c * nd, b * nc + d * nd, a * ne + c * nf + e, b * ne + d * nf + f];

    // A 2D DOMMatrix (Geometry Interfaces §6), only where none exists.
    if (globalThis.DOMMatrix === undefined) {
      const M = Symbol('matrix');
      const values = matrix => {
        const m = matrix?.[M];
        if (m === undefined) throw new TypeError('Illegal invocation');
        return m;
      };
      const parseInit = init => {
        if (init === undefined) return [1, 0, 0, 1, 0, 0];
        if (typeof init === 'string') {
          if (init.trim() === '' || init.trim() === 'none') return [1, 0, 0, 1, 0, 0];
          const match = /^\s*matrix\(([^)]*)\)\s*$/.exec(init);
          const parts = match === null ? [] : match[1].split(',').map(Number);
          if (parts.length !== 6 || !parts.every(isFinite)) throw new DOMException('Failed to parse the transform list', 'SyntaxError');
          return parts;
        }
        const list = Array.from(init, Number);
        if (list.length === 6) return list;
        if (list.length === 16) return [list[0], list[1], list[4], list[5], list[12], list[13]];
        throw new TypeError('DOMMatrix: the sequence must contain 6 or 16 elements');
      };
      const from = (constructor, m) => {
        const matrix = Object.create(constructor.prototype);
        matrix[M] = m;
        return matrix;
      };
      class DOMMatrixReadOnly {
        constructor(init = undefined) { Object.defineProperty(this, M, {value: parseInit(init), writable: true}); }
        static fromMatrix(other = undefined) { return from(this, matrixInit(other, 'fromMatrix')); }
        get a() { return values(this)[0]; } get b() { return values(this)[1]; } get c() { return values(this)[2]; }
        get d() { return values(this)[3]; } get e() { return values(this)[4]; } get f() { return values(this)[5]; }
        get m11() { return values(this)[0]; } get m12() { return values(this)[1]; } get m13() { return 0; } get m14() { return 0; }
        get m21() { return values(this)[2]; } get m22() { return values(this)[3]; } get m23() { return 0; } get m24() { return 0; }
        get m31() { return 0; } get m32() { return 0; } get m33() { return 1; } get m34() { return 0; }
        get m41() { return values(this)[4]; } get m42() { return values(this)[5]; } get m43() { return 0; } get m44() { return 1; }
        get is2D() { values(this); return true; }
        get isIdentity() { const [a, b, c, d, e, f] = values(this); return a === 1 && b === 0 && c === 0 && d === 1 && e === 0 && f === 0; }
        multiply(other = undefined) { return from(DOMMatrix, multiply(values(this), matrixInit(other, 'multiply'))); }
        translate(tx = 0, ty = 0) { return from(DOMMatrix, multiply(values(this), [1, 0, 0, 1, +tx, +ty])); }
        scale(sx = 1, sy = undefined, sz = 1, ox = 0, oy = 0) {
          sx = +sx; sy = sy === undefined ? sx : +sy; ox = +ox; oy = +oy;
          return from(DOMMatrix, multiply(multiply(multiply(values(this), [1, 0, 0, 1, ox, oy]), [sx, 0, 0, sy, 0, 0]), [1, 0, 0, 1, -ox, -oy]));
        }
        rotate(x = 0, y = undefined, z = undefined) {
          const angle = (z === undefined ? (y === undefined ? +x : +y) : +z) * Math.PI / 180;
          const cos = Math.cos(angle), sin = Math.sin(angle);
          return from(DOMMatrix, multiply(values(this), [cos, sin, -sin, cos, 0, 0]));
        }
        inverse() {
          const [a, b, c, d, e, f] = values(this), det = a * d - b * c;
          if (det === 0 || !isFinite(det)) return from(DOMMatrix, [NaN, NaN, NaN, NaN, NaN, NaN]);
          return from(DOMMatrix, [d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det]);
        }
        transformPoint(point = {}) {
          const [a, b, c, d, e, f] = values(this), x = +(point.x ?? 0), y = +(point.y ?? 0);
          return {x: a * x + c * y + e, y: b * x + d * y + f, z: +(point.z ?? 0), w: +(point.w ?? 1)};
        }
        toFloat64Array() { const [a, b, c, d, e, f] = values(this); return new Float64Array([a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1]); }
        toFloat32Array() { return new Float32Array(this.toFloat64Array()); }
        toJSON() { const out = {}; for (const key of ['a', 'b', 'c', 'd', 'e', 'f', 'm11', 'm12', 'm13', 'm14', 'm21', 'm22', 'm23', 'm24', 'm31', 'm32', 'm33', 'm34', 'm41', 'm42', 'm43', 'm44', 'is2D', 'isIdentity']) out[key] = this[key]; return out; }
        toString() { return `matrix(${values(this).join(', ')})`; }
      }
      class DOMMatrix extends DOMMatrixReadOnly {
        multiplySelf(other = undefined) { this[M] = multiply(values(this), matrixInit(other, 'multiplySelf')); return this; }
        preMultiplySelf(other = undefined) { this[M] = multiply(matrixInit(other, 'preMultiplySelf'), values(this)); return this; }
        translateSelf(tx = 0, ty = 0) { this[M] = values(this.translate(tx, ty)); return this; }
        scaleSelf(...args) { this[M] = values(this.scale(...args)); return this; }
        rotateSelf(...args) { this[M] = values(this.rotate(...args)); return this; }
        invertSelf() { this[M] = values(this.inverse()); return this; }
      }
      const setters = {a: 0, b: 1, c: 2, d: 3, e: 4, f: 5, m11: 0, m12: 1, m21: 2, m22: 3, m41: 4, m42: 5};
      for (const [key, index] of Object.entries(setters)) {
        const get = Object.getOwnPropertyDescriptor(DOMMatrixReadOnly.prototype, key).get;
        Object.defineProperty(DOMMatrix.prototype, key, {get, set(value) { values(this)[index] = +value; }, enumerable: true, configurable: true});
      }
      Object.defineProperty(DOMMatrixReadOnly.prototype, Symbol.toStringTag, {value: 'DOMMatrixReadOnly', configurable: true});
      Object.defineProperty(DOMMatrix.prototype, Symbol.toStringTag, {value: 'DOMMatrix', configurable: true});
      Object.assign(globalThis, {DOMMatrixReadOnly, DOMMatrix});
      Object.defineProperty(globalThis, 'WebKitCSSMatrix', {value: DOMMatrix, writable: true, configurable: true});
    }
    const newMatrix = m => new globalThis.DOMMatrix(m);

    // Members are enumerable, as WebIDL attributes and operations are.
    const finish = (constructor, tag) => {
      const proto = constructor.prototype;
      for (const key of Reflect.ownKeys(proto)) {
        if (key === 'constructor') continue;
        const descriptor = Object.getOwnPropertyDescriptor(proto, key);
        descriptor.enumerable = true;
        Object.defineProperty(proto, key, descriptor);
      }
      Object.defineProperty(proto, Symbol.toStringTag, {value: tag, configurable: true});
      Object.defineProperty(globalThis, tag, {value: constructor, writable: true, configurable: true});
    };

    class ImageData {
      #width; #height; #data;
      constructor(a, b, c = undefined, d = undefined) {
        need(2, arguments.length, 'ImageData');
        if (a instanceof Uint8ClampedArray) {
          const length = a.length;
          if (length === 0 || length % 4 !== 0) throw invalidState('The input data has a zero byte length or is not a multiple of 4');
          const width = enforceUnsigned(b, 'ImageData');
          if (width === 0) throw indexSize('The source width is zero');
          if ((length / 4) % width !== 0) throw indexSize('The input data length is not a multiple of (4 * width)');
          const height = length / 4 / width;
          if (c !== undefined && enforceUnsigned(c, 'ImageData') !== height) throw indexSize('The input data length is not equal to (4 * width * height)');
          this.#width = width; this.#height = height; this.#data = a;
        } else {
          const width = enforceUnsigned(a, 'ImageData'), height = enforceUnsigned(b, 'ImageData');
          if (width === 0 || height === 0) throw indexSize(`The source ${width === 0 ? 'width' : 'height'} is zero`);
          if (width * height * 4 > 2147483647) throw new RangeError('ImageData: out of memory');
          this.#width = width; this.#height = height; this.#data = new Uint8ClampedArray(width * height * 4);
        }
      }
      get width() { return this.#width; }
      get height() { return this.#height; }
      get data() { return this.#data; }
      get colorSpace() { this.#data; return 'srgb'; }
      get pixelFormat() { this.#data; return 'rgba-unorm8'; }
      static isImageData(value) { return typeof value === 'object' && value !== null && #data in value; }
    }
    finish(ImageData, 'ImageData');
    const isImageData = ImageData.isImageData;
    delete ImageData.isImageData;

    class TextMetrics {
      #m;
      constructor(token, metrics) {
        if (token !== TOKEN) throw new TypeError('Illegal constructor');
        this.#m = metrics;
      }
      get width() { return this.#m[0]; }
      get actualBoundingBoxLeft() { return this.#m[1]; }
      get actualBoundingBoxRight() { return this.#m[2]; }
      get fontBoundingBoxAscent() { return this.#m[3]; }
      get fontBoundingBoxDescent() { return this.#m[4]; }
      get actualBoundingBoxAscent() { return this.#m[5]; }
      get actualBoundingBoxDescent() { return this.#m[6]; }
      get emHeightAscent() { return this.#m[7]; }
      get emHeightDescent() { return this.#m[8]; }
      get hangingBaseline() { return this.#m[9]; }
      get alphabeticBaseline() { return this.#m[10]; }
      get ideographicBaseline() { return this.#m[11]; }
    }
    finish(TextMetrics, 'TextMetrics');

    let gradientBacking, patternBacking;
    class CanvasGradient {
      #b;
      constructor(token, backing) {
        if (token !== TOKEN) throw new TypeError('Illegal constructor');
        this.#b = backing;
      }
      addColorStop(offset, color) {
        need(2, arguments.length, 'addColorStop');
        offset = double(offset, 'addColorStop');
        color = String(color);
        if (offset < 0 || offset > 1) throw indexSize(`The provided value (${offset}) is outside the range (0.0, 1.0).`);
        if (!N.canvasAddStop(this.#b, offset, color)) throw new DOMException(`The value provided ('${color}') could not be parsed as a color.`, 'SyntaxError');
      }
      static { gradientBacking = value => typeof value === 'object' && value !== null && #b in value ? value.#b : undefined; }
    }
    finish(CanvasGradient, 'CanvasGradient');

    class CanvasPattern {
      #b;
      constructor(token, backing) {
        if (token !== TOKEN) throw new TypeError('Illegal constructor');
        this.#b = backing;
      }
      setTransform(transform = undefined) {
        N.canvasPatternTransform(this.#b, ...matrixInit(transform, 'setTransform'));
      }
      static { patternBacking = value => typeof value === 'object' && value !== null && #b in value ? value.#b : undefined; }
    }
    finish(CanvasPattern, 'CanvasPattern');

    let pathBacking;
    class Path2D {
      #b;
      constructor(path = undefined) {
        const other = pathBacking(path);
        this.#b = N.canvasPath2D(other !== undefined ? other : path === undefined ? undefined : String(path));
      }
      addPath(path, transform = undefined) {
        need(1, arguments.length, 'addPath');
        const other = pathBacking(path);
        if (other === undefined) throw new TypeError('addPath: argument 1 is not a Path2D');
        const m = matrixInit(transform, 'addPath');
        if (!m.every(isFinite)) return;
        N.canvasAddPath(this.#b, other, ...m);
      }
      static { pathBacking = value => typeof value === 'object' && value !== null && #b in value ? value.#b : undefined; }
    }

    // CanvasPath (shared by the context and Path2D): `backing` reads the
    // native path owner of `this` (and brand-checks it).
    const pathMembers = backing => ({
      closePath() { N.canvasClosePath(backing(this)); },
      moveTo(x, y) { need(2, arguments.length, 'moveTo'); N.canvasMoveTo(backing(this), +x, +y); },
      lineTo(x, y) { need(2, arguments.length, 'lineTo'); N.canvasLineTo(backing(this), +x, +y); },
      quadraticCurveTo(cpx, cpy, x, y) {
        need(4, arguments.length, 'quadraticCurveTo');
        N.canvasQuadTo(backing(this), +cpx, +cpy, +x, +y);
      },
      bezierCurveTo(cp1x, cp1y, cp2x, cp2y, x, y) {
        need(6, arguments.length, 'bezierCurveTo');
        N.canvasCubicTo(backing(this), +cp1x, +cp1y, +cp2x, +cp2y, +x, +y);
      },
      arcTo(x1, y1, x2, y2, radius) {
        need(5, arguments.length, 'arcTo');
        const b = backing(this);
        x1 = +x1; y1 = +y1; x2 = +x2; y2 = +y2; radius = +radius;
        if (!(isFinite(x1) && isFinite(y1) && isFinite(x2) && isFinite(y2) && isFinite(radius))) return;
        if (radius < 0) throw indexSize(`The radius provided (${radius}) is negative.`);
        N.canvasArcTo(b, x1, y1, x2, y2, radius);
      },
      rect(x, y, w, h) { need(4, arguments.length, 'rect'); N.canvasRect(backing(this), +x, +y, +w, +h); },
      roundRect(x, y, w, h, radii = 0) {
        need(4, arguments.length, 'roundRect');
        const b = backing(this);
        x = +x; y = +y; w = +w; h = +h;
        const list = typeof radii === 'object' && radii !== null && typeof radii[Symbol.iterator] === 'function' ? Array.from(radii) : [radii];
        if (list.length < 1 || list.length > 4) throw new RangeError(`roundRect: ${list.length} radii provided; between one and four are expected`);
        const corners = [];
        let finite = isFinite(x) && isFinite(y) && isFinite(w) && isFinite(h);
        for (const radius of list) {
          let rx, ry;
          if (typeof radius === 'object' && radius !== null) {
            rx = +(radius.x ?? 0); ry = +(radius.y ?? 0);
          } else {
            rx = ry = +radius;
          }
          if (!isFinite(rx) || !isFinite(ry)) { finite = false; continue; }
          if (rx < 0 || ry < 0) throw new RangeError(`roundRect: radius ${rx < 0 ? rx : ry} is negative`);
          corners.push([rx, ry]);
        }
        if (!finite) return;
        const [ul, ur, lr, ll] = corners.length === 4 ? corners
          : corners.length === 3 ? [corners[0], corners[1], corners[2], corners[1]]
          : corners.length === 2 ? [corners[0], corners[1], corners[0], corners[1]]
          : [corners[0], corners[0], corners[0], corners[0]];
        N.canvasRoundRect(b, x, y, w, h, ...ul, ...ur, ...lr, ...ll);
      },
      arc(x, y, radius, startAngle, endAngle, counterclockwise = false) {
        need(5, arguments.length, 'arc');
        const b = backing(this);
        x = +x; y = +y; radius = +radius; startAngle = +startAngle; endAngle = +endAngle;
        if (!(isFinite(x) && isFinite(y) && isFinite(radius) && isFinite(startAngle) && isFinite(endAngle))) return;
        if (radius < 0) throw indexSize(`The radius provided (${radius}) is negative.`);
        N.canvasEllipse(b, x, y, radius, radius, 0, startAngle, endAngle, !!counterclockwise);
      },
      ellipse(x, y, radiusX, radiusY, rotation, startAngle, endAngle, counterclockwise = false) {
        need(7, arguments.length, 'ellipse');
        const b = backing(this);
        const values = [+x, +y, +radiusX, +radiusY, +rotation, +startAngle, +endAngle];
        if (!values.every(isFinite)) return;
        if (values[2] < 0 || values[3] < 0) throw indexSize(`The ${values[2] < 0 ? 'major' : 'minor'}-axis radius provided is negative.`);
        N.canvasEllipse(b, ...values, !!counterclockwise);
      },
    });
    const defineMembers = (proto, members) => {
      for (const key of Reflect.ownKeys(members))
        Object.defineProperty(proto, key, {...Object.getOwnPropertyDescriptor(members, key), enumerable: false});
    };
    defineMembers(Path2D.prototype, pathMembers(path => {
      const b = pathBacking(path);
      if (b === undefined) throw new TypeError('Illegal invocation');
      return b;
    }));
    finish(Path2D, 'Path2D');

    const fillRule = (value, name) => {
      if (value === undefined) return false;
      value = String(value);
      if (value === 'nonzero') return false;
      if (value === 'evenodd') return true;
      throw new TypeError(`${name}: '${value}' is not a valid value for enumeration CanvasFillRule`);
    };
    const CAPS = ['butt', 'round', 'square'], JOINS = ['miter', 'round', 'bevel'];
    const ALIGNS = ['start', 'end', 'left', 'right', 'center'];
    // Font values whose size depends on the element's font size (units only
    // after a number, so family names like Helvetica don't match).
    const RELATIVE_FONT = /[\d.](?:r?em|ex|ch|ic|cap|r?lh)\b|%|\b(?:larger|smaller)\b/i;
    const BASELINES = ['top', 'hanging', 'middle', 'alphabetic', 'ideographic', 'bottom'];
    const DIRECTIONS = ['ltr', 'rtl', 'inherit'];
    const QUALITIES = ['low', 'medium', 'high'];
    const KERNINGS = ['auto', 'normal', 'none'];
    const STRETCHES = ['ultra-condensed', 'extra-condensed', 'condensed', 'semi-condensed', 'normal', 'semi-expanded', 'expanded', 'extra-expanded', 'ultra-expanded'];
    const CAPS_VARIANTS = ['normal', 'small-caps', 'all-small-caps', 'petite-caps', 'all-petite-caps', 'unicase', 'titling-caps'];
    const RENDERINGS = ['auto', 'optimizeSpeed', 'optimizeLegibility', 'geometricPrecision'];
    const IDENTITY = Object.freeze([1, 0, 0, 1, 0, 0]);
    // The drawing state (§4.12.5.1.2). `m` (the transform) and `dash` are
    // replaced, never mutated, so save() can copy the record shallowly.
    const initialState = () => ({
      m: IDENTITY, fillStyle: '#000000', strokeStyle: '#000000', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter',
      miterLimit: 10, dash: [], lineDashOffset: 0, font: '10px sans-serif', textAlign: 'start', textBaseline: 'alphabetic',
      direction: 'inherit', letterSpacing: '0px', wordSpacing: '0px', fontKerning: 'auto', fontStretch: 'normal',
      fontVariantCaps: 'normal', textRendering: 'auto', globalAlpha: 1, globalCompositeOperation: 'source-over',
      imageSmoothingEnabled: true, imageSmoothingQuality: 'low', shadowOffsetX: 0, shadowOffsetY: 0, shadowBlur: 0,
      shadowColor: 'rgba(0, 0, 0, 0)', filter: 'none',
    });

    // An image source (CanvasImageSource) as the natives take it: the source
    // (a context backing or an image URL) and its size; null when it has
    // nothing to draw. Throws for a canvas with no pixels and for objects
    // that are not image sources.
    const imageSource = (image, name) => {
      const kind = kindOf(image);
      if (kind !== undefined && kind.type === 1 && kind.namespace === HTML_NAMESPACE) {
        if (kind.local === 'img') {
          const url = image.currentSrc || image.src;
          if (url === '') return null;
          const size = N.canvasImageSize(url);
          return size === null ? null : {source: url, width: size[0], height: size[1]};
        }
        if (kind.local === 'canvas') {
          const width = image.width, height = image.height;
          if (width === 0 || height === 0) throw invalidState(`${name}: the canvas has a width or height of 0`);
          const context = contexts.get(image);
          // A canvas with no context is transparent black: it draws nothing,
          // and patterns take its size.
          return context === undefined ? {source: null, width, height} : {source: backingOf(context), width, height};
        }
        // Video frames are not decoded: a video has no image to draw yet.
        if (kind.local === 'video') return null;
      }
      if (kind !== undefined && kind.type === 1 && kind.local === 'image') return null;
      throw new TypeError(`${name}: the image argument is not a CanvasImageSource`);
    };

    let backingOf, resetContext;
    class CanvasRenderingContext2D {
      #b; #canvas; #s; #stack = [];
      constructor(token, canvas, width, height) {
        if (token !== TOKEN) throw new TypeError('Illegal constructor');
        this.#canvas = canvas;
        this.#b = N.canvasNew(canvas === null ? null : handleOf(canvas), width, height);
        this.#s = initialState();
      }
      static {
        backingOf = context => context.#b;
        resetContext = (context, width, height) => {
          N.canvasReset(context.#b, width, height);
          context.#s = initialState();
          context.#stack = [];
        };
      }
      get canvas() { return this.#canvas; }
      getContextAttributes() {
        this.#b;
        return {alpha: true, colorSpace: 'srgb', desynchronized: false, willReadFrequently: false};
      }
      isContextLost() { this.#b; return false; }

      // State.
      save() {
        if (this.#stack.length >= 65536) return;
        this.#stack.push({...this.#s});
        N.canvasSave(this.#b);
      }
      restore() {
        if (this.#stack.length === 0) return;
        this.#s = this.#stack.pop();
        N.canvasRestore(this.#b);
      }
      reset() {
        const canvas = this.#canvas;
        resetContext(this, canvas === null ? 0 : canvas.width, canvas === null ? 0 : canvas.height);
      }

      // Transformations.
      #transform(m) {
        if (!(isFinite(m[0]) && isFinite(m[1]) && isFinite(m[2]) && isFinite(m[3]) && isFinite(m[4]) && isFinite(m[5]))) return;
        this.#s.m = m;
        N.canvasSetTransform(this.#b, m[0], m[1], m[2], m[3], m[4], m[5]);
      }
      scale(x, y) {
        need(2, arguments.length, 'scale');
        x = +x; y = +y;
        if (!isFinite(x) || !isFinite(y)) return;
        const [a, b, c, d, e, f] = this.#s.m;
        this.#transform([a * x, b * x, c * y, d * y, e, f]);
      }
      rotate(angle) {
        need(1, arguments.length, 'rotate');
        angle = +angle;
        if (!isFinite(angle)) return;
        const [a, b, c, d, e, f] = this.#s.m, cos = Math.cos(angle), sin = Math.sin(angle);
        this.#transform([a * cos + c * sin, b * cos + d * sin, c * cos - a * sin, d * cos - b * sin, e, f]);
      }
      translate(x, y) {
        need(2, arguments.length, 'translate');
        x = +x; y = +y;
        if (!isFinite(x) || !isFinite(y)) return;
        const [a, b, c, d, e, f] = this.#s.m;
        this.#transform([a, b, c, d, a * x + c * y + e, b * x + d * y + f]);
      }
      transform(a, b, c, d, e, f) {
        need(6, arguments.length, 'transform');
        const n = [+a, +b, +c, +d, +e, +f];
        if (!n.every(isFinite)) return;
        this.#transform(multiply(this.#s.m, n));
      }
      setTransform(a = undefined, b, c, d, e, f) {
        if (arguments.length <= 1) {
          this.#transform(matrixInit(a, 'setTransform'));
          return;
        }
        need(6, arguments.length, 'setTransform');
        this.#transform([+a, +b, +c, +d, +e, +f]);
      }
      resetTransform() { this.#transform(IDENTITY); }
      getTransform() { return newMatrix([...this.#s.m]); }

      // Compositing and image smoothing.
      get globalAlpha() { return this.#s.globalAlpha; }
      set globalAlpha(value) {
        value = +value;
        if (!(value >= 0 && value <= 1) || value === this.#s.globalAlpha) return;
        this.#s.globalAlpha = value;
        N.canvasSetNumber(this.#b, 2, value);
      }
      get globalCompositeOperation() { return this.#s.globalCompositeOperation; }
      set globalCompositeOperation(value) {
        value = String(value);
        if (value === this.#s.globalCompositeOperation) return;
        if (N.canvasSetComposite(this.#b, value)) this.#s.globalCompositeOperation = value;
      }
      get imageSmoothingEnabled() { return this.#s.imageSmoothingEnabled; }
      set imageSmoothingEnabled(value) {
        value = !!value;
        this.#s.imageSmoothingEnabled = value;
        N.canvasSetNumber(this.#b, 4, value ? 1 : 0);
      }
      get imageSmoothingQuality() { return this.#s.imageSmoothingQuality; }
      set imageSmoothingQuality(value) { value = String(value); if (QUALITIES.includes(value)) this.#s.imageSmoothingQuality = value; }

      // Fill and stroke styles.
      #style(value, stroke) {
        const key = stroke ? 'strokeStyle' : 'fillStyle';
        let style = gradientBacking(value);
        if (style === undefined) style = patternBacking(value);
        if (style !== undefined) {
          N.canvasSetStyle(this.#b, stroke, style);
          this.#s[key] = value;
          return;
        }
        value = String(value);
        if (value === this.#s[key]) return;
        const parsed = parseColor(value);
        if (parsed === null) return;
        if (parsed !== this.#s[key]) N.canvasSetStyle(this.#b, stroke, parsed);
        this.#s[key] = parsed;
      }
      get fillStyle() { return this.#s.fillStyle; }
      set fillStyle(value) { this.#style(value, false); }
      get strokeStyle() { return this.#s.strokeStyle; }
      set strokeStyle(value) { this.#style(value, true); }
      createLinearGradient(x0, y0, x1, y1) {
        need(4, arguments.length, 'createLinearGradient');
        const values = [x0, y0, x1, y1].map(v => double(v, 'createLinearGradient'));
        return new CanvasGradient(TOKEN, N.canvasGradient(0, ...values));
      }
      createRadialGradient(x0, y0, r0, x1, y1, r1) {
        need(6, arguments.length, 'createRadialGradient');
        const values = [x0, y0, r0, x1, y1, r1].map(v => double(v, 'createRadialGradient'));
        if (values[2] < 0 || values[5] < 0) throw indexSize(`The ${values[2] < 0 ? 'r0' : 'r1'} provided is less than 0.`);
        return new CanvasGradient(TOKEN, N.canvasGradient(1, ...values));
      }
      createConicGradient(startAngle, x, y) {
        need(3, arguments.length, 'createConicGradient');
        const values = [startAngle, x, y].map(v => double(v, 'createConicGradient'));
        return new CanvasGradient(TOKEN, N.canvasGradient(2, ...values));
      }
      createPattern(image, repetition) {
        need(2, arguments.length, 'createPattern');
        const source = imageSource(image, 'createPattern');
        repetition = repetition === null ? '' : String(repetition);
        if (repetition === '') repetition = 'repeat';
        if (!['repeat', 'repeat-x', 'repeat-y', 'no-repeat'].includes(repetition))
          throw new DOMException(`createPattern: '${repetition}' is not a valid repetition`, 'SyntaxError');
        if (source === null) return null;
        const repeatX = repetition === 'repeat' || repetition === 'repeat-x';
        const repeatY = repetition === 'repeat' || repetition === 'repeat-y';
        const backing = source.source === null
          ? N.canvasPattern(source.width, source.height, repeatX, repeatY)
          : N.canvasPattern(source.source, repeatX, repeatY);
        return backing === null ? null : new CanvasPattern(TOKEN, backing);
      }

      // Shadows (state only).
      get shadowOffsetX() { return this.#s.shadowOffsetX; }
      set shadowOffsetX(value) { value = +value; if (isFinite(value)) this.#s.shadowOffsetX = value; }
      get shadowOffsetY() { return this.#s.shadowOffsetY; }
      set shadowOffsetY(value) { value = +value; if (isFinite(value)) this.#s.shadowOffsetY = value; }
      get shadowBlur() { return this.#s.shadowBlur; }
      set shadowBlur(value) { value = +value; if (isFinite(value) && value >= 0) this.#s.shadowBlur = value; }
      get shadowColor() { return this.#s.shadowColor; }
      set shadowColor(value) { const parsed = parseColor(String(value)); if (parsed !== null) this.#s.shadowColor = parsed; }
      get filter() { return this.#s.filter; }
      set filter(value) { this.#s.filter = String(value); }

      // Rectangles.
      clearRect(x, y, w, h) { need(4, arguments.length, 'clearRect'); N.canvasRectOp(this.#b, 2, +x, +y, +w, +h); }
      fillRect(x, y, w, h) { need(4, arguments.length, 'fillRect'); N.canvasRectOp(this.#b, 0, +x, +y, +w, +h); }
      strokeRect(x, y, w, h) { need(4, arguments.length, 'strokeRect'); N.canvasRectOp(this.#b, 1, +x, +y, +w, +h); }

      // Paths.
      beginPath() { N.canvasBeginPath(this.#b); }
      fill(path = undefined, rule = undefined) {
        const backing = pathBacking(path);
        if (backing === undefined) N.canvasFill(this.#b, null, fillRule(path, 'fill'));
        else N.canvasFill(this.#b, backing, fillRule(rule, 'fill'));
      }
      stroke(path = undefined) {
        const backing = pathBacking(path);
        if (path !== undefined && backing === undefined) throw new TypeError('stroke: argument 1 is not a Path2D');
        N.canvasStroke(this.#b, backing ?? null);
      }
      clip(path = undefined, rule = undefined) {
        const backing = pathBacking(path);
        if (backing === undefined) N.canvasClip(this.#b, null, fillRule(path, 'clip'));
        else N.canvasClip(this.#b, backing, fillRule(rule, 'clip'));
      }
      isPointInPath(a, b, c = undefined, d = undefined) {
        const backing = pathBacking(a);
        if (backing === undefined) {
          need(2, arguments.length, 'isPointInPath');
          return N.canvasHit(this.#b, null, +a, +b, fillRule(c, 'isPointInPath'), false);
        }
        need(3, arguments.length, 'isPointInPath');
        return N.canvasHit(this.#b, backing, +b, +c, fillRule(d, 'isPointInPath'), false);
      }
      isPointInStroke(a, b, c = undefined) {
        const backing = pathBacking(a);
        if (backing === undefined) {
          need(2, arguments.length, 'isPointInStroke');
          return N.canvasHit(this.#b, null, +a, +b, false, true);
        }
        need(3, arguments.length, 'isPointInStroke');
        return N.canvasHit(this.#b, backing, +b, +c, false, true);
      }
      drawFocusIfNeeded() { this.#b; }
      scrollPathIntoView() { this.#b; }

      // Line styles.
      get lineWidth() { return this.#s.lineWidth; }
      set lineWidth(value) {
        value = +value;
        if (!(value > 0 && value !== Infinity) || value === this.#s.lineWidth) return;
        this.#s.lineWidth = value;
        N.canvasSetNumber(this.#b, 0, value);
      }
      get lineCap() { return this.#s.lineCap; }
      set lineCap(value) {
        value = String(value);
        const index = CAPS.indexOf(value);
        if (index < 0 || value === this.#s.lineCap) return;
        this.#s.lineCap = value;
        N.canvasSetNumber(this.#b, 5, index);
      }
      get lineJoin() { return this.#s.lineJoin; }
      set lineJoin(value) {
        value = String(value);
        const index = JOINS.indexOf(value);
        if (index < 0 || value === this.#s.lineJoin) return;
        this.#s.lineJoin = value;
        N.canvasSetNumber(this.#b, 6, index);
      }
      get miterLimit() { return this.#s.miterLimit; }
      set miterLimit(value) {
        value = +value;
        if (!(value > 0 && value !== Infinity)) return;
        this.#s.miterLimit = value;
        N.canvasSetNumber(this.#b, 1, value);
      }
      setLineDash(segments) {
        need(1, arguments.length, 'setLineDash');
        if (typeof segments !== 'object' || segments === null || typeof segments[Symbol.iterator] !== 'function')
          throw new TypeError('setLineDash: argument 1 is not a sequence');
        const list = Array.from(segments, Number);
        if (!list.every(v => isFinite(v) && v >= 0)) return;
        const dash = list.length % 2 === 1 ? [...list, ...list] : list;
        this.#s.dash = dash;
        N.canvasSetDash(this.#b, ...dash);
      }
      getLineDash() { return [...this.#s.dash]; }
      get lineDashOffset() { return this.#s.lineDashOffset; }
      set lineDashOffset(value) {
        value = +value;
        if (!isFinite(value)) return;
        this.#s.lineDashOffset = value;
        N.canvasSetNumber(this.#b, 3, value);
      }

      // Text.
      get font() { return this.#s.font; }
      set font(value) {
        value = String(value);
        if (value === this.#s.font) return;
        // Relative sizes resolve against the canvas element's font size when
        // it is in a document, otherwise against the default 10px.
        let parent = NaN;
        if (RELATIVE_FONT.test(value) && this.#canvas.isConnected) {
          parent = parseFloat(globalThis.getComputedStyle(this.#canvas).fontSize);
        }
        const serialized = N.canvasSetFont(this.#b, value, parent);
        if (serialized !== null) this.#s.font = serialized;
      }
      get textAlign() { return this.#s.textAlign; }
      set textAlign(value) {
        value = String(value);
        const index = ALIGNS.indexOf(value);
        if (index < 0 || value === this.#s.textAlign) return;
        this.#s.textAlign = value;
        N.canvasSetNumber(this.#b, 7, index);
      }
      get textBaseline() { return this.#s.textBaseline; }
      set textBaseline(value) {
        value = String(value);
        const index = BASELINES.indexOf(value);
        if (index < 0 || value === this.#s.textBaseline) return;
        this.#s.textBaseline = value;
        N.canvasSetNumber(this.#b, 8, index);
      }
      get direction() { return this.#s.direction; }
      set direction(value) {
        value = String(value);
        if (!DIRECTIONS.includes(value)) return;
        this.#s.direction = value;
        N.canvasSetNumber(this.#b, 9, value === 'rtl' ? 1 : 0);
      }
      get letterSpacing() { return this.#s.letterSpacing; }
      set letterSpacing(value) { this.#s.letterSpacing = String(value); }
      get wordSpacing() { return this.#s.wordSpacing; }
      set wordSpacing(value) { this.#s.wordSpacing = String(value); }
      get fontKerning() { return this.#s.fontKerning; }
      set fontKerning(value) { value = String(value); if (KERNINGS.includes(value)) this.#s.fontKerning = value; }
      get fontStretch() { return this.#s.fontStretch; }
      set fontStretch(value) { value = String(value); if (STRETCHES.includes(value)) this.#s.fontStretch = value; }
      get fontVariantCaps() { return this.#s.fontVariantCaps; }
      set fontVariantCaps(value) { value = String(value); if (CAPS_VARIANTS.includes(value)) this.#s.fontVariantCaps = value; }
      get textRendering() { return this.#s.textRendering; }
      set textRendering(value) { value = String(value); if (RENDERINGS.includes(value)) this.#s.textRendering = value; }
      #text(text, x, y, maxWidth, stroke) {
        let max = NaN;
        if (maxWidth !== undefined) {
          // unrestricted double: Infinity means no limit; NaN or <= 0 draws nothing.
          max = +maxWidth;
          if (Number.isNaN(max) || max <= 0) return;
        }
        N.canvasText(this.#b, String(text), +x, +y, max, stroke);
      }
      fillText(text, x, y, maxWidth = undefined) { need(3, arguments.length, 'fillText'); this.#text(text, x, y, maxWidth, false); }
      strokeText(text, x, y, maxWidth = undefined) { need(3, arguments.length, 'strokeText'); this.#text(text, x, y, maxWidth, true); }
      measureText(text) {
        need(1, arguments.length, 'measureText');
        return new TextMetrics(TOKEN, N.canvasMeasure(this.#b, String(text)));
      }

      // Images.
      drawImage(image, ...rest) {
        const count = arguments.length;
        if (count !== 3 && count !== 5 && count !== 9) throw new TypeError(`drawImage: ${count} is not a valid argument count`);
        const b = this.#b;
        const source = imageSource(image, 'drawImage');
        if (source !== null && source.source === null) return;
        const n = rest.map(Number);
        if (source === null) return;
        const {width, height} = source;
        if (count === 3) N.canvasDrawImage(b, source.source, 0, 0, width, height, n[0], n[1], width, height);
        else if (count === 5) N.canvasDrawImage(b, source.source, 0, 0, width, height, n[0], n[1], n[2], n[3]);
        else N.canvasDrawImage(b, source.source, ...n);
      }

      // Pixel manipulation.
      createImageData(a, b = undefined, settings = undefined) {
        need(1, arguments.length, 'createImageData');
        if (isImageData(a)) return new ImageData(a.width, a.height);
        need(2, arguments.length, 'createImageData');
        const width = Math.abs(long(a)), height = Math.abs(long(b));
        if (width === 0 || height === 0) throw indexSize(`createImageData: the source ${width === 0 ? 'width' : 'height'} is 0`);
        return new ImageData(width, height);
      }
      getImageData(sx, sy, sw, sh, settings = undefined) {
        need(4, arguments.length, 'getImageData');
        let x = long(sx), y = long(sy), w = long(sw), h = long(sh);
        if (w === 0 || h === 0) throw indexSize(`getImageData: the source ${w === 0 ? 'width' : 'height'} is 0`);
        if (w < 0) { x += w; w = -w; }
        if (h < 0) { y += h; h = -h; }
        const data = new ImageData(w, h);
        N.canvasGetImageData(this.#b, x, y, w, h, data.data);
        return data;
      }
      putImageData(imageData, dx, dy, dirtyX = undefined, dirtyY = undefined, dirtyWidth = undefined, dirtyHeight = undefined) {
        const count = arguments.length;
        if (count !== 3 && count !== 7) throw new TypeError(`putImageData: ${count} is not a valid argument count`);
        if (!isImageData(imageData)) throw new TypeError('putImageData: argument 1 is not an ImageData');
        const {width, height, data} = imageData;
        const dirty = count === 7 ? [long(dirtyX), long(dirtyY), long(dirtyWidth), long(dirtyHeight)] : [0, 0, width, height];
        N.canvasPutImageData(this.#b, data, width, height, long(dx), long(dy), ...dirty);
      }
    }
    defineMembers(CanvasRenderingContext2D.prototype, pathMembers(context => backingOf(context)));
    finish(CanvasRenderingContext2D, 'CanvasRenderingContext2D');

    // AERO_WEBGL

    // The canvas element's hooks (elements.js).
    const encode = (canvas, type, quality) => {
      const width = canvas.width, height = canvas.height;
      if (width === 0 || height === 0) return 'data:,';
      const jpeg = String(type).toLowerCase() === 'image/jpeg';
      const context = contexts.get(canvas);
      // A canvas without a context has a transparent black bitmap.
      const backing = context === undefined || (webgl !== null && webgl.version(context) !== 0) ? N.canvasNew(null, width, height) : backingOf(context);
      return N.canvasEncode(backing, jpeg, typeof quality === 'number' ? quality : NaN);
    };
    let watching = false;
    canvasHooks = {
      getContext(canvas, id, options) {
        const existing = contexts.get(canvas);
        const version = id === 'webgl' || id === 'experimental-webgl' ? 1 : id === 'webgl2' ? 2 : 0;
        if (version !== 0) {
          // One context per canvas: a WebGL one only answers its own version.
          if (existing !== undefined) return webgl !== null && webgl.version(existing) === version ? existing : null;
          if (webgl === null) return null;
          if (!watching) watchAttributes();
          const context = webgl.create(canvas, version, options);
          if (context !== null) contexts.set(canvas, context);
          return context;
        }
        if (id !== '2d') return null;
        if (existing !== undefined) return webgl !== null && webgl.version(existing) !== 0 ? null : existing;
        if (!watching) watchAttributes();
        const context = new CanvasRenderingContext2D(TOKEN, canvas, canvas.width, canvas.height);
        contexts.set(canvas, context);
        return context;
      },
      toDataURL: encode,
      toBlob(canvas, callback, type, quality) {
        const url = encode(canvas, type, quality);
        setTimeout(() => {
          if (url === 'data:,') return callback(null);
          const [header, data] = url.split(',');
          const binary = atob(data);
          const bytes = new Uint8Array(binary.length);
          for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
          callback(new Blob([bytes], {type: header.slice(5, header.indexOf(';'))}));
        });
      },
    };
    // Setting `width` or `height` (even to the same value) resets the bitmap
    // and the context's state (§4.12.5, "set bitmap dimensions").
    const resized = canvas => {
      const context = contexts.get(canvas);
      if (context === undefined) return;
      if (webgl !== null && webgl.version(context) !== 0) webgl.resize(context, canvas.width, canvas.height);
      else resetContext(context, canvas.width, canvas.height);
    };
    for (const name of ['width', 'height']) {
      const descriptor = Object.getOwnPropertyDescriptor(CanvasElement.prototype, name);
      const set = descriptor.set;
      descriptor.set = Object.getOwnPropertyDescriptor({set [name](value) { Reflect.apply(set, this, [value]); resized(this); }}, name).set;
      Object.defineProperty(CanvasElement.prototype, name, descriptor);
    }
    // Attribute changes through the Element API reset the bitmap too. The
    // wrappers are installed with the first context, so documents without
    // canvas contexts keep the plain methods.
    const watchAttributes = () => {
      watching = true;
      const methods = {setAttribute: 0, removeAttribute: 0, toggleAttribute: 0, setAttributeNS: 1, removeAttributeNS: 1};
      for (const [method, index] of Object.entries(methods)) {
        const descriptor = Object.getOwnPropertyDescriptor(ElementProto, method);
        if (descriptor === undefined || typeof descriptor.value !== 'function') continue;
        const original = descriptor.value;
        const wrapped = {[method]() {
          const result = original.apply(this, arguments);
          const context = contexts.get(this);
          if (context !== undefined) {
            const name = String(arguments[index]).toLowerCase();
            if ((name === 'width' || name === 'height') && (index === 0 || arguments[0] === null || arguments[0] === '')) resized(this);
          }
          return result;
        }}[method];
        Object.defineProperty(wrapped, 'length', {value: original.length});
        Object.defineProperty(ElementProto, method, {...descriptor, value: wrapped});
      }
    };
  }
