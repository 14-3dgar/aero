  // WHATWG Streams: ReadableStream (default and byte sources, default and
  // BYOB readers, tee, pipes, async iteration, from), WritableStream,
  // TransformStream, the queuing strategies and the text encoding streams.
  // A compact implementation of the standard's algorithms: byte streams
  // queue their chunks like default streams and a BYOB read copies from that
  // queue (no transfer of the caller's buffer, no byobRequest).
  // Reference: https://streams.spec.whatwg.org/.
  const readableStates = K.table('readableStreams');
  const writableStates = K.table('writableStreams');
  const streamReaderStates = K.table('streamReaders');
  const writerStates = K.table('streamWriters');
  const streamControllers = K.table('streamControllers');
  const brand = (table, object) => {
    const state = table.get(object);
    if (!state) throw new TypeError('Illegal invocation');
    return state;
  };
  const deferred = () => {
    let resolve, reject;
    const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
    return {promise, resolve, reject};
  };
  const handled = promise => { promise.catch(() => {}); return promise; };
  // Calls an underlying source or sink method; a throw becomes a rejection.
  const promiseCall = (method, self, ...args) => {
    if (method === undefined) return Promise.resolve();
    try { return Promise.resolve(Reflect.apply(method, self, args)); } catch (error) { return Promise.reject(error); }
  };
  const sourceMethod = (object, name) => {
    const value = object?.[name];
    if (value === undefined || value === null) return undefined;
    if (typeof value !== 'function') throw new TypeError(`${name} must be a function`);
    return value;
  };
  const highWaterMark = (strategy, fallback) => {
    const value = strategy?.highWaterMark;
    if (value === undefined) return fallback;
    const number = Number(value);
    if (Number.isNaN(number) || number < 0) throw new RangeError('highWaterMark must be a non-negative number');
    return number;
  };
  const sizeAlgorithm = strategy => {
    const size = strategy?.size;
    if (size === undefined) return () => 1;
    if (typeof size !== 'function') throw new TypeError('size must be a function');
    return chunk => size(chunk);
  };
  const iterResult = (value, done) => ({value, done});

  // ReadableStream internals. A controller record:
  // {stream, queue: [{chunk, size}], total, hwm, size, started, closeRequested,
  //  pulling, pullAgain, pull, cancel, bytes}.
  const readableDesiredSize = c => {
    const state = c.stream.state;
    if (state === 'errored') return null;
    if (state === 'closed') return 0;
    return c.hwm - c.total;
  };
  const pendingReads = stream => stream.reader === null ? 0 : stream.reader.requests.length;
  const shouldPull = c => {
    if (c.stream.state !== 'readable' || c.closeRequested || !c.started) return false;
    if (pendingReads(c.stream) > 0) return true;
    return readableDesiredSize(c) > 0;
  };
  const pullIfNeeded = c => {
    if (!shouldPull(c)) return;
    if (c.pulling) { c.pullAgain = true; return; }
    c.pulling = true;
    c.pull().then(() => {
      c.pulling = false;
      if (c.pullAgain) { c.pullAgain = false; pullIfNeeded(c); }
    }, error => readableError(c, error));
  };
  const closeReadable = stream => {
    stream.state = 'closed';
    const reader = stream.reader;
    if (reader === null) return;
    for (const request of reader.requests.splice(0)) request.close();
    reader.closed.resolve();
  };
  const readableError = (c, error) => {
    const stream = c.stream;
    if (stream.state !== 'readable') return;
    c.queue.length = 0; c.total = 0;
    stream.state = 'errored';
    stream.storedError = error;
    const reader = stream.reader;
    if (reader === null) return;
    for (const request of reader.requests.splice(0)) request.error(error);
    reader.closed.reject(error);
  };
  const readableClose = c => {
    if (c.closeRequested || c.stream.state !== 'readable') throw new TypeError('The stream is not readable');
    c.closeRequested = true;
    if (c.queue.length === 0) closeReadable(c.stream);
  };
  const readableEnqueue = (c, chunk) => {
    if (c.closeRequested || c.stream.state !== 'readable') throw new TypeError('The stream is not readable');
    const reader = c.stream.reader;
    if (reader !== null && reader.requests.length > 0 && c.queue.length === 0) {
      reader.requests.shift().chunk(chunk);
    } else {
      let size;
      try {
        size = c.size(chunk);
        if (!(size >= 0) || size === Infinity) throw new RangeError('A chunk size must be a finite, non-negative number');
      } catch (error) { readableError(c, error); throw error; }
      c.queue.push({chunk, size});
      c.total += size;
    }
    pullIfNeeded(c);
  };
  // One read request against the queue: {chunk(value), close(), error(e)}.
  const readFrom = (stream, request) => {
    stream.disturbed = true;
    if (stream.state === 'closed') return request.close();
    if (stream.state === 'errored') return request.error(stream.storedError);
    const c = stream.controller;
    if (c.queue.length > 0) {
      const {chunk, size} = c.queue.shift();
      c.total -= size;
      if (c.closeRequested && c.queue.length === 0) closeReadable(stream);
      else pullIfNeeded(c);
      request.chunk(chunk);
    } else {
      stream.reader.requests.push(request);
      pullIfNeeded(c);
    }
  };
  const cancelReadable = (stream, reason) => {
    stream.disturbed = true;
    if (stream.state === 'closed') return Promise.resolve();
    if (stream.state === 'errored') return Promise.reject(stream.storedError);
    closeReadable(stream);
    const c = stream.controller;
    c.queue.length = 0; c.total = 0;
    return c.cancel(reason).then(() => undefined);
  };
  class ReadableStreamDefaultController {
    constructor() { throw new TypeError('Illegal constructor'); }
    get desiredSize() { return readableDesiredSize(brand(streamControllers, this)); }
    close() { readableClose(brand(streamControllers, this)); }
    enqueue(chunk = undefined) { readableEnqueue(brand(streamControllers, this), chunk); }
    error(error = undefined) { readableError(brand(streamControllers, this), error); }
  }
  class ReadableByteStreamController {
    constructor() { throw new TypeError('Illegal constructor'); }
    get byobRequest() { brand(streamControllers, this); return null; }
    get desiredSize() { return readableDesiredSize(brand(streamControllers, this)); }
    close() { readableClose(brand(streamControllers, this)); }
    enqueue(chunk) {
      const c = brand(streamControllers, this);
      if (!ArrayBuffer.isView(chunk)) throw new TypeError('enqueue() needs an ArrayBufferView');
      if (chunk.byteLength === 0) throw new TypeError('enqueue() needs a non-empty view');
      readableEnqueue(c, new Uint8Array(chunk.buffer.slice(chunk.byteOffset, chunk.byteOffset + chunk.byteLength)));
    }
    error(error = undefined) { readableError(brand(streamControllers, this), error); }
  }
  const newReaderRecord = stream => {
    const closed = deferred();
    handled(closed.promise);
    const record = {stream, requests: [], closed};
    if (stream.state === 'closed') closed.resolve();
    else if (stream.state === 'errored') closed.reject(stream.storedError);
    stream.reader = record;
    return record;
  };
  const releaseReader = record => {
    const stream = record.stream;
    if (stream === null) return;
    const error = new TypeError('The reader was released');
    for (const request of record.requests.splice(0)) request.error(error);
    if (stream.state === 'readable') record.closed.reject(error);
    else { record.closed = deferred(); handled(record.closed.promise); record.closed.reject(error); }
    stream.reader = null;
    record.stream = null;
  };
  const acquireReader = (stream, prototype) => {
    if (stream.reader !== null) throw new TypeError('The stream is locked to a reader');
    const reader = Object.create(prototype);
    streamReaderStates.set(reader, newReaderRecord(stream));
    return reader;
  };
  class ReadableStreamDefaultReader {
    constructor(stream) {
      const record = brand(readableStates, stream);
      if (record.reader !== null) throw new TypeError('The stream is locked to a reader');
      streamReaderStates.set(this, newReaderRecord(record));
    }
    get closed() { return brand(streamReaderStates, this).closed.promise; }
    read() {
      const record = brand(streamReaderStates, this);
      if (record.stream === null) return Promise.reject(new TypeError('The reader was released'));
      const {promise, resolve, reject} = deferred();
      readFrom(record.stream, {chunk: value => resolve(iterResult(value, false)), close: () => resolve(iterResult(undefined, true)), error: reject});
      return promise;
    }
    releaseLock() { releaseReader(brand(streamReaderStates, this)); }
    cancel(reason = undefined) {
      const record = brand(streamReaderStates, this);
      if (record.stream === null) return Promise.reject(new TypeError('The reader was released'));
      return cancelReadable(record.stream, reason);
    }
  }
  class ReadableStreamBYOBReader {
    constructor(stream) {
      const record = brand(readableStates, stream);
      if (!record.controller.bytes) throw new TypeError('A BYOB reader needs a byte stream');
      if (record.reader !== null) throw new TypeError('The stream is locked to a reader');
      streamReaderStates.set(this, newReaderRecord(record));
    }
    get closed() { return brand(streamReaderStates, this).closed.promise; }
    read(view, options = {}) {
      const record = brand(streamReaderStates, this);
      if (!ArrayBuffer.isView(view) || view.byteLength === 0) return Promise.reject(new TypeError('read() needs a non-empty ArrayBufferView'));
      if (record.stream === null) return Promise.reject(new TypeError('The reader was released'));
      const Kind = view.constructor, unit = view.BYTES_PER_ELEMENT ?? 1;
      const empty = () => new Kind(view.buffer, view.byteOffset, 0);
      const {promise, resolve, reject} = deferred();
      const c = record.stream.controller;
      readFrom(record.stream, {
        chunk: bytes => {
          // Whole elements that fit; the rest of the chunk stays queued.
          const take = Math.min(bytes.byteLength, view.byteLength) - Math.min(bytes.byteLength, view.byteLength) % unit;
          new Uint8Array(view.buffer, view.byteOffset, take).set(bytes.subarray(0, take));
          if (take < bytes.byteLength) {
            const rest = bytes.slice(take);
            c.queue.unshift({chunk: rest, size: rest.byteLength});
            c.total += rest.byteLength;
            if (record.stream.state === 'closed') record.stream.state = 'readable';
          }
          resolve(iterResult(new Kind(view.buffer, view.byteOffset, take / unit), false));
        },
        close: () => resolve(iterResult(empty(), true)),
        error: reject,
      });
      return promise;
    }
    releaseLock() { releaseReader(brand(streamReaderStates, this)); }
    cancel(reason = undefined) {
      const record = brand(streamReaderStates, this);
      if (record.stream === null) return Promise.reject(new TypeError('The reader was released'));
      return cancelReadable(record.stream, reason);
    }
  }
  // A readable stream record with its controller, from pull/cancel
  // algorithms; `start` runs at once with the controller object.
  const setUpReadable = (stream, {start, pull, cancel, hwm, size, bytes}) => {
    const record = {state: 'readable', reader: null, storedError: undefined, disturbed: false, controller: null};
    const controller = Object.create((bytes ? ReadableByteStreamController : ReadableStreamDefaultController).prototype);
    const c = {stream: record, queue: [], total: 0, hwm, size: bytes ? chunk => chunk.byteLength : size, started: false,
      closeRequested: false, pulling: false, pullAgain: false, bytes,
      pull: () => pull(controller), cancel: reason => cancel(reason)};
    record.controller = c;
    readableStates.set(stream, record);
    streamControllers.set(controller, c);
    let started;
    try { started = Promise.resolve(start(controller)); } catch (error) { started = Promise.reject(error); }
    started.then(() => { c.started = true; pullIfNeeded(c); }, error => readableError(c, error));
    return record;
  };
  const isReadable = value => readableStates.has(value);
  const readAll = stream => {
    const reader = acquireReader(brand(readableStates, stream), ReadableStreamDefaultReader.prototype);
    const chunks = [];
    const step = () => reader.read().then(({value, done}) => {
      if (done) return chunks;
      chunks.push(value);
      return step();
    });
    return step();
  };
  class ReadableStream {
    constructor(source = undefined, strategy = {}) {
      if (source === null) throw new TypeError('The underlying source cannot be null');
      source = source ?? {};
      const type = source.type === undefined ? undefined : String(source.type);
      if (type !== undefined && type !== 'bytes') throw new TypeError(`Invalid stream type '${type}'`);
      const bytes = type === 'bytes';
      if (bytes && strategy?.size !== undefined) throw new RangeError('A byte stream has no size strategy');
      const start = sourceMethod(source, 'start'), pull = sourceMethod(source, 'pull'), cancel = sourceMethod(source, 'cancel');
      setUpReadable(this, {
        start: controller => start === undefined ? undefined : Reflect.apply(start, source, [controller]),
        pull: controller => promiseCall(pull, source, controller),
        cancel: reason => promiseCall(cancel, source, reason),
        hwm: highWaterMark(strategy, bytes ? 0 : 1), size: sizeAlgorithm(strategy), bytes,
      });
    }
    get locked() { return brand(readableStates, this).reader !== null; }
    cancel(reason = undefined) {
      const record = brand(readableStates, this);
      if (record.reader !== null) return Promise.reject(new TypeError('The stream is locked to a reader'));
      return cancelReadable(record, reason);
    }
    getReader(options = {}) {
      const record = brand(readableStates, this);
      const mode = options?.mode;
      if (mode === undefined) return acquireReader(record, ReadableStreamDefaultReader.prototype);
      if (String(mode) !== 'byob') throw new TypeError(`Invalid reader mode '${mode}'`);
      if (!record.controller.bytes) throw new TypeError('A BYOB reader needs a byte stream');
      return acquireReader(record, ReadableStreamBYOBReader.prototype);
    }
    tee() {
      const record = brand(readableStates, this);
      const reader = acquireReader(record, ReadableStreamDefaultReader.prototype);
      const branches = [], reasons = [undefined, undefined], canceled = [false, false];
      const cancelled = deferred();
      let reading = false;
      const pull = () => {
        if (reading) return Promise.resolve();
        reading = true;
        reader.read().then(({value, done}) => {
          reading = false;
          for (let i = 0; i < 2; i++) {
            if (canceled[i]) continue;
            const c = readableStates.get(branches[i]).controller;
            if (done) { if (!c.closeRequested) readableClose(c); } else readableEnqueue(c, value);
          }
          if (done) cancelled.resolve();
        }, error => {
          reading = false;
          for (const branch of branches) readableError(readableStates.get(branch).controller, error);
        });
        return Promise.resolve();
      };
      const cancelBranch = index => reason => {
        canceled[index] = true;
        reasons[index] = reason;
        if (canceled[0] && canceled[1]) cancelled.resolve(cancelReadable(record, reasons));
        return cancelled.promise;
      };
      for (let i = 0; i < 2; i++) {
        const branch = Object.create(ReadableStream.prototype);
        setUpReadable(branch, {start: () => undefined, pull, cancel: cancelBranch(i), hwm: 1, size: () => 1, bytes: record.controller.bytes});
        branches.push(branch);
      }
      reader.closed.catch(error => { for (const branch of branches) readableError(readableStates.get(branch).controller, error); });
      return branches;
    }
    pipeTo(destination, options = {}) {
      const source = brand(readableStates, this);
      if (!writableStates.has(destination)) return Promise.reject(new TypeError('pipeTo() needs a WritableStream'));
      const preventClose = !!options?.preventClose, preventAbort = !!options?.preventAbort, preventCancel = !!options?.preventCancel;
      const signal = options?.signal;
      if (source.reader !== null) return Promise.reject(new TypeError('The stream is locked to a reader'));
      if (writableStates.get(destination).writer !== null) return Promise.reject(new TypeError('The destination is locked to a writer'));
      const reader = acquireReader(source, ReadableStreamDefaultReader.prototype);
      const writer = destination.getWriter();
      source.disturbed = true;
      const {promise, resolve, reject} = deferred();
      let finished = false;
      const finish = (error, failed) => {
        if (finished) return;
        finished = true;
        releaseWriter(writerStates.get(writer));
        releaseReader(streamReaderStates.get(reader));
        if (failed) reject(error); else resolve();
      };
      const onAbort = () => {
        const reason = signal.reason;
        const work = [];
        if (!preventAbort) work.push(writer.abort(reason));
        if (!preventCancel) work.push(reader.cancel(reason));
        Promise.all(work).then(() => finish(reason, true), error => finish(error, true));
      };
      if (signal !== undefined && signal !== null) {
        if (signal.aborted) { onAbort(); return promise; }
        signal.addEventListener('abort', onAbort, {once: true});
      }
      const step = () => {
        if (finished) return;
        writer.ready.then(() => reader.read()).then(({value, done}) => {
          if (finished) return;
          if (done) {
            if (preventClose) finish();
            else writer.close().then(() => finish(), error => finish(error, true));
            return;
          }
          handled(writer.write(value));
          step();
        }, error => {
          if (finished) return;
          // The source errored (or the destination did, rejecting ready).
          if (source.state === 'errored') {
            if (preventAbort) finish(error, true);
            else writer.abort(error).then(() => finish(error, true), () => finish(error, true));
          } else if (preventCancel) finish(error, true);
          else reader.cancel(error).then(() => finish(error, true), () => finish(error, true));
        });
      };
      step();
      return promise;
    }
    pipeThrough(transform, options = {}) {
      brand(readableStates, this);
      const {readable, writable} = transform ?? {};
      if (!isReadable(readable) || !writableStates.has(writable)) throw new TypeError('pipeThrough() needs a {readable, writable} pair');
      handled(this.pipeTo(writable, options));
      return readable;
    }
    values(options = {}) {
      const reader = this.getReader();
      const preventCancel = !!options?.preventCancel;
      const iterator = Object.create(asyncIteratorPrototype);
      streamIteratorStates.set(iterator, {reader, preventCancel, done: false});
      return iterator;
    }
    [Symbol.asyncIterator](options = {}) { return this.values(options); }
    static from(asyncIterable) {
      if (isReadable(asyncIterable)) return asyncIterable;
      const getIterator = asyncIterable?.[Symbol.asyncIterator] ?? asyncIterable?.[Symbol.iterator];
      if (typeof getIterator !== 'function') throw new TypeError('ReadableStream.from() needs an iterable');
      const iterator = Reflect.apply(getIterator, asyncIterable, []);
      return new ReadableStream({
        pull(controller) {
          return Promise.resolve(iterator.next()).then(step => Promise.resolve(step.value).then(value => {
            if (step.done) controller.close(); else controller.enqueue(value);
          }));
        },
        cancel(reason) { return typeof iterator.return === 'function' ? Promise.resolve(iterator.return(reason)).then(() => undefined) : undefined; },
      }, {highWaterMark: 0});
    }
  }
  const streamIteratorStates = K.table('streamIterators');
  // %AsyncIteratorPrototype%, the prototype of async generator prototypes.
  const asyncIteratorPrototype = Object.create(Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}).prototype));
  Object.defineProperties(asyncIteratorPrototype, {
    next: {value: function next() {
      const state = brand(streamIteratorStates, this);
      if (state.done) return Promise.resolve(iterResult(undefined, true));
      return state.reader.read().then(step => {
        if (step.done) { state.done = true; state.reader.releaseLock(); }
        return step;
      }, error => { state.done = true; state.reader.releaseLock(); throw error; });
    }, writable: true, configurable: true},
    return: {value: function (value) {
      const state = brand(streamIteratorStates, this);
      if (state.done) return Promise.resolve(iterResult(value, true));
      state.done = true;
      const reader = state.reader;
      const cancel = state.preventCancel ? Promise.resolve() : reader.cancel(value);
      reader.releaseLock();
      return cancel.then(() => iterResult(value, true));
    }, writable: true, configurable: true},
    [Symbol.toStringTag]: {value: 'ReadableStream AsyncIterator', configurable: true},
  });

  // WritableStream internals. A record: {state: writable|errored|closed,
  // writer, storedError, queue: [{chunk, size, done}], total, hwm, size,
  // started, inFlight, closeRequested, close: deferred|null, sink, signal}.
  const writableDesiredSize = record => record.state === 'errored' ? null : record.state === 'closed' ? 0 : record.hwm - record.total;
  const updateBackpressure = record => {
    const writer = record.writer;
    if (writer === null || record.state !== 'writable') return;
    const pressure = !record.closeRequested && writableDesiredSize(record) <= 0;
    if (pressure && writer.readySettled) { writer.ready = deferred(); handled(writer.ready.promise); writer.readySettled = false; }
    else if (!pressure && !writer.readySettled) { writer.ready.resolve(); writer.readySettled = true; }
  };
  const writableErrored = (record, error) => {
    if (record.state === 'errored' || record.state === 'closed') return;
    record.state = 'errored';
    record.storedError = error;
    for (const request of record.queue.splice(0)) request.done.reject(error);
    record.total = 0;
    if (record.close !== null) { record.close.reject(error); record.close = null; }
    const writer = record.writer;
    if (writer !== null) {
      if (writer.readySettled) { writer.ready = deferred(); handled(writer.ready.promise); }
      writer.ready.reject(error);
      writer.readySettled = true;
      writer.closed.reject(error);
    }
  };
  const advanceWritable = record => {
    if (!record.started || record.inFlight || record.state !== 'writable') return;
    if (record.queue.length === 0) {
      if (!record.closeRequested) return;
      record.inFlight = true;
      record.sink.close().then(() => {
        record.inFlight = false;
        if (record.state !== 'writable') return;
        record.state = 'closed';
        record.close?.resolve();
        record.close = null;
        record.writer?.closed.resolve();
      }, error => { record.inFlight = false; writableErrored(record, error); });
      return;
    }
    const request = record.queue[0];
    record.inFlight = true;
    record.sink.write(request.chunk).then(() => {
      record.inFlight = false;
      if (record.state !== 'writable') return;
      record.queue.shift();
      record.total -= request.size;
      request.done.resolve();
      updateBackpressure(record);
      advanceWritable(record);
    }, error => { record.inFlight = false; writableErrored(record, error); });
  };
  const writeTo = (record, chunk) => {
    if (record.state === 'errored') return Promise.reject(record.storedError);
    if (record.state === 'closed' || record.closeRequested) return Promise.reject(new TypeError('The stream is closing or closed'));
    let size;
    try {
      size = record.size(chunk);
      if (!(size >= 0) || size === Infinity) throw new RangeError('A chunk size must be a finite, non-negative number');
    } catch (error) { writableErrored(record, error); return Promise.reject(error); }
    const done = deferred();
    record.queue.push({chunk, size, done});
    record.total += size;
    updateBackpressure(record);
    advanceWritable(record);
    return done.promise;
  };
  const closeWritable = record => {
    if (record.state === 'errored') return Promise.reject(record.storedError);
    if (record.state === 'closed' || record.closeRequested) return Promise.reject(new TypeError('The stream is closing or closed'));
    record.closeRequested = true;
    record.close = deferred();
    if (record.writer !== null && !record.writer.readySettled) { record.writer.ready.resolve(); record.writer.readySettled = true; }
    advanceWritable(record);
    return record.close.promise;
  };
  const abortWritable = (record, reason) => {
    if (record.state === 'closed' || record.state === 'errored') return Promise.resolve();
    record.abortController.abort(reason);
    writableErrored(record, reason);
    return record.sink.abort(reason).then(() => undefined);
  };
  const releaseWriter = writer => {
    const record = writer.stream;
    if (record === null) return;
    const error = new TypeError('The writer was released');
    if (writer.readySettled) { writer.ready = deferred(); handled(writer.ready.promise); }
    writer.ready.reject(error);
    writer.readySettled = true;
    writer.closed = deferred(); handled(writer.closed.promise); writer.closed.reject(error);
    record.writer = null;
    writer.stream = null;
  };
  class WritableStreamDefaultController {
    constructor() { throw new TypeError('Illegal constructor'); }
    get signal() { return brand(streamControllers, this).abortController.signal; }
    error(error = undefined) {
      const record = brand(streamControllers, this);
      if (record.state === 'writable') writableErrored(record, error);
    }
  }
  class WritableStreamDefaultWriter {
    constructor(stream) {
      const record = brand(writableStates, stream);
      if (record.writer !== null) throw new TypeError('The stream is locked to a writer');
      const writer = {stream: record, ready: deferred(), readySettled: false, closed: deferred()};
      handled(writer.ready.promise); handled(writer.closed.promise);
      if (record.state === 'errored') { writer.ready.reject(record.storedError); writer.closed.reject(record.storedError); writer.readySettled = true; }
      else if (record.state === 'closed') { writer.ready.resolve(); writer.closed.resolve(); writer.readySettled = true; }
      record.writer = writer;
      writerStates.set(this, writer);
      if (record.state === 'writable') {
        writer.readySettled = true; writer.ready.resolve();
        updateBackpressure(record);
      }
    }
    get closed() { return brand(writerStates, this).closed.promise; }
    get ready() { return brand(writerStates, this).ready.promise; }
    get desiredSize() {
      const writer = brand(writerStates, this);
      if (writer.stream === null) throw new TypeError('The writer was released');
      return writableDesiredSize(writer.stream);
    }
    write(chunk = undefined) {
      const writer = brand(writerStates, this);
      if (writer.stream === null) return Promise.reject(new TypeError('The writer was released'));
      return writeTo(writer.stream, chunk);
    }
    close() {
      const writer = brand(writerStates, this);
      if (writer.stream === null) return Promise.reject(new TypeError('The writer was released'));
      return closeWritable(writer.stream);
    }
    abort(reason = undefined) {
      const writer = brand(writerStates, this);
      if (writer.stream === null) return Promise.reject(new TypeError('The writer was released'));
      return abortWritable(writer.stream, reason);
    }
    releaseLock() { releaseWriter(brand(writerStates, this)); }
  }
  const setUpWritable = (stream, {start, write, close, abort, hwm, size}) => {
    const controller = Object.create(WritableStreamDefaultController.prototype);
    const record = {state: 'writable', writer: null, storedError: undefined, queue: [], total: 0, hwm, size,
      started: false, inFlight: false, closeRequested: false, close: null, abortController: new AbortController(),
      sink: {write: chunk => write(chunk, controller), close: () => close(), abort: reason => abort(reason)}};
    writableStates.set(stream, record);
    streamControllers.set(controller, record);
    let started;
    try { started = Promise.resolve(start(controller)); } catch (error) { started = Promise.reject(error); }
    started.then(() => { record.started = true; advanceWritable(record); }, error => { record.started = true; writableErrored(record, error); });
    return record;
  };
  class WritableStream {
    constructor(sink = undefined, strategy = {}) {
      if (sink === null) throw new TypeError('The underlying sink cannot be null');
      sink = sink ?? {};
      if (sink.type !== undefined) throw new RangeError('Invalid sink type');
      const start = sourceMethod(sink, 'start'), write = sourceMethod(sink, 'write'), close = sourceMethod(sink, 'close'), abort = sourceMethod(sink, 'abort');
      setUpWritable(this, {
        start: controller => start === undefined ? undefined : Reflect.apply(start, sink, [controller]),
        write: (chunk, controller) => promiseCall(write, sink, chunk, controller),
        close: () => promiseCall(close, sink),
        abort: reason => promiseCall(abort, sink, reason),
        hwm: highWaterMark(strategy, 1), size: sizeAlgorithm(strategy),
      });
    }
    get locked() { return brand(writableStates, this).writer !== null; }
    getWriter() { return new WritableStreamDefaultWriter(this); }
    close() {
      const record = brand(writableStates, this);
      if (record.writer !== null) return Promise.reject(new TypeError('The stream is locked to a writer'));
      return closeWritable(record);
    }
    abort(reason = undefined) {
      const record = brand(writableStates, this);
      if (record.writer !== null) return Promise.reject(new TypeError('The stream is locked to a writer'));
      return abortWritable(record, reason);
    }
  }

  // TransformStream: a writable side whose writes run transform() and a
  // readable side the transformer enqueues to; writes wait while the
  // readable side has no room (backpressure).
  const transformControllers = K.table('transformControllers');
  class TransformStreamDefaultController {
    constructor() { throw new TypeError('Illegal constructor'); }
    get desiredSize() { return readableDesiredSize(brand(transformControllers, this).readable); }
    enqueue(chunk = undefined) {
      const t = brand(transformControllers, this);
      readableEnqueue(t.readable, chunk);
      if (readableDesiredSize(t.readable) <= 0) t.backpressure();
    }
    error(reason = undefined) { brand(transformControllers, this).fail(reason); }
    terminate() {
      const t = brand(transformControllers, this);
      if (!t.readable.closeRequested && t.readable.stream.state === 'readable') readableClose(t.readable);
      t.fail(new TypeError('The transform stream was terminated'), true);
    }
  }
  class TransformStream {
    #readable; #writable;
    constructor(transformer = undefined, writableStrategy = {}, readableStrategy = {}) {
      if (transformer === null) throw new TypeError('The transformer cannot be null');
      transformer = transformer ?? {};
      if (transformer.readableType !== undefined || transformer.writableType !== undefined) throw new RangeError('Invalid stream type');
      const start = sourceMethod(transformer, 'start'), transform = sourceMethod(transformer, 'transform');
      const flush = sourceMethod(transformer, 'flush'), cancel = sourceMethod(transformer, 'cancel');
      const controller = Object.create(TransformStreamDefaultController.prototype);
      let pressure = deferred(), pressured = true;
      const t = {
        readable: null, writable: null,
        backpressure() { if (!pressured) { pressure = deferred(); pressured = true; } },
        relieve() { if (pressured) { pressured = false; pressure.resolve(); } },
        fail(reason, readableClosed = false) {
          if (!readableClosed) readableError(t.readable, reason);
          if (t.writable.state === 'writable') writableErrored(t.writable, reason);
          t.relieve();
        },
      };
      transformControllers.set(controller, t);
      const started = deferred();
      const readable = Object.create(ReadableStream.prototype);
      t.readable = setUpReadable(readable, {
        start: () => started.promise,
        pull: () => { t.relieve(); return Promise.resolve(); },
        cancel: reason => promiseCall(cancel, transformer, reason).then(() => {
          if (t.writable.state === 'writable') writableErrored(t.writable, reason);
          t.relieve();
        }),
        hwm: highWaterMark(readableStrategy, 0), size: sizeAlgorithm(readableStrategy), bytes: false,
      }).controller;
      const writable = Object.create(WritableStream.prototype);
      t.writable = setUpWritable(writable, {
        start: () => started.promise,
        write: chunk => pressure.promise.then(() => {
          if (t.writable.state !== 'writable') throw t.writable.storedError;
          if (transform === undefined) { controller.enqueue(chunk); return undefined; }
          return promiseCall(transform, transformer, chunk, controller);
        }).catch(error => { t.fail(error); throw error; }),
        close: () => promiseCall(flush, transformer, controller).then(() => {
          if (t.readable.stream.state === 'readable' && !t.readable.closeRequested) readableClose(t.readable);
        }, error => { t.fail(error); throw error; }),
        abort: reason => promiseCall(cancel, transformer, reason).then(() => { readableError(t.readable, reason); t.relieve(); }),
        hwm: highWaterMark(writableStrategy, 1), size: sizeAlgorithm(writableStrategy),
      });
      // Backpressure starts set: the readable side has no room yet.
      if (readableDesiredSize(t.readable) > 0) t.relieve();
      this.#readable = readable;
      this.#writable = writable;
      let startResult;
      try { startResult = start === undefined ? undefined : Reflect.apply(start, transformer, [controller]); } catch (error) { started.reject(error); return; }
      started.resolve(startResult);
    }
    get readable() { return this.#readable; }
    get writable() { return this.#writable; }
  }

  class CountQueuingStrategy {
    #highWaterMark;
    constructor(init) { this.#highWaterMark = Number(init?.highWaterMark); }
    get highWaterMark() { return this.#highWaterMark; }
    get size() { return function size() { return 1; }; }
  }
  class ByteLengthQueuingStrategy {
    #highWaterMark;
    constructor(init) { this.#highWaterMark = Number(init?.highWaterMark); }
    get highWaterMark() { return this.#highWaterMark; }
    get size() { return function size(chunk) { return chunk.byteLength; }; }
  }
  class TextEncoderStream {
    #transform;
    constructor() {
      const encoder = new TextEncoder();
      let pending = '';
      this.#transform = new TransformStream({
        transform(chunk, controller) {
          let text = pending + String(chunk);
          pending = '';
          // A trailing lead surrogate waits for its pair in the next chunk.
          const last = text.charCodeAt(text.length - 1);
          if (last >= 0xD800 && last <= 0xDBFF) { pending = text.slice(-1); text = text.slice(0, -1); }
          if (text) controller.enqueue(encoder.encode(text));
        },
        flush(controller) { if (pending) controller.enqueue(encoder.encode(pending)); },
      });
    }
    get encoding() { return 'utf-8'; }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  class TextDecoderStream {
    #transform; #decoder;
    constructor(label = 'utf-8', options = {}) {
      const decoder = new TextDecoder(label, options);
      this.#decoder = decoder;
      this.#transform = new TransformStream({
        transform(chunk, controller) {
          const text = decoder.decode(chunk, {stream: true});
          if (text) controller.enqueue(text);
        },
        flush(controller) {
          const text = decoder.decode();
          if (text) controller.enqueue(text);
        },
      });
    }
    get encoding() { return this.#decoder.encoding; }
    get fatal() { return this.#decoder.fatal; }
    get ignoreBOM() { return this.#decoder.ignoreBOM; }
    get readable() { return this.#transform.readable; }
    get writable() { return this.#transform.writable; }
  }
  const streamInterfaces = {ReadableStream, ReadableStreamDefaultReader, ReadableStreamBYOBReader,
    ReadableStreamDefaultController, ReadableByteStreamController, WritableStream, WritableStreamDefaultWriter,
    WritableStreamDefaultController, TransformStream, TransformStreamDefaultController, CountQueuingStrategy,
    ByteLengthQueuingStrategy, TextEncoderStream, TextDecoderStream};
  for (const [name, constructor] of Object.entries(streamInterfaces)) {
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: name, configurable: true});
    Object.defineProperty(globalThis, name, {value: constructor, writable: true, configurable: true});
  }
