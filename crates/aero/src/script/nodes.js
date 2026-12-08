  // Node and Element members of DOM §4.4-4.11 beyond the core tree: Attr
  // and NamedNodeMap, namespaced attributes, ChildNode (before, after,
  // replaceWith), insertAdjacentElement/Text, compareDocumentPosition,
  // isEqualNode, normalize, CharacterData editing, splitText/wholeText,
  // namespace lookup, createElementNS/createAttribute, and the CSSOM View
  // client/scroll members and elementFromPoint. Members are configurable
  // accessors and methods on the prototypes.
  // References: https://dom.spec.whatwg.org/#interface-attr, #namednodemap,
  // #interface-childnode, #dom-node-comparedocumentposition,
  // #interface-characterdata, #validate-and-extract,
  // https://drafts.csswg.org/cssom-view/#extension-to-the-element-interface.
  const XML_NS = 'http://www.w3.org/XML/1998/namespace', XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
  const nodeMembers = (prototype, members) => {
    for (const key of Reflect.ownKeys(members)) {
      const descriptor = Object.getOwnPropertyDescriptor(members, key);
      if ('value' in descriptor) descriptor.writable = true;
      descriptor.enumerable = true; descriptor.configurable = true;
      Object.defineProperty(prototype, key, descriptor);
    }
  };
  const typeOf = node => nodeInfo(node).type;
  const characterType = type => type === 3 || type === 7 || type === 8;
  // The number of children (or the data length) of a node: its "length".
  const nodeLength = handle => {
    const type = kindOf(wrap(handle)).type;
    if (type === 10) return 0;
    if (characterType(type)) return N.text(handle).length;
    let count = 0;
    for (let child = N.first(handle); child !== null; child = N.next(child)) count++;
    return count;
  };
  const indexOf = handle => {
    let index = 0;
    for (let sibling = N.previous(handle); sibling !== null; sibling = N.previous(sibling)) index++;
    return index;
  };

  // Names: XML Name and QName productions (validate and extract).
  const NAME_START = ':A-Z_a-z\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C-\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\uD800-\\uDBFF\\uDC00-\\uDFFF';
  const NAME_CHAR = NAME_START + '\\-.0-9\\u00B7\\u0300-\\u036F\\u203F-\\u2040';
  const xmlName = new RegExp(`^[${NAME_START}][${NAME_CHAR}]*$`);
  const validName = name => {
    const len = name.length;
    if (len > 0) {
      const c0 = name.charCodeAt(0);
      if ((c0 >= 97 && c0 <= 122) || (c0 >= 65 && c0 <= 90) || c0 === 95 || c0 === 58) {
        let ascii = true;
        for (let i = 1; i < len; i++) {
          const c = name.charCodeAt(i);
          if (!((c >= 97 && c <= 122) || (c >= 65 && c <= 90) || (c >= 48 && c <= 57) || c === 45 || c === 95 || c === 46 || c === 58)) {
            ascii = false;
            break;
          }
        }
        if (ascii) return;
      }
    }
    if (!xmlName.test(name)) throw new DOMException(`'${name}' is not a valid name`, 'InvalidCharacterError');
  };
  const validateAndExtract = (namespace, qualifiedName) => {
    namespace = namespace == null || namespace === '' ? null : String(namespace);
    qualifiedName = String(qualifiedName);
    validName(qualifiedName);
    let prefix = null, local = qualifiedName;
    const colon = qualifiedName.indexOf(':');
    if (colon !== -1) {
      prefix = qualifiedName.slice(0, colon); local = qualifiedName.slice(colon + 1);
      if (prefix === '' || local === '' || local.includes(':') || !xmlName.test(local))
        throw new DOMException(`'${qualifiedName}' is not a valid qualified name`, 'InvalidCharacterError');
    }
    const fail = () => { throw new DOMException(`invalid namespace for '${qualifiedName}'`, 'NamespaceError'); };
    if (prefix !== null && namespace === null) fail();
    if (prefix === 'xml' && namespace !== XML_NS) fail();
    if ((qualifiedName === 'xmlns' || prefix === 'xmlns') !== (namespace === XMLNS_NS)) fail();
    return {namespace, prefix, local};
  };

  // Attr nodes are not in the native tree: an Attr names an attribute
  // (namespace and local name) of its element, or holds its own value when
  // it has no element. One Attr per element attribute while it exists.
  const attrSlots = K.slots('attrs'), attrCaches = K.slots('attrCaches'), attributeMaps = K.slots('attributeMaps');
  const attrState = attr => {
    const state = attrSlots.get(attr);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const qualified = state => state.prefix === null ? state.local : `${state.prefix}:${state.local}`;
  // The element of a live Attr, or null once its attribute is gone (the
  // last value read stays the Attr's value).
  const attrElement = state => {
    if (state.element === null) return null;
    const value = N.getAttributeNS(handleOf(state.element), state.namespace ?? '', state.local);
    if (value === null) { state.element = null; return null; }
    state.value = value;
    return state.element;
  };
  const newAttr = (element, document, namespace, prefix, local, value) => {
    const attr = Object.create(Attr.prototype);
    registerTarget(attr);
    attrSlots.set(attr, {element, document, namespace, prefix, local, value});
    return attr;
  };
  // The Attr of an element's attribute (namespace '' or null for none).
  const attrFor = (element, namespace, prefix, local, value) => {
    namespace = namespace === '' ? null : namespace;
    let cache = attrCaches.get(element);
    if (cache === undefined) attrCaches.set(element, cache = new Map());
    const key = `${namespace ?? ''}\u0000${local}`;
    const existing = cache.get(key);
    if (existing !== undefined && attrSlots.get(existing).element === element) {
      attrSlots.get(existing).value = value;
      return existing;
    }
    const attr = newAttr(element, wrap(N.ownerDocument(handleOf(element))), namespace, prefix === '' ? null : prefix, local, value);
    cache.set(key, attr);
    return attr;
  };
  // The attribute list as [namespace, prefix, local, value] records.
  const attributeRecords = handle => {
    const flat = N.attributes(handle), records = [];
    for (let index = 0; index < flat.length; index += 4) records.push([flat[index], flat[index + 1], flat[index + 2], flat[index + 3]]);
    return records;
  };
  // "Get an attribute by name": HTML elements of HTML documents match the
  // lowercased qualified name.
  const recordByName = (element, name) => {
    const kind = nodeInfo(element);
    if (kind.namespace === HTML_NAMESPACE) name = name.toLowerCase();
    return attributeRecords(handleOf(element)).find(([, prefix, local]) => (prefix === '' ? local : `${prefix}:${local}`) === name);
  };
  const attrOfRecord = (element, record) => record === undefined ? null : attrFor(element, record[0], record[1], record[2], record[3]);
  // Sets `attr` on `element` (setAttributeNode): returns the replaced Attr.
  const setAttrNode = (element, attr) => {
    const state = attrState(attr), handle = id(element);
    const owner = attrElement(state);
    if (owner !== null && owner !== element) throw new DOMException('The attribute is in use', 'InUseAttributeError');
    if (owner === element) return attr;
    const record = attributeRecords(handle).find(([namespace, , local]) => namespace === (state.namespace ?? '') && local === state.local);
    const old = attrOfRecord(element, record);
    if (old !== null) { const oldState = attrSlots.get(old); oldState.element = null; }
    mutated(N.setAttributeNS(handle, state.namespace ?? '', state.prefix ?? '', state.local, state.value));
    state.element = element; state.document = wrap(N.ownerDocument(handle));
    let cache = attrCaches.get(element);
    if (cache === undefined) attrCaches.set(element, cache = new Map());
    cache.set(`${state.namespace ?? ''}\u0000${state.local}`, attr);
    return old;
  };
  const removeAttrNode = (element, attr) => {
    const state = attrState(attr), handle = id(element);
    if (attrElement(state) !== element) throw new DOMException('The attribute is not on this element', 'NotFoundError');
    removeAttributeOfRecord(handle, state.namespace ?? '', state.local);
    state.element = null;
    return attr;
  };
  // Removes through the `on*` handler path for no-namespace attributes.
  const removeAttributeOfRecord = (handle, namespace, local) => {
    if (namespace === '') wrap(handle).removeAttribute(local);
    else mutated(N.removeAttributeNS(handle, namespace, local));
  };
  class Attr extends Node {
    get nodeType() { attrState(this); return 2; }
    get nodeName() { return qualified(attrState(this)); }
    get name() { return qualified(attrState(this)); }
    get localName() { return attrState(this).local; }
    get namespaceURI() { return attrState(this).namespace; }
    get prefix() { return attrState(this).prefix; }
    get value() { const state = attrState(this); attrElement(state); return state.value; }
    set value(value) {
      const state = attrState(this), element = attrElement(state);
      value = String(value);
      if (element === null) { state.value = value; return; }
      const handle = handleOf(element);
      if (state.namespace === null) setAttribute(handle, qualified(state), value, true);
      else mutated(N.setAttributeNS(handle, state.namespace, state.prefix ?? '', state.local, value));
      state.value = value;
    }
    get nodeValue() { return this.value; }
    set nodeValue(value) { this.value = value === null ? '' : value; }
    get textContent() { return this.value; }
    set textContent(value) { this.value = value === null ? '' : value; }
    get ownerElement() { return attrElement(attrState(this)); }
    get ownerDocument() { return attrState(this).document; }
    get specified() { attrState(this); return true; }
    get parentNode() { attrState(this); return null; }
    get parentElement() { attrState(this); return null; }
    get firstChild() { attrState(this); return null; }
    get lastChild() { attrState(this); return null; }
    get previousSibling() { attrState(this); return null; }
    get nextSibling() { attrState(this); return null; }
    get isConnected() { attrState(this); return false; }
    get childNodes() { attrState(this); return makeCollection(() => []); }
    hasChildNodes() { attrState(this); return false; }
    contains(other) { return other === this; }
    cloneNode() {
      const state = attrState(this);
      return newAttr(null, state.document, state.namespace, state.prefix, state.local, this.value);
    }
    getRootNode() { attrState(this); return this; }
  }
  // NamedNodeMap: a live view of an element's attribute list, with indexed
  // and (qualified) name properties.
  const mapElement = map => {
    const element = attributeMaps.get(map);
    if (element === undefined) throw new TypeError('Illegal invocation');
    return element;
  };
  class NamedNodeMap {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return N.attributes(handleOf(mapElement(this))).length / 4; }
    item(index) {
      const element = mapElement(this);
      if (!arguments.length) throw new TypeError('expected an index');
      return attrOfRecord(element, attributeRecords(handleOf(element))[+index >>> 0]);
    }
    getNamedItem(name) { const element = mapElement(this); return attrOfRecord(element, recordByName(element, String(name))); }
    getNamedItemNS(namespace, local) { return mapElement(this).getAttributeNodeNS(namespace, local); }
    setNamedItem(attr) { return setAttrNode(mapElement(this), attr); }
    setNamedItemNS(attr) { return setAttrNode(mapElement(this), attr); }
    removeNamedItem(name) {
      const element = mapElement(this), attr = attrOfRecord(element, recordByName(element, String(name)));
      if (attr === null) throw new DOMException(`No attribute named '${name}'`, 'NotFoundError');
      return removeAttrNode(element, attr);
    }
    removeNamedItemNS(namespace, local) {
      const element = mapElement(this), attr = element.getAttributeNodeNS(namespace, local);
      if (attr === null) throw new DOMException(`No attribute named '${local}'`, 'NotFoundError');
      return removeAttrNode(element, attr);
    }
    *[Symbol.iterator]() {
      const element = mapElement(this);
      for (let index = 0; ; index++) {
        const record = attributeRecords(handleOf(element))[index];
        if (record === undefined) return;
        yield attrOfRecord(element, record);
      }
    }
  }
  const mapIndex = key => typeof key === 'string' && /^(0|[1-9][0-9]*)$/.test(key) && Number(key) < 4294967295;
  const attributeMap = element => {
    let map = attributeMaps.get(element);
    if (map !== undefined) return map;
    const handle = handleOf(element);
    const named = (target, key) => {
      if (typeof key !== 'string' || mapIndex(key) || Reflect.has(target, key)) return undefined;
      return recordByName(element, key);
    };
    const target = Object.create(NamedNodeMap.prototype);
    const proxy = new Proxy(target, {
      get(target, key, receiver) {
        if (mapIndex(key)) return attrOfRecord(element, attributeRecords(handle)[Number(key)]) ?? undefined;
        const record = named(target, key);
        return record !== undefined ? attrOfRecord(element, record) : Reflect.get(target, key, receiver);
      },
      has(target, key) { return mapIndex(key) ? Number(key) < N.attributes(handle).length / 4 : named(target, key) !== undefined || Reflect.has(target, key); },
      ownKeys(target) {
        const records = attributeRecords(handle), keys = records.map((_, index) => String(index));
        for (const [, prefix, local] of records) {
          const name = prefix === '' ? local : `${prefix}:${local}`;
          if (!keys.includes(name) && (nodeInfo(element).namespace !== HTML_NAMESPACE || name === name.toLowerCase())) keys.push(name);
        }
        return [...keys, ...Reflect.ownKeys(target)];
      },
      getOwnPropertyDescriptor(target, key) {
        if (mapIndex(key)) {
          const attr = attrOfRecord(element, attributeRecords(handle)[Number(key)]);
          return attr === null ? undefined : {value: attr, writable: false, enumerable: true, configurable: true};
        }
        const record = named(target, key);
        if (record !== undefined) return {value: attrOfRecord(element, record), writable: false, enumerable: false, configurable: true};
        return Reflect.getOwnPropertyDescriptor(target, key);
      },
      set(target, key, value, receiver) { return mapIndex(key) || named(target, key) !== undefined ? false : Reflect.set(target, key, value, receiver); },
      defineProperty(target, key, descriptor) { return mapIndex(key) || named(target, key) !== undefined ? false : Reflect.defineProperty(target, key, descriptor); },
      deleteProperty(target, key) { return mapIndex(key) ? !(Number(key) < N.attributes(handle).length / 4) : named(target, key) !== undefined ? false : Reflect.deleteProperty(target, key); },
      preventExtensions() { return false; },
    });
    attributeMaps.set(target, element); attributeMaps.set(proxy, element);
    attributeMaps.set(element, proxy);
    return proxy;
  };
  const elementThis = node => {
    const handle = id(node);
    if (nodeInfo(node).type !== 1) throw new TypeError('Illegal invocation');
    return handle;
  };
  const namespaceArgument = value => value == null || value === '' ? '' : String(value);
  nodeMembers(Element.prototype, {
    get attributes() { elementThis(this); return attributeMap(this); },
    getAttributeNS(namespace, local) { return N.getAttributeNS(elementThis(this), namespaceArgument(namespace), String(local)); },
    hasAttributeNS(namespace, local) { return N.getAttributeNS(elementThis(this), namespaceArgument(namespace), String(local)) !== null; },
    setAttributeNS(namespace, name, value) {
      const handle = elementThis(this);
      const parts = validateAndExtract(namespace, name);
      value = String(value);
      if (parts.namespace === null) setAttribute(handle, parts.local, value, true);
      else mutated(N.setAttributeNS(handle, parts.namespace, parts.prefix ?? '', parts.local, value));
    },
    removeAttributeNS(namespace, local) {
      const handle = elementThis(this);
      namespace = namespaceArgument(namespace); local = String(local);
      if (N.getAttributeNS(handle, namespace, local) !== null) removeAttributeOfRecord(handle, namespace, local);
    },
    toggleAttribute(name, force = undefined) {
      const handle = elementThis(this);
      name = String(name);
      validName(name);
      const present = N.hasAttribute(handle, name);
      if (!present) {
        if (force === undefined || force) { setAttribute(handle, name, ''); return true; }
        return false;
      }
      if (force === undefined || !force) { this.removeAttribute(name); return false; }
      return true;
    },
    getAttributeNode(name) { elementThis(this); return attrOfRecord(this, recordByName(this, String(name))); },
    getAttributeNodeNS(namespace, local) {
      const handle = elementThis(this);
      namespace = namespaceArgument(namespace); local = String(local);
      return attrOfRecord(this, attributeRecords(handle).find(record => record[0] === namespace && record[2] === local));
    },
    setAttributeNode(attr) { elementThis(this); return setAttrNode(this, attr); },
    setAttributeNodeNS(attr) { elementThis(this); return setAttrNode(this, attr); },
    removeAttributeNode(attr) { elementThis(this); return removeAttrNode(this, attr); },
    webkitMatchesSelector(selector) { return this.matches(selector); },
    insertAdjacentElement(where, element) {
      elementThis(this);
      if (typeOf(element) !== 1) throw new TypeError('expected an Element');
      return insertAdjacent(this, String(where), element);
    },
    insertAdjacentText(where, data) {
      const handle = elementThis(this);
      insertAdjacent(this, String(where), wrap(N.createText(N.ownerDocument(handle), String(data))));
    },
  });
  // The "insert adjacent" steps; null when there is no parent to insert into.
  const insertAdjacent = (element, where, node) => {
    switch (where.toLowerCase()) {
      case 'beforebegin': { const parent = element.parentNode; return parent === null ? null : parent.insertBefore(node, element); }
      case 'afterbegin': return element.insertBefore(node, element.firstChild);
      case 'beforeend': return element.appendChild(node);
      case 'afterend': { const parent = element.parentNode; return parent === null ? null : parent.insertBefore(node, element.nextSibling); }
      default: throw new DOMException(`'${where}' is not a valid position`, 'SyntaxError');
    }
  };

  // ChildNode: before, after and replaceWith insert relative to the first
  // sibling that is not itself being inserted.
  const childNodeMembers = {
    before(...nodes) {
      const parent = this.parentNode;
      if (parent === null) return;
      const moving = new Set(nodes);
      let previous = this.previousSibling;
      while (previous !== null && moving.has(previous)) previous = previous.previousSibling;
      const node = convertNodes(this, nodes);
      parent.insertBefore(node, previous === null ? parent.firstChild : previous.nextSibling);
    },
    after(...nodes) {
      const parent = this.parentNode;
      if (parent === null) return;
      const moving = new Set(nodes);
      let next = this.nextSibling;
      while (next !== null && moving.has(next)) next = next.nextSibling;
      parent.insertBefore(convertNodes(this, nodes), next);
    },
    replaceWith(...nodes) {
      const parent = this.parentNode;
      if (parent === null) return;
      const moving = new Set(nodes);
      let next = this.nextSibling;
      while (next !== null && moving.has(next)) next = next.nextSibling;
      const node = convertNodes(this, nodes);
      if (this.parentNode === parent) parent.replaceChild(node, this);
      else parent.insertBefore(node, next);
    },
  };
  for (const prototype of [Element.prototype, CharacterData.prototype, DocumentType.prototype]) {
    nodeMembers(prototype, childNodeMembers);
    if (prototype !== Element.prototype) {
      Object.defineProperty(prototype, 'remove', {value: function remove() {
        const handle = id(this), parent = N.parent(handle);
        if (parent !== null) mutated(N.remove(parent, handle));
      }, writable: true, enumerable: true, configurable: true});
    }
  }

  // compareDocumentPosition and node equality.
  const POSITION = {DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4,
    DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32};
  for (const [name, value] of Object.entries(POSITION)) {
    Object.defineProperty(Node, name, {value, enumerable: true});
    Object.defineProperty(Node.prototype, name, {value, enumerable: true});
  }
  const isAttr = node => attrSlots.has(node);
  const comparePosition = (reference, other) => {
    if (reference === other) return 0;
    let node1 = other, node2 = reference, attr1 = null, attr2 = null;
    if (isAttr(node1)) { attr1 = node1; node1 = attrElement(attrSlots.get(attr1)); }
    if (isAttr(node2)) {
      attr2 = node2; node2 = attrElement(attrSlots.get(attr2));
      if (attr1 !== null && node1 !== null && node1 === node2) {
        // Two attributes of one element: attribute list order.
        for (const [namespace, , local] of attributeRecords(handleOf(node2))) {
          const matches = attr => { const state = attrSlots.get(attr); return (state.namespace ?? '') === namespace && state.local === local; };
          if (matches(attr1)) return 32 | 2;
          if (matches(attr2)) return 32 | 4;
        }
      }
    }
    if (node1 === null || node2 === null) return 1 | 32 | (node1 === null ? 2 : 4);
    if (node1 === node2) return attr2 !== null ? 8 | 2 : 16 | 4;
    // The position of node1 relative to node2.
    const position = N.comparePosition(id(node2), id(node1));
    if (position & 8) return attr1 === null ? position : 2;
    if (position & 16) return attr2 === null ? position : 4;
    return position;
  };
  const sameNode = (a, b) => {
    if (a === b) return true;
    const typeA = isAttr(a) ? 2 : typeOf(a), typeB = isAttr(b) ? 2 : typeOf(b);
    if (typeA !== typeB) return false;
    switch (typeA) {
      case 10: if (a.name !== b.name || a.publicId !== b.publicId || a.systemId !== b.systemId) return false; break;
      case 1: {
        if (a.namespaceURI !== b.namespaceURI || a.prefix !== b.prefix || a.localName !== b.localName) return false;
        const ours = attributeRecords(handleOf(a)), theirs = attributeRecords(handleOf(b));
        if (ours.length !== theirs.length) return false;
        for (const [namespace, , local, value] of ours) {
          if (!theirs.some(record => record[0] === namespace && record[2] === local && record[3] === value)) return false;
        }
        break;
      }
      case 2: return a.namespaceURI === b.namespaceURI && a.localName === b.localName && a.value === b.value;
      case 7: if (a.target !== b.target || N.text(handleOf(a)) !== N.text(handleOf(b))) return false; break;
      case 3: case 8: if (N.text(handleOf(a)) !== N.text(handleOf(b))) return false; break;
    }
    let x = N.first(handleOf(a)), y = N.first(handleOf(b));
    while (x !== null && y !== null) {
      if (!sameNode(wrap(x), wrap(y))) return false;
      x = N.next(x); y = N.next(y);
    }
    return x === null && y === null;
  };
  // Namespace lookup (locate a namespace / prefix) over elements and their
  // xmlns attributes.
  const locateNamespace = (node, prefix) => {
    const type = isAttr(node) ? 2 : typeOf(node);
    switch (type) {
      case 1: {
        if (prefix === 'xml') return XML_NS;
        if (prefix === 'xmlns') return XMLNS_NS;
        if (node.namespaceURI !== null && node.prefix === prefix) return node.namespaceURI;
        for (const [namespace, attrPrefix, local, value] of attributeRecords(handleOf(node))) {
          if (namespace === XMLNS_NS && ((attrPrefix === 'xmlns' && local === prefix) || (prefix === null && attrPrefix === '' && local === 'xmlns')))
            return value === '' ? null : value;
        }
        const parent = node.parentElement;
        return parent === null ? null : locateNamespace(parent, prefix);
      }
      case 9: { const root = node.documentElement; return root === null ? null : locateNamespace(root, prefix); }
      case 10: case 11: return null;
      case 2: { const element = node.ownerElement; return element === null ? null : locateNamespace(element, prefix); }
      default: { const parent = node.parentElement; return parent === null ? null : locateNamespace(parent, prefix); }
    }
  };
  const locatePrefix = (element, namespace) => {
    if (element.namespaceURI === namespace && element.prefix !== null) return element.prefix;
    for (const [attrNamespace, prefix, local, value] of attributeRecords(handleOf(element))) {
      if (attrNamespace === XMLNS_NS && prefix === 'xmlns' && value === namespace) return local;
    }
    const parent = element.parentElement;
    return parent === null ? null : locatePrefix(parent, namespace);
  };
  nodeMembers(Node.prototype, {
    compareDocumentPosition(other) {
      if (!isAttr(this)) id(this);
      if (!isAttr(other)) id(other);
      return comparePosition(this, other);
    },
    isEqualNode(other) {
      if (!isAttr(this)) id(this);
      return other === null || other === undefined ? false : sameNode(this, other);
    },
    isSameNode(other) { return this === other; },
    normalize() {
      const root = id(this), texts = [];
      for (let node = N.traverse(root, root, true, 4); node !== null; node = N.traverse(root, node, true, 4)) texts.push(node);
      for (const handle of texts) {
        const parent = N.parent(handle);
        if (parent === null || !N.contains(root, handle)) continue;
        let data = N.text(handle);
        if (data === '') { mutated(N.remove(parent, handle)); continue; }
        const following = [];
        for (let next = N.next(handle); next !== null && kindOf(wrap(next)).type === 3; next = N.next(next)) {
          following.push(next); data += N.text(next);
        }
        if (following.length === 0) continue;
        mutated(N.setText(handle, data));
        for (const next of following) mutated(N.remove(parent, next));
      }
    },
    lookupNamespaceURI(prefix) {
      if (!isAttr(this)) id(this);
      return locateNamespace(this, prefix === null || prefix === undefined || prefix === '' ? null : String(prefix));
    },
    lookupPrefix(namespace) {
      if (!isAttr(this)) id(this);
      if (namespace === null || namespace === undefined || namespace === '') return null;
      namespace = String(namespace);
      const type = isAttr(this) ? 2 : typeOf(this);
      const element = type === 1 ? this : type === 9 ? this.documentElement : type === 2 ? this.ownerElement : type === 10 || type === 11 ? null : this.parentElement;
      return element === null ? null : locatePrefix(element, namespace);
    },
    isDefaultNamespace(namespace) {
      if (!isAttr(this)) id(this);
      namespace = namespace === undefined || namespace === null || namespace === '' ? null : String(namespace);
      return locateNamespace(this, null) === namespace;
    },
  });

  // CharacterData editing with UTF-16 offsets (the "replace data" steps).
  const replaceData = (node, offset, count, data) => {
    const handle = id(node), current = N.text(handle);
    offset >>>= 0; count >>>= 0;
    if (offset > current.length) throw new DOMException('Offset is out of range', 'IndexSizeError');
    const end = Math.min(current.length, offset + count);
    mutated(N.setText(handle, current.slice(0, offset) + data + current.slice(end)));
  };
  nodeMembers(CharacterData.prototype, {
    get data() { return N.text(id(this)); },
    set data(value) { const handle = id(this); mutated(N.setText(handle, value === null ? '' : String(value))); },
    get length() { return N.text(id(this)).length; },
    substringData(offset, count) {
      const current = N.text(id(this));
      offset >>>= 0; count >>>= 0;
      if (offset > current.length) throw new DOMException('Offset is out of range', 'IndexSizeError');
      return current.slice(offset, offset + count);
    },
    appendData(data) { replaceData(this, N.text(id(this)).length, 0, String(data)); },
    insertData(offset, data) { replaceData(this, offset, 0, String(data)); },
    deleteData(offset, count) { replaceData(this, offset, count, ''); },
    replaceData(offset, count, data) { replaceData(this, offset, count, String(data)); },
  });
  const textThis = node => { const handle = id(node); if (nodeInfo(node).type !== 3) throw new TypeError('Illegal invocation'); return handle; };
  nodeMembers(Text.prototype, {
    splitText(offset) {
      const handle = textThis(this), data = N.text(handle);
      offset >>>= 0;
      if (offset > data.length) throw new DOMException('Offset is out of range', 'IndexSizeError');
      const created = N.createText(N.ownerDocument(handle), data.slice(offset)), parent = N.parent(handle);
      if (parent !== null) mutated(N.insert(parent, created, N.next(handle)));
      mutated(N.setText(handle, data.slice(0, offset)));
      return wrap(created);
    },
    get wholeText() {
      let first = textThis(this);
      while (N.previous(first) !== null && kindOf(wrap(N.previous(first))).type === 3) first = N.previous(first);
      let text = '';
      for (let node = first; node !== null && kindOf(wrap(node)).type === 3; node = N.next(node)) text += N.text(node);
      return text;
    },
  });

  // Document factories with namespaces, and Attr factories.
  nodeMembers(Document.prototype, {
    createElementNS(namespace, qualifiedName, options = undefined) {
      documentThis(this);
      const {namespace: ns, prefix, local} = validateAndExtract(namespace, qualifiedName);
      if (ns === HTML_NAMESPACE && prefix === null) {
        const custom = createCustomElement(this, local);
        if (custom !== null) return custom;
      }
      return wrap(N.createElementNS(handleOf(this), ns ?? '', prefix ?? '', local));
    },
    createAttribute(localName) {
      documentThis(this);
      localName = String(localName);
      validName(localName);
      return newAttr(null, this, null, null, localName.toLowerCase(), '');
    },
    createAttributeNS(namespace, qualifiedName) {
      documentThis(this);
      const {namespace: ns, prefix, local} = validateAndExtract(namespace, qualifiedName);
      return newAttr(null, this, ns, prefix, local, '');
    },
    createCDATASection() { documentThis(this); throw new DOMException('CDATA sections are not supported in HTML documents', 'NotSupportedError'); },
    get doctype() {
      documentThis(this);
      for (let child = N.first(handleOf(this)); child !== null; child = N.next(child)) {
        if (kindOf(wrap(child)).type === 10) return wrap(child);
      }
      return null;
    },
    get scrollingElement() { documentThis(this); return this.documentElement; },
    elementFromPoint(x, y) {
      documentThis(this);
      // The hit may be in a shadow tree: retarget it to the shadow-including
      // ancestor in this document's tree (CSSOM View, DOM retargeting).
      let element = wrap(N.elementFromPoint(handleOf(this), Number(x), Number(y)));
      while (element !== null) {
        const root = element.getRootNode();
        if (root === this || root.nodeType !== 11 || !root.host) break;
        element = root.host;
      }
      return element;
    },
    elementsFromPoint(x, y) {
      documentThis(this);
      const elements = [];
      for (let element = this.elementFromPoint(x, y); element !== null; element = element.parentElement) elements.push(element);
      return elements;
    },
    caretPositionFromPoint() { documentThis(this); return null; },
    caretRangeFromPoint() { documentThis(this); return null; },
  });
  // Set by custom_elements.js: the synchronously constructed custom element
  // for `name` in `document`, or null.
  let createCustomElement = () => null;

  // CSSOM View: client and scroll areas, and scroll positions. Scroll
  // containers keep theirs in the document (the renderer paints their content
  // moved by it); the scrolling element (the root) reflects the window's.
  const metrics = (element, needScroll = true) => N.scrollMetrics(elementThis(element), needScroll);
  const scrollingRoot = element => {
    const handle = handleOf(element), owner = N.ownerDocument(handle);
    return owner !== null && N.documentElement(owner) === handle;
  };
  const viewOf = element => K.realmOf(handleOf(element)).global;
  // One `scroll` event per scrolled element and task, as for the viewport.
  const scrolledElements = new Set();
  const queueElementScroll = handle => {
    if (scrolledElements.size === 0) {
      postTask(USER_INTERACTION_SOURCE, () => {
        const handles = [...scrolledElements];
        scrolledElements.clear();
        for (const each of handles) dispatchEventInternal(wrap(each), new Event('scroll'), true);
      });
    }
    scrolledElements.add(handle);
  };
  // Scrolls element `handle` to `left`, `top` (null keeps an axis); as the
  // `user` only along overflow: auto/scroll axes. Whether it moved.
  const scrollElementTo = (handle, left, top, user = false) => {
    const moved = N.setScrollOffset(handle, left ?? NaN, top ?? NaN, user ? 1 : 0);
    if (moved) queueElementScroll(handle);
    return moved;
  };
  const scrollTo = (element, left, top) => {
    if (scrollingRoot(element)) { viewOf(element).scrollTo(left ?? viewOf(element).scrollX, top ?? viewOf(element).scrollY); return; }
    const finite = value => value === null ? null : (Number.isFinite(value) ? value : 0);
    scrollElementTo(handleOf(element), finite(left), finite(top));
  };
  const scrollArgs = (element, args, relative) => {
    let left = null, top = null;
    if (args.length === 0 || (args.length === 1 && (args[0] === null || typeof args[0] !== 'object'))) {
      if (args.length === 0) return;
      left = Number(args[0]);
    } else if (args.length === 1) {
      const options = args[0];
      if (options.left !== undefined) left = Number(options.left);
      if (options.top !== undefined) top = Number(options.top);
    } else { left = Number(args[0]); top = Number(args[1]); }
    if (relative) {
      if (left !== null) left += element.scrollLeft;
      if (top !== null) top += element.scrollTop;
    }
    scrollTo(element, left, top);
  };
  // How far to scroll an area spanning `start`..`start + size` so that
  // `target`..`target + length` lands at `align` (start, center, end, nearest).
  const alignDelta = (align, target, length, start, size) => {
    if (align === 'start') return target - start;
    if (align === 'end') return target + length - (start + size);
    if (align === 'center') return target + length / 2 - (start + size / 2);
    if (target < start) return length > size ? target + length - (start + size) : target - start;
    if (target + length > start + size) return length > size ? target - start : target + length - (start + size);
    return 0;
  };
  // "Scroll an element into view": each scroll container from the element up,
  // then the viewport (vertically), brings the element's border box to the
  // `block` (vertical) and `inline` (horizontal) alignment.
  const scrollIntoView = (handle, block = 'start', inline = 'nearest') => {
    const box = () => {
      const rects = N.clientRects(handle);
      return rects.length === 0 ? null : rects.slice(0, 4);
    };
    if (box() === null) return;
    // Ancestors in the flat tree (through shadow roots to their hosts).
    const path = N.eventPath(handle, true, false);
    for (let i = 4; i < path.length; i += 3) {
      const ancestor = path[i];
      if (ancestor === 0 || kindOf(wrap(ancestor)).type !== 1) continue;
      const owner = N.ownerDocument(ancestor);
      if (owner !== null && N.documentElement(owner) === ancestor) break;
      const [clientTop, clientLeft, clientWidth, clientHeight, scrollWidth, scrollHeight] = N.scrollMetrics(ancestor);
      if (scrollWidth <= clientWidth && scrollHeight <= clientHeight) continue;
      const area = N.clientRects(ancestor);
      const [x, y, width, height] = box();
      if (area.length === 0) continue;
      const [left, top] = N.scrollOffset(ancestor);
      const dx = alignDelta(inline, x, width, area[0] + clientLeft, clientWidth);
      const dy = alignDelta(block, y, height, area[1] + clientTop, clientHeight);
      if (dx !== 0 || dy !== 0) scrollElementTo(ancestor, left + dx, top + dy);
    }
    const [, y, , height] = box();
    const view = K.realmOf(handle).global;
    const dy = alignDelta(block, y, height, 0, view.innerHeight);
    if (dy !== 0) view.scrollTo(view.scrollX, view.scrollY + dy);
  };
  const ALIGNMENTS = ['start', 'center', 'end', 'nearest'];
  nodeMembers(Element.prototype, {
    get clientTop() { return Math.round(metrics(this, false)[0]); },
    get clientLeft() { return Math.round(metrics(this, false)[1]); },
    get clientWidth() { return Math.round(metrics(this, false)[2]); },
    get clientHeight() { return Math.round(metrics(this, false)[3]); },
    get scrollWidth() { return Math.round(metrics(this, true)[4]); },
    get scrollHeight() { return Math.round(metrics(this, true)[5]); },
    get scrollTop() {
      elementThis(this);
      if (scrollingRoot(this)) return viewOf(this).scrollY;
      return N.scrollOffset(handleOf(this))[1];
    },
    set scrollTop(value) { elementThis(this); scrollTo(this, null, Number(value)); },
    get scrollLeft() {
      elementThis(this);
      if (scrollingRoot(this)) return viewOf(this).scrollX;
      return N.scrollOffset(handleOf(this))[0];
    },
    set scrollLeft(value) { elementThis(this); scrollTo(this, Number(value), null); },
    scroll(...args) { elementThis(this); scrollArgs(this, args, false); },
    scrollTo(...args) { elementThis(this); scrollArgs(this, args, false); },
    scrollBy(...args) { elementThis(this); scrollArgs(this, args, true); },
    scrollIntoView(options = {}) {
      elementThis(this);
      let block = 'start', inline = 'nearest';
      if (options === false) block = 'end';
      else if (options !== null && typeof options === 'object') {
        block = options.block === undefined ? 'start' : String(options.block);
        inline = options.inline === undefined ? 'nearest' : String(options.inline);
        if (!ALIGNMENTS.includes(block) || !ALIGNMENTS.includes(inline)) throw new TypeError('invalid scroll alignment');
      }
      scrollIntoView(handleOf(this), block, inline);
    },
    scrollIntoViewIfNeeded(center = true) {
      elementThis(this);
      scrollIntoView(handleOf(this), center ? 'center' : 'nearest', 'nearest');
    },
  });
  for (const constructor of [Attr, NamedNodeMap, DocumentType, ProcessingInstruction]) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {Attr, NamedNodeMap});
