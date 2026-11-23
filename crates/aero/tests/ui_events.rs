#![cfg(feature = "script")]
//! UI event interfaces, document.createEvent, event handler IDL and content
//! attributes, and error reporting (`error`, `unhandledrejection`) — PLAN.md
//! step 6.2.
use aero::script::{ScriptEngine, ScriptResult};
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html";

/// Parses `body` (after a prelude defining `log` and `check(condition,
/// what)`), runs every task and returns the result plus the body's
/// `data-log` attribute, written by `out()` and on `load`.
fn run(engine: &ScriptEngine, body: &str) -> (ScriptResult, String) {
    let html = format!(
        "<!doctype html><head><script>
         var log = [];
         var check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         var out = () => document.body.setAttribute('data-log', log.join());
         addEventListener('load', () => setTimeout(out));
         </script></head>{body}"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(5),
            Some(URL),
            &mut loader,
        )
        .unwrap();
    let node = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(node).kind else {
        unreachable!()
    };
    let log = element.attr("data-log").unwrap_or_default().to_owned();
    (result, log)
}

/// `run`, asserting no script errors.
fn run_log(engine: &ScriptEngine, body: &str) -> String {
    let (result, log) = run(engine, body);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    log
}

fn script(code: &str) -> String {
    format!("<body><div id=target><span id=inner>x</span></div><script>{code}\nout();</script>")
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn ui_events_handlers_and_error_reporting() {
    // cross_realm_events_and_handler_details uses the createRealm test hook.
    let engine = ScriptEngine::with_limits(aero::script::ScriptLimits {
        test_hooks: true,
        ..Default::default()
    })
    .unwrap();
    event_interfaces(&engine);
    mouse_and_keyboard_events(&engine);
    create_event_and_init_methods(&engine);
    handler_idl_attributes(&engine);
    handler_content_attributes(&engine);
    body_and_window_handlers(&engine);
    uncaught_exceptions(&engine);
    unhandled_rejections(&engine);
    todomvc_shaped_flow(&engine);
    cross_realm_events_and_handler_details(&engine);
}

fn event_interfaces(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "const chain = [[UIEvent, Event], [MouseEvent, UIEvent], [WheelEvent, MouseEvent], [PointerEvent, MouseEvent],
               [DragEvent, MouseEvent], [KeyboardEvent, UIEvent], [FocusEvent, UIEvent], [InputEvent, UIEvent],
               [CompositionEvent, UIEvent], [ErrorEvent, Event], [PromiseRejectionEvent, Event], [ProgressEvent, Event],
               [TransitionEvent, Event], [AnimationEvent, Event], [HashChangeEvent, Event], [PopStateEvent, Event]];
             for (const [child, parent] of chain) check(Object.getPrototypeOf(child.prototype) === parent.prototype, child.name);
             const ui = new UIEvent('x', {view: window, detail: 3, bubbles: true});
             check(ui.view === window && ui.detail === 3 && ui.bubbles && ui.which === 0, 'UIEvent');
             try { new UIEvent('x', {view: {}}); check(false, 'view type'); } catch (e) { check(e instanceof TypeError, 'view TypeError'); }
             try { new UIEvent(); check(false, 'type required'); } catch (e) { check(e instanceof TypeError, 'type TypeError'); }
             const wheel = new WheelEvent('wheel', {deltaX: 1.5, deltaY: -2, deltaMode: WheelEvent.DOM_DELTA_LINE, clientX: 4});
             check(wheel.deltaX === 1.5 && wheel.deltaY === -2 && wheel.deltaZ === 0 && wheel.deltaMode === 1 && wheel.clientX === 4, 'WheelEvent');
             check(WheelEvent.DOM_DELTA_PIXEL === 0 && wheel.DOM_DELTA_PAGE === 2, 'delta constants');
             const target = document.getElementById('target');
             const focus = new FocusEvent('focusin', {relatedTarget: target});
             check(focus.relatedTarget === target && new FocusEvent('blur').relatedTarget === null, 'FocusEvent');
             const input = new InputEvent('beforeinput', {data: 'a', inputType: 'insertText', isComposing: true});
             check(input.data === 'a' && input.inputType === 'insertText' && input.isComposing && input.dataTransfer === null, 'InputEvent');
             check(new InputEvent('input').data === null && Array.isArray(input.getTargetRanges()), 'InputEvent defaults');
             const pointer = new PointerEvent('pointerdown', {pointerId: 7, pointerType: 'pen', isPrimary: true, pressure: 0.5, clientX: 2, button: 0});
             check(pointer.pointerId === 7 && pointer.pointerType === 'pen' && pointer.isPrimary && pointer.pressure === 0.5, 'PointerEvent');
             check(pointer.width === 1 && pointer.height === 1 && pointer.tiltX === 0 && pointer.clientX === 2, 'PointerEvent defaults');
             check(new CompositionEvent('compositionend', {data: 'é'}).data === 'é', 'CompositionEvent');
             const error = new Error('boom');
             const errorEvent = new ErrorEvent('error', {message: 'm', filename: 'f.js', lineno: 3, colno: 4, error});
             check(errorEvent.message === 'm' && errorEvent.filename === 'f.js' && errorEvent.lineno === 3 && errorEvent.colno === 4 && errorEvent.error === error, 'ErrorEvent');
             check(new ErrorEvent('error').error === null && new ErrorEvent('error').message === '', 'ErrorEvent defaults');
             const promise = Promise.resolve();
             const rejection = new PromiseRejectionEvent('unhandledrejection', {promise, reason: 'r'});
             check(rejection.promise === promise && rejection.reason === 'r', 'PromiseRejectionEvent');
             try { new PromiseRejectionEvent('x', {}); check(false, 'promise required'); } catch (e) { check(e instanceof TypeError, 'promise TypeError'); }
             const progress = new ProgressEvent('progress', {lengthComputable: true, loaded: 5, total: 10});
             check(progress.lengthComputable && progress.loaded === 5 && progress.total === 10, 'ProgressEvent');
             const transition = new TransitionEvent('transitionend', {propertyName: 'opacity', elapsedTime: 0.5});
             check(transition.propertyName === 'opacity' && transition.elapsedTime === 0.5 && transition.pseudoElement === '', 'TransitionEvent');
             check(new AnimationEvent('animationstart', {animationName: 'spin'}).animationName === 'spin', 'AnimationEvent');
             try { new BeforeUnloadEvent(); check(false, 'BeforeUnloadEvent'); } catch (e) { check(e instanceof TypeError, 'BeforeUnloadEvent illegal'); }
             // Members are configurable accessors on the prototypes, with brand checks.
             const clientX = Object.getOwnPropertyDescriptor(MouseEvent.prototype, 'clientX');
             check(typeof clientX.get === 'function' && clientX.configurable && clientX.enumerable && !('clientX' in new Event('x')), 'accessor');
             try { clientX.get.call(new UIEvent('x')); check(false, 'brand'); } catch (e) { check(e instanceof TypeError, 'brand TypeError'); }
             check(Object.prototype.toString.call(wheel) === '[object WheelEvent]', 'toStringTag');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn mouse_and_keyboard_events(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "const target = document.getElementById('target');
             const click = new MouseEvent('click', {bubbles: true, cancelable: true, clientX: 10.5, clientY: 20, screenX: 30, screenY: 40,
               movementX: 1, movementY: -1, button: 2, buttons: 3, ctrlKey: true, metaKey: true, modifierCapsLock: true, relatedTarget: target});
             check(click.clientX === 10.5 && click.clientY === 20 && click.x === 10.5 && click.y === 20, 'client');
             check(click.screenX === 30 && click.screenY === 40 && click.movementX === 1 && click.movementY === -1, 'screen/movement');
             check(click.pageX === 10.5 && click.pageY === 20 + scrollY, 'page');
             check(click.button === 2 && click.buttons === 3 && click.which === 3 && click.relatedTarget === target, 'buttons');
             check(click.ctrlKey && click.metaKey && !click.shiftKey && !click.altKey, 'modifiers');
             check(click.getModifierState('Control') && click.getModifierState('CapsLock') && !click.getModifierState('Shift') && !click.getModifierState('Bogus'), 'getModifierState');
             check(new MouseEvent('click').which === 1 && new MouseEvent('click').button === 0, 'defaults');
             try { new MouseEvent('click', {clientX: NaN}); check(false, 'restricted double'); } catch (e) { check(e instanceof TypeError, 'NaN TypeError'); }
             try { new MouseEvent('click', {relatedTarget: {}}); check(false, 'relatedTarget'); } catch (e) { check(e instanceof TypeError, 'relatedTarget TypeError'); }
             // offsetX/Y are relative to the target while dispatching.
             target.addEventListener('mousedown', event => log.push('offset:' + (event.offsetX === event.clientX - target.getBoundingClientRect().left)));
             target.dispatchEvent(new MouseEvent('mousedown', {clientX: 50, clientY: 5}));
             const key = new KeyboardEvent('keydown', {key: 'Enter', code: 'Enter', keyCode: 13, charCode: 0, location: KeyboardEvent.DOM_KEY_LOCATION_NUMPAD,
               repeat: true, isComposing: false, shiftKey: true, modifierNumLock: true, bubbles: true});
             check(key.key === 'Enter' && key.code === 'Enter' && key.keyCode === 13 && key.which === 13 && key.charCode === 0, 'key fields');
             check(key.location === 3 && key.repeat && !key.isComposing && key.shiftKey && !key.ctrlKey, 'key flags');
             check(key.getModifierState('Shift') && key.getModifierState('NumLock') && !key.getModifierState('Alt'), 'key modifiers');
             check(new KeyboardEvent('keypress', {charCode: 97}).which === 97 && new KeyboardEvent('keyup').key === '', 'which/defaults');
             check(KeyboardEvent.DOM_KEY_LOCATION_STANDARD === 0 && KeyboardEvent.DOM_KEY_LOCATION_LEFT === 1 && key.DOM_KEY_LOCATION_RIGHT === 2, 'location constants');
             // Only MouseEvent clicks run activation behavior.
             log.push('done');",
        ),
    );
    assert_eq!(log, "offset:true,done");
}

fn create_event_and_init_methods(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "const target = document.getElementById('target');
             const names = {Event: Event, Events: Event, HTMLEvents: Event, SVGEvents: Event, CustomEvent: CustomEvent,
               UIEvent: UIEvent, UIEvents: UIEvent, MouseEvent: MouseEvent, MouseEvents: MouseEvent, KeyboardEvent: KeyboardEvent,
               FocusEvent: FocusEvent, CompositionEvent: CompositionEvent, HashChangeEvent: HashChangeEvent,
               MessageEvent: MessageEvent, DragEvent: DragEvent, BeforeUnloadEvent: BeforeUnloadEvent, mouseevents: MouseEvent, KEYBOARDEVENT: KeyboardEvent};
             for (const [name, constructor] of Object.entries(names)) {
               const event = document.createEvent(name);
               check(Object.getPrototypeOf(event) === constructor.prototype && event.type === '' && !event.isTrusted, 'createEvent ' + name);
             }
             try { document.createEvent('PointerEvent'); check(false, 'unsupported'); } catch (e) { check(e.name === 'NotSupportedError', 'NotSupportedError'); }
             // An uninitialized event cannot be dispatched.
             const raw = document.createEvent('Event');
             try { target.dispatchEvent(raw); check(false, 'uninitialized'); } catch (e) { check(e.name === 'InvalidStateError', 'InvalidStateError'); }
             raw.initEvent('ping', true, true);
             target.addEventListener('ping', event => { log.push('ping:' + event.bubbles + event.cancelable); event.preventDefault(); });
             check(target.dispatchEvent(raw) === false, 'initialized dispatch');
             const custom = document.createEvent('CustomEvent');
             custom.initCustomEvent('custom', false, false, {n: 1});
             check(custom.type === 'custom' && custom.detail.n === 1, 'initCustomEvent');
             const ui = document.createEvent('UIEvents');
             ui.initUIEvent('ui', true, false, window, 5);
             check(ui.type === 'ui' && ui.bubbles && ui.view === window && ui.detail === 5, 'initUIEvent');
             const mouse = document.createEvent('MouseEvents');
             mouse.initMouseEvent('click', true, true, window, 1, 10, 20, 30, 40, true, false, true, false, 1, target);
             check(mouse.screenX === 10 && mouse.screenY === 20 && mouse.clientX === 30 && mouse.clientY === 40, 'initMouseEvent coords');
             check(mouse.ctrlKey && !mouse.altKey && mouse.shiftKey && !mouse.metaKey && mouse.button === 1 && mouse.relatedTarget === target, 'initMouseEvent rest');
             target.addEventListener('click', event => log.push('click:' + event.clientX));
             target.dispatchEvent(mouse);
             const key = document.createEvent('KeyboardEvent');
             key.initKeyboardEvent('keydown', true, true, window, 'a', 0, false, true, false, false);
             check(key.type === 'keydown' && key.key === 'a' && key.altKey && key.getModifierState('Alt'), 'initKeyboardEvent');
             const before = document.createEvent('BeforeUnloadEvent');
             before.returnValue = 'stay';
             check(before.returnValue === 'stay', 'BeforeUnloadEvent.returnValue');
             // init methods do nothing while the event is dispatched.
             target.addEventListener('locked', event => { event.initEvent('changed', false, false); log.push('locked:' + event.type); });
             target.dispatchEvent(new Event('locked'));
             log.push('done');",
        ),
    );
    assert_eq!(log, "ping:truetrue,click:30,locked:locked,done");
}

fn handler_idl_attributes(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "const target = document.getElementById('target');
             const descriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onclick');
             check(descriptor && descriptor.configurable && descriptor.enumerable && typeof descriptor.get === 'function', 'onclick accessor');
             check('onkeydown' in target && 'oninput' in document && 'onload' in window && 'onunhandledrejection' in window, 'in');
             check(!('ontouchstart' in window) && !('ontouchstart' in target) && !('onhashchange' in target), 'absent');
             check(Object.getOwnPropertyDescriptor(window, 'onerror').configurable, 'window accessor');
             check(target.onclick === null && window.onmessage === null && document.onreadystatechange === null, 'null default');
             // A listener added first runs first; the handler keeps its place when replaced.
             target.addEventListener('click', () => log.push('listener1'));
             const first = function (event) { log.push('first:' + (this === target) + (event.type === 'click')); };
             target.onclick = first;
             target.addEventListener('click', () => log.push('listener2'));
             check(target.onclick === first, 'get');
             target.dispatchEvent(new MouseEvent('click'));
             target.onclick = () => { log.push('second'); return false; };
             const result = target.dispatchEvent(new MouseEvent('click', {cancelable: true}));
             log.push('canceled:' + !result);
             // Non-callable values: primitives become null, objects are kept but do nothing.
             target.onclick = 5;
             check(target.onclick === null, 'primitive null');
             const object = {handleEvent() { log.push('object'); }};
             target.onclick = object;
             check(target.onclick === object, 'object kept');
             target.dispatchEvent(new MouseEvent('click'));
             target.onclick = null;
             target.dispatchEvent(new MouseEvent('click'));
             // Returning true does not cancel; mouseover keeps the false rule too.
             document.onkeydown = () => true;
             log.push('doc:' + document.dispatchEvent(new KeyboardEvent('keydown', {cancelable: true})));
             window.onresize = event => { log.push('resize:' + (event.currentTarget === window)); };
             window.dispatchEvent(new UIEvent('resize'));
             check(Object.getOwnPropertyDescriptor(Document.prototype, 'onclick').get.call(document) === null, 'document getter');
             try { descriptor.get.call({}); check(false, 'brand'); } catch (e) { check(e instanceof TypeError, 'brand TypeError'); }",
        ),
    );
    assert_eq!(
        log,
        "listener1,first:truetrue,listener2,listener1,second,listener2,canceled:true,listener1,listener2,listener1,listener2,doc:true,resize:true"
    );
}

fn handler_content_attributes(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "<body><form id=form><button id=button type=button
           onclick=\"log.push('attr:' + id + ':' + (this === event.currentTarget) + ':' + typeof getElementById + ':' + marker); return false\">b</button></form>
         <div id=late>late</div>
         <div id=broken onclick='this is not javascript'>broken</div>
         <script>
         const button = document.getElementById('button');
         document.getElementById('form').marker = 'form-scope';
         // The parser-made handler runs before listeners script added afterwards.
         button.addEventListener('click', () => log.push('listener'));
         log.push('canceled:' + !button.dispatchEvent(new MouseEvent('click', {cancelable: true})));
         check(typeof button.onclick === 'function' && button.onclick.name === 'onclick', 'compiled');
         check(String(button.onclick).startsWith('function onclick(event) {'), 'source ' + String(button.onclick));
         // setAttribute replaces the body in place; removeAttribute clears it.
         button.setAttribute('onclick', \"log.push('replaced')\");
         button.dispatchEvent(new MouseEvent('click'));
         button.removeAttribute('onclick');
         check(button.onclick === null, 'removed');
         button.dispatchEvent(new MouseEvent('click'));
         // An attribute set by script goes after existing listeners.
         const late = document.getElementById('late');
         late.addEventListener('focus', () => log.push('late-listener'));
         late.setAttribute('ONFOCUS', \"log.push('late-attr')\");
         late.dispatchEvent(new FocusEvent('focus'));
         // Setting the IDL attribute replaces the content attribute's handler.
         late.onfocus = () => log.push('late-idl');
         late.dispatchEvent(new FocusEvent('focus'));
         check(late.getAttribute('onfocus') === \"log.push('late-attr')\", 'attribute kept');
         // A body that does not compile reports a SyntaxError and leaves null.
         const broken = document.getElementById('broken');
         let reported = null;
         window.addEventListener('error', event => { reported = event.error; event.preventDefault(); });
         check(broken.onclick === null && reported instanceof SyntaxError, 'syntax error');
         // Elements made by innerHTML get handlers too.
         late.innerHTML = '<i id=made onclick=\"log.push(\\'made:\\' + tagName)\">i</i>';
         document.getElementById('made').dispatchEvent(new MouseEvent('click', {bubbles: true}));
         out();
         </script>",
    );
    assert_eq!(
        log,
        "attr:button:true:function:form-scope,listener,canceled:true,replaced,listener,listener,late-listener,late-attr,late-listener,late-idl,made:I"
    );
}

fn body_and_window_handlers(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "<body onload=\"log.push('body-load:' + (this === window) + ':' + typeof event)\" onclick=\"log.push('body-click')\"
               onhashchange=\"log.push('hash')\"><script>
         check(typeof window.onload === 'function' && document.body.onload === window.onload, 'body forwards to window');
         check(typeof document.body.onclick === 'function' && window.onclick === null, 'body own handler');
         document.body.dispatchEvent(new MouseEvent('click'));
         location.hash = '#x';
         // window.onerror from a body attribute takes the five arguments.
         document.body.setAttribute('onerror', \"log.push('onerror:' + typeof event + ':' + source + ':' + lineno + ':' + colno + ':' + error.message); return true\");
         window.dispatchEvent(new ErrorEvent('error', {message: 'msg', filename: 'f.js', lineno: 1, colno: 2, error: new Error('e'), cancelable: true}));
         // An element's onerror gets the event.
         const image = document.createElement('img');
         image.setAttribute('onerror', \"log.push('img:' + (event instanceof Event))\");
         image.dispatchEvent(new Event('error'));
         // A DOMParser document's body forwards to no window.
         const parsed = new DOMParser().parseFromString('<body onload=\"x()\">', 'text/html');
         check(parsed.body.onload === null, 'no window');
         // onbeforeunload: a returned string cancels and becomes returnValue.
         window.onbeforeunload = () => 'leave?';
         const before = document.createEvent('BeforeUnloadEvent');
         before.initEvent('beforeunload', false, true);
         window.dispatchEvent(before);
         log.push('beforeunload:' + before.defaultPrevented + ':' + before.returnValue);
         window.onbeforeunload = () => undefined;
         const kept = document.createEvent('BeforeUnloadEvent');
         kept.initEvent('beforeunload', false, true);
         window.dispatchEvent(kept);
         log.push('kept:' + kept.defaultPrevented);
         </script>",
    );
    assert_eq!(
        log,
        "body-click,onerror:string:f.js:1:2:e,img:true,beforeunload:true:leave?,kept:false,body-load:true:object,hash"
    );
}

fn uncaught_exceptions(engine: &ScriptEngine) {
    // Canceled error events are not script errors.
    let log = run_log(
        engine,
        "<body><script>
         window.onerror = (message, source, lineno, colno, error) => {
           log.push('onerror:' + message + ':' + source.includes(location.href) + ':' + (lineno > 0) + ':' + error.message);
           return true;
         };
         window.addEventListener('error', event => log.push('listener:' + (event instanceof ErrorEvent) + ':' + event.isTrusted + ':' + event.cancelable));
         </script><script>throw new Error('script');</script><script>
         document.body.addEventListener('click', () => { throw new TypeError('listener'); });
         document.body.dispatchEvent(new MouseEvent('click'));
         setTimeout(() => { throw new RangeError('timer'); });
         reportError(new Error('reported'));
         </script>",
    );
    assert_eq!(
        log,
        "onerror:Uncaught Error: script:true:true:script,listener:true:true:true,\
         onerror:Uncaught TypeError: listener:true:true:listener,listener:true:true:true,\
         onerror:Uncaught Error: reported:true:true:reported,listener:true:true:true,\
         onerror:Uncaught RangeError: timer:true:true:timer,listener:true:true:true"
    );
    // Uncanceled ones still are, and an exception inside an error handler is
    // reported without another error event.
    let (result, log) = run(
        engine,
        "<body><script>
         let depth = 0;
         window.addEventListener('error', event => { log.push('error:' + event.error.message); if (depth++ === 0) throw new Error('nested'); });
         </script><script>throw new Error('first');</script>
         <script type=module>throw new Error('module');</script>",
    );
    assert_eq!(log, "error:first,error:module");
    let joined = result.errors.join("\n");
    for expected in ["first", "nested", "module"] {
        assert!(joined.contains(expected), "{expected}: {joined}");
    }
}

fn unhandled_rejections(engine: &ScriptEngine) {
    let (result, log) = run(
        engine,
        "<body><script>
         window.onunhandledrejection = event => {
           log.push('handler:' + (event instanceof PromiseRejectionEvent) + ':' + event.reason + ':' + (event.promise instanceof Promise));
           if (event.reason === 'quiet') event.preventDefault();
         };
         Promise.reject('quiet');
         Promise.reject('loud');
         Promise.reject('handled').catch(() => log.push('caught'));
         </script>",
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(log, "caught,handler:true:quiet:true,handler:true:loud:true");
    let errors: Vec<_> = result
        .console
        .iter()
        .filter(|message| message.level == "error")
        .map(|message| message.text.as_str())
        .collect();
    assert_eq!(
        errors,
        ["Uncaught (in promise) loud"],
        "{:?}",
        result.console
    );
}

fn todomvc_shaped_flow(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "<body><input class=new-todo><ul class=todo-list></ul><script>
         const input = document.querySelector('.new-todo'), list = document.querySelector('.todo-list');
         input.addEventListener('keypress', event => {
           if (event.keyCode !== 13 && event.which !== 13) return;
           const item = document.createElement('li');
           item.textContent = input.getAttribute('value');
           list.appendChild(item);
         });
         input.setAttribute('value', 'Buy milk');
         input.dispatchEvent(new Event('change', {bubbles: true}));
         input.dispatchEvent(new KeyboardEvent('keypress', {keyCode: 13, which: 13, key: 'Enter', bubbles: true, cancelable: true}));
         input.dispatchEvent(new KeyboardEvent('keypress', {keyCode: 65, key: 'a', bubbles: true}));
         log.push(list.children.length + ':' + list.firstElementChild.textContent);
         out();
         </script>",
    );
    assert_eq!(log, "1:Buy milk");
}

fn cross_realm_events_and_handler_details(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        "<body onload=\"log.push('load-scope:' + typeof getElementById)\"><a id=link href=#start>a</a><script>
         const child = globalThis[Symbol.for('aero.agent')].createRealm();
         // Event interfaces share their brand across realms.
         const clientX = Object.getOwnPropertyDescriptor(MouseEvent.prototype, 'clientX').get;
         check(clientX.call(new child.MouseEvent('x', {clientX: 3})) === 3, 'cross-realm getter');
         check(CustomEvent.prototype.initCustomEvent && Object.getOwnPropertyDescriptor(CustomEvent.prototype, 'detail').get.call(new child.CustomEvent('c', {detail: 4})) === 4, 'custom detail');
         document.getElementById('link').dispatchEvent(new child.MouseEvent('click', {bubbles: true, cancelable: true}));
         log.push(location.hash);
         child.onerror = function () { log.push('child-onerror:' + arguments.length); };
         child.dispatchEvent(new ErrorEvent('error', {message: 'm'}));
         child.onerror = null;
         // A listener's exception is reported to its callback's realm.
         const reached = [];
         const parentError = event => { reached.push('parent'); event.preventDefault(); };
         const childError = event => { reached.push('child'); event.preventDefault(); };
         addEventListener('error', parentError);
         child.addEventListener('error', childError);
         const node = child.document.createElement('div');
         node.addEventListener('x', () => { throw new Error('p'); });
         node.addEventListener('y', new child.Function('throw new Error(\"c\")'));
         node.dispatchEvent(new child.Event('x'));
         node.dispatchEvent(new Event('y'));
         removeEventListener('error', parentError);
         child.removeEventListener('error', childError);
         log.push(reached.join('+'));
         // Handler listeners take the default passive value.
         window.onwheel = event => event.preventDefault();
         log.push('wheel:' + window.dispatchEvent(new WheelEvent('wheel', {cancelable: true})));
         window.onwheel = null;
         // Removing an absent on* attribute leaves the handler alone.
         const div = document.createElement('div'), handler = () => 0;
         div.onclick = handler;
         div.removeAttribute('onclick');
         window.onhashchange = handler;
         document.body.removeAttribute('onhashchange');
         check(div.onclick === handler && window.onhashchange === handler, 'absent removeAttribute');
         window.onhashchange = null;
         check(new TransitionEvent('t', {elapsedTime: 0.1}).elapsedTime === 0.1, 'elapsedTime is a double');
         let threw = false;
         try { document.createEvent('Event').initEvent(); } catch (error) { threw = error instanceof TypeError; }
         check(threw, 'initEvent requires a type');
         </script>",
    );
    assert_eq!(
        log,
        "#start,child-onerror:5,parent+child,wheel:true,load-scope:undefined"
    );
}
