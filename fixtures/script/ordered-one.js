let orderedLexical = 7;
orderedAssert(document.currentScript === orderedOne, 'one currentScript/source snapshot');
orderedAssert(orderedTrace.includes('returned') && orderedTrace.includes('caller-microtask'), 'caller stack/checkpoint');
orderedTrace.push('one');
Promise.resolve().then(() => {
  orderedAssert(document.currentScript === orderedOne, 'one cleanup currentScript');
  orderedTrace.push('micro-one');
});
orderedBase.setAttribute('href', '.');
const orderedNested = orderedMake('nested', 'ordered-nested.js');
document.body.appendChild(orderedNested);
orderedBase.setAttribute('href', 'must-not-use/');
