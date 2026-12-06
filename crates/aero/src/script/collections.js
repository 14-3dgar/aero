// Ordinary-tree collections. Live views keep the native tree's member list until
// the document's version changes (any node mutation), so indexed loops stay
// linear; querySelectorAll stores handles once and retains its snapshot across
// mutations. Snapshots are shared and never modified.
const collectionSlots = K.table('collections'), childLists = K.slots('childLists'), elementLists = K.slots('elementLists');
const collectionString = String, collectionNumber = Number;
const collectionApply = Reflect.apply;
const collectionState = (object, html) => {
  const state = collectionSlots.get(object);
  if (!state || state.html !== html) throw new TypeError('Illegal invocation');
  return state;
};
const collectionIndex = key => {
  if (typeof key !== 'string' || key.length === 0) return false;
  const c0 = key.charCodeAt(0);
  if (c0 < 48 || c0 > 57) return false;
  if (c0 === 48) return key.length === 1;
  const n = +key;
  return n < 4294967295 && (n >>> 0) === n && '' + n === key;
};
const collectionUnsigned = value => {
  if (typeof value === 'bigint') throw new TypeError('cannot convert BigInt to an index');
  return +value >>> 0;
};
const collectionName = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert Symbol to DOMString');
  return collectionString(value);
};
// `handle` names the arena whose version guards the snapshot.
const liveRead = (handle, read) => {
  let version = 0, snapshot = null;
  return () => {
    const current = N.version(handle);
    if (snapshot === null || current !== version) { snapshot = read(); version = current; }
    return snapshot;
  };
};
const collectionIterator = (object, html, kind) => {
  const state = collectionState(object, html);
  return (function* () {
    let index = 0;
    while (true) {
      const handles = state.read();
      if (index >= handles.length) return;
      const value = wrap(handles[index]);
      yield kind === 'keys' ? index++ : kind === 'entries' ? [index++, value] : (index++, value);
    }
  })();
};
class NodeList {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return collectionState(this, false).read().length; }
  item(index) {
    const state = collectionState(this, false);
    if (!arguments.length) throw new TypeError('expected an index');
    const converted = collectionUnsigned(index);
    return wrap(state.read()[converted] ?? null);
  }
  entries() { return collectionIterator(this, false, 'entries'); }
  keys() { return collectionIterator(this, false, 'keys'); }
  values() { return collectionIterator(this, false, 'values'); }
  forEach(callback, thisArg = undefined) {
    const state = collectionState(this, false);
    if (typeof callback !== 'function') throw new TypeError('expected a callback');
    const length = state.read().length;
    for (let index = 0; index < length; index++) {
      const handle = state.read()[index];
      if (handle !== undefined) collectionApply(callback, thisArg, [wrap(handle), index, this]);
    }
  }
}
Object.defineProperty(NodeList.prototype, Symbol.iterator, {value: NodeList.prototype.values, configurable:true, writable:true});
Object.defineProperty(NodeList.prototype, Symbol.toStringTag, {value:'NodeList', configurable:true});
class HTMLCollection {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return collectionState(this, true).read().length; }
  item(index) {
    const state = collectionState(this, true);
    if (!arguments.length) throw new TypeError('expected an index');
    const converted = collectionUnsigned(index);
    return wrap(state.read()[converted] ?? null);
  }
  namedItem(name) {
    const state = collectionState(this, true);
    if (!arguments.length) throw new TypeError('expected a name');
    const converted = collectionName(name);
    const entry = state.names().find(([name]) => name === converted);
    return wrap(entry ? entry[1] : null);
  }
  [Symbol.iterator]() { return collectionIterator(this, true, 'values'); }
}
Object.defineProperty(HTMLCollection.prototype, Symbol.toStringTag, {value:'HTMLCollection', configurable:true});
// `prototype` replaces the default (HTMLCollection or NodeList) for
// subclasses such as HTMLOptionsCollection.
const makeCollection = (read, names = null, prototype = null) => {
  const target = Object.create(prototype ?? (names ? HTMLCollection.prototype : NodeList.prototype));
  const state = {read, names, html: names !== null};
  const named = key => typeof key === 'string' && names && !Reflect.has(target, key)
    ? names().find(([name]) => name === key)?.[1] : undefined;
  const proxy = new Proxy(target, {
    get(target, key, receiver) {
      if (key === 'length') return read().length;
      if (collectionIndex(key)) { const handle = read()[+key]; return handle === undefined ? undefined : wrap(handle); }
      const handle = named(key);
      return handle === undefined ? Reflect.get(target, key, receiver) : wrap(handle);
    },
    has(target, key) { return collectionIndex(key) ? collectionNumber(key) < read().length : Reflect.has(target, key) || named(key) !== undefined; },
    ownKeys(target) {
      const keys = read().map((_, index) => collectionString(index));
      if (names) for (const [name] of names()) if (!collectionIndex(name) && !Reflect.has(target, name)) keys.push(name);
      return [...keys, ...Reflect.ownKeys(target)];
    },
    getOwnPropertyDescriptor(target, key) {
      const index = collectionIndex(key);
      const handle = index ? read()[collectionNumber(key)] : named(key);
      return handle === undefined ? Reflect.getOwnPropertyDescriptor(target, key)
        : {value:wrap(handle), writable:false, enumerable:index, configurable:true};
    },
    set(target, key, value, receiver) { return collectionIndex(key) || named(key) !== undefined ? false : Reflect.set(target, key, value, receiver); },
    defineProperty(target, key, descriptor) { return collectionIndex(key) || named(key) !== undefined ? false : Reflect.defineProperty(target, key, descriptor); },
    deleteProperty(target, key) { return (collectionIndex(key) && collectionNumber(key) < read().length) || named(key) !== undefined ? false : Reflect.deleteProperty(target, key); },
    preventExtensions() { return false; }
  });
  collectionSlots.set(target, state); collectionSlots.set(proxy, state);
  return proxy;
};
const childNodesFor = node => {
  if (!childLists.has(node)) { const handle = id(node); childLists.set(node, makeCollection(liveRead(handle, () => N.childNodes(handle)))); }
  return childLists.get(node);
};
const liveElements = (handle, mode, query) => makeCollection(
  liveRead(handle, mode === 'children' ? () => N.children(handle) : () => N.collection(handle, mode, query)),
  liveRead(handle, () => call('collectionNames', handle, mode, query))
);
const childrenFor = node => {
  if (!elementLists.has(node)) elementLists.set(node, liveElements(id(node), 'children', ''));
  return elementLists.get(node);
};
const queryNodes = (node, selector) => {
  const handle = id(node), text = collectionName(selector), handles = N.queryAll(handle, text);
  const target = Object.create(NodeList.prototype);
  for (let i = 0; i < handles.length; i++) target[i] = wrap(handles[i]);
  collectionSlots.set(target, {read: () => handles, names: null, html: false});
  return target;
};
const queryFirst = (node, selector) => {
  const handle = id(node);
  return wrap(N.query(handle, collectionName(selector)));
};
const descendantElements = (node, mode, query) => liveElements(id(node), mode, collectionName(query));
const namedNodes = (node, query) => {
  const handle = id(node), name = collectionName(query);
  return makeCollection(liveRead(handle, () => N.collection(handle, 'name', name)));
};
Object.assign(globalThis, {NodeList, HTMLCollection});
