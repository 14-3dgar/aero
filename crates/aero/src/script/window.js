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
  replaceable('self', () => globalThis);
  replaceable('frames', () => globalThis);
  replaceable('parent', () => realm.parent === null ? globalThis : realm.parent.global);
  // [LegacyUnforgeable] on windows; worker scopes have no top.
  Object.defineProperty(globalThis, 'top', {get() { return topRealm.global; }, enumerable: true, configurable: N.isWorker()});
  // The iframe element whose browsing context shows this realm's document.
  replaceable('frameElement', () => wrap(N.frameElement()));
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
  // re-evaluates; change events are not dispatched yet.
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
    mediaStates.set(list, {media, handler: null});
    return list;
  }, writable: true, enumerable: true, configurable: true});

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
