  // Form controls: HTMLInputElement, HTMLTextAreaElement, HTMLSelectElement,
  // HTMLOptionElement, HTMLButtonElement, HTMLFormElement and the other
  // form-associated and labelable elements, their activation behavior
  // (checkbox/radio toggling, submit and reset buttons), form submission and
  // reset, FormData and SubmitEvent. Values, checkedness, selectedness and the
  // selection are native (dom/forms.rs), so rendering and `:checked` follow
  // them. Constraint validation is a stub: every control is valid.
  // References: https://html.spec.whatwg.org/#forms, #the-input-element,
  // #form-submission-algorithm, #constructing-the-form-data-set.
  const INPUT_TAGS = ['input'], TEXTAREA_TAGS = ['textarea'], SELECT_TAGS = ['select'], OPTION_TAGS = ['option'],
    BUTTON_TAGS = ['button'], FORM_TAGS = ['form'], LABEL_TAGS = ['label'], FIELDSET_TAGS = ['fieldset'], OUTPUT_TAGS = ['output'],
    PROGRESS_TAGS = ['progress'], METER_TAGS = ['meter'], OPTGROUP_TAGS = ['optgroup'], LEGEND_TAGS = ['legend'], DATALIST_TAGS = ['datalist'];
  const LABELABLE = ['button', 'input', 'meter', 'output', 'progress', 'select', 'textarea'];
  const labelable = node => isHTML(node, ...LABELABLE) && !(isHTML(node, 'input') && N.inputType(handleOf(node)) === 'hidden');
  // The root of a node's tree, as a handle.
  const rootHandle = handle => { let root = handle; for (let parent = N.parent(root); parent !== null; parent = N.parent(root)) root = parent; return root; };
  // The first element with this ID in the tree of `handle`.
  const elementByIdInTree = (handle, value) => {
    const root = rootHandle(handle);
    if (kindOf(wrap(root)).type === 9) return N.getElementById(root, value);
    return N.queryAll(root, '[id]').find(candidate => N.getAttribute(candidate, 'id') === value) ?? null;
  };
  // A label's labeled control: the element its `for` names, else its first
  // labelable descendant.
  const labelControl = handle => {
    const target = N.getAttribute(handle, 'for');
    if (target !== null) {
      const found = target === '' ? null : elementByIdInTree(handle, target);
      return found !== null && labelable(wrap(found)) ? wrap(found) : null;
    }
    for (const candidate of N.queryAll(handle, LABELABLE.join(','))) {
      if (labelable(wrap(candidate))) return wrap(candidate);
    }
    return null;
  };
  // The labels of a labelable element (a snapshot NodeList).
  const labelsOf = node => {
    if (!labelable(node)) return null;
    const handles = N.queryAll(rootHandle(handleOf(node)), 'label').filter(label => labelControl(label) === node);
    return makeCollection(() => handles);
  };
  // Members shared by form-associated elements.
  const formAssociated = names => ({
    get form() {
      const handle = htmlHandle(this, names);
      if (names === OPTION_TAGS) { const select = N.optionSelect(handle); return select === null ? null : wrap(N.formOwner(select)); }
      if (names === LEGEND_TAGS) { const parent = N.parent(handle); return parent !== null && isHTML(wrap(parent), 'fieldset') ? wrap(N.formOwner(parent)) : null; }
      return wrap(N.formOwner(handle));
    },
  });
  const customValidity = K.table('customValidity');
  const barredTypes = ['hidden', 'reset', 'button'];
  const validation = names => ({
    get willValidate() {
      const handle = htmlHandle(this, names), kind = kindOf(this);
      if (actuallyDisabled(handle, kind) || N.hasAttribute(handle, 'readonly')) return false;
      if (kind.local === 'input') return !barredTypes.includes(N.inputType(handle));
      return kind.local !== 'fieldset' && kind.local !== 'output' && !(kind.local === 'button' && buttonType(handle) !== 'submit');
    },
    get validationMessage() { htmlHandle(this, names); return customValidity.get(this) ?? ''; },
    checkValidity() { htmlHandle(this, names); return true; },
    reportValidity() { htmlHandle(this, names); return true; },
    setCustomValidity(error) {
      htmlHandle(this, names);
      if (!arguments.length) throw new TypeError('setCustomValidity requires a message');
      customValidity.set(this, String(error));
    },
  });
  const labelsMember = names => ({get labels() { htmlHandle(this, names); return labelsOf(this); }});
  const combine = (...objects) => {
    const result = {};
    for (const object of objects) Object.defineProperties(result, Object.getOwnPropertyDescriptors(object));
    return result;
  };
  const fireInputAndChange = node => {
    dispatchEventInternal(node, new Event('input', {bubbles: true, composed: true}), true);
    dispatchEventInternal(node, new Event('change', {bubbles: true}), true);
  };

  // The selection of text controls, in UTF-16 offsets clamped to the value.
  const selectionApplies = node => isHTML(node, 'textarea') || ['text', 'search', 'url', 'tel', 'password'].includes(N.inputType(handleOf(node)));
  const DIRECTIONS = ['none', 'forward', 'backward'];
  const selectionOf = (node) => {
    const handle = handleOf(node), length = N.controlValue(handle).length;
    const [start, end, direction] = N.selection(handle);
    return [Math.min(start, length), Math.min(end, length), direction, length];
  };
  const setSelection = (node, start, end, direction) => {
    const handle = handleOf(node), length = N.controlValue(handle).length;
    start = Math.min(start, length); end = Math.min(end, length);
    if (start > end) start = end;
    N.setSelection(handle, start, end, Math.max(0, DIRECTIONS.indexOf(direction)));
  };
  const selectionTarget = (node, names) => {
    htmlHandle(node, names);
    if (!selectionApplies(node)) throw new DOMException('The input element does not support selection', 'InvalidStateError');
  };
  const selectionMembers = names => ({
    get selectionStart() { htmlHandle(this, names); return selectionApplies(this) ? selectionOf(this)[0] : null; },
    set selectionStart(value) {
      selectionTarget(this, names);
      const [, end, direction] = selectionOf(this), start = Number(value) >>> 0;
      setSelection(this, start, Math.max(start, end), DIRECTIONS[direction]);
    },
    get selectionEnd() { htmlHandle(this, names); return selectionApplies(this) ? selectionOf(this)[1] : null; },
    set selectionEnd(value) {
      selectionTarget(this, names);
      const [start, , direction] = selectionOf(this);
      setSelection(this, start, Number(value) >>> 0, DIRECTIONS[direction]);
    },
    get selectionDirection() { htmlHandle(this, names); return selectionApplies(this) ? DIRECTIONS[selectionOf(this)[2]] : null; },
    set selectionDirection(value) {
      selectionTarget(this, names);
      const [start, end] = selectionOf(this);
      setSelection(this, start, end, String(value));
    },
    setSelectionRange(start, end, direction = undefined) {
      selectionTarget(this, names);
      setSelection(this, Number(start) >>> 0, Number(end) >>> 0, direction === undefined ? 'none' : String(direction));
    },
    select() {
      htmlHandle(this, names);
      if (!selectionApplies(this)) return;
      setSelection(this, 0, N.controlValue(handleOf(this)).length, 'none');
    },
    setRangeText(replacement, start = undefined, end = undefined, mode = 'preserve') {
      selectionTarget(this, names);
      const handle = handleOf(this), value = N.controlValue(handle);
      let [selectionStart, selectionEnd] = selectionOf(this);
      replacement = String(replacement);
      if (start === undefined) { start = selectionStart; end = selectionEnd; }
      start = Number(start) >>> 0; end = Number(end) >>> 0;
      if (start > end) throw new DOMException('start is after end', 'IndexSizeError');
      start = Math.min(start, value.length); end = Math.min(end, value.length);
      N.setControlValue(handle, value.slice(0, start) + replacement + value.slice(end));
      const newEnd = start + replacement.length;
      mode = String(mode);
      if (mode === 'select') { selectionStart = start; selectionEnd = newEnd; }
      else if (mode === 'start') selectionStart = selectionEnd = start;
      else if (mode === 'end') selectionStart = selectionEnd = newEnd;
      else {
        const delta = replacement.length - (end - start);
        if (selectionStart > end) selectionStart += delta; else if (selectionStart > start) selectionStart = start;
        if (selectionEnd > end) selectionEnd += delta; else if (selectionEnd > start) selectionEnd = newEnd;
      }
      setSelection(this, selectionStart, selectionEnd, 'none');
    },
  });
  // Sets the value of an input (value mode) or textarea: a changed value
  // moves the selection to its end.
  const setControlValue = (handle, value) => {
    const old = N.controlValue(handle), next = N.setControlValue(handle, value);
    if (next !== old) N.setSelection(handle, next.length, next.length, 0);
  };

  // <input>.
  const VALUE_MODE = ['text', 'search', 'tel', 'url', 'email', 'password', 'date', 'month', 'week', 'time',
    'datetime-local', 'number', 'range', 'color'];
  const indeterminates = K.table('indeterminate');
  const DAY = 86400000;
  // valueAsNumber for date and time types (milliseconds, months for month).
  const dateNumber = (type, value) => {
    if (value === '') return NaN;
    if (type === 'number' || type === 'range') return Number(value);
    if (type === 'date') { const [y, m, d] = value.split('-').map(Number); return Date.UTC(y, m - 1, d); }
    if (type === 'month') { const [y, m] = value.split('-').map(Number); return (y - 1970) * 12 + m - 1; }
    if (type === 'time') { const [h, m, s = '0'] = value.split(':'); return (Number(h) * 60 + Number(m)) * 60000 + Math.round(Number(s) * 1000); }
    if (type === 'datetime-local') { const [date, time] = value.split('T'); return dateNumber('date', date) + dateNumber('time', time); }
    if (type === 'week') {
      const [y, w] = value.split('-W').map(Number);
      // Week 1 contains the year's first Thursday; weeks start on Monday.
      const jan4 = Date.UTC(y, 0, 4), monday = jan4 - ((new Date(jan4).getUTCDay() + 6) % 7) * DAY;
      return monday + (w - 1) * 7 * DAY;
    }
    return NaN;
  };
  const pad = (number, width = 2) => String(number).padStart(width, '0');
  const timeString = ms => {
    const minutes = Math.floor(ms / 60000), seconds = (ms % 60000) / 1000;
    const base = `${pad(Math.floor(minutes / 60) % 24)}:${pad(minutes % 60)}`;
    if (seconds === 0) return base;
    return `${base}:${seconds % 1 === 0 ? pad(seconds) : pad(Math.floor(seconds)) + (seconds % 1).toFixed(3).slice(1)}`;
  };
  const dateString = ms => { const date = new Date(ms); return `${pad(date.getUTCFullYear(), 4)}-${pad(date.getUTCMonth() + 1)}-${pad(date.getUTCDate())}`; };
  const numberToValue = (type, number) => {
    if (type === 'number' || type === 'range') return String(number);
    if (type === 'date') return dateString(number);
    if (type === 'month') { const y = 1970 + Math.floor(number / 12); return `${pad(y, 4)}-${pad(((number % 12) + 12) % 12 + 1)}`; }
    if (type === 'time') return timeString(((number % DAY) + DAY) % DAY);
    if (type === 'datetime-local') return `${dateString(Math.floor(number / DAY) * DAY)}T${timeString(((number % DAY) + DAY) % DAY)}`;
    return null;
  };
  // stepUp/stepDown for number and range inputs.
  const stepBy = (node, count) => {
    const handle = htmlHandle(node, INPUT_TAGS), type = N.inputType(handle);
    if (type !== 'number' && type !== 'range') throw new DOMException('stepUp/stepDown do not apply', 'InvalidStateError');
    const stepAttribute = N.getAttribute(handle, 'step');
    if (stepAttribute !== null && stepAttribute.toLowerCase() === 'any') throw new DOMException('The step is any', 'InvalidStateError');
    const step = parseFloatValue(stepAttribute) > 0 ? parseFloatValue(stepAttribute) : 1;
    const min = parseFloatValue(N.getAttribute(handle, 'min')), max = parseFloatValue(N.getAttribute(handle, 'max'));
    let value = Number(N.controlValue(handle)) || 0;
    value += step * count;
    if (min !== null && value < min) value = min;
    if (max !== null && value > max) value = max;
    setControlValue(handle, String(Math.round(value * 1e12) / 1e12));
  };
  const HTMLInputElement = defineInterface('HTMLInputElement', INPUT_TAGS, {members: combine(formAssociated(INPUT_TAGS), validation(INPUT_TAGS),
    labelsMember(INPUT_TAGS), selectionMembers(INPUT_TAGS), {
      get type() { return N.inputType(htmlHandle(this, INPUT_TAGS)); },
      set type(value) { setAttribute(htmlHandle(this, INPUT_TAGS), 'type', String(value)); },
      get value() {
        const handle = htmlHandle(this, INPUT_TAGS);
        if (N.inputType(handle) === 'file') { const first = chosenFiles.get(this)?.[0]; return first ? `C:\\fakepath\\${first.name}` : ''; }
        return N.controlValue(handle);
      },
      set value(value) {
        const handle = htmlHandle(this, INPUT_TAGS), type = N.inputType(handle);
        value = value === null ? '' : String(value);
        if (VALUE_MODE.includes(type)) setControlValue(handle, value);
        else if (type === 'file') { if (value !== '') throw new DOMException('A file input can only be cleared', 'InvalidStateError'); }
        else setAttribute(handle, 'value', value);
      },
      get checked() { return N.checked(htmlHandle(this, INPUT_TAGS)); },
      set checked(value) { N.setChecked(htmlHandle(this, INPUT_TAGS), !!value); },
      get indeterminate() { htmlHandle(this, INPUT_TAGS); return indeterminates.has(this); },
      set indeterminate(value) { htmlHandle(this, INPUT_TAGS); if (value) indeterminates.set(this, true); else indeterminates.delete(this); },
      get valueAsNumber() {
        const handle = htmlHandle(this, INPUT_TAGS), type = N.inputType(handle);
        return dateNumber(type, N.controlValue(handle));
      },
      set valueAsNumber(number) {
        const handle = htmlHandle(this, INPUT_TAGS), type = N.inputType(handle);
        number = Number(number);
        if (!Number.isFinite(number)) throw new TypeError('valueAsNumber must be finite');
        const value = type === 'week' ? null : numberToValue(type, number);
        if (value === null) throw new DOMException('valueAsNumber does not apply', 'InvalidStateError');
        setControlValue(handle, value);
      },
      get valueAsDate() {
        const handle = htmlHandle(this, INPUT_TAGS), type = N.inputType(handle);
        if (!['date', 'month', 'week', 'time'].includes(type)) return null;
        let number = dateNumber(type, N.controlValue(handle));
        if (type === 'month' && !Number.isNaN(number)) number = Date.UTC(1970 + Math.floor(number / 12), number % 12, 1);
        return Number.isNaN(number) ? null : new Date(number);
      },
      set valueAsDate(date) {
        const handle = htmlHandle(this, INPUT_TAGS), type = N.inputType(handle);
        if (!['date', 'month', 'time'].includes(type)) throw new DOMException('valueAsDate does not apply', 'InvalidStateError');
        if (date === null) { setControlValue(handle, ''); return; }
        if (!(date instanceof Date)) throw new TypeError('valueAsDate must be a Date or null');
        const time = date.getTime();
        if (Number.isNaN(time)) { setControlValue(handle, ''); return; }
        const value = type === 'month' ? `${pad(date.getUTCFullYear(), 4)}-${pad(date.getUTCMonth() + 1)}` : numberToValue(type, time);
        setControlValue(handle, value);
      },
      stepUp(count = 1) { stepBy(this, Number(count) | 0); },
      stepDown(count = 1) { stepBy(this, -(Number(count) | 0)); },
      get files() {
        if (N.inputType(htmlHandle(this, INPUT_TAGS)) !== 'file') return null;
        return fileListOf(this);
      },
      set files(list) {
        if (N.inputType(htmlHandle(this, INPUT_TAGS)) !== 'file' || list === null || list === undefined) return;
        if (!(list instanceof FileList)) throw new TypeError("Failed to set 'files': not a FileList");
        setChosenFiles(this, [...list]);
      },
      get list() { const handle = htmlHandle(this, INPUT_TAGS), target = N.getAttribute(handle, 'list'); const found = target ? elementByIdInTree(handle, target) : null; return found !== null && isHTML(wrap(found), 'datalist') ? wrap(found) : null; },
    }), reflect: {defaultValue: ['string', 'value'], defaultChecked: ['boolean', 'checked'], name: ['string'],
    placeholder: ['string'], disabled: ['boolean'], readOnly: ['boolean', 'readonly'], required: ['boolean'],
    multiple: ['boolean'], min: ['string'], max: ['string'], step: ['string'], pattern: ['string'], accept: ['string'],
    alt: ['string'], autocomplete: ['string'], dirName: ['string', 'dirname'], src: ['url'], size: ['unsigned', 'size', 20, true],
    maxLength: ['long', 'maxlength', -1, true], minLength: ['long', 'minlength', -1, true], formAction: ['url', 'formaction'],
    formMethod: ['enumerated', 'formmethod', ['get', 'post', 'dialog'], '', 'get'], formNoValidate: ['boolean', 'formnovalidate'],
    formTarget: ['string', 'formtarget'], formEnctype: ['enumerated', 'formenctype',
      ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'], '', 'application/x-www-form-urlencoded'],
    width: ['unsigned', 'width', 0], height: ['unsigned', 'height', 0], useMap: ['string', 'usemap'], align: ['string']}});

  // <textarea>.
  defineInterface('HTMLTextAreaElement', TEXTAREA_TAGS, {members: combine(formAssociated(TEXTAREA_TAGS), validation(TEXTAREA_TAGS),
    labelsMember(TEXTAREA_TAGS), selectionMembers(TEXTAREA_TAGS), {
      get type() { htmlHandle(this, TEXTAREA_TAGS); return 'textarea'; },
      get value() { return N.controlValue(htmlHandle(this, TEXTAREA_TAGS)); },
      set value(value) { setControlValue(htmlHandle(this, TEXTAREA_TAGS), value === null ? '' : String(value)); },
      get defaultValue() { return N.text(htmlHandle(this, TEXTAREA_TAGS)); },
      set defaultValue(value) { mutated(N.setText(htmlHandle(this, TEXTAREA_TAGS), String(value))); },
      get textLength() { return N.controlValue(htmlHandle(this, TEXTAREA_TAGS)).length; },
    }), reflect: {name: ['string'], placeholder: ['string'], disabled: ['boolean'], readOnly: ['boolean', 'readonly'],
    required: ['boolean'], rows: ['unsigned', 'rows', 2, true], cols: ['unsigned', 'cols', 20, true], wrap: ['string'],
    autocomplete: ['string'], dirName: ['string', 'dirname'], maxLength: ['long', 'maxlength', -1, true],
    minLength: ['long', 'minlength', -1, true]}});

  // <select>, <option>, <optgroup> and the options collection.
  const optionsSelects = K.table('optionsSelects'), selectLists = K.table('selectLists');
  const selectOf = collection => {
    const select = optionsSelects.get(collection);
    if (select === undefined) throw new TypeError('Illegal invocation');
    return select;
  };
  // HTMLSelectElement.add and HTMLOptionsCollection.add.
  const addOption = (select, element, before) => {
    const handle = handleOf(select);
    if (!isHTML(element, 'option', 'optgroup')) throw new TypeError('add() expects an option or optgroup');
    if (element.contains(select)) throw new DOMException('An ancestor cannot be added', 'HierarchyRequestError');
    let reference = null;
    if (typeof before === 'number' || (before !== null && before !== undefined && handleOf(before) === undefined)) {
      reference = N.options(handle)[Number(before) | 0] ?? null;
    } else if (before !== null && before !== undefined) {
      if (!select.contains(before)) throw new DOMException('The reference is not in the select', 'NotFoundError');
      reference = handleOf(before);
    }
    if (reference === handleOf(element)) return;
    mutated(N.insert(reference === null ? handle : N.parent(reference), handleOf(element), reference));
  };
  const removeOption = (select, index) => {
    const option = N.options(handleOf(select))[index];
    if (option !== undefined) mutated(N.remove(N.parent(option), option));
  };
  const setOptionsLength = (select, length) => {
    const handle = handleOf(select), options = N.options(handle);
    if (length > 100000) return;
    if (length > options.length) {
      const owner = documentHandle(handle);
      for (let index = options.length; index < length; index++) mutated(N.insert(handle, N.createElement(owner, 'option'), null));
    } else {
      for (const option of options.slice(length)) mutated(N.remove(N.parent(option), option));
    }
  };
  class HTMLOptionsCollection extends HTMLCollection {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return N.options(handleOf(selectOf(this))).length; }
    set length(value) { setOptionsLength(selectOf(this), Number(value) >>> 0); }
    get selectedIndex() { return N.selectedIndex(handleOf(selectOf(this))); }
    set selectedIndex(value) { N.setSelectedIndex(handleOf(selectOf(this)), Number(value) | 0); }
    add(element, before = null) { addOption(selectOf(this), element, before); }
    remove(index) { removeOption(selectOf(this), Number(index) | 0); }
  }
  exposeMembers(HTMLOptionsCollection);
  Object.defineProperty(HTMLOptionsCollection.prototype, Symbol.toStringTag, {value: 'HTMLOptionsCollection', configurable: true});
  const optionNames = handles => namedPairs(handles);
  const selectList = (select, key, make) => {
    let lists = selectLists.get(select);
    if (lists === undefined) selectLists.set(select, lists = {});
    return lists[key] ??= make(handleOf(select));
  };
  const optionsFor = select => selectList(select, 'options', handle => {
    const read = liveRead(handle, () => N.options(handle));
    const collection = makeCollection(read, liveRead(handle, () => optionNames(read())), HTMLOptionsCollection.prototype);
    optionsSelects.set(collection, select);
    return collection;
  });
  const selectType = handle => N.hasAttribute(handle, 'multiple') ? 'select-multiple' : 'select-one';
  defineInterface('HTMLSelectElement', SELECT_TAGS, {members: combine(formAssociated(SELECT_TAGS), validation(SELECT_TAGS), labelsMember(SELECT_TAGS), {
    get type() { return selectType(htmlHandle(this, SELECT_TAGS)); },
    get options() { htmlHandle(this, SELECT_TAGS); return optionsFor(this); },
    get selectedOptions() {
      htmlHandle(this, SELECT_TAGS);
      return selectList(this, 'selected', handle => {
        const read = liveRead(handle, () => N.options(handle).filter(option => N.selected(option)));
        return makeCollection(read, liveRead(handle, () => optionNames(read())));
      });
    },
    get length() { return N.options(htmlHandle(this, SELECT_TAGS)).length; },
    set length(value) { htmlHandle(this, SELECT_TAGS); setOptionsLength(this, Number(value) >>> 0); },
    get selectedIndex() { return N.selectedIndex(htmlHandle(this, SELECT_TAGS)); },
    set selectedIndex(value) { N.setSelectedIndex(htmlHandle(this, SELECT_TAGS), Number(value) | 0); },
    get value() { return N.controlValue(htmlHandle(this, SELECT_TAGS)); },
    set value(value) { N.setControlValue(htmlHandle(this, SELECT_TAGS), value === null ? '' : String(value)); },
    item(index) { return wrap(N.options(htmlHandle(this, SELECT_TAGS))[Number(index) >>> 0] ?? null); },
    namedItem(name) { htmlHandle(this, SELECT_TAGS); return optionsFor(this).namedItem(name); },
    add(element, before = null) { htmlHandle(this, SELECT_TAGS); addOption(this, element, before); },
    // remove() without arguments is ChildNode.remove(); with an index it
    // removes that option.
    remove(index = undefined) {
      const handle = htmlHandle(this, SELECT_TAGS);
      if (!arguments.length) { const parent = N.parent(handle); if (parent !== null) mutated(N.remove(parent, handle)); return; }
      removeOption(this, Number(index) | 0);
    },
  }), reflect: {name: ['string'], disabled: ['boolean'], multiple: ['boolean'], required: ['boolean'],
    size: ['unsigned', 'size', 0], autocomplete: ['string']}});
  // The option's text: its descendant text, ASCII whitespace stripped and collapsed.
  const optionText = handle => N.text(handle).replace(/[\t\n\f\r ]+/g, ' ').replace(/^ | $/g, '');
  const HTMLOptionElement = defineInterface('HTMLOptionElement', OPTION_TAGS, {members: combine(formAssociated(OPTION_TAGS), {
    get selected() { return N.selected(htmlHandle(this, OPTION_TAGS)); },
    set selected(value) { N.setSelected(htmlHandle(this, OPTION_TAGS), !!value); },
    get value() { return N.controlValue(htmlHandle(this, OPTION_TAGS)); },
    set value(value) { setAttribute(htmlHandle(this, OPTION_TAGS), 'value', String(value)); },
    get text() { return optionText(htmlHandle(this, OPTION_TAGS)); },
    set text(value) { mutated(N.setText(htmlHandle(this, OPTION_TAGS), String(value))); },
    get label() { const handle = htmlHandle(this, OPTION_TAGS); return N.getAttribute(handle, 'label') ?? optionText(handle); },
    set label(value) { setAttribute(htmlHandle(this, OPTION_TAGS), 'label', String(value)); },
    get index() {
      const handle = htmlHandle(this, OPTION_TAGS), select = N.optionSelect(handle);
      return select === null ? 0 : N.options(select).indexOf(handle);
    },
  }), reflect: {defaultSelected: ['boolean', 'selected'], disabled: ['boolean']}});
  // The legacy factory `new Option(text, value, defaultSelected, selected)`.
  const Option = function Option(text = '', value = undefined, defaultSelected = false, selected = false) {
    if (new.target === undefined) throw new TypeError("Constructor Option requires 'new'");
    const owner = handleOf(document), option = N.createElement(owner, 'option');
    text = String(text);
    if (text !== '') mutated(N.insert(option, N.createText(owner, text), null));
    if (value !== undefined) setAttribute(option, 'value', String(value));
    if (defaultSelected) setAttribute(option, 'selected', '');
    // Selectedness is `selected`, even against `defaultSelected`.
    if (!!selected !== !!defaultSelected) N.setSelected(option, !!selected);
    return wrap(option);
  };
  Option.prototype = HTMLOptionElement.prototype;
  Object.defineProperty(globalThis, 'Option', {value: Option, writable: true, configurable: true});
  defineInterface('HTMLOptGroupElement', OPTGROUP_TAGS, {reflect: {disabled: ['boolean'], label: ['string']}});
  defineInterface('HTMLDataListElement', DATALIST_TAGS, {members: {
    get options() {
      const handle = htmlHandle(this, DATALIST_TAGS);
      return selectList(this, 'options', () => makeCollection(liveRead(handle, () => N.queryAll(handle, 'option'))));
    },
  }});

  // <button>.
  const buttonType = handle => {
    const value = (N.getAttribute(handle, 'type') ?? '').toLowerCase();
    return value === 'reset' || value === 'button' ? value : 'submit';
  };
  defineInterface('HTMLButtonElement', BUTTON_TAGS, {members: combine(formAssociated(BUTTON_TAGS), validation(BUTTON_TAGS), labelsMember(BUTTON_TAGS), {
    get type() { return buttonType(htmlHandle(this, BUTTON_TAGS)); },
    set type(value) { setAttribute(htmlHandle(this, BUTTON_TAGS), 'type', String(value)); },
  }), reflect: {name: ['string'], value: ['string'], disabled: ['boolean'], formAction: ['url', 'formaction'],
    formMethod: ['enumerated', 'formmethod', ['get', 'post', 'dialog'], '', 'get'], formNoValidate: ['boolean', 'formnovalidate'],
    formTarget: ['string', 'formtarget'], formEnctype: ['enumerated', 'formenctype',
      ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'], '', 'application/x-www-form-urlencoded']}});

  // <label>, <fieldset>, <legend>, <output>, <progress>, <meter>.
  defineInterface('HTMLLabelElement', LABEL_TAGS, {members: {
    get control() { return labelControl(htmlHandle(this, LABEL_TAGS)); },
    get form() { const control = labelControl(htmlHandle(this, LABEL_TAGS)); return control === null ? null : wrap(N.formOwner(handleOf(control))); },
  }, reflect: {htmlFor: ['string', 'for']}});
  const listedDescendants = handle => N.queryAll(handle, 'button,fieldset,input,object,output,select,textarea');
  defineInterface('HTMLFieldSetElement', FIELDSET_TAGS, {members: combine(formAssociated(FIELDSET_TAGS), validation(FIELDSET_TAGS), {
    get type() { htmlHandle(this, FIELDSET_TAGS); return 'fieldset'; },
    get elements() {
      const handle = htmlHandle(this, FIELDSET_TAGS);
      return selectList(this, 'elements', () => {
        const read = liveRead(handle, () => listedDescendants(handle));
        return makeCollection(read, liveRead(handle, () => namedPairs(read())));
      });
    },
  }), reflect: {disabled: ['boolean'], name: ['string']}});
  defineInterface('HTMLLegendElement', LEGEND_TAGS, {members: formAssociated(LEGEND_TAGS), reflect: {align: ['string']}});
  const outputDefaults = K.table('outputDefaults');
  defineInterface('HTMLOutputElement', OUTPUT_TAGS, {members: combine(formAssociated(OUTPUT_TAGS), validation(OUTPUT_TAGS), labelsMember(OUTPUT_TAGS), {
    get type() { htmlHandle(this, OUTPUT_TAGS); return 'output'; },
    get value() { return N.text(htmlHandle(this, OUTPUT_TAGS)); },
    set value(value) {
      const handle = htmlHandle(this, OUTPUT_TAGS);
      if (!outputDefaults.has(this)) outputDefaults.set(this, N.text(handle));
      mutated(N.setText(handle, String(value)));
    },
    get defaultValue() { const handle = htmlHandle(this, OUTPUT_TAGS); return outputDefaults.get(this) ?? N.text(handle); },
    set defaultValue(value) {
      const handle = htmlHandle(this, OUTPUT_TAGS);
      if (outputDefaults.has(this)) outputDefaults.set(this, String(value));
      else mutated(N.setText(handle, String(value)));
    },
  }), reflect: {name: ['string'], htmlFor: ['string', 'for']}});
  // Progress and meter values follow the HTML clamping rules.
  const progressMax = handle => { const max = parseFloatValue(N.getAttribute(handle, 'max')); return max !== null && max > 0 ? max : 1; };
  defineInterface('HTMLProgressElement', PROGRESS_TAGS, {members: combine(labelsMember(PROGRESS_TAGS), {
    get value() {
      const handle = htmlHandle(this, PROGRESS_TAGS), value = parseFloatValue(N.getAttribute(handle, 'value'));
      return value === null || value < 0 ? 0 : Math.min(value, progressMax(handle));
    },
    set value(value) { reflectors.double('value', 0).set(htmlHandle(this, PROGRESS_TAGS), value); },
    get max() { return progressMax(htmlHandle(this, PROGRESS_TAGS)); },
    set max(value) { value = Number(value); if (value > 0) reflectors.double('max', 1).set(htmlHandle(this, PROGRESS_TAGS), value); },
    get position() {
      const handle = htmlHandle(this, PROGRESS_TAGS);
      if (!N.hasAttribute(handle, 'value')) return -1;
      return this.value / progressMax(handle);
    },
  })});
  const meterValues = handle => {
    const read = (name, fallback) => parseFloatValue(N.getAttribute(handle, name)) ?? fallback;
    const min = read('min', 0), max = Math.max(min, read('max', 1));
    const value = Math.min(Math.max(read('value', 0), min), max);
    const low = Math.min(Math.max(read('low', min), min), max);
    const high = Math.min(Math.max(read('high', max), low), max);
    const optimum = Math.min(Math.max(read('optimum', (min + max) / 2), min), max);
    return {min, max, value, low, high, optimum};
  };
  const meterMembers = {};
  for (const name of ['value', 'min', 'max', 'low', 'high', 'optimum']) {
    Object.defineProperty(meterMembers, name, {
      get() { return meterValues(htmlHandle(this, METER_TAGS))[name]; },
      set(value) { reflectors.double(name, 0).set(htmlHandle(this, METER_TAGS), value); },
      enumerable: true, configurable: true,
    });
  }
  defineInterface('HTMLMeterElement', METER_TAGS, {members: combine(labelsMember(METER_TAGS), meterMembers)});

  // SubmitEvent and FormData.
  class SubmitEvent extends Event {
    #submitter;
    constructor(type, eventInitDict = {}) {
      if (!arguments.length) throw new TypeError('SubmitEvent requires a type');
      super(type, eventInitDict);
      const submitter = eventInitDict?.submitter ?? null;
      if (submitter !== null && !isHTML(submitter)) throw new TypeError('submitter must be an HTMLElement');
      this.#submitter = submitter;
    }
    get submitter() { return this.#submitter; }
  }
  // The files chosen in file inputs (input -> File[]), and their FileList
  // objects, which stay the same until the choice changes.
  const chosenFiles = new WeakMap(), fileListCache = new WeakMap();
  const fileListOf = node => {
    let list = fileListCache.get(node);
    if (list === undefined) fileListCache.set(node, list = makeFileList(chosenFiles.get(node) ?? []));
    return list;
  };
  // Sets a file input's files; its native value holds what the control
  // shows (the file name, or a count).
  const setChosenFiles = (node, files) => {
    chosenFiles.set(node, files);
    fileListCache.delete(node);
    N.setControlValue(handleOf(node), files.length === 1 ? files[0].name : files.length ? `${files.length} files` : '');
  };
  // The file input waiting for the browser's file picker.
  let pickingFiles = null;
  // The browser's answer: the files the user chose (input and change), or
  // a canceled picker (cancel).
  chooseFiles = () => {
    const node = pickingFiles;
    pickingFiles = null;
    const chosen = call('takeChosenFiles', 0);
    if (node === null || !N.isConnected(handleOf(node))) return;
    if (chosen === null) { dispatchEventInternal(node, new Event('cancel', {bubbles: true}), true); return; }
    const files = chosen.map(file => {
      const binary = atob(file.data), bytes = new Uint8Array(binary.length);
      for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
      return new File([bytes], file.name, {type: file.mime, lastModified: file.last_modified_ms});
    });
    setChosenFiles(node, files);
    fireInputAndChange(node);
  };
  // The entry list of a form; a file input adds its files (an empty
  // nameless one when none is chosen).
  const entryList = (form, submitter) => {
    const entries = [];
    for (const handle of N.formListedElements(handleOf(form))) {
      const node = wrap(handle), kind = kindOf(node);
      if (N.closest(handle, 'datalist') !== null || actuallyDisabled(handle, kind)) continue;
      if (kind.local === 'object' || kind.local === 'fieldset' || kind.local === 'output') continue;
      const type = kind.local === 'input' ? N.inputType(handle) : kind.local === 'button' ? buttonType(handle) : null;
      const isButton = kind.local === 'button' || ['submit', 'reset', 'button', 'image'].includes(type);
      if (isButton && node !== submitter) continue;
      if ((type === 'checkbox' || type === 'radio') && !N.checked(handle)) continue;
      if (type === 'image') {
        const prefix = N.getAttribute(handle, 'name') ?? '';
        entries.push([prefix ? `${prefix}.x` : 'x', '0'], [prefix ? `${prefix}.y` : 'y', '0']);
        continue;
      }
      const name = N.getAttribute(handle, 'name');
      if (name === null || name === '') continue;
      if (type === 'file') {
        const files = chosenFiles.get(node) ?? [];
        if (!files.length) entries.push([name, new File([], '', {type: 'application/octet-stream'})]);
        for (const chosen of files) entries.push([name, chosen]);
        continue;
      }
      if (kind.local === 'select') {
        for (const option of N.options(handle)) if (N.selected(option) && !actuallyDisabled(option, kindOf(wrap(option)))) entries.push([name, N.controlValue(option)]);
      } else if (kind.local === 'button' || isButton) {
        entries.push([name, N.getAttribute(handle, 'value') ?? '']);
      } else {
        const value = N.controlValue(handle);
        entries.push([name, kind.local === 'textarea' ? value.replace(/\r?\n/g, '\r\n') : value]);
      }
      if (N.hasAttribute(handle, 'dirname') && (kind.local === 'textarea' || ['text', 'search'].includes(type))) {
        const dirname = N.getAttribute(handle, 'dirname');
        if (dirname) entries.push([dirname, 'ltr']);
      }
    }
    return entries;
  };
  const formDataEntries = K.table('formData');
  const formDataState = object => {
    const entries = formDataEntries.get(object);
    if (entries === undefined) throw new TypeError('Illegal invocation');
    return entries;
  };
  // An entry value: a string, or a File (a Blob is wrapped in one, named
  // `filename`, its own name or "blob").
  const formBlobs = K.table('blobs');
  const entryValue = (value, filename, count) => {
    if (!formBlobs.has(value)) {
      if (count > 2) throw new TypeError('A filename can only be given with a Blob value');
      return usv(value);
    }
    if (value instanceof File && filename === undefined) return value;
    return new File([value], filename === undefined ? (value instanceof File ? value.name : 'blob') : usv(filename),
      {type: value.type, lastModified: value instanceof File ? value.lastModified : undefined});
  };
  class FormData {
    constructor(form = undefined, submitter = null) {
      let entries = [];
      if (form !== undefined) {
        if (!isHTML(form, 'form')) throw new TypeError('FormData expects a form element');
        if (submitter !== null && submitter !== undefined && (!isHTML(submitter, 'button', 'input') || submitter.form !== form))
          throw new DOMException('The submitter is not a submit button of the form', 'NotFoundError');
        entries = entryList(form, submitter ?? null);
      }
      formDataEntries.set(this, entries);
    }
    append(name, value, filename = undefined) { formDataState(this).push([usv(name), entryValue(value, filename, arguments.length)]); }
    delete(name) { name = usv(name); const entries = formDataState(this); formDataEntries.set(this, entries.filter(entry => entry[0] !== name)); }
    get(name) { name = usv(name); return formDataState(this).find(entry => entry[0] === name)?.[1] ?? null; }
    getAll(name) { name = usv(name); return formDataState(this).filter(entry => entry[0] === name).map(entry => entry[1]); }
    has(name) { name = usv(name); return formDataState(this).some(entry => entry[0] === name); }
    set(name, value, filename = undefined) {
      name = usv(name); value = entryValue(value, filename, arguments.length);
      const entries = formDataState(this), index = entries.findIndex(entry => entry[0] === name);
      if (index < 0) { entries.push([name, value]); return; }
      entries[index] = [name, value];
      formDataEntries.set(this, entries.filter((entry, position) => position <= index || entry[0] !== name));
    }
    *entries() { const object = this; formDataState(object); for (let index = 0; index < formDataState(object).length; index++) yield [...formDataState(object)[index]]; }
    *keys() { for (const [name] of this.entries()) yield name; }
    *values() { for (const [, value] of this.entries()) yield value; }
    forEach(callback, thisArg = undefined) {
      if (typeof callback !== 'function') throw new TypeError('forEach requires a callback');
      for (const [name, value] of this.entries()) Reflect.apply(callback, thisArg, [value, name, this]);
    }
  }
  Object.defineProperty(FormData.prototype, Symbol.iterator, {value: FormData.prototype.entries, writable: true, configurable: true});
  for (const constructor of [SubmitEvent, FormData]) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }

  // Form submission: the submit event (unless from submit()), then a GET
  // navigation of the realm's document; other methods are reported.
  const submitting = new WeakSet();
  const submitForm = (form, submitter, fromMethod) => {
    const handle = handleOf(form);
    if (!N.isConnected(handle)) return;
    if (!fromMethod) {
      if (submitting.has(form)) return;
      submitting.add(form);
      let proceed;
      try {
        proceed = dispatchEventInternal(form, new SubmitEvent('submit', {bubbles: true, cancelable: true,
          submitter: submitter === form ? null : submitter}), true);
      } finally { submitting.delete(form); }
      if (!proceed || !N.isConnected(handle)) return;
    }
    const source = submitter !== null && submitter !== form ? handleOf(submitter) : null;
    const attribute = name => (source !== null && N.hasAttribute(source, `form${name}`)) ? N.getAttribute(source, `form${name}`) : N.getAttribute(handle, name);
    const method = (attribute('method') ?? 'get').toLowerCase();
    if (method === 'dialog') {
      const dialog = N.closest(handle, 'dialog');
      if (dialog !== null) closeDialog(wrap(dialog), source === null ? undefined : N.getAttribute(source, 'value') ?? '');
      return;
    }
    const record = documentRealm(handle);
    if (record === null) return;
    const action = attribute('action');
    const parsed = N.urlParse(action === null || action === '' ? N.documentUrl() : action, nodeBaseURL(handle));
    if (parsed === null) return;
    if (method === 'post') {
      if (record.parent !== null) {
        consoleEmit('warn', `Aero: POST form submission in a frame to ${parsed[HREF]} is not supported yet`);
        return;
      }
      // HTML §4.10.21.3 "submit as entity body": the entry list encoded by
      // the form's enctype; files go whole into multipart bodies and by
      // name into the others.
      const entries = entryList(form, submitter === form ? null : submitter);
      const enctype = (attribute('enctype') ?? '').toLowerCase();
      let type, bytes;
      if (enctype === 'multipart/form-data') {
        const encoded = multipart(entries);
        bytes = encoded.body.bytes;
        type = encoded.type;
      } else {
        const named = entries.map(([name, value]) => [name, typeof value === 'string' ? value : value.name]);
        const body = enctype === 'text/plain' ? named.map(([name, value]) => `${name}=${value}\r\n`).join('') : new URLSearchParams(named).toString();
        type = enctype === 'text/plain' ? 'text/plain' : 'application/x-www-form-urlencoded';
        bytes = new TextEncoder().encode(body);
      }
      // The bytes as code units 0..=255 for the host.
      let latin1 = '';
      for (let index = 0; index < bytes.length; index += 8192) latin1 += String.fromCharCode(...bytes.subarray(index, index + 8192));
      call('requestNavigation', 0, parsed[HREF], 'POST', JSON.stringify([['content-type', type]]), latin1);
      return;
    }
    if (method !== 'get') return;
    const query = new URLSearchParams(entryList(form, submitter === form ? null : submitter)
      .map(([name, value]) => [name, typeof value === 'string' ? value : value.name])).toString();
    const url = N.urlSet(parsed[HREF], 'search', query);
    record.navigate(url === null ? parsed[HREF] : url[HREF], false);
  };
  const resetForm = form => {
    if (!fireEvent(form, 'reset', {bubbles: true, cancelable: true})) return;
    N.resetForm(handleOf(form));
    for (const handle of N.formElements(handleOf(form))) {
      if (chosenFiles.has(wrap(handle))) setChosenFiles(wrap(handle), []);
    }
    // An output's reset: its default value override is dropped and its
    // text becomes the default value.
    for (const handle of N.formElements(handleOf(form))) {
      const node = wrap(handle);
      if (!outputDefaults.has(node)) continue;
      const value = outputDefaults.get(node);
      outputDefaults.delete(node);
      mutated(N.setText(handle, value));
    }
  };
  defineInterface('HTMLFormElement', FORM_TAGS, {members: {
    get elements() {
      const handle = htmlHandle(this, FORM_TAGS);
      return selectList(this, 'elements', () => {
        const read = liveRead(handle, () => N.formElements(handle));
        return makeCollection(read, liveRead(handle, () => namedPairs(read())), HTMLFormControlsCollection.prototype);
      });
    },
    get length() { return N.formElements(htmlHandle(this, FORM_TAGS)).length; },
    get action() {
      const handle = htmlHandle(this, FORM_TAGS), value = N.getAttribute(handle, 'action');
      if (value === null || value === '') return N.documentUrl();
      return N.urlParse(value, nodeBaseURL(handle))?.[HREF] ?? value;
    },
    set action(value) { setAttribute(htmlHandle(this, FORM_TAGS), 'action', usv(value)); },
    get encoding() { return this.enctype; },
    set encoding(value) { this.enctype = value; },
    submit() { htmlHandle(this, FORM_TAGS); submitForm(this, this, true); },
    requestSubmit(submitter = null) {
      htmlHandle(this, FORM_TAGS);
      if (submitter !== null) {
        const isSubmit = isHTML(submitter, 'button') ? buttonType(handleOf(submitter)) === 'submit'
          : isHTML(submitter, 'input') && ['submit', 'image'].includes(N.inputType(handleOf(submitter)));
        if (!isSubmit) throw new TypeError('The submitter is not a submit button');
        if (N.formOwner(handleOf(submitter)) !== handleOf(this)) throw new DOMException('The submitter is not owned by this form', 'NotFoundError');
      }
      submitForm(this, submitter ?? this, false);
    },
    reset() { htmlHandle(this, FORM_TAGS); resetForm(this); },
    checkValidity() { htmlHandle(this, FORM_TAGS); return true; },
    reportValidity() { htmlHandle(this, FORM_TAGS); return true; },
  }, reflect: {name: ['string'], target: ['string'], rel: ['string'], noValidate: ['boolean', 'novalidate'],
    acceptCharset: ['string', 'accept-charset'], autocomplete: ['enumerated', 'autocomplete', ['on', 'off'], 'on', 'on'],
    method: ['enumerated', 'method', ['get', 'post', 'dialog'], 'get', 'get'],
    enctype: ['enumerated', 'enctype', ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'],
      'application/x-www-form-urlencoded', 'application/x-www-form-urlencoded']}});
  class HTMLFormControlsCollection extends HTMLCollection {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  Object.defineProperty(HTMLFormControlsCollection.prototype, Symbol.toStringTag, {value: 'HTMLFormControlsCollection', configurable: true});

  // Activation behavior of inputs and buttons. Checkboxes and radio buttons
  // toggle before the click's listeners run and revert when it is canceled;
  // otherwise they fire input and change. Submit and reset buttons act on
  // their form owner.
  controlActivation = (node, kind, handle) => {
    if ((kind.local !== 'input' && kind.local !== 'button') || actuallyDisabled(handle, kind)) return null;
    const type = kind.local === 'input' ? N.inputType(handle) : buttonType(handle);
    if (type === 'checkbox') {
      let old = false, oldIndeterminate = false;
      return {
        pre() { old = N.checked(handle); oldIndeterminate = indeterminates.has(node); N.setChecked(handle, !old); indeterminates.delete(node); },
        canceled() { N.setChecked(handle, old); if (oldIndeterminate) indeterminates.set(node, true); },
        run() { if (N.isConnected(handle)) fireInputAndChange(node); },
      };
    }
    if (type === 'radio') {
      let old = false, previous;
      return {
        pre() { old = N.checked(handle); previous = N.radioGroup(handle).find(other => N.checked(other)); N.setChecked(handle, true); },
        canceled() {
          if (previous !== undefined && previous !== handle && N.radioGroup(handle).includes(previous)) N.setChecked(previous, true);
          else N.setChecked(handle, old);
        },
        run() { if (!old && N.isConnected(handle)) fireInputAndChange(node); },
      };
    }
    if (type === 'submit' || type === 'image') {
      return {run() { const form = N.formOwner(handle); if (form !== null) submitForm(wrap(form), node, false); }};
    }
    if (type === 'reset') {
      return {run() { const form = N.formOwner(handle); if (form !== null) resetForm(wrap(form)); }};
    }
    // A file input asks the browser for files (only from the top-level
    // document; one picker at a time).
    if (type === 'file') {
      return {run() {
        if (pickingFiles !== null || documentRealm(handle)?.parent !== null) return;
        pickingFiles = node;
        call('openFilePicker', 0, JSON.stringify({multiple: N.hasAttribute(handle, 'multiple'), accept: N.getAttribute(handle, 'accept') ?? ''}));
      }};
    }
    return null;
  };
  Object.assign(globalThis, {HTMLOptionsCollection, HTMLFormControlsCollection, SubmitEvent, FormData});
