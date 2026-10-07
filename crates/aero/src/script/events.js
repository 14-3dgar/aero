// Native paths preserve slot/host edges and frozen shadow boundaries. Trusted
// input, related/touch targets, activation and complete event WebIDL are still pending.
// Algorithm reference: https://dom.spec.whatwg.org/#concept-event-dispatch
const eventStates = new WeakMap(), targetStates = new WeakMap();
const eventState = event => {
  const state = eventStates.get(event);
  if (!state) throw new TypeError('Illegal Event invocation');
  return state;
};
const targetState = target => {
  const state = targetStates.get(target);
  if (!state) throw new TypeError('Illegal EventTarget invocation');
  return state;
};
const registerTarget = target => targetStates.set(target, {listeners: []});
let buildEventPath = target => ({clearTarget: false, entries: [{invocation: target, target, atTarget: true, rootClosed: false, slotClosed: false}]});
class Event {
  constructor(type, options = {}) {
    if (!arguments.length) throw new TypeError('Event requires a type');
    options = options ?? {};
    eventStates.set(this, {type: String(type), bubbles: !!options.bubbles,
      cancelable: !!options.cancelable, composed: !!options.composed,
      target: null, currentTarget: null, phase: 0, stopped: false, immediate: false,
      canceled: false, passive: false, dispatching: false, trusted: false, path: [], timestamp: Date.now()});
    Object.defineProperty(this, 'isTrusted', {get: () => eventState(this).trusted, enumerable: true});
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
    if (s.dispatching) return;
    Object.assign(s, {type: String(type), bubbles: !!bubbles, cancelable: !!cancelable,
      trusted: false, target: null, canceled: false, stopped: false, immediate: false});
  }
}
for (const [name, value] of Object.entries({NONE:0, CAPTURING_PHASE:1, AT_TARGET:2, BUBBLING_PHASE:3})) {
  Object.defineProperty(Event, name, {value, enumerable:true});
  Object.defineProperty(Event.prototype, name, {value, enumerable:true});
}
class CustomEvent extends Event {
  constructor(type, options = {}) { super(type, options); eventState(this).detail = options?.detail ?? null; }
  get detail() { return eventState(this).detail; }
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
  addEventListener(type, callback, options = {}) {
    targetState(this);
    if (arguments.length < 2) throw new TypeError('Expected type and callback');
    type = eventType(type); callback = listenerCallback(callback);
    // WebIDL dictionary conversion precedes the null/duplicate/aborted checks.
    const capture = captureOption(options);
    let once = false, passive = null, signal = null;
    if (dictionaryOptions(options)) {
      once = !!options.once;
      const passiveValue = options.passive;
      if (passiveValue !== undefined) passive = !!passiveValue;
      const signalValue = options.signal;
      if (signalValue !== undefined) { abortState(signalValue); signal = signalValue; }
    }
    addRegisteredListener(this, {type, callback, capture, once, passive, signal, removed:false, abortAlgorithm:null});
  }
  removeEventListener(type, callback, options = {}) {
    const state = targetState(this);
    if (arguments.length < 2) throw new TypeError('Expected type and callback');
    type = eventType(type); callback = listenerCallback(callback);
    const capture = captureOption(options);
    const listener = state.listeners.find(entry => entry.type === type && entry.callback === callback && entry.capture === capture);
    if (listener) removeRegisteredListener(this, listener);
  }
  dispatchEvent(event) { return dispatchEventInternal(this, event, false); }
}
const dispatchEventInternal = (receiver, event, trusted) => {
  targetState(receiver);
  const s = eventState(event);
  if (s.dispatching) throw new DOMException('Event is already being dispatched', 'InvalidStateError');
  s.trusted = trusted;
  // Freeze the path before callbacks: removing/reparenting nodes must not alter it.
  const {entries: path, clearTarget} = buildEventPath(receiver, s.composed, s.type);
  s.dispatching = true; s.target = receiver; s.path = path;
  const invoke = (entry, capture, phase) => {
    const target = entry.invocation;
    s.target = entry.target;
    if (s.stopped) return;
    s.currentTarget = target; s.phase = phase;
    const state = targetState(target);
    for (const listener of state.listeners.slice()) {
      if (listener.removed || listener.type !== s.type || listener.capture !== capture) continue;
      if (listener.once) removeRegisteredListener(target, listener);
      s.passive = listener.passive;
      try {
        if (typeof listener.callback === 'function') listener.callback.call(target, event);
        else listener.callback.handleEvent(event);
      } catch (error) {
        let message = 'unprintable event listener exception';
        try { message = String(error); } catch (_) {}
        call('reportError', 0, message);
      } finally { s.passive = false; }
      if (s.immediate) break;
    }
  };
  try {
    for (let i = path.length - 1; i >= 0; --i) invoke(path[i], true, path[i].atTarget ? 2 : 1);
    for (let i = 0; i < path.length; ++i) if (path[i].atTarget || s.bubbles) invoke(path[i], false, path[i].atTarget ? 2 : 3);
    return !s.canceled;
  } finally {
    s.phase = 0; s.currentTarget = null; s.path = [];
    s.target = clearTarget ? null : path[path.length - 1].target;
    s.dispatching = s.stopped = s.immediate = s.passive = false;
  }
};
const fireEvent = (target, type, options) => dispatchEventInternal(target, new Event(type, options), true);

Object.assign(globalThis, {DOMException, Event, CustomEvent, EventTarget});
registerTarget(globalThis);
for (const name of ['addEventListener', 'removeEventListener', 'dispatchEvent']) {
  Object.defineProperty(globalThis, name, {value: EventTarget.prototype[name].bind(globalThis), writable:true, configurable:true});
}
