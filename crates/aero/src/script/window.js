  // The Window interface of this realm's global, Navigator, Screen,
  // MediaQueryList, DOMParser and DOMImplementation, plus
  // the test hook that creates child realms. References:
  // https://html.spec.whatwg.org/#the-window-object, #the-navigator-object,
  // https://drafts.csswg.org/cssom-view/#the-mediaquerylist-interface,
  // https://html.spec.whatwg.org/#dom-parsing-and-serialization.
  class Window extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  Object.defineProperty(Window.prototype, Symbol.toStringTag, {value: 'Window', configurable: true});
  // The global is the Window: Window.prototype -> EventTarget.prototype.
  Object.setPrototypeOf(globalThis, Window.prototype);
  const topRealm = (() => { let record = realm; while (record.parent !== null) record = record.parent; return record; })();
  let windowName = '';
  const replaceable = (name, get) => {
    // [Replaceable]: assignment shadows the getter with a data property.
    Object.defineProperty(globalThis, name, {get, set(value) {
      Object.defineProperty(globalThis, name, {value, writable: true, enumerable: true, configurable: true});
    }, enumerable: true, configurable: true});
  };
  // Windows of other origins. Every realm of the agent shares one
  // compartment, so script reaches another realm's window only through
  // realm.viewWindow: the window itself when it is same origin, else a
  // cross-origin window object of this realm, one per window, that exposes
  // only the cross-origin properties (window, self, frames, location,
  // closed, length, top, parent, opener, postMessage, close, focus, blur and
  // the child windows by index and name) and throws a SecurityError for the
  // rest.
  // Its location only navigates (href setter, replace).
  // Reference: https://html.spec.whatwg.org/#cross-origin-objects.
  realm.origin = () => N.origin();
  const crossOriginWindows = new WeakMap();
  const securityError = key => new DOMException(
    `Blocked a frame with origin "${realm.origin()}" from accessing a cross-origin frame (${typeof key === 'symbol' ? key.toString() : key}).`,
    'SecurityError');
  const crossOriginKeys = ['then', Symbol.toStringTag, Symbol.hasInstance, Symbol.isConcatSpreadable];
  const crossOriginObject = (properties, setters, indexed = () => undefined, count = () => 0, named = () => undefined) => {
    const own = key => {
      if (Object.hasOwn(properties, key)) return {value: properties[key]()};
      const index = typeof key === 'string' && /^(?:0|[1-9][0-9]*)$/.test(key) ? Number(key) : -1;
      if (index >= 0 && index < count()) return {value: indexed(index)};
      // Child windows by their browsing context name.
      const child = typeof key === 'string' ? named(key) : undefined;
      if (child !== undefined) return {value: child};
      return undefined;
    };
    return new Proxy(Object.create(null), {
      get(_, key) {
        const found = own(key);
        if (found !== undefined) return found.value;
        if (crossOriginKeys.includes(key)) return undefined;
        throw securityError(key);
      },
      set(_, key, value) {
        if (Object.hasOwn(setters, key)) { setters[key](value); return true; }
        throw securityError(key);
      },
      has(_, key) {
        if (own(key) !== undefined || crossOriginKeys.includes(key)) return true;
        throw securityError(key);
      },
      getOwnPropertyDescriptor(_, key) {
        const found = own(key);
        if (found !== undefined) return {value: found.value, writable: false, enumerable: false, configurable: true};
        if (crossOriginKeys.includes(key)) return {value: undefined, writable: false, enumerable: false, configurable: true};
        throw securityError(key);
      },
      ownKeys() {
        const keys = [];
        for (let index = 0; index < count(); index++) keys.push(String(index));
        return [...keys, ...Object.keys(properties), ...crossOriginKeys];
      },
      defineProperty(_, key) { throw securityError(key); },
      deleteProperty(_, key) { throw securityError(key); },
      getPrototypeOf() { return null; },
      setPrototypeOf(_, proto) { return proto === null; },
      isExtensible() { return true; },
      preventExtensions() { return false; },
    });
  };
  const crossOriginLocation = record => {
    const go = (value, replace) => {
      const url = realm.resolveForNavigation(value);
      if (!record.discarded) record.navigateTo(url, replace);
    };
    const replace = function replace(url) { go(url, true); };
    return crossOriginObject({replace: () => replace}, {href: value => go(value, false)});
  };
  const crossOriginWindow = record => {
    let view = crossOriginWindows.get(record);
    if (view !== undefined) return view;
    const methods = {
      postMessage: function postMessage(...args) {
        if (record.discarded) return;
        return Reflect.apply(record.postMessage, record.global, args);
      },
      close: function close() {}, focus: function focus() {}, blur: function blur() {},
    };
    let location = null;
    const live = () => !record.discarded;
    view = crossOriginObject({
      window: () => view, self: () => view, frames: () => view,
      location: () => location ??= crossOriginLocation(record),
      closed: () => !live(),
      length: () => live() ? record.frameCount() : 0,
      top: () => live() ? realm.viewWindow(record.top) : null,
      parent: () => live() ? realm.viewWindow(record.parent ?? record) : null,
      opener: () => null,
      postMessage: () => methods.postMessage, close: () => methods.close,
      focus: () => methods.focus, blur: () => methods.blur,
    }, {location: value => { (location ??= crossOriginLocation(record)).href = value; }},
    index => live() ? realm.viewWindow(record.childRecord(index)) : undefined,
    () => live() ? record.frameCount() : 0,
    name => {
      const child = live() ? record.childRecordNamed?.(name) : null;
      return child === null || child === undefined ? undefined : realm.viewWindow(child);
    });
    crossOriginWindows.set(record, view);
    return view;
  };
  // Whether this realm's script may use realm `record`'s objects directly.
  realm.sameOrigin = record => record === realm || (!record.discarded && record.origin() === realm.origin());
  realm.viewWindow = record => {
    if (record === null || record === undefined) return null;
    return realm.sameOrigin(record) ? record.global : crossOriginWindow(record);
  };
  replaceable('self', () => globalThis);
  replaceable('frames', () => globalThis);
  replaceable('parent', () => realm.parent === null ? globalThis : realm.viewWindow(realm.parent));
  realm.top = topRealm;
  // [LegacyUnforgeable] on windows; worker scopes have no top.
  Object.defineProperty(globalThis, 'top', {get() { return realm.viewWindow(topRealm); }, enumerable: true, configurable: N.isWorker()});
  // The iframe element whose browsing context shows this realm's document
  // (null when that document is cross-origin).
  replaceable('frameElement', () => realm.parent !== null && !realm.sameOrigin(realm.parent) ? null : wrap(N.frameElement()));
  replaceable('opener', () => null);
  replaceable('devicePixelRatio', () => 1);
  for (const name of ['screenX', 'screenY', 'screenLeft', 'screenTop']) replaceable(name, () => 0);
  replaceable('outerWidth', () => globalThis.innerWidth);
  replaceable('outerHeight', () => globalThis.innerHeight);
  // A window whose browsing context was discarded (removed iframe, replaced
  // document) reports itself closed.
  Object.defineProperty(globalThis, 'closed', {get() { return realm.discarded === true; }, enumerable: true, configurable: true});
  Object.defineProperty(globalThis, 'name', {get() { return windowName; }, set(value) {
    windowName = String(value);
    // The embedding window's named access follows this name (iframe.js).
    if (!realm.discarded) realm.parent?.syncFrameNames?.();
  }, enumerable: true, configurable: true});
  // Scrolling moves the renderer's viewport (`scrollViewport` clamps it to
  // the scroll range; only the top-level viewport scrolls so far) and fires
  // one `scroll` event at the document per task that scrolled it. Smooth
  // scrolling is instant.
  const USER_INTERACTION_SOURCE = 2;
  let scrollQueued = false;
  const scrollViewportTo = top => {
    const before = globalThis.scrollY;
    if (call('scrollViewport', 0, Number.isFinite(top) ? top : 0) === before || scrollQueued) return;
    scrollQueued = true;
    postTask(USER_INTERACTION_SOURCE, () => {
      scrollQueued = false;
      dispatchEventInternal(document, new Event('scroll', {bubbles: true}), true);
    });
  };
  // The vertical offset a scroll(), scrollTo() or scrollBy() call asks for
  // (null: unchanged).
  const scrollArguments = (args, relative) => {
    let top = null;
    if (args.length === 1 && args[0] !== null && typeof args[0] === 'object') {
      const {left, top: y, behavior} = args[0];
      if (behavior !== undefined && !['auto', 'instant', 'smooth'].includes(String(behavior))) throw new TypeError('invalid scroll behavior');
      Number(left);
      if (y !== undefined) top = Number(y);
    } else if (args.length >= 2) { Number(args[0]); top = Number(args[1]); }
    if (top === null) return null;
    if (!Number.isFinite(top)) top = 0;
    return relative ? globalThis.scrollY + top : top;
  };
  for (const [name, relative] of [['scroll', false], ['scrollTo', false], ['scrollBy', true]]) {
    Object.defineProperty(globalThis, name, {value: {[name](...args) {
      const top = scrollArguments(args, relative);
      if (top !== null) scrollViewportTo(top);
    }}[name], writable: true, enumerable: true, configurable: true});
  }

  class Screen {
    constructor() { throw new TypeError('Illegal constructor'); }
    get width() { return topRealm.global.innerWidth; }
    get height() { return topRealm.global.innerHeight; }
    get availWidth() { return topRealm.global.innerWidth; }
    get availHeight() { return topRealm.global.innerHeight; }
    get availLeft() { return 0; }
    get availTop() { return 0; }
    get colorDepth() { return 24; }
    get pixelDepth() { return 24; }
  }
  const screen = Object.create(Screen.prototype);
  replaceable('screen', () => screen);

  // matchMedia evaluates with the realm's viewport (prefers-* features take
  // their defaults: light, no-preference). Lists are live: `matches`
  // re-evaluates, and lists whose result a resize changed get a `change`
  // event (CSSOM View §4.2).
  const mediaStates = K.table('mediaQueries');
  const mediaState = list => {
    const state = mediaStates.get(list);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class MediaQueryList extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    get media() { return mediaState(this).media; }
    get matches() { return N.matchMedia(mediaState(this).media); }
    addListener(callback) { mediaState(this); if (callback !== null) this.addEventListener('change', callback); }
    removeListener(callback) { mediaState(this); if (callback !== null) this.removeEventListener('change', callback); }
    get onchange() { return mediaState(this).handler; }
    set onchange(value) {
      const state = mediaState(this);
      if (state.handler) this.removeEventListener('change', state.handler);
      state.handler = typeof value === 'function' ? value : null;
      if (state.handler) this.addEventListener('change', state.handler);
    }
  }
  Object.defineProperty(MediaQueryList.prototype, Symbol.toStringTag, {value: 'MediaQueryList', configurable: true});
  Object.defineProperty(globalThis, 'matchMedia', {value: function matchMedia(query) {
    if (!arguments.length) throw new TypeError('matchMedia requires a query');
    const list = Object.create(MediaQueryList.prototype);
    registerTarget(list);
    const media = String(query).trim().replace(/\s+/g, ' ').toLowerCase();
    mediaStates.set(list, {media, handler: null, matches: N.matchMedia(media)});
    mediaLists.add(new WeakRef(list));
    if (mediaLists.size >= mediaPruneAt) {
      for (const ref of mediaLists) if (!ref.deref()) mediaLists.delete(ref);
      mediaPruneAt = Math.max(1024, mediaLists.size * 2);
    }
    return list;
  }, writable: true, enumerable: true, configurable: true});
  // Lists still alive, to tell of changes.
  const mediaLists = new Set();
  let mediaPruneAt = 1024;
  const mediaEventStates = K.table('mediaQueryListEvents');
  class MediaQueryListEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      mediaEventStates.set(this, {media: String(init.media ?? ''), matches: Boolean(init.matches)});
    }
    get media() { return mediaEventStates.get(this)?.media ?? ''; }
    get matches() { return mediaEventStates.get(this)?.matches ?? false; }
  }
  Object.defineProperty(globalThis, 'MediaQueryListEvent', {value: MediaQueryListEvent, writable: true, configurable: true});
  // The resize steps: the host calls this when the viewport changed size.
  Object.defineProperty(globalThis, Symbol.for('aero.resize'), {value: () => {
    globalThis.dispatchEvent(new Event('resize'));
    for (const ref of [...mediaLists]) {
      const list = ref.deref();
      if (!list) { mediaLists.delete(ref); continue; }
      const state = mediaStates.get(list);
      const matches = N.matchMedia(state.media);
      if (matches === state.matches) continue;
      state.matches = matches;
      list.dispatchEvent(new MediaQueryListEvent('change', {media: state.media, matches}));
    }
  }});

  class Clipboard extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    // There is no system clipboard: writes are accepted and dropped.
    writeText(data) { if (!arguments.length) return Promise.reject(new TypeError('writeText requires data')); String(data); return Promise.resolve(); }
    readText() { return Promise.resolve(''); }
  }
  const clipboard = Object.create(Clipboard.prototype);
  registerTarget(clipboard);
  const hardwareConcurrency = N.hardwareConcurrency();
  class Navigator {
    constructor() { throw new TypeError('Illegal constructor'); }
    get userAgent() { return AERO_USER_AGENT; }
    get appCodeName() { return 'Mozilla'; }
    get appName() { return 'Netscape'; }
    get appVersion() { return this.userAgent.slice('Mozilla/'.length); }
    get product() { return 'Gecko'; }
    get productSub() { return '20030107'; }
    get platform() { return 'Linux x86_64'; }
    // The user agent string claims Chrome; sites check the two together.
    get vendor() { return 'Google Inc.'; }
    get vendorSub() { return ''; }
    get language() { return 'en-US'; }
    get languages() { return languages; }
    get onLine() { return true; }
    get cookieEnabled() { return true; }
    get webdriver() { return false; }
    get hardwareConcurrency() { return hardwareConcurrency; }
    get maxTouchPoints() { return 0; }
    get clipboard() { return clipboard; }
    javaEnabled() { return false; }
  }
  const languages = Object.freeze(['en-US', 'en']);
  for (const constructor of [Screen, Clipboard, Navigator]) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  const navigator = Object.create(Navigator.prototype);
  replaceable('navigator', () => navigator);

  // Documents made by script are further Document nodes of this realm's
  // arena; their nodes can move into any document.
  class DOMParser {
    parseFromString(string, type) {
      if (arguments.length < 2) throw new TypeError('parseFromString requires a string and a type');
      string = String(string); type = String(type);
      if (type === 'text/html') {
        // The document's URL is that of the document that made it (navigation.js).
        const parsed = wrap(N.parseDocument(id(document), string));
        K.table('documentURLs').set(parsed, N.documentUrl());
        return parsed;
      }
      if (['text/xml', 'application/xml', 'application/xhtml+xml', 'image/svg+xml'].includes(type))
        throw new DOMException('XML documents are not supported', 'NotSupportedError');
      throw new TypeError(`'${type}' is not a supported type`);
    }
  }
  const implementations = K.table('implementations');
  class DOMImplementation {
    constructor() { throw new TypeError('Illegal constructor'); }
    createHTMLDocument(title = undefined) {
      const owner = implementations.get(this);
      if (owner === undefined) throw new TypeError('Illegal invocation');
      return wrap(N.createDocument(id(owner), title === undefined ? null : String(title)));
    }
    hasFeature() { return true; }
  }
  Object.defineProperty(Document.prototype, 'implementation', {get() {
    documentThis(this);
    let implementation = implementations.get(this);
    if (implementation === undefined) {
      implementation = Object.create(DOMImplementation.prototype);
      implementations.set(this, implementation);
      implementations.set(implementation, this);
    }
    return implementation;
  }, configurable: true});
  for (const constructor of [DOMParser, DOMImplementation]) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {Window, Screen, MediaQueryList, Clipboard, Navigator, DOMParser, DOMImplementation});

  // Test hook (ScriptLimits::test_hooks): creates a child realm of this one
  // with an empty, already loaded document (about:blank unless a URL is
  // given) and returns its Window. Pages get browsing contexts from iframes.
  // gc() runs a full collection.
  if (AERO_TEST_HOOKS) Object.defineProperty(globalThis, Symbol.for('aero.agent'), {value: Object.freeze({
    createRealm(url = undefined) {
      const child = N.createRealm(url === undefined ? null : String(url));
      const lifecycle = child[Symbol.for('aero.lifecycle')];
      lifecycle.parsed();
      lifecycle.loaded();
      return child;
    },
    gc() { N.gc(); },
    // Panics inside a native (checks that the session ends cleanly).
    panic() { N.testPanic(); },
  })});
