// DOM abort algorithms, with weak source/dependent edges and flattened roots.
// Reference: https://dom.spec.whatwg.org/#interface-abortsignal
const abortStates = K.table('abort'), controllerSignals = K.table('abortControllers');
const AbortWeakRef = WeakRef, applyAbortCallback = Reflect.apply;
const makeAbortWeakRef = value => new AbortWeakRef(value);
const derefAbortWeakRef = Function.prototype.call.bind(AbortWeakRef.prototype.deref);
const abortState = signal => {
  const state = abortStates.get(signal);
  if (!state) throw new TypeError('Illegal AbortSignal invocation');
  return state;
};
const controllerSignal = controller => {
  const signal = controllerSignals.get(controller);
  if (!signal) throw new TypeError('Illegal AbortController invocation');
  return signal;
};
const abortError = () => new DOMException('The operation was aborted.', 'AbortError');
let scheduleAbortTimeout;
const newAbortSignal = () => {
  const signal = Object.create(AbortSignal.prototype);
  registerTarget(signal);
  abortStates.set(signal, {aborted:false, reason:undefined, algorithms:new Set(), dependent:false,
    sources:[], dependents:new Set(), retained:new Set(), reference:makeAbortWeakRef(signal), handler:null, handlerListener:null});
  return signal;
};
const refreshSignalRetention = signal => {
  const state = abortStates.get(signal);
  if (!state || !state.dependent) return;
  const active = !state.aborted && (state.algorithms.size !== 0 ||
    targetState(signal).listeners.some(listener => !listener.removed && listener.type === 'abort'));
  for (const reference of state.sources) {
    const source = derefAbortWeakRef(reference);
    if (!source) continue;
    const sourceState = abortState(source);
    if (active) sourceState.retained.add(signal);
    else sourceState.retained.delete(signal);
  }
};
const addAbortAlgorithm = (signal, algorithm) => {
  const state = abortState(signal);
  if (!state.aborted) state.algorithms.add(algorithm);
  refreshSignalRetention(signal);
};
const removeAbortAlgorithm = (signal, algorithm) => {
  abortState(signal).algorithms.delete(algorithm);
  refreshSignalRetention(signal);
};
const releaseAbortSources = signal => {
  const state = abortState(signal);
  for (const reference of state.sources) {
    const source = derefAbortWeakRef(reference);
    if (!source) continue;
    const sourceState = abortState(source);
    sourceState.dependents.delete(state.reference);
    sourceState.retained.delete(signal);
  }
  state.sources = [];
};
const runAbortSteps = signal => {
  const state = abortState(signal);
  // Internal removal runs before abort listeners, regardless of stopImmediatePropagation.
  for (const algorithm of state.algorithms) algorithm();
  state.algorithms.clear();
  releaseAbortSources(signal);
  state.retained.clear(); state.dependents.clear();
  fireEvent(signal, 'abort');
};
const signalAbort = (signal, reason) => {
  const state = abortState(signal);
  if (state.aborted) return;
  state.aborted = true; state.reason = reason === undefined ? abortError() : reason;
  const dependents = [];
  // Mark every dependent before invoking any callback, including source callbacks.
  // This prevents reentrant aborts through another root from replacing the reason.
  for (const reference of state.dependents) {
    const dependent = derefAbortWeakRef(reference);
    if (!dependent) { state.dependents.delete(reference); continue; }
    const dependentState = abortState(dependent);
    if (dependentState.aborted) continue;
    dependentState.aborted = true; dependentState.reason = state.reason;
    dependents.push(dependent);
  }
  runAbortSteps(signal);
  for (const dependent of dependents) runAbortSteps(dependent);
};
class AbortController {
  constructor() { controllerSignals.set(this, newAbortSignal()); }
  get signal() { return controllerSignal(this); }
  abort(reason = undefined) { signalAbort(controllerSignal(this), reason); }
}
class AbortSignal extends EventTarget {
  constructor() { throw new TypeError('Illegal constructor'); }
  get aborted() { return abortState(this).aborted; }
  get reason() { return abortState(this).reason; }
  throwIfAborted() { const state = abortState(this); if (state.aborted) throw state.reason; }
  get onabort() { return abortState(this).handler; }
  set onabort(value) {
    const state = abortState(this);
    // EventHandler is a nullable callback with LegacyTreatNonObjectAsNull.
    if (value === null || (typeof value !== 'object' && typeof value !== 'function')) value = null;
    state.handler = value;
    if (value === null) {
      if (state.handlerListener) removeRegisteredListener(this, state.handlerListener);
      state.handlerListener = null;
    } else if (!state.handlerListener) {
      const listener = {type:'abort', capture:false, once:false, passive:false, signal:null, removed:false, abortAlgorithm:null,
        callback(event) {
          const result = applyAbortCallback(abortState(this).handler, this, [event]);
          const state = eventState(event);
          if (result === false && state.cancelable && !state.passive) state.canceled = true;
        }};
      state.handlerListener = listener;
      addRegisteredListener(this, listener);
    }
  }
  static abort(reason = undefined) {
    const signal = newAbortSignal(), state = abortState(signal);
    state.aborted = true; state.reason = reason === undefined ? abortError() : reason;
    return signal;
  }
  static timeout(milliseconds) {
    if (!arguments.length) throw new TypeError('Expected milliseconds');
    // WebIDL [EnforceRange] unsigned long long: truncate before checking bounds.
    const number = +milliseconds, delay = Math.trunc(number);
    if (!Number.isFinite(number) || delay < 0 || delay >= 2 ** 64) throw new TypeError('Timeout is outside unsigned long long range');
    const signal = newAbortSignal();
    // Pending timer tasks retain their signal until run or realm teardown. The
    // private source is independent of author setTimeout/clearTimeout overrides.
    scheduleAbortTimeout(() => signalAbort(signal, new DOMException('The operation timed out.', 'TimeoutError')), delay);
    return signal;
  }
  static any(signals) {
    if (!arguments.length) throw new TypeError('Expected signals');
    if (signals === null || (typeof signals !== 'object' && typeof signals !== 'function')) throw new TypeError('Expected signal sequence');
    const converted = [];
    // Complete sequence conversion first; an invalid later member still throws
    // even when an earlier signal is already aborted.
    const method = signals[Symbol.iterator];
    if (typeof method !== 'function') throw new TypeError('Expected iterable signals');
    const iterator = applyAbortCallback(method, signals, []);
    if (iterator === null || (typeof iterator !== 'object' && typeof iterator !== 'function')) throw new TypeError('Invalid signal iterator');
    const next = iterator.next;
    while (true) {
      const step = applyAbortCallback(next, iterator, []);
      if (step === null || (typeof step !== 'object' && typeof step !== 'function')) throw new TypeError('Invalid iterator result');
      if (step.done) break;
      const signal = step.value;
      // WebIDL sequence conversion propagates member failures without IteratorClose.
      abortState(signal); converted.push(signal);
    }
    const result = newAbortSignal(), state = abortState(result);
    for (const signal of converted) {
      const sourceState = abortState(signal);
      if (sourceState.aborted) { state.aborted = true; state.reason = sourceState.reason; return result; }
    }
    state.dependent = true;
    const sources = new Set();
    for (const signal of converted) {
      const sourceState = abortState(signal);
      if (!sourceState.dependent) sources.add(signal);
      else for (const reference of sourceState.sources) {
        const source = derefAbortWeakRef(reference);
        if (source) sources.add(source);
      }
    }
    for (const source of sources) {
      const sourceState = abortState(source);
      state.sources.push(sourceState.reference);
      // Prune dead weak entries periodically rather than scan every registration.
      if (sourceState.dependents.size % 64 === 0) {
        for (const reference of sourceState.dependents) if (!derefAbortWeakRef(reference)) sourceState.dependents.delete(reference);
      }
      sourceState.dependents.add(state.reference);
    }
    return result;
  }
}
for (const constructor of [AbortController, AbortSignal]) {
  Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value:constructor.name, configurable:true});
}
Object.assign(globalThis, {AbortController, AbortSignal});
