if (document.getElementById('later')) throw Error('parser did not pause');
if (document.currentScript.id !== 'blocking') throw Error('incorrect currentScript');
if (document.readyState !== 'loading') throw Error('incorrect blocking readiness');
globalThis.externalOrder = ['blocking'];
Promise.resolve().then(() => externalOrder.push('micro'));
