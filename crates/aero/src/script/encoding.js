  // TextEncoder/TextDecoder (UTF-8 only), atob/btoa, crypto
  // (getRandomValues, randomUUID; no SubtleCrypto) and in-memory Blobs with
  // blob: URLs (nothing fetches them yet).
  // References: https://encoding.spec.whatwg.org/#api, https://w3c.github.io/FileAPI/#blob-section,
  // https://html.spec.whatwg.org/#atob, https://w3c.github.io/webcrypto/#crypto-interface.
  const utf8Encode = text => {
    const bytes = new Uint8Array(text.length * 3);
    let length = 0;
    for (let index = 0; index < text.length; ++index) {
      let code = text.charCodeAt(index);
      if (code < 0x80) { bytes[length++] = code; continue; }
      if (code >= 0xD800 && code <= 0xDBFF && index + 1 < text.length) {
        const next = text.charCodeAt(index + 1);
        if (next >= 0xDC00 && next <= 0xDFFF) { code = 0x10000 + ((code - 0xD800) << 10) + (next - 0xDC00); ++index; }
      }
      // Lone surrogates were replaced by the USVString conversion.
      if (code < 0x800) { bytes[length++] = 0xC0 | code >> 6; bytes[length++] = 0x80 | code & 0x3F; }
      else if (code < 0x10000) { bytes[length++] = 0xE0 | code >> 12; bytes[length++] = 0x80 | code >> 6 & 0x3F; bytes[length++] = 0x80 | code & 0x3F; }
      else { bytes[length++] = 0xF0 | code >> 18; bytes[length++] = 0x80 | code >> 12 & 0x3F; bytes[length++] = 0x80 | code >> 6 & 0x3F; bytes[length++] = 0x80 | code & 0x3F; }
    }
    return bytes.slice(0, length);
  };
  class TextEncoder {
    #brand = true;
    static #check(object) { if (typeof object !== 'object' || object === null || !(#brand in object)) throw new TypeError('Illegal invocation'); }
    get encoding() { TextEncoder.#check(this); return 'utf-8'; }
    encode(input = '') { TextEncoder.#check(this); return utf8Encode(usv(input)); }
    encodeInto(source, destination) {
      TextEncoder.#check(this);
      if (arguments.length < 2) throw new TypeError('encodeInto requires a source and a destination');
      if (typedArrayName(destination) !== 'Uint8Array') throw new TypeError('encodeInto requires a Uint8Array');
      source = usv(source);
      let read = 0, written = 0;
      const capacity = destination.length;
      while (read < source.length) {
        const code = source.codePointAt(read), units = code > 0xFFFF ? 2 : 1;
        const size = code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
        if (written + size > capacity) break;
        destination.set(utf8Encode(source.slice(read, read + units)), written);
        read += units; written += size;
      }
      return {read, written};
    }
  }
  const UTF8_LABELS = ['unicode-1-1-utf-8', 'unicode11utf8', 'unicode20utf8', 'utf-8', 'utf8', 'x-unicode20utf8'];
  // The [[TypedArrayName]] of a typed array (undefined for anything else).
  const typedArrayTag = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
  const typedArrayName = value => Reflect.apply(typedArrayTag, value, []);
  const arrayBufferLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  const isArrayBuffer = value => { try { Reflect.apply(arrayBufferLength, value, []); return true; } catch (_) { return false; } };
  const sourceBytes = input => {
    if (input === undefined) return new Uint8Array(0);
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    if (isArrayBuffer(input)) return new Uint8Array(input);
    throw new TypeError('decode requires an ArrayBuffer or ArrayBufferView');
  };
  class TextDecoder {
    #fatal; #ignoreBOM; #pending = null; #bomSeen = false;
    static #check(object) { if (typeof object !== 'object' || object === null || !(#fatal in object)) throw new TypeError('Illegal invocation'); }
    constructor(label = 'utf-8', options = {}) {
      const name = String(label).replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, '').toLowerCase();
      if (!UTF8_LABELS.includes(name)) throw new RangeError(`The encoding label '${label}' is not supported`);
      this.#fatal = !!options?.fatal;
      this.#ignoreBOM = !!options?.ignoreBOM;
    }
    get encoding() { TextDecoder.#check(this); return 'utf-8'; }
    get fatal() { TextDecoder.#check(this); return this.#fatal; }
    get ignoreBOM() { TextDecoder.#check(this); return this.#ignoreBOM; }
    decode(input = undefined, options = {}) {
      TextDecoder.#check(this);
      const stream = !!options?.stream;
      let bytes = sourceBytes(input);
      if (this.#pending !== null) {
        const joined = new Uint8Array(this.#pending.length + bytes.length);
        joined.set(this.#pending); joined.set(bytes, this.#pending.length);
        bytes = joined;
        this.#pending = null;
      }
      let {text, consumed} = utf8Decode(bytes, this.#fatal, stream);
      if (consumed < bytes.length) this.#pending = bytes.slice(consumed);
      if (!this.#ignoreBOM && !this.#bomSeen && text.length) {
        if (text.charCodeAt(0) === 0xFEFF) text = text.slice(1);
        this.#bomSeen = true;
      }
      if (!stream) { this.#pending = null; this.#bomSeen = false; }
      return text;
    }
  }
  // The Encoding Standard's UTF-8 decoder: each maximal invalid subpart
  // becomes one U+FFFD (or a TypeError when fatal). When streaming, an
  // incomplete sequence at the end is left unconsumed.
  const utf8Decode = (bytes, fatal, stream) => {
    const chunks = [], units = [];
    const flush = () => { chunks.push(String.fromCharCode.apply(null, units)); units.length = 0; };
    const invalid = () => {
      if (fatal) throw new TypeError('The encoded data was not valid UTF-8');
      units.push(0xFFFD);
    };
    let index = 0;
    const end = bytes.length;
    while (index < end) {
      if (units.length > 8192) flush();
      const byte = bytes[index];
      if (byte < 0x80) { units.push(byte); ++index; continue; }
      let needed, code, lower = 0x80, upper = 0xBF;
      if (byte >= 0xC2 && byte <= 0xDF) { needed = 1; code = byte & 0x1F; }
      else if (byte >= 0xE0 && byte <= 0xEF) { needed = 2; code = byte & 0xF; if (byte === 0xE0) lower = 0xA0; else if (byte === 0xED) upper = 0x9F; }
      else if (byte >= 0xF0 && byte <= 0xF4) { needed = 3; code = byte & 0x7; if (byte === 0xF0) lower = 0x90; else if (byte === 0xF4) upper = 0x8F; }
      else { invalid(); ++index; continue; }
      let next = index + 1, complete = true;
      for (let seen = 0; seen < needed; ++seen, ++next) {
        if (next >= end) {
          if (stream) { flush(); return {text: chunks.join(''), consumed: index}; }
          complete = false;
          break;
        }
        const continuation = bytes[next];
        if (continuation < lower || continuation > upper) { complete = false; break; }
        lower = 0x80; upper = 0xBF;
        code = code << 6 | continuation & 0x3F;
      }
      if (!complete) { invalid(); index = next; continue; }
      if (code > 0xFFFF) { code -= 0x10000; units.push(0xD800 + (code >> 10), 0xDC00 + (code & 0x3FF)); }
      else units.push(code);
      index = next;
    }
    flush();
    return {text: chunks.join(''), consumed: end};
  };

  // Forgiving base64 over binary strings (code units 0..255).
  const BASE64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const base64Values = new Map([...BASE64].map((char, index) => [char, index]));
  const btoa = function btoa(data) {
    if (!arguments.length) throw new TypeError('btoa requires data');
    const text = `${data}`;
    let output = '';
    for (let index = 0; index < text.length; index += 3) {
      const a = text.charCodeAt(index), b = text.charCodeAt(index + 1), c = text.charCodeAt(index + 2);
      if (a > 0xFF || b > 0xFF || c > 0xFF) throw new DOMException('The string contains characters outside of the Latin1 range', 'InvalidCharacterError');
      const bits = a << 16 | (b || 0) << 8 | (c || 0);
      output += BASE64[bits >> 18] + BASE64[bits >> 12 & 63] +
        (index + 1 < text.length ? BASE64[bits >> 6 & 63] : '=') + (index + 2 < text.length ? BASE64[bits & 63] : '=');
    }
    return output;
  };
  const atob = function atob(data) {
    if (!arguments.length) throw new TypeError('atob requires data');
    let text = `${data}`.replace(/[\t\n\f\r ]/g, '');
    if (text.length % 4 === 0) text = text.replace(/==?$/, '');
    if (text.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(text)) throw new DOMException('The string to be decoded is not correctly encoded', 'InvalidCharacterError');
    let output = '', buffer = 0, bits = 0;
    for (const char of text) {
      buffer = buffer << 6 | base64Values.get(char);
      bits += 6;
      if (bits >= 8) { bits -= 8; output += String.fromCharCode(buffer >> bits & 0xFF); }
    }
    return output;
  };

  const INTEGER_ARRAYS = ['Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array', 'Uint16Array', 'Int32Array', 'Uint32Array', 'BigInt64Array', 'BigUint64Array'];
  const cryptos = K.table('cryptos');
  class Crypto {
    constructor() { throw new TypeError('Illegal constructor'); }
    getRandomValues(array) {
      if (!cryptos.has(this)) throw new TypeError('Illegal invocation');
      if (!arguments.length) throw new TypeError('getRandomValues requires an array');
      if (!INTEGER_ARRAYS.includes(typedArrayName(array))) throw new DOMException('The array is not an integer typed array', 'TypeMismatchError');
      if (array.byteLength > 65536) throw new DOMException(`The array's byte length (${array.byteLength}) exceeds 65536`, 'QuotaExceededError');
      const random = N.randomBytes(array.byteLength), view = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
      for (let index = 0; index < random.length; ++index) view[index] = random.charCodeAt(index);
      return array;
    }
    randomUUID() {
      if (!cryptos.has(this)) throw new TypeError('Illegal invocation');
      const random = N.randomBytes(16), bytes = [];
      for (let index = 0; index < 16; ++index) bytes.push(random.charCodeAt(index));
      bytes[6] = bytes[6] & 0x0F | 0x40;
      bytes[8] = bytes[8] & 0x3F | 0x80;
      const hex = bytes.map(byte => byte.toString(16).padStart(2, '0')).join('');
      return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    }
  }
  // Blob bytes live in a kernel table, so another realm's Blob is accepted.
  const blobs = K.table('blobs');
  const blobState = object => {
    const state = blobs.get(object);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const blobPart = part => {
    if (blobs.has(part)) return blobs.get(part).bytes;
    if (part instanceof ArrayBuffer) return new Uint8Array(part.slice(0));
    if (ArrayBuffer.isView(part)) return new Uint8Array(part.buffer.slice(part.byteOffset, part.byteOffset + part.byteLength));
    return utf8Encode(usv(part));
  };
  const blobType = type => (type === undefined ? '' : String(type)).match(/^[\x20-\x7E]*$/) ? String(type ?? '').toLowerCase() : '';
  class Blob {
    constructor(parts = undefined, options = undefined) {
      if (parts !== undefined && (parts === null || typeof parts[Symbol.iterator] !== 'function')) throw new TypeError('Blob parts must be a sequence');
      const chunks = parts === undefined ? [] : Array.from(parts, blobPart);
      const bytes = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
      let offset = 0;
      for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.length; }
      blobs.set(this, {bytes, type: blobType(options?.type)});
    }
    get size() { return blobState(this).bytes.length; }
    get type() { return blobState(this).type; }
    slice(start = 0, end = undefined, type = undefined) {
      const {bytes} = blobState(this), size = bytes.length;
      const clamp = (value, fallback) => { value = value === undefined ? fallback : Math.trunc(Number(value)) || 0; return value < 0 ? Math.max(size + value, 0) : Math.min(value, size); };
      const blob = Object.create(Blob.prototype);
      blobs.set(blob, {bytes: bytes.slice(clamp(start, 0), Math.max(clamp(end, size), clamp(start, 0))), type: blobType(type)});
      return blob;
    }
    text() { const {bytes} = blobState(this); return Promise.resolve(new TextDecoder().decode(bytes)); }
    arrayBuffer() { const {bytes} = blobState(this); return Promise.resolve(bytes.slice().buffer); }
    bytes() { const {bytes} = blobState(this); return Promise.resolve(bytes.slice()); }
  }
  // blob: URLs name Blobs of this agent until revoked.
  const blobURLs = K.stores;
  let blobCounter = 0;
  Object.defineProperties(URL, {
    createObjectURL: {value: function createObjectURL(blob) {
      blobState(blob);
      const origin = globalThis.location?.origin ?? 'null';
      const url = `blob:${origin}/${crypto.randomUUID?.() ?? ++blobCounter}`;
      let urls = blobURLs.get('blob');
      if (urls === undefined) blobURLs.set('blob', urls = new Map());
      urls.set(url, blob);
      return url;
    }, writable: true, enumerable: true, configurable: true},
    revokeObjectURL: {value: function revokeObjectURL(url) { blobURLs.get('blob')?.delete(String(url)); }, writable: true, enumerable: true, configurable: true},
  });
  const crypto = Object.create(Crypto.prototype);
  cryptos.set(crypto, realm);
  for (const constructor of [TextEncoder, TextDecoder, Crypto, Blob]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.defineProperties(globalThis, {
    atob: {value: atob, writable: true, enumerable: true, configurable: true},
    btoa: {value: btoa, writable: true, enumerable: true, configurable: true},
    crypto: {get() { return crypto; }, enumerable: true, configurable: true},
  });
  Object.assign(globalThis, {TextEncoder, TextDecoder, Crypto, Blob});
