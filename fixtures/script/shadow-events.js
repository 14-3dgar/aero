(() => {
  'use strict';
  const check = (value, message) => { if (!value) throw Error(message); };
  const same = (actual, expected, message) => check(actual.length === expected.length && actual.every((value, index) => value === expected[index]), message);
  const make = name => document.createElement(name);
  const ordinaryTail = [document.body, document.documentElement, document, window];
  const testTree = (outerMode, innerMode) => {
    const host = make('div'); document.body.appendChild(host);
    const outer = host.attachShadow({mode: outerMode}), innerHost = make('section'); outer.appendChild(innerHost);
    const inner = innerHost.attachShadow({mode: innerMode}), target = make('b'); inner.appendChild(target);
    const full = [target, inner, innerHost, outer, host, ...ordinaryTail];
    for (const composed of [false, true]) for (const bubbles of [false, true]) {
      const type = 'probe-' + outerMode + '-' + innerMode + '-' + composed + '-' + bubbles, calls = [];
      const path = composed ? full : [target, inner];
      for (const node of full) for (const capture of [true, false]) node.addEventListener(type, event => {
        calls.push([node, capture]);
        const adjusted = node === target || node === inner ? target : node === innerHost || node === outer ? innerHost : host;
        check(event.currentTarget === node && event.target === adjusted && event.srcElement === adjusted, 'retarget/currentTarget');
        const atTarget = node === target || node === innerHost || node === host;
        check(event.eventPhase === (atTarget ? 2 : capture ? 1 : 3), 'host target phase');
        let visible = path;
        if (composed) {
          if (outerMode === 'closed' && node !== target && node !== inner && node !== innerHost && node !== outer) visible = full.slice(4);
          else if (innerMode === 'closed' && node !== target && node !== inner) visible = full.slice(2);
        }
        same(event.composedPath(), visible, 'closed path visibility');
        const changed = event.composedPath(); changed.length = 0;
        check(event.composedPath().length > 0, 'composedPath independent array');
      }, capture);
      const event = new Event(type, {bubbles, composed, cancelable: true});
      check(target.dispatchEvent(event), 'uncanceled result');
      const expected = path.slice().reverse().map(node => [node, true]);
      for (const node of path) if (bubbles || node === target || node === innerHost || node === host) expected.push([node, false]);
      check(calls.length === expected.length && calls.every(([node, capture], index) => node === expected[index][0] && capture === expected[index][1]), 'nested capture/bubble order');
      check(event.target === (composed ? host : null) && event.currentTarget === null && event.eventPhase === 0 && event.composedPath().length === 0, 'shadow dispatch cleanup');
    }
    host.remove();
  };
  for (const outer of ['open', 'closed']) for (const inner of ['open', 'closed']) testTree(outer, inner);

  for (const mode of ['open', 'closed']) {
    const host = make('div'), light = make('b'), descendant = make('i'); light.appendChild(descendant); host.appendChild(light); document.body.appendChild(host);
    const root = host.attachShadow({mode}), slot = make('slot'); root.appendChild(slot);
    const full = [descendant, light, slot, root, host, ...ordinaryTail];
    const external = [descendant, light, host, ...ordinaryTail];
    const type = 'slotted-' + mode;
    let calls = 0;
    for (const node of full) node.addEventListener(type, event => {
      ++calls; check(event.target === descendant, 'slotted original target');
      check(event.eventPhase === (node === descendant ? 2 : 3), 'slotted host is ancestor');
      same(event.composedPath(), mode === 'closed' && node !== slot && node !== root ? external : full, 'slotted closed filtering');
    });
    const event = new Event(type, {bubbles: true}); descendant.dispatchEvent(event);
    check(calls === full.length && event.target === descendant, 'noncomposed light event crosses root');
    host.remove();
  }

  for (const outerMode of ['open', 'closed']) for (const innerMode of ['open', 'closed']) {
    const outerHost = make('div'), light = make('b'); outerHost.appendChild(light); document.body.appendChild(outerHost);
    const outer = outerHost.attachShadow({mode: outerMode}), innerHost = make('section'); outer.appendChild(innerHost);
    const projected = make('slot'); innerHost.appendChild(projected);
    const inner = innerHost.attachShadow({mode: innerMode, slotAssignment: 'manual'}), innerSlot = make('slot'); inner.appendChild(innerSlot); innerSlot.assign(projected);
    const full = [light, projected, innerSlot, inner, innerHost, outer, outerHost, ...ordinaryTail];
    const hideInner = [light, projected, innerHost, outer, outerHost, ...ordinaryTail];
    const hideOuter = [light, outerHost, ...ordinaryTail];
    const type = 'projected-' + outerMode + '-' + innerMode; let calls = 0;
    for (const node of full) node.addEventListener(type, event => {
      ++calls; check(event.target === light, 'projected light retarget');
      const outsideOuter = node === light || node === outerHost || ordinaryTail.includes(node);
      const outsideInner = node !== innerSlot && node !== inner;
      const expected = outerMode === 'closed' && outsideOuter ? hideOuter : innerMode === 'closed' && outsideInner ? hideInner : full;
      same(event.composedPath(), expected, 'nested projected closed path');
    });
    light.dispatchEvent(new Event(type, {bubbles: true}));
    check(calls === full.length, 'manual projected noncomposed root crossing'); outerHost.remove();
  }

  const host = make('div'); document.body.appendChild(host);
  const root = host.attachShadow({mode: 'closed'}), target = make('b'); root.appendChild(target);
  const before = [target, root, host, ...ordinaryTail], saved = [];
  window.addEventListener('frozen', () => { target.remove(); host.remove(); }, {capture: true, once: true});
  root.addEventListener('frozen', event => {same(event.composedPath(), before, 'frozen internal path'); saved.push(event.target);});
  host.addEventListener('frozen', event => {same(event.composedPath(), before.slice(2), 'frozen external closed path'); saved.push(event.target);});
  const frozen = new Event('frozen', {bubbles: true, composed: true}); target.dispatchEvent(frozen);
  same(saved, [target, host], 'frozen retargets after detach');
  check(frozen.target === host, 'frozen final target');
  root.appendChild(target); document.body.appendChild(host);
  let canceled = 0;
  host.addEventListener('cancel-shadow', event => { ++canceled; event.preventDefault(); });
  const canceledEvent = new CustomEvent('cancel-shadow', {composed: true, cancelable: true, detail: 42});
  check(!target.dispatchEvent(canceledEvent) && canceled === 1 && canceledEvent.defaultPrevented, 'nonbubbling composed host cancellation');
  let stopped = 0;
  host.addEventListener('stop-shadow', event => { ++stopped; event.stopPropagation(); }, true);
  target.addEventListener('stop-shadow', () => { ++stopped; });
  target.dispatchEvent(new Event('stop-shadow', {bubbles: true, composed: true}));
  check(stopped === 1, 'shadow host capture stop');
  const reset = new Event('before', {composed: true}); reset.initEvent('reset', true, false);
  check(reset.composed && target.dispatchEvent(reset) && reset.target === host, 'legacy initEvent preserves composed');
  const detachedRootEvent = new Event('root-direct', {composed: true});
  host.remove(); root.dispatchEvent(detachedRootEvent);
  check(detachedRootEvent.target === host, 'direct shadow-root target retarget');
  const standalone = new EventTarget(), standaloneEvent = new Event('standalone');
  standalone.addEventListener('standalone', event => same(event.composedPath(), [standalone], 'standalone path'));
  standalone.dispatchEvent(standaloneEvent); check(standaloneEvent.target === standalone, 'standalone target');
  document.getElementById('result').textContent = 'Shadow events PASS';
  document.body.setAttribute('data-shadow-events', 'complete');
})();
