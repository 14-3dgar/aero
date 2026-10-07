// Native tree metadata determines identity, connectivity and assignment. These
// wrappers never cache assignment lists or convert shadow edges to DOM parents.
const shadowDictionary = value => {
  if (value == null) return {};
  if (typeof value !== 'object' && typeof value !== 'function') throw new TypeError('expected a dictionary');
  return value;
};
const shadowInfo = node => call('shadowInfo', id(node));
const slotHandle = node => {
  const handle = id(node);
  if (!call('describe', handle).slot) throw new TypeError('Illegal invocation');
  return handle;
};
class ShadowRoot extends DocumentFragment {
  get host() { return wrap(shadowInfo(this).host); }
  get mode() { return shadowInfo(this).mode; }
  get delegatesFocus() { return shadowInfo(this).delegatesFocus; }
  get clonable() { return shadowInfo(this).clonable; }
  get serializable() { return shadowInfo(this).serializable; }
  get slotAssignment() { return shadowInfo(this).slotAssignment; }
  get innerHTML() { shadowInfo(this); return call('innerHTML', id(this)); }
  set innerHTML(value) { shadowInfo(this); call('innerHTML', id(this), markupText(value)); }
}
class HTMLSlotElement extends Element {
  get name() { slotHandle(this); return this.getAttribute('name') || ''; }
  set name(value) { const handle = slotHandle(this); call('setAttribute', handle, 'name', collectionName(value)); }
  assign(...nodes) {
    const handle = slotHandle(this);
    const handles = nodes.map(node => {
      const handle = id(node), type = call('describe', handle).type;
      if (type !== 1 && type !== 3) throw new TypeError('expected an Element or Text');
      return handle;
    });
    call('assignSlot', handle, handles);
  }
  assignedNodes(options) {
    const handle = slotHandle(this), flatten = Boolean(shadowDictionary(options).flatten);
    return call('assignedNodes', handle, flatten).map(wrap);
  }
  assignedElements(options) {
    return HTMLSlotElement.prototype.assignedNodes.call(this, options).filter(node => node.nodeType === 1);
  }
}
Object.defineProperties(Element.prototype, {
  attachShadow: {enumerable: true, configurable: true, writable: true, value: function(init) {
    const handle = id(this);
    if (call('describe', handle).type !== 1) throw new TypeError('Illegal invocation');
    if (!arguments.length) throw new TypeError('expected shadow options');
    const options = shadowDictionary(init);
    // Dictionary conversion reads members in WebIDL lexicographic order before
    // the native attachment can mutate or allocate anything.
    const clonable = Boolean(options.clonable);
    const registry = options.customElementRegistry;
    if (registry != null) throw new TypeError('CustomElementRegistry is not implemented');
    const delegatesFocus = Boolean(options.delegatesFocus);
    const rawMode = options.mode;
    if (rawMode === undefined) throw new TypeError('mode is required');
    const mode = collectionName(rawMode);
    if (mode !== 'open' && mode !== 'closed') throw new TypeError('invalid shadow mode');
    const serializable = Boolean(options.serializable);
    const rawAssignment = options.slotAssignment;
    const slotAssignment = rawAssignment === undefined ? 'named' : collectionName(rawAssignment);
    if (slotAssignment !== 'named' && slotAssignment !== 'manual') throw new TypeError('invalid slot assignment');
    return wrap(call('attachShadow', handle, {clonable, delegatesFocus, mode, serializable, slotAssignment}));
  }},
  shadowRoot: {enumerable: true, configurable: true, get() { return wrap(call('shadowRoot', id(this))); }},
  slot: {enumerable: true, configurable: true,
    get() { const handle = id(this); if (call('describe', handle).type !== 1) throw new TypeError('Illegal invocation'); return call('getAttribute', handle, 'slot') || ''; },
    set(value) { const handle = id(this); if (call('describe', handle).type !== 1) throw new TypeError('Illegal invocation'); call('setAttribute', handle, 'slot', collectionName(value)); }},
});
for (const prototype of [Element.prototype, Text.prototype]) {
  Object.defineProperty(prototype, 'assignedSlot', {enumerable: true, configurable: true,
    get() { return wrap(call('assignedSlot', id(this))); }});
}
Object.defineProperty(Node.prototype, 'getRootNode', {enumerable: true, configurable: true, writable: true,
  value: function(options) { const handle = id(this), composed = Boolean(shadowDictionary(options).composed); return wrap(call('treeRoot', handle, composed)); }});
Object.defineProperty(DocumentFragment.prototype, 'getElementById', {enumerable: true, configurable: true, writable: true,
  value: function(value) { const handle = id(this); if (!arguments.length) throw new TypeError('expected an ID'); return wrap(call('rootId', handle, collectionName(value))); }});
for (const [name, prototype] of [['ShadowRoot', ShadowRoot.prototype], ['HTMLSlotElement', HTMLSlotElement.prototype]]) {
  Object.defineProperty(prototype, Symbol.toStringTag, {value: name, configurable: true});
  for (const name of Object.getOwnPropertyNames(prototype)) {
    if (name !== 'constructor') Object.defineProperty(prototype, name, {enumerable: true});
  }
}
Object.assign(globalThis, {ShadowRoot, HTMLSlotElement});
