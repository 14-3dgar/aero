  // The Fetch API: fetch(), Headers, Request and Response. Requests go out
  // through the agent's resource loader: http(s) requests go to the browser
  // process with their method, headers, body and modes, which applies CORS
  // and reports status and headers (net/script_fetch.rs); data: URLs, file:
  // URLs of the realm's origin and blob: URLs (this agent's Blob store)
  // answer locally. Bodies are whole buffers, or a ReadableStream given as
  // the body (read to its end before use); `body` exposes a buffer as a
  // byte stream (streams.js).
  // Reference: https://fetch.spec.whatwg.org/
  const headerStates = K.table('headers'), requestStates = K.table('requests'), responseStates = K.table('responses');
  const abortAny = AbortSignal.any;
  const HTTP_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const headerName = name => {
    name = `${name}`;
    if (!HTTP_TOKEN.test(name)) throw new TypeError(`'${name}' is not a valid HTTP header name`);
    return name.toLowerCase();
  };
  const headerValue = value => {
    value = `${value}`.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
    if (/[\0\r\n]/.test(value)) throw new TypeError(`'${value}' is not a valid HTTP header value`);
    return value;
  };
  const headerState = headers => {
    const state = headerStates.get(headers);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const mutableHeaders = headers => {
    const state = headerState(headers);
    if (state.guard === 'immutable') throw new TypeError('Headers are immutable');
    return state;
  };
  // Header guards: script cannot set forbidden request headers on a Request
  // or Set-Cookie on a Response; such writes are silently ignored.
  const FORBIDDEN_REQUEST_HEADERS = new Set(['accept-charset', 'accept-encoding', 'access-control-request-headers',
    'access-control-request-method', 'connection', 'content-length', 'cookie', 'cookie2', 'date', 'dnt', 'expect', 'host',
    'keep-alive', 'origin', 'referer', 'set-cookie', 'te', 'trailer', 'transfer-encoding', 'upgrade', 'via']);
  const METHOD_OVERRIDES = ['x-http-method', 'x-http-method-override', 'x-method-override'];
  const forbiddenRequestHeader = (name, value) => FORBIDDEN_REQUEST_HEADERS.has(name) || name.startsWith('proxy-') ||
    name.startsWith('sec-') || (METHOD_OVERRIDES.includes(name) && value.split(',').some(method => /^(connect|trace|track)$/i.test(method.trim())));
  const guarded = (state, name, value) => (state.guard === 'request' && forbiddenRequestHeader(name, value)) ||
    (state.guard === 'response' && (name === 'set-cookie' || name === 'set-cookie2'));
  const appendHeader = (state, name, value) => {
    name = headerName(name); value = headerValue(value);
    if (!guarded(state, name, value)) state.list.push([name, value]);
  };
  const required = (method, count, given) => {
    if (given < count) throw new TypeError(`Failed to execute '${method}' on 'Headers': ${count} argument${count > 1 ? 's' : ''} required, but only ${given} present`);
  };
  const fillHeaders = (state, init) => {
    if (init === null || (typeof init !== 'object' && typeof init !== 'function')) throw new TypeError('Headers init must be an object');
    if (headerStates.has(init)) { for (const [name, value] of headerStates.get(init).list) appendHeader(state, name, value); return; }
    if (typeof init[Symbol.iterator] === 'function') {
      for (const pair of init) {
        const entry = Array.from(pair);
        if (entry.length !== 2) throw new TypeError('Header pairs must have a name and a value');
        appendHeader(state, entry[0], entry[1]);
      }
      return;
    }
    for (const key of Reflect.ownKeys(init)) {
      const descriptor = Reflect.getOwnPropertyDescriptor(init, key);
      if (descriptor === undefined || !descriptor.enumerable) continue;
      if (typeof key === 'symbol') throw new TypeError('Header names must be strings');
      appendHeader(state, key, init[key]);
    }
  };
  const getHeader = (state, name) => {
    const values = state.list.filter(entry => entry[0] === name).map(entry => entry[1]);
    return values.length ? values.join(', ') : null;
  };
  const setHeader = (state, name, value) => {
    const index = state.list.findIndex(entry => entry[0] === name);
    if (index < 0) { state.list.push([name, value]); return; }
    state.list[index][1] = value;
    state.list = state.list.filter((entry, at) => at <= index || entry[0] !== name);
  };
  // The sort-and-combine view iteration uses; set-cookie values stay apart.
  const sortedHeaders = state => {
    const names = [...new Set(state.list.map(entry => entry[0]))].sort((a, b) => a < b ? -1 : a > b ? 1 : 0), pairs = [];
    for (const name of names) {
      if (name === 'set-cookie') { for (const entry of state.list) if (entry[0] === name) pairs.push([name, entry[1]]); }
      else pairs.push([name, getHeader(state, name)]);
    }
    return pairs;
  };
  const newHeaders = (list, guard) => {
    const headers = Object.create(Headers.prototype);
    headerStates.set(headers, {list: list.map(entry => [entry[0], entry[1]]), guard});
    return headers;
  };
  class Headers {
    constructor(init = undefined) {
      const state = {list: [], guard: 'none'};
      if (init !== undefined) fillHeaders(state, init);
      headerStates.set(this, state);
    }
    append(name, value) { headerState(this); required('append', 2, arguments.length); appendHeader(mutableHeaders(this), name, value); }
    delete(name) {
      headerState(this); required('delete', 1, arguments.length);
      name = headerName(name);
      const state = mutableHeaders(this);
      if (guarded(state, name, '')) return;
      state.list = state.list.filter(entry => entry[0] !== name);
    }
    get(name) { const state = headerState(this); required('get', 1, arguments.length); return getHeader(state, headerName(name)); }
    getSetCookie() { return headerState(this).list.filter(entry => entry[0] === 'set-cookie').map(entry => entry[1]); }
    has(name) { const state = headerState(this); required('has', 1, arguments.length); name = headerName(name); return state.list.some(entry => entry[0] === name); }
    set(name, value) {
      headerState(this); required('set', 2, arguments.length);
      name = headerName(name); value = headerValue(value);
      const state = mutableHeaders(this);
      if (!guarded(state, name, value)) setHeader(state, name, value);
    }
    forEach(callback, thisArg = undefined) {
      const state = headerState(this);
      required('forEach', 1, arguments.length);
      if (typeof callback !== 'function') throw new TypeError('Headers.forEach requires a function');
      // Live over the sorted list, by index, like the iterators.
      for (let index = 0; ; ++index) {
        const pairs = sortedHeaders(state);
        if (index >= pairs.length) break;
        Reflect.apply(callback, thisArg, [pairs[index][1], pairs[index][0], this]);
      }
    }
    entries() { return headersIterator(this, 'key+value'); }
    keys() { return headersIterator(this, 'key'); }
    values() { return headersIterator(this, 'value'); }
  }
  // WebIDL pair iterators: live over the sorted and combined list, by index.
  const headersIteratorStates = K.table('headersIterators');
  const HeadersIteratorPrototype = Object.create(Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())), {
    next: {value: function next() {
      const state = headersIteratorStates.get(this);
      if (!state) throw new TypeError('Illegal invocation');
      const pairs = sortedHeaders(headerState(state.headers));
      if (state.index >= pairs.length) return {value: undefined, done: true};
      const [name, value] = pairs[state.index++];
      return {value: state.kind === 'key' ? name : state.kind === 'value' ? value : [name, value], done: false};
    }, writable: true, enumerable: true, configurable: true},
    [Symbol.toStringTag]: {value: 'Headers Iterator', configurable: true},
  });
  const headersIterator = (headers, kind) => {
    headerState(headers);
    const iterator = Object.create(HeadersIteratorPrototype);
    headersIteratorStates.set(iterator, {headers, kind, index: 0});
    return iterator;
  };
  Object.defineProperty(Headers.prototype, Symbol.iterator, {value: Headers.prototype.entries, writable: true, configurable: true});

  // Bodies: {text, bytes} with at least one set (`text` is exactly the bytes
  // when both come from a UTF-8 response), or {stream} for a ReadableStream.
  // A FormData body as multipart/form-data.
  // Reference: https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#multipart/form-data-encoding-algorithm
  const formDataTable = K.table('formData');
  const multipart = entries => {
    let boundary = '----AeroFormBoundary';
    for (let i = 0; i < 16; i++) boundary += 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789'[Math.floor(Math.random() * 62)];
    const escape = (text, isName) => (isName ? text.replace(/\r\n?|\n/g, '\r\n') : text)
      .replace(/\n/g, '%0A').replace(/\r/g, '%0D').replace(/"/g, '%22');
    const parts = [];
    let length = 0;
    const push = bytes => { parts.push(bytes); length += bytes.byteLength; };
    for (const [name, value] of entries) {
      let head = `--${boundary}\r\nContent-Disposition: form-data; name="${escape(name, true)}"`;
      if (blobs.has(value)) {
        head += `; filename="${escape(value.name, false)}"\r\nContent-Type: ${value.type || 'application/octet-stream'}\r\n\r\n`;
        push(utf8Encode(head));
        push(blobs.get(value).bytes);
      } else {
        push(utf8Encode(head + '\r\n\r\n' + value.replace(/\r\n?|\n/g, '\r\n')));
      }
      push(utf8Encode('\r\n'));
    }
    push(utf8Encode(`--${boundary}--\r\n`));
    const bytes = new Uint8Array(length);
    let offset = 0;
    for (const part of parts) { bytes.set(part, offset); offset += part.byteLength; }
    return {body: {text: null, bytes}, type: `multipart/form-data; boundary=${boundary}`};
  };
  const bodyOf = (init, owner) => {
    if (init === null || init === undefined) return {body: null, type: null};
    if (readableStates.has(init)) {
      const stream = readableStates.get(init);
      if (stream.reader !== null || stream.disturbed) throw new TypeError(`${owner} body stream is locked or disturbed`);
      return {body: {text: null, bytes: null, stream: init}, type: null};
    }
    if (typeof init === 'string') return {body: {text: usv(init), bytes: null}, type: 'text/plain;charset=UTF-8'};
    if (blobs.has(init)) { const blob = blobs.get(init); return {body: {text: null, bytes: blob.bytes.slice()}, type: blob.type || null}; }
    if (isArrayBuffer(init)) return {body: {text: null, bytes: new Uint8Array(init.slice(0))}, type: null};
    if (ArrayBuffer.isView(init)) return {body: {text: null, bytes: new Uint8Array(init.buffer.slice(init.byteOffset, init.byteOffset + init.byteLength))}, type: null};
    if (paramStates.has(init)) return {body: {text: `${init}`, bytes: null}, type: 'application/x-www-form-urlencoded;charset=UTF-8'};
    if (formDataTable.has(init)) return multipart(formDataTable.get(init));
    return {body: {text: usv(init), bytes: null}, type: 'text/plain;charset=UTF-8'};
  };
  const bodyText = body => {
    if (body === null) return '';
    if (body.text !== null) return body.text.charCodeAt(0) === 0xFEFF ? body.text.slice(1) : body.text;
    return new TextDecoder().decode(body.bytes);
  };
  const bodyBytes = body => {
    if (body === null) return new Uint8Array(0);
    if (body.stream) throw new TypeError('A stream body cannot be sent here');
    return body.bytes !== null ? body.bytes.slice() : utf8Encode(body.text);
  };
  // A stream body is teed: the original keeps one branch.
  const cloneBody = body => {
    if (body === null) return null;
    if (body.stream) {
      const [kept, copy] = body.stream.tee();
      body.stream = kept;
      return {text: null, bytes: null, stream: copy};
    }
    return {text: body.text, bytes: body.bytes === null ? null : body.bytes.slice()};
  };
  // Every byte of a stream body (its chunks must be Uint8Arrays).
  const streamBytes = stream => readAll(stream).then(chunks => {
    let length = 0;
    for (const chunk of chunks) {
      if (!(chunk instanceof Uint8Array)) throw new TypeError('A body stream chunk is not a Uint8Array');
      length += chunk.byteLength;
    }
    const bytes = new Uint8Array(length);
    let offset = 0;
    for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
    return bytes;
  });
  const streamUsed = body => body?.stream ? readableStates.get(body.stream).disturbed || readableStates.get(body.stream).reader !== null : false;
  // "Unusable" (clone refuses): consumed, or its body stream (a stream body,
  // or the lazy `body` stream of a buffered one) is disturbed or locked.
  const unusable = state => state.used || streamUsed(state.body) ||
    (state.stream !== undefined && (readableStates.get(state.stream).disturbed || readableStates.get(state.stream).reader !== null));
  // The consume body algorithm over a Request or Response state.
  // A fetched body stays tied to the fetch's signal until it is read: an
  // abort meanwhile errors it, and reading it rejects with the abort reason.
  // `state.abort` is shared by a response and its clones.
  const watchAbort = (state, signal) => {
    const watch = {signal, readers: 1, aborted: false, reason: undefined, algorithm: null};
    watch.algorithm = () => { watch.aborted = true; watch.reason = signal.reason; };
    addAbortAlgorithm(signal, watch.algorithm);
    state.abort = watch;
  };
  const releaseAbort = state => {
    const watch = state.abort;
    if (!watch) return;
    state.abort = null;
    if (--watch.readers === 0) removeAbortAlgorithm(watch.signal, watch.algorithm);
  };
  const consume = (state, convert) => {
    if (state.used || streamUsed(state.body)) return Promise.reject(new TypeError('Body has already been consumed'));
    if (state.body !== null) state.used = true;
    const body = state.body, watch = state.abort;
    releaseAbort(state);
    if (body?.stream) {
      // The stream stays the body (disturbed now), as in the standard.
      return streamBytes(body.stream).then(bytes => convert({text: null, bytes}, state));
    }
    state.body = body === null ? null : {text: null, bytes: new Uint8Array(0)};
    if (watch?.aborted) return Promise.reject(watch.reason);
    return Promise.resolve().then(() => convert(body, state));
  };
  // `body`: the stream body, or a byte stream that consumes the buffer on
  // its first read.
  const bodyStream = state => {
    if (state.body === null) return null;
    if (state.body.stream) return state.body.stream;
    if (state.stream === undefined) {
      state.stream = new ReadableStream({type: 'bytes', pull: controller => consume(state, bodyBytes).then(bytes => {
        if (bytes.byteLength) controller.enqueue(bytes);
        controller.close();
      })});
    }
    return state.stream;
  };
  const blobOf = (body, state) => {
    const blob = Object.create(Blob.prototype);
    const type = getHeader(headerStates.get(state.headers), 'content-type') ?? '';
    blobs.set(blob, {bytes: bodyBytes(body), type: /^[\x20-\x7E]*$/.test(type) ? type.toLowerCase() : ''});
    return blob;
  };
  const bodyMethods = (constructor, stateOf) => {
    Object.defineProperties(constructor.prototype, Object.getOwnPropertyDescriptors({
      get body() { return bodyStream(stateOf(this)); },
      get bodyUsed() {
        const state = stateOf(this);
        return state.used || streamUsed(state.body) || (state.stream !== undefined && readableStates.get(state.stream).disturbed);
      },
      text() { return consume(stateOf(this), bodyText); },
      json() { return consume(stateOf(this), body => JSON.parse(bodyText(body))); },
      arrayBuffer() { return consume(stateOf(this), body => bodyBytes(body).buffer); },
      bytes() { return consume(stateOf(this), bodyBytes); },
      blob() { return consume(stateOf(this), blobOf); },
      formData() { return consume(stateOf(this), () => { throw new TypeError('formData() is not supported'); }); },
    }));
  };

  const requestState = request => {
    const state = requestStates.get(request);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const METHODS = /^(delete|get|head|options|post|put)$/i;
  const requestURL = input => {
    let url;
    try { url = new URL(input, N.baseUrl() ?? undefined); } catch (_) { throw new TypeError(`Failed to construct 'Request': invalid URL '${input}'`); }
    if (url.username || url.password) throw new TypeError(`Failed to construct 'Request': URL includes credentials`);
    return url.href;
  };
  const requestOption = (init, name, values, fallback) => {
    const value = init[name];
    if (value === undefined) return fallback;
    const text = `${value}`;
    if (!values.includes(text)) throw new TypeError(`'${text}' is not a valid value for ${name}`);
    return text;
  };
  class Request {
    constructor(input, init = undefined) {
      if (!arguments.length) throw new TypeError(`Failed to construct 'Request': 1 argument required`);
      if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') throw new TypeError('Request init must be an object');
      init ??= {};
      const source = requestStates.get(input);
      const base = source ?? {url: requestURL(usv(input)), method: 'GET', mode: 'cors', credentials: 'same-origin', cache: 'default',
        redirect: 'follow', referrer: 'about:client', referrerPolicy: '', integrity: '', keepalive: false, signal: null, headers: null, body: null, used: false};
      const initBody = init.body !== undefined && init.body !== null;
      if (source && source.used && !initBody) throw new TypeError(`Failed to construct 'Request': the body has already been consumed`);
      let method = base.method;
      if (init.method !== undefined) {
        method = `${init.method}`;
        if (!HTTP_TOKEN.test(method)) throw new TypeError(`'${method}' is not a valid HTTP method`);
        if (/^(connect|trace|track)$/i.test(method)) throw new TypeError(`'${method}' HTTP method is unsupported`);
        if (METHODS.test(method)) method = method.toUpperCase();
      }
      const headers = newHeaders(base.headers ? headerStates.get(base.headers).list : [], 'request');
      if (init.headers !== undefined) { const state = headerStates.get(headers); state.list = []; fillHeaders(state, init.headers); }
      let body = source ? source.body : null;
      if (initBody) {
        if (method === 'GET' || method === 'HEAD') throw new TypeError(`Failed to construct 'Request': a ${method} request cannot have a body`);
        const extracted = bodyOf(init.body, 'Request');
        body = extracted.body;
        const state = headerStates.get(headers);
        if (extracted.type !== null && getHeader(state, 'content-type') === null) state.list.push(['content-type', extracted.type]);
      } else if (body !== null && (method === 'GET' || method === 'HEAD')) {
        throw new TypeError(`Failed to construct 'Request': a ${method} request cannot have a body`);
      }
      // `signal: null` means no signal, not the input's.
      const signal = init.signal !== undefined ? init.signal : base.signal;
      const mode = requestOption(init, 'mode', ['cors', 'no-cors', 'same-origin', 'navigate'], base.mode);
      if (init.mode !== undefined && mode === 'navigate') throw new TypeError(`Failed to construct 'Request': cannot construct a Request with a RequestInit whose mode member is set as 'navigate'`);
      const state = {
        url: base.url, method, headers, body, used: false, mode,
        credentials: requestOption(init, 'credentials', ['omit', 'same-origin', 'include'], base.credentials),
        cache: requestOption(init, 'cache', ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached'], base.cache),
        redirect: requestOption(init, 'redirect', ['follow', 'error', 'manual'], base.redirect),
        referrer: init.referrer === undefined ? base.referrer : `${init.referrer}` === '' ? '' : requestURL(usv(init.referrer)),
        referrerPolicy: init.referrerPolicy === undefined ? base.referrerPolicy : `${init.referrerPolicy}`,
        integrity: init.integrity === undefined ? base.integrity : `${init.integrity}`,
        keepalive: init.keepalive === undefined ? base.keepalive : !!init.keepalive,
        signal: Reflect.apply(abortAny, AbortSignal, [signal ? [signal] : []]),
      };
      // The new request takes the input's body: the input is now used.
      if (source && !initBody && source.body !== null) {
        state.body = cloneBody(source.body);
        source.used = true;
      }
      requestStates.set(this, state);
    }
    get method() { return requestState(this).method; }
    get url() { return requestState(this).url; }
    get headers() { return requestState(this).headers; }
    get destination() { requestState(this); return ''; }
    get referrer() { return requestState(this).referrer; }
    get referrerPolicy() { return requestState(this).referrerPolicy; }
    get mode() { return requestState(this).mode; }
    get credentials() { return requestState(this).credentials; }
    get cache() { return requestState(this).cache; }
    get redirect() { return requestState(this).redirect; }
    get integrity() { return requestState(this).integrity; }
    get keepalive() { return requestState(this).keepalive; }
    get signal() { return requestState(this).signal; }
    get duplex() { requestState(this); return 'half'; }
    get isReloadNavigation() { requestState(this); return false; }
    get isHistoryNavigation() { requestState(this); return false; }
    clone() {
      const state = requestState(this);
      if (unusable(state)) throw new TypeError(`Failed to execute 'clone' on 'Request': the body has already been consumed`);
      const headers = headerStates.get(state.headers);
      const request = Object.create(Request.prototype);
      // The clone reads its own copy: never the original's lazy body stream.
      requestStates.set(request, {...state, stream: undefined, headers: newHeaders(headers.list, headers.guard), body: cloneBody(state.body),
        signal: Reflect.apply(abortAny, AbortSignal, [[state.signal]])});
      return request;
    }
  }
  bodyMethods(Request, requestState);

  const responseState = response => {
    const state = responseStates.get(response);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const NULL_BODY = [101, 103, 204, 205, 304];
  // WebIDL unsigned short: NaN and infinities become 0, others wrap mod 2^16.
  const unsignedShort = value => {
    const number = Number(value);
    return Number.isFinite(number) ? ((Math.trunc(number) % 65536) + 65536) % 65536 : 0;
  };
  const newResponse = state => {
    const response = Object.create(Response.prototype);
    responseStates.set(response, state);
    return response;
  };
  const initResponse = (state, init, extracted) => {
    if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') throw new TypeError('Response init must be an object');
    init ??= {};
    const status = init.status === undefined ? 200 : unsignedShort(init.status);
    if (status < 200 || status > 599) throw new RangeError(`Failed to construct 'Response': the status provided (${init.status}) is outside the range [200, 599]`);
    const statusText = init.statusText === undefined ? '' : `${init.statusText}`;
    if (!/^[\t\x20-\x7E\x80-\xFF]*$/.test(statusText)) throw new TypeError('Invalid statusText');
    state.status = status; state.statusText = statusText;
    const headers = headerStates.get(state.headers);
    if (init.headers !== undefined) fillHeaders(headers, init.headers);
    if (extracted.body !== null) {
      if (NULL_BODY.includes(status)) throw new TypeError(`Response with null body status ${status} cannot have a body`);
      state.body = extracted.body;
      if (extracted.type !== null && getHeader(headers, 'content-type') === null) headers.list.push(['content-type', extracted.type]);
    }
  };
  const baseResponse = guard => ({type: 'default', url: '', redirected: false, status: 200, statusText: '',
    headers: newHeaders([], guard), body: null, used: false});
  class Response {
    constructor(body = null, init = undefined) {
      const state = baseResponse('response');
      initResponse(state, init, bodyOf(body, 'Response'));
      responseStates.set(this, state);
    }
    static error() {
      return newResponse({...baseResponse('immutable'), type: 'error', status: 0});
    }
    static json(data, init = undefined) {
      const text = JSON.stringify(data);
      if (text === undefined) throw new TypeError('Response.json: the data is not JSON-serializable');
      const state = baseResponse('response');
      initResponse(state, init, {body: {text, bytes: null}, type: 'application/json'});
      return newResponse(state);
    }
    static redirect(url, status = 302) {
      const href = requestURL(usv(url));
      status = unsignedShort(status);
      if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError(`Invalid redirect status ${status}`);
      return newResponse({...baseResponse('immutable'), status, headers: newHeaders([['location', href]], 'immutable')});
    }
    get type() { return responseState(this).type; }
    get url() { return responseState(this).url; }
    get redirected() { return responseState(this).redirected; }
    get status() { return responseState(this).status; }
    get ok() { const {status} = responseState(this); return status >= 200 && status <= 299; }
    get statusText() { return responseState(this).statusText; }
    get headers() { return responseState(this).headers; }
    clone() {
      const state = responseState(this);
      if (unusable(state)) throw new TypeError(`Failed to execute 'clone' on 'Response': the body has already been consumed`);
      const headers = headerStates.get(state.headers);
      if (state.abort) ++state.abort.readers;
      // The clone reads its own copy: never the original's lazy body stream.
      return newResponse({...state, stream: undefined, headers: newHeaders(headers.list, headers.guard), body: cloneBody(state.body)});
    }
  }
  bodyMethods(Response, responseState);

  // A fetched response as the browser reported it; opaque ones and HEAD
  // responses have no body.
  const fetchedResponse = ({url, type, status, statusText, redirected, headers}, body, head) => newResponse({type, url,
    redirected, status, statusText, headers: newHeaders(headers, 'immutable'),
    body: head || status === 0 || NULL_BODY.includes(status) ? null : body, used: false, abort: null});
  // Requests in flight in this realm, by fetch id.
  const fetches = new Map();
  const fetch = function fetch(input, init = undefined) {
    return new Promise((resolve, reject) => {
      const request = new Request(input, init), state = requestStates.get(request), signal = state.signal;
      if (signal.aborted) { reject(signal.reason); return; }
      // A stream body is read to its end first, then sent as bytes.
      if (state.body?.stream) {
        streamBytes(state.body.stream).then(bytes => {
          state.body = {text: null, bytes};
          resolve(fetch(request));
        }, reject);
        return;
      }
      const head = state.method === 'HEAD', simple = state.method === 'GET' || head;
      const web = /^https?:/i.test(state.url);
      if (!simple && !web) {
        reject(new TypeError(`Failed to fetch: ${state.method} requests need an http(s) URL`));
        return;
      }
      // A blob: URL answers from this agent's Blob store (GET only), in a
      // networking task like any other response: the request goes out as an
      // empty data: URL and its completion takes this response instead.
      let local = null;
      if (state.url.startsWith('blob:')) {
        const blob = head ? undefined : K.stores.get('blob')?.get(state.url.replace(/#.*$/, ''));
        if (blob === undefined) local = {error: true};
        else {
          const {bytes, type} = blobs.get(blob);
          local = {url: state.url.replace(/#.*$/, ''), bytes: bytes.slice(),
            headers: [['content-length', `${bytes.length}`], ['content-type', type]]};
        }
      }
      let id;
      try {
        if (!web || local) id = N.fetchStart(local ? 'data:,' : state.url);
        else {
          // Method, headers and body bytes (as code units 0..=255) for the
          // browser, which applies the modes and CORS.
          const bytes = bodyBytes(state.body);
          let latin1 = '';
          for (let index = 0; index < bytes.length; index += 8192) latin1 += String.fromCharCode(...bytes.subarray(index, index + 8192));
          id = N.fetchStart(state.url, state.method, JSON.stringify(headerStates.get(state.headers).list), latin1,
            state.mode, state.credentials, state.redirect);
          if (state.body !== null) state.used = true;
        }
      } catch (error) { reject(new TypeError(error.message)); return; }
      const abort = () => {
        fetches.delete(id);
        N.fetchCancel(id);
        reject(signal.reason);
      };
      addAbortAlgorithm(signal, abort);
      fetches.set(id, {resolve, reject, signal, abort, head, local});
    });
  };
  // WebAssembly's streaming APIs over a whole body: the embedding has no
  // stream consumer, so the response is read first, then compiled off the
  // JS thread by WebAssembly.compile/instantiate.
  // Reference: https://webassembly.github.io/spec/web-api/#streaming-modules
  if (typeof WebAssembly === 'object') {
    const wasmCompile = WebAssembly.compile, wasmInstantiate = WebAssembly.instantiate;
    const wasmBytes = async source => {
      const response = await source;
      if (!(response instanceof Response)) throw new TypeError('WebAssembly: the source must be a Response');
      const type = response.headers.get('content-type');
      if (type === null || type.split(';')[0].trim().toLowerCase() !== 'application/wasm') {
        throw new TypeError(`WebAssembly: Response has unsupported MIME type '${type ?? ''}' expected 'application/wasm'`);
      }
      if (!response.ok) throw new TypeError(`WebAssembly: Response has a failing HTTP status ${response.status}`);
      return response.arrayBuffer();
    };
    Object.defineProperties(WebAssembly, {
      compileStreaming: {value: async function compileStreaming(source) {
        return Reflect.apply(wasmCompile, WebAssembly, [await wasmBytes(source)]);
      }, writable: true, configurable: true},
      instantiateStreaming: {value: async function instantiateStreaming(source, importObject = undefined) {
        return Reflect.apply(wasmInstantiate, WebAssembly, [await wasmBytes(source), importObject]);
      }, writable: true, configurable: true},
    });
  }
  Object.defineProperty(globalThis, Symbol.for('aero.fetch'), {value: Object.freeze({
    // The networking task of fetch `id`: its response arrived (or failed).
    complete(id) {
      const entry = fetches.get(id);
      if (entry === undefined) return;
      fetches.delete(id);
      // An XMLHttpRequest (xhr.js) takes the result itself.
      if (entry.deliver) { entry.deliver(N.fetchTake(id)); return; }
      removeAbortAlgorithm(entry.signal, entry.abort);
      const result = N.fetchTake(id), {local} = entry;
      let response;
      if (local !== null) {
        if (local.error) { entry.reject(new TypeError('Failed to fetch')); return; }
        response = fetchedResponse({url: local.url, type: 'basic', status: 200, statusText: 'OK', redirected: false,
          headers: local.headers}, {text: null, bytes: local.bytes}, false);
      } else {
        if (result === null) { entry.reject(new TypeError('Failed to fetch')); return; }
        const [url, type, status, statusText, redirected, headers, text, latin1] = result;
        let bytes = null;
        if (latin1 !== undefined) {
          bytes = new Uint8Array(latin1.length);
          for (let index = 0; index < latin1.length; ++index) bytes[index] = latin1.charCodeAt(index);
        }
        response = fetchedResponse({url, type, status: Number(status), statusText, redirected: redirected === '1',
          headers: JSON.parse(headers)}, {text, bytes}, entry.head);
      }
      const state = responseStates.get(response);
      if (state.body !== null) watchAbort(state, entry.signal);
      entry.resolve(response);
    },
  })});
  for (const constructor of [Headers, Request, Response]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.defineProperty(globalThis, 'fetch', {value: fetch, writable: true, enumerable: true, configurable: true});
  Object.assign(globalThis, {Headers, Request, Response});
