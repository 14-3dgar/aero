// Experimental binding surface. Replace with generated WebIDL bindings as its
// descriptors/conversions/collections grow; this is not full DOM conformance.
// Runs once per realm: it defines this realm's interfaces on its global and
// registers them with the agent kernel (kernel.js), which owns every slot
// table, so the realms of one agent recognize each other's objects.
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
  // The engine's own globals (worker scopes keep them, workers.js).
  const engineGlobals = new Set(Reflect.ownKeys(globalThis));
  const host = globalThis.__aeroHost;
  delete globalThis.__aeroHost;
  // Typed native table (script/bindings). Hot operations call N.* directly;
  // the JSON `call` remains for operations that are not migrated.
  const N = globalThis.__aeroNative, F = N.flags;
  delete globalThis.__aeroNative;
  const K = globalThis.__aeroKernel;
  delete globalThis.__aeroKernel;
  const stringify = JSON.stringify, parse = JSON.parse;
  // This realm's record in the kernel. `proto` picks the prototype of a node
  // kind for wrappers of nodes whose document belongs to this realm.
  const realmIndex = N.realm(), parentIndex = N.parentRealm();
  const realm = {global: globalThis, index: realmIndex, parent: parentIndex === null ? null : K.realms[parentIndex],
    document: null, protos: [], proto: null, runTask: null};
  Object.setPrototypeOf(realm.protos, null);
  K.realms[realmIndex] = realm;
  let scheduleMutationObservers = () => {};
  // Runs the custom element reactions the natives recorded (custom_elements.js).
  let processReactions = () => {};
  const call = (op, id = 0, ...args) => {
    const result = parse(host(stringify({op, id, args})));
    if (result.mutationPending) scheduleMutationObservers();
    if (F[2]) processReactions();
    if ('error' in result) throw result.exception ? new DOMException(result.error, result.exception) : new TypeError(result.error);
    return result.value;
  };
  // Mutating natives set F[0] when observer or slotchange delivery is pending,
  // F[1] when nodes moved to another realm's document and F[2] when custom
  // element reactions were recorded.
  const mutated = value => {
    if (F[0]) scheduleMutationObservers();
    if (F[1]) adoptedAcross(K.adopted());
    if (F[2]) processReactions();
    return value;
  };
  // Custom elements that moved to another realm's document get their
  // adoptedCallback (custom_elements.js).
  let adoptedAcross = () => {};
  // AERO_CONSOLE_BINDINGS
  // AERO_EXCEPTION_BINDINGS
  // Native errors are thrown through this kernel, which also schedules
  // observer delivery when the failed operation left records pending.
  N.init((name, message, pending) => {
    if (pending) scheduleMutationObservers();
    return name === null ? new TypeError(message) : new DOMException(message, name);
  });
  // AERO_EVENT_BINDINGS
  // AERO_ABORT_BINDINGS
  // Wrappers, their handle/kind brand and the kind facts live in the kernel;
  // wrap() builds a wrapper with the prototypes of its document's realm.
  const handleOf = K.handleOf, kindOf = K.kindOf, wrap = K.wrap;
  implicitTarget = target => handleOf(target) !== undefined;
  const id = node => { const handle = handleOf(node); if (handle === undefined) throw new TypeError('Illegal invocation'); return handle; };
  const nodeInfo = node => { const kind = kindOf(node); if (kind === undefined) throw new TypeError('Illegal invocation'); return kind; };
  const documentThis = node => { if (nodeInfo(node).type !== 9) throw new TypeError('Illegal invocation'); };
  realm.proto = (index, kind) => {
    const existing = realm.protos[index];
    if (existing !== undefined) return existing;
    const {type, local} = kind, html = kind.namespace === 'http://www.w3.org/1999/xhtml';
    const proto = type === 9 ? HTMLDocument.prototype : type === 11 ? (kind.shadow ? ShadowRoot.prototype : DocumentFragment.prototype) : type === 1 ? (kind.template ? HTMLTemplateElement.prototype : kind.slot ? HTMLSlotElement.prototype : kind.script ? HTMLScriptElement.prototype : html ? htmlInterface(local).prototype : kind.namespace === 'http://www.w3.org/2000/svg' ? svgInterface(local).prototype : Element.prototype) : type === 3 ? Text.prototype : type === 8 ? Comment.prototype : type === 10 ? DocumentType.prototype : type === 7 ? ProcessingInstruction.prototype : Node.prototype;
    realm.protos[index] = proto;
    return proto;
  };
  // The tag -> interface table of HTML elements, filled by elements.js and
  // forms.js before any element is wrapped. Names that are not HTML elements
  // are HTMLUnknownElement, except valid custom element names (HTMLElement).
  const htmlInterfaces = Object.create(null);
  const htmlInterface = local => htmlInterfaces[local] ?? (/^[a-z][^A-Z]*-/.test(local) ? HTMLElement : HTMLUnknownElement);
  // SVG elements: a few interfaces by local name, else SVGElement (elements.js).
  const svgInterfaces = Object.create(null);
  const svgInterface = local => svgInterfaces[local] ?? svgInterfaces['*'] ?? Element;
  // The document a node belongs to (itself for documents), for factories.
  const documentHandle = handle => N.ownerDocument(handle) ?? handle;
  // An `on*` attribute change updates the element's event handler; its
  // parser-made attributes are applied first (events.js).
  const handlerAttribute = name => name.length > 2 && (name.charCodeAt(0) | 32) === 111 && (name.charCodeAt(1) | 32) === 110;
  // `exact` keeps the name's case (a no-namespace attribute set through
  // setAttributeNS or an Attr); handler attributes are lowercase then.
  const setAttribute = (handle, name, value, exact = false) => {
    const set = () => mutated(exact ? N.setAttributeNS(handle, '', '', name, value) : N.setAttribute(handle, name, value));
    if (!handlerAttribute(name) || (exact && /[A-Z]/.test(name))) { set(); return; }
    const element = wrap(handle);
    seedHandlers(element);
    set();
    applyHandlerAttribute(element, kindOf(element), name, value, false);
  };
  class Node extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    get nodeType() { return nodeInfo(this).type; }
    get nodeName() { return nodeInfo(this).name; }
    get parentNode() { return wrap(N.parent(id(this))); }
    get parentElement() { const parent = wrap(N.parent(id(this))); return parent !== null && nodeInfo(parent).type === 1 ? parent : null; }
    get ownerDocument() { return wrap(N.ownerDocument(id(this))); }
    get nodeValue() { const type = nodeInfo(this).type; return type === 3 || type === 7 || type === 8 ? N.text(id(this)) : null; }
    set nodeValue(value) { const type = nodeInfo(this).type; if (type === 3 || type === 7 || type === 8) this.textContent = value; }
    get childNodes() { return childNodesFor(this); }
    get firstChild() { return wrap(N.first(id(this))); }
    get lastChild() { return wrap(N.last(id(this))); }
    get nextSibling() { return wrap(N.next(id(this))); }
    get previousSibling() { return wrap(N.previous(id(this))); }
    get textContent() { return N.text(id(this)); }
    set textContent(value) { const handle = id(this); mutated(N.setText(handle, value == null ? '' : String(value))); }
    hasChildNodes() { return N.hasChildNodes(id(this)); }
    appendChild(child) { const handle = id(this); return wrap(mutated(N.insert(handle, id(child), null))); }
    insertBefore(child, before) { const handle = id(this), inserted = id(child); return wrap(mutated(N.insert(handle, inserted, before == null ? null : id(before)))); }
    removeChild(child) { const handle = id(this); return wrap(mutated(N.remove(handle, id(child)))); }
    replaceChild(child, old) { const handle = id(this), inserted = id(child); return wrap(mutated(N.replace(handle, inserted, id(old)))); }
    cloneNode(deep = false) { return wrap(call('clone', id(this), Boolean(deep))); }
    contains(other) { const handle = id(this); return other == null ? false : N.contains(handle, id(other)); }
    get isConnected() { return N.isConnected(id(this)); }
  }
  buildEventPath = (target, composed, type) => {
    if (handleOf(target) === undefined) return {clearTarget: false, entries: [{invocation: target, target, atTarget: true, rootClosed: false, slotClosed: false}]};
    const handle = id(target), flat = N.eventPath(handle, composed, type === 'load'), entries = [];
    // The Window after a realm's document is that realm's global.
    let window = null, lastTarget = 0, wrapped = null;
    for (let i = 1; i < flat.length; i += 3) {
      const invocation = flat[i], targetHandle = flat[i + 1], bits = flat[i + 2];
      if (targetHandle !== lastTarget) { lastTarget = targetHandle; wrapped = wrap(targetHandle); }
      entries.push({invocation: invocation === 0 ? (window ??= K.realmOf(handle).global) : wrap(invocation),
        target: wrapped, atTarget: (bits & 1) !== 0, rootClosed: (bits & 2) !== 0, slotClosed: (bits & 4) !== 0});
    }
    return {clearTarget: flat[0] === 1, entries};
  };
  defaultPassive = (target, type) => {
    if (!['touchstart', 'touchmove', 'wheel', 'mousewheel'].includes(type)) return false;
    if (K.realms.some(record => record !== undefined && record.global === target)) return true;
    if (handleOf(target) === undefined) return false;
    const handle = id(target), owner = documentHandle(handle);
    return handle === owner || handle === N.documentElement(owner) || handle === N.body(owner);
  };
  // AERO_TOKEN_BINDINGS
  // AERO_COLLECTION_BINDINGS
  // AERO_OBSERVER_BINDINGS
  // AERO_STYLE_BINDINGS
  // AERO_MARKUP_BINDINGS
  class Element extends Node {
    get innerHTML() { return call('innerHTML', id(this)); }
    set innerHTML(value) { const handle = id(this); mutated(N.setInnerHTML(handle, markupText(value))); }
    get outerHTML() { return call('outerHTML', id(this)); }
    set outerHTML(value) { const handle = id(this); call('outerHTML', handle, markupText(value)); }
    insertAdjacentHTML(position, text) { const handle = id(this); if (arguments.length < 2) throw new TypeError('expected position and HTML'); call('adjacentHTML', handle, collectionName(position), collectionName(text)); }
    get style() { return styleFor(this); }
    set style(value) { const handle = id(this); call('cssText', handle, cssText(value)); }
    get classList() { return classListFor(this); }
    set classList(value) { this.classList.value = value; }
    get tagName() { return nodeInfo(this).name; }
    get localName() { return nodeInfo(this).local; }
    get namespaceURI() { return nodeInfo(this).namespace; }
    get prefix() { return nodeInfo(this).prefix; }
    get id() { return N.getAttribute(id(this), 'id') ?? ''; }
    set id(value) { setAttribute(id(this), 'id', String(value)); }
    get className() { return N.getAttribute(id(this), 'class') ?? ''; }
    set className(value) { setAttribute(id(this), 'class', String(value)); }
    get children() { return childrenFor(this); }
    get childElementCount() { return N.childElementCount(id(this)); }
    get firstElementChild() { return wrap(N.firstElement(id(this))); }
    get lastElementChild() { return wrap(N.lastElement(id(this))); }
    get nextElementSibling() { return wrap(N.nextElement(id(this))); }
    get previousElementSibling() { return wrap(N.previousElement(id(this))); }
    getAttribute(name) { return N.getAttribute(id(this), String(name)); }
    setAttribute(name, value) { setAttribute(id(this), String(name), String(value)); }
    removeAttribute(name) {
      const handle = id(this);
      name = String(name);
      if (!handlerAttribute(name)) { mutated(N.removeAttribute(handle, name)); return; }
      if (!N.hasAttribute(handle, name)) return;
      seedHandlers(this);
      mutated(N.removeAttribute(handle, name));
      applyHandlerAttribute(this, nodeInfo(this), name, null, false);
    }
    hasAttribute(name) { return N.hasAttribute(id(this), String(name)); }
    getAttributeNames() { return N.attributeNames(id(this)); }
    hasAttributes() { return N.attributeNames(id(this)).length > 0; }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    getElementsByTagName(name) { if (!arguments.length) throw new TypeError('expected a tag'); return descendantElements(this, 'tag', name); }
    getElementsByClassName(names) { if (!arguments.length) throw new TypeError('expected classes'); return descendantElements(this, 'class', names); }
    querySelector(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryFirst(this, selector); }
    matches(selector) { return N.matches(id(this), String(selector)); }
    closest(selector) { return wrap(N.closest(id(this), String(selector))); }
    remove() { const handle = id(this), parent = N.parent(handle); if (parent !== null) mutated(N.remove(parent, handle)); }
  }
  // HTML elements; their members are in elements.js and forms.js. Its
  // constructor makes autonomous custom elements (custom_elements.js); the
  // constructors of the other HTML interfaces reach it and throw.
  let constructHTMLElement = () => { throw new TypeError('Illegal constructor'); };
  class HTMLElement extends Element {
    constructor() { return constructHTMLElement(new.target); }
  }
  class CharacterData extends Node {
    get data() { return this.textContent; }
    set data(value) { this.textContent = String(value); }
    get nextElementSibling() { return wrap(N.nextElement(id(this))); }
    get previousElementSibling() { return wrap(N.previousElement(id(this))); }
  }
  // `new Text()`, `new Comment()` and `new DocumentFragment()` make nodes of
  // this realm's document (a derived constructor may return its object).
  const constructed = (node, target) => {
    if (target !== undefined && Object.getPrototypeOf(node) !== target.prototype && target.prototype !== null && typeof target.prototype === 'object')
      Object.setPrototypeOf(node, target.prototype);
    return node;
  };
  class Text extends CharacterData {
    constructor(data = '') { return constructed(wrap(N.createText(handleOf(document), String(data))), new.target); }
  }
  class Comment extends CharacterData {
    constructor(data = '') { return constructed(wrap(N.createComment(handleOf(document), String(data))), new.target); }
  }
  class DocumentType extends Node {
    get name() { return nodeInfo(this).name; }
    get publicId() { nodeInfo(this); return ''; }
    get systemId() { nodeInfo(this); return ''; }
  }
  class ProcessingInstruction extends CharacterData {
    get target() { return nodeInfo(this).name; }
  }
  class DocumentFragment extends Node {
    constructor() { return constructed(wrap(N.createFragment(handleOf(document))), new.target); }
    get children() { return childrenFor(this); }
    get childElementCount() { return N.childElementCount(id(this)); }
    get firstElementChild() { return wrap(N.firstElement(id(this))); }
    get lastElementChild() { return wrap(N.lastElement(id(this))); }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    querySelector(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryFirst(this, selector); }
  }
  // AERO_GEOMETRY_BINDINGS
  // AERO_SHADOW_BINDINGS
  // AERO_SCRIPT_BINDINGS
  // AERO_STYLESHEET_BINDINGS
  class HTMLTemplateElement extends HTMLElement { get content() { return wrap(N.templateContent(id(this))); } }
  // Window-reflecting event handlers are its members (ui_events.js).
  class HTMLBodyElement extends HTMLElement {}
  class Document extends Node {
    get currentScript() { documentThis(this); return this === document ? wrap(call('currentScript')) : null; }
    createElement(name) { documentThis(this); return wrap(N.createElement(id(this), String(name))); }
    createTextNode(value) { documentThis(this); return wrap(N.createText(id(this), String(value))); }
    createComment(value) { documentThis(this); return wrap(N.createComment(id(this), String(value))); }
    createDocumentFragment() { documentThis(this); return wrap(N.createFragment(id(this))); }
    getElementById(value) { documentThis(this); return wrap(N.getElementById(id(this), String(value))); }
    importNode(node, deep = false) { documentThis(this); return wrap(N.importNode(id(this), id(node), !!deep)); }
    adoptNode(node) { documentThis(this); const handle = id(node); return wrap(mutated(N.adoptNode(id(this), handle))); }
    get defaultView() { documentThis(this); return this === document ? globalThis : null; }
    get children() { return childrenFor(this); }
    get childElementCount() { return N.childElementCount(id(this)); }
    get firstElementChild() { return wrap(N.firstElement(id(this))); }
    get lastElementChild() { return wrap(N.lastElement(id(this))); }
    querySelectorAll(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryNodes(this, selector); }
    getElementsByTagName(name) { if (!arguments.length) throw new TypeError('expected a tag'); return descendantElements(this, 'tag', name); }
    getElementsByClassName(names) { if (!arguments.length) throw new TypeError('expected classes'); return descendantElements(this, 'class', names); }
    getElementsByName(name) { if (!arguments.length) throw new TypeError('expected a name'); return namedNodes(this, name); }
    querySelector(selector) { if (!arguments.length) throw new TypeError('expected a selector'); return queryFirst(this, selector); }
    get documentElement() { documentThis(this); return wrap(N.documentElement(id(this))); }
    get body() { documentThis(this); return wrap(N.body(id(this))); }
    get head() { documentThis(this); return wrap(N.head(id(this))); }
  }
  // Every document is an HTML document here (no XML documents).
  class HTMLDocument extends Document {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  // ParentNode: append, prepend and replaceChildren convert their arguments
  // (strings become Text nodes of this node's document) into one node.
  const convertNodes = (parent, items) => {
    const owner = documentHandle(id(parent));
    const node = item => handleOf(item) !== undefined ? item : wrap(N.createText(owner, String(item)));
    if (items.length === 1) return node(items[0]);
    const fragment = wrap(N.createFragment(owner));
    for (const item of items) fragment.appendChild(node(item));
    return fragment;
  };
  for (const prototype of [Element.prototype, Document.prototype, DocumentFragment.prototype]) {
    Object.defineProperties(prototype, {
      append: {value: function append(...items) { id(this); if (items.length) this.appendChild(convertNodes(this, items)); }, writable: true, configurable: true},
      prepend: {value: function prepend(...items) { id(this); if (items.length) this.insertBefore(convertNodes(this, items), this.firstChild); }, writable: true, configurable: true},
      replaceChildren: {value: function replaceChildren(...items) {
        const handle = id(this);
        let fragment = null;
        if (items.length) {
          const node = convertNodes(this, items);
          if (nodeInfo(node).type === 11) fragment = node;
          else { fragment = wrap(N.createFragment(documentHandle(handle))); fragment.appendChild(node); }
        }
        mutated(N.replaceChildren(handle, fragment === null ? null : id(fragment)));
      }, writable: true, configurable: true},
    });
  }
  for (const [name, value] of Object.entries({ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2,
    TEXT_NODE: 3, CDATA_SECTION_NODE: 4, ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6,
    PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, NOTATION_NODE: 12})) {
    Object.defineProperty(Node, name, {value, enumerable: true});
    Object.defineProperty(Node.prototype, name, {value, enumerable: true});
  }
  Object.assign(globalThis, {Node, Element, HTMLElement, HTMLTemplateElement, HTMLBodyElement, CharacterData, Text, Comment, Document, HTMLDocument, DocumentFragment, DocumentType, ProcessingInstruction});
  const document = wrap(call('document'));
  realm.document = document;
  // A worker's realm keeps its document internally (URL, origin, loader)
  // and exposes neither.
  if (!N.isWorker()) {
    Object.defineProperty(globalThis, 'document', {value: document, enumerable: true});
    Object.defineProperty(globalThis, 'window', {value: globalThis, enumerable: true});
  }
  for (const [name, key] of Object.entries({innerWidth: 'width', innerHeight: 'height', scrollY: 'scrollY', pageYOffset: 'scrollY'})) {
    Object.defineProperty(globalThis, name, {get() { return call('viewport')[key]; }, enumerable: true, configurable: true});
  }
  for (const name of ['scrollX', 'pageXOffset']) {
    Object.defineProperty(globalThis, name, {get() { return 0; }, enumerable: true, configurable: true});
  }
  // AERO_LIFECYCLE
  // AERO_MESSAGING
  // AERO_PERFORMANCE
  // AERO_WINDOW
  // AERO_URL
  // AERO_STREAMS
  // AERO_FETCH
  // AERO_NAVIGATION
  // AERO_UI_EVENTS
  // AERO_LAYOUT_OBSERVERS
  // AERO_ELEMENTS
  // AERO_FORMS
  // AERO_CANVAS
  // AERO_IFRAME
  // AERO_STORAGE
  // AERO_ENCODING
  // AERO_MEDIA
  // AERO_XHR
  // AERO_WEBSOCKET
  // AERO_PLATFORM
  // AERO_NODES
  // AERO_TRAVERSAL
  // AERO_STYLESHEETS
  // AERO_CUSTOM_ELEMENTS
  // AERO_INPUT
  // AERO_WORKERS
})();
