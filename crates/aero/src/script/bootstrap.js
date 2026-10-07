// Experimental binding surface. Replace with generated WebIDL bindings as its
// descriptors/conversions/collections grow; this is not full DOM conformance.
(() => {
  'use strict';
  const host = globalThis.__aeroHost;
  delete globalThis.__aeroHost;
  const stringify = JSON.stringify, parse = JSON.parse;
  const ids = new WeakMap(), wrappers = new Map();
  let scheduleMutationObservers = () => {};
  const call = (op, id = 0, ...args) => {
    const result = parse(host(stringify({op, id, args})));
    if (result.mutationPending) scheduleMutationObservers();
    if ('error' in result) throw result.exception ? new DOMException(result.error, result.exception) : new TypeError(result.error);
    return result.value;
  };
  // AERO_EXCEPTION_BINDINGS
  // AERO_EVENT_BINDINGS
  // AERO_ABORT_BINDINGS
  const id = node => { if (!ids.has(node)) throw new TypeError('Illegal invocation'); return ids.get(node); };
  const wrap = handle => {
    if (handle === null) return null;
    if (wrappers.has(handle)) return wrappers.get(handle);
    const info = call('describe', handle);
    const proto = info.type === 9 ? Document.prototype : info.type === 11 ? (info.shadow ? ShadowRoot.prototype : DocumentFragment.prototype) : info.type === 1 ? (info.template ? HTMLTemplateElement.prototype : info.slot ? HTMLSlotElement.prototype : info.script ? HTMLScriptElement.prototype : info.namespace === 'http://www.w3.org/1999/xhtml' && info.local === 'link' ? HTMLLinkElement.prototype : info.namespace === 'http://www.w3.org/1999/xhtml' && info.local === 'style' ? HTMLStyleElement.prototype : Element.prototype) : info.type === 3 ? Text.prototype : info.type === 8 ? Comment.prototype : Node.prototype;
    const node = Object.create(proto);
    ids.set(node, handle); wrappers.set(handle, node);
    registerTarget(node);
    return node;
  };
  class Node extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    get nodeType() { return call('describe', id(this)).type; }
    get nodeName() { return call('describe', id(this)).name; }
    get parentNode() { return wrap(call('parent', id(this))); }
    get parentElement() { const parent = this.parentNode; return parent?.nodeType === 1 ? parent : null; }
    get ownerDocument() { return wrap(call('ownerDocument', id(this))); }
    get nodeValue() { return [3, 7, 8].includes(this.nodeType) ? this.textContent : null; }
    set nodeValue(value) { if ([3, 7, 8].includes(this.nodeType)) this.textContent = value; }
    get childNodes() { return childNodesFor(this); }
    get firstChild() { return wrap(call('navigation', id(this), 'first')); }
    get lastChild() { return wrap(call('navigation', id(this), 'last')); }
    get nextSibling() { return wrap(call('navigation', id(this), 'next')); }
    get previousSibling() { return wrap(call('navigation', id(this), 'previous')); }
    get textContent() { return call('text', id(this)); }
    set textContent(value) { call('setText', id(this), value == null ? '' : String(value)); }
    appendChild(child) { return wrap(call('insert', id(this), id(child), null)); }
    insertBefore(child, before) { return wrap(call('insert', id(this), id(child), before == null ? null : id(before))); }
    removeChild(child) { return wrap(call('remove', id(this), id(child))); }
    replaceChild(child, old) { return wrap(call('replace', id(this), id(child), id(old))); }
    cloneNode(deep = false) { return wrap(call('clone', id(this), Boolean(deep))); }
    contains(other) { while (other) { if (other === this) return true; other = other.parentNode; } return false; }
    get isConnected() { return call('isConnected', id(this)); }
  }
  buildEventPath = (target, composed, type) => {
    if (!ids.has(target)) return {clearTarget: false, entries: [{invocation: target, target, atTarget: true, rootClosed: false, slotClosed: false}]};
    const result = call('eventPath', id(target), composed, type);
    for (const entry of result.entries) {
      entry.invocation = entry.invocation === null ? globalThis : wrap(entry.invocation);
      entry.target = wrap(entry.target);
    }
    return result;
  };
  defaultPassive = (target, type) => {
    if (!['touchstart', 'touchmove', 'wheel', 'mousewheel'].includes(type)) return false;
    if (target === globalThis) return true;
    if (!ids.has(target)) return false;
    const handle = id(target), owner = call('ownerDocument', handle);
    const documentHandle = owner === null ? handle : owner;
    return handle === documentHandle ||
      handle === call('query', documentHandle, 'html')[0] ||
      handle === call('query', documentHandle, 'body')[0];
  };
  // AERO_TOKEN_BINDINGS
  // AERO_COLLECTION_BINDINGS
  // AERO_OBSERVER_BINDINGS
  // AERO_STYLE_BINDINGS
  // AERO_MARKUP_BINDINGS
  class Element extends Node {
    get innerHTML() { return call('innerHTML', id(this)); }
    set innerHTML(value) { const handle = id(this); call('innerHTML', handle, markupText(value)); }
    get outerHTML() { return call('outerHTML', id(this)); }
    set outerHTML(value) { const handle = id(this); call('outerHTML', handle, markupText(value)); }
    insertAdjacentHTML(position, text) { const handle = id(this); if (arguments.length < 2) throw new TypeError('expected position and HTML'); call('adjacentHTML', handle, collectionName(position), collectionName(text)); }
    get style() { return styleFor(this); }
    set style(value) { const handle = id(this); call('cssText', handle, cssText(value)); }
    get classList() { return classListFor(this); }
    set classList(value) { this.classList.value = value; }
    get tagName() { return this.nodeName; }
    get localName() { return call('describe', id(this)).local; }
    get namespaceURI() { return call('describe', id(this)).namespace; }
    get prefix() { return call('describe', id(this)).prefix; }
    get id() { return this.getAttribute('id') || ''; }
    set id(value) { this.setAttribute('id', value); }
    get className() { return this.getAttribute('class') || ''; }
    set className(value) { this.setAttribute('class', value); }
    get children() { return childrenFor(this); }
    get childElementCount() { return this.children.length; }
    get firstElementChild() { return this.children[0] || null; }
    get lastElementChild() { const children = this.children; return children[children.length - 1] || null; }
    get nextElementSibling() { let node = this.nextSibling; while (node && node.nodeType !== 1) node = node.nextSibling; return node; }
    get previousElementSibling() { let node = this.previousSibling; while (node && node.nodeType !== 1) node = node.previousSibling; return node; }
    getAttribute(name) { return call('getAttribute', id(this), String(name)); }
    setAttribute(name, value) { call('setAttribute', id(this), String(name), String(value)); }
    removeAttribute(name) { call('removeAttribute', id(this), String(name)); }
    hasAttribute(name) { return this.getAttribute(name) !== null; }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    getElementsByTagName(name) { if (!arguments.length) throw new TypeError('expected a tag'); return descendantElements(this, 'tag', name); }
    getElementsByClassName(names) { if (!arguments.length) throw new TypeError('expected classes'); return descendantElements(this, 'class', names); }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    matches(selector) { return call('matches', id(this), String(selector)); }
    closest(selector) { return wrap(call('closest', id(this), String(selector))); }
    remove() { this.parentNode?.removeChild(this); }
    append(...items) { for (const item of items) this.appendChild(item instanceof Node ? item : document.createTextNode(String(item))); }
  }
  class CharacterData extends Node { get data() { return this.textContent; } set data(value) { this.textContent = String(value); } }
  class Text extends CharacterData {}
  class Comment extends CharacterData {}
  class DocumentFragment extends Node {
    get children() { return childrenFor(this); }
    get childElementCount() { return this.children.length; }
    get firstElementChild() { return this.children[0] || null; }
    get lastElementChild() { const children = this.children; return children[children.length - 1] || null; }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  }
  // AERO_GEOMETRY_BINDINGS
  // AERO_SHADOW_BINDINGS
  // AERO_SCRIPT_BINDINGS
  // AERO_STYLESHEET_BINDINGS
  class HTMLTemplateElement extends Element { get content() { return wrap(call('templateContent', id(this))); } }
  class Document extends Node {
    get currentScript() { return wrap(call('currentScript')); }
    createElement(name) { return wrap(call('createElement', 0, String(name))); }
    createTextNode(value) { return wrap(call('createText', 0, String(value))); }
    createComment(value) { return wrap(call('createComment', 0, String(value))); }
    createDocumentFragment() { return wrap(call('createFragment')); }
    getElementById(value) { return wrap(call('getElementById', 0, String(value))); }
    get children() { return childrenFor(this); }
    get childElementCount() { return this.children.length; }
    get firstElementChild() { return this.children[0] || null; }
    get lastElementChild() { const children = this.children; return children[children.length - 1] || null; }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    getElementsByTagName(name) { if (!arguments.length) throw new TypeError('expected a tag'); return descendantElements(this, 'tag', name); }
    getElementsByClassName(names) { if (!arguments.length) throw new TypeError('expected classes'); return descendantElements(this, 'class', names); }
    getElementsByName(name) { if (!arguments.length) throw new TypeError('expected a name'); return namedNodes(this, name); }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    get documentElement() { return this.firstElementChild; }
    get body() { return this.querySelector('body'); }
    get head() { return this.querySelector('head'); }
  }
  for (const [name, value] of Object.entries({ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2,
    TEXT_NODE: 3, CDATA_SECTION_NODE: 4, ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6,
    PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, NOTATION_NODE: 12})) {
    Object.defineProperty(Node, name, {value, enumerable: true});
    Object.defineProperty(Node.prototype, name, {value, enumerable: true});
  }
  Object.assign(globalThis, {Node, Element, HTMLElement: Element, HTMLTemplateElement, CharacterData, Text, Comment, Document, DocumentFragment});
  const document = wrap(call('document'));
  Object.defineProperty(globalThis, 'document', {value: document, enumerable: true});
  Object.defineProperty(globalThis, 'window', {value: globalThis});
  for (const [name, key] of Object.entries({innerWidth: 'width', innerHeight: 'height', scrollY: 'scrollY', pageYOffset: 'scrollY'})) {
    Object.defineProperty(globalThis, name, {get() { return call('viewport')[key]; }, enumerable: true, configurable: true});
  }
  for (const name of ['scrollX', 'pageXOffset']) {
    Object.defineProperty(globalThis, name, {get() { return 0; }, enumerable: true, configurable: true});
  }
  // Experimental native activation bridge. Events remain untrusted until the
  // full input/default-action pipeline and WebIDL event bindings are implemented.
  Object.defineProperty(globalThis, Symbol.for('aero.input'), {value: Object.freeze({
    click(handle, x, y) {
      const event = new Event('click', {bubbles: true, cancelable: true, composed: true});
      Object.defineProperties(event, {
        clientX: {value: x}, clientY: {value: y}, button: {value: 0}, buttons: {value: 0},
      });
      call('inputResult', 0, wrap(handle).dispatchEvent(event));
    },
  })});
  // AERO_LIFECYCLE
})();
