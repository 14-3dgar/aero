  // Dedicated workers. A worker's global scope is a realm of this agent
  // (realm.rs createWorkerRealm) whose bootstrap sees N.isWorker(): it keeps
  // only the globals workers expose and gains postMessage, close and
  // importScripts. Workers run on the page's event loop, one task at a time
  // like any realm, so they add concurrency but not parallelism. Messages
  // are structured clones (messaging.js) delivered as posted-message tasks.
  // Classic scripts only: a module worker runs its script as a classic one.
  // References: https://html.spec.whatwg.org/#workers,
  // https://html.spec.whatwg.org/#worker-processing-model.
  const workerStates = K.table('workers');
  const workerState = worker => {
    const state = workerStates.get(worker);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const scriptFetch = globalThis.fetch;
  const workerErrorEvent = (target, init) => {
    const event = new ErrorEvent('error', {cancelable: true, ...init});
    dispatchEventInternal(target, event, true);
    return eventState(event).canceled;
  };
  // Calls from worker realms into this one (the worker's owner).
  // A message is deserialized in the realm that receives it (the worker
  // cloned it in its own when it posted it).
  realm.workerMessage = (worker, message, ports) => postTask(POSTED_MESSAGE_SOURCE, () => {
    if (workerState(worker).terminated) return;
    const data = cloneMessage(message);
    dispatchEventInternal(worker, new MessageEvent('message', {data, ports}), true);
  });
  realm.workerError = (worker, init) => postTask(POSTED_MESSAGE_SOURCE, () => {
    if (workerState(worker).terminated) return;
    if (!workerErrorEvent(worker, init)) call('reportError', 0, `Uncaught (in worker) ${init.message}`);
  });
  const failWorker = worker => postTask(POSTED_MESSAGE_SOURCE, () => {
    if (!workerState(worker).terminated) dispatchEventInternal(worker, new Event('error', {cancelable: true}), true);
  });
  const startWorker = (worker, url) => {
    const state = workerState(worker);
    scriptFetch(url).then(response => {
      if (!response.ok) throw new TypeError(`worker script ${url} answered ${response.status}`);
      return response.text();
    }).then(source => {
      if (state.terminated) return;
      const index = N.createWorkerRealm(url);
      const record = K.realms[index];
      state.realm = record;
      record.workerStart(worker, realm, state.name, source, url);
      for (const {data, ports} of state.queue.splice(0)) record.workerDeliver(data, ports);
    }).catch(() => failWorker(worker));
  };
  class Worker extends EventTarget {
    constructor(scriptURL, options = {}) {
      if (!arguments.length) throw new TypeError("Failed to construct 'Worker': 1 argument required");
      super();
      let url;
      try { url = new URL(String(scriptURL), N.baseUrl() ?? undefined); } catch (_) {
        throw new DOMException(`Failed to construct 'Worker': invalid URL '${scriptURL}'`, 'SyntaxError');
      }
      // Same-origin scripts, blob: URLs of this origin and data: URLs.
      if (url.protocol !== 'data:' && url.origin !== N.origin()) {
        throw new DOMException(`Failed to construct 'Worker': '${url.href}' is not same-origin`, 'SecurityError');
      }
      const name = options !== null && typeof options === 'object' && options.name !== undefined ? String(options.name) : '';
      workerStates.set(this, {realm: null, queue: [], terminated: false, name});
      startWorker(this, url.href);
    }
    postMessage(message, transfer = []) {
      const state = workerState(this);
      const ports = transferPorts(transfer, undefined);
      const data = cloneMessage(message);
      if (state.terminated) return;
      if (state.realm === null) state.queue.push({data, ports});
      else state.realm.workerDeliver(data, ports);
    }
    terminate() {
      const state = workerState(this);
      if (state.terminated) return;
      state.terminated = true;
      state.queue.length = 0;
      if (state.realm !== null && !state.realm.discarded) state.realm.workerClose();
    }
  }
  Object.defineProperties(Worker.prototype, handlerDescriptors(['message', 'messageerror', 'error'], worker => { workerState(worker); return worker; }));
  Object.defineProperty(Worker.prototype, Symbol.toStringTag, {value: 'Worker', configurable: true});
  Object.defineProperty(globalThis, 'Worker', {value: Worker, writable: true, configurable: true});

  if (N.isWorker()) {
    // The worker's side: its global scope, the owner's messages and errors.
    let owner = null, ownerRealm = null, closing = false, workerName = '', workerURL = '';
    const evalScript = globalThis.eval;
    class WorkerGlobalScope extends EventTarget {
      constructor() { throw new TypeError('Illegal constructor'); }
    }
    class DedicatedWorkerGlobalScope extends WorkerGlobalScope {
      constructor() { throw new TypeError('Illegal constructor'); }
    }
    // Operations on the global accept an undefined this (a bare call).
    const scopeThis = object => {
      if (object !== globalThis && object !== undefined && object !== null) throw new TypeError('Illegal invocation');
      return globalThis;
    };
    const locationURL = () => new URL(workerURL);
    class WorkerLocation {
      constructor() { throw new TypeError('Illegal constructor'); }
      get href() { return locationURL().href; }
      get origin() { return locationURL().origin; }
      get protocol() { return locationURL().protocol; }
      get host() { return locationURL().host; }
      get hostname() { return locationURL().hostname; }
      get port() { return locationURL().port; }
      get pathname() { return locationURL().pathname; }
      get search() { return locationURL().search; }
      get hash() { return locationURL().hash; }
      toString() { return locationURL().href; }
    }
    const workerLocation = Object.create(WorkerLocation.prototype);
    for (const [constructor, tag] of [[WorkerGlobalScope, 'WorkerGlobalScope'],
      [DedicatedWorkerGlobalScope, 'DedicatedWorkerGlobalScope'], [WorkerLocation, 'WorkerLocation']]) {
      Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: tag, configurable: true});
    }
    // Globals a dedicated worker exposes (engine builtins stay as they are).
    const exposed = new Set(['self', 'location', 'navigator', 'console', 'performance', 'crypto', 'origin',
      'isSecureContext', 'crossOriginIsolated', 'setTimeout', 'setInterval', 'clearTimeout', 'clearInterval',
      'queueMicrotask', 'requestAnimationFrame', 'cancelAnimationFrame', 'structuredClone', 'reportError', 'atob',
      'btoa', 'fetch', 'Request', 'Response', 'Headers', 'AbortController', 'AbortSignal', 'XMLHttpRequest',
      'XMLHttpRequestEventTarget', 'XMLHttpRequestUpload', 'FormData', 'URL', 'URLSearchParams', 'Blob', 'File',
      'FileReader', 'FileList', 'TextEncoder', 'TextDecoder', 'Crypto', 'CryptoKey', 'SubtleCrypto', 'Performance',
      'PerformanceEntry', 'PerformanceMark', 'PerformanceMeasure', 'EventTarget', 'Event', 'ErrorEvent',
      'MessageEvent', 'MessageChannel', 'MessagePort', 'CustomEvent', 'ProgressEvent', 'PromiseRejectionEvent',
      'DOMException', 'ImageData', 'Worker', 'Navigator', 'scheduler', 'Scheduler', 'TaskController',
      'TaskSignal', 'TaskPriorityChangeEvent', 'onerror', 'onmessage', 'onmessageerror', 'onunhandledrejection',
      'onrejectionhandled', 'onlanguagechange', 'ononline', 'onoffline', 'DOMPoint', 'DOMPointReadOnly',
      'DOMMatrix', 'DOMMatrixReadOnly', 'DOMRect', 'DOMRectReadOnly', 'DOMQuad', 'FontFace', 'IdleDeadline',
      'ReadableStream', 'ReadableStreamDefaultReader', 'ReadableStreamBYOBReader', 'ReadableStreamDefaultController',
      'ReadableByteStreamController', 'WritableStream', 'WritableStreamDefaultWriter', 'WritableStreamDefaultController',
      'TransformStream', 'TransformStreamDefaultController', 'CountQueuingStrategy', 'ByteLengthQueuingStrategy',
      'TextEncoderStream', 'TextDecoderStream']);
    for (const key of Reflect.ownKeys(globalThis)) {
      if (typeof key !== 'string' || engineGlobals.has(key) || exposed.has(key)) continue;
      const descriptor = Reflect.getOwnPropertyDescriptor(globalThis, key);
      if (descriptor?.configurable) delete globalThis[key];
    }
    // window.onmessage and friends were own accessors: keep them, but the
    // global's prototype chain is the worker's.
    Object.setPrototypeOf(globalThis, DedicatedWorkerGlobalScope.prototype);
    Object.defineProperties(globalThis, {
      self: {get() { return globalThis; }, set(value) {
        Object.defineProperty(globalThis, 'self', {value, writable: true, enumerable: true, configurable: true});
      }, enumerable: true, configurable: true},
      location: {get() { return workerLocation; }, enumerable: true, configurable: true},
      name: {get() { return workerName; }, enumerable: true, configurable: true},
      WorkerGlobalScope: {value: WorkerGlobalScope, writable: true, configurable: true},
      DedicatedWorkerGlobalScope: {value: DedicatedWorkerGlobalScope, writable: true, configurable: true},
      WorkerLocation: {value: WorkerLocation, writable: true, configurable: true},
    });
    Object.defineProperties(DedicatedWorkerGlobalScope.prototype, {
      postMessage: {value: function postMessage(message, transfer = []) {
        scopeThis(this);
        const ports = transferPorts(transfer, undefined);
        const data = cloneMessage(message);
        if (closing || ownerRealm === null || ownerRealm.discarded) return;
        ownerRealm.workerMessage(owner, data, ports);
      }, writable: true, enumerable: true, configurable: true},
      close: {value: function close() { scopeThis(this); realm.workerClose(); }, writable: true, enumerable: true, configurable: true},
    });
    // The source of a script for importScripts: a blob: URL of this agent, a
    // data: URL, or an http(s) URL fetched while the worker waits; null
    // when it cannot be loaded.
    const scriptSource = url => {
      if (/^https?:/i.test(url)) return N.fetchBlocking(url);
      return localScript(url);
    };
    const localScript = url => {
      if (url.startsWith('blob:')) {
        const blob = K.stores.get('blob')?.get(url.replace(/#.*$/, ''));
        return blob === undefined ? null : new TextDecoder().decode(blobState(blob).bytes);
      }
      const data = /^data:([^,]*),(.*)$/s.exec(url);
      if (data === null) return null;
      if (/;base64$/i.test(data[1])) {
        const binary = atob(decodeURIComponent(data[2]));
        return new TextDecoder().decode(Uint8Array.from(binary, character => character.charCodeAt(0)));
      }
      return decodeURIComponent(data[2]);
    };
    Object.defineProperty(WorkerGlobalScope.prototype, 'importScripts', {value: function importScripts(...urls) {
      scopeThis(this);
      // Every script loads before any runs.
      const sources = urls.map(input => {
        const url = new URL(String(input), workerURL).href;
        let source = null, reason = '';
        try { source = scriptSource(url); } catch (error) { reason = `: ${error?.message ?? error}`; }
        if (source === null) throw new DOMException(`Failed to load '${url}'${reason}`, 'NetworkError');
        return source;
      });
      for (const source of sources) evalScript(source);
    }, writable: true, enumerable: true, configurable: true});
    // Uncaught exceptions go to the global's onerror, then to the Worker.
    reportException = error => {
      let filename = '', lineno = 0, colno = 0;
      if (error !== null && typeof error === 'object') {
        try {
          if (typeof error.fileName === 'string') filename = error.fileName;
          lineno = Number(error.lineNumber) || 0; colno = Number(error.columnNumber) || 0;
        } catch (_) {}
      }
      if (dispatchError(error, filename, lineno, colno) || closing || ownerRealm === null || ownerRealm.discarded) return;
      ownerRealm.workerError(owner, {message: errorMessage(error), filename, lineno, colno});
    };
    realm.workerDeliver = (message, ports) => postTask(POSTED_MESSAGE_SOURCE, () => {
      if (!closing) dispatchEventInternal(globalThis, new MessageEvent('message', {data: cloneMessage(message), ports}), true);
    });
    realm.workerClose = () => {
      if (closing) return;
      closing = true;
      // Tasks already queued are dropped with the realm's other callbacks;
      // the realm and its document go once its code returned.
      postTask(POSTED_MESSAGE_SOURCE, () => {});
      discardRealm(realm.index);
      N.workerClosed();
    };
    realm.workerStart = (worker, parentRecord, name, source, url) => {
      owner = worker; ownerRealm = parentRecord; workerName = name; workerURL = url;
      globalThis[Symbol.for('aero.lifecycle')].blank();
      postTask(POSTED_MESSAGE_SOURCE, () => {
        try { evalScript(source); } catch (error) { reportException(error); }
      });
    };
  }
