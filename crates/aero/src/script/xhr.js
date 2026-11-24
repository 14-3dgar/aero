  // XMLHttpRequest over the fetch() machinery (fetch.js): requests go to the
  // browser as page requests (CORS mode, credentials 'include' with
  // withCredentials, else 'same-origin'), and the completion task runs the
  // readyState and progress events. Only asynchronous requests: a
  // synchronous send() cannot block on the loader, so it throws a
  // NetworkError. FormData bodies are not supported (as in fetch.js), and a
  // Document body is sent as its element's markup.
  // Reference: https://xhr.spec.whatwg.org/
  const XHR_TOKEN = Symbol('xhr');
  const xhrStates = K.table('xhrs');
  const xhrState = object => {
    const state = xhrStates.get(object);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const XHR_EVENTS = ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend'];
  class XMLHttpRequestEventTarget extends EventTarget {
    constructor(token = undefined) {
      if (token !== XHR_TOKEN) throw new TypeError('Illegal constructor');
      super();
    }
  }
  for (const type of XHR_EVENTS) {
    Object.defineProperty(XMLHttpRequestEventTarget.prototype, `on${type}`, {
      get() { return getEventHandler(this, type); },
      set(value) { setEventHandler(this, type, value); },
      enumerable: true, configurable: true,
    });
  }
  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}
  const xhrTimers = {set: setTimeout, clear: clearTimeout};
  const XHR_FORBIDDEN_METHODS = ['CONNECT', 'TRACE', 'TRACK'];
  const XHR_NORMALIZED_METHODS = ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT'];
  const xhrFire = (target, type, progress = null) => {
    const event = progress === null ? new Event(type) : new ProgressEvent(type, progress);
    dispatchEventInternal(target, event, true);
  };
  const xhrReadyState = (xhr, state, value) => {
    state.readyState = value;
    xhrFire(xhr, 'readystatechange');
  };
  // The response's MIME type: overrideMimeType() wins over Content-Type.
  const xhrMime = state => (state.overrideMime ?? xhrHeader(state, 'content-type') ?? 'text/xml').split(';')[0].trim().toLowerCase();
  const xhrHeader = (state, name) => {
    name = name.toLowerCase();
    const values = state.responseHeaders.filter(([key]) => key === name).map(([, value]) => value);
    return values.length ? values.join(', ') : null;
  };
  const xhrBytes = state => {
    if (state.bytes === null) state.bytes = state.latin1 === undefined ? utf8Encode(state.text) : Uint8Array.from(state.latin1, c => c.charCodeAt(0));
    return state.bytes;
  };
  const xhrText = state => state.text.charCodeAt(0) === 0xFEFF ? state.text.slice(1) : state.text;
  const xhrDocument = state => {
    if (state.document !== undefined) return state.document;
    const mime = xhrMime(state);
    const html = mime === 'text/html', xml = mime === 'text/xml' || mime === 'application/xml' || mime.endsWith('+xml');
    // With responseType '', only XML responses become documents.
    if (!(xml || (html && state.responseType === 'document'))) return state.document = null;
    try { state.document = new DOMParser().parseFromString(xhrText(state), html ? 'text/html' : 'application/xml'); }
    catch { state.document = null; }
    return state.document;
  };
  // Ends a request that failed (network error, abort, timeout).
  const xhrFail = (xhr, state, type) => {
    state.id = null;
    if (state.timer !== null) { xhrTimers.clear(state.timer); state.timer = null; }
    const sent = state.send;
    state.send = false;
    state.failed = true;
    Object.assign(state, {status: 0, statusText: '', responseHeaders: [], text: '', latin1: undefined, bytes: null, document: undefined});
    if (!sent && type === 'abort') return;
    xhrReadyState(xhr, state, 4);
    if (state.uploading) {
      state.uploading = false;
      for (const event of [type, 'loadend']) xhrFire(state.upload, event, {loaded: 0, total: 0, lengthComputable: false});
    }
    for (const event of [type, 'loadend']) xhrFire(xhr, event, {loaded: 0, total: 0, lengthComputable: false});
  };
  const xhrDeliver = (xhr, state, result) => {
    if (state.timer !== null) { xhrTimers.clear(state.timer); state.timer = null; }
    state.id = null;
    if (result === null) { xhrFail(xhr, state, 'error'); return; }
    const [url, type, status, statusText, , headers, text, latin1] = result;
    if (type === 'opaque' || type === 'opaqueredirect') { xhrFail(xhr, state, 'error'); return; }
    if (state.uploading) {
      state.uploading = false;
      const size = state.uploadSize;
      for (const event of ['progress', 'load', 'loadend']) xhrFire(state.upload, event, {loaded: size, total: size, lengthComputable: true});
    }
    Object.assign(state, {responseURL: url.replace(/#.*$/, ''), status: Number(status), statusText,
      responseHeaders: JSON.parse(headers).map(([name, value]) => [name.toLowerCase(), value]),
      text: state.method === 'HEAD' ? '' : text, latin1: state.method === 'HEAD' ? undefined : latin1, bytes: null, document: undefined});
    xhrReadyState(xhr, state, 2);
    if (state.readyState !== 2 || state.id !== null) return;
    const loaded = state.latin1 === undefined ? xhrBytes(state).length : state.latin1.length;
    const length = Number(xhrHeader(state, 'content-length'));
    const progress = {loaded, total: Number.isFinite(length) && length > 0 ? length : 0, lengthComputable: Number.isFinite(length) && length > 0};
    xhrReadyState(xhr, state, 3);
    if (state.readyState !== 3 || state.id !== null) return;
    xhrFire(xhr, 'progress', progress);
    state.send = false;
    xhrReadyState(xhr, state, 4);
    xhrFire(xhr, 'load', progress);
    xhrFire(xhr, 'loadend', progress);
  };
  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super(XHR_TOKEN);
      xhrStates.set(this, {readyState: 0, method: 'GET', url: null, async: true, requestHeaders: [], send: false, failed: false,
        id: null, timer: null, timeout: 0, withCredentials: false, responseType: '', overrideMime: null,
        upload: new XMLHttpRequestUpload(XHR_TOKEN), uploading: false, uploadSize: 0,
        status: 0, statusText: '', responseURL: '', responseHeaders: [], text: '', latin1: undefined, bytes: null, document: undefined});
    }
    get readyState() { return xhrState(this).readyState; }
    get upload() { return xhrState(this).upload; }
    get onreadystatechange() { xhrState(this); return getEventHandler(this, 'readystatechange'); }
    set onreadystatechange(value) { xhrState(this); setEventHandler(this, 'readystatechange', value); }
    open(method, url, async = true, username = null, password = null) {
      const state = xhrState(this);
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required`);
      method = `${method}`;
      if (!HTTP_TOKEN.test(method)) throw new DOMException(`'${method}' is not a valid HTTP method.`, 'SyntaxError');
      const upper = method.toUpperCase();
      if (XHR_FORBIDDEN_METHODS.includes(upper)) throw new DOMException(`'${method}' HTTP method is unsupported.`, 'SecurityError');
      const record = N.urlParse(`${url}`, N.baseUrl());
      if (record === null) throw new DOMException(`Invalid URL '${url}'`, 'SyntaxError');
      if (state.id !== null) { N.fetchCancel(state.id); fetches.delete(state.id); }
      if (state.timer !== null) { xhrTimers.clear(state.timer); state.timer = null; }
      Object.assign(state, {method: XHR_NORMALIZED_METHODS.includes(upper) ? upper : method, url: record[0], async: arguments.length < 3 || !!async,
        requestHeaders: [], send: false, failed: false, id: null, uploading: false,
        status: 0, statusText: '', responseURL: '', responseHeaders: [], text: '', latin1: undefined, bytes: null, document: undefined});
      if (state.readyState !== 1) xhrReadyState(this, state, 1);
    }
    setRequestHeader(name, value) {
      const state = xhrState(this);
      if (state.readyState !== 1 || state.send) throw new DOMException('The object\'s state must be OPENED.', 'InvalidStateError');
      name = headerName(name);
      value = `${value}`.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
      const existing = state.requestHeaders.find(([key]) => key.toLowerCase() === name.toLowerCase());
      if (existing) existing[1] += `, ${value}`;
      else state.requestHeaders.push([name, value]);
    }
    get timeout() { return xhrState(this).timeout; }
    set timeout(value) { xhrState(this).timeout = Number(value) >>> 0; }
    get withCredentials() { return xhrState(this).withCredentials; }
    set withCredentials(value) {
      const state = xhrState(this);
      if (state.readyState > 1 || state.send) throw new DOMException('The value may only be set while the state is UNSENT or OPENED.', 'InvalidStateError');
      state.withCredentials = !!value;
    }
    send(body = null) {
      const state = xhrState(this);
      if (state.readyState !== 1 || state.send) throw new DOMException('The object\'s state must be OPENED.', 'InvalidStateError');
      if (!state.async) throw new DOMException('Synchronous XMLHttpRequest is not supported.', 'NetworkError');
      if (state.method === 'GET' || state.method === 'HEAD') body = null;
      let {body: payload, type} = bodyOf(body, 'XMLHttpRequest');
      if (body !== null && typeof body === 'object' && body.nodeType === 9) {
        payload = {text: body.documentElement?.outerHTML ?? '', bytes: null};
        type = 'application/xml;charset=UTF-8';
      }
      const headers = state.requestHeaders.slice();
      if (payload !== null && type !== null && !headers.some(([key]) => key.toLowerCase() === 'content-type')) headers.push(['Content-Type', type]);
      const bytes = bodyBytes(payload);
      let latin1 = '';
      for (let index = 0; index < bytes.length; index += 8192) latin1 += String.fromCharCode(...bytes.subarray(index, index + 8192));
      state.send = true;
      state.failed = false;
      state.uploading = payload !== null;
      state.uploadSize = bytes.length;
      xhrFire(this, 'loadstart', {loaded: 0, total: 0, lengthComputable: false});
      if (state.uploading) xhrFire(state.upload, 'loadstart', {loaded: 0, total: bytes.length, lengthComputable: true});
      if (!state.send || state.readyState !== 1) return;
      let id;
      try {
        id = /^https?:/i.test(state.url)
          ? N.fetchStart(state.url, state.method, JSON.stringify(headers), latin1, 'cors', state.withCredentials ? 'include' : 'same-origin', 'follow')
          : state.method === 'GET' ? N.fetchStart(state.url) : null;
      } catch { id = null; }
      if (id === null) { Promise.resolve().then(() => { if (state.send) xhrFail(this, state, 'error'); }); return; }
      state.id = id;
      fetches.set(id, {deliver: result => xhrDeliver(this, state, result)});
      if (state.timeout > 0) {
        state.timer = xhrTimers.set(() => {
          state.timer = null;
          if (state.id === null) return;
          N.fetchCancel(state.id);
          fetches.delete(state.id);
          xhrFail(this, state, 'timeout');
        }, state.timeout);
      }
    }
    abort() {
      const state = xhrState(this);
      if (state.id !== null) { N.fetchCancel(state.id); fetches.delete(state.id); }
      if ((state.readyState === 1 && state.send) || state.readyState === 2 || state.readyState === 3) xhrFail(this, state, 'abort');
      if (state.readyState === 4) { state.readyState = 0; state.send = false; }
    }
    get responseURL() { return xhrState(this).responseURL; }
    get status() { return xhrState(this).status; }
    get statusText() { return xhrState(this).statusText; }
    getResponseHeader(name) {
      const state = xhrState(this);
      return state.readyState < 2 || state.failed ? null : xhrHeader(state, `${name}`);
    }
    getAllResponseHeaders() {
      const state = xhrState(this);
      if (state.readyState < 2 || state.failed) return '';
      const names = [...new Set(state.responseHeaders.map(([name]) => name))].sort();
      return names.map(name => `${name}: ${xhrHeader(state, name)}\r\n`).join('');
    }
    overrideMimeType(mime) {
      const state = xhrState(this);
      if (state.readyState === 3 || state.readyState === 4) throw new DOMException('The object\'s state must not be LOADING or DONE.', 'InvalidStateError');
      state.overrideMime = `${mime}`;
    }
    get responseType() { return xhrState(this).responseType; }
    set responseType(value) {
      const state = xhrState(this);
      value = `${value}`;
      if (!['', 'arraybuffer', 'blob', 'document', 'json', 'text'].includes(value)) return;
      if (state.readyState === 3 || state.readyState === 4) throw new DOMException('The response type cannot be set when the state is LOADING or DONE.', 'InvalidStateError');
      state.responseType = value;
    }
    get responseText() {
      const state = xhrState(this);
      if (state.responseType !== '' && state.responseType !== 'text') throw new DOMException(`The value is only accessible if the object's 'responseType' is '' or 'text' (was '${state.responseType}').`, 'InvalidStateError');
      return state.readyState < 3 ? '' : xhrText(state);
    }
    get responseXML() {
      const state = xhrState(this);
      if (state.responseType !== '' && state.responseType !== 'document') throw new DOMException(`The value is only accessible if the object's 'responseType' is '' or 'document' (was '${state.responseType}').`, 'InvalidStateError');
      return state.readyState === 4 && !state.failed ? xhrDocument(state) : null;
    }
    get response() {
      const state = xhrState(this);
      if (state.responseType === '' || state.responseType === 'text') return state.readyState < 3 ? '' : xhrText(state);
      if (state.readyState !== 4 || state.failed) return null;
      switch (state.responseType) {
        case 'json': try { return JSON.parse(xhrText(state)); } catch { return null; }
        case 'arraybuffer': return xhrBytes(state).slice().buffer;
        case 'blob': {
          const blob = Object.create(Blob.prototype);
          blobs.set(blob, {bytes: xhrBytes(state).slice(), type: state.overrideMime ?? xhrHeader(state, 'content-type') ?? ''});
          return blob;
        }
        case 'document': return xhrDocument(state);
      }
      return null;
    }
  }
  for (const [name, value] of Object.entries({UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4})) {
    Object.defineProperty(XMLHttpRequest, name, {value, enumerable: true});
    Object.defineProperty(XMLHttpRequest.prototype, name, {value, enumerable: true});
  }
  for (const constructor of [XMLHttpRequestEventTarget, XMLHttpRequestUpload, XMLHttpRequest]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {XMLHttpRequest, XMLHttpRequestEventTarget, XMLHttpRequestUpload});
