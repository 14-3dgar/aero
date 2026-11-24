  // Web Storage: localStorage and sessionStorage per origin, shared by the
  // agent's realms. A store starts with the items the browser kept for the
  // origin (`documentStorage`) and sends every change back (`storageWrite`),
  // so localStorage survives navigations and restarts and sessionStorage
  // lasts as long as the browser (storage.rs). Items are also named properties of the Storage
  // object, which is a Proxy over a plain Storage instance. `storage` events
  // to other realms are not dispatched yet.
  // Reference: https://html.spec.whatwg.org/#storage.
  const STORAGE_QUOTA = 5 * 1024 * 1024;
  const storageStates = K.table('storages');
  const storageState = object => {
    const state = storageStates.get(object);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  // A store is {map, bytes}: its items and their size in UTF-16 code units
  // of every key and value (as browsers count quota), kept as items change.
  const removeStorageItem = (state, key) => {
    const previous = state.map.get(key);
    if (previous === undefined) return;
    state.map.delete(key);
    state.bytes -= key.length + previous.length;
    N.storageWrite(state.area, key);
  };
  class Storage {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return storageState(this).map.size; }
    key(index) {
      const {map} = storageState(this);
      if (!arguments.length) throw new TypeError('key requires an index');
      index = Number(index) >>> 0;
      if (index >= map.size) return null;
      for (const key of map.keys()) if (index-- === 0) return key;
      return null;
    }
    getItem(key) {
      const {map} = storageState(this);
      if (!arguments.length) throw new TypeError('getItem requires a key');
      return map.get(domString(key)) ?? null;
    }
    setItem(key, value) {
      const state = storageState(this);
      if (arguments.length < 2) throw new TypeError('setItem requires a key and a value');
      setStorageItem(state, domString(key), domString(value));
    }
    removeItem(key) {
      const state = storageState(this);
      if (!arguments.length) throw new TypeError('removeItem requires a key');
      removeStorageItem(state, domString(key));
    }
    clear() {
      const state = storageState(this);
      if (state.map.size === 0) return;
      state.map.clear();
      state.bytes = 0;
      N.storageWrite(state.area);
    }
  }
  exposeMembers(Storage);
  Object.defineProperty(Storage.prototype, Symbol.toStringTag, {value: 'Storage', configurable: true});
  const setStorageItem = (state, key, value) => {
    const previous = state.map.get(key);
    if (previous === value) return;
    const size = state.bytes - (previous === undefined ? 0 : key.length + previous.length) + key.length + value.length;
    if (size > STORAGE_QUOTA) throw new DOMException(`Setting the value of '${key}' exceeded the quota`, 'QuotaExceededError');
    state.map.set(key, value);
    state.bytes = size;
    N.storageWrite(state.area, key, value);
  };
  // Named properties are visible unless the prototype chain has the name
  // (Storage has no [LegacyOverrideBuiltIns]); string assignments always set
  // an item (named property setter). The proxy and its target share a state.
  const visibleItem = (target, property) =>
    typeof property === 'string' && storageStates.get(target).map.has(property) && !Reflect.has(target, property);
  const storageHandler = {
    get(target, property, receiver) {
      if (visibleItem(target, property)) return storageStates.get(target).map.get(property);
      return Reflect.get(target, property, receiver);
    },
    set(target, property, value, receiver) {
      if (typeof property === 'string' && storageStates.get(receiver) === storageStates.get(target)) {
        setStorageItem(storageStates.get(target), property, domString(value));
        return true;
      }
      return Reflect.set(target, property, value, receiver);
    },
    has(target, property) {
      return (typeof property === 'string' && storageStates.get(target).map.has(property)) || Reflect.has(target, property);
    },
    deleteProperty(target, property) {
      if (visibleItem(target, property)) { removeStorageItem(storageStates.get(target), property); return true; }
      return Reflect.deleteProperty(target, property);
    },
    ownKeys(target) {
      // Supported property names that are visible, then the own properties.
      const map = storageStates.get(target).map;
      return [...[...map.keys()].filter(key => !Reflect.has(target, key)), ...Reflect.ownKeys(target).filter(key => !map.has(key))];
    },
    getOwnPropertyDescriptor(target, property) {
      if (visibleItem(target, property)) return {value: storageStates.get(target).map.get(property), writable: true, enumerable: true, configurable: true};
      return Reflect.getOwnPropertyDescriptor(target, property);
    },
    defineProperty(target, property, descriptor) {
      if (typeof property === 'string') {
        if ('get' in descriptor || 'set' in descriptor) return false;
        setStorageItem(storageStates.get(target), property, domString(descriptor.value));
        return true;
      }
      return Reflect.defineProperty(target, property, descriptor);
    },
  };
  const storageObject = kind => {
    const key = storageKey(kind);
    let state = K.stores.get(key);
    if (state === undefined) {
      K.stores.set(key, state = {map: new Map(), bytes: 0, area: kind});
      const items = N.documentStorage(kind);
      for (let i = 0; i + 1 < items.length; i += 2) {
        state.map.set(items[i], items[i + 1]);
        state.bytes += items[i].length + items[i + 1].length;
      }
    }
    const target = Object.create(Storage.prototype);
    const proxy = new Proxy(target, storageHandler);
    storageStates.set(proxy, state);
    storageStates.set(target, state);
    return proxy;
  };
  let localStorage = null, sessionStorage = null;
  Object.defineProperties(globalThis, {
    localStorage: {get() { return localStorage ??= storageObject('local'); }, enumerable: true, configurable: true},
    sessionStorage: {get() { return sessionStorage ??= storageObject('session'); }, enumerable: true, configurable: true},
  });
  Object.assign(globalThis, {Storage});
