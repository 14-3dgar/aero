orderedAssert(document.currentScript.id === 'nested' && orderedLexical === 8, 'nested ordered source');
orderedTrace.push('nested');
Promise.resolve().then(() => {
  orderedAssert(document.currentScript.id === 'nested', 'nested cleanup currentScript');
  orderedTrace.push('micro-nested');
});
