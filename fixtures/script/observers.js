(() => {
  const assert = (value, message) => { if (!value) throw Error(message); };
  const throws = (fn, message) => { let caught = false; try { fn(); } catch (e) { caught = e instanceof TypeError; } assert(caught, message); };
  const sandbox = document.getElementById('sandbox');
  let unexpected = 0;
  const observer = new MutationObserver(() => ++unexpected);
  throws(() => new MutationObserver({}), 'callback validation');
  for (const options of [undefined, {}, {attributes: false, attributeOldValue: true},
      {attributes: false, attributeFilter: []}, {characterData: false, characterDataOldValue: true},
      {attributeFilter: 'id'}, {attributeFilter: {}}, {attributeFilter: null}]) {
    throws(() => observer.observe(sandbox, options), 'option validation');
  }
  throws(() => observer.observe({}, {childList: true}), 'target validation');
  throws(() => MutationObserver.prototype.takeRecords.call({}), 'observer brand');
  const accesses = [], names = ['attributeFilter', 'attributeOldValue', 'attributes',
    'characterData', 'characterDataOldValue', 'childList', 'subtree'];
  const options = {};
  for (const name of names) Object.defineProperty(options, name, {get() { accesses.push(name); return name === 'childList' ? true : undefined; }});
  observer.observe(sandbox, options);
  assert(accesses.join(',') === names.join(','), 'dictionary conversion order');
  observer.observe(sandbox, {attributeOldValue: false});
  sandbox.setAttribute('data-test', 'one');
  sandbox.setAttribute('data-test', 'one');
  let records = observer.takeRecords();
  assert(records.length === 2 && records.every(r => r.oldValue === null), 'same-value attribute and implied attributes');
  observer.observe(sandbox, {attributeFilter: ['data-test'], attributeOldValue: true});
  sandbox.setAttribute('other', 'ignored'); sandbox.setAttribute('data-test', 'two');
  sandbox.removeAttribute('missing'); sandbox.removeAttribute('data-test');
  records = observer.takeRecords();
  assert(records.length === 2 && records[0].oldValue === 'one' && records[1].oldValue === 'two', 'attribute filter and old values');
  assert(records[0] instanceof MutationRecord && records[0].target === sandbox &&
    records[0].attributeNamespace === null && records[0].attributeName === 'data-test', 'attribute record');
  assert(records[0].addedNodes instanceof NodeList && records[0].addedNodes.item(0) === null, 'empty node list');
  observer.observe(sandbox, {attributeFilter: []}); sandbox.id = 'sandbox';
  assert(observer.takeRecords().length === 0, 'empty filter');
  const text = document.createTextNode('before'); sandbox.appendChild(text);
  observer.observe(text, {characterDataOldValue: true});
  text.data = 'after'; text.nodeValue = 'after';
  records = observer.takeRecords();
  assert(records.length === 2 && records[0].oldValue === 'before' && records[1].oldValue === 'after', 'character data');
  observer.disconnect();
  observer.observe(sandbox, {childList: true, subtree: true, attributes: true});
  observer.observe(text, {characterData: true});
  const first = document.createElement('i'), last = document.createElement('b');
  sandbox.insertBefore(first, text); sandbox.appendChild(last);
  records = observer.takeRecords();
  assert(records.length === 2 && records[0].previousSibling === null && records[0].nextSibling === text &&
    records[1].previousSibling === text && records[1].nextSibling === null, 'insertion sibling snapshots');
  const fragment = document.createDocumentFragment(), a = document.createElement('a'), b = document.createElement('b');
  fragment.appendChild(a); fragment.appendChild(b);
  observer.observe(fragment, {childList: true});
  sandbox.insertBefore(fragment, last);
  records = observer.takeRecords();
  assert(records.length === 2 && records[0].target === fragment && records[0].removedNodes.length === 2 &&
    records[1].target === sandbox && records[1].addedNodes.length === 2 && records[1].previousSibling === text &&
    records[1].nextSibling === last, 'aggregate fragment records');
  const list = records[1].addedNodes, iteration = [];
  list.forEach((node, index, self) => { assert(self === list && node === list[index], 'NodeList callback'); iteration.push(node); });
  assert([...list].length === 2 && list.item(1) === b && iteration[0] === a, 'static node list iteration');
  sandbox.removeChild(b);
  assert(list.length === 2 && list[1] === b, 'node list remains static'); observer.takeRecords();
  const replacement = document.createDocumentFragment(), x = document.createElement('x'), y = document.createElement('y');
  replacement.appendChild(x); replacement.appendChild(y);
  observer.observe(replacement, {childList: true});
  sandbox.replaceChild(replacement, a);
  records = observer.takeRecords();
  assert(records.length === 2 && records[1].removedNodes[0] === a && records[1].addedNodes[0] === x &&
    records[1].addedNodes[1] === y && records[1].previousSibling === text && records[1].nextSibling === last, 'aggregate replacement');
  sandbox.replaceChild(x, x);
  records = observer.takeRecords();
  assert(records.length === 2 && records[0].removedNodes[0] === x && records[1].addedNodes[0] === x &&
    records[1].removedNodes.length === 0, 'same-node replacement adoption');
  sandbox.insertBefore(y, y);
  records = observer.takeRecords();
  assert(records.length === 2 && records[1].addedNodes[0] === y && y.nextSibling === last, 'same-node insertion');
  sandbox.textContent = 'replacement';
  records = observer.takeRecords();
  assert(records.length === 1 && records[0].removedNodes.length === 5 && records[0].addedNodes.length === 1 &&
    records[0].previousSibling === null && records[0].nextSibling === null, 'replace-all record');
  observer.disconnect();
  const child = document.createElement('span'); sandbox.appendChild(child);
  observer.observe(sandbox, {attributes: true, subtree: true});
  observer.observe(child, {attributes: true, attributeOldValue: true});
  child.id = 'old'; observer.takeRecords(); child.id = 'new';
  records = observer.takeRecords();
  assert(records.length === 1 && records[0].oldValue === 'old', 'overlapping registrations deduplicate and merge oldValue');
  observer.disconnect();
  observer.observe(sandbox, {childList: true, attributes: true, subtree: true});
  sandbox.removeChild(child); observer.takeRecords(); child.id = 'detached';
  assert(observer.takeRecords().length === 1, 'takeRecords retains detached-subtree tracking');
  observer.observe(sandbox, {childList: true, attributes: true, subtree: true}); child.id = 'after-reobserve';
  assert(observer.takeRecords().length === 0, 'reobserve removes source transients'); observer.disconnect();
  // Start in a fresh task: earlier synchronous takeRecords calls leave an
  // already queued notification job, which shares the agent's pending set.
  setTimeout(() => {
  const order = [], target = document.createElement('section');
  let fifo = false;
  let rounds = 0;
  const firstObserver = new MutationObserver(function(batch, self) {
    assert(this === firstObserver && self === firstObserver, 'callback identity');
    order.push('observer-' + batch.length);
    if (++rounds === 1) target.setAttribute('second', 'yes');
    else firstObserver.disconnect();
  });
  const laterObserver = new MutationObserver(batch => { order.push('later-' + batch.length); laterObserver.disconnect(); });
  firstObserver.observe(target, {attributes: true}); laterObserver.observe(target, {attributes: true});
  Promise.resolve().then(() => order.push('before'));
  target.id = 'start';
  Promise.resolve().then(() => {
    order.push('after');
    fifo = order.join(',') === 'before,observer-1,later-2,after';
  });
  const transient = document.createElement('div'), nested = document.createElement('em');
  transient.appendChild(nested); sandbox.appendChild(transient);
  let detachedCalls = 0;
  const detachedObserver = new MutationObserver(batch => {
    ++detachedCalls;
    assert(batch.length === 4 && batch[2].target === nested && batch[3].target === nested, 'nested transient records');
    nested.id = 'after-delivery';
  });
  detachedObserver.observe(sandbox, {childList: true, attributes: true, subtree: true});
  sandbox.removeChild(transient); transient.removeChild(nested); nested.id = 'detached'; nested.id = 'again';
  const disconnected = new MutationObserver(() => { throw Error('disconnected callback'); });
  disconnected.observe(target, {attributes: true}); target.id = 'disconnect-test'; disconnected.disconnect();
  // The last change belongs to the two ordered observers as well. Drain it so
  // their FIFO expectations above concern only the initial change.
  firstObserver.takeRecords(); laterObserver.takeRecords(); target.id = 'start';
  setTimeout(() => {
    assert(fifo, 'microtask FIFO and live per-observer queues');
    assert(rounds === 2 && order.join(',') === 'before,observer-1,later-2,after,observer-1', 'callback mutations get a later delivery: ' + rounds + ' / ' + order.join(','));
    assert(detachedCalls === 1 && detachedObserver.takeRecords().length === 0, 'transients cleared before callback');
    assert(unexpected === 0, 'takeRecords drains callbacks'); detachedObserver.disconnect();
    document.getElementById('result').textContent = 'PASS: filters, old values, fragments, replacement, detached trees and microtasks';
  }, 0);
  }, 0);
})();
