// Native queues include parser changes and transient detached-subtree observers.
// Promise intrinsics are captured so page changes cannot replace delivery jobs.
// Identities, the observer map and the pending delivery are the agent's
// (kernel), so one microtask notifies the observers of every realm.
const observerSlots = K.table('observers'), observerObjects = K.observers.objects;
const recordSlots = K.table('mutationRecords');
const observerApply = Reflect.apply, observerString = String, observerFrom = Array.from;
const observerThen = Promise.prototype.then, observerPromise = Promise.resolve();
Object.defineProperty(observerPromise, 'constructor', {value: undefined});
const observerDOMString = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert a symbol to DOMString');
  return observerString(value);
};
const observerState = K.observers;
const observerSlot = (slots, object) => {
  const value = slots.get(object);
  if (!value) throw new TypeError('Illegal invocation');
  return value;
};
const observerNodeList = handles => makeCollection(() => handles);
class MutationRecord {
  constructor() { throw new TypeError('Illegal constructor'); }
}
for (const key of ['type', 'target', 'addedNodes', 'removedNodes', 'previousSibling',
    'nextSibling', 'attributeName', 'attributeNamespace', 'oldValue']) {
  Object.defineProperty(MutationRecord.prototype, key, {
    get() { return observerSlot(recordSlots, this)[key]; }, enumerable: true, configurable: true
  });
}
const observerRecord = data => {
  const record = Object.create(MutationRecord.prototype);
  data.target = wrap(data.target);
  data.previousSibling = wrap(data.previousSibling);
  data.nextSibling = wrap(data.nextSibling);
  data.addedNodes = observerNodeList(data.addedNodes);
  data.removedNodes = observerNodeList(data.removedNodes);
  recordSlots.set(record, data);
  return record;
};
const observerOptions = options => {
  if (options != null && typeof options !== 'object' && typeof options !== 'function')
    throw new TypeError('options must be a dictionary');
  options ??= {};
  // WebIDL dictionary members are accessed in lexicographic order.
  const filter = options.attributeFilter;
  let attributeFilter = null;
  if (filter !== undefined) {
    if (filter === null || (typeof filter !== 'object' && typeof filter !== 'function'))
      throw new TypeError('attributeFilter must be an iterable object');
    const method = filter[Symbol.iterator];
    if (typeof method !== 'function') throw new TypeError('attributeFilter must be iterable');
    const iterator = observerApply(method, filter, []);
    attributeFilter = observerFrom({[Symbol.iterator]() { return iterator; }}, observerDOMString);
  }
  const attrOld = options.attributeOldValue;
  const attr = options.attributes;
  const char = options.characterData;
  const charOld = options.characterDataOldValue;
  const childList = Boolean(options.childList), subtree = Boolean(options.subtree);
  const attributes = attr === undefined ? attrOld !== undefined || filter !== undefined : Boolean(attr);
  const characterData = char === undefined ? charOld !== undefined : Boolean(char);
  const attributeOldValue = Boolean(attrOld), characterDataOldValue = Boolean(charOld);
  if (!childList && !attributes && !characterData)
    throw new TypeError('at least one mutation type must be observed');
  if (!attributes && (attributeOldValue || filter !== undefined) || !characterData && characterDataOldValue)
    throw new TypeError('inconsistent mutation observer options');
  return {childList, attributes, characterData, subtree, attributeOldValue, characterDataOldValue, attributeFilter};
};
class MutationObserver {
  constructor(callback) {
    if (typeof callback !== 'function') throw new TypeError('callback must be callable');
    const identity = ++observerState.id;
    // Records are built with the observer's own realm's interfaces.
    observerSlots.set(this, {identity, callback, record: observerRecord});
  }
  // Only observers with registrations are held (their targets would hold
  // them), so observers a page made and dropped are collected.
  observe(target, options) {
    const slot = observerSlot(observerSlots, this), handle = id(target);
    const converted = observerOptions(options);
    call('observe', handle, slot.identity, converted);
    observerObjects.set(slot.identity, this);
  }
  disconnect() {
    const identity = observerSlot(observerSlots, this).identity;
    call('observerDisconnect', 0, identity);
    observerObjects.delete(identity);
  }
  takeRecords() { return call('observerRecords', 0, observerSlot(observerSlots, this).identity).map(observerRecord); }
}
const notifyMutationObservers = () => {
  observerState.scheduled = false;
  const batch = call('observerBatch');
  for (const identity of batch.observers) {
    const observer = observerObjects.get(identity), slot = observerSlots.get(observer);
    const records = call('observerNotify', 0, identity).map(slot ? slot.record : observerRecord);
    if (!slot || !records.length) continue;
    try { observerApply(slot.callback, observer, [records, observer]); }
    catch (error) { reportException(error); }
  }
  for (const handle of batch.slots) fireEvent(wrap(handle), 'slotchange', {bubbles: true});
};
scheduleMutationObservers = () => {
  if (observerState.scheduled) return;
  observerState.scheduled = true;
  observerApply(observerThen, observerPromise, [notifyMutationObservers]);
};
Object.assign(globalThis, {MutationObserver, MutationRecord, NodeList});
Object.defineProperty(globalThis, Symbol.for('aero.observers'), {
  value: Object.freeze({flush() { call('observerCheckpoint'); }})
});
