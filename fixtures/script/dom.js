'use strict';
const assert = (condition, message) => { if (!condition) throw new Error(message); };
const output = document.getElementById('output');
assert(output === document.querySelector('#output'), 'wrapper identity');
output.textContent = 'This text was changed synchronously by SpiderMonkey.';
assert(output.textContent.includes('synchronously'), 'immediate text read');

const list = document.getElementById('items');
const fragment = document.createDocumentFragment();
for (const label of ['Native DOM mutation', 'Stable JavaScript wrappers', 'Promise checkpoint']) {
  const item = document.createElement('li');
  item.appendChild(document.createTextNode(label));
  fragment.appendChild(item);
}
list.appendChild(fragment);
assert(fragment.childNodes.length === 0 && list.children.length === 3, 'fragment insertion');
const first = list.firstChild;
list.removeChild(first);
assert(!first.isConnected && first.textContent === 'Native DOM mutation', 'detached node lifetime');
list.insertBefore(first, list.firstChild);
assert(first === list.firstChild && first.isConnected, 'reparent identity');
output.setAttribute('data-reentrant', {toString() { output.setAttribute('data-inner', 'yes'); return 'done'; }});
assert(output.getAttribute('data-inner') === 'yes', 'reentrant conversion');
Promise.resolve().then(() => {
  list.lastChild.textContent = 'Promise checkpoint executed after the script';
  output.setAttribute('data-complete', 'true');
});
