  // HTML element interfaces: the tag -> interface table, HTMLElement's own
  // members (global attributes, dataset, innerText, offset*, click(), focus()
  // and blur()), click activation behavior, and the element interfaces that
  // are not form controls (those are in forms.js). Members are configurable
  // enumerable accessors and methods on the prototypes, as WebIDL defines them.
  // References: https://html.spec.whatwg.org/#htmlelement,
  // #reflecting-content-attributes-in-idl-attributes, #focus,
  // #activation-behaviour, https://drafts.csswg.org/cssom-view/#extensions-to-the-htmlelement-interface.
  const HTML_NS = HTML_NAMESPACE;
  // The handle of `node` if it is an HTML element (named one of `names`, when
  // given); otherwise the brand check fails.
  const htmlHandle = (node, names = null) => {
    const kind = kindOf(node);
    if (kind === undefined || kind.type !== 1 || kind.namespace !== HTML_NS || (names !== null && !names.includes(kind.local)))
      throw new TypeError('Illegal invocation');
    return handleOf(node);
  };
  const isHTML = (node, ...names) => {
    const kind = kindOf(node);
    return kind !== undefined && kind.type === 1 && kind.namespace === HTML_NS && (names.length === 0 || names.includes(kind.local));
  };
  // HTML "rules for parsing integers": leading whitespace, an optional sign,
  // digits; the rest is ignored. Null when there are no digits or the value
  // does not fit a WebIDL long.
  const parseInteger = value => {
    if (value === null) return null;
    const match = /^[\t\n\f\r ]*([-+]?[0-9]+)/.exec(value);
    if (match === null) return null;
    const number = Number(match[1]);
    return number >= -2147483648 && number <= 2147483647 ? number : null;
  };
  // "Rules for parsing floating-point number values" (leading whitespace and
  // trailing garbage allowed).
  const parseFloatValue = value => {
    if (value === null) return null;
    const match = /^[\t\n\f\r ]*(-?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)(?:[eE][-+]?[0-9]+)?)/.exec(value);
    if (match === null) return null;
    const number = Number(match[1]);
    return Number.isFinite(number) ? number : null;
  };
  // The element children of `handle` that are HTML elements named `names`.
  const childElements = (handle, names) => {
    const result = [];
    for (let child = N.firstElement(handle); child !== null; child = N.nextElement(child)) {
      if (isHTML(wrap(child), ...names)) result.push(child);
    }
    return result;
  };
  // A details element's summary: its first summary child.
  const firstSummary = details => childElements(details, ['summary'])[0] ?? null;
  const removeAttributeOf = (handle, name) => { if (N.hasAttribute(handle, name)) mutated(N.removeAttribute(handle, name)); };
  // Reflected content attributes. `names` restricts the brand to those tags.
  const reflectors = {
    string: (attribute) => ({
      get(handle) { return N.getAttribute(handle, attribute) ?? ''; },
      set(handle, value) { setAttribute(handle, attribute, String(value)); },
    }),
    boolean: (attribute) => ({
      get(handle) { return N.hasAttribute(handle, attribute); },
      set(handle, value) { if (value) setAttribute(handle, attribute, ''); else removeAttributeOf(handle, attribute); },
    }),
    // A long with a default (nonNegative: negative values are the default and
    // setting one throws IndexSizeError).
    long: (attribute, fallback, nonNegative = false) => ({
      get(handle) {
        const value = parseInteger(N.getAttribute(handle, attribute));
        return value === null || (nonNegative && value < 0) ? fallback : value;
      },
      set(handle, value) {
        value = Number(value) | 0;
        if (nonNegative && value < 0) throw new DOMException(`${attribute} must not be negative`, 'IndexSizeError');
        setAttribute(handle, attribute, String(value));
      },
    }),
    // An unsigned long (positive: limited to values greater than zero).
    unsigned: (attribute, fallback, positive = false) => ({
      get(handle) {
        const value = parseInteger(N.getAttribute(handle, attribute));
        return value === null || value < 0 || (positive && value === 0) ? fallback : value;
      },
      set(handle, value) {
        value = Number(value) >>> 0;
        if (positive && value === 0) throw new DOMException(`${attribute} must be positive`, 'IndexSizeError');
        setAttribute(handle, attribute, String(value > 2147483647 ? fallback : value));
      },
    }),
    double: (attribute, fallback) => ({
      get(handle) { return parseFloatValue(N.getAttribute(handle, attribute)) ?? fallback; },
      set(handle, value) {
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError(`${attribute} must be a finite number`);
        setAttribute(handle, attribute, String(value));
      },
    }),
    // An enumerated attribute: a keyword (ASCII case-insensitive), else the
    // missing or invalid value default.
    enumerated: (attribute, keywords, missing = '', invalid = missing) => ({
      get(handle) {
        const value = N.getAttribute(handle, attribute);
        if (value === null) return missing;
        const lower = value.toLowerCase();
        return keywords.includes(lower) ? lower : invalid;
      },
      set(handle, value) { setAttribute(handle, attribute, String(value)); },
    }),
    // A URL, resolved against the node's base URL.
    url: (attribute) => ({
      get(handle) {
        const value = N.getAttribute(handle, attribute);
        if (value === null) return '';
        return N.urlParse(value, nodeBaseURL(handle))?.[HREF] ?? value;
      },
      set(handle, value) { setAttribute(handle, attribute, usv(value)); },
    }),
  };
  // Defines reflected accessors {property: [kind, attribute, ...options]}.
  const reflectAll = (prototype, names, table) => {
    for (const [property, [kind, attribute, ...options]] of Object.entries(table)) {
      const reflector = reflectors[kind](attribute ?? property.toLowerCase(), ...options);
      Object.defineProperty(prototype, property, {
        get() { return reflector.get(htmlHandle(this, names)); },
        set(value) { reflector.set(htmlHandle(this, names), value); },
        enumerable: true, configurable: true,
      });
    }
  };
  // Defines members from a class-like descriptor object: getters/setters and
  // methods become enumerable configurable properties.
  const defineMembers = (prototype, members) => {
    for (const key of Reflect.ownKeys(members)) {
      const descriptor = Object.getOwnPropertyDescriptor(members, key);
      if ('value' in descriptor) descriptor.writable = true;
      descriptor.enumerable = true; descriptor.configurable = true;
      Object.defineProperty(prototype, key, descriptor);
    }
  };
  // The interfaces of HTML elements by local name.
  const registerInterface = (constructor, tags) => {
    for (const tag of tags) htmlInterfaces[tag] = constructor;
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
    Object.defineProperty(globalThis, constructor.name, {value: constructor, writable: true, configurable: true});
  };
  // A new interface named `name` for `tags`, inheriting from `parent`, with
  // `members` (accessors/methods, brand-checked by the caller) and reflected
  // attributes.
  const defineInterface = (name, tags, {parent = HTMLElement, members = null, reflect = null} = {}) => {
    const constructor = {[name]: class extends parent {}}[name];
    if (members !== null) defineMembers(constructor.prototype, members);
    if (reflect !== null) reflectAll(constructor.prototype, tags.length ? tags : null, reflect);
    registerInterface(constructor, tags);
    return constructor;
  };
  // Elements whose interface is HTMLElement itself.
  for (const tag of ['abbr', 'acronym', 'address', 'article', 'aside', 'b', 'basefont', 'bdi', 'bdo', 'big', 'center',
    'cite', 'code', 'dd', 'dfn', 'dt', 'em', 'figcaption', 'figure', 'footer', 'header', 'hgroup', 'i', 'kbd', 'main',
    'mark', 'nav', 'nobr', 'noembed', 'noframes', 'noscript', 'plaintext', 'rb', 'rp', 'rt', 'rtc', 'ruby', 's', 'samp',
    'search', 'section', 'small', 'strike', 'strong', 'sub', 'summary', 'sup', 'tt', 'u', 'var', 'wbr',
    // Elements whose interfaces are not implemented yet.
    'frame', 'frameset', 'marquee', 'applet', 'font', 'dir', 'param']) htmlInterfaces[tag] = HTMLElement;
  for (const [constructor, tags] of [[HTMLAnchorElement, ['a']], [HTMLBodyElement, ['body']], [HTMLLinkElement, ['link']],
    [HTMLStyleElement, ['style']], [HTMLScriptElement, ['script']], [HTMLTemplateElement, ['template']], [HTMLSlotElement, ['slot']]]) {
    for (const tag of tags) htmlInterfaces[tag] = constructor;
  }
  Object.defineProperty(HTMLElement.prototype, Symbol.toStringTag, {value: 'HTMLElement', configurable: true});
  Object.defineProperty(HTMLBodyElement.prototype, Symbol.toStringTag, {value: 'HTMLBodyElement', configurable: true});
  Object.defineProperty(HTMLTemplateElement.prototype, Symbol.toStringTag, {value: 'HTMLTemplateElement', configurable: true});
  // Unknown HTML elements (not custom element names).
  const HTMLUnknownElement = defineInterface('HTMLUnknownElement', []);

  // Focus. The focused element of a realm's document is native state
  // (`:focus` matches it); documents made by script have no focus.
  const FORM_CONTROLS = ['button', 'input', 'select', 'textarea', 'optgroup', 'option', 'fieldset'];
  // A form control's disabled state: its attribute, a disabled fieldset
  // ancestor (outside its first legend) or, for options, a disabled optgroup.
  const actuallyDisabled = (handle, kind) => {
    if (!FORM_CONTROLS.includes(kind.local)) return false;
    if (N.hasAttribute(handle, 'disabled')) return true;
    if (kind.local === 'option') {
      const parent = N.parent(handle);
      return parent !== null && isHTML(wrap(parent), 'optgroup') && N.hasAttribute(parent, 'disabled');
    }
    if (kind.local === 'optgroup' || N.closest(handle, 'fieldset[disabled]') === null) return false;
    let child = handle, ancestor = N.parent(handle);
    while (ancestor !== null) {
      if (isHTML(wrap(ancestor), 'fieldset') && N.hasAttribute(ancestor, 'disabled')) {
        let legend = N.firstElement(ancestor);
        while (legend !== null && !isHTML(wrap(legend), 'legend')) legend = N.nextElement(legend);
        if (legend !== child) return true;
      }
      child = ancestor; ancestor = N.parent(ancestor);
    }
    return false;
  };
  // Elements focusable without a tabindex attribute.
  const focusableByDefault = (handle, kind) => {
    if (kind.namespace !== HTML_NS) return false;
    switch (kind.local) {
      case 'a': case 'area': return N.hasAttribute(handle, 'href');
      case 'input': return N.inputType(handle) !== 'hidden';
      case 'button': case 'select': case 'textarea': case 'iframe': return true;
      case 'summary': {
        const parent = N.parent(handle);
        return parent !== null && isHTML(wrap(parent), 'details') && firstSummary(parent) === handle;
      }
      default: return editingHost(handle);
    }
  };
  // contenteditable: the nearest attribute decides ('' / true / plaintext-only).
  const editingHost = handle => {
    const host = N.closest(handle, '[contenteditable]');
    if (host === null) return false;
    const value = (N.getAttribute(host, 'contenteditable') ?? '').toLowerCase();
    return value === '' || value === 'true' || value === 'plaintext-only';
  };
  // Focusable areas: connected elements of a realm's document that are
  // focusable by default or have a valid tabindex, and are not disabled.
  // Whether the element is being rendered is not checked (that needs layout).
  const focusable = (node) => {
    const handle = handleOf(node), kind = kindOf(node);
    if (!N.isConnected(handle) || kind.type !== 1) return false;
    if (kind.namespace === HTML_NS && actuallyDisabled(handle, kind)) return false;
    if (parseInteger(N.getAttribute(handle, 'tabindex')) !== null) return true;
    return focusableByDefault(handle, kind);
  };
  // The realm whose document `handle` belongs to, if it is that document.
  const documentRealm = handle => {
    const record = K.realmOf(handle);
    if (record === undefined || record.document === null) return null;
    const owner = N.ownerDocument(handle) ?? handle;
    return owner === handleOf(record.document) ? record : null;
  };
  const fireFocusEvent = (target, type, related, bubbles, record) => dispatchEventInternal(target,
    new FocusEvent(type, {bubbles, composed: true, relatedTarget: related, view: record.global}), true);
  // The focus update steps between the old and new focused elements: blur
  // and focusout at the old one (with nothing focused), then focus and
  // focusin at the new one.
  // Set by input.js: fires `change` at a text field the user edited.
  let commitUserEdit = () => {};
  const changeFocus = (record, next) => {
    const owner = handleOf(record.document), previous = wrap(N.focused(owner));
    if (previous === next) return;
    if (previous !== null) commitUserEdit(previous);
    if (wrap(N.focused(owner)) !== previous) return;
    N.setFocus(owner, null);
    if (previous !== null) {
      fireFocusEvent(previous, 'blur', next, false, record);
      fireFocusEvent(previous, 'focusout', next, true, record);
    }
    // A blur listener may have moved focus or disconnected the element.
    if (next === null || N.focused(owner) !== null || !N.isConnected(handleOf(next))) return;
    N.setFocus(owner, handleOf(next));
    fireFocusEvent(next, 'focus', previous, false, record);
    fireFocusEvent(next, 'focusin', previous, true, record);
  };
  // Focuses `node` and, unless `scroll` is false (focus({preventScroll}),
  // a pointer press), scrolls it into view with the least movement.
  const focusElement = (node, scroll = true) => {
    if (!focusable(node)) return;
    const handle = handleOf(node), record = documentRealm(handle);
    if (record === null) return;
    // Focusing the focused element does nothing (HTML "focusing steps"), so
    // it does not scroll either (and needs no layout).
    if (N.focused(handleOf(record.document)) === handle) return;
    changeFocus(record, node);
    if (scroll && N.focused(handleOf(record.document)) === handle) scrollIntoView(handle, 'nearest', 'nearest');
  };
  const blurElement = node => {
    const handle = handleOf(node), record = documentRealm(handle);
    if (record !== null && N.focused(handleOf(record.document)) === handle) changeFocus(record, null);
  };
  // The first connected autofocus element gets focus once the document is
  // parsed, unless something is focused by then.
  realm.autofocus = () => {
    const owner = handleOf(document);
    if (N.focused(owner) !== null) return;
    const candidate = N.query(owner, '[autofocus]');
    if (candidate !== null) focusElement(wrap(candidate));
  };

  // click(): a synthetic, untrusted click (a PointerEvent, as in current
  // browsers) at the element; disabled form controls ignore it, and a click
  // already in progress on the element is not repeated.
  const clicking = new WeakSet();
  const clickElement = node => {
    const handle = handleOf(node), kind = kindOf(node);
    if (kind.namespace === HTML_NS && actuallyDisabled(handle, kind)) return;
    if (clicking.has(node)) return;
    clicking.add(node);
    try {
      const record = documentRealm(handle);
      dispatchEventInternal(node, new PointerEvent('click', {bubbles: true, cancelable: true, composed: true,
        view: record === null ? null : record.global}), false);
    } finally { clicking.delete(node); }
  };

  // Activation behavior of the click's activation target: the target when it
  // has one, else (when the event bubbles) the nearest ancestor that has one.
  // Form controls add theirs through `controlActivation` (forms.js).
  let controlActivation = () => null;
  // Set by forms.js: answers a file picker (input.js), and wraps files in
  // a FileList (platform.js).
  let chooseFiles = () => {};
  let makeFileList;
  const elementActivation = (node, kind, target) => {
    if (kind.type !== 1) return null;
    const handle = handleOf(node);
    if (kind.namespace === HTML_NS) {
      switch (kind.local) {
        case 'a': case 'area':
          if (!N.hasAttribute(handle, 'href')) return null;
          return {run(event) { K.realmOf(handle).followHyperlink(node, event); }};
        case 'label': {
          // Clicking a label clicks its control, unless the click was on the
          // control (or inside it) already.
          return {run() {
            const control = labelControl(handle);
            if (control === null) return;
            let inside = target;
            while (inside !== null && inside !== undefined && inside !== node) {
              if (inside === control) return;
              inside = inside.parentNode;
            }
            focusElement(control);
            clickElement(control);
          }};
        }
        case 'summary': {
          const details = N.parent(handle);
          if (details === null || !isHTML(wrap(details), 'details') || firstSummary(details) !== handle) return null;
          return {run() {
            if (N.hasAttribute(details, 'open')) mutated(N.removeAttribute(details, 'open'));
            else setAttribute(details, 'open', '');
            queueToggle(wrap(details));
          }};
        }
        default:
          return controlActivation(node, kind, handle);
      }
    }
    return null;
  };
  activationBehavior = (path, bubbles) => {
    const target = path.length ? path[0].invocation : null;
    for (let index = 0; index < path.length; ++index) {
      if (index > 0 && !bubbles) break;
      const node = path[index].invocation, kind = kindOf(node);
      if (kind === undefined) continue;
      const behavior = elementActivation(node, kind, target);
      if (behavior !== null) return behavior;
    }
    return null;
  };

  // innerText: block-aware text from layout when the element is rendered
  // (host `innerText` op), its text content otherwise. The setter replaces
  // the children with text, line breaks becoming <br> elements.
  const textFragment = (owner, value) => {
    const fragment = N.createFragment(owner);
    const lines = value.split(/\r\n|\r|\n/);
    lines.forEach((line, index) => {
      if (index > 0) mutated(N.insert(fragment, N.createElement(owner, 'br'), null));
      if (line !== '') mutated(N.insert(fragment, N.createText(owner, line), null));
    });
    return fragment;
  };
  // dataset: a DOMStringMap over the data-* attributes ([LegacyOverrideBuiltIns]
  // named properties), camelCase <-> hyphenated.
  const datasetAttribute = name => /-[a-z]/.test(name) ? null : `data-${name.replace(/[A-Z]/g, letter => `-${letter.toLowerCase()}`)}`;
  const datasetProperty = attribute => attribute.startsWith('data-') && !/[A-Z]/.test(attribute)
    ? attribute.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase()) : null;
  class DOMStringMap {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  Object.defineProperty(DOMStringMap.prototype, Symbol.toStringTag, {value: 'DOMStringMap', configurable: true});
  const datasets = K.table('datasets');
  const datasetFor = element => {
    let dataset = datasets.get(element);
    if (dataset !== undefined) return dataset;
    const handle = handleOf(element), target = Object.create(DOMStringMap.prototype);
    const value = key => {
      if (typeof key !== 'string') return null;
      const attribute = datasetAttribute(key);
      return attribute === null ? null : N.getAttribute(handle, attribute);
    };
    const names = () => N.attributeNames(handle).map(datasetProperty).filter(name => name !== null);
    dataset = new Proxy(target, {
      get(target, key, receiver) { const found = value(key); return found === null ? Reflect.get(target, key, receiver) : found; },
      has(target, key) { return value(key) !== null || Reflect.has(target, key); },
      set(target, key, newValue, receiver) {
        if (typeof key !== 'string') return Reflect.set(target, key, newValue, receiver);
        const attribute = datasetAttribute(key);
        if (attribute === null) throw new DOMException(`'${key}' is not a valid dataset name`, 'SyntaxError');
        setAttribute(handle, attribute, String(newValue));
        return true;
      },
      defineProperty(target, key, descriptor) {
        if (typeof key !== 'string') return Reflect.defineProperty(target, key, descriptor);
        if (!('value' in descriptor)) return false;
        const attribute = datasetAttribute(key);
        if (attribute === null) throw new DOMException(`'${key}' is not a valid dataset name`, 'SyntaxError');
        setAttribute(handle, attribute, String(descriptor.value));
        return true;
      },
      deleteProperty(target, key) {
        if (typeof key !== 'string') return Reflect.deleteProperty(target, key);
        const attribute = datasetAttribute(key);
        if (attribute !== null) removeAttributeOf(handle, attribute);
        return true;
      },
      ownKeys(target) { return [...names(), ...Reflect.ownKeys(target)]; },
      getOwnPropertyDescriptor(target, key) {
        const found = value(key);
        return found === null ? Reflect.getOwnPropertyDescriptor(target, key)
          : {value: found, writable: true, enumerable: true, configurable: true};
      },
      preventExtensions() { return false; },
    });
    datasets.set(element, dataset);
    return dataset;
  };
  // offset*: layout observation of the border box (`N.offsetMetric`).
  const roundOffset = value => Math.round(Number(value));
  defineMembers(HTMLElement.prototype, {
    get dataset() { htmlHandle(this); return datasetFor(this); },
    get innerText() { return call('innerText', htmlHandle(this)); },
    set innerText(value) {
      const handle = htmlHandle(this);
      value = value === null ? '' : String(value);
      const fragment = value === '' ? null : textFragment(documentHandle(handle), value);
      mutated(N.replaceChildren(handle, fragment));
    },
    get outerText() { return call('innerText', htmlHandle(this)); },
    set outerText(value) {
      const handle = htmlHandle(this), parent = N.parent(handle);
      if (parent === null) throw new DOMException('The element has no parent', 'NoModificationAllowedError');
      value = value === null ? '' : String(value);
      const owner = documentHandle(handle);
      const fragment = value === '' ? N.createText(owner, '') : textFragment(owner, value);
      mutated(N.replace(parent, fragment, handle));
    },
    get offsetParent() { return wrap(N.offsetParent(htmlHandle(this))); },
    get offsetTop() { return roundOffset(N.offsetMetric(htmlHandle(this), 0)); },
    get offsetLeft() { return roundOffset(N.offsetMetric(htmlHandle(this), 1)); },
    get offsetWidth() { return roundOffset(N.offsetMetric(htmlHandle(this), 2)); },
    get offsetHeight() { return roundOffset(N.offsetMetric(htmlHandle(this), 3)); },
    get tabIndex() {
      const handle = htmlHandle(this), value = parseInteger(N.getAttribute(handle, 'tabindex'));
      return value ?? (focusableByDefault(handle, kindOf(this)) ? 0 : -1);
    },
    set tabIndex(value) { setAttribute(htmlHandle(this), 'tabindex', String(Number(value) | 0)); },
    get draggable() {
      const handle = htmlHandle(this), value = (N.getAttribute(handle, 'draggable') ?? '').toLowerCase();
      if (value === 'true') return true;
      if (value === 'false') return false;
      const local = kindOf(this).local;
      return local === 'img' || (local === 'a' && N.hasAttribute(handle, 'href'));
    },
    set draggable(value) { setAttribute(htmlHandle(this), 'draggable', value ? 'true' : 'false'); },
    get spellcheck() { return (N.getAttribute(htmlHandle(this), 'spellcheck') ?? '').toLowerCase() !== 'false'; },
    set spellcheck(value) { setAttribute(htmlHandle(this), 'spellcheck', value ? 'true' : 'false'); },
    get translate() { return (N.getAttribute(htmlHandle(this), 'translate') ?? '').toLowerCase() !== 'no'; },
    set translate(value) { setAttribute(htmlHandle(this), 'translate', value ? 'yes' : 'no'); },
    get contentEditable() {
      const value = (N.getAttribute(htmlHandle(this), 'contenteditable') ?? 'inherit').toLowerCase();
      return value === '' ? 'true' : ['true', 'false', 'plaintext-only'].includes(value) ? value : 'inherit';
    },
    set contentEditable(value) {
      const handle = htmlHandle(this), lower = String(value).toLowerCase();
      if (lower === 'inherit') removeAttributeOf(handle, 'contenteditable');
      else if (['true', 'false', 'plaintext-only'].includes(lower)) setAttribute(handle, 'contenteditable', lower);
      else throw new DOMException(`'${value}' is not a valid contentEditable value`, 'SyntaxError');
    },
    get isContentEditable() { return editingHost(htmlHandle(this)); },
    click() { htmlHandle(this); clickElement(this); },
    focus(options = undefined) { htmlHandle(this); focusElement(this, !(options !== null && typeof options === 'object' && options.preventScroll)); },
    blur() { htmlHandle(this); blurElement(this); },
  });
  reflectAll(HTMLElement.prototype, null, {title: ['string'], lang: ['string'], accessKey: ['string', 'accesskey'],
    dir: ['enumerated', 'dir', ['ltr', 'rtl', 'auto']], hidden: ['boolean'], inert: ['boolean'],
    autofocus: ['boolean'], nonce: ['string'], inputMode: ['string', 'inputmode'], enterKeyHint: ['string', 'enterkeyhint'],
    autocapitalize: ['string']});
  realm.focusElement = focusElement;

  // Toggle events of <details> are queued on the DOM manipulation task source.
  class ToggleEvent extends Event {
    #oldState; #newState;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('ToggleEvent requires a type');
      super(type, eventInitDict);
      this.#oldState = String(eventInitDict?.oldState ?? '');
      this.#newState = String(eventInitDict?.newState ?? '');
    }
    get oldState() { return this.#oldState; }
    get newState() { return this.#newState; }
  }
  exposeMembers(ToggleEvent);
  Object.defineProperty(ToggleEvent.prototype, Symbol.toStringTag, {value: 'ToggleEvent', configurable: true});
  const queueToggle = details => {
    const open = N.hasAttribute(handleOf(details), 'open');
    postTask(DOM_MANIPULATION_SOURCE, () => dispatchEventInternal(details,
      new ToggleEvent('toggle', {oldState: open ? 'closed' : 'open', newState: open ? 'open' : 'closed'}), true));
  };

  // Element interfaces other than form controls.
  const align = {align: ['string']};
  defineInterface('HTMLHtmlElement', ['html'], {reflect: {version: ['string']}});
  defineInterface('HTMLHeadElement', ['head']);
  defineInterface('HTMLTitleElement', ['title'], {members: {
    get text() { return N.text(htmlHandle(this, ['title'])); },
    set text(value) { mutated(N.setText(htmlHandle(this, ['title']), String(value))); },
  }});
  defineInterface('HTMLMetaElement', ['meta'], {reflect: {name: ['string'], content: ['string'],
    httpEquiv: ['string', 'http-equiv'], media: ['string'], scheme: ['string']}});
  defineInterface('HTMLBaseElement', ['base'], {reflect: {href: ['url'], target: ['string']}});
  defineInterface('HTMLDivElement', ['div'], {reflect: align});
  defineInterface('HTMLSpanElement', ['span']);
  defineInterface('HTMLParagraphElement', ['p'], {reflect: align});
  defineInterface('HTMLHeadingElement', ['h1', 'h2', 'h3', 'h4', 'h5', 'h6'], {reflect: align});
  defineInterface('HTMLPreElement', ['pre', 'listing', 'xmp'], {reflect: {width: ['long', 'width', 0]}});
  defineInterface('HTMLQuoteElement', ['blockquote', 'q'], {reflect: {cite: ['url']}});
  defineInterface('HTMLBRElement', ['br'], {reflect: {clear: ['string']}});
  defineInterface('HTMLHRElement', ['hr'], {reflect: {align: ['string'], color: ['string'], noShade: ['boolean', 'noshade'],
    size: ['string'], width: ['string']}});
  defineInterface('HTMLUListElement', ['ul'], {reflect: {compact: ['boolean'], type: ['string']}});
  defineInterface('HTMLOListElement', ['ol'], {reflect: {reversed: ['boolean'], start: ['long', 'start', 1],
    type: ['string'], compact: ['boolean']}});
  defineInterface('HTMLLIElement', ['li'], {reflect: {value: ['long', 'value', 0], type: ['string']}});
  defineInterface('HTMLDListElement', ['dl'], {reflect: {compact: ['boolean']}});
  defineInterface('HTMLModElement', ['ins', 'del'], {reflect: {cite: ['url'], dateTime: ['string', 'datetime']}});
  defineInterface('HTMLDataElement', ['data'], {reflect: {value: ['string']}});
  defineInterface('HTMLTimeElement', ['time'], {reflect: {dateTime: ['string', 'datetime']}});
  defineInterface('HTMLMenuElement', ['menu'], {reflect: {compact: ['boolean']}});
  defineInterface('HTMLPictureElement', ['picture']);
  defineInterface('HTMLSourceElement', ['source'], {reflect: {src: ['url'], type: ['string'], srcset: ['string'],
    sizes: ['string'], media: ['string'], width: ['unsigned', 'width', 0], height: ['unsigned', 'height', 0]}});
  defineInterface('HTMLMapElement', ['map'], {reflect: {name: ['string']}});
  defineInterface('HTMLAreaElement', ['area'], {reflect: {alt: ['string'], coords: ['string'], shape: ['string'],
    target: ['string'], download: ['string'], ping: ['string'], rel: ['string'], href: ['url']}});
  defineInterface('HTMLEmbedElement', ['embed'], {reflect: {src: ['url'], type: ['string'], width: ['string'], height: ['string']}});
  defineInterface('HTMLObjectElement', ['object'], {reflect: {data: ['url'], type: ['string'], name: ['string'],
    width: ['string'], height: ['string']}});
  // HTMLMediaElement, HTMLAudioElement and HTMLVideoElement are media.js.
  defineInterface('HTMLTrackElement', ['track'], {reflect: {kind: ['string'], src: ['url'], srclang: ['string'],
    label: ['string'], default: ['boolean']}});

  // <img>: the browser fetches the source layout selects; N.imageState reads
  // how that load stands ([url, state, width, height], state 0 no source,
  // 1 loading, 2 loaded, 3 broken). Each rendering step looks at the
  // document's images and fires load or error once per settled URL
  // (https://html.spec.whatwg.org/#updating-the-image-data, simplified).
  // An image given a source while disconnected (new Image()) loads too: the
  // arena lists it until its load settles (N.detachedImages).
  const IMG_TAGS = ['img'];
  const imageState = node => N.imageState(htmlHandle(node, IMG_TAGS));
  const imageLoads = new WeakMap();
  const checkImage = node => {
    const [url, state] = imageState(node);
    let record = imageLoads.get(node);
    if (record === undefined || record.url !== url) {
      record = {url, settled: false};
      imageLoads.set(node, record);
    }
    if (record.settled) return true;
    if (state === 1 || (state === 0 && !N.hasAttribute(handleOf(node), 'src'))) return false;
    record.settled = true;
    postTask(1, () => fireEvent(node, state === 2 ? 'load' : 'error', {bubbles: false, cancelable: false}));
  };
  // Image loads are watched once the document has made an img element.
  realm.watchImages = false;
  realm.checkImages = () => {
    if (realm.watchImages || !N.hasImages(handleOf(document))) return;
    realm.watchImages = true;
    realm.syncRendering(true);
  };
  realm.imageStep = () => {
    for (const handle of N.queryAll(handleOf(document), 'img')) {
      const node = wrap(handle);
      if (kindOf(node).namespace === HTML_NS) checkImage(node);
    }
    for (const handle of N.detachedImages(handleOf(document))) {
      if (N.isConnected(handle) || checkImage(wrap(handle))) N.forgetDetachedImage(handle);
    }
  };
  const imageSize = (node, attribute) => {
    const value = parseInteger(N.getAttribute(htmlHandle(node, IMG_TAGS), attribute));
    return value === null || value < 0 ? 0 : value;
  };
  const imageDimension = (node, attribute, natural) => {
    const handle = htmlHandle(node, IMG_TAGS);
    if (N.isConnected(handle)) {
      const rects = N.clientRects(handle);
      if (rects.length >= 4) {
        // The content box: the client rect less padding and borders.
        const style = getComputedStyle(node);
        const sides = natural === 2 ? ['left', 'right'] : ['top', 'bottom'];
        let edges = 0;
        for (const side of sides) edges += parseFloat(style[`padding-${side}`]) + parseFloat(style[`border-${side}-width`]);
        return Math.max(0, Math.round(rects[natural] - (edges || 0)));
      }
    }
    if (N.hasAttribute(handle, attribute)) return imageSize(node, attribute);
    return imageState(node)[natural];
  };
  const HTMLImageElement = defineInterface('HTMLImageElement', IMG_TAGS, {members: {
    // The rendered size, else the attribute, else the natural size.
    get width() { return imageDimension(this, 'width', 2); },
    set width(value) { setAttribute(htmlHandle(this, IMG_TAGS), 'width', String(Number(value) >>> 0)); },
    get height() { return imageDimension(this, 'height', 3); },
    set height(value) { setAttribute(htmlHandle(this, IMG_TAGS), 'height', String(Number(value) >>> 0)); },
    get naturalWidth() { return imageState(this)[2]; },
    get naturalHeight() { return imageState(this)[3]; },
    get complete() { return imageState(this)[1] !== 1; },
    get currentSrc() { return imageState(this)[0]; },
    decode() {
      const state = imageState(this)[1];
      if (state === 2) return Promise.resolve();
      if (state !== 1) return Promise.reject(new DOMException('The source image cannot be decoded.', 'EncodingError'));
      return new Promise((resolve, reject) => {
        const settle = event => {
          this.removeEventListener('load', settle);
          this.removeEventListener('error', settle);
          if (event.type === 'load') resolve();
          else reject(new DOMException('The source image cannot be decoded.', 'EncodingError'));
        };
        this.addEventListener('load', settle);
        this.addEventListener('error', settle);
      });
    },
  }, reflect: {alt: ['string'], src: ['url'], srcset: ['string'], sizes: ['string'], crossOrigin: ['string', 'crossorigin'],
    useMap: ['string', 'usemap'], isMap: ['boolean', 'ismap'], referrerPolicy: ['string', 'referrerpolicy'],
    decoding: ['string'], loading: ['string'], name: ['string'], align: ['string'], border: ['string'],
    fetchPriority: ['string', 'fetchpriority']}});
  // The legacy factory `new Image(width, height)`.
  const Image = function Image(width = undefined, height = undefined) {
    if (new.target === undefined) throw new TypeError("Constructor Image requires 'new'");
    const image = wrap(N.createElement(handleOf(document), 'img'));
    if (width !== undefined) image.width = width;
    if (height !== undefined) image.height = height;
    return image;
  };
  Image.prototype = HTMLImageElement.prototype;
  Object.defineProperty(globalThis, 'Image', {value: Image, writable: true, configurable: true});

  // <canvas>: the rendering contexts, serialization and the bitmap reset on
  // width/height changes are canvas.js (`canvasHooks`).
  const CANVAS_TAGS = ['canvas'];
  let canvasHooks = null;
  defineInterface('HTMLCanvasElement', CANVAS_TAGS, {members: {
    getContext(contextId, options = undefined) {
      htmlHandle(this, CANVAS_TAGS);
      if (!arguments.length) throw new TypeError('getContext requires a context id');
      return canvasHooks.getContext(this, String(contextId), options);
    },
    toDataURL(type = undefined, quality = undefined) {
      htmlHandle(this, CANVAS_TAGS);
      return canvasHooks.toDataURL(this, type, quality);
    },
    toBlob(callback, type = undefined, quality = undefined) {
      htmlHandle(this, CANVAS_TAGS);
      if (typeof callback !== 'function') throw new TypeError('toBlob requires a callback');
      canvasHooks.toBlob(this, callback, type, quality);
    },
  }, reflect: {width: ['unsigned', 'width', 300], height: ['unsigned', 'height', 150]}});

  // Tables: the section, row and cell collections and their factories.
  const tableRows = handle => {
    const rows = [];
    const sections = childElements(handle, ['thead', 'tbody', 'tfoot', 'tr']);
    for (const order of ['thead', null, 'tfoot']) {
      for (const section of sections) {
        const local = kindOf(wrap(section)).local;
        if (order === null ? local === 'tbody' || local === 'tr' : local === order) {
          if (local === 'tr') rows.push(section);
          else rows.push(...childElements(section, ['tr']));
        }
      }
    }
    return rows;
  };
  const liveList = (handle, read) => makeCollection(liveRead(handle, read), liveRead(handle, () => namedPairs(read())));
  // HTMLCollection named properties: ids and (for some elements) names.
  const namedPairs = handles => {
    const pairs = [];
    for (const handle of handles) {
      const value = N.getAttribute(handle, 'id');
      if (value) pairs.push([value, handle]);
      const name = N.getAttribute(handle, 'name');
      if (name) pairs.push([name, handle]);
    }
    return pairs;
  };
  const tableCollections = K.table('tableCollections');
  const cachedList = (node, key, read) => {
    let lists = tableCollections.get(node);
    if (lists === undefined) tableCollections.set(node, lists = {});
    return lists[key] ??= liveList(handleOf(node), read);
  };
  const insertChild = (parent, local, index, list) => {
    const handle = handleOf(parent), owner = documentHandle(handle);
    if (index < -1 || index > list.length) throw new DOMException('Index out of range', 'IndexSizeError');
    const element = N.createElement(owner, local);
    const reference = index === -1 || index === list.length ? null : list[index];
    mutated(N.insert(reference === null ? handle : N.parent(reference), element, reference));
    return wrap(element);
  };
  const removeIndexed = (list, index) => {
    if (index === -1) index = list.length - 1;
    if (index < 0 || index >= list.length) {
      if (list.length === 0 && index === -1) return;
      throw new DOMException('Index out of range', 'IndexSizeError');
    }
    const handle = list[index];
    mutated(N.remove(N.parent(handle), handle));
  };
  const TABLE_TAGS = ['table'], SECTIONS_TAGS = ['thead', 'tbody', 'tfoot'], ROW_TAGS = ['tr'], CELLS_TAGS = ['td', 'th'];
  const firstChildNamed = (handle, local) => childElements(handle, [local])[0] ?? null;
  const tableSection = (local) => ({
    get() { return wrap(firstChildNamed(htmlHandle(this, TABLE_TAGS), local)); },
    set(value) {
      const handle = htmlHandle(this, TABLE_TAGS);
      if (value !== null && !isHTML(value, local)) throw new DOMException(`Expected a ${local} element`, 'HierarchyRequestError');
      const existing = firstChildNamed(handle, local);
      if (existing !== null) mutated(N.remove(handle, existing));
      if (value !== null) mutated(N.insert(handle, handleOf(value), sectionReference(handle, local)));
    },
  });
  // Where a new caption (first), thead (before the first element child that
  // is not a caption or colgroup) or tfoot (last) goes.
  const sectionReference = (handle, local) => {
    if (local === 'caption') return N.first(handle);
    if (local !== 'thead') return null;
    let child = N.firstElement(handle);
    while (child !== null && isHTML(wrap(child), 'caption', 'colgroup')) child = N.nextElement(child);
    return child;
  };
  const createSection = (table, local) => {
    const handle = htmlHandle(table, TABLE_TAGS);
    const existing = firstChildNamed(handle, local);
    if (existing !== null) return wrap(existing);
    const element = N.createElement(documentHandle(handle), local);
    mutated(N.insert(handle, element, sectionReference(handle, local)));
    return wrap(element);
  };
  const deleteSection = (table, local) => {
    const handle = htmlHandle(table, TABLE_TAGS), existing = firstChildNamed(handle, local);
    if (existing !== null) mutated(N.remove(handle, existing));
  };
  const tableMembers = {
    get rows() { return cachedList(this, 'rows', ((handle) => () => tableRows(handle))(htmlHandle(this, TABLE_TAGS))); },
    get tBodies() { return cachedList(this, 'tBodies', ((handle) => () => childElements(handle, ['tbody']))(htmlHandle(this, TABLE_TAGS))); },
    createTHead() { return createSection(this, 'thead'); },
    deleteTHead() { deleteSection(this, 'thead'); },
    createTFoot() { return createSection(this, 'tfoot'); },
    deleteTFoot() { deleteSection(this, 'tfoot'); },
    createCaption() { return createSection(this, 'caption'); },
    deleteCaption() { deleteSection(this, 'caption'); },
    createTBody() {
      const handle = htmlHandle(this, TABLE_TAGS), bodies = childElements(handle, ['tbody']);
      const element = N.createElement(documentHandle(handle), 'tbody');
      const last = bodies[bodies.length - 1];
      mutated(N.insert(handle, element, last === undefined ? null : N.nextElement(last)));
      return wrap(element);
    },
    insertRow(index = -1) {
      const handle = htmlHandle(this, TABLE_TAGS), rows = tableRows(handle);
      index = Number(index) | 0;
      if (index < -1 || index > rows.length) throw new DOMException('Index out of range', 'IndexSizeError');
      const row = N.createElement(documentHandle(handle), 'tr');
      if (rows.length === 0) {
        const bodies = childElements(handle, ['tbody']);
        const body = bodies.length ? bodies[bodies.length - 1] : handleOf(this.createTBody());
        mutated(N.insert(body, row, null));
      } else if (index === -1 || index === rows.length) {
        mutated(N.insert(N.parent(rows[rows.length - 1]), row, null));
      } else {
        mutated(N.insert(N.parent(rows[index]), row, rows[index]));
      }
      return wrap(row);
    },
    deleteRow(index) { removeIndexed(tableRows(htmlHandle(this, TABLE_TAGS)), Number(index) | 0); },
  };
  const captionDescriptor = tableSection('caption'), headDescriptor = tableSection('thead'), footDescriptor = tableSection('tfoot');
  Object.defineProperties(tableMembers, {
    caption: {get: captionDescriptor.get, set: captionDescriptor.set, enumerable: true, configurable: true},
    tHead: {get: headDescriptor.get, set: headDescriptor.set, enumerable: true, configurable: true},
    tFoot: {get: footDescriptor.get, set: footDescriptor.set, enumerable: true, configurable: true},
  });
  defineInterface('HTMLTableElement', TABLE_TAGS, {members: tableMembers, reflect: {align: ['string'], border: ['string'],
    frame: ['string'], rules: ['string'], summary: ['string'], width: ['string'], bgColor: ['string', 'bgcolor'],
    cellPadding: ['string', 'cellpadding'], cellSpacing: ['string', 'cellspacing']}});
  defineInterface('HTMLTableCaptionElement', ['caption'], {reflect: align});
  defineInterface('HTMLTableColElement', ['col', 'colgroup'], {reflect: {span: ['unsigned', 'span', 1, true],
    align: ['string'], width: ['string']}});
  defineInterface('HTMLTableSectionElement', SECTIONS_TAGS, {members: {
    get rows() { return cachedList(this, 'rows', ((handle) => () => childElements(handle, ROW_TAGS))(htmlHandle(this, SECTIONS_TAGS))); },
    insertRow(index = -1) { const handle = htmlHandle(this, SECTIONS_TAGS); return insertChild(this, 'tr', Number(index) | 0, childElements(handle, ROW_TAGS)); },
    deleteRow(index) { removeIndexed(childElements(htmlHandle(this, SECTIONS_TAGS), ROW_TAGS), Number(index) | 0); },
  }, reflect: align});
  defineInterface('HTMLTableRowElement', ROW_TAGS, {members: {
    get cells() { return cachedList(this, 'cells', ((handle) => () => childElements(handle, CELLS_TAGS))(htmlHandle(this, ROW_TAGS))); },
    get rowIndex() {
      const handle = htmlHandle(this, ROW_TAGS);
      let table = N.parent(handle);
      if (table !== null && !isHTML(wrap(table), 'table')) table = N.parent(table);
      if (table === null || !isHTML(wrap(table), 'table')) return -1;
      return tableRows(table).indexOf(handle);
    },
    get sectionRowIndex() {
      const handle = htmlHandle(this, ROW_TAGS), parent = N.parent(handle);
      return parent === null ? -1 : childElements(parent, ROW_TAGS).indexOf(handle);
    },
    insertCell(index = -1) { const handle = htmlHandle(this, ROW_TAGS); return insertChild(this, 'td', Number(index) | 0, childElements(handle, CELLS_TAGS)); },
    deleteCell(index) { removeIndexed(childElements(htmlHandle(this, ROW_TAGS), CELLS_TAGS), Number(index) | 0); },
  }, reflect: {align: ['string'], vAlign: ['string', 'valign'], bgColor: ['string', 'bgcolor']}});
  defineInterface('HTMLTableCellElement', CELLS_TAGS, {members: {
    get cellIndex() {
      const handle = htmlHandle(this, CELLS_TAGS), parent = N.parent(handle);
      return parent === null || !isHTML(wrap(parent), 'tr') ? -1 : childElements(parent, CELLS_TAGS).indexOf(handle);
    },
  }, reflect: {colSpan: ['unsigned', 'colspan', 1, true], rowSpan: ['unsigned', 'rowspan', 1], headers: ['string'],
    abbr: ['string'], scope: ['string'], align: ['string'], vAlign: ['string', 'valign'], width: ['string'],
    height: ['string'], noWrap: ['boolean', 'nowrap'], bgColor: ['string', 'bgcolor']}});

  // <details> and <dialog>.
  const DETAILS_TAGS = ['details'], DIALOG_TAGS = ['dialog'];
  defineInterface('HTMLDetailsElement', DETAILS_TAGS, {members: {
    get open() { return N.hasAttribute(htmlHandle(this, DETAILS_TAGS), 'open'); },
    set open(value) {
      const handle = htmlHandle(this, DETAILS_TAGS);
      if (!!value === N.hasAttribute(handle, 'open')) return;
      if (value) setAttribute(handle, 'open', ''); else removeAttributeOf(handle, 'open');
      queueToggle(this);
    },
  }, reflect: {name: ['string']}});
  const dialogReturnValues = K.table('dialogReturnValues');
  const closeDialog = (dialog, result) => {
    const handle = htmlHandle(dialog, DIALOG_TAGS);
    if (!N.hasAttribute(handle, 'open')) return;
    removeAttributeOf(handle, 'open');
    const owner = N.ownerDocument(handle);
    if (owner !== null && N.modal(owner) === handle) N.setModal(owner, null);
    if (result !== undefined && result !== null) dialogReturnValues.set(dialog, String(result));
    postTask(DOM_MANIPULATION_SOURCE, () => fireEvent(dialog, 'close', {bubbles: false, cancelable: false}));
  };
  // Modal dialogs match `:modal` and the UA stylesheet centers them in the
  // viewport above the page; there is no real top layer, inertness or
  // ::backdrop yet.
  defineInterface('HTMLDialogElement', DIALOG_TAGS, {members: {
    get open() { return N.hasAttribute(htmlHandle(this, DIALOG_TAGS), 'open'); },
    set open(value) { const handle = htmlHandle(this, DIALOG_TAGS); if (value) setAttribute(handle, 'open', ''); else removeAttributeOf(handle, 'open'); },
    get returnValue() { htmlHandle(this, DIALOG_TAGS); return dialogReturnValues.get(this) ?? ''; },
    set returnValue(value) { htmlHandle(this, DIALOG_TAGS); dialogReturnValues.set(this, String(value)); },
    show() { const handle = htmlHandle(this, DIALOG_TAGS); if (!N.hasAttribute(handle, 'open')) setAttribute(handle, 'open', ''); },
    showModal() {
      const handle = htmlHandle(this, DIALOG_TAGS);
      if (N.hasAttribute(handle, 'open')) return;
      if (!N.isConnected(handle)) throw new DOMException('The dialog is not connected', 'InvalidStateError');
      setAttribute(handle, 'open', '');
      const owner = N.ownerDocument(handle);
      if (owner !== null) N.setModal(owner, handle);
      const target = N.query(handle, '[autofocus]');
      focusElement(target === null ? this : wrap(target));
    },
    close(result = undefined) { closeDialog(this, result); },
    requestClose(result = undefined) {
      htmlHandle(this, DIALOG_TAGS);
      if (fireEvent(this, 'cancel', {bubbles: false, cancelable: true})) closeDialog(this, result);
    },
  }});
  // HTMLIFrameElement is in iframe.js.

  // SVG element interfaces (only the inheritance chain so far; their members
  // are step 6.4).
  class SVGElement extends Element {}
  class SVGGraphicsElement extends SVGElement {}
  class SVGSVGElement extends SVGGraphicsElement {}
  class SVGGeometryElement extends SVGGraphicsElement {}
  class SVGTextContentElement extends SVGGraphicsElement {}
  class SVGTextPositioningElement extends SVGTextContentElement {}
  class SVGGradientElement extends SVGElement {}
  svgInterfaces['*'] = SVGElement;
  svgInterfaces.svg = SVGSVGElement;
  const svgClasses = [SVGElement, SVGGraphicsElement, SVGSVGElement, SVGGeometryElement, SVGTextContentElement,
    SVGTextPositioningElement, SVGGradientElement];
  // The element interfaces of SVG 2 (each tag its own, named after it),
  // by base interface; their members are still those of the base.
  const svgTags = [
    [SVGGraphicsElement, {g: 'G', use: 'Use', image: 'Image', foreignObject: 'ForeignObject', switch: 'Switch',
      a: 'A', defs: 'Defs'}],
    [SVGGeometryElement, {path: 'Path', rect: 'Rect', circle: 'Circle', ellipse: 'Ellipse', line: 'Line',
      polyline: 'Polyline', polygon: 'Polygon'}],
    [SVGTextPositioningElement, {text: 'Text', tspan: 'TSpan'}],
    [SVGTextContentElement, {textPath: 'TextPath'}],
    [SVGGradientElement, {linearGradient: 'LinearGradient', radialGradient: 'RadialGradient'}],
    [SVGElement, {title: 'Title', desc: 'Desc', metadata: 'Metadata', style: 'Style', script: 'Script',
      symbol: 'Symbol', stop: 'Stop', clipPath: 'ClipPath', mask: 'Mask', pattern: 'Pattern', marker: 'Marker',
      filter: 'Filter', view: 'View', animate: 'Animate', animateTransform: 'AnimateTransform', set: 'Set',
      feBlend: 'FEBlend', feColorMatrix: 'FEColorMatrix', feComposite: 'FEComposite', feFlood: 'FEFlood',
      feGaussianBlur: 'FEGaussianBlur', feOffset: 'FEOffset', feMerge: 'FEMerge', feMergeNode: 'FEMergeNode'}],
  ];
  const svgGlobals = {};
  for (const [base, tags] of svgTags) {
    for (const [tag, name] of Object.entries(tags)) {
      const constructor = {[`SVG${name}Element`]: class extends base {}}[`SVG${name}Element`];
      svgInterfaces[tag] = constructor;
      svgClasses.push(constructor);
    }
  }
  for (const constructor of svgClasses) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
    svgGlobals[constructor.name] = constructor;
  }
  Object.assign(globalThis, {DOMStringMap, ToggleEvent, ...svgGlobals});
  // Document collections of elements (live HTMLCollections).
  const documentLists = K.table('documentLists');
  const documentList = (object, key, read) => {
    documentThis(object);
    let lists = documentLists.get(object);
    if (lists === undefined) documentLists.set(object, lists = {});
    return lists[key] ??= liveList(handleOf(object), read);
  };
  const tagList = (key, selector) => ({get() { const handle = handleOf(this); return documentList(this, key, () => N.queryAll(handle, selector)); },
    enumerable: true, configurable: true});
  Object.defineProperties(Document.prototype, {
    forms: tagList('forms', 'form'), images: tagList('images', 'img'), embeds: tagList('embeds', 'embed'),
    plugins: tagList('plugins', 'embed'), scripts: tagList('scripts', 'script'),
    links: tagList('links', 'a[href], area[href]'), anchors: tagList('anchors', 'a[name]'),
  });
