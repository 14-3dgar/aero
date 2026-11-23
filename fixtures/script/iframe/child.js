// Parser-blocking script of the child document (fixtures/script/iframe).
if (document.getElementById('box') !== null) throw new Error('child parser did not block');
window.childFunction = n => n * 2;
window.readExpando = () => window.expando;
window.ticks = 0;
setInterval(() => { window.ticks++; }, 5);
window.keys = [];
document.addEventListener('keydown', event => { window.keys.push(event.keyCode + ':' + event.key); });
window.addEventListener('load', () => { window.childLoaded = document.readyState; });
