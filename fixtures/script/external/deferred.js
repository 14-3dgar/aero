if (!document.getElementById('later')) throw Error('deferred script ran before parsing ended');
if (document.currentScript.id !== 'deferred') throw Error('incorrect deferred currentScript');
if (document.readyState !== 'interactive') throw Error('incorrect deferred readiness');
externalOrder.push('deferred');
const button = document.getElementById('count');
let count = 0;
button.addEventListener('click', () => { button.firstChild.textContent = 'Count: ' + ++count; });
