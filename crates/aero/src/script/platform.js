  // Smaller platform interfaces pages commonly touch: CDATASection, more
  // event interfaces, XMLSerializer, DOMPoint, File, FileList and
  // FileReader, visualViewport, Audio, document.fonts and FontFace,
  // navigator.permissions and navigator.geolocation (always denied), and
  // the Prioritized Task Scheduling `scheduler`. Each does what a page can
  // observe without the missing subsystems (fonts added here do not render,
  // there are no touch points and no position).

  // CDATASection: nodes only come from XML parsers, which make none.
  class CDATASection extends Text {
    constructor() { throw new TypeError('Illegal constructor'); }
  }

  // Event interfaces with their init dictionaries.
  const eventInterface = (name, base, members) => {
    const states = new WeakMap();
    const constructor = class extends base {
      constructor(type, init = undefined) {
        if (!arguments.length) throw new TypeError(`${name} requires a type`);
        super(type, init);
        const dictionary = init ?? {};
        const state = {};
        for (const [member, fallback] of Object.entries(members))
          state[member] = dictionary[member] === undefined ? fallback : dictionary[member];
        states.set(this, state);
      }
    };
    Object.defineProperty(constructor, 'name', {value: name});
    for (const member of Object.keys(members)) {
      Object.defineProperty(constructor.prototype, member, {
        get() { const state = states.get(this); if (!state) throw new TypeError('Illegal invocation'); return state[member]; },
        enumerable: true, configurable: true,
      });
    }
    return constructor;
  };
  const StorageEvent = eventInterface('StorageEvent', Event, {key: null, oldValue: null, newValue: null, url: '', storageArea: null});
  const PageTransitionEvent = eventInterface('PageTransitionEvent', Event, {persisted: false});
  const ClipboardEvent = eventInterface('ClipboardEvent', Event, {clipboardData: null});
  const TouchEvent = eventInterface('TouchEvent', UIEvent, {touches: [], targetTouches: [], changedTouches: [],
    altKey: false, metaKey: false, ctrlKey: false, shiftKey: false});

  // XMLSerializer: the HTML serialization of a node (documents and
  // fragments serialize their children).
  const escapeText = text => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/\u00a0/g, '&nbsp;');
  const serializeNode = node => {
    switch (node.nodeType) {
      case 1: return node.outerHTML;
      case 3: return escapeText(node.data);
      case 8: return `<!--${node.data}-->`;
      case 7: return `<?${node.target} ${node.data}?>`;
      case 10: return `<!DOCTYPE ${node.name}>`;
      case 9: case 11: return Array.prototype.map.call(node.childNodes, serializeNode).join('');
      default: return '';
    }
  };
  class XMLSerializer {
    serializeToString(node) {
      if (!(node instanceof Node)) throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
      return serializeNode(node);
    }
  }

  // DOMPointReadOnly and DOMPoint (Geometry Interfaces §3).
  const pointStates = new WeakMap();
  const pointState = object => { const state = pointStates.get(object); if (!state) throw new TypeError('Illegal invocation'); return state; };
  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) { pointStates.set(this, {x: Number(x), y: Number(y), z: Number(z), w: Number(w)}); }
    static fromPoint(other = {}) { return new this(other.x ?? 0, other.y ?? 0, other.z ?? 0, other.w ?? 1); }
    get x() { return pointState(this).x; }
    get y() { return pointState(this).y; }
    get z() { return pointState(this).z; }
    get w() { return pointState(this).w; }
    matrixTransform(matrix = {}) {
      const {x, y, z, w} = pointState(this);
      const m = matrix instanceof DOMMatrix ? matrix : new DOMMatrix();
      const value = key => m[key] ?? 0;
      return new DOMPoint(
        value('m11') * x + value('m21') * y + (m.m31 ?? 0) * z + value('m41') * w,
        value('m12') * x + value('m22') * y + (m.m32 ?? 0) * z + value('m42') * w,
        (m.m13 ?? 0) * x + (m.m23 ?? 0) * y + (m.m33 ?? 1) * z + (m.m43 ?? 0) * w,
        (m.m14 ?? 0) * x + (m.m24 ?? 0) * y + (m.m34 ?? 0) * z + (m.m44 ?? 1) * w);
    }
    toJSON() { const {x, y, z, w} = pointState(this); return {x, y, z, w}; }
  }
  class DOMPoint extends DOMPointReadOnly {
    get x() { return pointState(this).x; } set x(value) { pointState(this).x = Number(value); }
    get y() { return pointState(this).y; } set y(value) { pointState(this).y = Number(value); }
    get z() { return pointState(this).z; } set z(value) { pointState(this).z = Number(value); }
    get w() { return pointState(this).w; } set w(value) { pointState(this).w = Number(value); }
  }

  // File, FileList and FileReader (File API). Files come from script and
  // from file inputs (forms.js).
  const fileStates = new WeakMap();
  const fileState = object => { const state = fileStates.get(object); if (!state) throw new TypeError('Illegal invocation'); return state; };
  class File extends Blob {
    constructor(bits, name, options = undefined) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'File': 2 arguments required");
      super(bits, options);
      const modified = options?.lastModified;
      fileStates.set(this, {name: usv(name).replace(/\//g, ':'), lastModified: modified === undefined ? Date.now() : Number(modified)});
    }
    get name() { return fileState(this).name; }
    get lastModified() { return fileState(this).lastModified; }
    get webkitRelativePath() { fileState(this); return ''; }
  }
  const fileLists = new WeakMap();
  class FileList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return fileLists.get(this).length; }
    item(index) { return fileLists.get(this)[index >>> 0] ?? null; }
    *[Symbol.iterator]() { yield* fileLists.get(this); }
  }
  // Indexed like an array (`input.files[0]`).
  makeFileList = files => {
    const list = Object.create(FileList.prototype);
    fileLists.set(list, Object.freeze([...files]));
    files.forEach((file, index) => Object.defineProperty(list, index, {value: file, enumerable: true}));
    return list;
  };
  const readerStates = new WeakMap();
  const readerState = object => { const state = readerStates.get(object); if (!state) throw new TypeError('Illegal invocation'); return state; };
  class FileReader extends EventTarget {
    constructor() { super(); readerStates.set(this, {readyState: 0, result: null, error: null, job: 0}); }
    get readyState() { return readerState(this).readyState; }
    get result() { return readerState(this).result; }
    get error() { return readerState(this).error; }
    abort() {
      const state = readerState(this);
      if (state.readyState !== 1) return;
      state.job++;
      state.readyState = 2;
      state.result = null;
      for (const type of ['abort', 'loadend']) dispatchEventInternal(this, new ProgressEvent(type), true);
    }
    readAsText(blob, encoding = undefined) { readBlob(this, blob, 'text', encoding); }
    readAsArrayBuffer(blob) { readBlob(this, blob, 'arraybuffer'); }
    readAsDataURL(blob) { readBlob(this, blob, 'dataurl'); }
    readAsBinaryString(blob) { readBlob(this, blob, 'binary'); }
  }
  // Reads `blob` in a task: loadstart, then the result with progress, load
  // and loadend (an abort meanwhile cancels the job).
  const readBlob = (reader, blob, format, encoding = undefined) => {
    const state = readerState(reader);
    if (!(blob instanceof Blob)) throw new TypeError('The argument is not a Blob.');
    if (state.readyState === 1) throw new DOMException('The object is already busy reading Blobs.', 'InvalidStateError');
    Object.assign(state, {readyState: 1, result: null, error: null});
    const job = ++state.job;
    const {bytes, type} = blobs.get(blob);
    setTimeout(() => {
      if (state.job !== job) return;
      dispatchEventInternal(reader, new ProgressEvent('loadstart', {total: bytes.length, lengthComputable: true}), true);
      if (state.job !== job) return;
      let result;
      if (format === 'text') result = new TextDecoder(encoding ?? 'utf-8').decode(bytes);
      else if (format === 'arraybuffer') result = bytes.slice().buffer;
      else {
        let binary = '';
        for (let index = 0; index < bytes.length; index += 8192) binary += String.fromCharCode(...bytes.subarray(index, index + 8192));
        result = format === 'binary' ? binary : `data:${type || 'application/octet-stream'};base64,${btoa(binary)}`;
      }
      state.readyState = 2;
      state.result = result;
      const progress = {loaded: bytes.length, total: bytes.length, lengthComputable: true};
      for (const kind of ['progress', 'load', 'loadend']) dispatchEventInternal(reader, new ProgressEvent(kind, progress), true);
    }, 0);
  };
  for (const type of ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend']) {
    Object.defineProperty(FileReader.prototype, `on${type}`, {
      get() { readerState(this); return getEventHandler(this, type); },
      set(value) { readerState(this); setEventHandler(this, type, value); },
      enumerable: true, configurable: true,
    });
  }
  for (const [name, value] of Object.entries({EMPTY: 0, LOADING: 1, DONE: 2})) {
    Object.defineProperty(FileReader, name, {value, enumerable: true});
    Object.defineProperty(FileReader.prototype, name, {value, enumerable: true});
  }

  // visualViewport: the layout viewport at scale 1 (no pinch zoom).
  class VisualViewport extends EventTarget {
    constructor(token = undefined) { if (token !== VisualViewport) throw new TypeError('Illegal constructor'); super(); }
    get offsetLeft() { return 0; }
    get offsetTop() { return 0; }
    get pageLeft() { return globalThis.scrollX; }
    get pageTop() { return globalThis.scrollY; }
    get width() { return document.documentElement?.clientWidth || globalThis.innerWidth; }
    get height() { return globalThis.innerHeight; }
    get scale() { return 1; }
  }
  for (const type of ['resize', 'scroll', 'scrollend']) {
    Object.defineProperty(VisualViewport.prototype, `on${type}`, {
      get() { return getEventHandler(this, type); },
      set(value) { setEventHandler(this, type, value); },
      enumerable: true, configurable: true,
    });
  }
  const visualViewport = new VisualViewport(VisualViewport);

  // new Audio(src): an <audio> element (media does not play yet).
  const Audio = function Audio(src = undefined) {
    if (new.target === undefined) throw new TypeError("Failed to construct 'Audio': Please use the 'new' operator");
    const audio = document.createElement('audio');
    audio.setAttribute('preload', 'auto');
    if (src !== undefined) audio.setAttribute('src', String(src));
    return audio;
  };
  if (typeof HTMLAudioElement === 'function') Audio.prototype = HTMLAudioElement.prototype;

  // CSS Font Loading: faces added by script are listed but not used for
  // rendering; stylesheet fonts load with the page, so the set is loaded.
  const faceStates = new WeakMap();
  const faceState = object => { const state = faceStates.get(object); if (!state) throw new TypeError('Illegal invocation'); return state; };
  class FontFace {
    constructor(family, source, descriptors = {}) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'FontFace': 2 arguments required");
      const state = {family: String(family), status: 'unloaded', loaded: null};
      for (const key of ['style', 'weight', 'stretch', 'unicodeRange', 'featureSettings', 'display'])
        state[key] = descriptors?.[key] === undefined ? (key === 'unicodeRange' ? 'U+0-10FFFF' : key === 'display' ? 'auto' : 'normal') : String(descriptors[key]);
      state.loaded = new Promise(resolve => { state.resolve = resolve; });
      faceStates.set(this, state);
    }
    get family() { return faceState(this).family; }
    get style() { return faceState(this).style; }
    get weight() { return faceState(this).weight; }
    get stretch() { return faceState(this).stretch; }
    get unicodeRange() { return faceState(this).unicodeRange; }
    get featureSettings() { return faceState(this).featureSettings; }
    get display() { return faceState(this).display; }
    get status() { return faceState(this).status; }
    get loaded() { return faceState(this).loaded; }
    load() { const state = faceState(this); state.status = 'loaded'; state.resolve(this); return state.loaded; }
  }
  const fontFaces = new Set();
  class FontFaceSet extends EventTarget {
    constructor(token = undefined) { if (token !== FontFaceSet) throw new TypeError('Illegal constructor'); super(); }
    get ready() { return Promise.resolve(this); }
    get status() { return 'loaded'; }
    get size() { return fontFaces.size; }
    add(face) { faceState(face); fontFaces.add(face); return this; }
    delete(face) { return fontFaces.delete(face); }
    has(face) { return fontFaces.has(face); }
    clear() { fontFaces.clear(); }
    forEach(callback, thisArg = undefined) { for (const face of fontFaces) Reflect.apply(callback, thisArg, [face, face, this]); }
    values() { return fontFaces.values(); }
    keys() { return fontFaces.values(); }
    entries() { return [...fontFaces].map(face => [face, face])[Symbol.iterator](); }
    [Symbol.iterator]() { return fontFaces.values(); }
    check() { return true; }
    load() { return Promise.resolve([]); }
  }
  for (const type of ['loading', 'loadingdone', 'loadingerror']) {
    Object.defineProperty(FontFaceSet.prototype, `on${type}`, {
      get() { return getEventHandler(this, type); },
      set(value) { setEventHandler(this, type, value); },
      enumerable: true, configurable: true,
    });
  }
  const fonts = new FontFaceSet(FontFaceSet);
  Object.defineProperty(Document.prototype, 'fonts', {get() { return this === document ? fonts : null; }, enumerable: true, configurable: true});

  // Permissions: every query reports 'prompt' (nothing has been granted).
  class PermissionStatus extends EventTarget {
    #name;
    constructor(token = undefined, name = '') { if (token !== PermissionStatus) throw new TypeError('Illegal constructor'); super(); this.#name = name; }
    get name() { return this.#name; }
    get state() { return 'prompt'; }
    get onchange() { return getEventHandler(this, 'change'); }
    set onchange(value) { setEventHandler(this, 'change', value); }
  }
  class Permissions {
    constructor() { throw new TypeError('Illegal constructor'); }
    query(descriptor) {
      if (descriptor === null || typeof descriptor !== 'object' || typeof descriptor.name !== 'string')
        return Promise.reject(new TypeError("Failed to execute 'query' on 'Permissions': required member name is undefined."));
      return Promise.resolve(new PermissionStatus(PermissionStatus, descriptor.name));
    }
  }
  const permissions = Object.create(Permissions.prototype);
  // Geolocation: the user never grants it.
  class GeolocationPositionError {
    #message;
    constructor(token = undefined, message = '') { if (token !== GeolocationPositionError) throw new TypeError('Illegal constructor'); this.#message = message; }
    get code() { return 1; }
    get message() { return this.#message; }
  }
  Object.assign(GeolocationPositionError, {PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3});
  Object.assign(GeolocationPositionError.prototype, {PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3});
  let watches = 0;
  class Geolocation {
    constructor() { throw new TypeError('Illegal constructor'); }
    getCurrentPosition(success, error = null) {
      if (typeof success !== 'function') throw new TypeError("Failed to execute 'getCurrentPosition' on 'Geolocation': parameter 1 is not a function.");
      if (typeof error === 'function') setTimeout(() => error(new GeolocationPositionError(GeolocationPositionError, 'User denied Geolocation')), 0);
    }
    watchPosition(success, error = null) { this.getCurrentPosition(success, error); return ++watches; }
    clearWatch() {}
  }
  const geolocation = Object.create(Geolocation.prototype);
  // Beacon: a keepalive POST whose outcome the page never sees. Bodies over
  // the keepalive quota (64 KiB) are refused with false.
  const BEACON_QUOTA = 65536;
  const safelistedTypes = ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'];
  const sendBeacon = function sendBeacon(url, data = null) {
    if (!arguments.length) throw new TypeError("Failed to execute 'sendBeacon' on 'Navigator': 1 argument required, but only 0 present.");
    let target;
    try { target = new URL(String(url), document.baseURI); } catch (_) {
      throw new TypeError("Failed to execute 'sendBeacon' on 'Navigator': The URL argument is ill-formed or unsupported.");
    }
    if (target.protocol !== 'http:' && target.protocol !== 'https:')
      throw new TypeError("Failed to execute 'sendBeacon' on 'Navigator': Beacons are only supported over HTTP(S).");
    const init = {method: 'POST', credentials: 'include', keepalive: true, mode: 'no-cors'};
    if (data !== null && data !== undefined) {
      const request = new Request(target.href, {method: 'POST', body: data});
      const type = (request.headers.get('content-type') ?? '').split(';')[0].trim().toLowerCase();
      if (type !== '' && !safelistedTypes.includes(type)) init.mode = 'cors';
      const size = typeof data === 'string' ? new TextEncoder().encode(data).length
        : data instanceof Blob ? data.size
        : ArrayBuffer.isView(data) ? data.byteLength
        : data instanceof ArrayBuffer ? data.byteLength : 0;
      if (size > BEACON_QUOTA) return false;
      init.body = request.body === null ? null : data;
    }
    fetch(target.href, init).catch(() => {});
    return true;
  };
  Object.defineProperties(Navigator.prototype, {
    permissions: {get() { return permissions; }, enumerable: true, configurable: true},
    geolocation: {get() { return geolocation; }, enumerable: true, configurable: true},
    sendBeacon: {value: sendBeacon, writable: true, enumerable: true, configurable: true},
  });

  // Prioritized Task Scheduling: tasks run as timers; priorities only order
  // nothing yet.
  class Scheduler {
    constructor() { throw new TypeError('Illegal constructor'); }
    postTask(callback, options = {}) {
      if (typeof callback !== 'function') return Promise.reject(new TypeError("Failed to execute 'postTask' on 'Scheduler': parameter 1 is not a function."));
      const signal = options?.signal ?? null;
      if (signal?.aborted) return Promise.reject(signal.reason);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          signal?.removeEventListener('abort', abort);
          try { resolve(callback()); } catch (error) { reject(error); }
        }, Math.max(0, Number(options?.delay) || 0));
        const abort = () => { clearTimeout(timer); reject(signal.reason); };
        signal?.addEventListener('abort', abort, {once: true});
      });
    }
    yield() { return new Promise(resolve => setTimeout(resolve, 0)); }
  }
  const scheduler = Object.create(Scheduler.prototype);

  const platformInterfaces = {CDATASection, StorageEvent, PageTransitionEvent, ClipboardEvent, TouchEvent, XMLSerializer,
    DOMPointReadOnly, DOMPoint, File, FileList, FileReader, VisualViewport, FontFace, FontFaceSet, PermissionStatus,
    Permissions, GeolocationPositionError, Geolocation, Scheduler};
  for (const constructor of Object.values(platformInterfaces)) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }

  // document.all: an HTMLAllCollection of the document's elements in tree
  // order. It is an [[IsHTMLDDA]] object (falsy, typeof "undefined", == null),
  // so legacy `if (document.all)` checks take the standards path while
  // `value === document.all` still tells it apart from undefined.
  const allCollections = new WeakMap();
  const allElements = collection => N.queryAll(allCollections.get(collection), '*');
  const allNamed = (collection, name) => {
    const found = allElements(collection).filter(handle => N.getAttribute(handle, 'id') === name
      || (N.getAttribute(handle, 'name') === name && /^(a|button|embed|form|frame|frameset|iframe|img|input|map|meta|object|select|textarea)$/.test(wrap(handle).localName)));
    if (found.length === 0) return null;
    return found.length === 1 ? wrap(found[0]) : found.map(wrap);
  };
  function HTMLAllCollection() { throw new TypeError('Illegal constructor'); }
  Object.defineProperties(HTMLAllCollection.prototype, {
    length: {get() { return allElements(this).length; }, configurable: true},
    item: {value(index) {
      if (index === undefined) return null;
      const number = Number(index);
      if (String(index) === String(number >>> 0)) return wrap(allElements(this)[number] ?? null);
      return allNamed(this, String(index));
    }, writable: true, configurable: true},
    namedItem: {value(name) { return allNamed(this, String(name)); }, writable: true, configurable: true},
    [Symbol.iterator]: {value() { return allElements(this).map(wrap)[Symbol.iterator](); }, writable: true, configurable: true},
    [Symbol.toStringTag]: {value: 'HTMLAllCollection', configurable: true},
  });
  const documentAll = new WeakMap();
  Object.defineProperty(Document.prototype, 'all', {
    get() {
      let collection = documentAll.get(this);
      if (collection === undefined) {
        collection = Object.setPrototypeOf(N.htmlDDA(), HTMLAllCollection.prototype);
        allCollections.set(collection, id(this));
        documentAll.set(this, collection);
      }
      return collection;
    },
    enumerable: true, configurable: true,
  });
  platformInterfaces.HTMLAllCollection = HTMLAllCollection;
  Object.assign(globalThis, platformInterfaces);
  Object.defineProperties(globalThis, {
    Audio: {value: Audio, writable: true, configurable: true},
    visualViewport: {get() { return visualViewport; }, enumerable: true, configurable: true},
    scheduler: {get() { return scheduler; }, enumerable: true, configurable: true},
  });
