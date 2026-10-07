'use strict';
const assertGeometry = (condition, message) => { if (!condition) throw new Error(message); };
const nearGeometry = (actual, expected) => Math.abs(actual - expected) < 0.01;
const box = document.getElementById('box');
const original = box.getBoundingClientRect();
assertGeometry(original instanceof DOMRect && original instanceof DOMRectReadOnly, 'rectangle interface');
assertGeometry(original.x === 30 && original.y === 100 && original.width === 114 && original.height === 34, 'hidden native border box');
assertGeometry(original.left === 30 && original.right === 144 && original.top === 100 && original.bottom === 134, 'rectangle edges');
const list = box.getClientRects();
assertGeometry(list instanceof DOMRectList && !Array.isArray(list) && list.length === 1, 'rectangle list interface');
assertGeometry(list[0] === list.item(0) && [...list][0] === list[0] && list.item(1) === null && list[1] === undefined, 'rectangle list access');
assertGeometry(list.item(4294967296) === list[0] && list.item(-1) === null, 'unsigned index');
assertGeometry(Object.keys(list).join(',') === '0', 'rectangle list keys');
assertGeometry([...DOMRectList.prototype[Symbol.iterator].call({0:'generic', length:1})][0] === 'generic', 'legacy array iterator is generic');
assertGeometry(Object.getOwnPropertyDescriptor(list, '0').writable === false, 'read-only indexed entry');
original.x = 999; list[0].width = 999;
assertGeometry(box.getBoundingClientRect().x === 30 && box.getBoundingClientRect().width === 114, 'returned values independent');
box.style.width = '150px';
box.setAttribute('class', 'mutated');
const changed = box.getBoundingClientRect();
assertGeometry(changed.width === 164 && list[0].height === 34 && original.width === 114, 'fresh forced read and old snapshots');
box.remove();
assertGeometry(box.getClientRects().length === 0 && box.getBoundingClientRect().width === 0, 'detached layout');
document.body.appendChild(box);
assertGeometry(box.getBoundingClientRect().width === 164, 'reinserted layout');
for (const name of ['none', 'contents']) {
  const element = document.getElementById(name);
  assertGeometry(element.getClientRects().length === 0 && element.getBoundingClientRect().x === 0, name + ' has no own box');
}
const detached = document.createElement('div');
detached.style.width = '20px';
assertGeometry(detached.getClientRects().length === 0, 'new detached element');
const outer = document.getElementById('outer');
const wrapped = outer.getClientRects();
assertGeometry(wrapped.length === 2 && wrapped[1].y - wrapped[0].y === 20, 'wrapped inline lines');
const bound = outer.getBoundingClientRect();
assertGeometry(nearGeometry(bound.height, 41) && nearGeometry(bound.width, wrapped[1].width), 'wrapped union');
const broken = document.getElementById('broken');
const brokenRects = broken.getClientRects();
assertGeometry(brokenRects.length === 2 && brokenRects[0].width === 0, 'zero-width br fragment');
assertGeometry(broken.getBoundingClientRect().y === brokenRects[1].y, 'empty border fragment excluded from nonempty union');
const transformed = document.getElementById('transformed').getBoundingClientRect();
assertGeometry(transformed.x === 205 && transformed.y === 107 && transformed.width === 80 && transformed.height === 20, 'native transform');
assertGeometry(document.getElementById('query').getBoundingClientRect().width === 77, 'final container layout');
const negative = new DOMRect(10, 20, -4, -5);
assertGeometry(negative.left === 6 && negative.right === 10 && negative.top === 15 && negative.bottom === 20, 'negative dimensions');
negative.width = { valueOf() { box.style.height = '40px'; return 12; } };
assertGeometry(negative.width === 12 && box.getBoundingClientRect().height === 54, 'setter conversion and reentry');
const order = [];
const dictionary = Object.fromEntries(['x', 'y', 'width', 'height'].map(key => [key, { valueOf() { order.push(key); return 2; } }]));
assertGeometry(DOMRect.fromRect(dictionary).height === 2 && order.join(',') === 'height,width,x,y', 'dictionary conversion order');
const readOnly = DOMRectReadOnly.fromRect({x: 9, y: 8});
assertGeometry(readOnly.x === 9 && readOnly.width === 0 && !(readOnly instanceof DOMRect), 'read-only factory');
assertGeometry(JSON.stringify(new DOMRect(1, 2, 3, 4)) === '{"x":1,"y":2,"width":3,"height":4,"top":2,"right":4,"bottom":6,"left":1}', 'JSON serialization');
assertGeometry(Number.isNaN(new DOMRect(Infinity, Infinity, -Infinity, -Infinity).top), 'nonfinite edges');
for (const action of [
  () => new DOMRectList(), () => new DOMRect(1n), () => DOMRect.fromRect(1),
  () => list.item(), () => list.item(1n), () => DOMRectList.prototype.item.call({}, 0),
  () => DOMRectList.prototype[Symbol.iterator].call(null),
  () => DOMRectReadOnly.prototype.toJSON.call({}),
  () => Element.prototype.getClientRects.call(document.createTextNode('x')),
  () => Element.prototype.getBoundingClientRect.call({}),
]) {
  let threw = false; try { action(); } catch (error) { threw = error instanceof TypeError; }
  assertGeometry(threw, 'argument or invocation must reject');
}
document.getElementById('result').textContent = 'geometry PASS: native boxes, forced reads, snapshots and rectangle interfaces';
document.body.setAttribute('data-geometry', 'complete');
