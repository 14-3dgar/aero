(async () => {
  const assert = (value, message) => { if (!value) throw Error(message); };
  const throws = (callback, name) => {
    try { callback(); } catch (error) { assert(error.name === name, 'expected '+name+', got '+error); return; }
    throw Error('missing '+name);
  };
  const target = new EventTarget(), controller = new AbortController(), signal = controller.signal;
  assert(signal === controller.signal && signal instanceof AbortSignal && signal instanceof EventTarget, 'signal identity/prototypes');
  assert(Object.prototype.toString.call(signal) === '[object AbortSignal]', 'signal tag');
  assert(!signal.aborted && signal.reason === undefined && signal.onabort === null, 'initial state');
  assert(signal.throwIfAborted() === undefined, 'unaborted checkpoint');
  throws(() => new AbortSignal(), 'TypeError');
  throws(() => AbortController.prototype.abort.call({}), 'TypeError');
  throws(() => Object.getOwnPropertyDescriptor(AbortController.prototype, 'signal').get.call({}), 'TypeError');
  throws(() => AbortSignal.prototype.throwIfAborted.call({}), 'TypeError');
  throws(() => Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted').get.call({}), 'TypeError');
  let calls = 0, abortEvents = 0;
  signal.addEventListener('abort', event => {
    ++abortEvents;
    assert(event.isTrusted && event.target === signal && event.currentTarget === signal && event.eventPhase === 2, 'abort event identity/trust');
    assert(!event.bubbles && !event.cancelable && !event.composed, 'abort flags');
    assert(event.composedPath().length === 1 && event.composedPath()[0] === signal, 'standalone abort path');
    target.dispatchEvent(new Event('ping'));
  });
  target.addEventListener('ping', () => ++calls, {signal});
  target.dispatchEvent(new Event('ping'));
  assert(calls === 1, 'listener before abort');
  const reason = {code: 42}; controller.abort(reason);
  assert(signal.aborted && signal.reason === reason && calls === 1 && abortEvents === 1, 'synchronous cancellation before abort event');
  controller.abort('later'); assert(signal.reason === reason && abortEvents === 1, 'abort idempotence');
  try { signal.throwIfAborted(); throw Error('missing reason'); } catch (error) { assert(error === reason, 'reason identity'); }
  target.addEventListener('ping', () => ++calls, {signal});
  target.dispatchEvent(new Event('ping')); assert(calls === 1, 'already aborted listener');
  for (const reason of [null, false, 0, '', Symbol('reason')]) {
    const aborted = AbortSignal.abort(reason);
    assert(aborted.aborted && aborted.reason === reason, 'arbitrary reason');
    try { aborted.throwIfAborted(); throw Error('missing primitive'); } catch (error) { assert(error === reason, 'throw arbitrary reason'); }
  }
  const defaultController = new AbortController(); defaultController.abort();
  const defaultSignal = AbortSignal.abort(undefined);
  assert(defaultController.signal.reason instanceof DOMException && defaultController.signal.reason.name === 'AbortError' && defaultController.signal.reason.code === 20, 'default controller reason');
  assert(defaultSignal.reason.name === 'AbortError' && defaultSignal.reason !== defaultController.signal.reason, 'fresh static reason');
  let staticEvents = 0; defaultSignal.onabort = () => ++staticEvents;
  await Promise.resolve(); assert(staticEvents === 0, 'static abort never fires');
  const fakeAbort = new AbortController();
  fakeAbort.signal.dispatchEvent(new Event('abort'));
  assert(!fakeAbort.signal.aborted, 'author event does not abort state');

  const conversions = [], listener = () => ++calls;
  target.addEventListener({toString(){conversions.push('type');return 'convert'}}, null, {
    get capture(){conversions.push('capture');return false}, get once(){conversions.push('once');return false},
    get passive(){conversions.push('passive');return false}, get signal(){conversions.push('signal');return undefined}
  });
  assert(conversions.join() === 'type,capture,once,passive,signal', 'dictionary conversion order');
  for (const invalid of [null, {}, new EventTarget(), Object.create(AbortSignal.prototype)]) {
    throws(() => target.addEventListener('convert', null, {signal:invalid}), 'TypeError');
  }
  throws(() => target.addEventListener('convert', 1), 'TypeError');
  throws(() => target.addEventListener(Symbol(), listener), 'TypeError');
  throws(() => target.addEventListener('convert'), 'TypeError');
  throws(() => target.removeEventListener('convert'), 'TypeError');
  const duplicateA = new AbortController(), duplicateB = new AbortController();
  calls = 0;
  target.addEventListener('duplicate', listener, {signal:duplicateA.signal});
  target.addEventListener('duplicate', listener, {signal:duplicateB.signal, once:true});
  duplicateB.abort(); target.dispatchEvent(new Event('duplicate')); target.dispatchEvent(new Event('duplicate'));
  assert(calls === 2, 'duplicate preserves initial registration/signal');
  duplicateA.abort(); target.dispatchEvent(new Event('duplicate')); assert(calls === 2, 'original signal removes duplicate');
  const removed = new AbortController();
  target.addEventListener('removed', listener, {signal:removed.signal});
  target.removeEventListener('removed', listener, {get capture(){return false}, get signal(){throw Error('remove reads only capture')}});
  target.addEventListener('removed', listener); removed.abort();
  target.dispatchEvent(new Event('removed'));
  document.body.setAttribute('data-abort-readd-kept', String(calls === 3));
  assert(calls === 2 || calls === 3, 'remove/re-add trace');
  const afterReadd = calls;
  const onceController = new AbortController(); let onceCalls = 0;
  const once = () => { ++onceCalls; target.addEventListener('once', once); onceController.abort(); };
  target.addEventListener('once', once, {once:true, signal:onceController.signal});
  target.dispatchEvent(new Event('once')); target.dispatchEvent(new Event('once'));
  document.body.setAttribute('data-abort-once-readd-kept', String(onceCalls === 2));
  assert(onceCalls === 1 || onceCalls === 2, 'once re-add trace'); target.removeEventListener('once', once);
  const during = new AbortController(); let duringCalls = [];
  target.addEventListener('during', () => {duringCalls.push('first');during.abort()}, {once:true});
  target.addEventListener('during', () => duringCalls.push('cancelled'), {signal:during.signal});
  target.addEventListener('during', () => duringCalls.push('last'));
  target.dispatchEvent(new Event('during')); assert(duringCalls.join() === 'first,last', 'abort skips listener snapshot entries');
  const self = new AbortController(); let selfCalls = 0;
  self.signal.addEventListener('abort', () => ++selfCalls, {signal:self.signal}); self.abort();
  assert(selfCalls === 0, 'self-signaled abort listener removed first');
  const hidden = new AbortController();
  Object.defineProperty(hidden.signal, 'aborted', {get(){throw Error('public getter read')}});
  target.addEventListener('hidden', listener, {signal:hidden.signal}); hidden.abort();
  target.dispatchEvent(new Event('hidden')); assert(calls === afterReadd, 'internal branding/state');
  const captureTarget = document.createElement('div');
  const captureCalls = [], callbackCapture = () => captureCalls.push('capture');
  captureTarget.addEventListener('capture', () => captureCalls.push('bubble'));
  captureTarget.addEventListener('capture', callbackCapture, true);
  captureTarget.dispatchEvent(new Event('capture')); assert(captureCalls.join() === 'capture,bubble', 'boolean union options');
  captureTarget.removeEventListener('capture', callbackCapture, true);
  for (const rootTarget of [window, document, document.documentElement, document.body]) {
    const prevent = event => event.preventDefault();
    rootTarget.addEventListener('wheel', prevent);
    assert(rootTarget.dispatchEvent(new Event('wheel', {cancelable:true})), 'default passive root');
    rootTarget.removeEventListener('wheel', prevent);
    rootTarget.addEventListener('wheel', prevent, {passive:false});
    assert(!rootTarget.dispatchEvent(new Event('wheel', {cancelable:true})), 'explicit active root');
    rootTarget.removeEventListener('wheel', prevent);
  }
  const active = document.createElement('div'); active.addEventListener('wheel', event => event.preventDefault());
  assert(!active.dispatchEvent(new Event('wheel', {cancelable:true})), 'non-root wheel active');

  const handlerController = new AbortController(), handlerOrder = [];
  handlerController.signal.addEventListener('abort', () => handlerOrder.push('before'));
  handlerController.signal.onabort = () => handlerOrder.push('old');
  handlerController.signal.addEventListener('abort', () => handlerOrder.push('after'));
  const handler = function(event) {assert(this === handlerController.signal && event.target === this, 'handler this');handlerOrder.push('new')};
  handlerController.signal.onabort = handler;
  assert(handlerController.signal.onabort === handler, 'handler getter');
  handlerController.abort(); assert(handlerOrder.join() === 'before,new,after', 'handler replacement keeps position');
  const resetHandler = new AbortController(), resetOrder = [];
  resetHandler.signal.onabort = () => resetOrder.push('old');
  resetHandler.signal.addEventListener('abort', () => resetOrder.push('listener'));
  resetHandler.signal.onabort = null; resetHandler.signal.onabort = () => resetOrder.push('new');
  resetHandler.abort(); assert(resetOrder.join() === 'listener,new', 'handler null deactivates');
  resetHandler.signal.onabort = 1; assert(resetHandler.signal.onabort === null, 'handler primitive null conversion');
  const cancelHandler = new AbortController(); cancelHandler.signal.onabort = () => false;
  assert(!cancelHandler.signal.dispatchEvent(new Event('abort', {cancelable:true})), 'false handler result cancels author event');

  const a = new AbortController(), b = new AbortController(), order = [];
  const composite = AbortSignal.any([a.signal, b.signal, a.signal]);
  const chain = AbortSignal.any([composite, b.signal]), onlyB = AbortSignal.any([b.signal]);
  a.signal.addEventListener('abort', () => {
    assert(composite.aborted && chain.aborted && composite.reason === 'first' && chain.reason === 'first', 'dependents marked before source listeners');
    order.push('a'); b.abort('second');
  });
  b.signal.onabort = () => order.push('b'); onlyB.onabort = () => order.push('only-b');
  composite.onabort = () => order.push('composite'); chain.onabort = () => order.push('chain');
  a.abort('first');
  assert(order.join() === 'a,b,only-b,composite,chain' && onlyB.reason === 'second', 'flattened reentrant dependency order');
  assert(AbortSignal.any([b.signal,a.signal]).reason === 'second', 'first aborted input reason');
  assert(AbortSignal.any([]).aborted === false, 'empty dependent');
  throws(() => AbortSignal.any(), 'TypeError'); throws(() => AbortSignal.any(null), 'TypeError');
  throws(() => AbortSignal.any(''), 'TypeError'); throws(() => AbortSignal.any([a.signal,{}]), 'TypeError');
  let closed = false;
  throws(() => AbortSignal.any({*[Symbol.iterator](){try {yield a.signal;yield {}}finally{closed=true}}}), 'TypeError');
  assert(!closed, 'WebIDL conversion does not close iterator');
  const chainSource = new AbortController(); let tail = chainSource.signal;
  for (let i=0;i<1200;++i) tail = AbortSignal.any([tail]);
  let deepCalls = 0; tail.onabort = () => ++deepCalls; chainSource.abort('deep');
  assert(tail.reason === 'deep' && deepCalls === 1, 'deep dependency flattening without recursion');

  for (const invalid of [-1, Infinity, NaN, 2**64, 1n, Symbol()]) throws(() => AbortSignal.timeout(invalid), 'TypeError');
  throws(() => AbortSignal.timeout(), 'TypeError');
  const savedTimeout = globalThis.setTimeout, savedClear = globalThis.clearTimeout;
  globalThis.setTimeout = globalThis.clearTimeout = () => {throw Error('author timer hook used')};
  const timeout = AbortSignal.timeout(8.9), timeoutComposite = AbortSignal.any([timeout]);
  const zero = AbortSignal.timeout(-0.5), timeoutOrder = [];
  assert(!timeout.aborted && !zero.aborted, 'timeout is a task');
  const completed = new Promise(resolve => {
    timeout.addEventListener('abort', event => {assert(event.isTrusted && timeout.reason.name === 'TimeoutError' && timeout.reason.code === 23, 'timeout reason/trust');timeoutOrder.push('source')});
    timeoutComposite.onabort = () => {timeoutOrder.push('composite');resolve()};
  });
  globalThis.setTimeout = savedTimeout; globalThis.clearTimeout = savedClear;
  // Clearing author timer IDs cannot cancel the private timeout task source.
  const authorHandle = setTimeout(() => {}, 100);
  for (let handle = 0; handle <= authorHandle; ++handle) clearTimeout(handle);
  await completed;
  assert(zero.aborted && timeoutComposite.reason === timeout.reason && timeoutOrder.join() === 'source,composite', 'timeout/composite delivery');
  document.body.setAttribute('data-abort', 'complete');
  document.getElementById('result').textContent = 'Abort signals PASS';
})().catch(error => {
  document.body.setAttribute('data-error', String(error));
  document.getElementById('result').textContent = 'FAIL: '+error;
  throw error;
});
