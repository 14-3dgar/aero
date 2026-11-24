  // ResizeObserver and IntersectionObserver: observations made in the
  // rendering step of a frame, after its animation frame callbacks
  // (lifecycle.js RENDER calls). A realm registers its rendering step with the
  // event loop only while it has observations, and the loop runs it only when
  // the agent's render revision changed since the last step or a new
  // observation needs its initial notification, so documents without
  // observers do no layout for them. Geometry comes from the target
  // document's layout snapshot (bindings/observers.rs).
  // References: https://drafts.csswg.org/resize-observer/,
  // https://w3c.github.io/IntersectionObserver/.
  const resizeObservers = new Set(), intersectionObservers = new Set();
  const resizeStates = K.table('resizeObservers'), intersectionStates = K.table('intersectionObservers');
  const resizeEntryStates = K.table('resizeObserverEntries'), sizeStates = K.table('resizeObserverSizes');
  const intersectionEntryStates = K.table('intersectionObserverEntries');
  const layoutApply = Reflect.apply, layoutFreeze = Object.freeze;
  let renderId = 0;
  // The rendering steps run while observers exist or the document has
  // images whose loads script watches (elements.js sets realm.watchImages).
  const syncRendering = force => {
    const active = resizeObservers.size > 0 || intersectionObservers.size > 0 || realm.watchImages === true;
    if (active && !renderId && !realm.discarded) {
      renderId = N.renderAdd();
      callbacks.set(renderId, {kind: RENDER, callback: null, args: [], repeat: true, realm});
    } else if (!active && renderId) {
      N.renderRemove(renderId);
      callbacks.delete(renderId);
      renderId = 0;
    }
    if (force && renderId) N.renderForce();
  };
  realm.syncRendering = syncRendering;
  const isElement = value => handleOf(value) !== undefined && kindOf(value).type === 1;
  const isDocument = value => handleOf(value) !== undefined && kindOf(value).type === 9;
  const elementArgument = (target, what) => {
    if (!isElement(target)) throw new TypeError(`${what}: parameter 1 is not of type 'Element'.`);
    return target;
  };
  // Depth in the shadow-including tree (the document has depth 0).
  const depthOf = target => {
    let depth = 0, handle = handleOf(target);
    while (handle !== null && handle !== undefined) {
      let parent = N.parent(handle);
      if (parent === null) {
        const node = wrap(handle);
        parent = kindOf(node).type === 11 && typeof node.host === 'object' && node.host !== null ? handleOf(node.host) : null;
      }
      if (parent !== null) depth++;
      handle = parent;
    }
    return depth;
  };

  // ResizeObserver.
  const RESIZE_BOXES = ['content-box', 'border-box', 'device-pixel-content-box'];
  const LOOP_MESSAGE = 'ResizeObserver loop completed with undelivered notifications.';
  class ResizeObserverSize {
    constructor() { throw new TypeError('Illegal constructor'); }
    get inlineSize() { const s = sizeStates.get(this); if (!s) throw new TypeError('Illegal invocation'); return s[0]; }
    get blockSize() { const s = sizeStates.get(this); if (!s) throw new TypeError('Illegal invocation'); return s[1]; }
  }
  const resizeSize = (inline, block) => {
    const size = Object.create(ResizeObserverSize.prototype);
    sizeStates.set(size, [inline, block]);
    return size;
  };
  // [contentWidth, contentHeight, borderWidth, borderHeight, paddingLeft, paddingTop].
  const measureBoxes = target => N.layoutBoxes(handleOf(target)) ?? [0, 0, 0, 0, 0, 0];
  // Device pixels are CSS pixels (devicePixelRatio is 1).
  const boxSize = (boxes, box) => box === 'border-box' ? [boxes[2], boxes[3]]
    : box === 'content-box' ? [boxes[0], boxes[1]] : [Math.round(boxes[0]), Math.round(boxes[1])];
  const resizeEntryState = entry => {
    const state = resizeEntryStates.get(entry);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class ResizeObserverEntry {
    constructor() { throw new TypeError('Illegal constructor'); }
    get target() { return resizeEntryState(this).target; }
    get contentRect() { return resizeEntryState(this).contentRect; }
    get borderBoxSize() { return resizeEntryState(this).borderBoxSize; }
    get contentBoxSize() { return resizeEntryState(this).contentBoxSize; }
    get devicePixelContentBoxSize() { return resizeEntryState(this).devicePixelContentBoxSize; }
  }
  const resizeEntry = (target, boxes) => {
    const entry = Object.create(ResizeObserverEntry.prototype);
    const sizes = box => layoutFreeze([resizeSize(...boxSize(boxes, box))]);
    resizeEntryStates.set(entry, {
      target,
      contentRect: new DOMRectReadOnly(boxes[4], boxes[5], boxes[0], boxes[1]),
      borderBoxSize: sizes('border-box'),
      contentBoxSize: sizes('content-box'),
      devicePixelContentBoxSize: sizes('device-pixel-content-box'),
    });
    return entry;
  };
  const resizeState = observer => {
    const state = resizeStates.get(observer);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class ResizeObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'ResizeObserver': parameter 1 is not of type 'Function'.");
      resizeStates.set(this, {callback, observations: [], active: []});
    }
    observe(target, options = undefined) {
      const state = resizeState(this);
      elementArgument(target, "Failed to execute 'observe' on 'ResizeObserver'");
      const box = options === undefined || options === null || options.box === undefined ? 'content-box' : String(options.box);
      if (!RESIZE_BOXES.includes(box)) throw new TypeError(`The provided value '${box}' is not a valid enum value of type ResizeObserverBoxOptions.`);
      const index = state.observations.findIndex(observation => observation.target === target);
      if (index >= 0) state.observations.splice(index, 1);
      // The first size is never a reported one, so observe() always notifies.
      state.observations.push({target, box, last: [-1, -1]});
      resizeObservers.add(this);
      syncRendering(true);
    }
    unobserve(target) {
      const state = resizeState(this);
      elementArgument(target, "Failed to execute 'unobserve' on 'ResizeObserver'");
      state.observations = state.observations.filter(observation => observation.target !== target);
      if (!state.observations.length) resizeObservers.delete(this);
      syncRendering(false);
    }
    disconnect() {
      const state = resizeState(this);
      state.observations = [];
      state.active = [];
      resizeObservers.delete(this);
      syncRendering(false);
    }
  }
  // Gathers the observations whose size changed: active when deeper than
  // `depth`, skipped otherwise.
  const gatherResize = depth => {
    let active = false, skipped = false;
    for (const observer of resizeObservers) {
      const state = resizeStates.get(observer);
      state.active = [];
      for (const observation of state.observations) {
        const boxes = measureBoxes(observation.target);
        const [inline, block] = boxSize(boxes, observation.box);
        if (inline === observation.last[0] && block === observation.last[1]) continue;
        if (depthOf(observation.target) > depth) {
          state.active.push({observation, boxes});
          active = true;
        } else {
          skipped = true;
        }
      }
    }
    return {active, skipped};
  };
  // Delivers the active observations; returns the shallowest depth reported.
  const broadcastResize = () => {
    let shallowest = Infinity;
    for (const observer of [...resizeObservers]) {
      const state = resizeStates.get(observer);
      if (!state.active.length) continue;
      const entries = [];
      for (const {observation, boxes} of state.active) {
        entries.push(resizeEntry(observation.target, boxes));
        observation.last = boxSize(boxes, observation.box);
        shallowest = Math.min(shallowest, depthOf(observation.target));
      }
      state.active = [];
      try { layoutApply(state.callback, observer, [entries, observer]); } catch (error) { reportException(error); }
    }
    return shallowest;
  };
  const resizeStep = () => {
    let depth = 0, gathered = gatherResize(depth);
    while (gathered.active) {
      depth = broadcastResize();
      gathered = gatherResize(depth);
    }
    if (!gathered.skipped) return;
    // The skipped observations stay active and are delivered next frame.
    N.renderForce();
    const event = new ErrorEvent('error', {cancelable: true, message: LOOP_MESSAGE});
    dispatchEventInternal(globalThis, event, true);
    if (!eventState(event).canceled) call('reportError', 0, LOOP_MESSAGE);
  };

  // IntersectionObserver.
  const INTERSECTION_TASK_SOURCE = 1; // DOM manipulation
  const pendingIntersections = new Set();
  let intersectionTaskQueued = false;
  const parseRootMargin = text => {
    const tokens = String(text).trim().split(/\s+/).filter(Boolean);
    if (!tokens.length) tokens.push('0px');
    if (tokens.length > 4) throw new DOMException("Failed to construct 'IntersectionObserver': Extra text found at the end of rootMargin.", 'SyntaxError');
    const values = tokens.map(token => {
      const match = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(px|%)?$/i.exec(token);
      if (!match || (match[2] === undefined && Number(match[1]) !== 0)) {
        throw new DOMException("Failed to construct 'IntersectionObserver': rootMargin must be specified in pixels or percent.", 'SyntaxError');
      }
      return [Number(match[1]), match[2] === '%' ? '%' : 'px'];
    });
    const [top, right = top, bottom = top, left = right] = values;
    return [top, right, bottom, left];
  };
  const marginText = margin => margin.map(([value, unit]) => `${value}${unit}`).join(' ');
  const parseThresholds = threshold => {
    const list = threshold === undefined ? [0]
      : typeof threshold === 'object' && threshold !== null && typeof threshold[Symbol.iterator] === 'function' ? [...threshold].map(Number)
      : [Number(threshold)];
    for (const value of list) {
      if (!(value >= 0 && value <= 1)) throw new RangeError("Failed to construct 'IntersectionObserver': Threshold values must be numbers between 0 and 1");
    }
    list.sort((a, b) => a - b);
    return list.length ? list : [0];
  };
  const intersectionEntryState = entry => {
    const state = intersectionEntryStates.get(entry);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const rectInit = value => value instanceof DOMRectReadOnly ? value
    : DOMRectReadOnly.fromRect(value === undefined || value === null ? {} : value);
  class IntersectionObserverEntry {
    constructor(init) {
      if (init === undefined || init === null || typeof init !== 'object') throw new TypeError("Failed to construct 'IntersectionObserverEntry': 1 argument required.");
      intersectionEntryStates.set(this, {
        time: Number(init.time) || 0,
        rootBounds: init.rootBounds === undefined || init.rootBounds === null ? null : rectInit(init.rootBounds),
        boundingClientRect: rectInit(init.boundingClientRect),
        intersectionRect: rectInit(init.intersectionRect),
        isIntersecting: Boolean(init.isIntersecting),
        isVisible: Boolean(init.isVisible),
        intersectionRatio: Number(init.intersectionRatio) || 0,
        target: init.target,
      });
    }
    get time() { return intersectionEntryState(this).time; }
    get rootBounds() { return intersectionEntryState(this).rootBounds; }
    get boundingClientRect() { return intersectionEntryState(this).boundingClientRect; }
    get intersectionRect() { return intersectionEntryState(this).intersectionRect; }
    get isIntersecting() { return intersectionEntryState(this).isIntersecting; }
    get isVisible() { return intersectionEntryState(this).isVisible; }
    get intersectionRatio() { return intersectionEntryState(this).intersectionRatio; }
    get target() { return intersectionEntryState(this).target; }
  }
  const intersectionState = observer => {
    const state = intersectionStates.get(observer);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class IntersectionObserver {
    constructor(callback, options = {}) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'IntersectionObserver': parameter 1 is not of type 'Function'.");
      options = options ?? {};
      const root = options.root === undefined ? null : options.root;
      if (root !== null && !isElement(root) && !isDocument(root)) {
        throw new TypeError("Failed to construct 'IntersectionObserver': Failed to read the 'root' property from 'IntersectionObserverInit': The provided value is not of type '(Document or Element)'.");
      }
      const margin = parseRootMargin(options.rootMargin === undefined ? '0px' : options.rootMargin);
      const thresholds = layoutFreeze(parseThresholds(options.threshold));
      intersectionStates.set(this, {callback, root, margin, thresholds, targets: new Map(), queue: []});
    }
    get root() { return intersectionState(this).root; }
    get rootMargin() { return marginText(intersectionState(this).margin); }
    get scrollMargin() { return '0px 0px 0px 0px'; }
    get thresholds() { return intersectionState(this).thresholds; }
    get delay() { return 0; }
    get trackVisibility() { return false; }
    observe(target) {
      const state = intersectionState(this);
      elementArgument(target, "Failed to execute 'observe' on 'IntersectionObserver'");
      if (state.targets.has(target)) return;
      state.targets.set(target, {index: -1, intersecting: false});
      intersectionObservers.add(this);
      syncRendering(true);
    }
    unobserve(target) {
      const state = intersectionState(this);
      elementArgument(target, "Failed to execute 'unobserve' on 'IntersectionObserver'");
      state.targets.delete(target);
      if (!state.targets.size) intersectionObservers.delete(this);
      syncRendering(false);
    }
    disconnect() {
      const state = intersectionState(this);
      state.targets.clear();
      intersectionObservers.delete(this);
      syncRendering(false);
    }
    takeRecords() {
      const state = intersectionState(this);
      const records = state.queue;
      state.queue = [];
      return records;
    }
  }
  // Edge-inclusive intersection of [x, y, width, height] rectangles.
  const intersectRects = (a, b) => {
    const x = Math.max(a[0], b[0]), y = Math.max(a[1], b[1]);
    const right = Math.min(a[0] + a[2], b[0] + b[2]), bottom = Math.min(a[1] + a[3], b[1] + b[3]);
    return right >= x && bottom >= y ? [x, y, right - x, bottom - y] : null;
  };
  const applyMargin = (rect, margin) => {
    const length = ([value, unit], basis) => unit === '%' ? value * basis / 100 : value;
    const top = length(margin[0], rect[3]), right = length(margin[1], rect[2]);
    const bottom = length(margin[2], rect[3]), left = length(margin[3], rect[2]);
    return [rect[0] - left, rect[1] - top, rect[2] + left + right, rect[3] + top + bottom];
  };
  const notifyIntersections = () => {
    intersectionTaskQueued = false;
    for (const observer of [...pendingIntersections]) {
      pendingIntersections.delete(observer);
      const state = intersectionStates.get(observer);
      if (!state.queue.length) continue;
      const records = state.queue;
      state.queue = [];
      try { layoutApply(state.callback, observer, [records, observer]); } catch (error) { reportException(error); }
    }
  };
  const toRect = rect => new DOMRectReadOnly(rect[0], rect[1], rect[2], rect[3]);
  const intersectionStep = time => {
    for (const observer of [...intersectionObservers]) {
      const state = intersectionStates.get(observer);
      const root = state.root;
      const rootHandle = root !== null && isElement(root) ? handleOf(root) : null;
      for (const [target, registration] of state.targets) {
        const geometry = root !== null && isDocument(root) && target.ownerDocument !== root ? null
          : N.layoutIntersect(handleOf(target), rootHandle);
        let bounding = [0, 0, 0, 0], intersection = [0, 0, 0, 0], rootBounds = null;
        let isIntersecting = false, ratio = 0, thresholdIndex = 0;
        if (geometry !== null) {
          bounding = geometry.slice(0, 4);
          rootBounds = applyMargin(geometry.slice(4, 8), state.margin);
          const clipped = geometry[12] ? intersectRects(geometry.slice(8, 12), rootBounds) : null;
          if (clipped !== null) {
            isIntersecting = true;
            intersection = clipped;
          }
          const targetArea = bounding[2] * bounding[3];
          ratio = targetArea > 0 ? Math.min(1, intersection[2] * intersection[3] / targetArea) : isIntersecting ? 1 : 0;
          if (isIntersecting) {
            const index = state.thresholds.findIndex(threshold => threshold > ratio);
            thresholdIndex = index < 0 ? state.thresholds.length : index;
          }
        } else if (root === null) {
          rootBounds = [0, 0, globalThis.innerWidth, globalThis.innerHeight];
        }
        if (thresholdIndex === registration.index && isIntersecting === registration.intersecting) continue;
        registration.index = thresholdIndex;
        registration.intersecting = isIntersecting;
        state.queue.push(new IntersectionObserverEntry({
          time, target, isIntersecting, intersectionRatio: ratio,
          rootBounds: rootBounds === null ? null : toRect(rootBounds),
          boundingClientRect: toRect(bounding), intersectionRect: toRect(intersection),
        }));
        pendingIntersections.add(observer);
      }
    }
    if (pendingIntersections.size && !intersectionTaskQueued) {
      intersectionTaskQueued = true;
      postTask(INTERSECTION_TASK_SOURCE, notifyIntersections);
    }
  };
  renderStep = time => {
    if (realm.discarded) return;
    if (realm.imageStep) realm.imageStep();
    if (resizeObservers.size) resizeStep();
    if (intersectionObservers.size) intersectionStep(time);
    N.renderDone();
  };
  for (const constructor of [ResizeObserver, ResizeObserverEntry, ResizeObserverSize, IntersectionObserver, IntersectionObserverEntry]) {
    for (const key of Object.getOwnPropertyNames(constructor.prototype)) {
      if (key !== 'constructor') Object.defineProperty(constructor.prototype, key, {enumerable: true});
    }
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {ResizeObserver, ResizeObserverEntry, ResizeObserverSize, IntersectionObserver, IntersectionObserverEntry});
