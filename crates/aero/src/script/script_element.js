const scriptId = element => {
  const handle = id(element);
  if (!call('describe', handle).script) throw new TypeError('Illegal HTMLScriptElement invocation');
  return handle;
};
const scriptUSVString = value => collectionName(value).replace(/[\uD800-\uDBFF][\uDC00-\uDFFF]|[\uD800-\uDFFF]/g,
  value => value.length === 2 ? value : '\uFFFD');
class HTMLScriptElement extends Element {
  get text() { return call('scriptText', scriptId(this)); }
  set text(value) { const handle = scriptId(this); call('setText', handle, collectionName(value)); }
  get src() { return call('scriptSrc', scriptId(this)); }
  set src(value) { const handle = scriptId(this); call('setAttribute', handle, 'src', scriptUSVString(value)); }
  get async() { return call('scriptAsync', scriptId(this)); }
  set async(value) { call('scriptAsync', scriptId(this), !!value); }
}
for (const name of ['text', 'src', 'async']) {
  Object.defineProperty(HTMLScriptElement.prototype, name, {...Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, name), enumerable:true});
}
for (const name of ['type', 'integrity']) {
  Object.defineProperty(HTMLScriptElement.prototype, name, {enumerable:true, configurable:true,
    get() { return call('getAttribute', scriptId(this), name) ?? ''; },
    set(value) { const handle = scriptId(this); call('setAttribute', handle, name, collectionName(value)); }
  });
}
for (const [name, attribute] of [['defer','defer'], ['noModule','nomodule']]) {
  Object.defineProperty(HTMLScriptElement.prototype, name, {enumerable:true, configurable:true,
    get() { return call('getAttribute', scriptId(this), attribute) !== null; },
    set(value) { call(value ? 'setAttribute' : 'removeAttribute', scriptId(this), attribute, ''); }
  });
}
Object.defineProperty(HTMLScriptElement.prototype, Symbol.toStringTag, {value:'HTMLScriptElement', configurable:true});
Object.assign(globalThis, {HTMLScriptElement});
