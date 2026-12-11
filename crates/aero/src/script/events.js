// Native paths preserve slot/host edges and frozen shadow boundaries. Trusted
// input and related/touch target retargeting are still pending. The UI event
// interfaces, createEvent and the event handler IDL attributes are in ui_events.js.
// Algorithm reference: https://dom.spec.whatwg.org/#concept-event-dispatch
const eventStates = K.slots('events'), targetStates = K.slots('targets');
const eventState = event => {
  const state = eventStates.get(event);
  if (!state) throw new TypeError('Illegal Event invocation');
  return state;
};
// Node wrappers get their listener state on first use (the bootstrap sets this).
let implicitTarget = () => false;
const targetState = target => {
  let state = targetStates.get(target);
  if (!state) {
    if (!implicitTarget(target)) throw new TypeError('Illegal EventTarget invocation');
    state = {listeners: []};
    targetStates.set(target, state);
  }
  return state;
};
const registerTarget = target => targetStates.set(target, {listeners: []});
// The activation behavior of a click event's path (elements.js sets it):
// null, or {pre, canceled, run} of the activation target, where `pre` (the
// legacy-pre-activation behavior) runs before the listeners, then `canceled`
// (legacy-canceled-activation) or `run` (activation) after the dispatch.
let activationBehavior = () => null;
// Brand checks of the event interfaces that change dispatch (ui_events.js).
let isMouseEvent = () => false, errorEventArguments = () => null, isBeforeUnloadEvent = () => false;
// HTML "report the exception" for an exception caught in a callback; ui_events.js
// replaces it with one that fires `error` at the global first.
let reportException = error => call('reportError', 0, errorText(error, 'unprintable exception'));
realm.reportException = error => reportException(error);
// A listener's exception goes to its callback's associated realm (an event
// handler's: the handler's), falling back to the dispatching one.
const reportCallbackException = (listener, error) => {
  const callback = listener.slot === undefined ? listener.callback : listener.slot.value;
  const record = K.realms[N.objectRealm(callback)];
  (record === undefined ? reportException : record.reportException)(error);
};
// [LegacyUnforgeable] isTrusted: an own accessor, one getter shared by all events.
const isTrustedDescriptor = {get: function isTrusted() { return eventState(this).trusted; }, enumerable: true};
let buildEventPath = target => ({clearTarget: false, entries: [{invocation: target, target, atTarget: true, rootClosed: false, slotClosed: false}]});
class Event {
  constructor(type, options) {
    if (!arguments.length) throw new TypeError('Event requires a type');
    eventStates.set(this, {type: String(type),
      bubbles: options ? !!options.bubbles : false,
      cancelable: options ? !!options.cancelable : false,
      composed: options ? !!options.composed : false,
      target: null, currentTarget: null, phase: 0, stopped: false, immediate: false,
      canceled: false, passive: false, dispatching: false, trusted: false, initialized: true, path: [], timestamp: Date.now()});
    Object.defineProperty(this, 'isTrusted', isTrustedDescriptor);
  }
  get type() { return eventState(this).type; }
  get bubbles() { return eventState(this).bubbles; }
  get cancelable() { return eventState(this).cancelable; }
  get composed() { return eventState(this).composed; }
  get target() { return eventState(this).target; }
  get srcElement() { return this.target; }
  get currentTarget() { return eventState(this).currentTarget; }
  get eventPhase() { return eventState(this).phase; }
  get timeStamp() { return eventState(this).timestamp; }
  get defaultPrevented() { return eventState(this).canceled; }
  get cancelBubble() { return eventState(this).stopped; }
  set cancelBubble(value) { if (value) this.stopPropagation(); }
  get returnValue() { return !this.defaultPrevented; }
  set returnValue(value) { if (!value) this.preventDefault(); }
  stopPropagation() { eventState(this).stopped = true; }
  stopImmediatePropagation() { const s = eventState(this); s.stopped = s.immediate = true; }
  preventDefault() { const s = eventState(this); if (s.cancelable && !s.passive) s.canceled = true; }
  composedPath() {
    const s = eventState(this), path = s.path;
    if (!path.length) return [];
    const result = [s.currentTarget];
    let currentIndex = 0, currentLevel = 0;
    for (let index = path.length - 1; index >= 0; --index) {
      if (path[index].rootClosed) ++currentLevel;
      if (path[index].invocation === s.currentTarget) { currentIndex = index; break; }
      if (path[index].slotClosed) --currentLevel;
    }
    let level = currentLevel, maximum = currentLevel;
    for (let index = currentIndex - 1; index >= 0; --index) {
      if (path[index].rootClosed) ++level;
      if (level <= maximum) result.unshift(path[index].invocation);
      if (path[index].slotClosed) { --level; maximum = Math.min(maximum, level); }
    }
    level = maximum = currentLevel;
    for (let index = currentIndex + 1; index < path.length; ++index) {
      if (path[index].slotClosed) ++level;
      if (level <= maximum) result.push(path[index].invocation);
      if (path[index].rootClosed) { --level; maximum = Math.min(maximum, level); }
    }
    return result;
  }
  initEvent(type, bubbles = false, cancelable = false) {
    const s = eventState(this);
    if (!arguments.length) throw new TypeError('initEvent requires a type');
    if (s.dispatching) return;
    Object.assign(s, {type: String(type), bubbles: !!bubbles, cancelable: !!cancelable,
      trusted: false, target: null, canceled: false, stopped: false, immediate: false, initialized: true});
  }
}
for (const [name, value] of Object.entries({NONE:0, CAPTURING_PHASE:1, AT_TARGET:2, BUBBLING_PHASE:3})) {
  Object.defineProperty(Event, name, {value, enumerable:true});
  Object.defineProperty(Event.prototype, name, {value, enumerable:true});
}
// CustomEvent's detail lives in a kernel table so its brand holds across realms.
const customDetails = K.slots('customEvents');
const customDetail = event => {
  if (!customDetails.has(event)) throw new TypeError('Illegal CustomEvent invocation');
  return customDetails.get(event);
};
class CustomEvent extends Event {
  constructor(type, options) {
    if (!arguments.length) throw new TypeError('CustomEvent requires a type');
    super(type, options);
    customDetails.set(this, options?.detail ?? null);
  }
  get detail() { return customDetail(this); }
  initCustomEvent(type, bubbles = false, cancelable = false, detail = null) {
    if (!arguments.length) throw new TypeError('initCustomEvent requires a type');
    customDetail(this);
    if (eventState(this).dispatching) return;
    this.initEvent(type, bubbles, cancelable);
    customDetails.set(this, detail);
  }
}
const eventType = value => {
  if (typeof value === 'symbol') throw new TypeError('Invalid event type');
  return String(value);
};
const listenerCallback = callback => {
  if (callback == null) return null;
  if (typeof callback !== 'function' && typeof callback !== 'object') throw new TypeError('Invalid listener');
  return callback;
};
const dictionaryOptions = options => options !== null && (typeof options === 'object' || typeof options === 'function');
const captureOption = options => dictionaryOptions(options) ? !!options.capture : !!options;
let defaultPassive = () => false;
const removeRegisteredListener = (target, listener) => {
  if (listener.removed) return;
  listener.removed = true;
  const state = targetState(target);
  state.listeners = state.listeners.filter(entry => entry !== listener);
  if (listener.signal !== null) removeAbortAlgorithm(listener.signal, listener.abortAlgorithm);
  refreshSignalRetention(target);
};
const addRegisteredListener = (target, listener) => {
  const state = targetState(target);
  if (listener.signal !== null && abortState(listener.signal).aborted) return;
  if (listener.callback === null) return;
  if (state.listeners.some(entry => !entry.removed && entry.type === listener.type && entry.callback === listener.callback && entry.capture === listener.capture)) return;
  if (listener.passive === null) listener.passive = defaultPassive(target, listener.type);
  state.listeners.push(listener);
  if (listener.signal !== null) {
    // A reachable source signal must not itself retain an otherwise dead target.
    const targetRef = makeAbortWeakRef(target), listenerRef = makeAbortWeakRef(listener);
    listener.abortAlgorithm = () => {
      const target = derefAbortWeakRef(targetRef), entry = derefAbortWeakRef(listenerRef);
      if (target && entry) removeRegisteredListener(target, entry);
    };
    addAbortAlgorithm(listener.signal, listener.abortAlgorithm);
  }
  refreshSignalRetention(target);
};
class EventTarget {
  constructor() { registerTarget(this); }
  addEventListener(type, callback, options) {
    targetState(this);
    if (arguments.length < 2) throw new TypeError('Expected type and callback');
    type = eventType(type); callback = listenerCallback(callback);
    // Handlers from content attributes keep their place before later listeners.
    seedHandlers(this, type);
    // WebIDL dictionary conversion precedes the null/duplicate/aborted checks.
    const capture = options ? captureOption(options) : false;
    let once = false, passive = null, signal = null;
    if (options && dictionaryOptions(options)) {
      once = !!options.once;
      const passiveValue = options.passive;
      if (passiveValue !== undefined) passive = !!passiveValue;
      const signalValue = options.signal;
      if (signalValue !== undefined) { abortState(signalValue); signal = signalValue; }
    }
    addRegisteredListener(this, {type, callback, capture, once, passive, signal, removed:false, abortAlgorithm:null});
  }
  removeEventListener(type, callback, options) {
    const state = targetState(this);
    if (arguments.length < 2) throw new TypeError('Expected type and callback');
    type = eventType(type); callback = listenerCallback(callback);
    const capture = options ? captureOption(options) : false;
    const listener = state.listeners.find(entry => entry.type === type && entry.callback === callback && entry.capture === capture);
    if (listener) removeRegisteredListener(this, listener);
  }
  dispatchEvent(event) { return dispatchEventInternal(this, event, false); }
}
const dispatchEventInternal = (receiver, event, trusted) => {
  if (targetStates.get(receiver) === undefined && !implicitTarget(receiver)) {
    throw new TypeError('Illegal EventTarget invocation');
  }
  const s = eventState(event);
  if (s.dispatching || !s.initialized) throw new DOMException(s.dispatching ? 'Event is already being dispatched' : 'Event is not initialized', 'InvalidStateError');
  s.trusted = trusted;
  // Freeze the path before callbacks: removing/reparenting nodes must not alter it.
  const {entries: path, clearTarget} = buildEventPath(receiver, s.composed, s.type);
  s.dispatching = true; s.target = receiver; s.path = path;
  for (const entry of path) seedHandlers(entry.invocation, s.type);
  const activation = s.type === 'click' && isMouseEvent(event) ? activationBehavior(path, s.bubbles) : null;
  activation?.pre?.();
  const invoke = (entry, capture, phase) => {
    const target = entry.invocation;
    s.target = entry.target;
    if (s.stopped) return;
    s.currentTarget = target; s.phase = phase;
    const state = targetStates.get(target);
    if (state === undefined) return;
    const listeners = state.listeners;
    if (listeners.length === 0) return;
    let hasMatch = false;
    for (let i = 0; i < listeners.length; i++) {
      const l = listeners[i];
      if (!l.removed && l.type === s.type && l.capture === capture) { hasMatch = true; break; }
    }
    if (!hasMatch) return;
    for (const listener of listeners.slice()) {
      if (listener.removed || listener.type !== s.type || listener.capture !== capture) continue;
      if (listener.once) removeRegisteredListener(target, listener);
      s.passive = listener.passive;
      try {
        if (typeof listener.callback === 'function') Reflect.apply(listener.callback, target, [event]);
        else listener.callback.handleEvent(event);
      } catch (error) {
        reportCallbackException(listener, error);
      } finally { s.passive = false; }
      if (s.immediate) break;
    }
  };
  try {
    for (let i = path.length - 1; i >= 0; --i) invoke(path[i], true, path[i].atTarget ? 2 : 1);
    for (let i = 0; i < path.length; ++i) if (path[i].atTarget || s.bubbles) invoke(path[i], false, path[i].atTarget ? 2 : 3);
  } finally {
    s.phase = 0; s.currentTarget = null; s.path = [];
    s.target = clearTarget ? null : path[path.length - 1].target;
    s.dispatching = s.stopped = s.immediate = s.passive = false;
  }
  if (activation !== null) {
    if (s.canceled) activation.canceled?.();
    else activation.run?.(event);
  }
  return !s.canceled;
};
const fireEvent = (target, type, options) => dispatchEventInternal(target, new Event(type, options), true);

// Event handlers (https://html.spec.whatwg.org/#event-handler-attributes):
// one slot per target and type holding a callback, or the uncompiled body of
// a content attribute. The slot's listener is registered when the handler
// first becomes non-null and keeps its place until the handler is null.
const handlerSlots = K.slots('eventHandlers');
// Elements whose content attributes were applied, and the body element whose
// window-reflecting attributes a global took. Parser-made attributes are
// applied on first use (dispatch, IDL access, addEventListener, an
// attribute change); their listeners go first, as the parser set them
// before any script could add one.
const handlerSeeds = K.slots('handlerSeeds');
const applyHandler = Reflect.apply, FunctionConstructor = Function;
// The realm whose global `target` is.
const windowRealm = target => {
  for (const record of K.realms) if (record !== undefined && record.global === target) return record;
  return undefined;
};
// The handler slot of `target` for `type`, created on demand.
const handlerSlot = (target, type) => {
  let slots = handlerSlots.get(target);
  if (!slots) handlerSlots.set(target, slots = new Map());
  let slot = slots.get(type);
  if (!slot) slots.set(type, slot = {value: null, body: null, listener: null});
  return slot;
};
// Stores a callback (or an uncompiled body) and registers or removes the
// slot's listener; `front` puts a new listener before the existing ones.
const assignHandler = (target, type, value, body, front) => {
  const slot = handlerSlot(target, type);
  slot.value = value; slot.body = body;
  if (value === null && body === null) {
    if (slot.listener) removeRegisteredListener(target, slot.listener);
    slot.listener = null;
  } else if (!slot.listener) {
    slot.listener = {type, capture: false, once: false, passive: null, signal: null, removed: false, abortAlgorithm: null, slot,
      callback(event) { return processHandler(this, type, slot, event); }};
    addRegisteredListener(target, slot.listener);
    if (front) {
      const listeners = targetState(target).listeners;
      listeners.unshift(listeners.pop());
    }
  }
};
// The slot's callback, compiling its content attribute body first ("get the
// current value of the event handler"). A body that does not compile is
// reported and leaves the handler null.
const currentHandler = (target, type, slot) => {
  if (slot.body !== null) {
    const body = slot.body;
    slot.body = null;
    try {
      slot.value = compileHandler(target, type, body);
    } catch (error) {
      slot.value = null;
      if (slot.listener) removeRegisteredListener(target, slot.listener);
      slot.listener = null;
      reportException(error);
    }
  }
  return slot.value;
};
// Compiles a content attribute body as a sloppy function whose scope is the
// global, then the element's document, its form owner and the element.
// Window handlers (from <body>) see only the global; onerror of a window
// takes the five OnErrorEventHandler arguments.
const handlerFormElements = new Set(['button', 'fieldset', 'input', 'object', 'output', 'select', 'textarea', 'img', 'form']);
const compileHandler = (target, type, body) => {
  const record = windowRealm(target);
  const parameters = record !== undefined && type === 'error' ? 'event, source, lineno, colno, error' : 'event';
  // The body alone must be a valid FunctionBody (no escaping the wrapper).
  FunctionConstructor(parameters, body);
  const scopes = [];
  if (record === undefined) {
    const handle = K.handleOf(target), kind = K.kindOf(target);
    const owner = N.ownerDocument(handle);
    if (owner !== null) scopes.push(K.wrap(owner));
    if (kind.namespace === 'http://www.w3.org/1999/xhtml' && handlerFormElements.has(kind.local)) {
      const form = kind.local === 'form' ? null : 'form' in target ? target.form : K.wrap(N.closest(handle, 'form'));
      if (form !== null && form !== undefined) scopes.push(form);
    }
    scopes.push(target);
  }
  const names = scopes.map((_, index) => `__aeroHandlerScope${index}`);
  const opening = names.map(name => `with (${name}) `).join('');
  const make = FunctionConstructor(...names, `${opening}{ return function on${type}(${parameters}) {\n${body}\n}; }`);
  return applyHandler(make, null, scopes);
};
// The event handler processing algorithm, run as the slot's listener.
const processHandler = (target, type, slot, event) => {
  const callback = currentHandler(target, type, slot);
  // LegacyTreatNonObjectAsNull: a non-callable object handler does nothing.
  if (typeof callback !== 'function') return;
  const errorArguments = type === 'error' && windowRealm(target) !== undefined ? errorEventArguments(event) : null;
  if (errorArguments !== null) {
    if (applyHandler(callback, target, errorArguments) === true) event.preventDefault();
    return;
  }
  const result = applyHandler(callback, target, [event]);
  if (isBeforeUnloadEvent(event)) {
    // OnBeforeUnloadEventHandler returns DOMString?: undefined is null.
    if (result !== null && result !== undefined) {
      event.preventDefault();
      if (event.returnValue === '') event.returnValue = String(result);
    }
  } else if (result === false) event.preventDefault();
};
// WindowEventHandlers, and the handlers of <body> that are its window's.
const windowHandlerTypes = ['afterprint', 'beforeprint', 'beforeunload', 'hashchange', 'languagechange',
  'message', 'messageerror', 'offline', 'online', 'pagehide', 'pagereveal', 'pageshow', 'pageswap', 'popstate',
  'rejectionhandled', 'storage', 'unhandledrejection', 'unload'];
const bodyWindowTypes = new Set(['blur', 'error', 'focus', 'load', 'resize', 'scroll', ...windowHandlerTypes]);
// Applies the content attributes of `target` (an element) or, for a global,
// the window-reflecting ones of its document's body, once. A dispatch of
// `type` at a global only needs them for a window-reflecting type.
let applyHandlerAttributes = () => {}, applyHandlerAttribute = () => {};
// (The kernel's brand functions: this runs before realm.js names them.)
const seedHandlers = (target, type = null) => {
  // Nodes are seeded once (`true`); checked first, by a lookup that does not
  // depend on the wrapper's shape (event paths span many).
  if (handlerSeeds.get(target) === true) return;
  const kind = K.kindOf(target);
  if (kind !== undefined) {
    handlerSeeds.set(target, true);
    if (kind.type === 1) applyHandlerAttributes(target, kind);
    return;
  }
  if (type !== null && !bodyWindowTypes.has(type)) return;
  const record = windowRealm(target);
  if (record === undefined || record.document === null) return;
  const body = N.body(K.handleOf(record.document));
  if (body === null) return;
  const element = K.wrap(body);
  if (handlerSeeds.get(target) === element) return;
  handlerSeeds.set(target, element);
  seedHandlers(element);
};
// EventHandler IDL attributes.
const getEventHandler = (target, type) => {
  seedHandlers(target);
  const slot = handlerSlots.get(target)?.get(type);
  return slot === undefined ? null : currentHandler(target, type, slot);
};
const setEventHandler = (target, type, value) => {
  seedHandlers(target);
  // EventHandler is a nullable callback with LegacyTreatNonObjectAsNull.
  if (value === null || (typeof value !== 'object' && typeof value !== 'function')) value = null;
  assignHandler(target, type, value, null, false);
};

Object.assign(globalThis, {DOMException, Event, CustomEvent, EventTarget});
registerTarget(globalThis);
for (const name of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
  Object.defineProperty(globalThis, name, {value: EventTarget.prototype[name].bind(globalThis), writable:true, configurable:true});
}
