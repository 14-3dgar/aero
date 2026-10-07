orderedAssert(orderedLexical === 7 && document.currentScript === orderedTwo && !orderedTwo.isConnected, 'ordered detached source');
orderedLexical++;
orderedTrace.push('two');
Promise.resolve().then(() => {
  orderedAssert(document.currentScript === orderedTwo, 'two cleanup currentScript');
  orderedTrace.push('micro-two');
});
