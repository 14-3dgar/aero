// Attribute reflection shares native mutation budgets, observers and URL policy.
const stylesheetElementId = (element, local) => {
  const handle = id(element), info = nodeInfo(element);
  if (info.namespace !== 'http://www.w3.org/1999/xhtml' || info.local !== local) throw new TypeError('Illegal stylesheet element invocation');
  return handle;
};
class HTMLLinkElement extends HTMLElement {
  get href() { return call('linkHref', stylesheetElementId(this, 'link')); }
  set href(value) { const handle = stylesheetElementId(this, 'link'); setAttribute(handle, 'href', scriptUSVString(value)); }
  get disabled() { return N.getAttribute(stylesheetElementId(this, 'link'), 'disabled') !== null; }
  set disabled(value) { const handle = stylesheetElementId(this, 'link'); if (value) setAttribute(handle, 'disabled', ''); else mutated(N.removeAttribute(handle, 'disabled')); }
}
class HTMLStyleElement extends HTMLElement {
  get disabled() { return call('styleDisabled', stylesheetElementId(this, 'style')); }
  set disabled(value) { call('styleDisabled', stylesheetElementId(this, 'style'), !!value); }
}
const reflectSheetString = (prototype, local, name, attribute = name, usv = false) => {
  Object.defineProperty(prototype, name, {enumerable:true, configurable:true,
    get() { return N.getAttribute(stylesheetElementId(this, local), attribute) ?? ''; },
    set(value) { const handle = stylesheetElementId(this, local); setAttribute(handle, attribute, usv ? scriptUSVString(value) : collectionName(value)); }
  });
};
for (const name of ['rel','media','integrity','hreflang','type']) reflectSheetString(HTMLLinkElement.prototype, 'link', name);
reflectSheetString(HTMLLinkElement.prototype, 'link', 'imageSrcset', 'imagesrcset', true);
reflectSheetString(HTMLLinkElement.prototype, 'link', 'imageSizes', 'imagesizes');
for (const name of ['media','type']) reflectSheetString(HTMLStyleElement.prototype, 'style', name);
for (const [prototype,local,name,supported] of [
  [HTMLLinkElement.prototype,'link','relList',['stylesheet']],
  [HTMLLinkElement.prototype,'link','sizes',null],
  [HTMLLinkElement.prototype,'link','blocking',['render']],
  [HTMLStyleElement.prototype,'style','blocking',['render']],
]) {
  const attribute = name === 'relList' ? 'rel' : name;
  Object.defineProperty(prototype, name, {enumerable:true, configurable:true,
    get() { stylesheetElementId(this, local); return tokenListFor(this, attribute, supported); },
    set(value) { stylesheetElementId(this, local); tokenListFor(this, attribute, supported).value = value; }
  });
}
Object.defineProperty(HTMLLinkElement.prototype, 'crossOrigin', {enumerable:true, configurable:true,
  get() { const value = N.getAttribute(stylesheetElementId(this, 'link'), 'crossorigin'); return value === null ? null : value.toLowerCase() === 'use-credentials' ? 'use-credentials' : 'anonymous'; },
  set(value) { const handle = stylesheetElementId(this, 'link'); if (value === null) mutated(N.removeAttribute(handle, 'crossorigin')); else setAttribute(handle, 'crossorigin', collectionName(value)); }
});
for (const [name,attribute,allowed,fallback] of [
  ['as','as',['audio','audioworklet','document','embed','fetch','font','image','manifest','object','paintworklet','script','style','track','video','worker','xslt'],''],
  ['referrerPolicy','referrerpolicy',['','no-referrer','no-referrer-when-downgrade','same-origin','origin','strict-origin','origin-when-cross-origin','strict-origin-when-cross-origin','unsafe-url'],''],
  ['fetchPriority','fetchpriority',['high','low','auto'],'auto'],
]) {
  Object.defineProperty(HTMLLinkElement.prototype, name, {enumerable:true, configurable:true,
    get() { const value = (N.getAttribute(stylesheetElementId(this, 'link'), attribute) ?? '').toLowerCase(); return allowed.includes(value) ? value : fallback; },
    set(value) { const handle = stylesheetElementId(this, 'link'); setAttribute(handle, attribute, collectionName(value)); }
  });
}
for (const [constructor,name] of [[HTMLLinkElement,'HTMLLinkElement'],[HTMLStyleElement,'HTMLStyleElement']]) {
  for (const key of Object.getOwnPropertyNames(constructor.prototype)) {
    if (key !== 'constructor') Object.defineProperty(constructor.prototype,key,{...Object.getOwnPropertyDescriptor(constructor.prototype,key),enumerable:true});
  }
  Object.defineProperty(constructor.prototype,Symbol.toStringTag,{value:name,configurable:true});
}
Object.assign(globalThis,{HTMLLinkElement,HTMLStyleElement});
