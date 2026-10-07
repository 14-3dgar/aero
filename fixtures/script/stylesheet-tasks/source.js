var mode = document.currentScript.id;
if (mode !== 'async-css' && document.getElementById('box').getBoundingClientRect().width !== 360) {
  throw Error('stylesheet dependency for ' + mode);
}
if (mode === 'blocking-css' && document.getElementById('tail')) throw Error('blocking source after tail');
if (mode === 'defer-css' && (!document.getElementById('tail') || document.readyState !== 'interactive')) throw Error('deferred readiness');
stylesheetSeen[mode] = (stylesheetSeen[mode] || 0) + 1;
