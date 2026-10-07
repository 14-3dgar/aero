orderedAssert(document.currentScript === null && orderedLexical === 8, 'shadow currentScript/order');
orderedTrace.push('shadow');
Promise.resolve().then(() => {
  orderedAssert(document.currentScript === null, 'shadow cleanup currentScript');
  orderedTrace.push('micro-shadow');
});
