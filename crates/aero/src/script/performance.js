  // High-resolution time and the user-timing part of the performance timeline:
  // performance.now/timeOrigin, mark, measure, getEntries*, clearMarks/Measures,
  // a navigation entry with the document's lifecycle times, paint entries and
  // PerformanceObserver.
  // References: https://w3c.github.io/hr-time/, https://w3c.github.io/user-timing/,
  // https://w3c.github.io/performance-timeline/, https://w3c.github.io/navigation-timing/,
  // https://w3c.github.io/paint-timing/.
  const entryToken = Symbol('PerformanceEntry');
  const marks = [], measures = [];
  let entryName;
  class PerformanceEntry {
    #name; #entryType; #startTime; #duration;
    constructor(token, name, entryType, startTime, duration) {
      if (token !== entryToken) throw new TypeError('Illegal constructor');
      this.#name = name; this.#entryType = entryType; this.#startTime = startTime; this.#duration = duration;
    }
    get name() { return this.#name; }
    get entryType() { return this.#entryType; }
    get startTime() { return this.#startTime; }
    get duration() { return this.#duration; }
    toJSON() { return {name: this.#name, entryType: this.#entryType, startTime: this.#startTime, duration: this.#duration}; }
    static { entryName = entry => entry.#name; }
  }
  const timestamp = (value, what) => {
    value = Number(value);
    if (!Number.isFinite(value) || value < 0) throw new TypeError(`${what} must be a non-negative time`);
    return value;
  };
  const cloneDetail = detail => detail === undefined || detail === null ? null : cloneMessage(detail);
  class PerformanceMark extends PerformanceEntry {
    #detail;
    constructor(markName, markOptions = {}) {
      if (!arguments.length) throw new TypeError('PerformanceMark requires a name');
      markName = String(markName);
      markOptions = markOptions ?? {};
      const startTime = markOptions.startTime === undefined ? N.now() : timestamp(markOptions.startTime, 'startTime');
      const detail = cloneDetail(markOptions.detail);
      super(entryToken, markName, 'mark', startTime, 0);
      this.#detail = detail;
    }
    get detail() { return this.#detail; }
  }
  class PerformanceMeasure extends PerformanceEntry {
    #detail;
    constructor(token, name, startTime, duration, detail) {
      super(token, name, 'measure', startTime, duration);
      this.#detail = detail;
    }
    get detail() { return this.#detail; }
  }
  // A mark name resolves to the latest mark with that name; numbers are times.
  const markTime = mark => {
    if (typeof mark === 'number') return timestamp(mark, 'mark time');
    mark = String(mark);
    // PerformanceTiming attribute names are marks too; navigationStart is
    // the time origin.
    if (mark === 'navigationStart') return 0;
    for (let index = marks.length - 1; index >= 0; --index) {
      if (entryName(marks[index]) === mark) return marks[index].startTime;
    }
    throw new DOMException(`The mark '${mark}' does not exist.`, 'SyntaxError');
  };
  // Navigation timing: the lifecycle times lifecycle.js records. Network
  // phases are not observed and report the time origin.
  const navigationTimes = Object.create(null);
  const NAVIGATION_TIMES = ['unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'workerStart',
    'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart',
    'requestStart', 'responseStart', 'responseEnd', 'domInteractive', 'domContentLoadedEventStart',
    'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'];
  class PerformanceNavigationTiming extends PerformanceEntry {
    constructor(token) { super(token, '', 'navigation', 0, 0); }
    // The document URL (location is defined after this file runs).
    get name() { return String(globalThis.location?.href ?? ''); }
    get duration() { return navigationTimes.loadEventEnd ?? 0; }
    get initiatorType() { return 'navigation'; }
    get nextHopProtocol() { return ''; }
    get type() { return 'navigate'; }
    get redirectCount() { return 0; }
    get transferSize() { return 0; }
    get encodedBodySize() { return 0; }
    get decodedBodySize() { return 0; }
    get serverTiming() { return []; }
    toJSON() {
      const json = super.toJSON();
      json.name = this.name;
      json.duration = this.duration;
      for (const key of NAVIGATION_TIMES) json[key] = this[key];
      Object.assign(json, {initiatorType: 'navigation', type: 'navigate', redirectCount: 0});
      return json;
    }
  }
  for (const key of NAVIGATION_TIMES) {
    Object.defineProperty(PerformanceNavigationTiming.prototype, key, {get() { return navigationTimes[key] ?? 0; }, enumerable: true, configurable: true});
  }
  class PerformancePaintTiming extends PerformanceEntry {}
  const navigationEntry = new PerformanceNavigationTiming(entryToken);
  const nameOf = entry => entry === navigationEntry ? navigationEntry.name : entryName(entry);
  const paints = [];
  const byStartTime = list => list.sort((a, b) => a.startTime - b.startTime);
  const allEntries = () => byStartTime([navigationEntry, ...paints, ...marks, ...measures]);
  const entriesOfType = type => type === 'mark' ? byStartTime([...marks]) : type === 'measure' ? byStartTime([...measures])
    : type === 'navigation' ? [navigationEntry] : type === 'paint' ? [...paints] : [];

  // PerformanceObserver: registered observers get each new entry of their
  // types in their buffer; one queued task delivers every buffer.
  const SUPPORTED_ENTRY_TYPES = Object.freeze(['mark', 'measure', 'navigation', 'paint']);
  const performanceObservers = new Set();
  const performanceObserverStates = K.table('performanceObservers'), entryListStates = K.table('performanceEntryLists');
  let performanceTaskQueued = false;
  const deliverPerformance = () => {
    performanceTaskQueued = false;
    for (const observer of [...performanceObservers]) {
      const state = performanceObserverStates.get(observer);
      if (!state.buffer.length) continue;
      const list = Object.create(PerformanceObserverEntryList.prototype);
      entryListStates.set(list, byStartTime(state.buffer));
      state.buffer = [];
      try { Reflect.apply(state.callback, observer, [list, observer]); } catch (error) { reportException(error); }
    }
  };
  const queuePerformance = () => {
    if (performanceTaskQueued) return;
    performanceTaskQueued = true;
    postTask(1, deliverPerformance);
  };
  const queueEntry = entry => {
    let queued = false;
    for (const observer of performanceObservers) {
      const state = performanceObserverStates.get(observer);
      if (!state.types.has(entry.entryType)) continue;
      state.buffer.push(entry);
      queued = true;
    }
    if (queued) queuePerformance();
  };
  const entryListState = list => {
    const state = entryListStates.get(list);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class PerformanceObserverEntryList {
    constructor() { throw new TypeError('Illegal constructor'); }
    getEntries() { return [...entryListState(this)]; }
    getEntriesByType(type) { type = String(type); return entryListState(this).filter(entry => entry.entryType === type); }
    getEntriesByName(name, type = undefined) {
      name = String(name);
      const entries = entryListState(this).filter(entry => nameOf(entry) === name);
      return type === undefined ? entries : entries.filter(entry => entry.entryType === String(type));
    }
  }
  const performanceObserverState = observer => {
    const state = performanceObserverStates.get(observer);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to construct 'PerformanceObserver': parameter 1 is not of type 'Function'.");
      performanceObserverStates.set(this, {callback, mode: null, types: new Set(), buffer: []});
    }
    static get supportedEntryTypes() { return SUPPORTED_ENTRY_TYPES; }
    observe(options = {}) {
      const state = performanceObserverState(this);
      options = options ?? {};
      const {entryTypes, type, buffered} = options;
      if (entryTypes === undefined && type === undefined) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must include either entryTypes or type arguments.");
      if (entryTypes !== undefined && type !== undefined) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.");
      const mode = entryTypes !== undefined ? 'multiple' : 'single';
      if (state.mode !== null && state.mode !== mode) {
        throw new DOMException("Failed to execute 'observe' on 'PerformanceObserver': You cannot change the mode of an observer.", 'InvalidModificationError');
      }
      if (mode === 'multiple') {
        const types = [...entryTypes].map(String).filter(name => SUPPORTED_ENTRY_TYPES.includes(name));
        // Unsupported types are ignored; an observe() with none does nothing.
        if (!types.length) return;
        state.mode = mode;
        state.types = new Set(types);
      } else {
        const name = String(type);
        if (!SUPPORTED_ENTRY_TYPES.includes(name)) return;
        state.mode = mode;
        state.types.add(name);
        if (buffered) {
          // The navigation entry is queued once the load event ended.
          const entries = entriesOfType(name).filter(entry => !state.buffer.includes(entry)
            && (entry !== navigationEntry || navigationTimes.loadEventEnd !== undefined));
          if (entries.length) {
            state.buffer.push(...entries);
            queuePerformance();
          }
        }
      }
      performanceObservers.add(this);
    }
    disconnect() {
      const state = performanceObserverState(this);
      performanceObservers.delete(this);
      state.buffer = [];
      state.types = new Set();
      state.mode = null;
    }
    takeRecords() {
      const state = performanceObserverState(this);
      const records = byStartTime(state.buffer);
      state.buffer = [];
      return records;
    }
  }
  navigationMark = name => {
    navigationTimes[name] = N.now();
    if (name === 'domContentLoadedEventEnd' && !paints.length) {
      // The first rendering opportunity is not observed: the paint entries
      // take the time the parsed document became ready to render.
      for (const paint of ['first-paint', 'first-contentful-paint']) {
        const entry = new PerformancePaintTiming(entryToken, paint, 'paint', navigationTimes[name], 0);
        paints.push(entry);
        queueEntry(entry);
      }
    }
    if (name === 'loadEventEnd') queueEntry(navigationEntry);
  };
  const removeNamed = (list, name) => {
    if (name === undefined) { list.length = 0; return; }
    name = String(name);
    const kept = list.filter(entry => entryName(entry) !== name);
    list.length = 0;
    list.push(...kept);
  };
  const timeOrigin = Date.now() - N.now();
  class Performance {
    constructor() { throw new TypeError('Illegal constructor'); }
    now() { return N.now(); }
    get timeOrigin() { return timeOrigin; }
    mark(markName, markOptions = undefined) {
      if (!arguments.length) throw new TypeError('mark requires a name');
      const entry = new PerformanceMark(markName, markOptions);
      marks.push(entry);
      queueEntry(entry);
      return entry;
    }
    measure(measureName, startOrOptions = undefined, endMark = undefined) {
      if (!arguments.length) throw new TypeError('measure requires a name');
      measureName = String(measureName);
      const object = startOrOptions !== null && typeof startOrOptions === 'object';
      const options = object ? startOrOptions : {};
      const {start, end, duration, detail} = options;
      const hasOptions = object && (start !== undefined || end !== undefined || duration !== undefined || detail !== undefined);
      if (hasOptions) {
        if (endMark !== undefined) throw new TypeError('measure options cannot be combined with an end mark');
        if (start === undefined && end === undefined) throw new TypeError('measure options need a start or an end');
        if (start !== undefined && end !== undefined && duration !== undefined) throw new TypeError('measure options cannot have start, end and duration');
      }
      let endTime;
      if (endMark !== undefined) endTime = markTime(endMark);
      else if (hasOptions && end !== undefined) endTime = markTime(end);
      else if (hasOptions && start !== undefined && duration !== undefined) endTime = markTime(start) + timestamp(duration, 'duration');
      else endTime = N.now();
      let startTime;
      if (hasOptions && start !== undefined) startTime = markTime(start);
      else if (hasOptions && duration !== undefined && end !== undefined) startTime = endTime - timestamp(duration, 'duration');
      else if (!object && startOrOptions != null) startTime = markTime(startOrOptions);
      else startTime = 0;
      const entry = new PerformanceMeasure(entryToken, measureName, startTime, endTime - startTime, hasOptions ? cloneDetail(detail) : null);
      measures.push(entry);
      queueEntry(entry);
      return entry;
    }
    getEntries() { return allEntries(); }
    getEntriesByType(type) { return entriesOfType(String(type)); }
    getEntriesByName(name, type = undefined) {
      name = String(name);
      const entries = type === undefined ? allEntries() : this.getEntriesByType(type);
      return entries.filter(entry => nameOf(entry) === name);
    }
    clearMarks(markName = undefined) { removeNamed(marks, markName); }
    clearMeasures(measureName = undefined) { removeNamed(measures, measureName); }
    clearResourceTimings() {}
    setResourceTimingBufferSize() {}
    // Chrome's non-standard heap figures: the agent's JS heap (shared by
    // its realms), with the runtime's heap limit.
    get memory() {
      const used = N.jsHeapBytes();
      return {usedJSHeapSize: used, totalJSHeapSize: used, jsHeapSizeLimit: 4294967296};
    }
    get timing() { return legacyTiming; }
    get navigation() { return legacyNavigation; }
    toJSON() { return {timeOrigin, timing: legacyTiming, navigation: legacyNavigation}; }
  }
  // Legacy PerformanceTiming (absolute times) and PerformanceNavigation.
  const legacyTiming = Object.create(null);
  for (const key of ['navigationStart', ...NAVIGATION_TIMES.filter(key => key !== 'workerStart')]) {
    Object.defineProperty(legacyTiming, key, {get() {
      const time = key === 'navigationStart' ? 0 : navigationTimes[key];
      return time === undefined && key.startsWith('dom') || time === undefined && key.startsWith('load') ? 0 : Math.round(timeOrigin + (time ?? 0));
    }, enumerable: true});
  }
  Object.defineProperty(legacyTiming, 'toJSON', {value() { return Object.fromEntries(Object.keys(legacyTiming).map(key => [key, legacyTiming[key]])); }});
  const legacyNavigation = Object.freeze({type: 0, redirectCount: 0, toJSON() { return {type: 0, redirectCount: 0}; }});
  const performance = Object.create(Performance.prototype);
  for (const constructor of [PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceNavigationTiming,
    PerformancePaintTiming, PerformanceObserver, PerformanceObserverEntryList, Performance]) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
  }
  Object.assign(globalThis, {PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceNavigationTiming,
    PerformancePaintTiming, PerformanceObserver, PerformanceObserverEntryList, Performance});
  Object.defineProperty(globalThis, 'performance', {value: performance, enumerable: true, configurable: true, writable: true});
