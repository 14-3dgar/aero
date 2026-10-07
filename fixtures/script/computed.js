(() => {
  'use strict';
  try {
  const assert = (value, label) => {if (!value) throw Error(label);};
  const eq = (actual, expected, label) => assert(actual === expected, `${label}: ${actual} !== ${expected}`);
  const element = id => document.getElementById(id);
  const box = element('box'), style = getComputedStyle(box), before = getComputedStyle(box, '::before');
  assert(style instanceof CSSStyleDeclaration, 'declaration interface');
  assert(style !== getComputedStyle(box) && style !== box.style, 'new live declaration');
  eq(style.cssText, '', 'computed cssText'); eq(style.parentRule, null, 'parentRule');
  eq(style.width, '100px', 'percentage used width'); eq(style.height, '30px', 'used height');
  eq(style.padding, '5px 10px', 'padding shorthand'); eq(style.borderTopWidth, '2px', 'border width');
  eq(style.lineHeight, '24px', 'unitless line height'); eq(style.color, 'rgb(20, 40, 60)', 'color');
  eq(style.getPropertyPriority('color'), '', 'computed importance');
  eq(style.getPropertyValue('WIDTH'), '100px', 'case insensitive property');
  eq(style.getPropertyValue('--Answer'), 'blue', 'custom property');
  eq(style.getPropertyValue('--answer'), '', 'custom case');
  eq(style.getPropertyValue('--Inherited'), 'yes', 'inherited custom');
  eq(style.getPropertyValue('--cycle'), '', 'invalid custom value');
  eq(style.transform, 'matrix(2, 0, 0, 2, 0, 0)', 'native transform matrix');
  eq(style.transformOrigin, '0px 0px', 'used origin');
  eq(box.getBoundingClientRect().width, 248, 'transformed rect independent of used width');
  eq(getComputedStyle(element('border')).width, '100px', 'border-box resolved width');
  eq(getComputedStyle(element('border')).height, '40px', 'border-box resolved height');
  eq(getComputedStyle(element('auto')).width, '200px', 'auto used width');
  eq(getComputedStyle(element('none')).width, '50%', 'none computed width');
  eq(getComputedStyle(element('none')).paddingLeft, '10%', 'none computed padding');
  eq(getComputedStyle(element('contents')).width, '50%', 'contents computed width');
  eq(getComputedStyle(element('inline')).width, 'auto', 'non-replaced inline width');
  eq(getComputedStyle(element('rtl')).marginInlineStart, '7px', 'rtl logical side');
  eq(getComputedStyle(element('rtl')).paddingInlineEnd, '2px', 'rtl padding side');
  eq(getComputedStyle(element('query')).width, '77px', 'final container query');
  eq(before.width, '30px', 'generated pseudo width'); eq(before.content, '"hello"', 'pseudo content');
  eq(before.color, 'rgb(2, 3, 4)', 'pseudo color');
  eq(getComputedStyle(box, ':before').width, '30px', 'legacy pseudo');
  eq(getComputedStyle(box, '::definitely-invalid').length, 0, 'invalid pseudo empty');
  const names = Array.from(style);
  assert(names.includes('width') && names.includes('--Answer'), 'enumerated values');
  const nonCustom = names.filter(name => !name.startsWith('-'));
  eq(nonCustom.join(','), [...nonCustom].sort().join(','), 'longhand order');
  eq(style[0], style.item(0), 'indexed property'); eq(style.item(-1), '', 'unsigned out of range');
  eq(style[style.length], undefined, 'missing index');
  const descriptor = Object.getOwnPropertyDescriptor(style, '0');
  assert(descriptor.enumerable && !descriptor.writable, 'index descriptor');
  box.style.width = '80px'; eq(style.width, '80px', 'live CSSOM edit');
  box.style.setProperty('--Later', 'ok'); assert(Array.from(style).includes('--Later'), 'live names');
  element('parent').style.width = '240px'; box.style.width = '50%'; eq(style.width, '120px', 'live ancestor');
  const rejection = operation => {
    let error; try {operation();} catch (e) {error=e;}
    assert(error instanceof DOMException && error.name === 'NoModificationAllowedError' && error.code === 7, 'read-only exception');
  };
  for (const operation of [() => {style.width='1px';}, () => {style.cssText='color:red';},
    () => style.setProperty('unknown-property', ''), () => style.removeProperty('width')]) rejection(operation);
  eq(style.width, '120px', 'rejected write leaves width');
  const conversions=[];
  rejection(() => style.setProperty({toString(){conversions.push('name');return 'width';}},
    {toString(){conversions.push('value');box.style.width='90px';return '1px';}},
    {toString(){conversions.push('priority');return '';}}));
  eq(conversions.join(','), 'name,value,priority', 'conversion before readonly check');
  eq(style.width, '90px', 'reentrant conversion mutation');
  const invalid = operation => {let error;try {operation();} catch(e){error=e;}assert(error instanceof TypeError,'binding rejection');};
  for (const operation of [() => getComputedStyle(), () => getComputedStyle(document), () => getComputedStyle({}),
    () => getComputedStyle(box, Symbol()), () => style.item(1n), () => style.getPropertyValue(Symbol()),
    () => CSSStyleDeclaration.prototype.getPropertyValue.call({},'width')]) invalid(operation);
  const detached = document.createElement('div'), detachedStyle = getComputedStyle(detached);
  eq(detachedStyle.length, 0, 'detached empty'); eq(detachedStyle.width, '', 'detached value');
  detached.style.width='13px'; document.body.appendChild(detached); eq(detachedStyle.width, '13px', 'live connected');
  document.body.removeChild(detached); eq(detachedStyle.length, 0, 'live disconnected');
  const parent=box.parentNode, sibling=box.nextSibling;
  parent.removeChild(box); eq(style.width, '', 'retained detached object');
  parent.insertBefore(box,sibling); eq(style.width, '90px', 'retained reconnected object');
  eq(new DOMException().name, 'Error', 'exception default');
  eq(new DOMException('x','toString').code, 0, 'exception arbitrary name');
  eq(DOMException.NO_MODIFICATION_ALLOWED_ERR, 7, 'legacy constant');
  document.body.setAttribute('data-computed','complete');
  element('result').textContent='computed style PASS: native used values, live reads and read-only declarations';
  } catch (error) {
    document.getElementById('result').textContent=`computed style FAIL: ${error.message}`;
    throw error;
  }
})();
