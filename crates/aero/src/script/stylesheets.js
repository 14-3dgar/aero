  // The CSSOM sheet model: CSSStyleSheet (of `<style>`/`<link>` elements and
  // constructed by script), CSSRuleList and the rule interfaces, MediaList,
  // StyleSheetList (document.styleSheets) and adoptedStyleSheets on Document
  // and ShadowRoot. A rule is kept as its source text (natively split, see
  // cssom.rs `split_rules`); a sheet changed through the CSSOM is serialized
  // and handed to the style engine (an element's sheet replaces its text,
  // adopted sheets follow the document's own sheets).
  // References: https://drafts.csswg.org/cssom/#the-cssstylesheet-interface,
  // #the-cssrule-interface, #dom-documentorshadowroot-adoptedstylesheets.
  const sheetSlots = K.table('sheets'), ruleSlots = K.table('cssRuleStates'), listSlots = K.table('cssLists');
  const sheetState = object => {
    const state = sheetSlots.get(object);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const ruleState = object => {
    const state = ruleSlots.get(object);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const splitRules = text => call('cssRules', 0, text);
  const STYLE_RULE = 1, IMPORT_RULE = 3, MEDIA_RULE = 4, FONT_FACE_RULE = 5, PAGE_RULE = 6, KEYFRAMES_RULE = 7,
    KEYFRAME_RULE = 8, NAMESPACE_RULE = 10, SUPPORTS_RULE = 12;
  // A rule's prelude (before its block) and block body.
  const ruleParts = text => {
    const open = text.indexOf('{');
    if (open === -1) return {prelude: text.replace(/;\s*$/, '').trim(), body: null};
    return {prelude: text.slice(0, open).trim(), body: text.slice(open + 1, text.lastIndexOf('}') > open ? text.lastIndexOf('}') : text.length).trim()};
  };
  const ruleKind = (text, parent) => {
    if (parent !== null && parent.kind === 'keyframes') return ['keyframe', KEYFRAME_RULE];
    if (text[0] !== '@') return ['style', STYLE_RULE];
    const name = /^@([-\w]+)/.exec(text)?.[1]?.toLowerCase() ?? '';
    switch (name.replace(/^-(webkit|moz)-/, '')) {
      case 'media': return ['media', MEDIA_RULE];
      case 'supports': return ['supports', SUPPORTS_RULE];
      case 'import': return ['import', IMPORT_RULE];
      case 'font-face': return ['font-face', FONT_FACE_RULE];
      case 'keyframes': return ['keyframes', KEYFRAMES_RULE];
      case 'page': return ['page', PAGE_RULE];
      case 'namespace': return ['namespace', NAMESPACE_RULE];
      case 'layer': return [text.includes('{') ? 'layer' : 'layer-statement', 0];
      case 'container': return ['container', 0];
      default: return ['unknown', 0];
    }
  };
  const GROUPING = new Set(['media', 'supports', 'layer', 'container', 'keyframes']);
  const ruleClass = kind => ({style: CSSStyleRule, media: CSSMediaRule, supports: CSSSupportsRule, import: CSSImportRule,
    'font-face': CSSFontFaceRule, keyframes: CSSKeyframesRule, keyframe: CSSKeyframeRule, page: CSSPageRule,
    namespace: CSSNamespaceRule, layer: CSSLayerBlockRule, 'layer-statement': CSSLayerStatementRule, container: CSSContainerRule})[kind] ?? CSSRule;
  // Rule states: {text, kind, type, sheet, parent, children (grouping rules,
  // lazily), wrapper, style}.
  const makeRule = (text, sheet, parent) => {
    const [kind, type] = ruleKind(text, parent);
    const state = {text, kind, type, sheet, parent, children: null, wrapper: null, style: null};
    const wrapper = Object.create(ruleClass(kind).prototype);
    state.wrapper = wrapper;
    ruleSlots.set(wrapper, state);
    return state;
  };
  const ruleChildren = state => {
    if (state.children === null) {
      const body = ruleParts(state.text).body ?? '';
      state.children = state.kind === 'keyframes' ? keyframeTexts(body).map(text => makeRule(text, state.sheet, state))
        : splitRules(body).map(text => makeRule(text, state.sheet, state));
    }
    return state.children;
  };
  // Keyframe blocks are qualified rules too; split them like style rules.
  const keyframeTexts = body => splitRules(body);
  // A grouping rule's text after its children changed.
  const serializeGroup = state => {
    const {prelude} = ruleParts(state.text);
    const children = state.children.map(child => '  ' + child.text).join('\n');
    state.text = `${prelude} {\n${children}\n}`;
  };
  // Propagates a rule change up to its sheet.
  const ruleChanged = state => {
    for (let parent = state.parent; parent !== null; parent = parent.parent) serializeGroup(parent);
    if (state.sheet !== null) commitSheet(state.sheet);
  };
  // Sheet states: {owner (element wrapper or null), constructed, rules,
  // source, edited, media, disabled, title, href, adopters, document}.
  const sheetRules = state => {
    if (state.owner !== null) {
      // The text is fetched again only when its stamp says it may differ.
      const stamp = call('sheetStamp', handleOf(state.owner));
      if (state.rules !== null && stamp === state.stamp) return state.rules;
      const {text, edited} = call('sheetText', handleOf(state.owner));
      state.stamp = stamp;
      if (state.rules === null || (!edited && text !== state.source)) {
        state.source = text ?? '';
        state.rules = text === null ? [] : splitRules(text).map(rule => makeRule(rule, state, null));
      }
    }
    return state.rules;
  };
  const sheetText = state => {
    const text = sheetRules(state).map(rule => rule.text).join('\n');
    const media = state.media.join(', ');
    return state.constructed && media !== '' ? `@media ${media} {\n${text}\n}` : text;
  };
  // Hands a changed sheet to the style engine.
  const commitSheet = state => {
    if (state.owner !== null) {
      call('setSheetText', handleOf(state.owner), sheetRules(state).map(rule => rule.text).join('\n'));
      return;
    }
    for (const root of [...state.adopters]) syncAdopted(root);
  };
  const ruleIndex = (rules, index, inserting) => {
    index = Number(index) >>> 0;
    if (index > rules.length || (!inserting && index === rules.length)) throw new DOMException(`Index ${index} is out of range`, 'IndexSizeError');
    return index;
  };
  // Parses the one rule of `text` for insertRule.
  const parseOneRule = (text, top) => {
    const rules = splitRules(String(text));
    if (rules.length !== 1) throw new DOMException('Failed to parse the rule', 'SyntaxError');
    if (rules[0][0] !== '@' && !rules[0].includes('{')) throw new DOMException('Failed to parse the rule', 'SyntaxError');
    if (!top && /^@(import|namespace)\b/i.test(rules[0])) throw new DOMException('This rule is not allowed here', 'HierarchyRequestError');
    return rules[0];
  };
  class CSSRuleList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return listRules(this).length; }
    item(index) { const rules = listRules(this); return rules[Number(index) >>> 0]?.wrapper ?? null; }
    *[Symbol.iterator]() { for (let index = 0; index < listRules(this).length; index++) yield listRules(this)[index].wrapper; }
  }
  const listRules = list => {
    const read = listSlots.get(list);
    if (read === undefined) throw new TypeError('Illegal invocation');
    return read();
  };
  const listIndex = key => typeof key === 'string' && /^(0|[1-9][0-9]*)$/.test(key) && Number(key) < 4294967295;
  // A live list over `read()`, with indexed properties.
  const ruleList = read => {
    const target = Object.create(CSSRuleList.prototype);
    const proxy = new Proxy(target, {
      get(target, key, receiver) { return listIndex(key) ? read()[Number(key)]?.wrapper : Reflect.get(target, key, receiver); },
      has(target, key) { return listIndex(key) ? Number(key) < read().length : Reflect.has(target, key); },
      ownKeys(target) { return [...read().map((_, index) => String(index)), ...Reflect.ownKeys(target)]; },
      getOwnPropertyDescriptor(target, key) {
        if (!listIndex(key)) return Reflect.getOwnPropertyDescriptor(target, key);
        const rule = read()[Number(key)];
        return rule === undefined ? undefined : {value: rule.wrapper, writable: false, enumerable: true, configurable: true};
      },
      set(target, key, value, receiver) { return listIndex(key) ? false : Reflect.set(target, key, value, receiver); },
      defineProperty(target, key, descriptor) { return listIndex(key) ? false : Reflect.defineProperty(target, key, descriptor); },
      deleteProperty(target, key) { return listIndex(key) ? false : Reflect.deleteProperty(target, key); },
      preventExtensions() { return false; },
    });
    listSlots.set(target, read); listSlots.set(proxy, read);
    return proxy;
  };
  class CSSRule {
    constructor() { throw new TypeError('Illegal constructor'); }
    get cssText() { return ruleState(this).text; }
    set cssText(value) { ruleState(this); }
    get type() { return ruleState(this).type; }
    get parentRule() { return ruleState(this).parent?.wrapper ?? null; }
    get parentStyleSheet() { return ruleState(this).sheet?.wrapper ?? null; }
  }
  for (const [name, value] of Object.entries({STYLE_RULE, CHARSET_RULE: 2, IMPORT_RULE, MEDIA_RULE, FONT_FACE_RULE, PAGE_RULE,
    KEYFRAMES_RULE, KEYFRAME_RULE, MARGIN_RULE: 9, NAMESPACE_RULE, COUNTER_STYLE_RULE: 11, SUPPORTS_RULE, FONT_FEATURE_VALUES_RULE: 14})) {
    Object.defineProperty(CSSRule, name, {value, enumerable: true});
    Object.defineProperty(CSSRule.prototype, name, {value, enumerable: true});
  }
  // The `style` of rules with declarations.
  const ruleStyle = state => state.style ??= declarationFor({rule: state});
  // The rule text with new declarations.
  const withDeclarations = (state, declarations) => {
    const {prelude} = ruleParts(state.text);
    return declarations === '' ? `${prelude} { }` : `${prelude} { ${declarations} }`;
  };
  ruleDeclaration = (slot, op, ...args) => {
    const state = slot.rule, body = ruleParts(state.text).body ?? '';
    if (op === 'cssText') return call('declaration', 0, body, 'names').text;
    const result = call('declaration', 0, body, op, ...args);
    if (op === 'set' || op === 'remove' || op === 'text') {
      if (result.text !== body) { state.text = withDeclarations(state, result.text); ruleChanged(state); }
    }
    return result.value;
  };
  class CSSStyleRule extends CSSRule {
    get selectorText() { return ruleParts(ruleState(this).text).prelude; }
    set selectorText(value) {
      const state = ruleState(this), selector = String(value).trim();
      if (selector === '' || selector.includes('{') || selector.includes('}')) return;
      state.text = `${selector} {${state.text.slice(state.text.indexOf('{') + 1)}`;
      ruleChanged(state);
    }
    get style() { return ruleStyle(ruleState(this)); }
    set style(value) { ruleStyle(ruleState(this)).cssText = value; }
  }
  // Grouping rules: children are rules of their block.
  class CSSGroupingRule extends CSSRule {
    get cssRules() { const state = ruleState(this); return state.list ??= ruleList(() => ruleChildren(state)); }
    insertRule(rule, index = 0) {
      const state = ruleState(this), children = ruleChildren(state);
      index = ruleIndex(children, index, true);
      children.splice(index, 0, makeRule(parseOneRule(rule, false), state.sheet, state));
      ruleChanged(children[index]);
      return index;
    }
    deleteRule(index) {
      const state = ruleState(this), children = ruleChildren(state);
      index = ruleIndex(children, index, false);
      const [removed] = children.splice(index, 1);
      removed.parent = null; removed.sheet = null;
      serializeGroup(state);
      ruleChanged(state);
    }
  }
  class CSSConditionRule extends CSSGroupingRule {
    get conditionText() { return ruleParts(ruleState(this).text).prelude.replace(/^@[-\w]+\s*/, ''); }
  }
  class CSSMediaRule extends CSSConditionRule {
    get media() { const state = ruleState(this); return state.media ??= mediaList(() => [this.conditionText], null); }
  }
  class CSSSupportsRule extends CSSConditionRule {}
  class CSSContainerRule extends CSSConditionRule {}
  class CSSLayerBlockRule extends CSSGroupingRule {
    get name() { return ruleParts(ruleState(this).text).prelude.replace(/^@layer\s*/i, ''); }
  }
  class CSSLayerStatementRule extends CSSRule {
    get nameList() { return Object.freeze(ruleParts(ruleState(this).text).prelude.replace(/^@layer\s*/i, '').split(',').map(name => name.trim()).filter(Boolean)); }
  }
  class CSSImportRule extends CSSRule {
    get href() { const match = /^@import\s+(?:url\(\s*)?(['"]?)([^'")\s]*)\1/i.exec(ruleState(this).text); return match?.[2] ?? ''; }
    get media() { const state = ruleState(this); return state.media ??= mediaList(() => [], null); }
    get styleSheet() { ruleState(this); return null; }
    get layerName() { ruleState(this); return null; }
    get supportsText() { ruleState(this); return null; }
  }
  class CSSFontFaceRule extends CSSRule { get style() { return ruleStyle(ruleState(this)); } }
  class CSSPageRule extends CSSGroupingRule {
    get selectorText() { return ruleParts(ruleState(this).text).prelude.replace(/^@page\s*/i, ''); }
    get style() { return ruleStyle(ruleState(this)); }
  }
  class CSSNamespaceRule extends CSSRule {
    get namespaceURI() { return /(?:url\(\s*)?['"]?([^'")\s;]+)['"]?\)?\s*;?\s*$/.exec(ruleState(this).text)?.[1] ?? ''; }
    get prefix() { const parts = ruleParts(ruleState(this).text).prelude.split(/\s+/); return parts.length > 2 ? parts[1] : ''; }
  }
  class CSSKeyframesRule extends CSSRule {
    get name() { return ruleParts(ruleState(this).text).prelude.replace(/^@[-\w]*keyframes\s*/i, ''); }
    get cssRules() { const state = ruleState(this); return state.list ??= ruleList(() => ruleChildren(state)); }
    get length() { return ruleChildren(ruleState(this)).length; }
    appendRule(rule) {
      const state = ruleState(this), children = ruleChildren(state);
      children.push(makeRule(parseOneRule(rule, false), state.sheet, state));
      ruleChanged(children[children.length - 1]);
    }
    deleteRule(select) {
      const state = ruleState(this), children = ruleChildren(state);
      const index = children.findIndex(child => ruleParts(child.text).prelude === String(select).trim());
      if (index === -1) return;
      children.splice(index, 1);
      serializeGroup(state);
      ruleChanged(state);
    }
    findRule(select) { return ruleChildren(ruleState(this)).find(child => ruleParts(child.text).prelude === String(select).trim())?.wrapper ?? null; }
  }
  class CSSKeyframeRule extends CSSRule {
    get keyText() { return ruleParts(ruleState(this).text).prelude; }
    get style() { return ruleStyle(ruleState(this)); }
  }

  // MediaList: a sheet's (or rule's) media query list.
  const mediaSlots = K.table('mediaLists');
  const sheetMediaState = list => {
    const state = mediaSlots.get(list);
    if (state === undefined) throw new TypeError('Illegal invocation');
    return state;
  };
  const parseMedia = text => String(text).split(',').map(query => query.trim().replace(/\s+/g, ' ')).filter(Boolean);
  // `read()` returns the queries; `write(queries)` stores them (null: read-only).
  const mediaList = (read, write) => {
    const list = Object.create(MediaList.prototype);
    mediaSlots.set(list, {read, write});
    return list;
  };
  class MediaList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get mediaText() { return sheetMediaState(this).read().join(', '); }
    set mediaText(value) { const state = sheetMediaState(this); state.write?.(value === null ? [] : parseMedia(value)); }
    get length() { return sheetMediaState(this).read().length; }
    item(index) { return sheetMediaState(this).read()[Number(index) >>> 0] ?? null; }
    appendMedium(medium) {
      const state = sheetMediaState(this), queries = state.read(), [query] = parseMedia(medium);
      if (query !== undefined && !queries.includes(query)) state.write?.([...queries, query]);
    }
    deleteMedium(medium) {
      const state = sheetMediaState(this), queries = state.read(), [query] = parseMedia(medium);
      if (!queries.includes(query)) throw new DOMException('The medium is not in the list', 'NotFoundError');
      state.write?.(queries.filter(item => item !== query));
    }
    toString() { return this.mediaText; }
    *[Symbol.iterator]() { yield* sheetMediaState(this).read(); }
  }

  class StyleSheet {
    constructor() { throw new TypeError('Illegal constructor'); }
    get type() { sheetState(this); return 'text/css'; }
    get href() { return sheetState(this).href; }
    get ownerNode() { return sheetState(this).owner; }
    get parentStyleSheet() { sheetState(this); return null; }
    get title() { return sheetState(this).title; }
    get media() {
      const state = sheetState(this);
      return state.mediaList ??= mediaList(() => state.owner !== null ? parseMedia(state.owner.getAttribute('media') ?? '') : state.media,
        state.owner !== null ? queries => state.owner.setAttribute('media', queries.join(', ')) : queries => { state.media = queries; commitSheet(state); });
    }
    get disabled() {
      const state = sheetState(this), owner = state.owner;
      if (owner === null) return state.disabled;
      return kindOf(owner).local === 'style' ? owner.disabled : owner.hasAttribute('disabled');
    }
    set disabled(value) {
      const state = sheetState(this), owner = state.owner;
      value = Boolean(value);
      if (owner === null) { if (state.disabled !== value) { state.disabled = value; commitSheet(state); } return; }
      if (kindOf(owner).local === 'style') owner.disabled = value; else owner.toggleAttribute('disabled', value);
    }
  }
  class CSSStyleSheet extends StyleSheet {
    constructor(options = undefined) {
      const init = options ?? {};
      if (typeof init !== 'object') throw new TypeError('CSSStyleSheetInit must be an object');
      const media = init.media === undefined ? [] : typeof init.media === 'string' ? parseMedia(init.media) : [...init.media].map(String);
      const sheet = Object.create(new.target.prototype);
      const state = {owner: null, constructed: true, rules: [], source: '', media, disabled: Boolean(init.disabled),
        title: null, href: null, adopters: new Set(), document, wrapper: sheet, mediaList: null};
      sheetSlots.set(sheet, state);
      return sheet;
    }
    get ownerRule() { sheetState(this); return null; }
    get cssRules() { const state = sheetState(this); return state.list ??= ruleList(() => sheetRules(state)); }
    get rules() { return this.cssRules; }
    insertRule(rule, index = 0) {
      const state = sheetState(this), rules = sheetRules(state);
      index = ruleIndex(rules, index, true);
      const text = parseOneRule(rule, true);
      if (state.constructed && /^@import\b/i.test(text)) throw new DOMException('@import is not allowed in constructed style sheets', 'SyntaxError');
      rules.splice(index, 0, makeRule(text, state, null));
      commitSheet(state);
      return index;
    }
    deleteRule(index) {
      const state = sheetState(this), rules = sheetRules(state);
      index = ruleIndex(rules, index, false);
      const [removed] = rules.splice(index, 1);
      removed.sheet = null;
      commitSheet(state);
    }
    addRule(selector = 'undefined', style = 'undefined', index = undefined) {
      const rules = sheetRules(sheetState(this));
      this.insertRule(`${selector} { ${style} }`, index === undefined ? rules.length : index);
      return -1;
    }
    removeRule(index = 0) { this.deleteRule(index); }
    replaceSync(text) {
      const state = sheetState(this);
      if (!state.constructed) throw new DOMException('Only constructed style sheets can be replaced', 'NotAllowedError');
      // @import rules are ignored in constructed sheets.
      state.rules = splitRules(String(text)).filter(rule => !/^@import\b/i.test(rule)).map(rule => makeRule(rule, state, null));
      commitSheet(state);
    }
    replace(text) {
      try { this.replaceSync(text); } catch (error) { return Promise.reject(error); }
      return Promise.resolve(this);
    }
  }
  // The sheet of a `<style>` or `<link rel=stylesheet>` element.
  const ownerSheets = K.table('ownerSheets');
  const sheetFor = element => {
    let sheet = ownerSheets.get(element);
    if (sheet === undefined) {
      sheet = Object.create(CSSStyleSheet.prototype);
      const link = kindOf(element).local === 'link';
      sheetSlots.set(sheet, {owner: element, constructed: false, rules: null, source: '', media: [], disabled: false,
        title: element.getAttribute('title'), href: link ? element.href : null, adopters: new Set(), document: element.ownerDocument,
        wrapper: sheet, mediaList: null});
      ownerSheets.set(element, sheet);
    }
    return sheet;
  };
  Object.defineProperty(HTMLStyleElement.prototype, 'sheet', {get() {
    const handle = handleOf(this);
    if (handle === undefined || kindOf(this).local !== 'style') throw new TypeError('Illegal invocation');
    const type = this.getAttribute('type');
    return N.isConnected(handle) && (type === null || type.trim() === '' || type.toLowerCase() === 'text/css') ? sheetFor(this) : null;
  }, enumerable: true, configurable: true});
  Object.defineProperty(HTMLLinkElement.prototype, 'sheet', {get() {
    const handle = handleOf(this);
    if (handle === undefined || kindOf(this).local !== 'link') throw new TypeError('Illegal invocation');
    const rel = (this.getAttribute('rel') ?? '').toLowerCase().split(/\s+/);
    return N.isConnected(handle) && rel.includes('stylesheet') && this.hasAttribute('href') ? sheetFor(this) : null;
  }, enumerable: true, configurable: true});

  // document.styleSheets: the sheets of the document's style and link
  // elements, in tree order.
  const sheetLists = K.table('styleSheetLists');
  class StyleSheetList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return sheetLists.get(this)().length; }
    item(index) { return sheetLists.get(this)()[Number(index) >>> 0] ?? null; }
    *[Symbol.iterator]() { yield* sheetLists.get(this)(); }
  }
  const styleSheetList = read => {
    const target = Object.create(StyleSheetList.prototype);
    const proxy = new Proxy(target, {
      get(target, key, receiver) { return listIndex(key) ? read()[Number(key)] : Reflect.get(target, key, receiver); },
      has(target, key) { return listIndex(key) ? Number(key) < read().length : Reflect.has(target, key); },
      ownKeys(target) { return [...read().map((_, index) => String(index)), ...Reflect.ownKeys(target)]; },
      getOwnPropertyDescriptor(target, key) {
        if (!listIndex(key)) return Reflect.getOwnPropertyDescriptor(target, key);
        const sheet = read()[Number(key)];
        return sheet === undefined ? undefined : {value: sheet, writable: false, enumerable: true, configurable: true};
      },
      set(target, key, value, receiver) { return listIndex(key) ? false : Reflect.set(target, key, value, receiver); },
      defineProperty(target, key, descriptor) { return listIndex(key) ? false : Reflect.defineProperty(target, key, descriptor); },
      deleteProperty(target, key) { return listIndex(key) ? false : Reflect.deleteProperty(target, key); },
      preventExtensions() { return false; },
    });
    sheetLists.set(target, read); sheetLists.set(proxy, read);
    return proxy;
  };

  // adoptedStyleSheets: an observable array per document or shadow root;
  // every change hands the sheets' text to the style engine.
  const adoptedStates = K.table('adoptedSheets');
  const constructedSheet = sheet => {
    const state = sheetSlots.get(sheet);
    if (state === undefined || !state.constructed) throw new DOMException('Only constructed style sheets can be adopted', 'NotAllowedError');
    return state;
  };
  const syncAdopted = root => {
    const state = adoptedStates.get(root);
    // Array methods run the traps between their steps (holes included).
    const sheets = state.sheets.filter(sheet => sheetSlots.has(sheet));
    for (const sheet of state.previous) sheetSlots.get(sheet).adopters.delete(root);
    state.previous = sheets;
    for (const sheet of sheets) sheetSlots.get(sheet).adopters.add(root);
    const texts = sheets.map(sheet => sheetSlots.get(sheet)).filter(sheet => !sheet.disabled).map(sheetText);
    mutated(N.setAdoptedSheets(handleOf(root), ...texts));
  };
  const adoptedState = root => {
    let state = adoptedStates.get(root);
    if (state !== undefined) return state;
    const sheets = [];
    const changed = () => syncAdopted(root);
    const proxy = new Proxy(sheets, {
      set(target, key, value, receiver) {
        if (listIndex(key)) constructedSheet(value);
        const ok = Reflect.set(target, key, value, receiver);
        changed();
        return ok;
      },
      defineProperty(target, key, descriptor) {
        if (listIndex(key) && 'value' in descriptor) constructedSheet(descriptor.value);
        const ok = Reflect.defineProperty(target, key, descriptor);
        changed();
        return ok;
      },
      deleteProperty(target, key) { const ok = Reflect.deleteProperty(target, key); changed(); return ok; },
    });
    state = {sheets, proxy, previous: []};
    adoptedStates.set(root, state);
    return state;
  };
  const adoptedAccessor = check => ({
    get() { check(this); return adoptedState(this).proxy; },
    set(value) {
      check(this);
      if (value === null || typeof value !== 'object' || typeof value[Symbol.iterator] !== 'function') throw new TypeError('adoptedStyleSheets must be iterable');
      const sheets = [...value];
      for (const sheet of sheets) constructedSheet(sheet);
      const state = adoptedState(this);
      state.sheets.length = 0;
      state.sheets.push(...sheets);
      syncAdopted(this);
    },
    enumerable: true, configurable: true,
  });
  Object.defineProperty(Document.prototype, 'adoptedStyleSheets', adoptedAccessor(documentThis));
  Object.defineProperty(ShadowRoot.prototype, 'adoptedStyleSheets', adoptedAccessor(root => shadowInfo(root)));
  Object.defineProperty(Document.prototype, 'styleSheets', {get() {
    documentThis(this);
    let list = sheetLists.get(this);
    const handle = handleOf(this);
    if (list === undefined) sheetLists.set(this, list = styleSheetList(() => this === document ? call('sheetOwners', handle).map(owner => sheetFor(wrap(owner))) : []));
    return list;
  }, enumerable: true, configurable: true});
  Object.defineProperty(ShadowRoot.prototype, 'styleSheets', {get() {
    shadowInfo(this);
    let list = sheetLists.get(this);
    if (list === undefined) sheetLists.set(this, list = styleSheetList(() => []));
    return list;
  }, enumerable: true, configurable: true});

  const sheetInterfaces = [StyleSheet, CSSStyleSheet, CSSRuleList, CSSRule, CSSStyleRule, CSSGroupingRule, CSSConditionRule,
    CSSMediaRule, CSSSupportsRule, CSSContainerRule, CSSLayerBlockRule, CSSLayerStatementRule, CSSImportRule, CSSFontFaceRule,
    CSSPageRule, CSSNamespaceRule, CSSKeyframesRule, CSSKeyframeRule, MediaList, StyleSheetList];
  for (const constructor of sheetInterfaces) {
    for (const key of Object.getOwnPropertyNames(constructor.prototype)) {
      if (key !== 'constructor') Object.defineProperty(constructor.prototype, key, {enumerable: true});
    }
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
    Object.defineProperty(globalThis, constructor.name, {value: constructor, writable: true, configurable: true});
  }

  // The CSS namespace: supports() through the style engine's parser, and
  // escape() (CSSOM "serialize an identifier").
  // References: https://drafts.csswg.org/css-conditional-3/#the-css-namespace,
  // https://drafts.csswg.org/cssom/#the-css.escape()-method.
  const escapeIdentifier = value => {
    let out = '';
    for (let i = 0; i < value.length; i++) {
      const c = value.charCodeAt(i), ch = value[i];
      const digit = c >= 0x30 && c <= 0x39;
      if (c === 0) out += '\uFFFD';
      else if ((c >= 1 && c <= 0x1f) || c === 0x7f || (i === 0 && digit) || (i === 1 && digit && value[0] === '-'))
        out += '\\' + c.toString(16) + ' ';
      else if (i === 0 && ch === '-' && value.length === 1) out += '\\-';
      else if (c >= 0x80 || ch === '-' || ch === '_' || digit || (c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a)) out += ch;
      else out += '\\' + ch;
    }
    return out;
  };
  const cssNamespace = Object.create(Object.prototype, {
    supports: {value: function supports(...args) {
      if (args.length === 0) throw new TypeError('CSS.supports requires an argument');
      return args.length === 1 ? call('cssSupports', 0, String(args[0])) : call('cssSupports', 0, String(args[0]), String(args[1]));
    }, writable: true, enumerable: true, configurable: true},
    escape: {value: function escape(value) {
      if (arguments.length === 0) throw new TypeError('CSS.escape requires an argument');
      return escapeIdentifier(String(value));
    }, writable: true, enumerable: true, configurable: true},
    [Symbol.toStringTag]: {value: 'CSS', configurable: true},
  });
  Object.defineProperty(globalThis, 'CSS', {value: cssNamespace, writable: true, configurable: true});
