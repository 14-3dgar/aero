  // Traversal (NodeFilter, TreeWalker, NodeIterator), ranges (AbstractRange,
  // StaticRange, Range) and the Selection of each document. Walkers move
  // over native handles; without a filter callback the next/previous node
  // comes from one native call (N.traverse). Ranges are not live: their
  // boundary points do not follow tree mutations made outside the range's
  // own methods. References: https://dom.spec.whatwg.org/#traversal,
  // #ranges, https://w3c.github.io/selection-api/.
  const FILTER_ACCEPT = 1, FILTER_REJECT = 2, FILTER_SKIP = 3, SHOW_ALL = 0xFFFFFFFF;
  const NodeFilter = {FILTER_ACCEPT, FILTER_REJECT, FILTER_SKIP, SHOW_ALL, SHOW_ELEMENT: 0x1, SHOW_ATTRIBUTE: 0x2,
    SHOW_TEXT: 0x4, SHOW_CDATA_SECTION: 0x8, SHOW_ENTITY_REFERENCE: 0x10, SHOW_ENTITY: 0x20,
    SHOW_PROCESSING_INSTRUCTION: 0x40, SHOW_COMMENT: 0x80, SHOW_DOCUMENT: 0x100, SHOW_DOCUMENT_TYPE: 0x200,
    SHOW_DOCUMENT_FRAGMENT: 0x400, SHOW_NOTATION: 0x800};
  Object.freeze(NodeFilter);
  const walkerSlots = K.slots('walkers');
  const walkerState = (object, iterator) => {
    const state = walkerSlots.get(object);
    if (state === undefined || state.iterator !== iterator) throw new TypeError('Illegal invocation');
    return state;
  };
  // The "filter" steps: whatToShow, then the callback (a function or an
  // object with acceptNode), guarded against reentrance.
  const filterNode = (state, handle) => {
    if (state.active) throw new DOMException('The filter is already running', 'InvalidStateError');
    const type = kindOf(wrap(handle)).type;
    if (!(state.whatToShow & (1 << (type - 1)))) return FILTER_SKIP;
    if (state.filter === null) return FILTER_ACCEPT;
    state.active = true;
    try {
      const filter = state.filter;
      const result = typeof filter === 'function' ? Reflect.apply(filter, undefined, [wrap(handle)]) : filter.acceptNode(wrap(handle));
      return Number(result) & 0xFFFF;
    } finally { state.active = false; }
  };
  const walkerArguments = (root, whatToShow, filter) => {
    const handle = id(root);
    if (filter !== null && typeof filter !== 'function' && typeof filter !== 'object') throw new TypeError('NodeFilter must be a function or an object');
    return {root: handle, whatToShow: whatToShow >>> 0, filter: filter ?? null, active: false};
  };
  class TreeWalker {
    constructor() { throw new TypeError('Illegal constructor'); }
    get root() { return wrap(walkerState(this, false).root); }
    get whatToShow() { return walkerState(this, false).whatToShow; }
    get filter() { return walkerState(this, false).filter; }
    get currentNode() { return wrap(walkerState(this, false).current); }
    set currentNode(node) { walkerState(this, false).current = id(node); }
    parentNode() {
      const state = walkerState(this, false);
      let node = state.current;
      while (node !== null && node !== state.root) {
        node = N.parent(node);
        if (node !== null && filterNode(state, node) === FILTER_ACCEPT) { state.current = node; return wrap(node); }
      }
      return null;
    }
    firstChild() { return traverseChildren(walkerState(this, false), true); }
    lastChild() { return traverseChildren(walkerState(this, false), false); }
    nextSibling() { return traverseSiblings(walkerState(this, false), true); }
    previousSibling() { return traverseSiblings(walkerState(this, false), false); }
    previousNode() {
      const state = walkerState(this, false);
      if (state.filter === null) {
        const node = N.traverse(state.root, state.current, false, state.whatToShow | 0);
        if (node !== null) state.current = node;
        return wrap(node);
      }
      let node = state.current;
      while (node !== state.root) {
        let sibling = N.previous(node);
        while (sibling !== null) {
          node = sibling;
          let result = filterNode(state, node);
          while (result !== FILTER_REJECT && N.last(node) !== null) {
            node = N.last(node);
            result = filterNode(state, node);
          }
          if (result === FILTER_ACCEPT) { state.current = node; return wrap(node); }
          sibling = N.previous(node);
        }
        const parent = N.parent(node);
        if (node === state.root || parent === null) return null;
        node = parent;
        if (filterNode(state, node) === FILTER_ACCEPT) { state.current = node; return wrap(node); }
      }
      return null;
    }
    nextNode() {
      const state = walkerState(this, false);
      if (state.filter === null) {
        const node = N.traverse(state.root, state.current, true, state.whatToShow | 0);
        if (node !== null) state.current = node;
        return wrap(node);
      }
      let node = state.current, result = FILTER_ACCEPT;
      while (true) {
        while (result !== FILTER_REJECT && N.first(node) !== null) {
          node = N.first(node);
          result = filterNode(state, node);
          if (result === FILTER_ACCEPT) { state.current = node; return wrap(node); }
        }
        let sibling = null, temporary = node;
        while (temporary !== null) {
          if (temporary === state.root) return null;
          sibling = N.next(temporary);
          if (sibling !== null) { node = sibling; break; }
          temporary = N.parent(temporary);
        }
        if (sibling === null) return null;
        result = filterNode(state, node);
        if (result === FILTER_ACCEPT) { state.current = node; return wrap(node); }
      }
    }
  }
  const traverseChildren = (state, first) => {
    let node = first ? N.first(state.current) : N.last(state.current);
    while (node !== null) {
      const result = filterNode(state, node);
      if (result === FILTER_ACCEPT) { state.current = node; return wrap(node); }
      if (result === FILTER_SKIP) {
        const child = first ? N.first(node) : N.last(node);
        if (child !== null) { node = child; continue; }
      }
      while (node !== null) {
        const sibling = first ? N.next(node) : N.previous(node);
        if (sibling !== null) { node = sibling; break; }
        const parent = N.parent(node);
        if (parent === null || parent === state.root || parent === state.current) return null;
        node = parent;
      }
    }
    return null;
  };
  const traverseSiblings = (state, next) => {
    let node = state.current;
    if (node === state.root) return null;
    while (true) {
      let sibling = next ? N.next(node) : N.previous(node);
      while (sibling !== null) {
        node = sibling;
        const result = filterNode(state, node);
        if (result === FILTER_ACCEPT) { state.current = node; return wrap(node); }
        sibling = next ? N.first(node) : N.last(node);
        if (result === FILTER_REJECT || sibling === null) sibling = next ? N.next(node) : N.previous(node);
      }
      node = N.parent(node);
      if (node === null || node === state.root) return null;
      if (filterNode(state, node) === FILTER_ACCEPT) return null;
    }
  };
  class NodeIterator {
    constructor() { throw new TypeError('Illegal constructor'); }
    get root() { return wrap(walkerState(this, true).root); }
    get referenceNode() { return wrap(walkerState(this, true).reference); }
    get pointerBeforeReferenceNode() { return walkerState(this, true).before; }
    get whatToShow() { return walkerState(this, true).whatToShow; }
    get filter() { return walkerState(this, true).filter; }
    nextNode() { return iterate(walkerState(this, true), true); }
    previousNode() { return iterate(walkerState(this, true), false); }
    detach() { walkerState(this, true); }
  }
  // The NodeIterator "traverse" steps over the root's inclusive descendants.
  const iterate = (state, next) => {
    let node = state.reference, before = state.before;
    while (true) {
      if (next) {
        if (!before) { node = N.traverse(state.root, node, true, SHOW_ALL | 0); if (node === null) return null; } else before = false;
      } else {
        if (before) { node = N.traverse(state.root, node, false, SHOW_ALL | 0); if (node === null) return null; } else before = true;
      }
      if (filterNode(state, node) === FILTER_ACCEPT) break;
    }
    state.reference = node; state.before = before;
    return wrap(node);
  };
  nodeMembers(Document.prototype, {
    createTreeWalker(root, whatToShow = SHOW_ALL, filter = null) {
      documentThis(this);
      const walker = Object.create(TreeWalker.prototype), state = walkerArguments(root, whatToShow, filter);
      walkerSlots.set(walker, {...state, current: state.root, iterator: false});
      return walker;
    },
    createNodeIterator(root, whatToShow = SHOW_ALL, filter = null) {
      documentThis(this);
      const iterator = Object.create(NodeIterator.prototype), state = walkerArguments(root, whatToShow, filter);
      walkerSlots.set(iterator, {...state, reference: state.root, before: true, iterator: true});
      return iterator;
    },
    createRange() { documentThis(this); return newRange(this, 0); },
  });

  // Boundary points are [node wrapper, offset].
  const rangeSlots = K.slots('ranges');
  const rangeState = (object, live = true) => {
    const state = rangeSlots.get(object);
    if (state === undefined || (live && !state.live)) throw new TypeError('Illegal invocation');
    return state;
  };
  const isDoctype = node => kindOf(node)?.type === 10;
  const rootOf = node => { let handle = handleOf(node), parent; while ((parent = N.parent(handle)) !== null) handle = parent; return handle; };
  // The position of boundary point a relative to b: -1 before, 0 equal, 1 after.
  const comparePoints = (nodeA, offsetA, nodeB, offsetB) => {
    if (nodeA === nodeB) return offsetA === offsetB ? 0 : offsetA < offsetB ? -1 : 1;
    const position = N.comparePosition(handleOf(nodeB), handleOf(nodeA));
    if (position & 4) return -comparePoints(nodeB, offsetB, nodeA, offsetA);
    if (position & 8) {
      // nodeA is an ancestor of nodeB.
      let child = handleOf(nodeB);
      while (N.parent(child) !== handleOf(nodeA)) child = N.parent(child);
      if (indexOf(child) < offsetA) return 1;
    }
    return -1;
  };
  const checkPoint = (node, offset) => {
    id(node);
    if (isDoctype(node)) throw new DOMException('A doctype is not a valid boundary', 'InvalidNodeTypeError');
    offset >>>= 0;
    if (offset > nodeLength(handleOf(node))) throw new DOMException('Offset is out of range', 'IndexSizeError');
    return offset;
  };
  const setBoundary = (state, node, offset, start) => {
    offset = checkPoint(node, offset);
    if (start) {
      state.start = [node, offset];
      if (rootOf(node) !== rootOf(state.end[0]) || comparePoints(node, offset, state.end[0], state.end[1]) > 0) state.end = [node, offset];
    } else {
      state.end = [node, offset];
      if (rootOf(node) !== rootOf(state.start[0]) || comparePoints(node, offset, state.start[0], state.start[1]) < 0) state.start = [node, offset];
    }
    rangeChanged(state);
  };
  const parentPoint = (node, after) => {
    const parent = node.parentNode;
    if (parent === null) throw new DOMException('The node has no parent', 'InvalidNodeTypeError');
    return [parent, indexOf(handleOf(node)) + (after ? 1 : 0)];
  };
  // A selection's range notifies it; other ranges ignore changes.
  const rangeChanged = state => { if (state.selection !== null) state.selection.direction = 'none'; };
  const isCharacterData = node => { const type = kindOf(node)?.type; return type === 3 || type === 7 || type === 8; };
  const containsHandle = (ancestor, node) => N.contains(handleOf(ancestor), handleOf(node));
  // A node is contained in a range when it is entirely inside it.
  const contained = (state, node) => rootOf(node) === rootOf(state.start[0])
    && comparePoints(node, 0, state.start[0], state.start[1]) > 0
    && comparePoints(node, nodeLength(handleOf(node)), state.end[0], state.end[1]) < 0;
  const childAt = (node, offset) => {
    let child = N.first(handleOf(node));
    for (let index = 0; child !== null && index < offset; index++) child = N.next(child);
    return wrap(child);
  };
  // DOM "ensure pre-insertion validity" of `node` into `parent` before
  // `child`, checked before insertNode changes the tree.
  const ensurePreInsert = (parent, node, child) => {
    const fail = message => { throw new DOMException(message, 'HierarchyRequestError'); };
    const parentType = kindOf(parent).type, type = kindOf(node).type;
    if (parentType !== 1 && parentType !== 9 && parentType !== 11) fail('Invalid parent');
    // Host-including inclusive ancestors of parent.
    for (let ancestor = parent; ancestor != null;)
      if (ancestor === node) fail('The node is an ancestor of the parent');
      else ancestor = ancestor.parentNode ?? (kindOf(ancestor).type === 11 ? ancestor.host : null);
    if (type !== 1 && (type < 3 || type > 4) && type !== 7 && type !== 8 && type !== 10 && type !== 11) fail('Invalid node type');
    if ((type === 3 && parentType === 9) || (type === 10 && parentType !== 9)) fail('Invalid node type for this parent');
    if (parentType !== 9) return;
    // Like the native check, `node` itself (when already a child) does not count.
    const all = [...parent.childNodes], at = child === null ? all.length : all.indexOf(child);
    const children = all.filter(other => other !== node);
    const preceding = all.slice(0, at).filter(other => other !== node), following = all.slice(at).filter(other => other !== node);
    const isElement = other => kindOf(other).type === 1;
    const elementCount = type === 11 ? [...node.childNodes].filter(isElement).length : type === 1 ? 1 : 0;
    if (type === 11 && [...node.childNodes].some(other => kindOf(other).type === 3)) fail('Text cannot be a child of a document');
    if (elementCount > 1 || (elementCount === 1 && (children.some(isElement) || following.some(isDoctype))))
      fail('A document has at most one element child');
    if (type === 10 && (children.some(isDoctype) || preceding.some(isElement)))
      fail('Invalid doctype position');
  };
  const commonAncestor = (a, b) => {
    let ancestor = a;
    while (!containsHandle(ancestor, b)) ancestor = ancestor.parentNode;
    return ancestor;
  };
  // Extracts (or clones) the contents of a range into a fragment (DOM
  // "extract" and "clone the contents of a range").
  const rangeContents = (state, clone) => {
    const [startNode, startOffset] = state.start, [endNode, endOffset] = state.end;
    const fragment = wrap(N.createFragment(N.ownerDocument(handleOf(startNode)) ?? handleOf(startNode)));
    if (startNode === endNode && startOffset === endOffset) return fragment;
    if (startNode === endNode && isCharacterData(startNode)) {
      const copy = startNode.cloneNode(false);
      copy.data = startNode.substringData(startOffset, endOffset - startOffset);
      fragment.appendChild(copy);
      if (!clone) startNode.replaceData(startOffset, endOffset - startOffset, '');
      return fragment;
    }
    const common = commonAncestor(startNode, endNode);
    let firstPartial = null, lastPartial = null;
    if (!containsHandle(startNode, endNode)) {
      for (let child = common.firstChild; child !== null; child = child.nextSibling) if (containsHandle(child, startNode)) { firstPartial = child; break; }
    }
    if (!containsHandle(endNode, startNode)) {
      for (let child = common.lastChild; child !== null; child = child.previousSibling) if (containsHandle(child, endNode)) { lastPartial = child; break; }
    }
    const children = [];
    for (let child = common.firstChild; child !== null; child = child.nextSibling) if (contained(state, child)) children.push(child);
    if (children.some(isDoctype)) throw new DOMException('A doctype cannot be extracted', 'HierarchyRequestError');
    let newNode = startNode, newOffset = startOffset;
    if (!clone && !containsHandle(startNode, endNode)) {
      let reference = startNode;
      while (reference.parentNode !== null && !containsHandle(reference.parentNode, endNode)) reference = reference.parentNode;
      newNode = reference.parentNode; newOffset = indexOf(handleOf(reference)) + 1;
    }
    if (firstPartial !== null && isCharacterData(firstPartial)) {
      const copy = startNode.cloneNode(false);
      copy.data = startNode.substringData(startOffset, nodeLength(handleOf(startNode)) - startOffset);
      fragment.appendChild(copy);
      if (!clone) startNode.replaceData(startOffset, nodeLength(handleOf(startNode)) - startOffset, '');
    } else if (firstPartial !== null) {
      const copy = firstPartial.cloneNode(false);
      fragment.appendChild(copy);
      copy.appendChild(rangeContents({start: [startNode, startOffset], end: [firstPartial, nodeLength(handleOf(firstPartial))], selection: null}, clone));
    }
    for (const child of children) fragment.appendChild(clone ? child.cloneNode(true) : child);
    if (lastPartial !== null && isCharacterData(lastPartial)) {
      const copy = endNode.cloneNode(false);
      copy.data = endNode.substringData(0, endOffset);
      fragment.appendChild(copy);
      if (!clone) endNode.replaceData(0, endOffset, '');
    } else if (lastPartial !== null) {
      const copy = lastPartial.cloneNode(false);
      fragment.appendChild(copy);
      copy.appendChild(rangeContents({start: [lastPartial, 0], end: [endNode, endOffset], selection: null}, clone));
    }
    if (!clone) { state.start = [newNode, newOffset]; state.end = [newNode, newOffset]; }
    return fragment;
  };
  const rangeText = state => {
    const [startNode, startOffset] = state.start, [endNode, endOffset] = state.end;
    const isText = node => kindOf(node)?.type === 3;
    if (startNode === endNode && isText(startNode)) return N.text(handleOf(startNode)).slice(startOffset, endOffset);
    let text = isText(startNode) ? N.text(handleOf(startNode)).slice(startOffset) : '';
    const root = rootOf(startNode);
    for (let node = N.traverse(root, handleOf(startNode), true, 4); node !== null; node = N.traverse(root, node, true, 4)) {
      const wrapper = wrap(node);
      if (node === handleOf(endNode)) break;
      if (contained(state, wrapper)) text += N.text(node);
    }
    if (isText(endNode)) text += N.text(handleOf(endNode)).slice(0, endOffset);
    return text;
  };
  // The border boxes of the elements a range covers (text is measured by
  // its parent element: there is no per-character geometry yet).
  const rangeRects = state => {
    const [startNode, startOffset] = state.start, [endNode, endOffset] = state.end;
    const elements = new Set();
    const elementOf = node => kindOf(node).type === 1 ? node : node.parentElement;
    if (startNode === endNode) {
      const element = isCharacterData(startNode) ? startNode.parentElement : startOffset === endOffset ? elementOf(startNode) : null;
      if (element !== null && (isCharacterData(startNode) || startOffset === endOffset)) elements.add(element);
      else for (let index = startOffset; index < endOffset; index++) { const child = childAt(startNode, index); const element = child && elementOf(child); if (element) elements.add(element); }
    } else {
      if (isCharacterData(startNode) && startNode.parentElement) elements.add(startNode.parentElement);
      const root = rootOf(startNode);
      for (let node = N.traverse(root, handleOf(startNode), true, 1); node !== null; node = N.traverse(root, node, true, 1)) {
        const wrapper = wrap(node);
        if (comparePoints(wrapper, 0, endNode, endOffset) >= 0) break;
        if (contained(state, wrapper) && !(wrapper.parentElement !== null && elements.has(wrapper.parentElement))) elements.add(wrapper);
      }
      if (isCharacterData(endNode) && endNode.parentElement) elements.add(endNode.parentElement);
    }
    const rects = [];
    for (const element of elements) if (N.isConnected(handleOf(element))) rects.push(...element.getClientRects());
    return rects;
  };
  class AbstractRange {
    constructor() { throw new TypeError('Illegal constructor'); }
    get startContainer() { return rangeState(this, false).start[0]; }
    get startOffset() { return rangeState(this, false).start[1]; }
    get endContainer() { return rangeState(this, false).end[0]; }
    get endOffset() { return rangeState(this, false).end[1]; }
    get collapsed() { const state = rangeState(this, false); return state.start[0] === state.end[0] && state.start[1] === state.end[1]; }
  }
  class StaticRange extends AbstractRange {
    constructor(init) {
      if (init === null || typeof init !== 'object') throw new TypeError('StaticRange requires an init dictionary');
      const {startContainer, startOffset, endContainer, endOffset} = init;
      for (const node of [startContainer, endContainer]) {
        if (handleOf(node) === undefined && !attrSlots.has(node)) throw new TypeError('expected a Node');
        if (isDoctype(node) || attrSlots.has(node)) throw new DOMException('Invalid boundary node', 'InvalidNodeTypeError');
      }
      const object = Object.create(new.target.prototype);
      rangeSlots.set(object, {start: [startContainer, startOffset >>> 0], end: [endContainer, endOffset >>> 0], live: false, selection: null});
      return object;
    }
  }
  const newRange = (document, offset) => {
    const range = Object.create(Range.prototype);
    rangeSlots.set(range, {start: [document, offset], end: [document, offset], live: true, selection: null});
    return range;
  };
  class Range extends AbstractRange {
    constructor() { const range = newRange(document, 0); Object.setPrototypeOf(range, new.target.prototype); return range; }
    get commonAncestorContainer() { const state = rangeState(this); return commonAncestor(state.start[0], state.end[0]); }
    setStart(node, offset) { setBoundary(rangeState(this), node, offset, true); }
    setEnd(node, offset) { setBoundary(rangeState(this), node, offset, false); }
    setStartBefore(node) { setBoundary(rangeState(this), ...parentPoint(node, false), true); }
    setStartAfter(node) { setBoundary(rangeState(this), ...parentPoint(node, true), true); }
    setEndBefore(node) { setBoundary(rangeState(this), ...parentPoint(node, false), false); }
    setEndAfter(node) { setBoundary(rangeState(this), ...parentPoint(node, true), false); }
    collapse(toStart = false) {
      const state = rangeState(this);
      if (toStart) state.end = [...state.start]; else state.start = [...state.end];
      rangeChanged(state);
    }
    selectNode(node) {
      const state = rangeState(this), [parent, index] = parentPoint(node, false);
      state.start = [parent, index]; state.end = [parent, index + 1];
      rangeChanged(state);
    }
    selectNodeContents(node) {
      const state = rangeState(this);
      id(node);
      if (isDoctype(node)) throw new DOMException('A doctype has no contents', 'InvalidNodeTypeError');
      state.start = [node, 0]; state.end = [node, nodeLength(handleOf(node))];
      rangeChanged(state);
    }
    compareBoundaryPoints(how, sourceRange) {
      const state = rangeState(this), source = rangeState(sourceRange);
      how = Number(how) & 0xFFFF;
      if (how > 3) throw new DOMException('Invalid comparison', 'NotSupportedError');
      if (rootOf(state.start[0]) !== rootOf(source.start[0])) throw new DOMException('The ranges are in different trees', 'WrongDocumentError');
      const [ours, theirs] = [[state.start, source.start], [state.end, source.start], [state.end, source.end], [state.start, source.end]][how];
      return comparePoints(ours[0], ours[1], theirs[0], theirs[1]);
    }
    deleteContents() { rangeContents(rangeState(this), false); }
    extractContents() { return rangeContents(rangeState(this), false); }
    cloneContents() { return rangeContents(rangeState(this), true); }
    insertNode(node) {
      const state = rangeState(this), [startNode, startOffset] = state.start;
      id(node);
      const type = kindOf(startNode).type;
      if (type === 7 || type === 8 || (type === 3 && startNode.parentNode === null) || startNode === node)
        throw new DOMException('Cannot insert at this boundary', 'HierarchyRequestError');
      let reference = type === 3 ? startNode : childAt(startNode, startOffset);
      const parent = reference === null ? startNode : reference.parentNode;
      ensurePreInsert(parent, node, reference);
      // The boundary updates of "split a Text node", "remove" and "insert"
      // for this range (ranges are not live otherwise).
      const move = update => { state.start = update(state.start); state.end = update(state.end); };
      if (type === 3) {
        const index = indexOf(handleOf(startNode));
        reference = startNode.splitText(startOffset);
        move(([n, o]) => n === startNode && o > startOffset ? [reference, o - startOffset] : n === parent && o > index ? [n, o + 1] : [n, o]);
      }
      if (node === reference) reference = reference.nextSibling;
      const oldParent = node.parentNode;
      if (oldParent !== null) {
        const index = indexOf(handleOf(node));
        oldParent.removeChild(node);
        move(([n, o]) => containsHandle(node, n) ? [oldParent, index] : n === oldParent && o > index ? [n, o - 1] : [n, o]);
      }
      const index = reference === null ? nodeLength(handleOf(parent)) : indexOf(handleOf(reference));
      const count = kindOf(node).type === 11 ? nodeLength(handleOf(node)) : 1;
      parent.insertBefore(node, reference);
      move(([n, o]) => n === parent && o > index ? [n, o + count] : [n, o]);
      if (state.start[0] === state.end[0] && state.start[1] === state.end[1]) state.end = [parent, index + count];
    }
    surroundContents(newParent) {
      const state = rangeState(this);
      id(newParent);
      // A non-Text node is partially contained when it is an inclusive
      // ancestor of one boundary but not of the other.
      const partial = (from, other) => {
        for (let node = from; node !== null && !containsHandle(node, other); node = node.parentNode)
          if (kindOf(node).type !== 3) return true;
        return false;
      };
      if (partial(state.start[0], state.end[0]) || partial(state.end[0], state.start[0]))
        throw new DOMException('The range partially contains a node', 'InvalidStateError');
      const type = kindOf(newParent).type;
      if (type === 9 || type === 10 || type === 11) throw new DOMException('Invalid new parent', 'InvalidNodeTypeError');
      const fragment = this.extractContents();
      if (newParent.firstChild !== null) newParent.replaceChildren();
      this.insertNode(newParent);
      newParent.appendChild(fragment);
      this.selectNode(newParent);
    }
    cloneRange() { const state = rangeState(this), range = newRange(state.start[0], 0); Object.assign(rangeSlots.get(range), {start: [...state.start], end: [...state.end]}); return range; }
    detach() { rangeState(this); }
    isPointInRange(node, offset) {
      const state = rangeState(this);
      if (rootOf(node) !== rootOf(state.start[0])) return false;
      offset = checkPoint(node, offset);
      return comparePoints(node, offset, state.start[0], state.start[1]) >= 0 && comparePoints(node, offset, state.end[0], state.end[1]) <= 0;
    }
    comparePoint(node, offset) {
      const state = rangeState(this);
      if (rootOf(node) !== rootOf(state.start[0])) throw new DOMException('The node is in another tree', 'WrongDocumentError');
      offset = checkPoint(node, offset);
      if (comparePoints(node, offset, state.start[0], state.start[1]) < 0) return -1;
      if (comparePoints(node, offset, state.end[0], state.end[1]) > 0) return 1;
      return 0;
    }
    intersectsNode(node) {
      const state = rangeState(this);
      id(node);
      if (rootOf(node) !== rootOf(state.start[0])) return false;
      const parent = node.parentNode;
      if (parent === null) return true;
      const offset = indexOf(handleOf(node));
      return comparePoints(parent, offset, state.end[0], state.end[1]) < 0 && comparePoints(parent, offset + 1, state.start[0], state.start[1]) > 0;
    }
    getClientRects() { return rectList(rangeRects(rangeState(this))); }
    getBoundingClientRect() {
      const rects = rangeRects(rangeState(this)).filter(rect => rect.width !== 0 || rect.height !== 0);
      if (!rects.length) return new DOMRect();
      let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
      for (const rect of rects) { left = Math.min(left, rect.left); top = Math.min(top, rect.top); right = Math.max(right, rect.right); bottom = Math.max(bottom, rect.bottom); }
      return new DOMRect(left, top, right - left, bottom - top);
    }
    createContextualFragment(markup) {
      const state = rangeState(this), [node] = state.start;
      const owner = kindOf(node).type === 9 ? node : node.ownerDocument;
      const template = owner.createElement('template');
      template.innerHTML = String(markup);
      const fragment = owner.createDocumentFragment();
      fragment.append(...template.content.childNodes);
      return fragment;
    }
    toString() { return rangeText(rangeState(this)); }
  }
  for (const [name, value] of Object.entries({START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3})) {
    Object.defineProperty(Range, name, {value, enumerable: true});
    Object.defineProperty(Range.prototype, name, {value, enumerable: true});
  }

  // Selection: at most one range per document; the anchor is its start
  // unless the selection was extended backwards.
  const selectionSlots = K.slots('selections');
  const selectionState = object => {
    const state = selectionSlots.get(object);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const selectionFor = owner => {
    let selection = selectionSlots.get(owner);
    if (selection === undefined) {
      selection = Object.create(Selection.prototype);
      selectionSlots.set(selection, {document: owner, range: null, direction: 'none'});
      selectionSlots.set(owner, selection);
    }
    return selection;
  };
  // The host paints this document's selection (a collapsed one paints
  // nothing).
  const paintSelection = state => {
    if (state.document !== document) return;
    const range = state.range === null ? null : rangeSlots.get(state.range);
    if (range === null || (range.start[0] === range.end[0] && range.start[1] === range.end[1])) call('paintSelection', 0);
    else call('paintSelection', 0, handleOf(range.start[0]), range.start[1], handleOf(range.end[0]), range.end[1]);
  };
  const selectRange = (state, range) => {
    if (state.range !== null) rangeSlots.get(state.range).selection = null;
    state.range = range;
    state.direction = 'none';
    if (range !== null) rangeSlots.get(range).selection = state;
    paintSelection(state);
  };
  const anchorPoint = state => {
    if (state.range === null) return null;
    const range = rangeSlots.get(state.range);
    return state.direction === 'backward' ? range.end : range.start;
  };
  const focusPoint = state => {
    if (state.range === null) return null;
    const range = rangeSlots.get(state.range);
    return state.direction === 'backward' ? range.start : range.end;
  };
  const inSelectionDocument = (state, node) => rootOf(node) === handleOf(state.document);
  class Selection {
    constructor() { throw new TypeError('Illegal constructor'); }
    get anchorNode() { return anchorPoint(selectionState(this))?.[0] ?? null; }
    get anchorOffset() { return anchorPoint(selectionState(this))?.[1] ?? 0; }
    get focusNode() { return focusPoint(selectionState(this))?.[0] ?? null; }
    get focusOffset() { return focusPoint(selectionState(this))?.[1] ?? 0; }
    get isCollapsed() { const state = selectionState(this); return state.range === null || state.range.collapsed; }
    get rangeCount() { return selectionState(this).range === null ? 0 : 1; }
    get type() { const state = selectionState(this); return state.range === null ? 'None' : state.range.collapsed ? 'Caret' : 'Range'; }
    get direction() { const state = selectionState(this); return state.range === null || state.range.collapsed ? 'none' : state.direction; }
    getRangeAt(index) {
      const state = selectionState(this);
      if ((index >>> 0) !== 0 || state.range === null) throw new DOMException('No range at this index', 'IndexSizeError');
      return state.range;
    }
    addRange(range) {
      const state = selectionState(this), source = rangeState(range);
      if (state.range !== null || !inSelectionDocument(state, source.start[0])) return;
      selectRange(state, range);
    }
    removeRange(range) {
      const state = selectionState(this);
      if (state.range !== range) throw new DOMException('The range is not selected', 'NotFoundError');
      selectRange(state, null);
    }
    removeAllRanges() { selectRange(selectionState(this), null); }
    empty() { selectRange(selectionState(this), null); }
    collapse(node, offset = 0) {
      const state = selectionState(this);
      if (node === null) { selectRange(state, null); return; }
      offset = checkPoint(node, offset);
      if (!inSelectionDocument(state, node)) return;
      const range = newRange(state.document, 0);
      Object.assign(rangeSlots.get(range), {start: [node, offset], end: [node, offset]});
      selectRange(state, range);
    }
    setPosition(node, offset = 0) { this.collapse(node, offset); }
    collapseToStart() {
      const state = selectionState(this);
      if (state.range === null) throw new DOMException('Nothing is selected', 'InvalidStateError');
      const [node, offset] = rangeSlots.get(state.range).start;
      this.collapse(node, offset);
    }
    collapseToEnd() {
      const state = selectionState(this);
      if (state.range === null) throw new DOMException('Nothing is selected', 'InvalidStateError');
      const [node, offset] = rangeSlots.get(state.range).end;
      this.collapse(node, offset);
    }
    extend(node, offset = 0) {
      const state = selectionState(this);
      if (state.range === null) throw new DOMException('Nothing is selected', 'InvalidStateError');
      offset = checkPoint(node, offset);
      if (!inSelectionDocument(state, node)) return;
      const [anchorNode, anchorOffset] = anchorPoint(state);
      this.setBaseAndExtent(anchorNode, anchorOffset, node, offset);
    }
    setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset) {
      const state = selectionState(this);
      anchorOffset = checkPoint(anchorNode, anchorOffset);
      focusOffset = checkPoint(focusNode, focusOffset);
      if (!inSelectionDocument(state, anchorNode) || !inSelectionDocument(state, focusNode)) return;
      const backward = comparePoints(focusNode, focusOffset, anchorNode, anchorOffset) < 0;
      const range = newRange(state.document, 0);
      Object.assign(rangeSlots.get(range), backward ? {start: [focusNode, focusOffset], end: [anchorNode, anchorOffset]}
        : {start: [anchorNode, anchorOffset], end: [focusNode, focusOffset]});
      selectRange(state, range);
      state.direction = backward ? 'backward' : 'forward';
    }
    selectAllChildren(node) {
      const state = selectionState(this);
      id(node);
      if (isDoctype(node)) throw new DOMException('A doctype has no children', 'InvalidNodeTypeError');
      if (!inSelectionDocument(state, node)) return;
      const range = newRange(state.document, 0);
      Object.assign(rangeSlots.get(range), {start: [node, 0], end: [node, nodeLength(handleOf(node))]});
      selectRange(state, range);
      state.direction = 'forward';
    }
    deleteFromDocument() { const state = selectionState(this); if (state.range !== null) state.range.deleteContents(); }
    containsNode(node, allowPartialContainment = false) {
      const state = selectionState(this);
      id(node);
      if (state.range === null || rootOf(node) !== rootOf(rangeSlots.get(state.range).start[0])) return false;
      const range = rangeSlots.get(state.range);
      if (allowPartialContainment) return state.range.intersectsNode(node);
      const parent = node.parentNode;
      if (parent === null) return false;
      const index = indexOf(handleOf(node));
      return comparePoints(parent, index, range.start[0], range.start[1]) >= 0 && comparePoints(parent, index + 1, range.end[0], range.end[1]) <= 0;
    }
    modify() { selectionState(this); }
    getComposedRanges() { const state = selectionState(this); return state.range === null ? [] : [new StaticRange({startContainer: state.range.startContainer, startOffset: state.range.startOffset, endContainer: state.range.endContainer, endOffset: state.range.endOffset})]; }
    toString() { const state = selectionState(this); return state.range === null ? '' : state.range.toString(); }
  }
  Object.defineProperty(globalThis, 'getSelection', {value: function getSelection() { return selectionFor(document); }, writable: true, enumerable: true, configurable: true});
  nodeMembers(Document.prototype, {getSelection() { documentThis(this); return this === document ? selectionFor(this) : null; }});
  for (const constructor of [TreeWalker, NodeIterator, AbstractRange, StaticRange, Range, Selection]) {
    for (const key of Object.getOwnPropertyNames(constructor.prototype)) {
      if (key !== 'constructor') Object.defineProperty(constructor.prototype, key, {enumerable: true});
    }
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {NodeFilter, TreeWalker, NodeIterator, AbstractRange, StaticRange, Range, Selection});
