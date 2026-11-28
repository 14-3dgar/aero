// Console namespace and modal dialog stubs. Messages go to the native sink,
// which echoes them to stderr and keeps a bounded buffer for host replies.
// Formatting is a readable approximation, not the Console Standard's printer.
const consoleSink = globalThis.__aeroLog;
delete globalThis.__aeroLog;
// Uncaught exception text shared by task, listener and observer reporting:
// the message, its source location, then the captured stack.
const errorText = (error, fallback) => {
  let text = fallback;
  try {
    text = String(error);
    if (error !== null && typeof error === 'object') {
      const file = error.fileName, line = error.lineNumber;
      if (typeof file === 'string' && file && typeof line === 'number') text += ` (${file}:${line}:${error.columnNumber ?? 0})`;
      const stack = error.stack;
      if (typeof stack === 'string' && stack) text += '\n' + stack.trimEnd();
    }
  } catch (_) {}
  return text;
};
const consoleInspect = (value, depth, seen) => {
  switch (typeof value) {
    case 'string': return depth ? stringify(value) : value;
    case 'number': return Object.is(value, -0) ? '-0' : String(value);
    case 'bigint': return `${value}n`;
    case 'symbol': return value.toString();
    case 'undefined': return 'undefined';
    case 'boolean': return String(value);
    case 'function': {
      const name = value.name ? `: ${value.name}` : ' (anonymous)';
      return /^class[\s{]/.test(Reflect.apply(Function.prototype.toString, value, [])) ? `[class${name}]` : `[Function${name}]`;
    }
  }
  if (value === null) return 'null';
  if (seen.has(value)) return '[Circular]';
  if (value instanceof Error) return depth ? `[${String(value)}]` : errorText(value, '[Error]');
  if (typeof value.nodeType === 'number' && typeof value.nodeName === 'string') {
    if (value.nodeType !== 1) return `#${value.nodeName.replace(/^#/, '')}`;
    const tag = value.localName, element = value.id ? `#${value.id}` : '';
    return `<${tag}${element}>`;
  }
  if (depth > 2) return Array.isArray(value) ? '[Array]' : '[Object]';
  seen.add(value);
  try {
    const nested = item => consoleInspect(item, depth + 1, seen);
    if (Array.isArray(value)) {
      const items = value.slice(0, 100).map(nested);
      if (value.length > 100) items.push(`... ${value.length - 100} more items`);
      return `[ ${items.join(', ')} ]`;
    }
    if (value instanceof Map) return `Map(${value.size}) { ${[...value].slice(0, 100).map(([k, v]) => `${nested(k)} => ${nested(v)}`).join(', ')} }`;
    if (value instanceof Set) return `Set(${value.size}) { ${[...value].slice(0, 100).map(nested).join(', ')} }`;
    if (value instanceof Promise) return 'Promise { }';
    const keys = Object.keys(value), shown = keys.slice(0, 50);
    const body = shown.map(key => `${/^[A-Za-z_$][\w$]*$/.test(key) ? key : stringify(key)}: ${nested(value[key])}`);
    if (keys.length > shown.length) body.push(`... ${keys.length - shown.length} more`);
    const name = Object.getPrototypeOf(value)?.constructor?.name;
    const prefix = name && name !== 'Object' ? `${name} ` : '';
    return body.length ? `${prefix}{ ${body.join(', ')} }` : `${prefix}{}`;
  } catch (_) {
    return '[object]';
  } finally {
    seen.delete(value);
  }
};
const consoleText = args => {
  const inspect = value => { try { return consoleInspect(value, 0, new Set()); } catch (_) { return '[unprintable]'; } };
  const parts = [];
  let rest = 0;
  if (typeof args[0] === 'string' && args[0].includes('%')) {
    rest = 1;
    parts.push(args[0].replace(/%([sdifoOc%])/g, (match, kind) => {
      if (kind === '%') return '%';
      if (rest >= args.length) return match;
      const arg = args[rest++];
      switch (kind) {
        case 's': return typeof arg === 'string' ? arg : inspect(arg);
        case 'd': case 'i': return typeof arg === 'symbol' ? 'NaN' : String(Math.trunc(Number(arg)));
        case 'f': return typeof arg === 'symbol' ? 'NaN' : String(Number(arg));
        case 'c': return '';
        default: return inspect(arg);
      }
    }));
  }
  for (let i = rest; i < args.length; ++i) parts.push(inspect(args[i]));
  return parts.join(' ');
};
let consoleIndent = '';
const consoleCounts = new Map(), consoleTimers = new Map();
const consoleNow = () => typeof performance === 'object' ? performance.now() : Date.now();
const consoleEmit = (level, text) => {
  consoleSink(level, consoleIndent ? text.replace(/^/gm, consoleIndent) : text);
};
const consoleMethod = level => function(...args) { consoleEmit(level, consoleText(args)); };
const consoleLabel = label => label === undefined ? 'default' : String(label);
const console = {
  log: consoleMethod('log'),
  info: consoleMethod('info'),
  warn: consoleMethod('warn'),
  error: consoleMethod('error'),
  debug: consoleMethod('debug'),
  dir: consoleMethod('log'),
  dirxml: consoleMethod('log'),
  table: consoleMethod('log'),
  trace(...args) {
    const stack = (new Error().stack ?? '').split('\n').slice(1).join('\n').trimEnd();
    consoleEmit('debug', `Trace: ${consoleText(args)}${stack ? '\n' + stack : ''}`);
  },
  assert(condition, ...args) {
    if (condition) return;
    if (typeof args[0] === 'string') args[0] = `Assertion failed: ${args[0]}`;
    else args.unshift('Assertion failed');
    consoleEmit('error', consoleText(args));
  },
  group(...args) { if (args.length) consoleEmit('log', consoleText(args)); consoleIndent += '  '; },
  groupCollapsed(...args) { console.group(...args); },
  groupEnd() { consoleIndent = consoleIndent.slice(2); },
  count(label) {
    label = consoleLabel(label);
    const count = (consoleCounts.get(label) ?? 0) + 1;
    consoleCounts.set(label, count);
    consoleEmit('info', `${label}: ${count}`);
  },
  countReset(label) { consoleCounts.delete(consoleLabel(label)); },
  time(label) { consoleTimers.set(consoleLabel(label), consoleNow()); },
  timeLog(label, ...args) {
    label = consoleLabel(label);
    if (!consoleTimers.has(label)) return consoleEmit('warn', `Timer '${label}' does not exist`);
    consoleEmit('info', [`${label}: ${consoleNow() - consoleTimers.get(label)} ms`, ...args.map(arg => consoleText([arg]))].join(' '));
  },
  timeEnd(label) {
    label = consoleLabel(label);
    if (!consoleTimers.has(label)) return consoleEmit('warn', `Timer '${label}' does not exist`);
    consoleEmit('info', `${label}: ${consoleNow() - consoleTimers.get(label)} ms`);
    consoleTimers.delete(label);
  },
  clear() {},
};
Object.defineProperty(globalThis, 'console', {value: console, writable: true, configurable: true});
// Modal dialogs: the browser shows them and the page waits for the user.
// Without a browser to show them, confirm declines and prompt cancels.
Object.assign(globalThis, {
  alert(message = '') { N.modalDialog('alert', String(message), '', N.documentUrl()); },
  confirm(message = '') { return N.modalDialog('confirm', String(message), '', N.documentUrl()) !== null; },
  prompt(message = '', defaultValue = '') {
    return N.modalDialog('prompt', String(message), String(defaultValue), N.documentUrl());
  },
});
