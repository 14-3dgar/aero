  // Cross-context messaging within this agent: MessageChannel/MessagePort,
  // window.postMessage and structuredClone. Messages are structured clones
  // (SpiderMonkey's native clone) delivered as posted-message tasks.
  // Transferred ports keep their identity (one agent, no serialization) and
  // other transferables are copied, not detached.
  // References: https://html.spec.whatwg.org/#web-messaging,
  // https://html.spec.whatwg.org/#structured-data.
  const cloneMessage = value => {
    try { return N.clone(value); } catch (error) {
      throw new DOMException(String(error?.message ?? error), 'DataCloneError');
    }
  };
  class MessageEvent extends Event {
    #data; #origin; #lastEventId; #source; #ports;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('MessageEvent requires a type');
      super(type, eventInitDict);
      const init = eventInitDict ?? {};
      this.#data = init.data === undefined ? null : init.data;
      this.#origin = init.origin === undefined ? '' : String(init.origin);
      this.#lastEventId = init.lastEventId === undefined ? '' : String(init.lastEventId);
      this.#source = init.source ?? null;
      this.#ports = Object.freeze(init.ports === undefined ? [] : Array.from(init.ports, port => { portState(port); return port; }));
    }
    get data() { return this.#data; }
    get origin() { return this.#origin; }
    get lastEventId() { return this.#lastEventId; }
    get source() { return this.#source; }
    get ports() { return this.#ports; }
  }
  const portStates = K.table('ports');
  const portState = port => {
    const state = portStates.get(port);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const newPort = () => {
    const port = Object.create(MessagePort.prototype);
    registerTarget(port);
    portStates.set(port, {entangled: null, queue: [], started: false, closed: false});
    return port;
  };
  // The ports listed in a transfer argument (a sequence, or {transfer}).
  const transferPorts = (transfer, source) => {
    if (transfer === undefined || transfer === null) return [];
    const list = Array.isArray(transfer) || typeof transfer[Symbol.iterator] === 'function' ? Array.from(transfer) : Array.from(transfer.transfer ?? []);
    const ports = [];
    for (const item of list) {
      if (!portStates.has(item)) continue;
      if (item === source) throw new DOMException('A port cannot transfer itself', 'DataCloneError');
      if (ports.includes(item)) throw new DOMException('A port is listed twice', 'DataCloneError');
      ports.push(item);
    }
    return ports;
  };
  const dispatchMessage = (port, data, ports) => postTask(POSTED_MESSAGE_SOURCE, () => {
    if (portState(port).closed) return;
    dispatchEventInternal(port, new MessageEvent('message', {data, ports}), true);
  });
  const startPort = port => {
    const state = portState(port);
    if (state.started) return;
    state.started = true;
    for (const {data, ports} of state.queue.splice(0)) dispatchMessage(port, data, ports);
  };
  class MessagePort extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    postMessage(message, transfer = []) {
      const state = portState(this);
      const ports = transferPorts(transfer, this);
      const data = cloneMessage(message);
      const target = state.entangled;
      if (target === null || state.closed) return;
      const peer = portState(target);
      if (peer.started) dispatchMessage(target, data, ports);
      else peer.queue.push({data, ports});
    }
    start() { startPort(this); }
    close() {
      const state = portState(this);
      state.closed = true;
      if (state.entangled) portState(state.entangled).entangled = null;
      state.entangled = null;
    }
    get onmessage() { portState(this); return getEventHandler(this, 'message'); }
    set onmessage(value) {
      portState(this);
      setEventHandler(this, 'message', value);
      // Setting onmessage implicitly starts the port's message queue.
      startPort(this);
    }
    get onmessageerror() { portState(this); return getEventHandler(this, 'messageerror'); }
    set onmessageerror(value) { portState(this); setEventHandler(this, 'messageerror', value); }
  }
  class MessageChannel {
    #port1; #port2;
    constructor() {
      const port1 = newPort(), port2 = newPort();
      portState(port1).entangled = port2;
      portState(port2).entangled = port1;
      this.#port1 = port1; this.#port2 = port2;
    }
    get port1() { return this.#port1; }
    get port2() { return this.#port2; }
  }
  for (const constructor of [MessageEvent, MessagePort, MessageChannel]) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {MessageEvent, MessagePort, MessageChannel});
  // window.postMessage(message, targetOrigin, transfer) or (message,
  // {targetOrigin, transfer}), at this realm's window. The incumbent realm
  // (the caller's) gives the event its origin and source, as seen from
  // this realm; targetOrigin '/' is the caller's origin.
  const postMessage = N.withIncumbent(function (incumbent, ...args) {
    let [message, targetOrigin, transfer = []] = args;
    if (!args.length) throw new TypeError('postMessage requires a message');
    const caller = (incumbent >= 0 ? K.realms[incumbent] : undefined) ?? realm;
    const origin = caller.origin?.() ?? N.origin();
    if (targetOrigin !== null && typeof targetOrigin === 'object') {
      transfer = targetOrigin.transfer ?? [];
      targetOrigin = targetOrigin.targetOrigin === undefined ? '/' : String(targetOrigin.targetOrigin);
    } else {
      if (args.length < 2) throw new TypeError('postMessage requires a target origin');
      targetOrigin = String(targetOrigin);
    }
    if (targetOrigin === '/') targetOrigin = origin;
    else if (targetOrigin !== '*') {
      targetOrigin = N.origin(targetOrigin);
      if (targetOrigin === null) throw new DOMException('Invalid target origin', 'SyntaxError');
    }
    const ports = transferPorts(transfer, undefined);
    const data = cloneMessage(message);
    if (targetOrigin !== '*' && targetOrigin !== N.origin()) return;
    postTask(POSTED_MESSAGE_SOURCE, () => {
      if (realm.discarded) return;
      const source = caller.discarded ? null : realm.viewWindow?.(caller) ?? caller.global;
      dispatchEventInternal(globalThis, new MessageEvent('message', {data, origin, source, ports}), true);
    });
  }, 'postMessage', 1);
  Object.defineProperties(globalThis, {
    structuredClone: {value: function structuredClone(value, options = {}) {
      if (!arguments.length) throw new TypeError('structuredClone requires a value');
      transferPorts(options?.transfer, undefined);
      return cloneMessage(value);
    }, writable: true, configurable: true},
    postMessage: {value: postMessage, writable: true, configurable: true, enumerable: true},
  });
  // Cross-origin window objects post through the original (window.js).
  realm.postMessage = postMessage;
