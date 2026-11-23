  // UI Events and the other event interfaces, document.createEvent with the
  // legacy init methods, the event handler IDL attributes of elements,
  // documents and windows (their content attributes are compiled by
  // events.js), and HTML error reporting: `error` at the global for uncaught
  // exceptions, `unhandledrejection`, self.reportError.
  // References: https://w3c.github.io/uievents/, https://w3c.github.io/pointerevents/,
  // https://drafts.csswg.org/cssom-view/#extensions-to-the-mouseevent-interface,
  // https://dom.spec.whatwg.org/#dom-document-createevent,
  // https://html.spec.whatwg.org/#event-handler-idl-attributes, #runtime-script-errors,
  // #unhandled-promise-rejections.
  const HTML_NAMESPACE = 'http://www.w3.org/1999/xhtml';
  // WebIDL conversions of dictionary members and arguments.
  const initDictionary = value => {
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeError('event init must be a dictionary');
    return value;
  };
  const toLong = value => Number(value) | 0;
  const toUnsignedLong = value => Number(value) >>> 0;
  const toShort = value => (Number(value) << 16) >> 16;
  const toUnsignedShort = value => Number(value) & 0xFFFF;
  const toDouble = value => {
    const number = Number(value);
    if (!Number.isFinite(number)) throw new TypeError('value is not a finite number');
    return number;
  };
  const toFloat = value => Math.fround(toDouble(value));
  const toUnsignedLongLong = value => {
    const number = Math.trunc(Number(value));
    if (!Number.isFinite(number)) return 0;
    const wrapped = number % 2 ** 64;
    return wrapped < 0 ? wrapped + 2 ** 64 : wrapped;
  };
  const toDOMString = value => {
    if (typeof value === 'symbol') throw new TypeError('cannot convert a symbol to a string');
    return String(value);
  };
  const toView = value => {
    if (value === undefined || value === null) return null;
    if (windowRealm(value) === undefined) throw new TypeError('view is not a Window');
    return value;
  };
  const toTarget = value => {
    if (value === undefined || value === null) return null;
    if (!targetStates.has(value) && !implicitTarget(value)) throw new TypeError('value is not an EventTarget');
    return value;
  };
  const member = (init, name, convert, fallback) => init[name] === undefined ? fallback : convert(init[name]);
  const requireType = (args, name) => { if (!args.length) throw new TypeError(`${name} requires a type`); };

  // EventModifierInit members, read in this order, by the keys
  // getModifierState accepts. One literal (a fixed shape) rather than keys
  // added one by one; `modifierState` reads only own keys.
  const readModifiers = init => ({
    Control: !!init.ctrlKey, Shift: !!init.shiftKey, Alt: !!init.altKey, Meta: !!init.metaKey,
    AltGraph: !!init.modifierAltGraph, CapsLock: !!init.modifierCapsLock, Fn: !!init.modifierFn,
    FnLock: !!init.modifierFnLock, Hyper: !!init.modifierHyper, NumLock: !!init.modifierNumLock,
    ScrollLock: !!init.modifierScrollLock, Super: !!init.modifierSuper, Symbol: !!init.modifierSymbol,
    SymbolLock: !!init.modifierSymbolLock,
  });
  const legacyModifiers = (modifiers, ctrlKey, altKey, shiftKey, metaKey) => {
    modifiers.Control = !!ctrlKey; modifiers.Alt = !!altKey; modifiers.Shift = !!shiftKey; modifiers.Meta = !!metaKey;
  };
  const modifierState = (modifiers, key) => {
    key = toDOMString(key);
    return Object.hasOwn(modifiers, key) && modifiers[key];
  };

  // Per-event fields live in one kernel table, as Event's state does, so an
  // event of one realm passes the brand checks of another's interfaces. Each
  // constructor adds its interface's bit to `brands`.
  const uiEventStates = K.slots('uiEvents');
  const UI = 1, MOUSE = 2, WHEEL = 4, DRAG = 8, POINTER = 16, KEYBOARD = 32, FOCUS = 64, INPUT = 128,
    COMPOSITION = 256, ERROR = 512, REJECTION = 1024, PROGRESS = 2048, TRANSITION = 4096, ANIMATION = 8192,
    BEFORE_UNLOAD = 16384;
  const brandEvent = (event, brand) => {
    let state = uiEventStates.get(event);
    if (state === undefined) uiEventStates.set(event, state = {brands: 0});
    state.brands |= brand;
    return state;
  };
  const hasBrand = (event, brand) => event !== null && typeof event === 'object' && ((uiEventStates.get(event)?.brands ?? 0) & brand) !== 0;
  const uiState = (event, brand) => {
    const state = uiEventStates.get(event);
    if (state === undefined || (state.brands & brand) === 0) throw new TypeError('Illegal invocation');
    return state;
  };

  class UIEvent extends Event {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, new.target.name);
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, UI);
      s.detail = member(init, 'detail', toLong, 0);
      s.view = toView(init.view);
      s.which = member(init, 'which', toUnsignedLong, 0);
    }
    get view() { return uiState(this, UI).view; }
    get detail() { return uiState(this, UI).detail; }
    get which() { return uiState(this, UI).which; }
    initUIEvent(type, bubbles = false, cancelable = false, view = null, detail = 0) {
      const s = uiState(this, UI);
      requireType(arguments, 'initUIEvent');
      if (eventState(this).dispatching) return;
      this.initEvent(type, bubbles, cancelable);
      s.view = toView(view); s.detail = toLong(detail);
    }
  }
  // Page coordinates add the view's scroll offset; offsets are relative to
  // the target's first border box fragment while the event is dispatched
  // (borders are not subtracted yet), else they are the page coordinates.
  const scrollOffset = (event, key) => {
    const view = event.view ?? globalThis;
    try { return Number(view[key]) || 0; } catch (_) { return 0; }
  };
  const targetOffset = (event, axis, client, page) => {
    const state = eventState(event);
    if (!state.dispatching || kindOf(state.target)?.type !== 1) return page;
    const rects = nativeRects(state.target);
    return rects.length ? client - rectState(rects[0])[axis] : client;
  };
  class MouseEvent extends UIEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, new.target.name);
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, MOUSE);
      s.modifiers = readModifiers(init);
      s.button = member(init, 'button', toShort, 0);
      s.buttons = member(init, 'buttons', toUnsignedShort, 0);
      s.clientX = member(init, 'clientX', toDouble, 0);
      s.clientY = member(init, 'clientY', toDouble, 0);
      s.relatedTarget = toTarget(init.relatedTarget);
      s.screenX = member(init, 'screenX', toDouble, 0);
      s.screenY = member(init, 'screenY', toDouble, 0);
      s.movementX = member(init, 'movementX', toDouble, 0);
      s.movementY = member(init, 'movementY', toDouble, 0);
    }
    get screenX() { return uiState(this, MOUSE).screenX; }
    get screenY() { return uiState(this, MOUSE).screenY; }
    get clientX() { return uiState(this, MOUSE).clientX; }
    get clientY() { return uiState(this, MOUSE).clientY; }
    get x() { return uiState(this, MOUSE).clientX; }
    get y() { return uiState(this, MOUSE).clientY; }
    get pageX() { return uiState(this, MOUSE).clientX + scrollOffset(this, 'scrollX'); }
    get pageY() { return uiState(this, MOUSE).clientY + scrollOffset(this, 'scrollY'); }
    get offsetX() { return targetOffset(this, 0, uiState(this, MOUSE).clientX, this.pageX); }
    get offsetY() { return targetOffset(this, 1, uiState(this, MOUSE).clientY, this.pageY); }
    get movementX() { return uiState(this, MOUSE).movementX; }
    get movementY() { return uiState(this, MOUSE).movementY; }
    get ctrlKey() { return uiState(this, MOUSE).modifiers.Control; }
    get shiftKey() { return uiState(this, MOUSE).modifiers.Shift; }
    get altKey() { return uiState(this, MOUSE).modifiers.Alt; }
    get metaKey() { return uiState(this, MOUSE).modifiers.Meta; }
    get button() { return uiState(this, MOUSE).button; }
    get buttons() { return uiState(this, MOUSE).buttons; }
    get relatedTarget() { return uiState(this, MOUSE).relatedTarget; }
    // Legacy: the pressed button plus one.
    get which() { const s = uiState(this, MOUSE); return s.which || s.button + 1; }
    getModifierState(keyArg) {
      const s = uiState(this, MOUSE);
      if (!arguments.length) throw new TypeError('getModifierState requires a key');
      return modifierState(s.modifiers, keyArg);
    }
    initMouseEvent(type, bubbles = false, cancelable = false, view = null, detail = 0, screenX = 0, screenY = 0,
      clientX = 0, clientY = 0, ctrlKey = false, altKey = false, shiftKey = false, metaKey = false, button = 0, relatedTarget = null) {
      const s = uiState(this, MOUSE);
      requireType(arguments, 'initMouseEvent');
      if (eventState(this).dispatching) return;
      this.initUIEvent(type, bubbles, cancelable, view, detail);
      s.screenX = toLong(screenX); s.screenY = toLong(screenY);
      s.clientX = toLong(clientX); s.clientY = toLong(clientY);
      legacyModifiers(s.modifiers, ctrlKey, altKey, shiftKey, metaKey);
      s.button = toShort(button); s.relatedTarget = toTarget(relatedTarget);
    }
  }
  isMouseEvent = event => hasBrand(event, MOUSE);
  class WheelEvent extends MouseEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'WheelEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, WHEEL);
      s.deltaMode = member(init, 'deltaMode', toUnsignedLong, 0);
      s.deltaX = member(init, 'deltaX', toDouble, 0);
      s.deltaY = member(init, 'deltaY', toDouble, 0);
      s.deltaZ = member(init, 'deltaZ', toDouble, 0);
    }
    get deltaX() { return uiState(this, WHEEL).deltaX; }
    get deltaY() { return uiState(this, WHEEL).deltaY; }
    get deltaZ() { return uiState(this, WHEEL).deltaZ; }
    get deltaMode() { return uiState(this, WHEEL).deltaMode; }
  }
  class DragEvent extends MouseEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'DragEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      brandEvent(this, DRAG).dataTransfer = init.dataTransfer ?? null;
    }
    get dataTransfer() { return uiState(this, DRAG).dataTransfer; }
  }
  class PointerEvent extends MouseEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'PointerEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, POINTER);
      s.altitudeAngle = member(init, 'altitudeAngle', toDouble, Math.PI / 2);
      s.azimuthAngle = member(init, 'azimuthAngle', toDouble, 0);
      s.coalesced = init.coalescedEvents === undefined ? [] : Array.from(init.coalescedEvents);
      s.height = member(init, 'height', toDouble, 1);
      s.isPrimary = !!init.isPrimary;
      s.persistentDeviceId = member(init, 'persistentDeviceId', toLong, 0);
      s.pointerId = member(init, 'pointerId', toLong, 0);
      s.pointerType = member(init, 'pointerType', toDOMString, '');
      s.predicted = init.predictedEvents === undefined ? [] : Array.from(init.predictedEvents);
      s.pressure = member(init, 'pressure', toFloat, 0);
      s.tangentialPressure = member(init, 'tangentialPressure', toFloat, 0);
      s.tiltX = member(init, 'tiltX', toLong, 0);
      s.tiltY = member(init, 'tiltY', toLong, 0);
      s.twist = member(init, 'twist', toLong, 0);
      s.width = member(init, 'width', toDouble, 1);
    }
    get pointerId() { return uiState(this, POINTER).pointerId; }
    get width() { return uiState(this, POINTER).width; }
    get height() { return uiState(this, POINTER).height; }
    get pressure() { return uiState(this, POINTER).pressure; }
    get tangentialPressure() { return uiState(this, POINTER).tangentialPressure; }
    get tiltX() { return uiState(this, POINTER).tiltX; }
    get tiltY() { return uiState(this, POINTER).tiltY; }
    get twist() { return uiState(this, POINTER).twist; }
    get altitudeAngle() { return uiState(this, POINTER).altitudeAngle; }
    get azimuthAngle() { return uiState(this, POINTER).azimuthAngle; }
    get pointerType() { return uiState(this, POINTER).pointerType; }
    get isPrimary() { return uiState(this, POINTER).isPrimary; }
    get persistentDeviceId() { return uiState(this, POINTER).persistentDeviceId; }
    getCoalescedEvents() { return uiState(this, POINTER).coalesced.slice(); }
    getPredictedEvents() { return uiState(this, POINTER).predicted.slice(); }
  }
  class KeyboardEvent extends UIEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'KeyboardEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, KEYBOARD);
      s.modifiers = readModifiers(init);
      // The legacy charCode and keyCode members are accepted (TodoMVC and
      // other pages test keyCode === 13 on synthetic events).
      s.charCode = member(init, 'charCode', toUnsignedLong, 0);
      s.code = member(init, 'code', toDOMString, '');
      s.isComposing = !!init.isComposing;
      s.key = member(init, 'key', toDOMString, '');
      s.keyCode = member(init, 'keyCode', toUnsignedLong, 0);
      s.location = member(init, 'location', toUnsignedLong, 0);
      s.repeat = !!init.repeat;
    }
    get key() { return uiState(this, KEYBOARD).key; }
    get code() { return uiState(this, KEYBOARD).code; }
    get location() { return uiState(this, KEYBOARD).location; }
    get ctrlKey() { return uiState(this, KEYBOARD).modifiers.Control; }
    get shiftKey() { return uiState(this, KEYBOARD).modifiers.Shift; }
    get altKey() { return uiState(this, KEYBOARD).modifiers.Alt; }
    get metaKey() { return uiState(this, KEYBOARD).modifiers.Meta; }
    get repeat() { return uiState(this, KEYBOARD).repeat; }
    get isComposing() { return uiState(this, KEYBOARD).isComposing; }
    get charCode() { return uiState(this, KEYBOARD).charCode; }
    get keyCode() { return uiState(this, KEYBOARD).keyCode; }
    get which() { const s = uiState(this, KEYBOARD); return s.which || s.keyCode || s.charCode; }
    getModifierState(keyArg) {
      const s = uiState(this, KEYBOARD);
      if (!arguments.length) throw new TypeError('getModifierState requires a key');
      return modifierState(s.modifiers, keyArg);
    }
    initKeyboardEvent(type, bubbles = false, cancelable = false, view = null, key = '', location = 0,
      ctrlKey = false, altKey = false, shiftKey = false, metaKey = false) {
      const s = uiState(this, KEYBOARD);
      requireType(arguments, 'initKeyboardEvent');
      if (eventState(this).dispatching) return;
      this.initUIEvent(type, bubbles, cancelable, view, 0);
      s.key = toDOMString(key); s.location = toUnsignedLong(location);
      legacyModifiers(s.modifiers, ctrlKey, altKey, shiftKey, metaKey);
    }
  }
  for (const [name, value] of Object.entries({DOM_KEY_LOCATION_STANDARD: 0, DOM_KEY_LOCATION_LEFT: 1, DOM_KEY_LOCATION_RIGHT: 2, DOM_KEY_LOCATION_NUMPAD: 3})) {
    Object.defineProperty(KeyboardEvent, name, {value, enumerable: true});
    Object.defineProperty(KeyboardEvent.prototype, name, {value, enumerable: true});
  }
  for (const [name, value] of Object.entries({DOM_DELTA_PIXEL: 0, DOM_DELTA_LINE: 1, DOM_DELTA_PAGE: 2})) {
    Object.defineProperty(WheelEvent, name, {value, enumerable: true});
    Object.defineProperty(WheelEvent.prototype, name, {value, enumerable: true});
  }
  class FocusEvent extends UIEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'FocusEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      brandEvent(this, FOCUS).relatedTarget = toTarget(init.relatedTarget);
    }
    get relatedTarget() { return uiState(this, FOCUS).relatedTarget; }
  }
  class InputEvent extends UIEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'InputEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, INPUT);
      s.data = init.data === undefined || init.data === null ? null : toDOMString(init.data);
      s.dataTransfer = init.dataTransfer ?? null;
      s.inputType = member(init, 'inputType', toDOMString, '');
      s.isComposing = !!init.isComposing;
      s.targetRanges = init.targetRanges === undefined ? [] : Array.from(init.targetRanges);
    }
    get data() { return uiState(this, INPUT).data; }
    get isComposing() { return uiState(this, INPUT).isComposing; }
    get inputType() { return uiState(this, INPUT).inputType; }
    get dataTransfer() { return uiState(this, INPUT).dataTransfer; }
    getTargetRanges() { return uiState(this, INPUT).targetRanges.slice(); }
  }
  class CompositionEvent extends UIEvent {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'CompositionEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      brandEvent(this, COMPOSITION).data = member(init, 'data', toDOMString, '');
    }
    get data() { return uiState(this, COMPOSITION).data; }
    initCompositionEvent(type, bubbles = false, cancelable = false, view = null, data = '') {
      const s = uiState(this, COMPOSITION);
      requireType(arguments, 'initCompositionEvent');
      if (eventState(this).dispatching) return;
      this.initUIEvent(type, bubbles, cancelable, view, 0);
      s.data = toDOMString(data);
    }
  }
  class ErrorEvent extends Event {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'ErrorEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, ERROR);
      s.colno = member(init, 'colno', toUnsignedLong, 0);
      s.error = init.error === undefined ? null : init.error;
      s.filename = member(init, 'filename', toDOMString, '');
      s.lineno = member(init, 'lineno', toUnsignedLong, 0);
      s.message = member(init, 'message', toDOMString, '');
    }
    get message() { return uiState(this, ERROR).message; }
    get filename() { return uiState(this, ERROR).filename; }
    get lineno() { return uiState(this, ERROR).lineno; }
    get colno() { return uiState(this, ERROR).colno; }
    get error() { return uiState(this, ERROR).error; }
  }
  // The OnErrorEventHandler arguments (events.js).
  errorEventArguments = event => {
    if (!hasBrand(event, ERROR)) return null;
    const s = uiEventStates.get(event);
    return [s.message, s.filename, s.lineno, s.colno, s.error];
  };
  class PromiseRejectionEvent extends Event {
    constructor(type, eventInitDict) {
      if (arguments.length < 2) throw new TypeError('PromiseRejectionEvent requires a type and an init dictionary');
      const init = initDictionary(eventInitDict);
      const promise = init.promise;
      if (promise === null || (typeof promise !== 'object' && typeof promise !== 'function')) throw new TypeError('PromiseRejectionEvent requires a promise');
      super(type, init);
      const s = brandEvent(this, REJECTION);
      s.promise = promise;
      s.reason = init.reason;
    }
    get promise() { return uiState(this, REJECTION).promise; }
    get reason() { return uiState(this, REJECTION).reason; }
  }
  class ProgressEvent extends Event {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'ProgressEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, PROGRESS);
      s.lengthComputable = !!init.lengthComputable;
      s.loaded = member(init, 'loaded', toUnsignedLongLong, 0);
      s.total = member(init, 'total', toUnsignedLongLong, 0);
    }
    get lengthComputable() { return uiState(this, PROGRESS).lengthComputable; }
    get loaded() { return uiState(this, PROGRESS).loaded; }
    get total() { return uiState(this, PROGRESS).total; }
  }
  // elapsedTime is a double in CSS Transitions and CSS Animations.
  class TransitionEvent extends Event {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'TransitionEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, TRANSITION);
      s.elapsedTime = member(init, 'elapsedTime', toDouble, 0);
      s.propertyName = member(init, 'propertyName', toDOMString, '');
      s.pseudoElement = member(init, 'pseudoElement', toDOMString, '');
    }
    get propertyName() { return uiState(this, TRANSITION).propertyName; }
    get elapsedTime() { return uiState(this, TRANSITION).elapsedTime; }
    get pseudoElement() { return uiState(this, TRANSITION).pseudoElement; }
  }
  class AnimationEvent extends Event {
    constructor(type, eventInitDict = undefined) {
      requireType(arguments, 'AnimationEvent');
      const init = initDictionary(eventInitDict);
      super(type, init);
      const s = brandEvent(this, ANIMATION);
      s.animationName = member(init, 'animationName', toDOMString, '');
      s.elapsedTime = member(init, 'elapsedTime', toDouble, 0);
      s.pseudoElement = member(init, 'pseudoElement', toDOMString, '');
    }
    get animationName() { return uiState(this, ANIMATION).animationName; }
    get elapsedTime() { return uiState(this, ANIMATION).elapsedTime; }
    get pseudoElement() { return uiState(this, ANIMATION).pseudoElement; }
  }
  // Only document.createEvent makes one (and the unload steps, step 7).
  const internalConstruction = Symbol('internal');
  class BeforeUnloadEvent extends Event {
    constructor(token) {
      if (token !== internalConstruction) throw new TypeError('Illegal constructor');
      super('');
      brandEvent(this, BEFORE_UNLOAD).returnValue = '';
    }
    get returnValue() { return uiState(this, BEFORE_UNLOAD).returnValue; }
    set returnValue(value) { uiState(this, BEFORE_UNLOAD).returnValue = toDOMString(value); }
  }
  isBeforeUnloadEvent = event => hasBrand(event, BEFORE_UNLOAD);

  // document.createEvent: an uninitialized event (initEvent or an init*
  // method initializes it) of a legacy interface name, ASCII case-insensitive.
  const legacyEventInterfaces = Object.assign(Object.create(null), {
    beforeunloadevent: () => new BeforeUnloadEvent(internalConstruction),
    compositionevent: CompositionEvent, customevent: CustomEvent, dragevent: DragEvent,
    event: Event, events: Event, focusevent: FocusEvent, hashchangeevent: HashChangeEvent,
    htmlevents: Event, keyboardevent: KeyboardEvent, messageevent: MessageEvent,
    mouseevent: MouseEvent, mouseevents: MouseEvent, svgevents: Event, uievent: UIEvent, uievents: UIEvent,
  });
  Object.defineProperty(Document.prototype, 'createEvent', {value: function createEvent(interfaceName) {
    documentThis(this);
    if (!arguments.length) throw new TypeError('createEvent requires an interface name');
    const name = toDOMString(interfaceName).replace(/[A-Z]/g, letter => letter.toLowerCase());
    const make = legacyEventInterfaces[name];
    if (make === undefined) throw new DOMException(`The provided event type ('${interfaceName}') is invalid`, 'NotSupportedError');
    const event = name === 'beforeunloadevent' ? make() : new make('');
    eventState(event).initialized = false;
    return event;
  }, writable: true, enumerable: true, configurable: true});

  // Event handler IDL attributes: GlobalEventHandlers on elements, documents
  // and windows; DocumentAndElementEventHandlers; WindowEventHandlers on
  // windows and on <body>, whose window-reflecting handlers are the
  // window's. Touch handlers are absent, as in desktop browsers (pages
  // detect touch support with `'ontouchstart' in window`).
  const globalHandlerTypes = ['abort', 'auxclick', 'beforeinput', 'beforematch', 'beforetoggle', 'blur', 'cancel',
    'canplay', 'canplaythrough', 'change', 'click', 'close', 'contextlost', 'contextmenu', 'contextrestored',
    'cuechange', 'dblclick', 'drag', 'dragend', 'dragenter', 'dragleave', 'dragover', 'dragstart', 'drop',
    'durationchange', 'emptied', 'ended', 'error', 'focus', 'formdata', 'input', 'invalid', 'keydown', 'keypress',
    'keyup', 'load', 'loadeddata', 'loadedmetadata', 'loadstart', 'mousedown', 'mouseenter', 'mouseleave',
    'mousemove', 'mouseout', 'mouseover', 'mouseup', 'pause', 'play', 'playing', 'progress', 'ratechange', 'reset',
    'resize', 'scroll', 'scrollend', 'securitypolicyviolation', 'seeked', 'seeking', 'select', 'slotchange',
    'stalled', 'submit', 'suspend', 'timeupdate', 'toggle', 'volumechange', 'waiting', 'webkitanimationend',
    'webkitanimationiteration', 'webkitanimationstart', 'webkittransitionend', 'wheel',
    // Pointer Events, CSS animations and transitions, Selection API.
    'gotpointercapture', 'lostpointercapture', 'pointerdown', 'pointermove', 'pointerup', 'pointercancel',
    'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'animationstart', 'animationiteration',
    'animationend', 'animationcancel', 'transitionrun', 'transitionstart', 'transitionend', 'transitioncancel',
    'selectstart', 'selectionchange'];
  const documentAndElementHandlerTypes = ['copy', 'cut', 'paste'];
  const elementHandlerTypes = new Set([...globalHandlerTypes, ...documentAndElementHandlerTypes]);
  // The Window of a node's document, when that document is a realm's.
  const windowOfNode = node => {
    const handle = handleOf(node), record = K.realmOf(handle);
    if (record === undefined || record.document === null) return null;
    return N.ownerDocument(handle) === handleOf(record.document) ? record.global : null;
  };
  const isBodyLike = kind => kind.namespace === HTML_NAMESPACE && (kind.local === 'body' || kind.local === 'frameset');
  applyHandlerAttribute = (element, kind, name, value, front) => {
    if (kind.namespace === HTML_NAMESPACE) name = name.replace(/[A-Z]/g, letter => letter.toLowerCase());
    const type = name.slice(2);
    if (isBodyLike(kind) && bodyWindowTypes.has(type)) {
      const window = windowOfNode(element);
      if (window !== null) assignHandler(window, type, null, value, false);
      return;
    }
    if (elementHandlerTypes.has(type)) assignHandler(element, type, null, value, front);
  };
  applyHandlerAttributes = (element, kind) => {
    const pairs = N.handlerAttributes(handleOf(element));
    for (let index = 0; index < pairs.length; index += 2) applyHandlerAttribute(element, kind, pairs[index], pairs[index + 1], true);
  };
  const handlerDescriptors = (types, resolve) => {
    const descriptors = {};
    for (const type of types) {
      descriptors[`on${type}`] = {
        get() { const target = resolve(this); return target === null ? null : getEventHandler(target, type); },
        set(value) { const target = resolve(this); if (target !== null) setEventHandler(target, type, value); },
        enumerable: true, configurable: true,
      };
    }
    return descriptors;
  };
  const elementTarget = node => { if (nodeInfo(node).type !== 1) throw new TypeError('Illegal invocation'); return node; };
  // GlobalEventHandlers belong to HTMLElement (and SVGElement/MathMLElement);
  // Element.prototype keeps a copy for non-HTML elements until those
  // interfaces exist.
  Object.defineProperties(HTMLElement.prototype, handlerDescriptors(elementHandlerTypes, elementTarget));
  Object.defineProperties(Element.prototype, handlerDescriptors(elementHandlerTypes, elementTarget));
  Object.defineProperties(HTMLBodyElement.prototype, handlerDescriptors(bodyWindowTypes, node => { elementTarget(node); return windowOfNode(node); }));
  Object.defineProperties(Document.prototype, handlerDescriptors([...elementHandlerTypes, 'readystatechange', 'visibilitychange'],
    node => { documentThis(node); return node; }));
  Object.defineProperties(globalThis, handlerDescriptors([...globalHandlerTypes, ...windowHandlerTypes], () => globalThis));
  // Names that `with` scopes of content attribute handlers skip.
  for (const [prototype, names] of [[Element.prototype, ['after', 'append', 'before', 'prepend', 'remove', 'replaceChildren', 'replaceWith', 'slot']],
    [Document.prototype, ['append', 'prepend', 'replaceChildren']], [DocumentFragment.prototype, ['append', 'prepend', 'replaceChildren']]]) {
    const unscopables = Object.create(null);
    for (const name of names) unscopables[name] = true;
    Object.defineProperty(prototype, Symbol.unscopables, {value: unscopables, configurable: true});
  }

  // HTML "report the exception": a cancelable ErrorEvent at this realm's
  // global (window.onerror gets its five arguments; returning true cancels).
  // An exception thrown while one is reported only reaches the console.
  let reportingError = false;
  const errorMessage = error => {
    try { return `Uncaught ${String(error)}`; } catch (_) { return 'Uncaught exception'; }
  };
  const dispatchError = (error, filename, lineno, colno) => {
    if (reportingError) return false;
    const event = new ErrorEvent('error', {cancelable: true, message: errorMessage(error), filename, lineno, colno, error});
    reportingError = true;
    try { dispatchEventInternal(globalThis, event, true); } finally { reportingError = false; }
    return eventState(event).canceled;
  };
  reportException = error => {
    let filename = '', lineno = 0, colno = 0;
    if (error !== null && typeof error === 'object') {
      try {
        if (typeof error.fileName === 'string') filename = error.fileName;
        lineno = Number(error.lineNumber) || 0; colno = Number(error.columnNumber) || 0;
      } catch (_) {}
    }
    if (!dispatchError(error, filename, lineno, colno)) call('reportError', 0, errorText(error, 'unprintable exception'));
  };
  // The host's error kernel (host.rs): 0 = an uncaught script exception,
  // 1 = a promise rejection unhandled at a microtask checkpoint.
  N.errorInit((kind, value, a, b, c) => {
    if (kind === 0) return dispatchError(value, a, b, c);
    const event = new PromiseRejectionEvent('unhandledrejection', {cancelable: true, promise: value, reason: a});
    dispatchEventInternal(globalThis, event, true);
    return eventState(event).canceled;
  });
  Object.defineProperty(globalThis, 'reportError', {value: function reportError(e) {
    if (!arguments.length) throw new TypeError('reportError requires an argument');
    reportException(e);
  }, writable: true, enumerable: true, configurable: true});

  const uiEventInterfaces = {UIEvent, MouseEvent, WheelEvent, DragEvent, PointerEvent, KeyboardEvent, FocusEvent,
    InputEvent, CompositionEvent, ErrorEvent, PromiseRejectionEvent, ProgressEvent, TransitionEvent, AnimationEvent,
    BeforeUnloadEvent};
  for (const constructor of Object.values(uiEventInterfaces)) {
    exposeMembers(constructor);
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, uiEventInterfaces);
