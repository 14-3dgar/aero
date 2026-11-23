// Top-level await: the next deferred module and DOMContentLoaded do not wait.
trace.push('tla-start');
const { value, later } = await import('./dynamic-target.js');
trace.push('tla-imported:' + value);
await new Promise(resolve => setTimeout(resolve, 20));
trace.push('tla-done:' + (await later()));
document.documentElement.setAttribute('data-trace', trace.join(','));
