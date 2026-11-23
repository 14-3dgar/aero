  // URL and URLSearchParams. Parsing, serialization and the component setters
  // are native (the url crate); a URL keeps the component record of its href.
  // A URL's searchParams object is linked to it: either side updates the other.
  // References: https://url.spec.whatwg.org/#api,
  // https://url.spec.whatwg.org/#interface-urlsearchparams.
  // WebIDL USVString: symbols throw, lone surrogates become U+FFFD.
  const usv = value => `${value}`.toWellFormed();
  // WebIDL attributes and operations (static ones included) are enumerable;
  // class syntax defines them non-enumerable. Applied to each interface.
  const exposeMembers = constructor => {
    for (const object of [constructor, constructor.prototype]) {
      for (const key of Object.getOwnPropertyNames(object)) {
        if (key === 'constructor' || key === 'prototype' || key === 'length' || key === 'name') continue;
        Object.defineProperty(object, key, {enumerable: true});
      }
    }
  };
  // Record fields from N.urlParse/N.urlSet.
  const HREF = 0, ORIGIN = 1, PROTOCOL = 2, USERNAME = 3, PASSWORD = 4, HOST = 5,
    HOSTNAME = 6, PORT = 7, PATHNAME = 8, SEARCH = 9, HASH = 10;
  const urlStates = K.table('urls'), paramStates = K.table('searchParams');
  const urlState = url => {
    const state = urlStates.get(url);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const paramState = params => {
    const state = paramStates.get(params);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const parseQuery = text => {
    const flat = N.queryParse(text), list = [];
    for (let index = 0; index < flat.length; index += 2) list.push([flat[index], flat[index + 1]]);
    return list;
  };
  // application/x-www-form-urlencoded serializer: encodeURIComponent leaves
  // !'()~ alone, which the urlencoded percent-encode set escapes.
  const encodeComponent = encodeURIComponent;
  const formEncode = text => encodeComponent(text).replace(/[!'()~]/g, c => `%${c.charCodeAt(0).toString(16).toUpperCase()}`).replace(/%20/g, '+');
  const serializeQuery = list => list.map(([name, value]) => `${formEncode(name)}=${formEncode(value)}`).join('&');
  // The URLSearchParams update steps: the linked URL's query follows the list.
  const updateParams = state => {
    if (state.url === null) return;
    const url = urlState(state.url);
    url.record = N.urlSet(url.record[HREF], 'search', serializeQuery(state.list));
  };
  const setURL = (url, field, value) => {
    const state = urlState(url), record = N.urlSet(state.record[HREF], field, usv(value));
    if (record === null) throw new TypeError(`'${value}' is not a valid URL`);
    state.record = record;
    if ((field === 'href' || field === 'search') && state.query !== null) paramState(state.query).list = parseQuery(record[SEARCH]);
  };
  class URL {
    constructor(url, base = undefined) {
      if (!arguments.length) throw new TypeError('URL requires a url');
      const input = usv(url), record = N.urlParse(input, base === undefined ? null : usv(base));
      if (record === null) throw new TypeError(`'${input}' is not a valid URL`);
      urlStates.set(this, {record, query: null});
    }
    static parse(url, base = undefined) {
      if (!arguments.length) throw new TypeError('URL.parse requires a url');
      // Argument conversion errors propagate; only parse failures give null.
      const input = usv(url), baseInput = base === undefined ? undefined : usv(base);
      try { return new URL(input, baseInput); } catch (error) { if (error instanceof TypeError) return null; throw error; }
    }
    static canParse(url, base = undefined) {
      if (!arguments.length) throw new TypeError('URL.canParse requires a url');
      return N.urlParse(usv(url), base === undefined ? null : usv(base)) !== null;
    }
    get href() { return urlState(this).record[HREF]; }
    set href(value) { setURL(this, 'href', value); }
    get origin() { return urlState(this).record[ORIGIN]; }
    get protocol() { return urlState(this).record[PROTOCOL]; }
    set protocol(value) { setURL(this, 'protocol', value); }
    get username() { return urlState(this).record[USERNAME]; }
    set username(value) { setURL(this, 'username', value); }
    get password() { return urlState(this).record[PASSWORD]; }
    set password(value) { setURL(this, 'password', value); }
    get host() { return urlState(this).record[HOST]; }
    set host(value) { setURL(this, 'host', value); }
    get hostname() { return urlState(this).record[HOSTNAME]; }
    set hostname(value) { setURL(this, 'hostname', value); }
    get port() { return urlState(this).record[PORT]; }
    set port(value) { setURL(this, 'port', value); }
    get pathname() { return urlState(this).record[PATHNAME]; }
    set pathname(value) { setURL(this, 'pathname', value); }
    get search() { return urlState(this).record[SEARCH]; }
    set search(value) { setURL(this, 'search', value); }
    get searchParams() {
      const state = urlState(this);
      if (state.query === null) {
        const params = new URLSearchParams(state.record[SEARCH]);
        paramState(params).url = this;
        state.query = params;
      }
      return state.query;
    }
    get hash() { return urlState(this).record[HASH]; }
    set hash(value) { setURL(this, 'hash', value); }
    toString() { return urlState(this).record[HREF]; }
    toJSON() { return urlState(this).record[HREF]; }
  }
  class URLSearchParams {
    constructor(init = '') {
      const list = [];
      if (init !== null && (typeof init === 'object' || typeof init === 'function')) {
        const iterator = init[Symbol.iterator];
        if (iterator !== undefined && iterator !== null) {
          // sequence<sequence<USVString>>: every pair has exactly two items.
          if (typeof iterator !== 'function') throw new TypeError('URLSearchParams init is not iterable');
          for (const pair of init) {
            if (pair === null || (typeof pair !== 'object' && typeof pair !== 'function')) throw new TypeError('Each pair must be a sequence');
            const items = Array.from(pair);
            if (items.length !== 2) throw new TypeError('Each pair must have exactly two items');
            list.push([usv(items[0]), usv(items[1])]);
          }
        } else {
          // record<USVString, USVString>: own enumerable string keys in order.
          for (const key of Reflect.ownKeys(init)) {
            if (typeof key === 'symbol') continue;
            const descriptor = Reflect.getOwnPropertyDescriptor(init, key);
            if (descriptor === undefined || !descriptor.enumerable) continue;
            const name = usv(key), value = usv(init[key]);
            const existing = list.find(entry => entry[0] === name);
            if (existing) existing[1] = value; else list.push([name, value]);
          }
        }
      } else {
        list.push(...parseQuery(usv(init)));
      }
      paramStates.set(this, {list, url: null});
    }
    get size() { return paramState(this).list.length; }
    append(name, value) {
      const state = paramState(this);
      if (arguments.length < 2) throw new TypeError('append requires a name and a value');
      state.list.push([usv(name), usv(value)]);
      updateParams(state);
    }
    delete(name, value = undefined) {
      const state = paramState(this);
      if (!arguments.length) throw new TypeError('delete requires a name');
      name = usv(name);
      if (value !== undefined) value = usv(value);
      state.list = state.list.filter(entry => entry[0] !== name || (value !== undefined && entry[1] !== value));
      updateParams(state);
    }
    get(name) {
      const state = paramState(this);
      if (!arguments.length) throw new TypeError('get requires a name');
      name = usv(name);
      return state.list.find(entry => entry[0] === name)?.[1] ?? null;
    }
    getAll(name) {
      const state = paramState(this);
      if (!arguments.length) throw new TypeError('getAll requires a name');
      name = usv(name);
      return state.list.filter(entry => entry[0] === name).map(entry => entry[1]);
    }
    has(name, value = undefined) {
      const state = paramState(this);
      if (!arguments.length) throw new TypeError('has requires a name');
      name = usv(name);
      if (value !== undefined) value = usv(value);
      return state.list.some(entry => entry[0] === name && (value === undefined || entry[1] === value));
    }
    set(name, value) {
      const state = paramState(this);
      if (arguments.length < 2) throw new TypeError('set requires a name and a value');
      name = usv(name); value = usv(value);
      const index = state.list.findIndex(entry => entry[0] === name);
      if (index < 0) state.list.push([name, value]);
      else {
        state.list[index][1] = value;
        state.list = state.list.filter((entry, position) => position <= index || entry[0] !== name);
      }
      updateParams(state);
    }
    sort() {
      // Stable, by UTF-16 code units of the names.
      const state = paramState(this);
      state.list.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0);
      updateParams(state);
    }
    forEach(callback, thisArg = undefined) {
      const state = paramState(this);
      if (typeof callback !== 'function') throw new TypeError('forEach requires a function');
      for (let index = 0; index < state.list.length; ++index) {
        const [name, value] = state.list[index];
        Reflect.apply(callback, thisArg, [value, name, this]);
      }
    }
    keys() { return paramsIterator(this, 'key'); }
    values() { return paramsIterator(this, 'value'); }
    entries() { return paramsIterator(this, 'key+value'); }
    toString() { return serializeQuery(paramState(this).list); }
  }
  // WebIDL pair iterators: live over the list, by index.
  const iteratorStates = K.table('searchParamsIterators');
  const ParamsIteratorPrototype = Object.create(Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())), {
    next: {value: function next() {
      const state = iteratorStates.get(this);
      if (!state) throw new TypeError('Illegal invocation');
      const list = paramState(state.params).list;
      if (state.index >= list.length) return {value: undefined, done: true};
      const [name, value] = list[state.index++];
      return {value: state.kind === 'key' ? name : state.kind === 'value' ? value : [name, value], done: false};
    }, writable: true, enumerable: true, configurable: true},
    [Symbol.toStringTag]: {value: 'URLSearchParams Iterator', configurable: true},
  });
  const paramsIterator = (params, kind) => {
    paramState(params);
    const iterator = Object.create(ParamsIteratorPrototype);
    iteratorStates.set(iterator, {params, kind, index: 0});
    return iterator;
  };
  Object.defineProperty(URLSearchParams.prototype, Symbol.iterator, {value: URLSearchParams.prototype.entries, writable: true, configurable: true});
  for (const constructor of [URL, URLSearchParams]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {URL, URLSearchParams});
