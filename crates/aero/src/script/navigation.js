  // Location, History, same-document navigation, the Document's URL and
  // metadata attributes, and HTMLAnchorElement. Only same-document
  // navigations exist: a fragment change (location.hash, an anchor with a
  // fragment href, back/forward between such entries) and history.pushState /
  // replaceState. Other navigations are reported and ignored until browsing
  // contexts can load documents (step 7).
  // References: https://html.spec.whatwg.org/#the-location-interface,
  // #the-history-interface, #navigate-fragid, #traverse-the-history-by-a-delta,
  // #the-a-element, #api-for-a-and-area-elements, https://dom.spec.whatwg.org/#interface-document.
  const DOM_MANIPULATION_SOURCE = 1, HISTORY_TRAVERSAL_SOURCE = 4;
  const documentURL = () => N.documentUrl();
  const baseURL = () => N.baseUrl() ?? N.documentUrl();
  // Documents made by script: DOMParser ones carry the URL of the document
  // that made them (window.js); createHTMLDocument ones are about:blank.
  const scriptDocumentURLs = K.table('documentURLs');
  const urlOfDocument = object => object === document ? documentURL() : scriptDocumentURLs.get(object) ?? 'about:blank';
  // The base URL of a node's own document (its <base>, else its URL).
  const nodeBaseURL = handle => {
    const owner = N.ownerDocument(handle);
    const url = owner === null ? scriptDocumentURLs.get(wrap(handle)) : scriptDocumentURLs.get(wrap(owner));
    return N.nodeBaseUrl(handle, url ?? null) ?? N.documentUrl();
  };
  const withoutFragment = url => { const index = url.indexOf('#'); return index < 0 ? url : url.slice(0, index); };
  // The fragment including '#', or null: '#' only occurs as the fragment
  // delimiter in a serialized URL.
  const fragmentOf = url => { const index = url.indexOf('#'); return index < 0 ? null : url.slice(index); };

  class HashChangeEvent extends Event {
    #oldURL; #newURL;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('HashChangeEvent requires a type');
      super(type, eventInitDict);
      const init = eventInitDict ?? {};
      this.#oldURL = init.oldURL === undefined ? '' : usv(init.oldURL);
      this.#newURL = init.newURL === undefined ? '' : usv(init.newURL);
    }
    get oldURL() { return this.#oldURL; }
    get newURL() { return this.#newURL; }
  }
  class PopStateEvent extends Event {
    #state; #hasUAVisualTransition;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('PopStateEvent requires a type');
      super(type, eventInitDict);
      const init = eventInitDict ?? {};
      this.#state = init.state === undefined ? null : init.state;
      this.#hasUAVisualTransition = !!init.hasUAVisualTransition;
    }
    get state() { return this.#state; }
    get hasUAVisualTransition() { return this.#hasUAVisualTransition; }
  }

  // The session history of this realm's document: same-document entries
  // with their serialized state (a structured clone that script never sees)
  // and the state deserialized from it when the entry became current.
  const session = {entries: [{url: null, serialized: null, state: null}], index: 0, scrollRestoration: 'auto'};
  const currentEntry = () => session.entries[session.index];
  // Fires popstate now and queues hashchange when the fragment changed
  // ("update document for history step application", documentIsNew false).
  const applyEntry = oldURL => {
    const entry = currentEntry();
    N.setDocumentUrl(entry.url);
    entry.state = entry.serialized === null ? null : cloneMessage(entry.serialized);
    dispatchEventInternal(globalThis, new PopStateEvent('popstate', {state: entry.state}), true);
    if (fragmentOf(oldURL) !== fragmentOf(entry.url)) {
      const newURL = entry.url;
      postTask(DOM_MANIPULATION_SOURCE, () => {
        dispatchEventInternal(globalThis, new HashChangeEvent('hashchange', {oldURL, newURL}), true);
      });
    }
  };
  const addEntry = (url, serialized, replace) => {
    // The first entry learns its URL here: a legacy open may establish the
    // document URL after the bootstrap.
    currentEntry().url = documentURL();
    const entry = {url, serialized, state: serialized === null ? null : cloneMessage(serialized)};
    if (replace) session.entries[session.index] = entry;
    else {
      session.entries.splice(session.index + 1);
      session.entries.push(entry);
      session.index = session.entries.length - 1;
    }
  };
  // "Navigate": a URL that differs from the document's only in a non-null
  // fragment is a fragment navigation; the same URL replaces the entry.
  // The fragment's indicated part: the element with that id, else the first
  // <a> with that name; an empty fragment and "top" mean the top of the
  // document. Scrolls it to the top of the viewport.
  const scrollToFragment = fragment => {
    let name = fragment.slice(1);
    try { name = decodeURIComponent(name); } catch (_) { /* the raw fragment */ }
    const owner = id(document);
    const target = name === '' ? null : N.getElementById(owner, name)
      ?? N.queryAll(owner, 'a[name]').find(anchor => N.getAttribute(anchor, 'name') === name) ?? null;
    if (target === null) {
      if (name === '' || name.toLowerCase() === 'top') scrollViewportTo(0);
      return;
    }
    scrollIntoView(target);
  };
  // A javascript: URL runs its percent-decoded source in a task.
  const runJavascriptURL = url => {
    let source = url.slice('javascript:'.length);
    try { source = decodeURIComponent(source); } catch (_) { /* the raw source */ }
    postTask(DOM_MANIPULATION_SOURCE, () => { (0, eval)(source); });
  };
  // "Navigate": a URL that differs from the document's only in a non-null
  // fragment is a fragment navigation; the same URL replaces the entry.
  // Other navigations of the top-level document go to the host, which loads
  // the new document.
  const navigate = (url, replace) => {
    const current = documentURL();
    if (fragmentOf(url) !== null && withoutFragment(url) === withoutFragment(current)) {
      addEntry(url, null, replace || url === current);
      applyEntry(current);
      scrollToFragment(fragmentOf(url));
      return;
    }
    if (url.slice(0, 11).toLowerCase() === 'javascript:') { runJavascriptURL(url); return; }
    call('requestNavigation', 0, url);
  };
  realm.navigate = navigate;
  // A cross-origin window's location setters navigate with a URL their
  // caller resolved (window.js).
  realm.navigateTo = url => navigate(String(url), false);
  realm.resolveForNavigation = value => resolveForNavigation(value);

  const locations = K.table('locations');
  const locationThis = object => { if (!locations.has(object)) throw new TypeError('Illegal invocation'); };
  const locationRecord = object => { locationThis(object); return N.urlParse(documentURL(), null); };
  // Location setters edit a copy of the document URL, then navigate to it.
  const locationSet = (object, field, value) => {
    const record = locationRecord(object);
    if (record === null) return;
    const next = N.urlSet(record[HREF], field, value);
    if (next !== null) navigate(next[HREF], false);
  };
  const resolveForNavigation = value => {
    const record = N.urlParse(usv(value), baseURL());
    if (record === null) throw new DOMException(`'${value}' is not a valid URL`, 'SyntaxError');
    return record[HREF];
  };
  class Location {
    constructor() { throw new TypeError('Illegal constructor'); }
    get href() { locationThis(this); return documentURL(); }
    set href(value) {
      locationThis(this);
      navigate(resolveForNavigation(value), false);
    }
    get origin() { return locationRecord(this)?.[ORIGIN] ?? 'null'; }
    get protocol() { return locationRecord(this)?.[PROTOCOL] ?? ':'; }
    set protocol(value) {
      const record = locationRecord(this);
      value = usv(value);
      if (record === null) return;
      // Parsing `${value}:` from the scheme start state fails unless the
      // part before the first ':' is a scheme (tabs and newlines removed).
      const scheme = value.replace(/[\t\n\r]/g, '').split(':')[0];
      if (!/^[A-Za-z][A-Za-z0-9+.-]*$/.test(scheme)) throw new DOMException(`'${value}' is not a valid scheme`, 'SyntaxError');
      const next = N.urlSet(record[HREF], 'protocol', scheme);
      if (next[PROTOCOL] === 'http:' || next[PROTOCOL] === 'https:') navigate(next[HREF], false);
    }
    get host() { return locationRecord(this)?.[HOST] ?? ''; }
    set host(value) { locationSet(this, 'host', usv(value)); }
    get hostname() { return locationRecord(this)?.[HOSTNAME] ?? ''; }
    set hostname(value) { locationSet(this, 'hostname', usv(value)); }
    get port() { return locationRecord(this)?.[PORT] ?? ''; }
    set port(value) { locationSet(this, 'port', usv(value)); }
    get pathname() { return locationRecord(this)?.[PATHNAME] ?? ''; }
    set pathname(value) { locationSet(this, 'pathname', usv(value)); }
    get search() { return locationRecord(this)?.[SEARCH] ?? ''; }
    set search(value) { locationSet(this, 'search', usv(value)); }
    get hash() { return locationRecord(this)?.[HASH] ?? ''; }
    set hash(value) {
      const record = locationRecord(this);
      if (record === null) return;
      // Unlike URL#hash, an empty value leaves an empty fragment ('#').
      let input = usv(value);
      if (input.startsWith('#')) input = input.slice(1);
      const next = N.urlSet(record[HREF], 'hash', `#${input}`);
      if (next[HREF] !== record[HREF]) navigate(next[HREF], false);
    }
    assign(url) { locationThis(this); if (!arguments.length) throw new TypeError('assign requires a url'); navigate(resolveForNavigation(url), false); }
    replace(url) { locationThis(this); if (!arguments.length) throw new TypeError('replace requires a url'); navigate(resolveForNavigation(url), true); }
    // Reloading is a navigation to the document's own URL (the host's for
    // the top-level document, the frame's for a child).
    reload() {
      locationThis(this);
      call('requestNavigation', 0, documentURL());
    }
    get ancestorOrigins() { locationThis(this); return emptyOrigins; }
    toString() { locationThis(this); return documentURL(); }
  }
  const emptyOrigins = Object.freeze([]);
  const location = Object.create(Location.prototype);
  locations.set(location, realm);

  const histories = K.table('histories');
  const historyThis = object => { if (!histories.has(object)) throw new TypeError('Illegal invocation'); };
  // "Can have its URL rewritten": http(s) may change the path, query and
  // fragment; file: the query and fragment; other schemes only the fragment.
  const canRewrite = (document, target) => {
    for (const field of [PROTOCOL, USERNAME, PASSWORD, HOST]) if (document[field] !== target[field]) return false;
    if (target[PROTOCOL] === 'http:' || target[PROTOCOL] === 'https:') return true;
    if (document[PATHNAME] !== target[PATHNAME]) return false;
    return target[PROTOCOL] === 'file:' || document[SEARCH] === target[SEARCH];
  };
  const updateHistory = (object, args, replace) => {
    historyThis(object);
    if (args.length < 2) throw new TypeError(`${replace ? 'replaceState' : 'pushState'} requires data and a title`);
    const state = cloneMessage(args[0]), url = args[2];
    let newURL = documentURL();
    if (url !== undefined && url !== null) {
      const record = N.urlParse(usv(url), baseURL()), current = N.urlParse(newURL, null);
      if (record === null || current === null || !canRewrite(current, record))
        throw new DOMException(`A history state with URL '${url}' cannot be created in a document with URL '${newURL}'`, 'SecurityError');
      newURL = record[HREF];
    }
    addEntry(newURL, state, replace);
    N.setDocumentUrl(newURL);
  };
  const traverse = delta => {
    if (delta === 0) { location.reload(); return; }
    // Traversal is a task; its target is computed when it runs.
    postTask(HISTORY_TRAVERSAL_SOURCE, () => {
      const target = session.index + delta;
      if (target < 0 || target >= session.entries.length) return;
      const oldURL = documentURL();
      currentEntry().url = oldURL;
      session.index = target;
      applyEntry(oldURL);
    });
  };
  class History {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { historyThis(this); return session.entries.length; }
    get scrollRestoration() { historyThis(this); return session.scrollRestoration; }
    set scrollRestoration(value) {
      historyThis(this);
      value = String(value);
      if (value === 'auto' || value === 'manual') session.scrollRestoration = value;
    }
    get state() { historyThis(this); return currentEntry().state; }
    go(delta = 0) { historyThis(this); traverse(Number(delta) | 0); }
    back() { historyThis(this); traverse(-1); }
    forward() { historyThis(this); traverse(1); }
    pushState(data, unused, url = undefined) { updateHistory(this, arguments, false); }
    replaceState(data, unused, url = undefined) { updateHistory(this, arguments, true); }
  }
  const history = Object.create(History.prototype);
  histories.set(history, realm);

  // A History or Location method taken from another realm (pages borrow
  // pristine ones from an about:blank iframe) acts on its `this`'s document,
  // not on its own realm's: calls on another realm's object go to that
  // realm's implementation.
  const forwardToOwner = (Class, table, key) => {
    const originals = {};
    for (const [name, descriptor] of Object.entries(Object.getOwnPropertyDescriptors(Class.prototype))) {
      if (name === 'constructor') continue;
      originals[name] = descriptor;
      const forwarded = {};
      for (const kind of ['value', 'get', 'set']) {
        const own = descriptor[kind];
        if (typeof own !== 'function') continue;
        const method = {[name](...args) {
          const owner = table.get(this);
          if (owner !== undefined && owner !== realm && owner[key] !== undefined)
            return Reflect.apply(owner[key][name][kind], this, args);
          return Reflect.apply(own, this, args);
        }}[name];
        Object.defineProperty(method, 'length', {value: own.length});
        if (kind !== 'value') Object.defineProperty(method, 'name', {value: `${kind} ${name}`});
        forwarded[kind] = method;
      }
      Object.defineProperty(Class.prototype, name, {...descriptor, ...forwarded});
    }
    realm[key] = originals;
  };
  forwardToOwner(History, histories, 'historyMembers');
  forwardToOwner(Location, locations, 'locationMembers');

  // Following a hyperlink: the anchor's realm navigates its own document.
  // An <a> navigates even when disconnected, but not from a document made by
  // script (not fully active). `_blank`, a target naming no frame, or a
  // click with Ctrl/Meta/Shift (`event`) or the middle button
  // (`background`) opens a new tab instead; Ctrl/Meta and the middle
  // button leave it in the background, as in Chrome.
  realm.followHyperlink = (element, event = null, background = false) => {
    const handle = id(element);
    if (N.ownerDocument(handle) !== id(document)) return;
    const href = N.getAttribute(handle, 'href');
    if (href === null) return;
    const record = N.urlParse(href, nodeBaseURL(handle));
    if (record === null) return;
    const url = record[HREF];
    if (N.hasAttribute(handle, 'download')) {
      const filename = N.getAttribute(handle, 'download') ?? '';
      call('downloadUrl', 0, url, filename);
      return;
    }
    const target = (N.getAttribute(handle, 'target') ?? '').toLowerCase();
    const control = event !== null && (event.ctrlKey || event.metaKey);
    const tab = background || control || (event !== null && event.shiftKey);
    const isScript = url.slice(0, 11).toLowerCase() === 'javascript:';
    if (tab && !isScript) { call('openWindow', 0, url, background || (control && !event.shiftKey)); return; }
    if (target === '' || target === '_self' || ((target === '_parent' || target === '_top') && realm.parent === null)) {
      navigate(url, false);
      return;
    }
    if (target === '_top' || target === '_parent') {
      const record = target === '_top' ? realm.top : realm.parent;
      realm.viewWindow(record).location.href = url;
      return;
    }
    const frame = target === '_blank' ? null : realm.top.childRecordNamed?.(target) ?? realm.childRecordNamed?.(target) ?? null;
    if (frame !== null) { realm.viewWindow(frame).location.href = url; return; }
    if (!isScript) call('openWindow', 0, url, false);
  };
  // window.open: a new tab (with the user's activation, else blocked) for
  // the URL resolved against the entry document; `_self`, `_top` and
  // `_parent` navigate those windows. There is no opener relationship:
  // it returns null as for a blocked or `noopener` popup.
  globalThis.open = function open(url = '', target = '_blank', features = '') {
    url = usv(url);
    target = String(target);
    const lowered = target.toLowerCase();
    const resolved = url === '' ? 'about:blank' : N.urlParse(url, baseURL())?.[HREF];
    if (resolved === undefined) throw new DOMException(`Failed to execute 'open' on 'Window': Unable to open a window with invalid URL '${url}'.`, 'SyntaxError');
    if (lowered === '_self' || ((lowered === '_top' || lowered === '_parent') && realm.parent === null)) {
      if (url !== '') navigate(resolved, false);
      return globalThis;
    }
    if (lowered === '_top' || lowered === '_parent') {
      const record = lowered === '_top' ? realm.top : realm.parent;
      if (url !== '') realm.viewWindow(record).location.href = resolved;
      return realm.viewWindow(record);
    }
    const frame = lowered === '_blank' || lowered === '' ? null : realm.top.childRecordNamed?.(target) ?? null;
    if (frame !== null) {
      if (url !== '') realm.viewWindow(frame).location.href = resolved;
      return realm.viewWindow(frame);
    }
    if (resolved === 'about:blank' || resolved.slice(0, 11).toLowerCase() === 'javascript:') return null;
    call('openWindow', 0, resolved, false);
    return null;
  };
  // HTMLHyperlinkElementUtils over the href attribute, resolved against the
  // document base URL.
  const anchorRecord = element => {
    const handle = id(element), href = N.getAttribute(handle, 'href');
    return href === null ? null : N.urlParse(href, nodeBaseURL(handle));
  };
  const anchorSet = (element, field, value) => {
    const record = anchorRecord(element);
    value = usv(value);
    if (record === null) return;
    const next = N.urlSet(record[HREF], field, value);
    if (next !== null) setAttribute(id(element), 'href', next[HREF]);
  };
  const reflect = (prototype, names) => {
    for (const [property, attribute] of Object.entries(names)) {
      Object.defineProperty(prototype, property, {
        get() { return N.getAttribute(id(this), attribute) ?? ''; },
        set(value) { setAttribute(id(this), attribute, String(value)); },
        enumerable: true, configurable: true,
      });
    }
  };
  class HTMLAnchorElement extends HTMLElement {
    get href() {
      const handle = id(this), href = N.getAttribute(handle, 'href');
      if (href === null) return '';
      return N.urlParse(href, nodeBaseURL(handle))?.[HREF] ?? href;
    }
    set href(value) { setAttribute(id(this), 'href', usv(value)); }
    get origin() { return anchorRecord(this)?.[ORIGIN] ?? ''; }
    get protocol() { return anchorRecord(this)?.[PROTOCOL] ?? ':'; }
    set protocol(value) { anchorSet(this, 'protocol', value); }
    get username() { return anchorRecord(this)?.[USERNAME] ?? ''; }
    set username(value) { anchorSet(this, 'username', value); }
    get password() { return anchorRecord(this)?.[PASSWORD] ?? ''; }
    set password(value) { anchorSet(this, 'password', value); }
    get host() { return anchorRecord(this)?.[HOST] ?? ''; }
    set host(value) { anchorSet(this, 'host', value); }
    get hostname() { return anchorRecord(this)?.[HOSTNAME] ?? ''; }
    set hostname(value) { anchorSet(this, 'hostname', value); }
    get port() { return anchorRecord(this)?.[PORT] ?? ''; }
    set port(value) { anchorSet(this, 'port', value); }
    get pathname() { return anchorRecord(this)?.[PATHNAME] ?? ''; }
    set pathname(value) { anchorSet(this, 'pathname', value); }
    get search() { return anchorRecord(this)?.[SEARCH] ?? ''; }
    set search(value) { anchorSet(this, 'search', value); }
    get hash() { return anchorRecord(this)?.[HASH] ?? ''; }
    set hash(value) { anchorSet(this, 'hash', value); }
    get text() { return this.textContent; }
    set text(value) { this.textContent = value; }
    toString() { return this.href; }
  }
  reflect(HTMLAnchorElement.prototype, {target: 'target', download: 'download', ping: 'ping', rel: 'rel',
    hreflang: 'hreflang', type: 'type', referrerPolicy: 'referrerpolicy'});

  // Cookies of the document, per origin and shared by the agent's realms.
  // A web document's jar starts with the browser's cookies for it
  // (`documentCookies`, HttpOnly ones left out) and sends every assignment
  // to the browser's jar (`cookieStore`), which applies Path, Domain, Secure
  // and SameSite for requests; this mirror ignores them.
  const storageKey = kind => {
    const origin = N.origin();
    if (origin !== 'null') return `${kind}:${origin}`;
    // Opaque origins: file: documents share one store; others are per realm.
    return documentURL().startsWith('file:') ? `${kind}:file://` : `${kind}:null#${realm.index}`;
  };
  const cookieJar = () => {
    const key = storageKey('cookie');
    let jar = K.stores.get(key);
    if (jar === undefined) {
      K.stores.set(key, jar = new Map());
      const seeded = N.documentCookies();
      if (seeded !== '') for (const pair of seeded.split('; ')) {
        const equals = pair.indexOf('=');
        if (equals < 0) jar.set('', {value: pair, expires: Infinity});
        else jar.set(pair.slice(0, equals), {value: pair.slice(equals + 1), expires: Infinity});
      }
    }
    return jar;
  };
  const MAX_COOKIES = 180, MAX_COOKIE_BYTES = 4096;
  const readCookies = () => {
    const jar = cookieJar(), now = Date.now(), parts = [];
    for (const [name, cookie] of jar) {
      if (cookie.expires <= now) { jar.delete(name); continue; }
      parts.push(name === '' ? cookie.value : `${name}=${cookie.value}`);
    }
    return parts.join('; ');
  };
  const writeCookie = text => {
    if (text.length > MAX_COOKIE_BYTES) return;
    const [pair, ...attributes] = text.split(';');
    const equals = pair.indexOf('=');
    const name = equals < 0 ? '' : pair.slice(0, equals).trim();
    const value = (equals < 0 ? pair : pair.slice(equals + 1)).trim();
    if (name === '' && value === '') return;
    let expires = Infinity;
    for (const attribute of attributes) {
      const split = attribute.indexOf('=');
      const key = (split < 0 ? attribute : attribute.slice(0, split)).trim().toLowerCase();
      const argument = split < 0 ? '' : attribute.slice(split + 1).trim();
      // Script cannot set HttpOnly cookies.
      if (key === 'httponly') return;
      if (key === 'max-age' && /^-?\d+$/.test(argument)) expires = Number(argument) <= 0 ? -Infinity : Date.now() + Number(argument) * 1000;
      else if (key === 'expires' && expires === Infinity) {
        const time = Date.parse(argument);
        if (!Number.isNaN(time)) expires = time;
      }
    }
    const jar = cookieJar();
    N.cookieStore(text);
    if (expires <= Date.now()) { jar.delete(name); return; }
    // An overwritten cookie keeps its place (its creation time).
    if (!jar.has(name) && jar.size >= MAX_COOKIES) jar.delete(jar.keys().next().value);
    jar.set(name, {value, expires});
  };

  // Document attributes. Documents made by script (DOMParser,
  // createHTMLDocument) have no browsing context: no location, cookies or focus.
  // The first HTML title element (an SVG icon's <title> does not count).
  const titleElement = handle => N.queryAll(handle, 'title').find(title => wrap(title).namespaceURI === HTML_NAMESPACE) ?? null;
  const collapse = text => text.replace(/[\t\n\f\r ]+/g, ' ').replace(/^ | $/g, '');
  const documentDescriptors = {
    location: {get() { documentThis(this); return this === document ? location : null; },
      set(value) { documentThis(this); if (this === document) location.href = value; }},
    URL: {get() { documentThis(this); return urlOfDocument(this); }},
    documentURI: {get() { documentThis(this); return urlOfDocument(this); }},
    title: {
      get() {
        documentThis(this);
        const title = titleElement(id(this));
        return title === null ? '' : collapse(N.text(title));
      },
      set(value) {
        documentThis(this);
        const handle = id(this);
        value = String(value);
        let title = titleElement(handle);
        if (title === null) {
          const head = N.head(handle);
          if (head === null) return;
          title = N.createElement(handle, 'title');
          mutated(N.insert(head, title, null));
        }
        mutated(N.setText(title, value));
      },
    },
    activeElement: {get() {
      documentThis(this);
      // The focused element (focus()/blur(), elements.js) retargeted out of
      // shadow trees, else the body, else the document element.
      const handle = id(this);
      let focused = this === document ? wrap(N.focused(handle)) : null;
      while (focused !== null && focused.getRootNode() !== this) focused = focused.getRootNode().host ?? null;
      return focused ?? wrap(N.body(handle) ?? N.documentElement(handle));
    }},
    hasFocus: {value: function hasFocus() { documentThis(this); return this === document; }, writable: true},
    visibilityState: {get() { documentThis(this); return realm.hidden ? 'hidden' : 'visible'; }},
    hidden: {get() { documentThis(this); return Boolean(realm.hidden); }},
    referrer: {get() { documentThis(this); return ''; }},
    // The host of the document's origin ('' without a browsing context or
    // for an opaque origin). Setting it (to relax the same-origin policy
    // between subdomains) is accepted for the current host or a parent
    // domain of it and has no effect: documents of one agent already share
    // script access.
    domain: {
      get() {
        documentThis(this);
        if (this !== document || N.origin() === 'null') return '';
        return N.urlParse(documentURL(), null)?.[6] ?? '';
      },
      set(value) {
        documentThis(this);
        const host = this === document ? (N.urlParse(documentURL(), null)?.[6] ?? '') : '';
        value = String(value).toLowerCase();
        const suffix = value.includes('.') && host.endsWith('.' + value);
        if (host === '' || (host !== value && !suffix))
          throw new DOMException(`Failed to set the 'domain' property on 'Document': '${value}' is not a suffix of '${host}'.`, 'SecurityError');
      },
    },
    cookie: {
      get() { documentThis(this); return this === document ? readCookies() : ''; },
      set(value) { documentThis(this); if (this === document) writeCookie(String(value)); },
    },
    characterSet: {get() { documentThis(this); return 'UTF-8'; }},
    charset: {get() { documentThis(this); return 'UTF-8'; }},
    inputEncoding: {get() { documentThis(this); return 'UTF-8'; }},
    compatMode: {get() { documentThis(this); return this === document && N.quirks(id(this)) ? 'BackCompat' : 'CSS1Compat'; }},
    contentType: {get() { documentThis(this); return 'text/html'; }},
    dir: {
      get() {
        documentThis(this);
        const root = N.documentElement(id(this));
        const value = root === null ? '' : (N.getAttribute(root, 'dir') ?? '').toLowerCase();
        return ['ltr', 'rtl', 'auto'].includes(value) ? value : '';
      },
      set(value) {
        documentThis(this);
        const root = N.documentElement(id(this));
        if (root !== null) setAttribute(root, 'dir', String(value));
      },
    },
  };
  for (const descriptor of Object.values(documentDescriptors)) {
    descriptor.configurable = true;
    if (!('value' in descriptor)) descriptor.enumerable = true;
  }
  Object.defineProperties(Document.prototype, documentDescriptors);
  Object.defineProperty(Node.prototype, 'baseURI', {get() { return nodeBaseURL(id(this)); }, enumerable: true, configurable: true});

  Object.defineProperties(globalThis, {
    location: {get() { return location; }, set(value) { location.href = value; }, enumerable: true, configurable: true},
    history: {get() { return history; }, enumerable: true, configurable: true},
  });
  for (const constructor of [HashChangeEvent, PopStateEvent, Location, History, HTMLAnchorElement]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {HashChangeEvent, PopStateEvent, Location, History, HTMLAnchorElement});
