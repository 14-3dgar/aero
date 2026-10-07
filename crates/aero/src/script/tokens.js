// Live classList binding, following DOM Standard §7.1. This hand-written binding
// does not replace the roadmap's generated WebIDL implementation.
const tokenOwners = new WeakMap(), tokenLists = new WeakMap();
const tokenOwner = list => {
  const owner = tokenOwners.get(list);
  if (!owner) throw new TypeError('Illegal DOMTokenList invocation');
  return owner;
};
const domString = value => {
  if (typeof value === 'symbol') throw new TypeError('Cannot convert Symbol to DOMString');
  return String(value);
};
const tokens = list => [...new Set((tokenOwner(list).element.getAttribute(tokenOwner(list).attribute) || '').split(/[\t\n\f\r ]+/).filter(Boolean))];
const validateToken = token => {
  if (!token) throw new DOMException('Token is empty', 'SyntaxError');
  if (/[\t\n\f\r ]/.test(token)) throw new DOMException('Token contains ASCII whitespace', 'InvalidCharacterError');
};
const updateTokens = (list, values) => {
  const owner = tokenOwner(list);
  if (!values.length && !owner.element.hasAttribute(owner.attribute)) return;
  owner.element.setAttribute(owner.attribute, values.join(' '));
};
const requireArguments = (count, required) => {
  if (count < required) throw new TypeError('Not enough arguments');
};
class DOMTokenList {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return tokens(this).length; }
  get value() { const owner = tokenOwner(this); return owner.element.getAttribute(owner.attribute) || ''; }
  set value(value) { const owner = tokenOwner(this); owner.element.setAttribute(owner.attribute, domString(value)); }
  item(index) { tokenOwner(this); requireArguments(arguments.length, 1); return tokens(this)[+index >>> 0] ?? null; }
  contains(token) { tokenOwner(this); requireArguments(arguments.length, 1); token = domString(token); return tokens(this).includes(token); }
  add(...values) {
    tokenOwner(this);
    values = values.map(domString); values.forEach(validateToken);
    updateTokens(this, [...new Set([...tokens(this), ...values])]);
  }
  remove(...values) {
    tokenOwner(this);
    values = values.map(domString); values.forEach(validateToken);
    updateTokens(this, tokens(this).filter(t => !values.includes(t)));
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
    for (let i = 0; i < this.length; ++i) callback.call(thisArg, this.item(i), i, this);
  }
}
Object.defineProperty(DOMTokenList.prototype, Symbol.toStringTag, {value: 'DOMTokenList', configurable: true});
const tokenIndex = key => typeof key === 'string' && /^(0|[1-9][0-9]*)$/.test(key) && Number(key) < 4294967295;
const tokenListFor = (element, attribute, supported = null) => {
  id(element);
  let lists = tokenLists.get(element);
  if (!lists) { lists = new Map(); tokenLists.set(element, lists); }
  if (lists.has(attribute)) return lists.get(attribute);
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
  const owner = {element, attribute, supported};
  tokenOwners.set(target, owner); tokenOwners.set(list, owner); lists.set(attribute, list);
  return list;
};
const classListFor = element => tokenListFor(element, 'class');
Object.defineProperty(globalThis, 'DOMTokenList', {value: DOMTokenList, writable: true, configurable: true});
