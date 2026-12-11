const styleSlots = K.table('styles'), styleWrappers = K.slots('styleWrappers');
const cssString = String, cssNumber = Number;
const cssText = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert a symbol to CSSOMString');
  return value === null ? '' : cssString(value);
};
const cssName = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert a symbol to CSSOMString');
  return cssString(value);
};
const styleHandle = object => {
  const slot = styleSlots.get(object);
  if (slot === undefined) throw new TypeError('Illegal invocation');
  return slot;
};
// The declarations of a CSS rule (CSSStyleRule.style) live in the rule's
// text; stylesheets.js applies operations to it: (slot, op, ...args).
let ruleDeclaration = null;
const styleNames = slot => slot.rule ? ruleDeclaration(slot, 'names') : slot.computed ? call('computedNames', slot.handle, slot.pseudo) : call('cssNames', slot.handle);
const styleValue = (slot, property) => slot.rule ? ruleDeclaration(slot, 'get', property) : slot.computed ? N.computedResolved(slot.handle, slot.pseudo, property) : N.cssGet(slot.handle, property);
const styleSet = (slot, property, value, priority) => {
  if (slot.rule) ruleDeclaration(slot, 'set', property, value, priority);
  else mutated(N.cssSet(slot.handle, property, value, priority));
};
const styleWritable = slot => {
  if (slot.computed) throw new DOMException('Computed styles are read-only', 'NoModificationAllowedError');
};
class CSSStyleDeclaration {
  constructor() { throw new TypeError('Illegal constructor'); }
  get cssText() { const slot = styleHandle(this); return slot.rule ? ruleDeclaration(slot, 'cssText') : slot.computed ? '' : call('cssText', slot.handle); }
  set cssText(value) { const slot = styleHandle(this), text = cssText(value); styleWritable(slot); if (slot.rule) ruleDeclaration(slot, 'text', text); else call('cssText', slot.handle, text); }
  get length() { return styleNames(styleHandle(this)).length; }
  get parentRule() { const slot = styleHandle(this); return slot.rule ? slot.rule.wrapper : null; }
  item(index) { const slot = styleHandle(this); if (!arguments.length) throw new TypeError('expected an index'); const at = +index >>> 0; return styleNames(slot)[at] ?? ''; }
  getPropertyValue(property) { const slot = styleHandle(this); if (!arguments.length) throw new TypeError('expected a property'); return styleValue(slot, cssName(property)); }
  getPropertyPriority(property) { const slot = styleHandle(this); if (!arguments.length) throw new TypeError('expected a property'); const name = cssName(property); return slot.rule ? ruleDeclaration(slot, 'priority', name) : slot.computed ? '' : call('cssPriority', slot.handle, name); }
  setProperty(property, value, priority = '') { const slot = styleHandle(this); if (arguments.length < 2) throw new TypeError('expected property and value'); const name = cssName(property), text = cssText(value), importance = cssText(priority); styleWritable(slot); styleSet(slot, name, text, importance); }
  removeProperty(property) { const slot = styleHandle(this); if (!arguments.length) throw new TypeError('expected a property'); const name = cssName(property); styleWritable(slot); return slot.rule ? ruleDeclaration(slot, 'remove', name) : call('cssRemove', slot.handle, name); }
  *[Symbol.iterator]() { const slot = styleHandle(this); let index = 0; while (index < styleNames(slot).length) yield styleNames(slot)[index++]; }
}
class CSSStyleProperties extends CSSStyleDeclaration {}
const cssAccessors = (attribute, property) => {
  Object.defineProperty(CSSStyleProperties.prototype, attribute, {
    get() { return styleValue(styleHandle(this), property); },
    set(value) { const slot = styleHandle(this), text = cssText(value); styleWritable(slot); styleSet(slot, property, text, ''); },
    configurable: true, enumerable: true
  });
};
for (const property of call('cssProperties')) {
  cssAccessors(property, property);
  const camel = property.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  if (camel !== property) cssAccessors(camel, property);
  if (property.startsWith('-webkit-')) cssAccessors('webkit' + camel.slice('Webkit'.length), property);
}
cssAccessors('cssFloat', 'float');
Object.defineProperty(CSSStyleDeclaration.prototype, Symbol.toStringTag, {value: 'CSSStyleDeclaration', configurable: true});
const styleIndex = key => {
  if (typeof key !== 'string' || !key.length) return false;
  const first = key.charCodeAt(0);
  return first >= 48 && first <= 57 && /^(0|[1-9][0-9]*)$/.test(key) && cssNumber(key) < 4294967295;
};
const declarationFor = slot => {
  const target = Object.create(CSSStyleProperties.prototype);
  const proxy = new Proxy(target, {
    get(target, key, receiver) {
      if (styleIndex(key)) return styleNames(slot)[cssNumber(key)];
      return Reflect.get(target, key, receiver);
    },
    set(target, key, value, receiver) {
      if (styleIndex(key)) return false;
      return Reflect.set(target, key, value, receiver);
    },
    has(target, key) { return styleIndex(key) ? cssNumber(key) < styleNames(slot).length : Reflect.has(target, key); },
    ownKeys(target) { return [...styleNames(slot).map((_, i) => cssString(i)), ...Reflect.ownKeys(target)]; },
    getOwnPropertyDescriptor(target, key) {
      if (styleIndex(key)) {
        const value = styleNames(slot)[cssNumber(key)];
        return value === undefined ? undefined : {value, writable: false, enumerable: true, configurable: true};
      }
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
    defineProperty(target, key, descriptor) { return styleIndex(key) ? false : Reflect.defineProperty(target, key, descriptor); },
    deleteProperty(target, key) { return styleIndex(key) ? false : Reflect.deleteProperty(target, key); },
    preventExtensions() { return false; }
  });
  styleSlots.set(target, slot); styleSlots.set(proxy, slot);
  return proxy;
};
const styleFor = node => {
  let wrapper = styleWrappers.get(node);
  if (wrapper === undefined) styleWrappers.set(node, wrapper = declarationFor({handle: id(node), computed: false}));
  return wrapper;
};
function getComputedStyle(element, pseudoElt = null) {
  if (!arguments.length) throw new TypeError('expected an Element');
  // A discarded window (removed iframe, navigated away) has no view.
  if (realm.discarded) throw new TypeError('no such realm');
  const handle = id(element);
  if (nodeInfo(element).type !== 1) throw new TypeError('expected an Element');
  const pseudo = pseudoElt == null ? '' : cssName(pseudoElt);
  return declarationFor({handle, computed: true, pseudo});
}
Object.assign(globalThis, {CSSStyleDeclaration, CSSStyleProperties, getComputedStyle});
