const assert = (condition, message) => { if (!condition) throw Error(message); };
const parent = document.createElement('div'), child = document.createElement('button');
document.body.appendChild(parent); parent.appendChild(child);
const order = [];
for (const [target, label] of [[window,'window'], [document,'document'], [parent,'parent'], [child,'child']]) {
  for (const capture of [true,false]) target.addEventListener('probe', function(event) {
    assert(this === target && event.currentTarget === target, 'listener receiver');
    assert(event.target === child, 'target identity');
    assert(event.eventPhase === (target === child ? 2 : capture ? 1 : 3), 'event phase');
    assert(event.composedPath()[0] === child, 'composed path');
    order.push(label + (capture ? '-capture' : '-bubble'));
  }, capture);
}
const event = new Event('probe', {bubbles:true, cancelable:true});
assert(child.dispatchEvent(event), 'uncanceled dispatch result');
assert(order.join(',') === 'window-capture,document-capture,parent-capture,child-capture,child-bubble,parent-bubble,document-bubble,window-bubble', 'propagation order: '+order);
assert(event.currentTarget === null && event.eventPhase === 0 && event.composedPath().length === 0, 'dispatch cleanup');
assert(event.target === child && event.isTrusted === false, 'post-dispatch target/trust');

let count = 0;
function once() { ++count; child.dispatchEvent(new Event('once')); }
child.addEventListener('once', once, {once:true});
child.addEventListener('once', once);
child.dispatchEvent(new Event('once'));
assert(count === 1, 'once removal before reentry or duplicate registration');

const changes = [];
const removed = () => changes.push('removed');
const late = () => changes.push('late');
child.addEventListener('change', () => { changes.push('first'); child.removeEventListener('change',removed); child.addEventListener('change',late); });
child.addEventListener('change', removed);
child.dispatchEvent(new Event('change'));
assert(changes.join(',') === 'first', 'listener list changed during dispatch');
child.dispatchEvent(new Event('change'));
assert(changes.join(',') === 'first,first,late', 'new listener not present next dispatch');

child.addEventListener('passive', e => e.preventDefault(), {passive:true});
assert(child.dispatchEvent(new Event('passive',{cancelable:true})), 'passive canceled event');
child.addEventListener('cancel', e => e.preventDefault());
const canceled = new Event('cancel',{cancelable:true});
assert(!child.dispatchEvent(canceled) && canceled.defaultPrevented, 'cancelable event');
assert(child.dispatchEvent(new Event('cancel')), 'noncancelable canceled');

let stopped = 0;
child.addEventListener('stop', e => { stopped++; e.stopImmediatePropagation(); });
child.addEventListener('stop', () => stopped++);
parent.addEventListener('stop', () => stopped++);
child.dispatchEvent(new Event('stop',{bubbles:true}));
assert(stopped === 1, 'immediate stop');

const custom = new CustomEvent('custom',{detail:{answer:42}});
const listener = {handleEvent(e) { assert(this === listener && e.detail.answer === 42, 'object listener/custom detail'); }};
child.addEventListener('custom', listener);
child.dispatchEvent(custom);
let recursiveRejected = false;
child.addEventListener('recursive', e => { try { child.dispatchEvent(e); } catch (error) { recursiveRejected = error.name === 'InvalidStateError'; } });
child.dispatchEvent(new Event('recursive'));
assert(recursiveRejected, 'recursive dispatch of same event');

const path = [];
parent.addEventListener('detach', () => { child.remove(); path.push('capture'); }, true);
parent.addEventListener('detach', () => path.push('bubble'));
child.dispatchEvent(new Event('detach',{bubbles:true}));
assert(path.join(',') === 'capture,bubble', 'path not frozen before DOM mutation');

const standalone = new EventTarget();
let standaloneCalls = 0;
standalone.addEventListener('ping', () => standaloneCalls++);
standalone.dispatchEvent(new Event('ping'));
assert(standaloneCalls === 1, 'standalone EventTarget');
document.body.setAttribute('data-events','passed');
