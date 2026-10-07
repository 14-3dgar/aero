if (document.currentScript !== null || document.readyState !== 'interactive' || document.body.getAttribute('data-shadow') !== 'complete') throw Error('shadow deferred order/currentScript');
document.body.setAttribute('data-shadow-deferred', 'complete');
