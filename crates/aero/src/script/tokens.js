// Live classList binding, following DOM Standard §7.1. This hand-written binding
// does not replace the roadmap's generated WebIDL implementation.
const tokenOwners = K.table('tokenOwners'), tokenLists = K.slots('tokenLists'), classLists = K.slots('classLists');
const tokenOwner = list => {
  const owner = tokenOwners.get(list);
  if (!owner) throw new TypeError('Illegal DOMTokenList invocation');
  return owner;
};
const domString = value => {
  if (typeof value === 'symbol') throw new TypeError('Cannot convert Symbol to DOMString');
  return String(value);
};
// The owner's attribute is read and written natively, not through the
// element's (page-replaceable) getAttribute/setAttribute methods.
const tokenValue = owner => N.getAttribute(id(owner.element), owner.attribute);
// The ordered set of tokens; parsed again only when the attribute changed
// (callers never modify the array).
const tokens = list => {
  const owner = tokenOwner(list), value = tokenValue(owner) || '';
  if (owner.parsed !== value) {
    owner.tokens = value === '' ? [] : [...new Set(value.split(/[\t\n\f\r ]+/).filter(Boolean))];
    owner.parsed = value;
  }
  return owner.tokens;
};
const validateToken = token => {
  const len = token.length;
  if (!len) throw new DOMException('Token is empty', 'SyntaxError');
  for (let i = 0; i < len; i++) {
    const c = token.charCodeAt(i);
    if (c === 32 || (c >= 9 && c <= 13 && c !== 11)) {
      throw new DOMException('Token contains ASCII whitespace', 'InvalidCharacterError');
    }
  }
};
const updateTokens = (list, values) => {
  const owner = tokenOwner(list);
  if (!values.length && tokenValue(owner) === null) return;
  setAttribute(id(owner.element), owner.attribute, values.join(' '));
};
const requireArguments = (count, required) => {
  if (count < required) throw new TypeError('Not enough arguments');
};
class DOMTokenList {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return tokens(this).length; }
  get value() { return tokenValue(tokenOwner(this)) || ''; }
  set value(value) { const owner = tokenOwner(this); setAttribute(id(owner.element), owner.attribute, domString(value)); }
  item(index) { tokenOwner(this); requireArguments(arguments.length, 1); return tokens(this)[+index >>> 0] ?? null; }
  contains(token) { tokenOwner(this); requireArguments(arguments.length, 1); token = domString(token); return tokens(this).includes(token); }
  add(...values) {
    tokenOwner(this);
    const n = values.length;
    if (n === 1) {
      const token = domString(values[0]);
      validateToken(token);
      const cur = tokens(this);
      updateTokens(this, cur.includes(token) ? cur : [...cur, token]);
      return;
    }
    const next = tokens(this).slice();
    for (let i = 0; i < n; i++) {
      const token = domString(values[i]);
      validateToken(token);
      if (!next.includes(token)) next.push(token);
    }
    updateTokens(this, next);
  }
  remove(...values) {
    tokenOwner(this);
    const n = values.length;
    if (n === 1) {
      const token = domString(values[0]);
      validateToken(token);
      const cur = tokens(this);
      const idx = cur.indexOf(token);
      if (idx === -1) {
        updateTokens(this, cur);
        return;
      }
      const next = cur.slice();
      next.splice(idx, 1);
      updateTokens(this, next);
      return;
    }
    const drop = new Array(n);
    for (let i = 0; i < n; i++) {
      const token = domString(values[i]);
      validateToken(token);
      drop[i] = token;
    }
    updateTokens(this, tokens(this).filter(t => !drop.includes(t)));
  }
  toggle(token, force) {
    tokenOwner(this); requireArguments(arguments.length, 1);
    token = domString(token); validateToken(token);
    const values = tokens(this), has = values.includes(token);
    if (has) {
      if (force === undefined || !force) { updateTokens(this, values.filter(t => t !== token)); return false; }
      return true;
    }
    if (force === undefined || !!force) { updateTokens(this, [...values, token]); return true; }
    return false;
  }
  replace(token, replacement) {
    tokenOwner(this); requireArguments(arguments.length, 2);
    token = domString(token); replacement = domString(replacement);
    validateToken(token); validateToken(replacement);
    const values = tokens(this);
    if (!values.includes(token)) return false;
    updateTokens(this, [...new Set(values.map(t => t === token ? replacement : t))]);
    return true;
  }
  supports(token) { const owner = tokenOwner(this); requireArguments(arguments.length, 1); token = domString(token); if (owner.supported === null) throw new TypeError((owner.attribute === 'class' ? 'classList' : owner.attribute) + ' has no supported tokens'); return owner.supported.includes(token.toLowerCase()); }
  toString() { return this.value; }
  *values() { for (let i = 0; i < this.length; ++i) yield this.item(i); }
  *keys() { for (let i = 0; i < this.length; ++i) yield i; }
  *entries() { for (let i = 0; i < this.length; ++i) yield [i, this.item(i)]; }
  [Symbol.iterator]() { return this.values(); }
  forEach(callback, thisArg) {
    tokenOwner(this);
    if (typeof callback !== 'function') throw new TypeError('Callback must be callable');
    for (let i = 0; i < this.length; ++i) Reflect.apply(callback, thisArg, [this.item(i), i, this]);
  }
}
Object.defineProperty(DOMTokenList.prototype, Symbol.toStringTag, {value: 'DOMTokenList', configurable: true});
// Array index keys (method names fail on their first character).
const tokenIndex = key => {
  if (typeof key !== 'string') return false;
  const first = key.charCodeAt(0);
  return first >= 48 && first <= 57 && /^(0|[1-9][0-9]*)$/.test(key) && Number(key) < 4294967295;
};
const tokenListFor = (element, attribute, supported = null) => {
  id(element);
  if (attribute === 'class' && supported === null) {
    const existing = classLists.get(element);
    if (existing !== undefined) return existing;
  } else {
    const lists = tokenLists.get(element);
    if (lists !== undefined) {
      const existing = lists.get(attribute);
      if (existing !== undefined) return existing;
    }
  }
  const target = Object.create(DOMTokenList.prototype);
  const list = new Proxy(target, {
    get(target, key, receiver) { return tokenIndex(key) ? tokens(receiver)[Number(key)] : Reflect.get(target, key, receiver); },
    has(target, key) { return tokenIndex(key) ? Number(key) < tokens(target).length : Reflect.has(target, key); },
    ownKeys(target) { return [...tokens(target).map((_, i) => String(i)), ...Reflect.ownKeys(target)]; },
    getOwnPropertyDescriptor(target, key) {
      if (!tokenIndex(key)) return Reflect.getOwnPropertyDescriptor(target, key);
      const value = tokens(target)[Number(key)];
      return value === undefined ? undefined : {value, writable: false, enumerable: true, configurable: true};
    },
    set(target, key, value, receiver) { return tokenIndex(key) ? false : Reflect.set(target, key, value, receiver); },
    defineProperty(target, key, desc) { return tokenIndex(key) ? false : Reflect.defineProperty(target, key, desc); },
    deleteProperty(target, key) { return tokenIndex(key) && Number(key) < tokens(target).length ? false : Reflect.deleteProperty(target, key); },
    preventExtensions() { return false; },
  });
  const owner = {element, attribute, supported, parsed: null, tokens: []};
  tokenOwners.set(target, owner); tokenOwners.set(list, owner);
  if (attribute === 'class' && supported === null) {
    classLists.set(element, list);
  } else {
    let lists = tokenLists.get(element);
    if (lists === undefined) tokenLists.set(element, lists = new Map());
    lists.set(attribute, list);
  }
  return list;
};
const classListFor = element => tokenListFor(element, 'class');
Object.defineProperty(globalThis, 'DOMTokenList', {value: DOMTokenList, writable: true, configurable: true});
