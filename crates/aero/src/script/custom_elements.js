  // Custom elements: the CustomElementRegistry of this realm (window.
  // customElements), autonomous custom element construction through the
  // HTMLElement constructor, upgrades, and the lifecycle callbacks run as
  // custom element reactions. The arena records connections, disconnections
  // and attribute changes of elements with defined names (dom/custom.rs);
  // they are taken after each DOM operation that made them (mutated/call,
  // the [CEReactions] point), while the parser runs (before each parser
  // script and at the end of parsing), and turned into per-element reaction
  // queues. Each drain is one element queue: nested operations inside a
  // callback drain their own reactions first, as the element queue stack
  // does. Customized built-in elements (`extends`) are registered but never
  // upgraded. References: https://html.spec.whatwg.org/#custom-elements,
  // #custom-element-reactions, #html-element-constructors.
  const ceStates = K.customElements;
  const definitions = new Map(), byConstructor = new Map(), whenDefinedPending = new Map();
  let definingElement = false;
  const ALREADY_CONSTRUCTED = Symbol('already constructed');
  const RESERVED_NAMES = ['annotation-xml', 'color-profile', 'font-face', 'font-face-src', 'font-face-uri', 'font-face-format', 'font-face-name', 'missing-glyph'];
  const PCEN = /^[a-z][-.0-9_a-z·À-ÖØ-öø-ͽͿ-῿‌-‍‿-⁀⁰-↏Ⰰ-⿯、-퟿豈-﷏ﷰ-�\uD800-􏰀-\uDFFF]*-[-.0-9_a-z·À-ÖØ-öø-ͽͿ-῿‌-‍‿-⁀⁰-↏Ⰰ-⿯、-퟿豈-﷏ﷰ-�\uD800-􏰀-\uDFFF]*$/;
  const validCustomName = name => PCEN.test(name) && !RESERVED_NAMES.includes(name);
  const CALLBACKS = ['connectedCallback', 'disconnectedCallback', 'adoptedCallback', 'attributeChangedCallback'];
  const FORM_CALLBACKS = ['formAssociatedCallback', 'formResetCallback', 'formDisabledCallback', 'formStateRestoreCallback'];
  // The definition for an element of realm `record`'s document.
  const lookup = (record, local) => record?.customElementDefinitions?.get(local) ?? null;
  realm.customElementDefinitions = definitions;
  const stateOf = element => ceStates.get(element);
  const isConstructor = value => {
    if (typeof value !== 'function') return false;
    try { Reflect.construct(String, [], value); return true; } catch { return false; }
  };

  // Element reaction queues; an element queue is the list of elements whose
  // queues one drain runs.
  const reactionQueues = K.slots('reactionQueues');
  const enqueue = (queue, element, reaction) => {
    let reactions = reactionQueues.get(element);
    if (reactions === undefined) reactionQueues.set(element, reactions = []);
    reactions.push(reaction);
    queue.add(element);
  };
  const enqueueCallback = (queue, element, name, args) => {
    const definition = stateOf(element)?.definition;
    if (definition === undefined || definition.callbacks[name] === undefined) return;
    if (name === 'attributeChangedCallback' && !definition.observed.has(args[0])) return;
    enqueue(queue, element, {callback: name, args});
  };
  const invokeQueue = queue => {
    for (const element of queue) {
      const reactions = reactionQueues.get(element);
      while (reactions !== undefined && reactions.length) {
        const reaction = reactions.shift();
        try {
          if (reaction.upgrade !== undefined) upgrade(element, reaction.upgrade);
          else {
            const callback = stateOf(element)?.definition.callbacks[reaction.callback];
            if (callback !== undefined) Reflect.apply(callback, element, reaction.args);
          }
        } catch (error) { reportException(error); }
      }
    }
  };
  // "Try to upgrade": enqueue an upgrade when a definition exists.
  const tryUpgrade = (queue, element) => {
    const state = stateOf(element);
    if (state !== undefined && state.state !== 'undefined') return;
    const kind = kindOf(element);
    if (kind.namespace !== HTML_NAMESPACE) return;
    const definition = lookup(K.realmOf(handleOf(element)), kind.local);
    if (definition !== null && definition.name === definition.localName) enqueue(queue, element, {upgrade: definition});
  };
  const upgrade = (element, definition) => {
    const state = stateOf(element);
    if (state !== undefined && state.state !== 'undefined') return;
    ceStates.set(element, {state: 'failed', definition});
    const handle = handleOf(element);
    if (definition.callbacks.attributeChangedCallback !== undefined) {
      const flat = N.attributes(handle);
      for (let index = 0; index < flat.length; index += 4) {
        const local = flat[index + 2];
        if (definition.observed.has(local)) {
          let reactions = reactionQueues.get(element);
          if (reactions === undefined) reactionQueues.set(element, reactions = []);
          reactions.push({callback: 'attributeChangedCallback', args: [local, null, flat[index + 3], flat[index] === '' ? null : flat[index]]});
        }
      }
    }
    if (N.isConnected(handle) && definition.callbacks.connectedCallback !== undefined) {
      let reactions = reactionQueues.get(element);
      if (reactions === undefined) reactionQueues.set(element, reactions = []);
      reactions.push({callback: 'connectedCallback', args: []});
    }
    definition.constructionStack.push(element);
    try {
      const result = Reflect.construct(definition.constructor, []);
      if (result !== element) throw new TypeError('The custom element constructor did not return the upgraded element');
    } catch (error) {
      // A failed upgrade empties the element's reaction queue.
      const q = reactionQueues.get(element);
      if (q !== undefined) q.length = 0;
      throw error;
    } finally {
      definition.constructionStack.pop();
    }
    ceStates.set(element, {state: 'custom', definition});
  };
  // Drains the natively recorded reactions (and `extra` [element, reaction]
  // pairs) as one element queue. The flag F[2] is set by DOM operations;
  // `force` also takes what the parser recorded.
  processReactions = (extra = [], force = false) => {
    const queue = new Set();
    // Flat records: kind, handle (0 created, 1 connected, 2 disconnected),
    // or 3, handle, local, namespace, old, value.
    const records = F[2] || force ? N.takeReactions() : [];
    for (let i = 0; i < records.length;) {
      const type = records[i], element = wrap(records[i + 1]), state = stateOf(element);
      if (type === 0) tryUpgrade(queue, element);
      else if (type === 1) {
        if (state?.state === 'custom') enqueueCallback(queue, element, 'connectedCallback', []);
        else tryUpgrade(queue, element);
      } else if (type === 2) {
        if (state?.state === 'custom') enqueueCallback(queue, element, 'disconnectedCallback', []);
      } else {
        const [local, namespace, old, value] = records.slice(i + 2, i + 6);
        if (state?.state === 'custom') enqueueCallback(queue, element, 'attributeChangedCallback', [local, old, value, namespace]);
        i += 4;
      }
      i += 2;
    }
    for (const [element, reaction] of extra) {
      if (reaction === 'upgrade') tryUpgrade(queue, element);
      else enqueueCallback(queue, element, reaction.callback, reaction.args);
    }
    if (queue.size) invokeQueue(queue);
  };
  Object.defineProperty(globalThis, Symbol.for('aero.customElements'), {value: () => processReactions([], true)});
  // Custom elements moved to another realm's document: adoptedCallback.
  adoptedAcross = moved => {
    const extra = [];
    for (const node of moved) {
      if (stateOf(node)?.state === 'custom') extra.push([node, {callback: 'adoptedCallback', args: [null, node.ownerDocument]}]);
    }
    if (extra.length) processReactions(extra);
  };
  // Clones, imports and contextual fragments get their custom elements
  // upgraded.
  const upgradeSubtree = (node, name = null) => {
    if (definitions.size === 0) return;
    const handles = N.customCandidates(handleOf(node), name);
    if (handles.length) processReactions(handles.map(handle => [wrap(handle), 'upgrade']));
  };
  // createContextualFragment parses into an inert document, then moves the
  // nodes into a fragment of the range's document: upgrade them there.
  for (const [prototype, key] of [[Node.prototype, 'cloneNode'], [Document.prototype, 'importNode'], [Range.prototype, 'createContextualFragment']]) {
    const original = Object.getOwnPropertyDescriptor(prototype, key).value;
    Object.defineProperty(prototype, key, {value: {[key](...args) {
      const result = Reflect.apply(original, this, args);
      if (handleOf(result) !== undefined) upgradeSubtree(result);
      return result;
    }}[key], writable: true, configurable: true});
  }
  // adoptNode: adoptedCallback for the custom elements of the subtree.
  {
    const original = Object.getOwnPropertyDescriptor(Document.prototype, 'adoptNode').value;
    Object.defineProperty(Document.prototype, 'adoptNode', {value: function adoptNode(node) {
      const previous = handleOf(node) !== undefined ? node.ownerDocument : null;
      const result = Reflect.apply(original, this, [node]);
      if (previous !== null && previous !== this && handleOf(result) !== undefined) {
        const extra = [];
        for (const handle of N.customCandidates(handleOf(result), null)) {
          const element = wrap(handle);
          if (stateOf(element)?.state === 'custom') extra.push([element, {callback: 'adoptedCallback', args: [previous, this]}]);
        }
        if (extra.length) processReactions(extra);
      }
      return result;
    }, writable: true, configurable: true});
  }

  // The HTMLElement constructor: a new element for `new C()` / createElement,
  // or the element being upgraded.
  constructHTMLElement = newTarget => {
    const definition = byConstructor.get(newTarget);
    if (definition === undefined || definition.name !== definition.localName) throw new TypeError('Illegal constructor');
    let prototype = newTarget.prototype;
    if (prototype === null || (typeof prototype !== 'object' && typeof prototype !== 'function')) prototype = HTMLElement.prototype;
    const stack = definition.constructionStack;
    if (stack.length === 0) {
      const handle = N.createElement(handleOf(document), definition.localName);
      const element = K.bind(Object.create(prototype), handle);
      ceStates.set(element, {state: 'custom', definition});
      return element;
    }
    const element = stack[stack.length - 1];
    if (element === ALREADY_CONSTRUCTED) throw new TypeError('The custom element was already constructed');
    Object.setPrototypeOf(element, prototype);
    stack[stack.length - 1] = ALREADY_CONSTRUCTED;
    return element;
  };
  // createElement(NS) of a defined name constructs synchronously; a failing
  // constructor is reported and leaves a "failed" HTMLUnknownElement.
  createCustomElement = (owner, local) => {
    if (owner !== document) return null;
    const definition = definitions.get(local);
    if (definition === undefined || definition.name !== definition.localName) return null;
    try {
      const result = Reflect.construct(definition.constructor, []);
      const handle = handleOf(result);
      if (handle === undefined || kindOf(result).namespace !== HTML_NAMESPACE)
        throw new TypeError('The custom element constructor did not return an HTMLElement');
      if (N.attributes(handle).length || N.first(handle) !== null || N.parent(handle) !== null || kindOf(result).local !== local
        || N.ownerDocument(handle) !== handleOf(document))
        throw new DOMException('The custom element constructor returned an unsuitable element', 'NotSupportedError');
      return result;
    } catch (error) {
      reportException(error);
      const element = wrap(N.createElement(handleOf(document), local));
      Object.setPrototypeOf(element, HTMLUnknownElement.prototype);
      ceStates.set(element, {state: 'failed', definition: null});
      return element;
    }
  };
  {
    const original = Object.getOwnPropertyDescriptor(Document.prototype, 'createElement').value;
    Object.defineProperty(Document.prototype, 'createElement', {value: function createElement(name, options = undefined) {
      documentThis(this);
      name = String(name);
      validName(name);
      if (definitions.size !== 0 && this === document) {
        const custom = createCustomElement(this, name.toLowerCase());
        if (custom !== null) return custom;
      }
      return Reflect.apply(original, this, [name]);
    }, writable: true, configurable: true});
  }

  class CustomElementRegistry {
    constructor() { throw new TypeError('Illegal constructor'); }
    define(name, constructor, options = undefined) {
      registryThis(this);
      name = String(name);
      if (!isConstructor(constructor)) throw new TypeError('The custom element constructor must be a constructor');
      if (!validCustomName(name)) throw new DOMException(`'${name}' is not a valid custom element name`, 'SyntaxError');
      if (definitions.has(name)) throw new DOMException(`'${name}' is already defined`, 'NotSupportedError');
      if (byConstructor.has(constructor)) throw new DOMException('The constructor is already defined', 'NotSupportedError');
      let localName = name;
      const extendsName = options?.extends;
      if (extendsName !== undefined && extendsName !== null) {
        const extended = String(extendsName);
        if (validCustomName(extended) || htmlInterfaces[extended] === undefined || htmlInterfaces[extended] === HTMLUnknownElement)
          throw new DOMException(`'${extended}' cannot be extended`, 'NotSupportedError');
        localName = extended;
      }
      if (definingElement) throw new DOMException('A definition is already in progress', 'NotSupportedError');
      definingElement = true;
      const callbacks = {}, observed = new Set();
      let formAssociated = false, disabledFeatures = [];
      try {
        const prototype = constructor.prototype;
        if (prototype === null || (typeof prototype !== 'object' && typeof prototype !== 'function')) throw new TypeError('The constructor prototype must be an object');
        for (const callback of CALLBACKS) {
          const value = prototype[callback];
          if (value !== undefined) {
            if (typeof value !== 'function') throw new TypeError(`${callback} must be a function`);
            callbacks[callback] = value;
          }
        }
        if (callbacks.attributeChangedCallback !== undefined) {
          const attributes = constructor.observedAttributes;
          if (attributes !== undefined) for (const attribute of attributes) observed.add(String(attribute));
        }
        const disabled = constructor.disabledFeatures;
        if (disabled !== undefined) disabledFeatures = [...disabled].map(String);
        formAssociated = Boolean(constructor.formAssociated);
        if (formAssociated) {
          for (const callback of FORM_CALLBACKS) {
            const value = prototype[callback];
            if (value !== undefined) {
              if (typeof value !== 'function') throw new TypeError(`${callback} must be a function`);
              callbacks[callback] = value;
            }
          }
        }
      } finally { definingElement = false; }
      const definition = {name, localName, constructor, callbacks, observed, formAssociated, disabledFeatures, constructionStack: []};
      definitions.set(name, definition);
      byConstructor.set(constructor, definition);
      if (localName === name) {
        N.defineCustom(name, callbacks.attributeChangedCallback !== undefined && observed.size > 0 ? [...observed].join('\0') : null);
        upgradeSubtree(document, name);
      }
      const pending = whenDefinedPending.get(name);
      if (pending !== undefined) { whenDefinedPending.delete(name); pending.resolve(constructor); }
    }
    get(name) { registryThis(this); return definitions.get(String(name))?.constructor; }
    getName(constructor) { registryThis(this); return byConstructor.get(constructor)?.name ?? null; }
    whenDefined(name) {
      registryThis(this);
      name = String(name);
      if (!validCustomName(name)) return Promise.reject(new DOMException(`'${name}' is not a valid custom element name`, 'SyntaxError'));
      const definition = definitions.get(name);
      if (definition !== undefined) return Promise.resolve(definition.constructor);
      let pending = whenDefinedPending.get(name);
      if (pending === undefined) {
        let resolve;
        const promise = new Promise(done => { resolve = done; });
        whenDefinedPending.set(name, pending = {promise, resolve});
      }
      return pending.promise;
    }
    upgrade(root) {
      registryThis(this);
      id(root);
      upgradeSubtree(root);
    }
  }
  const registry = Object.create(CustomElementRegistry.prototype);
  const registryThis = object => { if (object !== registry) throw new TypeError('Illegal invocation'); };
  for (const key of Object.getOwnPropertyNames(CustomElementRegistry.prototype)) {
    if (key !== 'constructor') Object.defineProperty(CustomElementRegistry.prototype, key, {enumerable: true});
  }
  Object.defineProperty(CustomElementRegistry.prototype, Symbol.toStringTag, {value: 'CustomElementRegistry', configurable: true});
  Object.defineProperty(globalThis, 'customElements', {get() { return registry; }, enumerable: true, configurable: true});

  // ElementInternals: custom states and the form-associated surface (no
  // form participation or validation yet).
  const internalsSlots = K.table('elementInternals');
  const internalsState = object => {
    const state = internalsSlots.get(object);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  class CustomStateSet {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  for (const key of ['add', 'delete', 'has', 'clear', 'forEach', 'entries', 'keys', 'values']) {
    Object.defineProperty(CustomStateSet.prototype, key, {value: {[key](...args) { return Reflect.apply(Set.prototype[key], internalsSlots.get(this), args); }}[key],
      writable: true, enumerable: true, configurable: true});
  }
  Object.defineProperty(CustomStateSet.prototype, 'size', {get() { return internalsSlots.get(this).size; }, enumerable: true, configurable: true});
  Object.defineProperty(CustomStateSet.prototype, Symbol.iterator, {value: CustomStateSet.prototype.values, writable: true, configurable: true});
  class ElementInternals {
    constructor() { throw new TypeError('Illegal constructor'); }
    get shadowRoot() { const {element} = internalsState(this); const root = N.shadowRoot(handleOf(element)); return root === null ? null : wrap(root); }
    get states() { return internalsState(this).states; }
    get form() { internalsState(this); return null; }
    get labels() { internalsState(this); return makeCollection(() => []); }
    get willValidate() { internalsState(this); return false; }
    get validationMessage() { internalsState(this); return ''; }
    setFormValue() { internalsState(this); }
    setValidity() { internalsState(this); }
    checkValidity() { internalsState(this); return true; }
    reportValidity() { internalsState(this); return true; }
  }
  Object.defineProperty(ElementInternals.prototype, Symbol.toStringTag, {value: 'ElementInternals', configurable: true});
  Object.defineProperty(CustomStateSet.prototype, Symbol.toStringTag, {value: 'CustomStateSet', configurable: true});
  const attachedInternals = new WeakSet();
  Object.defineProperty(HTMLElement.prototype, 'attachInternals', {value: function attachInternals() {
    const handle = handleOf(this);
    if (handle === undefined) throw new TypeError('Illegal invocation');
    const state = stateOf(this);
    if (state === undefined || state.definition === null || state.definition === undefined) throw new DOMException('Not a custom element', 'NotSupportedError');
    if (state.definition.disabledFeatures.includes('internals')) throw new DOMException('Internals are disabled', 'NotSupportedError');
    if (attachedInternals.has(this)) throw new DOMException('Internals were already attached', 'NotSupportedError');
    attachedInternals.add(this);
    const internals = Object.create(ElementInternals.prototype), states = Object.create(CustomStateSet.prototype);
    internalsSlots.set(states, new Set());
    internalsSlots.set(internals, {element: this, states});
    return internals;
  }, writable: true, enumerable: true, configurable: true});
  Object.assign(globalThis, {CustomElementRegistry, ElementInternals, CustomStateSet});
