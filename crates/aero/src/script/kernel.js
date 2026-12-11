// Agent kernel: runs once per agent, in its first realm, and is shared by every
// same-origin realm of the agent (all realms live in one compartment, so their
// objects pass between them directly). It owns the state behind identity and
// brand checks: the wrapper cache (handle -> wrapper), the immutable node
// facts per kind, the slot tables of every interface, the event loop's
// callback map and mutation observer delivery. Each realm's bootstrap
// (realm.js) defines its own interfaces and registers them here, so an Event
// made by one realm's constructor is recognized by another realm's
// dispatchEvent, and a node's wrapper uses the prototypes of the realm that
// owns the node's document. The completion value is the kernel object.
(() => {
  'use strict';
  // The builtins as they were at bootstrap: a page script that declares a
  // global of the same name (`var Map`, `function Set() {}`) or assigns
  // one must not change what the engine's own code uses.
  const {Array, WeakRef, FinalizationRegistry, Promise,
    Symbol, String, Number, Boolean, BigInt, Error, TypeError, RangeError, SyntaxError,
    Proxy, Date, RegExp, ArrayBuffer, DataView, Uint8Array, Uint8ClampedArray, Int8Array, Uint16Array,
    Int16Array, Uint32Array, Int32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array,
    Function, Iterator, isFinite, isNaN, parseInt, parseFloat, encodeURIComponent,
    decodeURIComponent} = globalThis;
  const Object = globalThis.Object.freeze(globalThis.Object.create(null, globalThis.Object.getOwnPropertyDescriptors(globalThis.Object)));
  // Private copies of the static namespaces: a page that replaces
  // `Object.defineProperty` or `Reflect.apply` does not reach the engine.
  // (`Object` is never called as a function here, only for its statics.)
  const privateStatics = source => Object.freeze(Object.create(null, Object.getOwnPropertyDescriptors(source)));
  const Reflect = privateStatics(globalThis.Reflect), JSON = privateStatics(globalThis.JSON);
  const Math = privateStatics(globalThis.Math);
  // Engine-private collection classes: their prototypes hold frozen copies
  // of the builtin methods, so a page that patches `WeakMap.prototype.get`
  // or `Map.prototype.set` does not reach the engine's tables. `instanceof`
  // still recognizes the page's own collections.
  const privateCollection = Base => {
    const Private = class extends Base {
      static [Symbol.hasInstance](value) { return value instanceof Base; }
    };
    for (const key of Reflect.ownKeys(Base.prototype)) {
      if (key !== 'constructor') {
        Object.defineProperty(Private.prototype, key, Object.getOwnPropertyDescriptor(Base.prototype, key));
      }
    }
    Object.freeze(Private.prototype);
    return Object.freeze(Private);
  };
  const Map = privateCollection(globalThis.Map), Set = privateCollection(globalThis.Set);
  const WeakMap = privateCollection(globalThis.WeakMap), WeakSet = privateCollection(globalThis.WeakSet);
  // This realm's native table; realm.js removes the global property.
  const N = globalThis.__aeroNative;
  // Kind codes from N.nodeKind keep the realm index in their low bits.
  const REALM_BITS = 10, REALM_MASK = (1 << REALM_BITS) - 1;
  const realms = [];
  const wrappers = [];
  Object.setPrototypeOf(wrappers, null);
  const kinds = [];
  Object.setPrototypeOf(kinds, null);
  const tables = new Map();
  // Each wrapper carries its handle and its kind (the immutable facts shared by
  // nodes with the same type and qualified name) in private fields: the base
  // constructor returns the wrapper, so the derived class installs them on it.
  // One class serves every realm, so the brand check works across realms.
  let handleOf, kindOf, requireHandle, requireKind;
  class NodeSlotBase { constructor(object) { return object; } }
  class NodeSlot extends NodeSlotBase {
    #handle; #kind;
    constructor(object, handle, kind) { super(object); this.#handle = handle; this.#kind = kind; }
    static {
      handleOf = object => typeof object === 'object' && object !== null && #handle in object ? object.#handle : undefined;
      kindOf = object => typeof object === 'object' && object !== null && #kind in object ? object.#kind : undefined;
      requireHandle = object => {
        try { return object.#handle; } catch { throw new TypeError('Illegal invocation'); }
      };
      requireKind = object => {
        try { return object.#kind; } catch { throw new TypeError('Illegal invocation'); }
      };
    }
  }
  // Private-field tables (`slots`): each table has its own private name. Keys
  // that refuse a private field (engines may reject them on non-extensible
  // objects) fall back to a WeakMap, consulted only once used.
  const slotTable = () => {
    let has, get, put;
    let fallback = null;
    class Slot extends NodeSlotBase {
      #value;
      constructor(object, value) { super(object); this.#value = value; }
      static {
        has = object => typeof object === 'object' && object !== null &&
          (#value in object || (fallback !== null && fallback.has(object)));
        get = object => {
          if (typeof object !== 'object' || object === null) return undefined;
          if (#value in object) return object.#value;
          return fallback === null ? undefined : fallback.get(object);
        };
        put = (object, value) => {
          if (#value in object) { object.#value = value; return; }
          if (fallback !== null && fallback.has(object)) { fallback.set(object, value); return; }
          try { new Slot(object, value); } catch (_) { (fallback ??= new WeakMap()).set(object, value); }
        };
      }
    }
    return Object.freeze({has, get, set(object, value) { put(object, value); return this; }});
  };
  // A kind's facts are fetched from native code once per agent.
  const loadKind = index => {
    const raw = N.kind(index), type = raw[0], bits = raw[5];
    const kind = {type, name: raw[1], namespace: raw[2], local: raw[3], prefix: raw[4],
      template: (bits & 1) !== 0, slot: (bits & 2) !== 0, script: (bits & 4) !== 0, shadow: (bits & 8) !== 0};
    kinds[index] = kind;
    return kind;
  };
  const realmOf = handle => realms[N.nodeKind(handle) & REALM_MASK];
  const wrap = handle => {
    if (handle === null) return null;
    const existing = wrappers[handle];
    if (existing !== undefined) return existing;
    const code = N.nodeKind(handle), index = code >>> REALM_BITS;
    const kind = kinds[index] ?? loadKind(index);
    const node = new NodeSlot(Object.create(realms[code & REALM_MASK].proto(index, kind)), handle, kind);
    wrappers[handle] = node;
    return node;
  };
  // Nodes moved into another realm's document (adoption across realms) keep
  // their wrappers, which take the new realm's prototypes (custom elements
  // keep their class). Returns the moved wrappers.
  const customElements = slotTable();
  const adopted = () => {
    const moved = [];
    for (const handle of N.takeAdopted()) {
      const node = wrappers[handle];
      if (node === undefined) continue;
      moved.push(node);
      if (customElements.get(node)?.state === 'custom') continue;
      const code = N.nodeKind(handle);
      Object.setPrototypeOf(node, realms[code & REALM_MASK].proto(code >>> REALM_BITS, kindOf(node)));
    }
    return moved;
  };
  // Makes `object` the wrapper of `handle` (a custom element constructed by
  // its class: the object already has the class's prototype).
  const bind = (object, handle) => {
    const code = N.nodeKind(handle), index = code >>> REALM_BITS;
    const node = new NodeSlot(object, handle, kinds[index] ?? loadKind(index));
    wrappers[handle] = node;
    return node;
  };
  // Event-loop callbacks of every realm. Rust schedules ids; each entry names
  // the realm that runs it (its global is the callback's `this`).
  const callbacks = new Map();
  // Wrapper sweep (between tasks, see script/mod.rs sweep_wrappers): the
  // wrappers of each detached subtree script kept are moved from the strong
  // cache into one group array, each holding the group (so reaching any of
  // them keeps all, as script can walk from one node to the others). After a
  // full collection, live groups go back into the cache; the handles of dead
  // ones are released, and Rust frees their nodes. No script runs meanwhile.
  const groupOf = slotTable();
  const sweep = () => {
    const flat = N.sweepGroups();
    if (flat.length === 0) return;
    const groups = [], refs = [];
    for (let i = 0; i < flat.length;) {
      const count = flat[i++];
      const handles = flat.slice(i, i + count);
      i += count;
      let members = [];
      for (const handle of handles) {
        const node = wrappers[handle];
        if (node === undefined) continue;
        members.push(node);
        wrappers[handle] = undefined;
      }
      for (const node of members) groupOf.set(node, members);
      groups.push(handles);
      refs.push(members.length === 0 ? null : new WeakRef(members));
      members = null;
    }
    N.sweepCollect();
    const dead = [];
    for (let i = 0; i < groups.length; i++) {
      const members = refs[i] === null ? undefined : refs[i].deref();
      if (members === undefined) {
        dead.push(groups[i]);
        continue;
      }
      for (const node of members) {
        groupOf.set(node, null);
        wrappers[handleOf(node)] = node;
      }
    }
    // Live groups are back first: a handle listed in a dead group whose
    // wrapper lives on (in another group) must keep naming its node, or the
    // next node given the handle would get that wrapper.
    const toRelease = [];
    for (const handles of dead) {
      for (const handle of handles) if (wrappers[handle] === undefined) toRelease.push(handle);
    }
    if (toRelease.length > 0) N.releaseHandles(toRelease);
  };
  N.loopInit((kind, id, argument) => {
    if (kind === -1) { sweep(); return; }
    const entry = callbacks.get(id);
    if (entry === undefined) return;
    if (!entry.repeat || entry.realm.discarded) callbacks.delete(id);
    if (entry.realm.discarded) return;
    entry.realm.runTask(entry, kind, argument);
  });
  return Object.freeze({
    // One WeakMap per slot table name, shared by every realm's interfaces.
    table(name) {
      let table = tables.get(name);
      if (table === undefined) tables.set(name, table = new WeakMap());
      return table;
    },
    // A table with WeakMap's get/set/has whose entries are private fields of
    // the keys: no weak-map entries for the GC to trace (cheap for keys that
    // die young, like events) and faster lookups. Keys must be objects; a
    // key's entry can be overwritten but never removed.
    slots(name) {
      let table = tables.get(name);
      if (table === undefined) tables.set(name, table = slotTable());
      return table;
    },
    realms, wrappers, wrap, bind, handleOf, kindOf, requireHandle, requireKind, adopted, realmOf, callbacks,
    // Custom element state per element wrapper: {state, definition}.
    customElements,
    // Mutation observer identities and the one delivery microtask of the agent.
    observers: {id: 0, objects: new Map(), scheduled: false},
    // Per-origin in-memory stores (cookies, localStorage, sessionStorage),
    // keyed by kind and origin.
    stores: new Map(),
  });
})();
