  // WebSocket over the browser's sockets (net/sockets.rs). Each operation is
  // a page request (`socketRequest`) answered in a networking task: open,
  // send (one ordered batch in flight per socket, the closing handshake
  // queued after the messages) and poll, which the socket repeats on a
  // timer, sooner while messages flow, to take the messages the browser
  // queued. Closing during the handshake fails the connection.
  // Reference: https://websockets.spec.whatwg.org/
  const socketStates = K.table('websockets');
  const socketState = object => {
    const state = socketStates.get(object);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const socketTimers = {set: setTimeout, clear: clearTimeout};
  // Poll delays (ms): right after traffic, and the most while idle.
  const SOCKET_BUSY_POLL = 16, SOCKET_IDLE_POLL = 250;
  class CloseEvent extends Event {
    #wasClean; #code; #reason;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('CloseEvent requires a type');
      super(type, eventInitDict);
      const init = eventInitDict ?? {};
      this.#wasClean = !!init.wasClean;
      this.#code = init.code === undefined ? 0 : Number(init.code) & 0xFFFF;
      this.#reason = init.reason === undefined ? '' : usv(init.reason);
    }
    get wasClean() { return this.#wasClean; }
    get code() { return this.#code; }
    get reason() { return this.#reason; }
  }
  // Sends a socket operation to the browser; `deliver` gets its JSON answer
  // (null when it failed).
  const socketRequest = (access, deliver) => {
    const id = N.socketRequest(JSON.stringify(access));
    fetches.set(id, {deliver: result => {
      let answer = null;
      if (result !== null) try { answer = JSON.parse(result[6]); } catch (_) {}
      deliver(answer);
    }});
  };
  const socketFire = (socket, event) => dispatchEventInternal(socket, event, true);
  const socketClosed = (socket, state, code, reason, clean) => {
    if (state.readyState === 3) return;
    state.readyState = 3;
    if (state.timer !== null) { socketTimers.clear(state.timer); state.timer = null; }
    if (!clean) socketFire(socket, new Event('error'));
    socketFire(socket, new CloseEvent('close', {wasClean: clean, code, reason}));
  };
  // Polls after `delay` unless a poll is in flight (its answer schedules).
  const socketSchedule = (socket, state, delay) => {
    if (state.polling || state.readyState === 3) return;
    if (state.timer !== null) socketTimers.clear(state.timer);
    state.delay = delay;
    state.timer = socketTimers.set(() => socketPoll(socket, state), delay);
  };
  const socketBytes = data => {
    const binary = atob(data), bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; ++index) bytes[index] = binary.charCodeAt(index);
    return bytes;
  };
  const socketPoll = (socket, state) => {
    state.timer = null;
    if (state.readyState === 3) return;
    state.polling = true;
    socketRequest({op: 'poll', id: state.id}, answer => {
      state.polling = false;
      if (state.readyState === 3) return;
      if (answer === null) { socketClosed(socket, state, 1006, '', false); return; }
      let busy = false;
      for (const event of answer.events) {
        if (event.kind === 'closed') { socketClosed(socket, state, event.code, event.reason, event.clean); return; }
        busy = true;
        // Messages after close() are dropped.
        if (state.readyState !== 1) continue;
        let data = event.data;
        if (event.kind === 'binary') {
          const bytes = socketBytes(data);
          if (state.binaryType === 'arraybuffer') data = bytes.buffer;
          else {
            data = Object.create(Blob.prototype);
            blobs.set(data, {bytes, type: ''});
          }
        }
        socketFire(socket, new MessageEvent('message', {data, origin: state.origin}));
        if (state.readyState === 3) return;
      }
      socketSchedule(socket, state, busy ? SOCKET_BUSY_POLL : Math.min(state.delay * 2, SOCKET_IDLE_POLL));
    });
  };
  // Sends the queued frames, one batch at a time.
  const socketFlush = (socket, state) => {
    if (state.sending || !state.outbox.length || state.id === null) return;
    const frames = state.outbox.splice(0);
    const size = frames.reduce((total, frame) => total + (frame.size ?? 0), 0);
    state.sending = true;
    socketRequest({op: 'send', id: state.id, frames: frames.map(({size, ...frame}) => frame)}, () => {
      state.sending = false;
      state.bufferedAmount = Math.max(0, state.bufferedAmount - size);
      socketFlush(socket, state);
    });
    // An answer is likely soon.
    socketSchedule(socket, state, SOCKET_BUSY_POLL);
  };
  const SOCKET_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  class WebSocket extends EventTarget {
    constructor(url, protocols = []) {
      if (!arguments.length) throw new TypeError("Failed to construct 'WebSocket': 1 argument required");
      super();
      const base = globalThis.document?.baseURI ?? globalThis.location?.href;
      let parsed;
      try { parsed = new URL(usv(url), base); } catch (_) {
        throw new DOMException(`Failed to construct 'WebSocket': The URL '${url}' is invalid.`, 'SyntaxError');
      }
      if (parsed.protocol === 'http:') parsed.protocol = 'ws:';
      else if (parsed.protocol === 'https:') parsed.protocol = 'wss:';
      if (parsed.protocol !== 'ws:' && parsed.protocol !== 'wss:') {
        throw new DOMException(`Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '${parsed.protocol}' is not allowed.`, 'SyntaxError');
      }
      if (parsed.hash !== '' || parsed.href.endsWith('#')) {
        throw new DOMException("Failed to construct 'WebSocket': The URL contains a fragment identifier.", 'SyntaxError');
      }
      const offered = typeof protocols === 'string' ? [protocols] : Array.from(protocols ?? [], String);
      for (const [index, protocol] of offered.entries()) {
        if (!SOCKET_TOKEN.test(protocol) || offered.indexOf(protocol) !== index) {
          throw new DOMException(`Failed to construct 'WebSocket': The subprotocol '${protocol}' is invalid.`, 'SyntaxError');
        }
      }
      const state = {url: parsed.href, origin: parsed.origin, readyState: 0, id: null, protocol: '', extensions: '',
        binaryType: 'blob', bufferedAmount: 0, outbox: [], sending: false, polling: false, timer: null,
        delay: SOCKET_BUSY_POLL, failed: false};
      socketStates.set(this, state);
      let id;
      try {
        socketRequest({op: 'open', url: parsed.href, protocols: offered}, answer => {
          if (answer !== null && state.failed) {
            // close() during the handshake: drop the connection.
            state.id = answer.id;
            state.outbox = [{kind: 'close', code: null, reason: ''}];
            socketFlush(this, state);
          }
          if (answer === null || state.failed) { socketClosed(this, state, 1006, '', false); return; }
          Object.assign(state, {id: answer.id, protocol: answer.protocol, extensions: answer.extensions, readyState: 1});
          socketFire(this, new Event('open'));
          socketFlush(this, state);
          socketSchedule(this, state, SOCKET_BUSY_POLL);
        });
      } catch (error) {
        throw new DOMException(`Failed to construct 'WebSocket': ${error?.message ?? error}`, 'SyntaxError');
      }
    }
    get url() { return socketState(this).url; }
    get readyState() { return socketState(this).readyState; }
    get bufferedAmount() { return socketState(this).bufferedAmount; }
    get extensions() { return socketState(this).extensions; }
    get protocol() { return socketState(this).protocol; }
    get binaryType() { return socketState(this).binaryType; }
    set binaryType(value) {
      const state = socketState(this);
      if (value === 'blob' || value === 'arraybuffer') state.binaryType = value;
    }
    send(data) {
      const state = socketState(this);
      if (!arguments.length) throw new TypeError("Failed to execute 'send' on 'WebSocket': 1 argument required");
      if (state.readyState === 0) throw new DOMException("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 'InvalidStateError');
      let frame;
      if (data instanceof Blob) {
        frame = {kind: 'binary', bytes: blobState(data).bytes};
      } else if (ArrayBuffer.isView(data)) {
        frame = {kind: 'binary', bytes: new Uint8Array(data.buffer, data.byteOffset, data.byteLength)};
      } else if (isArrayBuffer(data)) {
        frame = {kind: 'binary', bytes: new Uint8Array(data)};
      } else {
        const text = usv(data);
        frame = {kind: 'text', data: text, size: utf8Encode(text).length};
      }
      if (frame.bytes !== undefined) {
        let binary = '';
        for (let index = 0; index < frame.bytes.length; index += 8192) binary += String.fromCharCode(...frame.bytes.subarray(index, index + 8192));
        frame = {kind: 'binary', data: btoa(binary), size: frame.bytes.length};
      }
      state.bufferedAmount += frame.size;
      // After close() the data only counts as buffered.
      if (state.readyState !== 1) return;
      state.outbox.push(frame);
      socketFlush(this, state);
    }
    close(code = undefined, reason = undefined) {
      const state = socketState(this);
      if (code !== undefined) {
        code = Number(code) & 0xFFFF;
        if (code !== 1000 && (code < 3000 || code > 4999)) {
          throw new DOMException(`Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. ${code} is neither.`, 'InvalidAccessError');
        }
      }
      reason = reason === undefined ? '' : usv(reason);
      if (utf8Encode(reason).length > 123) {
        throw new DOMException("Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.", 'SyntaxError');
      }
      if (state.readyState >= 2) return;
      if (state.readyState === 0) { state.failed = true; state.readyState = 2; return; }
      state.readyState = 2;
      state.outbox.push({kind: 'close', code: code ?? null, reason});
      socketFlush(this, state);
    }
  }
  for (const type of ['open', 'message', 'error', 'close']) {
    Object.defineProperty(WebSocket.prototype, `on${type}`, {
      get() { return getEventHandler(this, type); },
      set(value) { setEventHandler(this, type, value); },
      enumerable: true, configurable: true,
    });
  }
  for (const [name, value] of Object.entries({CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3})) {
    Object.defineProperty(WebSocket, name, {value, enumerable: true});
    Object.defineProperty(WebSocket.prototype, name, {value, enumerable: true});
  }
  for (const constructor of [WebSocket, CloseEvent]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {WebSocket, CloseEvent});
