// Parent page of the iframe fixtures: browsing contexts of iframes (about:blank
// and navigated documents), their load events, access across the realms and
// removal. Writes `data-log` on the body when every step ran.
const log = [];
const check = (condition, what) => { if (!condition) throw new Error('check failed: ' + what); };
const done = () => document.body.setAttribute('data-log', log.join(','));

// An iframe without src gets an about:blank document whose load event fires
// during the insertion; an onload handler assigned later never sees it.
const blank = document.createElement('iframe');
check(blank.contentWindow === null && blank.contentDocument === null, 'no context before insertion');
let blankLoads = 0;
blank.addEventListener('load', event => { blankLoads++; check(event.isTrusted && !event.bubbles, 'load event'); });
document.body.appendChild(blank);
check(blankLoads === 1, 'about:blank load is synchronous');
blank.onload = () => log.push('late-blank-load');
const blankWindow = blank.contentWindow;
check(blankWindow !== null && blank.contentDocument === blankWindow.document, 'about:blank window');
check(blankWindow.location.href === 'about:blank' && blank.contentDocument.readyState === 'complete', 'about:blank document');
check(blank.contentDocument.body.localName === 'body', 'about:blank body');
check(blankWindow.frameElement === blank && blankWindow.parent === window && blankWindow.top === window, 'frameElement, parent, top');
check(window.frameElement === null && window.length === 1 && window[0] === blankWindow && frames[0] === blankWindow, 'window.frames');
check(blankWindow.innerWidth === 300 && blankWindow.innerHeight === 150, 'default viewport ' + blankWindow.innerWidth + 'x' + blankWindow.innerHeight);
check(blankWindow.document.createElement('p') instanceof blankWindow.HTMLParagraphElement, 'child interfaces');
log.push('blank');

// A navigated iframe: src with query and fragment, resolved against the
// parent's base URL; load fires once, as a task, after the child's load.
const frame = document.createElement('iframe');
frame.style.width = '400px';
frame.style.height = '250px';
frame.style.border = '0';
frame.name = 'child';
let loads = 0;
frame.onload = () => {
  loads++;
  if (loads > 1) { log.push('extra-load'); done(); return; }
  const win = frame.contentWindow, doc = frame.contentDocument;
  check(win !== initialWindow && doc.defaultView === win, 'window switched');
  check(win.childLoaded === 'complete', 'child load ran first');
  check(doc.querySelector('#box').textContent === 'child box', 'contentDocument.querySelector');
  check(win.location.search === '?type=svg' && win.location.hash === '#/charts/1', 'query and hash ' + win.location.href);
  check(win.location.href === new URL('child.html?type=svg#/charts/1', document.baseURI).href, 'resolved src');
  check(frame.src === win.location.href, 'src reflects the resolved URL');
  check(win.name === 'child' && win.frameElement === frame && win.parent === window, 'child window');
  check(window.length === 2 && window[1] === win, 'frames after navigation');
  check(win.innerWidth === 400 && win.innerHeight === 250, 'iframe viewport ' + win.innerWidth + 'x' + win.innerHeight);
  // Expandos and functions cross the realms directly.
  win.expando = {value: 42};
  check(win.readExpando().value === 42, 'expando visible inside');
  check(win.childFunction(21) === 42, 'parent calls child function');
  // A KeyboardEvent made by the parent, dispatched into the child.
  doc.getElementById('input').dispatchEvent(new KeyboardEvent('keydown', {keyCode: 13, key: 'Enter', bubbles: true}));
  check(win.keys.join() === '13:Enter', 'keyCode in child ' + win.keys.join());
  // Each document has its own layout.
  const height = doc.body.getBoundingClientRect().height;
  check(height >= 120, 'child body height ' + height);
  check(win.getComputedStyle(doc.getElementById('box')).backgroundColor === 'rgb(0, 128, 255)', 'child stylesheet');
  log.push('loaded');
  // Removal discards the context: its interval stops.
  setTimeout(() => {
    check(win.ticks > 0, 'child interval ran');
    frame.remove();
    check(frame.contentWindow === null && frame.contentDocument === null && window.length === 1, 'removed context');
    const ticks = win.ticks;
    setTimeout(() => {
      check(win.ticks === ticks, 'child timers stopped');
      check(loads === 1, 'one load event');
      log.push('removed');
      srcdoc();
    }, 40);
  }, 30);
};
frame.src = 'child.html?type=svg#/charts/1';
document.body.appendChild(frame);
const initialWindow = frame.contentWindow;
check(initialWindow !== null && initialWindow.location.href === 'about:blank', 'initial about:blank before navigation');
check(loads === 0, 'no synchronous load with src');

// srcdoc documents inherit the parent's base URL; the child's load event
// waits for its scripts.
const srcdoc = () => {
  const inline = document.createElement('iframe');
  inline.srcdoc = '<p id=s>inline</p><script>window.ran = document.getElementById("s").textContent;</script>';
  inline.onload = () => {
    check(inline.contentWindow.ran === 'inline', 'srcdoc script');
    check(inline.contentDocument.baseURI === document.baseURI, 'srcdoc base URL');
    log.push('srcdoc');
    done();
  };
  document.body.appendChild(inline);
};
