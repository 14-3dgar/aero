  // Document lifecycle plus thin wrappers over the native event loop
  // (script/event_loop.rs). Rust schedules ids for timers, animation frames,
  // idle callbacks and posted tasks; the callbacks of every realm live in the
  // kernel's Map and the host runs each selected task through the kernel
  // registered with loopInit, which calls the owning realm's runTask.
  // References: https://html.spec.whatwg.org/#the-end, #timers, #animation-frames,
  // https://w3c.github.io/requestidlecallback/.
  let readyState = 'loading';
  // Queues the iframe's load event in the embedding document (iframe.js).
  let frameLoaded = () => {};
  const TIMER = 0, FRAME = 1, POSTED = 2, IDLE = 3, IDLE_TIMEOUT = 4, RENDER = 5;
  // The rendering step's observer work (layout_observers.js), after the
  // frame's animation frame callbacks: (time) => void.
  let renderStep = () => {};
  // Navigation timing marks (performance.js): (name) => void.
  let navigationMark = () => {};
  const callbacks = K.callbacks;
  const applyCallback = Reflect.apply, indirectEval = eval;
  const timerHandler = handler => {
    if (typeof handler === 'function') return handler;
    // String handlers compile when the timer fires, as global (sloppy) code.
    const code = String(handler);
    return () => indirectEval(code);
  };
  // A discarded realm (its browsing context went away) schedules nothing:
  // the ids it hands out name no callback.
  let discardedIds = 0;
  const discardedId = () => ++discardedIds;
  const addTimer = (handler, timeout, args, repeat) => {
    const callback = timerHandler(handler);
    if (realm.discarded) return discardedId();
    // WebIDL `long`: modular integer conversion; negative delays are 0.
    const id = N.timerSet(Number(timeout) | 0, repeat);
    callbacks.set(id, {kind: TIMER, callback, args, repeat, realm});
    return id;
  };
  scheduleAbortTimeout = (callback, delay) => {
    if (realm.discarded) return;
    const id = N.timerSet(Number(delay) || 0, false);
    callbacks.set(id, {kind: POSTED, callback, args: [], repeat: false, realm});
  };
  // Posted tasks (MessagePort, postMessage) run `callback()` once.
  const postTask = (source, callback) => {
    if (realm.discarded) return;
    const id = N.postTask(source);
    callbacks.set(id, {kind: POSTED, callback, args: [], repeat: false, realm});
  };
  const POSTED_MESSAGE_SOURCE = 3;
  const cancel = (handle, kind, native) => {
    handle = Number(handle);
    // Each global has its own map of active timers: another realm's handle
    // cancels nothing here.
    const entry = callbacks.get(handle);
    if (entry?.kind !== kind || entry.realm !== realm) return;
    callbacks.delete(handle);
    native(handle);
  };
  const callbackArgument = (callback, what) => {
    if (typeof callback !== 'function') throw new TypeError(`${what} callback must be a function`);
    return callback;
  };
  const idleDeadlines = K.table('idleDeadlines');
  class IdleDeadline {
    constructor() { throw new TypeError('Illegal constructor'); }
    timeRemaining() {
      const state = idleDeadlines.get(this);
      if (!state) throw new TypeError('Illegal invocation');
      return state.timedOut ? 0 : Math.max(0, state.deadline - N.now());
    }
    get didTimeout() {
      const state = idleDeadlines.get(this);
      if (!state) throw new TypeError('Illegal invocation');
      return state.timedOut;
    }
  }
  const idleDeadline = (deadline, timedOut) => {
    const object = Object.create(IdleDeadline.prototype);
    idleDeadlines.set(object, {deadline, timedOut});
    return object;
  };
  realm.runTask = (entry, kind, argument) => {
    try {
      if (kind === FRAME) applyCallback(entry.callback, globalThis, [argument]);
      else if (kind === RENDER) renderStep(argument);
      else if (kind === IDLE || kind === IDLE_TIMEOUT) applyCallback(entry.callback, globalThis, [idleDeadline(argument, kind === IDLE_TIMEOUT)]);
      else applyCallback(entry.callback, globalThis, entry.args);
    } catch (error) { reportException(error); }
    // The callback may have removed this realm's own browsing context.
    if (realm.discarded) return;
    if (realm.checkImages) realm.checkImages();
    if (realm.checkMedia) realm.checkMedia();
  };
  Object.assign(globalThis, {
    setTimeout: (handler, timeout = 0, ...args) => addTimer(handler, timeout, args, false),
    setInterval: (handler, timeout = 0, ...args) => addTimer(handler, timeout, args, true),
    clearTimeout: handle => cancel(handle, TIMER, N.timerClear),
    clearInterval: handle => cancel(handle, TIMER, N.timerClear),
    requestAnimationFrame: callback => {
      callback = callbackArgument(callback, 'animation frame');
      if (realm.discarded) return discardedId();
      const id = N.frameRequest();
      callbacks.set(id, {kind: FRAME, callback, repeat: false, realm});
      return id;
    },
    cancelAnimationFrame: handle => cancel(handle, FRAME, N.frameCancel),
    requestIdleCallback: (callback, options = {}) => {
      callback = callbackArgument(callback, 'idle');
      const timeout = options === null || options === undefined ? 0 : Number(options.timeout) || 0;
      if (realm.discarded) return discardedId();
      const id = N.idleRequest(timeout);
      callbacks.set(id, {kind: IDLE, callback, repeat: false, realm});
      return id;
    },
    cancelIdleCallback: handle => cancel(handle, IDLE, N.idleCancel),
    queueMicrotask: callback => { Promise.resolve().then(callbackArgument(callback, 'microtask')).catch(reportException); },
    IdleDeadline,
  });
  // Documents made by script (DOMParser, createHTMLDocument) are complete.
  Object.defineProperty(Document.prototype, 'readyState', {get() { documentThis(this); return this === document ? readyState : 'complete'; }, configurable: true});
  const fire = (target, type, bubbles) => fireEvent(target, type, {bubbles, cancelable: false});
  const lifecycle = {
    interactive() {
      if (realm.checkImages) realm.checkImages();
      if (realm.checkMedia) realm.checkMedia();
      // Reactions to the last parsed elements run before the document
      // becomes interactive.
      processReactions([], true);
      if (readyState !== 'loading') return;
      readyState = 'interactive';
      navigationMark('domInteractive');
      fire(document, 'readystatechange', false);
    },
    parsed() {
      lifecycle.interactive();
      navigationMark('domContentLoadedEventStart');
      fire(document, 'DOMContentLoaded', true);
      navigationMark('domContentLoadedEventEnd');
      realm.autofocus?.();
    },
    scriptEvent(handle, type) { fire(wrap(handle), type, false); },
    loaded() {
      readyState = 'complete';
      navigationMark('domComplete');
      fire(document, 'readystatechange', false);
      navigationMark('loadEventStart');
      fire(globalThis, 'load', false);
      navigationMark('loadEventEnd');
      frameLoaded();
    },
    // The initial about:blank document of a browsing context is complete at
    // once, with no events of its own.
    blank() { readyState = 'complete'; },
    visibility(hidden) {
      hidden = Boolean(hidden);
      if (Boolean(realm.hidden) === hidden) return;
      realm.hidden = hidden;
      fire(document, 'visibilitychange', false);
    },
  };
  Object.defineProperty(globalThis, Symbol.for('aero.lifecycle'), {value: lifecycle});
