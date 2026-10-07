(async () => {
  'use strict';
  const check = (value, message) => { if (!value) throw Error(message); };
  const same = (actual, expected, message) => check(actual.join(',') === expected.join(','), message + ': ' + actual.join(','));
  const turn = () => new Promise(resolve => setTimeout(resolve, 0));
  const make = name => document.createElement(name);
  check(parserSlotCount === 1, 'parser checkpoint slot event');
  const host = make('div'); document.body.appendChild(host);
  const root = host.attachShadow({mode: 'closed'});
  root.innerHTML = '<slot id="a"></slot><slot id="b" name="b"><i>fallback</i></slot>';
  const a = root.getElementById('a'), b = root.getElementById('b'), light = make('b');
  await turn();
  const order = []; let saved, rootCalls = 0, hostCalls = 0;
  for (const [slot, label] of [[a, 'a'], [b, 'b']]) slot.addEventListener('slotchange', event => {
    order.push(label); saved = event;
    check(event.bubbles && !event.composed && !event.cancelable && event.isTrusted, 'native slot event flags');
    check(event.target === slot && event.currentTarget === slot && event.eventPhase === 2, 'slot event identity');
    check(event.composedPath()[0] === slot && event.composedPath().includes(root) === (slot.getRootNode() === root) && !event.composedPath().includes(host), 'slot root path');
  });
  root.addEventListener('slotchange', () => ++rootCalls);
  host.addEventListener('slotchange', () => ++hostCalls);
  const observer = new MutationObserver(() => order.push('observer'));
  observer.observe(host, {childList: true, attributes: true, subtree: true});
  host.appendChild(light); light.slot = 'b'; light.slot = 'b';
  Promise.resolve().then(() => order.push('promise'));
  check(order.length === 0, 'delivery is asynchronous');
  await turn(); same(order, ['observer', 'a', 'b', 'promise'], 'coalesced observer/slot/promise order');
  check(rootCalls === 2 && hostCalls === 0 && saved.target === null && saved.composedPath().length === 0, 'slot event cleanup and root boundary');
  // Author redispatch makes an event untrusted even if its original firing was native.
  const standalone = new EventTarget(); let trusted;
  standalone.addEventListener('slotchange', event => trusted = event.isTrusted);
  standalone.dispatchEvent(saved); check(trusted === false, 'native event author redispatch');
  order.length = 0; observer.disconnect();
  light.slot = 'b'; light.firstChild?.remove(); light.textContent = 'same assigned node';
  await turn(); same(order, [], 'same assignment and child content do not signal');
  b.name = 'other'; await turn(); same(order, ['b'], 'slot name loses assignment');
  check(saved.isTrusted, 'new native event trusted');
  saved.initEvent('initialized-slot', false, false); check(!saved.isTrusted && saved.target === null, 'initEvent resets native trust');
  order.length = 0; b.name = 'b'; await turn(); same(order, ['b'], 'slot name regains assignment');
  order.length = 0; root.removeChild(b); await turn(); same(order, ['b'], 'removed assigned slot signals');
  order.length = 0; root.appendChild(b); await turn(); same(order, ['b'], 'reinserted assigned slot signals');
  order.length = 0;
  const comment = document.createTextNode('fallback text'); a.appendChild(comment);
  await turn(); same(order, ['a'], 'empty-assignment direct fallback mutation');
  order.length = 0; comment.textContent = 'character data'; await turn(); same(order, [], 'fallback character data does not signal');
  a.removeChild(comment); await turn(); same(order, ['a'], 'fallback removal signals');
  order.length = 0; const hiddenFallback = make('i'); b.appendChild(hiddenFallback); await turn(); same(order, [], 'assigned slot fallback suppressed');

  // Observer callbacks run before the snapshotted signal set. A new assignment
  // from a callback queues the next delivery while the current slot fires once.
  let callbackRuns = 0;
  const reentrant = new MutationObserver(() => {
    order.push('observer'); if (++callbackRuns === 1) light.slot = 'b';
  });
  reentrant.observe(host, {attributes: true, subtree: true});
  light.slot = ''; await turn();
  same(order, ['observer', 'b', 'a', 'observer', 'a', 'b'], 'callback mutation snapshot ordering');
  reentrant.disconnect(); order.length = 0;

  const manualHost = make('div'); document.body.appendChild(manualHost);
  const manualRoot = manualHost.attachShadow({mode: 'open', slotAssignment: 'manual'});
  manualRoot.innerHTML = '<slot id="one"></slot><slot id="two"></slot>';
  const one = manualRoot.getElementById('one'), two = manualRoot.getElementById('two'), text = document.createTextNode('manual');
  manualHost.appendChild(text); await turn();
  const manualOrder = [];
  one.addEventListener('slotchange', () => manualOrder.push('one'));
  two.addEventListener('slotchange', () => manualOrder.push('two'));
  one.assign(text, text); one.assign(text); await turn(); same(manualOrder, ['one'], 'manual assignment dedup');
  manualOrder.length = 0; two.assign(text); await turn(); same(manualOrder, ['one', 'two'], 'manual assignment transfer');
  manualOrder.length = 0; two.assign(); await turn(); same(manualOrder, ['two'], 'manual clear');
  manualOrder.length = 0; const future = make('b'); one.assign(future); await turn();
  check(one.assignedNodes().length === 0, 'manual detached node not assigned');
  document.body.setAttribute('data-manual-detached-signals', String(manualOrder.length));
  manualOrder.length = 0;
  manualHost.appendChild(future); await turn(); same(manualOrder, ['one'], 'manual later insertion');
  manualOrder.length = 0; manualHost.removeChild(future); await turn(); same(manualOrder, ['one'], 'manual assigned removal');
  document.getElementById('result').textContent = 'Slot notifications PASS';
  document.body.setAttribute('data-slotchange', 'complete');
})().catch(error => {
  document.body.setAttribute('data-slot-error', String(error));
  document.getElementById('result').textContent = 'Slot notifications FAIL: ' + error;
});
