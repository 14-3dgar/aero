  // Trusted user input (the host's `Command::Input`): pointer, wheel and
  // key events at the top-level document, and their default actions: hover
  // and active state, focus on press, click activation, viewport scrolling,
  // text editing in focused text controls, implicit form submission and
  // sequential focus navigation. The renderer hit-tests pointer events and
  // passes the element under the pointer (0: none).
  // References: https://w3c.github.io/uievents/#events-mouseevent-event-order,
  // https://w3c.github.io/pointerevents/#the-primary-pointer,
  // https://html.spec.whatwg.org/#focusing-steps, #sequential-focus-navigation,
  // #implicit-submission, https://w3c.github.io/input-events/.
  const SHIFT = 1, CONTROL = 2, ALT = 4, META = 8;
  const modifierInit = bits => ({shiftKey: (bits & SHIFT) !== 0, ctrlKey: (bits & CONTROL) !== 0,
    altKey: (bits & ALT) !== 0, metaKey: (bits & META) !== 0});
  // `MouseEvent.buttons` bit of a `MouseEvent.button` number.
  const buttonBit = button => button === 1 ? 4 : button === 2 ? 2 : 1 << button;
  // `origin`: the element last pressed, where scrolling keys start when no
  // element has focus.
  const pointerState = {hover: 0, pressed: 0, origin: 0, buttons: 0, x: 0, y: 0, mouseSuppressed: false,
    slider: 0, sliderStart: '', selecting: false, list: 0};
  const topDocument = () => handleOf(document);
  const trusted = (target, event) => dispatchEventInternal(target, event, true);
  const connectedElement = handle => handle !== 0 && N.isConnected(handle) && kindOf(wrap(handle)).type === 1;
  // The element and its shadow-including ancestor elements, innermost first.
  const elementChain = handle => {
    const flat = N.eventPath(handle, true, false), chain = [];
    for (let i = 1; i < flat.length; i += 3) if (flat[i] !== 0 && kindOf(wrap(flat[i])).type === 1) chain.push(flat[i]);
    return chain;
  };
  const mouseInit = (type, x, y, bits, button, detail, related) => {
    const boundary = type.endsWith('enter') || type.endsWith('leave');
    return {bubbles: !boundary, cancelable: !boundary, composed: !boundary, view: globalThis, detail,
      screenX: x, screenY: y, clientX: x, clientY: y, button, buttons: pointerState.buttons,
      relatedTarget: related, ...modifierInit(bits)};
  };
  const firePointer = (type, handle, x, y, bits, button, related = null) => trusted(wrap(handle),
    new PointerEvent(type, {...mouseInit(type, x, y, bits, button, 0, related), pointerId: 1, pointerType: 'mouse',
      isPrimary: true, width: 1, height: 1, pressure: pointerState.buttons === 0 ? 0 : 0.5}));
  const fireMouse = (type, handle, x, y, bits, button, related = null, detail = 0) =>
    trusted(wrap(handle), new MouseEvent(type, mouseInit(type, x, y, bits, button, detail, related)));

  // Moving the pointer from one element to another: out and leave at the old
  // one (leave at each ancestor the new one is not inside), then over and
  // enter at the new one, pointer events before their mouse events.
  const hoverTo = (next, x, y, bits) => {
    const previous = pointerState.hover;
    if (previous === next) return;
    pointerState.hover = next;
    N.setPointerState(topDocument(), next === 0 ? null : next, connectedElement(pointerState.pressed) ? pointerState.pressed : null);
    const old = connectedElement(previous) ? previous : 0;
    const oldChain = old === 0 ? [] : elementChain(old), newChain = next === 0 ? [] : elementChain(next);
    const left = oldChain.filter(handle => !newChain.includes(handle));
    const entered = newChain.filter(handle => !oldChain.includes(handle)).reverse();
    const oldNode = old === 0 ? null : wrap(old), newNode = next === 0 ? null : wrap(next);
    for (const [prefix, fire, button] of [['pointer', firePointer, -1], ['mouse', fireMouse, 0]]) {
      if (old !== 0) {
        fire(prefix + 'out', old, x, y, bits, button, newNode);
        for (const handle of left) if (N.isConnected(handle)) fire(prefix + 'leave', handle, x, y, bits, button, newNode);
      }
      if (next !== 0) {
        fire(prefix + 'over', next, x, y, bits, button, oldNode);
        for (const handle of entered) if (N.isConnected(handle)) fire(prefix + 'enter', handle, x, y, bits, button, oldNode);
      }
    }
  };

  // Text fields typing edits: text-like inputs and textareas that are
  // neither disabled nor read-only.
  const TEXT_TYPES = ['text', 'search', 'url', 'tel', 'email', 'password', 'number'];
  const editable = handle => {
    if (handle === null || !connectedElement(handle)) return false;
    const node = wrap(handle), kind = kindOf(node);
    if (!isHTML(node, 'input', 'textarea') || actuallyDisabled(handle, kind) || N.hasAttribute(handle, 'readonly')) return false;
    return kind.local === 'textarea' || TEXT_TYPES.includes(N.inputType(handle));
  };
  // The value each text field had when the user started editing it; focus
  // leaving the field (or Enter in an input) commits it with `change`.
  const editedFields = new Map();
  const fieldUndo = new Map();
  const fieldRedo = new Map();
  const MAX_FIELD_UNDO = 64;
  const pushFieldUndo = (handle, value, start, end, dir) => {
    let stack = fieldUndo.get(handle);
    if (stack === undefined) { stack = []; fieldUndo.set(handle, stack); }
    const last = stack[stack.length - 1];
    if (last !== undefined && last[0] === value) return;
    if (stack.length >= MAX_FIELD_UNDO) stack.shift();
    stack.push([value, start, end, dir]);
    fieldRedo.delete(handle);
  };
  const contentEditableHost = handle => {
    if (handle === null || !connectedElement(handle)) return null;
    const node = wrap(handle);
    if (isHTML(node, 'input', 'textarea') || !node.isContentEditable) return null;
    let host = node;
    while (host.parentElement !== null && host.parentElement.isContentEditable) host = host.parentElement;
    return host;
  };
  // Minimal DataTransfer for ClipboardEvent.clipboardData on copy/cut/paste.
  const makeClipboardData = initial => {
    const map = new Map();
    if (initial !== null && initial !== undefined) map.set('text/plain', String(initial));
    let written = false;
    return {
      get types() { return Array.from(map.keys()); },
      getData(format) {
        const key = String(format ?? '').toLowerCase();
        if (key === 'text') return map.get('text/plain') ?? '';
        return map.get(key) ?? '';
      },
      setData(format, value) {
        const key = String(format ?? '').toLowerCase() === 'text' ? 'text/plain' : String(format ?? '').toLowerCase();
        map.set(key, String(value ?? ''));
        written = true;
      },
      clearData(format) {
        if (format === undefined) map.clear();
        else map.delete(String(format).toLowerCase() === 'text' ? 'text/plain' : String(format).toLowerCase());
      },
      _written() { return written; },
    };
  };
  const fireClipboard = (node, type, initial) => {
    const data = makeClipboardData(initial);
    const event = new ClipboardEvent(type, {bubbles: true, cancelable: true, composed: true, clipboardData: data});
    const allowed = trusted(node, event);
    return {allowed, data};
  };
  let pasteBlocked = false;
  commitUserEdit = node => {
    const handle = handleOf(node);
    if (!editedFields.has(handle)) return;
    const before = editedFields.get(handle);
    editedFields.delete(handle);
    if (N.isConnected(handle) && N.controlValue(handle) !== before)
      trusted(node, new Event('change', {bubbles: true}));
  };

  // Pointer focus: the nearest focusable inclusive ancestor gets focus (the
  // caret goes to the end of a text field's value); pressing anywhere else
  // unfocuses the focused element.
  const focusForPointer = handle => {
    const target = elementChain(handle).find(candidate => focusable(wrap(candidate)));
    const focused = N.focused(topDocument());
    if (target === undefined) {
      if (focused !== null) blurElement(wrap(focused));
      return;
    }
    if (target === focused) return;
    // Pressing an element focuses it where it is.
    focusElement(wrap(target), false);
    if (N.focused(topDocument()) === target && editable(target)) {
      const length = N.controlValue(target).length;
      N.setSelection(target, length, length, 0);
    }
  };
  // Selecting text with the pointer: a press puts the caret at the text
  // under it (Shift extends the selection), a drag extends it, a double
  // press selects a word and a triple press the block around it. Presses
  // on form controls leave text selection to the control.
  const caretAt = (x, y) => {
    const hit = call('caretFromPoint', 0, x, y);
    return hit === null ? null : [wrap(hit[0]), hit[1]];
  };
  const WORD = /[\p{L}\p{N}\p{M}_]/u;
  const wordAround = (data, offset) => {
    let start = offset, end = offset;
    while (start > 0 && WORD.test(data[start - 1])) start--;
    while (end < data.length && WORD.test(data[end])) end++;
    if (start === end && end < data.length) end++;
    return [start, end];
  };
  const blockAround = node => {
    for (let element = node.parentElement; element !== null; element = element.parentElement) {
      const display = getComputedStyle(element).display;
      if (!display.startsWith('inline') && display !== 'contents') return element;
    }
    return document.body ?? document.documentElement;
  };
  const selectAt = (target, x, y, clicks, bits) => {
    pointerState.selecting = false;
    const selection = document.getSelection();
    if (selection === null) return;
    if (elementChain(target).some(handle => isHTML(wrap(handle), 'input', 'textarea', 'select', 'button'))) {
      selection.removeAllRanges();
      return;
    }
    const caret = caretAt(x, y);
    if (caret === null) { selection.removeAllRanges(); return; }
    const [node, offset] = caret;
    if (clicks >= 3) { selection.selectAllChildren(blockAround(node)); return; }
    if (clicks === 2) {
      const [start, end] = wordAround(node.data, offset);
      selection.setBaseAndExtent(node, start, node, end);
      return;
    }
    if ((bits & SHIFT) !== 0 && selection.rangeCount > 0) selection.extend(node, offset);
    else selection.collapse(node, offset);
    pointerState.selecting = true;
  };
  const selectTo = (x, y) => {
    const selection = document.getSelection(), caret = caretAt(x, y);
    if (selection !== null && selection.rangeCount > 0 && caret !== null) selection.extend(caret[0], caret[1]);
  };
  const clickTarget = (a, b) => {
    if (a === b) return a;
    const chain = elementChain(a);
    return elementChain(b).find(handle => chain.includes(handle)) ?? 0;
  };
  // A trusted click (a PointerEvent, as in current browsers) at an element;
  // disabled form controls get none. Returns whether it was not cancelled.
  const fireClick = (type, handle, x, y, bits, button, detail) => {
    const node = wrap(handle), kind = kindOf(node);
    if (kind.namespace === HTML_NS && actuallyDisabled(handle, kind)) return true;
    return trusted(node, new PointerEvent(type, {...mouseInit(type, x, y, bits, button, detail, null),
      pointerId: 1, pointerType: 'mouse', isPrimary: true}));
  };

  const pointer = (type, target, x, y, button, clicks, bits) => {
    pointerState.x = x; pointerState.y = y;
    if (type === 'leave') { hoverTo(0, x, y, bits); return true; }
    if (!connectedElement(target)) return true;
    hoverTo(target, x, y, bits);
    if (type === 'move') {
      firePointer('pointermove', target, x, y, bits, -1);
      const allowed = pointerState.mouseSuppressed ? true : fireMouse('mousemove', target, x, y, bits, 0);
      if (pointerState.slider !== 0 && isSlider(pointerState.slider)) slideTo(pointerState.slider, x);
      else if (pointerState.selecting && (pointerState.buttons & 1) !== 0) selectTo(x, y);
      return allowed;
    }
    const bit = buttonBit(button);
    if (type === 'down') {
      // Pressing a second button while one is held is a pointer move (a
      // chorded button press), and a cancelled pointerdown suppresses the
      // compatibility mouse events until every button is released.
      const first = pointerState.buttons === 0;
      pointerState.buttons |= bit;
      const proceed = firePointer(first ? 'pointerdown' : 'pointermove', target, x, y, bits, button);
      if (first) pointerState.mouseSuppressed = !proceed;
      let allowed = proceed;
      if (!pointerState.mouseSuppressed) allowed = fireMouse('mousedown', target, x, y, bits, button, null, clicks);
      if (button === 0) {
        pointerState.pressed = pointerState.origin = target;
        N.setPointerState(topDocument(), target, target);
        if (allowed) focusForPointer(target);
        const list = elementChain(target).find(opensList);
        if (allowed && list !== undefined) {
          openList(list);
        } else if (allowed && isSlider(target)) {
          pointerState.slider = target;
          pointerState.sliderStart = wrap(target).value;
          slideTo(target, x);
        } else if (allowed) {
          selectAt(target, x, y, clicks, bits);
        }
      } else if (button === 2 && allowed) {
        allowed = fireClick('contextmenu', target, x, y, bits, button, 0);
        if (allowed && globalThis.frameElement == null) contextMenu(target, x, y);
      }
      return allowed;
    }
    pointerState.buttons &= ~bit;
    const last = pointerState.buttons === 0;
    let allowed = firePointer(last ? 'pointerup' : 'pointermove', target, x, y, bits, button);
    if (!pointerState.mouseSuppressed) allowed = fireMouse('mouseup', target, x, y, bits, button, null, clicks) && allowed;
    if (last) pointerState.mouseSuppressed = false;
    if (button === 0) {
      pointerState.selecting = false;
      const slider = pointerState.slider;
      pointerState.slider = 0;
      if (slider !== 0 && isSlider(slider) && wrap(slider).value !== pointerState.sliderStart)
        trusted(wrap(slider), new Event('change', {bubbles: true}));
      const pressed = pointerState.pressed;
      pointerState.pressed = 0;
      N.setPointerState(topDocument(), target, null);
      const clicked = connectedElement(pressed) ? clickTarget(pressed, target) : 0;
      if (clicked !== 0) {
        allowed = fireClick('click', clicked, x, y, bits, 0, clicks);
        if (clicks === 2) fireMouse('dblclick', clicked, x, y, bits, 0, null, 2);
      }
    } else if (button === 1) {
      allowed = fireClick('auxclick', target, x, y, bits, 1, clicks);
      // A middle click on a link opens it in a background tab.
      if (allowed && connectedElement(target)) {
        const link = elementChain(target).find(handle => {
          const kind = kindOf(wrap(handle));
          return kind.namespace === HTML_NS && (kind.local === 'a' || kind.local === 'area') && N.hasAttribute(handle, 'href');
        });
        if (link !== undefined) K.realmOf(link).followHyperlink(wrap(link), null, true);
      }
    }
    return allowed;
  };

  // A wheel turn: `wheel` at the element under the pointer, then (unless a
  // non-passive listener cancelled it) the viewport scrolls.
  // User scrolling by (dx, dy) from `handle`: the innermost scroll container
  // around it that can still move that way takes it, else the viewport.
  const scrollFrom = (handle, dx, dy) => {
    const chain = connectedElement(handle) ? elementChain(handle) : [];
    for (const each of chain) {
      if (N.documentElement(topDocument()) === each) break;
      const [left, top] = N.scrollOffset(each);
      if (scrollElementTo(each, dx === 0 ? null : left + dx, dy === 0 ? null : top + dy, true)) return;
    }
    if (dy !== 0) scrollViewportTo(globalThis.scrollY + dy);
  };
  const wheel = (target, x, y, dx, dy, bits) => {
    const node = connectedElement(target) ? wrap(target) : document;
    const allowed = trusted(node, new WheelEvent('wheel', {...mouseInit('wheel', x, y, bits, 0, 0, null),
      deltaX: dx, deltaY: dy, deltaZ: 0, deltaMode: 0}));
    if (allowed && (dx !== 0 || dy !== 0)) scrollFrom(target, dx, dy);
    return allowed;
  };

  // Legacy `keyCode` values of the keys pages test for.
  const KEY_CODES = {Backspace: 8, Tab: 9, Enter: 13, Shift: 16, Control: 17, Alt: 18, Pause: 19, CapsLock: 20,
    Escape: 27, ' ': 32, PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39,
    ArrowDown: 40, Insert: 45, Delete: 46, Meta: 91};
  const legacyKeyCode = (key, code) => {
    if (Object.hasOwn(KEY_CODES, key)) return KEY_CODES[key];
    const match = /^(?:Key([A-Z])|Digit([0-9]))$/.exec(code);
    if (match !== null) return (match[1] ?? match[2]).charCodeAt(0);
    if (/^F([1-9]|1[0-2])$/.test(key)) return 111 + Number(key.slice(1));
    return 0;
  };

  // Replaces a text field's selection with `data` (the user's edit):
  // beforeinput (cancelable), the edit with the caret after it, then input.
  const editField = (handle, inputType, data, start, end, recordUndo = true) => {
    const node = wrap(handle);
    if (!trusted(node, new InputEvent('beforeinput', {bubbles: true, cancelable: true, composed: true,
      view: globalThis, inputType, data}))) return;
    if (!editable(handle)) return;
    const value = N.controlValue(handle);
    if (!editedFields.has(handle)) editedFields.set(handle, value);
    if (recordUndo) {
      const [s0, e0, d0] = N.selection(handle);
      pushFieldUndo(handle, value, s0, e0, d0);
    }
    const stored = N.setControlValue(handle, value.slice(0, start) + (data ?? '') + value.slice(end));
    const caret = Math.min(start + (data ?? '').length, stored.length);
    N.setSelection(handle, caret, caret, 0);
    trusted(node, new InputEvent('input', {bubbles: true, composed: true, view: globalThis, inputType, data}));
  };
  // Caret movement and deletion step over whole code points or words.
  const previousBoundary = (value, index) => index - (index >= 2 && /[\uDC00-\uDFFF]/.test(value[index - 1]) ? 2 : 1);
  const nextBoundary = (value, index) => index + (/[\uD800-\uDBFF]/.test(value[index]) ? 2 : 1);
  const wordLeft = (value, index) => {
    let i = index;
    while (i > 0 && !WORD.test(value[i - 1])) i = previousBoundary(value, i);
    while (i > 0 && WORD.test(value[i - 1])) i = previousBoundary(value, i);
    return i;
  };
  const wordRight = (value, index) => {
    let i = index;
    while (i < value.length && !WORD.test(value[i])) i = nextBoundary(value, i);
    while (i < value.length && WORD.test(value[i])) i = nextBoundary(value, i);
    return i;
  };
  const lineStart = (value, index) => {
    const nl = value.lastIndexOf('\n', index - 1);
    return nl === -1 ? 0 : nl + 1;
  };
  const lineEnd = (value, index) => {
    const nl = value.indexOf('\n', index);
    return nl === -1 ? value.length : nl;
  };
  const moveVertical = (value, index, down) => {
    const start = lineStart(value, index);
    const col = index - start;
    if (!down) {
      if (start === 0) return 0;
      const prevEnd = start - 1;
      const prevStart = lineStart(value, prevEnd);
      return Math.min(prevStart + col, prevEnd);
    }
    const end = lineEnd(value, index);
    if (end >= value.length) return value.length;
    const nextStart = end + 1;
    const nextEnd = lineEnd(value, nextStart);
    return Math.min(nextStart + col, nextEnd);
  };
  const setDirectedSelection = (handle, anchor, caret, extend) => {
    if (!extend || anchor === caret) N.setSelection(handle, caret, caret, 0);
    else if (caret > anchor) N.setSelection(handle, anchor, caret, 1);
    else N.setSelection(handle, caret, anchor, 2);
  };
  // Editing default actions of a key in a focused text field; true when
  // the key was handled.
  const editKey = (handle, key, text, bits) => {
    const value = N.controlValue(handle), sel = N.selection(handle);
    const start = Math.min(sel[0], value.length), end = Math.min(sel[1], value.length), dir = sel[2] ?? 0;
    const anchor = dir === 2 ? end : start;
    const focus = dir === 2 ? start : end;
    const textarea = isHTML(wrap(handle), 'textarea');
    const command = (bits & (CONTROL | META)) !== 0;
    const extend = (bits & SHIFT) !== 0;
    if (text !== null && !command) { editField(handle, 'insertText', text, start, end); return true; }
    const lower = key.length === 1 ? key.toLowerCase() : key;
    switch (lower) {
      case 'Backspace':
        if (start !== end) editField(handle, 'deleteContentBackward', null, start, end);
        else if (start > 0) {
          const from = command ? wordLeft(value, start) : previousBoundary(value, start);
          editField(handle, command ? 'deleteWordBackward' : 'deleteContentBackward', null, from, start);
        }
        return true;
      case 'Delete':
        if (start !== end) editField(handle, 'deleteContentForward', null, start, end);
        else if (start < value.length) {
          const to = command ? wordRight(value, start) : nextBoundary(value, start);
          editField(handle, command ? 'deleteWordForward' : 'deleteContentForward', null, start, to);
        }
        return true;
      case 'ArrowLeft': case 'ArrowRight': case 'Home': case 'End': {
        let caret;
        if (lower === 'Home') caret = textarea && !command ? lineStart(value, focus) : 0;
        else if (lower === 'End') caret = textarea && !command ? lineEnd(value, focus) : value.length;
        else if (lower === 'ArrowLeft') {
          if (start !== end && !extend && !command) caret = start;
          else caret = command ? wordLeft(value, focus) : Math.max(0, previousBoundary(value, focus));
        } else {
          if (start !== end && !extend && !command) caret = end;
          else caret = command ? wordRight(value, focus) : Math.min(value.length, nextBoundary(value, focus));
        }
        setDirectedSelection(handle, anchor, caret, extend);
        return true;
      }
      case 'ArrowUp': case 'ArrowDown':
        if (!textarea) return false;
        setDirectedSelection(handle, anchor, moveVertical(value, focus, lower === 'ArrowDown'), extend);
        return true;
      case 'Enter':
        if (textarea) editField(handle, 'insertLineBreak', '\n', start, end);
        return textarea;
      case 'a':
        if (!command) return false;
        N.setSelection(handle, 0, value.length, 1);
        return true;
      case 'z': case 'y': {
        if (!command) return false;
        const redo = lower === 'y' || extend;
        const from = redo ? fieldRedo.get(handle) : fieldUndo.get(handle);
        if (from === undefined || from.length === 0) return true;
        const snap = from.pop();
        const otherMap = redo ? fieldUndo : fieldRedo;
        let other = otherMap.get(handle);
        if (other === undefined) { other = []; otherMap.set(handle, other); }
        other.push([value, start, end, dir]);
        const node = wrap(handle);
        const inputType = redo ? 'historyRedo' : 'historyUndo';
        if (!trusted(node, new InputEvent('beforeinput', {bubbles: true, cancelable: true, composed: true,
          view: globalThis, inputType, data: null}))) return true;
        N.setControlValue(handle, snap[0]);
        N.setSelection(handle, snap[1], snap[2], snap[3]);
        trusted(node, new InputEvent('input', {bubbles: true, composed: true, view: globalThis, inputType, data: null}));
        return true;
      }
      case 'c': case 'x': {
        if (!command) return false;
        if (start === end) return true;
        const node = wrap(handle), type = lower === 'c' ? 'copy' : 'cut';
        const {allowed, data} = fireClipboard(node, type, null);
        if (!allowed) {
          if (data._written()) call('setClipboard', 0, data.getData('text/plain'));
          return true;
        }
        // Password fields do not give their value away.
        if (textarea || N.inputType(handle) !== 'password') {
          const out = data._written() ? data.getData('text/plain') : value.slice(start, end);
          call('setClipboard', 0, out);
        }
        if (type === 'cut') editField(handle, 'deleteByCut', null, start, end);
        return true;
      }
    }
    return false;
  };
  // Editing inside a `contenteditable` host using the live Selection range.
  const ensureHostRange = host => {
    const selection = document.getSelection();
    if (selection === null) return null;
    if (selection.rangeCount > 0) {
      const range = selection.getRangeAt(0);
      if (host.contains(range.startContainer) && host.contains(range.endContainer)) return [selection, range];
    }
    const range = document.createRange();
    range.selectNodeContents(host);
    range.collapse(false);
    selection.removeAllRanges();
    selection.addRange(range);
    return [selection, range];
  };
  const insertInEditable = (host, inputType, text) => {
    if (!trusted(host, new InputEvent('beforeinput', {bubbles: true, cancelable: true, composed: true,
      view: globalThis, inputType, data: text}))) return;
    const pair = ensureHostRange(host);
    if (pair === null) return;
    const [selection, range] = pair;
    if (!range.collapsed) range.deleteContents();
    if (text !== null && text !== '') {
      if (range.startContainer.nodeType === 3) {
        const node = range.startContainer, off = range.startOffset;
        node.insertData(off, text);
        selection.collapse(node, off + text.length);
      } else {
        const tn = document.createTextNode(text);
        range.insertNode(tn);
        selection.collapse(tn, text.length);
      }
    }
    trusted(host, new InputEvent('input', {bubbles: true, composed: true, view: globalThis, inputType, data: text}));
  };
  const editContentEditable = (host, key, text, bits) => {
    const command = (bits & (CONTROL | META)) !== 0;
    if (text !== null && !command) { insertInEditable(host, 'insertText', text); return true; }
    const lower = key.length === 1 ? key.toLowerCase() : key;
    if (lower === 'Enter') { insertInEditable(host, 'insertLineBreak', '\n'); return true; }
    if (lower === 'Backspace' || lower === 'Delete') {
      const inputType = lower === 'Backspace' ? 'deleteContentBackward' : 'deleteContentForward';
      if (!trusted(host, new InputEvent('beforeinput', {bubbles: true, cancelable: true, composed: true,
        view: globalThis, inputType, data: null}))) return true;
      const pair = ensureHostRange(host);
      if (pair === null) return true;
      const [selection, range] = pair;
      if (!range.collapsed) {
        range.deleteContents();
      } else if (range.startContainer.nodeType === 3) {
        const node = range.startContainer, off = range.startOffset;
        if (lower === 'Backspace' && off > 0) {
          const from = previousBoundary(node.data, off);
          node.deleteData(from, off - from);
          selection.collapse(node, from);
        } else if (lower === 'Delete' && off < node.data.length) {
          const to = nextBoundary(node.data, off);
          node.deleteData(off, to - off);
          selection.collapse(node, off);
        }
      }
      trusted(host, new InputEvent('input', {bubbles: true, composed: true, view: globalThis, inputType, data: null}));
      return true;
    }
    if (command && lower === 'a') {
      const selection = document.getSelection();
      if (selection !== null) selection.selectAllChildren(host);
      return true;
    }
    if (command && (lower === 'c' || lower === 'x')) {
      const selection = document.getSelection();
      if (selection === null || selection.isCollapsed) return true;
      const type = lower === 'c' ? 'copy' : 'cut';
      const {allowed, data} = fireClipboard(host, type, null);
      if (!allowed) {
        if (data._written()) call('setClipboard', 0, data.getData('text/plain'));
        return true;
      }
      const out = data._written() ? data.getData('text/plain') : selection.toString();
      if (out !== '') call('setClipboard', 0, out);
      if (type === 'cut') insertInEditable(host, 'deleteByCut', null);
      return true;
    }
    return false;
  };
  // A paste (the host sends the text after the key that asked for it):
  // `paste` at the focused element, then the text replaces a text field's
  // or contenteditable host's selection.
  const paste = text => {
    if (pasteBlocked) { pasteBlocked = false; return false; }
    const focused = N.focused(topDocument());
    const target = focused ?? N.body(topDocument());
    if (target === null) return true;
    const {allowed} = fireClipboard(wrap(target), 'paste', text);
    if (!allowed) return false;
    if (focused !== null && editable(focused)) {
      const [start, end] = N.selection(focused);
      const line = isHTML(wrap(focused), 'textarea') ? text : text.replace(/[\r\n]+/g, ' ');
      editField(focused, 'insertFromPaste', line, start, end);
    } else if (focused !== null) {
      const host = contentEditableHost(focused);
      if (host !== null) insertInEditable(host, 'insertFromPaste', text);
    }
    return true;
  };
  // Arrow keys in a focused select pick the next or previous enabled
  // option, as a user's choice: input and change follow.
  // A select's list: the browser shows its options over the page and
  // answers with the chosen one (`choose`). Only selects of the top-level
  // document that show one option at a time open one.
  const opensList = handle => connectedElement(handle) && isHTML(wrap(handle), 'select')
    && !wrap(handle).multiple && wrap(handle).size <= 1 && !actuallyDisabled(handle, kindOf(wrap(handle)))
    && globalThis.frameElement == null;
  const openList = handle => {
    const select = wrap(handle), box = select.getBoundingClientRect(), options = [];
    let group = null, selected = -1;
    Array.prototype.forEach.call(select.options, (option, index) => {
      const parent = option.parentElement;
      const heading = parent !== select && parent !== null && parent.localName === 'optgroup' ? parent : null;
      if (heading !== group && heading !== null) {
        options.push({label: heading.label, disabled: true, group: true, grouped: false, index: -1});
      }
      group = heading;
      if (option.selected && selected < 0) selected = options.length;
      options.push({label: option.label || option.text, disabled: actuallyDisabled(handleOf(option), kindOf(option)),
        group: false, grouped: heading !== null, index});
    });
    pointerState.list = handle;
    call('openSelect', 0, JSON.stringify({x: box.left, y: box.top, width: box.width, height: box.height, options, selected}));
  };
  const choose = index => {
    const handle = pointerState.list;
    pointerState.list = 0;
    if (!connectedElement(handle) || index < 0) return;
    if (index === N.selectedIndex(handle)) return;
    N.setSelectedIndex(handle, index);
    trusted(wrap(handle), new Event('input', {bubbles: true, composed: true}));
    trusted(wrap(handle), new Event('change', {bubbles: true}));
  };
  // The browser's context menu: what the right click was on.
  const contextMenu = (target, x, y) => {
    let link = null, image = null, editableTarget = false, editableHandle = null;
    for (const handle of elementChain(target)) {
      const node = wrap(handle);
      if (link === null && (isHTML(node, 'a') || isHTML(node, 'area')) && node.hasAttribute('href') && node.href) link = node.href;
      if (image === null && isHTML(node, 'img') && node.currentSrc) image = node.currentSrc;
      if (!editableTarget && editable(handle)) { editableTarget = true; editableHandle = handle; }
      if (!editableTarget && contentEditableHost(handle) !== null) editableTarget = true;
    }
    let text = '';
    if (editableHandle !== null) {
      const isPassword = isHTML(wrap(editableHandle), 'input') && N.inputType(editableHandle) === 'password';
      if (!isPassword) {
        const value = N.controlValue(editableHandle);
        const [s, e] = N.selection(editableHandle);
        if (s < e) text = value.slice(s, e);
      }
    }
    if (text === '') {
      const selection = document.getSelection();
      text = selection === null ? '' : selection.toString();
    }
    call('contextMenu', 0, JSON.stringify({x, y, link, image, selection: text, editable: editableTarget}));
  };
  const selectKey = (handle, key) => {
    if ((key === 'Enter' || key === ' ') && opensList(handle)) { openList(handle); return true; }
    if (key !== 'ArrowDown' && key !== 'ArrowUp') return false;
    const options = N.options(handle), current = N.selectedIndex(handle);
    const step = key === 'ArrowDown' ? 1 : -1;
    for (let index = current + step; index >= 0 && index < options.length; index += step) {
      if (actuallyDisabled(options[index], kindOf(wrap(options[index])))) continue;
      N.setSelectedIndex(handle, index);
      trusted(wrap(handle), new Event('input', {bubbles: true, composed: true}));
      trusted(wrap(handle), new Event('change', {bubbles: true}));
      break;
    }
    return true;
  };
  // Sliders: pressing or dragging puts the thumb under the pointer and
  // arrow keys step it. Each change fires input; change follows on release
  // (at once for keys), as in browsers.
  const isSlider = handle => connectedElement(handle) && isHTML(wrap(handle), 'input')
    && N.inputType(handle) === 'range' && !actuallyDisabled(handle, kindOf(wrap(handle)));
  const sliderBounds = node => {
    const min = parseFloat(node.min), max = parseFloat(node.max);
    const lo = Number.isFinite(min) ? min : 0;
    return [lo, Math.max(lo, Number.isFinite(max) ? max : 100)];
  };
  const setSlider = (handle, value) => {
    const node = wrap(handle), before = node.value;
    node.value = String(value);
    if (node.value === before) return false;
    trusted(node, new Event('input', {bubbles: true, composed: true}));
    return true;
  };
  const slideTo = (handle, x) => {
    const node = wrap(handle), rect = node.getBoundingClientRect(), [lo, hi] = sliderBounds(node);
    const thumb = Math.min(16, rect.width);
    const fraction = rect.width > thumb
      ? Math.min(1, Math.max(0, (x - rect.left - thumb / 2) / (rect.width - thumb))) : 0;
    setSlider(handle, lo + fraction * (hi - lo));
  };
  const sliderKey = (handle, key) => {
    const node = wrap(handle), [lo, hi] = sliderBounds(node);
    const parsed = parseFloat(node.step);
    const step = parsed > 0 ? parsed : node.step.trim().toLowerCase() === 'any' ? (hi - lo) / 100 : 1;
    const value = Number(node.value);
    const next = {ArrowRight: value + step, ArrowUp: value + step, ArrowLeft: value - step, ArrowDown: value - step,
      PageUp: value + (hi - lo) / 10, PageDown: value - (hi - lo) / 10, Home: lo, End: hi}[key];
    if (next === undefined) return false;
    if (setSlider(handle, next)) trusted(node, new Event('change', {bubbles: true}));
    return true;
  };
  // Implicit submission: Enter in an input submits its form through the
  // form's default button (clicking it), or directly when it has none.
  const submitImplicitly = handle => {
    const form = N.formOwner(handle);
    if (form === null) return;
    const isSubmit = control => isHTML(wrap(control), 'button') ? buttonType(control) === 'submit'
      : isHTML(wrap(control), 'input') && ['submit', 'image'].includes(N.inputType(control));
    const button = N.formElements(form).find(isSubmit);
    if (button !== undefined) {
      if (!actuallyDisabled(button, kindOf(wrap(button)))) fireClick('click', button, 0, 0, 0, 0, 0);
      return;
    }
    submitForm(wrap(form), wrap(form), false);
  };
  // Sequential focus navigation (Tab, Shift+Tab): positive tabindex values
  // in order, then the other focusable elements in tree order, wrapping
  // around at the ends.
  const moveFocus = backward => {
    const order = [];
    for (const handle of N.queryAll(topDocument(), '*')) {
      const node = wrap(handle);
      if (!focusable(node)) continue;
      const index = parseInteger(N.getAttribute(handle, 'tabindex')) ?? 0;
      if (index >= 0) order.push([index, order.length, handle]);
    }
    if (order.length === 0) return;
    order.sort((a, b) => (a[0] === 0) - (b[0] === 0) || a[0] - b[0] || a[1] - b[1]);
    const focused = N.focused(topDocument()), at = order.findIndex(entry => entry[2] === focused);
    const next = at === -1 ? (backward ? order.length - 1 : 0) : (at + (backward ? order.length - 1 : 1)) % order.length;
    const handle = order[next][2];
    focusElement(wrap(handle));
    if (N.focused(topDocument()) !== handle) return;
    N.setFocusVisible(topDocument(), true);
    if (editable(handle)) N.setSelection(handle, 0, N.controlValue(handle).length, 0);
  };
  // Keyboard scrolling of the viewport when no text field has focus.
  // Scrolling keys move the scroll container around the focused element, or
  // around the last element pressed, else the viewport.
  const scrollKey = (key, bits, origin) => {
    const page = Math.max(40, globalThis.innerHeight * 0.875);
    const far = Number.MAX_SAFE_INTEGER;
    const delta = {ArrowDown: 40, ArrowUp: -40, PageDown: page, PageUp: -page, Home: -far, End: far,
      ' ': (bits & SHIFT) !== 0 ? -page : page}[key];
    if (delta !== undefined) scrollFrom(origin, 0, delta);
  };
  // Keys that activate the focused element: Enter on links and buttons,
  // Space (on release, as browsers do) on buttons, checkboxes and radios.
  const activatesOn = (handle, key) => {
    const node = wrap(handle);
    if (key === 'Enter') return isHTML(node, 'a', 'area') ? N.hasAttribute(handle, 'href')
      : isHTML(node, 'button') || (isHTML(node, 'input') && ['submit', 'reset', 'button', 'image'].includes(N.inputType(handle)));
    return isHTML(node, 'button') || isHTML(node, 'summary')
      || (isHTML(node, 'input') && ['submit', 'reset', 'button', 'image', 'checkbox', 'radio'].includes(N.inputType(handle)));
  };

  const key = (type, keyValue, code, text, repeat, bits) => {
    const focusedTarget = () => {
      const focused = N.focused(topDocument());
      return focused !== null ? focused : N.body(topDocument()) ?? N.documentElement(topDocument());
    };
    const target = focusedTarget();
    if (target === null) return true;
    const keyCode = legacyKeyCode(keyValue, code);
    const init = {bubbles: true, cancelable: true, composed: true, view: globalThis, key: keyValue, code, repeat,
      keyCode, which: keyCode, ...modifierInit(bits)};
    if (type === 'up') {
      const allowed = trusted(wrap(target), new KeyboardEvent('keyup', init));
      if (allowed && keyValue === ' ' && target === N.focused(topDocument()) && activatesOn(target, ' ') && !editable(target))
        fireClick('click', target, 0, 0, 0, 0, 0);
      return allowed;
    }
    pasteBlocked = false;
    if (!trusted(wrap(target), new KeyboardEvent('keydown', init))) {
      if ((bits & (CONTROL | META)) !== 0 && keyValue.toLowerCase() === 'v') pasteBlocked = true;
      return false;
    }
    // Keys that type characters (Enter too, as browsers do) fire keypress.
    const typed = text ?? (keyValue === 'Enter' ? '\r' : null);
    if (typed !== null && (bits & (CONTROL | META)) === 0) {
      const charCode = typed.codePointAt(0);
      if (!trusted(wrap(target), new KeyboardEvent('keypress', {...init, charCode, keyCode: charCode, which: charCode})))
        return false;
    }
    // Default actions, at the element focused now (listeners may move focus).
    const focused = N.focused(topDocument());
    if (keyValue === 'Tab') { moveFocus((bits & SHIFT) !== 0); return true; }
    // Escape asks the modal dialog on top to close (its close watcher:
    // `cancel`, which the page may cancel, then `close`).
    if (keyValue === 'Escape') {
      const modal = N.modal(topDocument());
      if (modal !== null) { wrap(modal).requestClose(); return true; }
    }
    if (focused !== null && editable(focused)) {
      if (keyValue === 'Enter' && !isHTML(wrap(focused), 'textarea')) {
        commitUserEdit(wrap(focused));
        submitImplicitly(focused);
      } else {
        editKey(focused, keyValue, keyValue === 'Enter' ? null : text, bits);
      }
      return true;
    }
    if (focused !== null) {
      const host = contentEditableHost(focused);
      if (host !== null && editContentEditable(host, keyValue, keyValue === 'Enter' ? null : text, bits)) return true;
    }
    // Select all and copy of the document's text (CapsLock-safe).
    const lowerKey = keyValue.length === 1 ? keyValue.toLowerCase() : keyValue;
    if ((bits & (CONTROL | META)) !== 0 && (lowerKey === 'a' || lowerKey === 'c')) {
      const selection = document.getSelection();
      if (selection === null) return true;
      if (lowerKey === 'a') {
        const body = document.body ?? document.documentElement;
        if (body !== null) selection.selectAllChildren(body);
      } else if (!selection.isCollapsed) {
        const {allowed, data} = fireClipboard(wrap(target), 'copy', null);
        if (!allowed) {
          if (data._written()) call('setClipboard', 0, data.getData('text/plain'));
        } else {
          const out = data._written() ? data.getData('text/plain') : call('selectedText', 0);
          if (out !== '') call('setClipboard', 0, out);
        }
      }
      return true;
    }
    if (focused !== null && isHTML(wrap(focused), 'select') && selectKey(focused, keyValue)) return true;
    if (focused !== null && isSlider(focused) && sliderKey(focused, keyValue)) return true;
    if (focused !== null && keyValue === 'Enter' && activatesOn(focused, 'Enter')) {
      fireClick('click', focused, 0, 0, 0, 0, 0);
      return true;
    }
    if (focused !== null && keyValue === ' ' && activatesOn(focused, ' ')) return true;
    scrollKey(keyValue, bits, focused ?? pointerState.origin);
    return true;
  };

  // The host's entry points; each reports whether the event's default action
  // was allowed. `click` serves the legacy `Command::Click` (an untrusted
  // click event at a given element).
  const report = allowed => call('inputResult', 0, allowed);
  N.inputInit((kind, target, a, b, c, d, e) => {
    if (kind === 0) report(pointer('move', target, a, b, 0, 0, c));
    else if (kind === 1) report(pointer('down', target, a, b, c, d, e));
    else if (kind === 2) report(pointer('up', target, a, b, c, d, e));
    else if (kind === 3) report(pointer('leave', 0, 0, 0, 0, 0, 0));
    else if (kind === 4) report(wheel(target, a, b, c, d, e));
    else if (kind === 5) { scrollViewportTo(a); report(true); }
  });
  Object.defineProperty(globalThis, Symbol.for('aero.input'), {value: Object.freeze({
    pointer(...args) { report(pointer(...args)); },
    wheel(...args) { report(wheel(...args)); },
    key(...args) { report(key(...args)); },
    paste(text) { report(paste(text)); },
    choose(index) { choose(index); report(true); },
    chooseFiles() { chooseFiles(); report(true); },
    // Find in page: the active match scrolls into view.
    find(text, backward) {
      const found = call('findText', 0, text, backward);
      if (found.top !== null) {
        const top = found.top - globalThis.scrollY;
        if (top < 0 || top > globalThis.innerHeight - 40) scrollViewportTo(Math.max(0, found.top - globalThis.innerHeight / 3));
      }
      report(true);
    },
    click(handle, x, y) {
      const event = new MouseEvent('click', {bubbles: true, cancelable: true, composed: true,
        view: globalThis, detail: 1, clientX: x, clientY: y, screenX: x, screenY: y});
      report(wrap(handle).dispatchEvent(event));
    },
  })});
