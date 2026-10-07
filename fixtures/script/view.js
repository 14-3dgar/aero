(() => {
  'use strict';
  const check = (condition, message) => { if (!condition) throw Error(message); };
  check(initialView.width === innerWidth && initialView.height === innerHeight, 'parser/deferred viewport mismatch');
  check(innerWidth >= 64 && innerHeight >= 1 && Number.isFinite(scrollY), 'invalid native viewport');
  check(pageYOffset === scrollY && pageXOffset === scrollX, 'scroll aliases');
  check(document.readyState === 'interactive', 'deferred preparation');
  const result = document.getElementById('result');
  result.textContent = `PASS: ${innerWidth} × ${innerHeight}`;
  result.setAttribute('data-size', `${innerWidth}x${innerHeight}`);
  requestAnimationFrame(() => {
    check(innerWidth === initialView.width && innerHeight === initialView.height, 'animation viewport');
    result.setAttribute('data-animation', 'true');
  });
})();
