  // HTMLIFrameElement and the Window's child browsing contexts. Rust owns the
  // browsing contexts (script/browsing_context.rs): inserting an iframe into
  // a connected document creates its child realm with an initial about:blank
  // document, a src/srcdoc change navigates it (the realm and document are
  // replaced when the new document arrives) and removal discards it. The
  // hooks below run in the embedding realm. Every realm of the agent shares
  // one compartment: a same-origin child's objects are reached directly, a
  // cross-origin child's window through a cross-origin window object
  // (realm.viewWindow, window.js) and its document not at all.
  // References: https://html.spec.whatwg.org/#the-iframe-element,
  // #iframe-load-event-steps, #accessing-other-browsing-contexts.
  const IFRAME_TAGS = ['iframe'];
  // The realm record of an iframe's current document, or null.
  const contentRealm = handle => {
    const index = N.frameRealm(handle);
    return index === null ? null : K.realms[index] ?? null;
  };
  defineInterface('HTMLIFrameElement', IFRAME_TAGS, {members: {
    get contentWindow() { return realm.viewWindow(contentRealm(htmlHandle(this, IFRAME_TAGS))); },
    get contentDocument() {
      const child = contentRealm(htmlHandle(this, IFRAME_TAGS));
      return child !== null && realm.sameOrigin(child) ? child.document : null;
    },
    getSVGDocument() { htmlHandle(this, IFRAME_TAGS); return null; },
  }, reflect: {src: ['url'], srcdoc: ['string'], name: ['string'], allow: ['string'], width: ['string'], height: ['string'],
    referrerPolicy: ['string', 'referrerpolicy'], loading: ['string'], allowFullscreen: ['boolean', 'allowfullscreen']}});

  // window.length and window[i]: the child browsing contexts of this realm's
  // document in tree order. Index properties are kept in step with them.
  let indexedFrames = 0;
  const syncFrames = () => {
    const count = N.frameList().length;
    for (let i = count; i < indexedFrames; i++) delete globalThis[i];
    for (let i = indexedFrames; i < count; i++) {
      Object.defineProperty(globalThis, i, {get() {
        const frames = N.frameList();
        return i < frames.length ? realm.viewWindow(contentRealm(frames[i])) ?? undefined : undefined;
      }, enumerable: true, configurable: true});
    }
    indexedFrames = count;
  };
  replaceable('length', () => N.frameList().length);
  // For cross-origin window objects of this window (window.js).
  realm.frameCount = () => N.frameList().length;
  realm.childRecord = index => { const frames = N.frameList(); return index < frames.length ? contentRealm(frames[index]) : null; };
  realm.childRecordNamed = name => {
    if (typeof name !== 'string' || name === '') return null;
    for (const handle of N.frameList()) {
      const child = contentRealm(handle);
      if (child !== null && child.global.name === name) return child;
    }
    return null;
  };
  // The kernel holds every observing MutationObserver (observers.js) until
  // it disconnects; those whose registrations were all in discarded
  // documents observe nothing any more and would keep their realms alive.
  const forgetDeadObservers = () => {
    const objects = K.observers.objects;
    if (objects.size === 0) return;
    const live = new Set(call('observersLive'));
    for (const identity of [...objects.keys()]) if (!live.has(identity)) objects.delete(identity);
  };
  // A discarded realm runs no more callbacks: its timers, animation frames
  // and idle callbacks are cancelled, its posted tasks dropped and new ones
  // never registered (lifecycle.js). The kernel forgets the wrappers of the
  // discarded documents' nodes, so the realm can be collected.
  const discardRealm = index => {
    for (const handle of N.takeDiscarded()) delete K.wrappers[handle];
    const record = K.realms[index];
    if (record === undefined) return;
    record.discarded = true;
    for (const [id, entry] of K.callbacks) {
      if (entry.realm !== record) continue;
      K.callbacks.delete(id);
      if (entry.kind === TIMER) N.timerClear(id);
      else if (entry.kind === FRAME) N.frameCancel(id);
      else if (entry.kind === IDLE) N.idleCancel(id);
    }
    // Blob URLs die with the document that made them (File API, "unloading
    // document cleanup steps").
    for (const url of record.blobURLs ?? []) {
      K.stores.get('blob')?.delete(url);
      K.stores.get('mediaSource')?.delete(url);
    }
    K.realms[index] = undefined;
    forgetDeadObservers();
  };
  // Named access on the Window: window[name] (and a bare `name`) is the
  // first child window in tree order whose name is `name`, else the first
  // element whose id is `name`. They come from a WindowProperties object
  // between Window.prototype and EventTarget.prototype, so globals and Window
  // members shadow them. Child window names are accessors refreshed when the
  // frames or a child's name change; element ids are looked up when a name is
  // not found otherwise, and never shadow EventTarget or Object members.
  // Elements found by their `name` attribute are not exposed.
  // Reference: https://html.spec.whatwg.org/#named-access-on-the-window-object.
  const windowProperties = Object.create(Object.getPrototypeOf(Window.prototype));
  Object.defineProperty(windowProperties, Symbol.toStringTag, {value: 'WindowProperties', configurable: true});
  const namedElement = key => {
    if (typeof key !== 'string' || key === '') return undefined;
    const handle = N.getElementById(handleOf(document), key);
    return handle === null ? undefined : wrap(handle);
  };
  Object.setPrototypeOf(Window.prototype, new Proxy(windowProperties, {
    get(target, key, receiver) {
      const element = key in target ? undefined : namedElement(key);
      return element ?? Reflect.get(target, key, receiver);
    },
    has(target, key) { return key in target || namedElement(key) !== undefined; },
    getOwnPropertyDescriptor(target, key) {
      if (key in target) return Reflect.getOwnPropertyDescriptor(target, key);
      const element = namedElement(key);
      return element === undefined ? undefined : {value: element, writable: true, enumerable: false, configurable: true};
    },
  }));
  const childNamed = name => {
    for (const handle of N.frameList()) {
      const child = contentRealm(handle);
      if (child !== null && child.global.name === name) return realm.viewWindow(child);
    }
    return undefined;
  };
  let frameNames = new Set();
  realm.syncFrameNames = () => {
    const names = new Set();
    for (const handle of N.frameList()) {
      const name = contentRealm(handle)?.global.name;
      if (name !== undefined && name !== '') names.add(name);
    }
    for (const name of frameNames) if (!names.has(name)) delete windowProperties[name];
    for (const name of names) {
      if (!frameNames.has(name)) Object.defineProperty(windowProperties, name, {get() { return childNamed(name); }, configurable: true});
    }
    frameNames = names;
  };
  // A child browsing context's name is its iframe's `name` attribute.
  const nameWindow = handle => {
    const child = contentRealm(handle);
    if (child !== null) child.global.name = N.getAttribute(handle, 'name') ?? '';
    realm.syncFrameNames();
  };
  const fireLoad = handle => fireEvent(wrap(handle), 'load', {bubbles: false, cancelable: false});
  Object.defineProperty(globalThis, Symbol.for('aero.frames'), {value: Object.freeze({
    // A new browsing context with its about:blank document; `load` runs the
    // iframe load event steps at once (no src and no srcdoc), so an onload
    // handler set after the insertion never sees this load.
    attached(handle, load) { syncFrames(); nameWindow(handle); if (load) fireLoad(handle); },
    // A navigation's document replaced realm `old`.
    committed(handle, old) { discardRealm(old); syncFrames(); nameWindow(handle); },
    discarded(index) { discardRealm(index); syncFrames(); realm.syncFrameNames(); },
  })});
  // The load event of a child document queues the iframe's load event in
  // this realm, unless the iframe navigated or was removed in between.
  // The queued event delays this document's own load until it ran.
  realm.queueFrameLoad = (handle, index) => {
    const record = K.realms[index];
    N.frameLoadQueued(1);
    postTask(DOM_MANIPULATION_SOURCE, () => {
      N.frameLoadQueued(-1);
      if (N.frameRealm(handle) === index && K.realms[index] === record) fireLoad(handle);
    });
  };
  frameLoaded = () => {
    const frame = N.frameElement();
    if (frame !== null) K.realmOf(frame)?.queueFrameLoad?.(frame, realmIndex);
  };
