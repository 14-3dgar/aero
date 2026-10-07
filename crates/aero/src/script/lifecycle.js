  // Document lifecycle and timer/animation-frame task sources on a virtual clock.
  // The host drives it after parsing: parsed() -> DOMContentLoaded, loaded() -> load,
  // then runNextTask() until no task is due. Virtual time keeps rendering deterministic.
  // References: https://html.spec.whatwg.org/#the-end and #timers.
  let readyState = 'loading', clock = 0, nextHandle = 1;
  const tasks = new Map();
  const frames = new Map();
  let frameBatch = [], frameTimestamp = 0, frameDue = null;
  const reportException = error => {
    let message = 'unprintable task exception';
    try { message = String(error); } catch (_) {}
    call('reportError', 0, message);
  };
  const refreshClock = () => { clock = Math.max(clock, call('taskClock')); };
  const publishTimers = () => {
    let due = Infinity;
    for (const task of tasks.values()) due = Math.min(due, task.due);
    call('taskState', 0, clock, Number.isFinite(due) ? due : null);
  };
  const addTimer = (callback, delay, args, repeat, clearable = true) => {
    refreshClock();
    const handle = nextHandle++;
    delay = Math.max(0, Number(delay) || 0);
    tasks.set(handle, {callback, args, due: clock + delay, delay, repeat, clearable, order: handle});
    publishTimers();
    return handle;
  };
  scheduleAbortTimeout = (callback, delay) => addTimer(callback, delay, [], false, false);
  const clearTimer = handle => {
    handle = Number(handle);
    if (tasks.get(handle)?.clearable) { tasks.delete(handle); publishTimers(); }
  };
  const validCallback = callback => {
    // String callbacks (eval) are not supported.
    if (typeof callback !== 'function') throw new TypeError('timer callback must be a function');
    return callback;
  };
  Object.assign(globalThis, {
    setTimeout: (callback, delay = 0, ...args) => addTimer(validCallback(callback), delay, args, false),
    setInterval: (callback, delay = 0, ...args) => addTimer(validCallback(callback), delay, args, true),
    clearTimeout: clearTimer,
    clearInterval: clearTimer,
    requestAnimationFrame: callback => {
      refreshClock();
      const handle = nextHandle++;
      frames.set(handle, validCallback(callback));
      if (frameDue === null && !frameBatch.length) frameDue = Math.ceil((clock + 1e-9) / FRAME) * FRAME;
      return handle;
    },
    cancelAnimationFrame: handle => { frames.delete(Number(handle)); if (!frames.size) frameDue = null; },
    queueMicrotask: callback => { Promise.resolve().then(validCallback(callback)).catch(reportException); },
  });
  Object.defineProperty(globalThis, 'performance', {value: Object.freeze({now: () => call('taskClock'), timeOrigin: Date.now()}), configurable: true});
  Object.defineProperty(Document.prototype, 'readyState', {get() { return readyState; }, configurable: true});
  const fire = (target, type, bubbles) => target.dispatchEvent(new Event(type, {bubbles, cancelable: false}));
  const FRAME = 1000 / 60;
  const lifecycle = {
    interactive() {
      if (readyState !== 'loading') return;
      readyState = 'interactive';
      fire(document, 'readystatechange', false);
    },
    parsed() {
      lifecycle.interactive();
      fire(document, 'DOMContentLoaded', true);
    },
    scriptEvent(handle, type) { fire(wrap(handle), type, false); },
    loaded() {
      readyState = 'complete';
      fire(document, 'readystatechange', false);
      fire(globalThis, 'load', false);
    },
    // The host drains individual tasks with a microtask checkpoint after each.
    advanceClock(now) {
      if (!Number.isFinite(now)) throw new TypeError('invalid frame timestamp');
      clock = Math.max(clock, now);
      publishTimers();
    },
    /// Runs the earliest due task (timer or animation frame) whose time is within `horizon` ms.
    runNextTask(horizon) {
      // Live resource sessions observe elapsed document time. Explicit virtual
      // horizons still determine deterministic non-I/O harness task execution.
      clock = Math.max(clock, Math.min(horizon, call('taskClock')));
      // One callback per host task/checkpoint, preserving the frame's snapshot.
      while (frameBatch.length) {
        const handle = frameBatch.shift(), callback = frames.get(handle);
        if (!callback) continue;
        frames.delete(handle);
        try { callback(frameTimestamp); } catch (error) { reportException(error); }
        return true;
      }
      let next = null;
      for (const [handle, task] of tasks) {
        if (!next || task.due < next[1].due || (task.due === next[1].due && task.order < next[1].order)) next = [handle, task];
      }
      if (!frames.size) frameDue = null;
      if (frames.size && frameDue === null) frameDue = Math.ceil((clock + 1e-9) / FRAME) * FRAME;
      const frameTime = frameDue;
      if (frames.size && (!next || frameTime <= next[1].due)) {
        if (frameTime > horizon) return false;
        clock = Math.max(clock, frameTime);
        frameTimestamp = clock;
        frameDue = null;
        publishTimers();
        frameBatch = [...frames.keys()];
        return lifecycle.runNextTask(horizon);
      }
      if (!next || next[1].due > horizon) return false;
      const [handle, task] = next;
      clock = Math.max(clock, task.due);
      if (task.repeat) {
        task.due = clock + Math.max(task.delay, 1);
        task.order = nextHandle++;
      } else {
        tasks.delete(handle);
      }
      publishTimers();
      try { task.callback(...task.args); } catch (error) { reportException(error); }
      return true;
    },
  };
  Object.defineProperty(globalThis, Symbol.for('aero.lifecycle'), {value: lifecycle});
