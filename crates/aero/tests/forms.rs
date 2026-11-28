#![cfg(feature = "script")]
//! HTML element interfaces, form controls, activation behavior, focus and the
//! HTMLElement members (dataset, innerText, offset*) — PLAN.md step 6.3.
use aero::script::{ScriptEngine, ScriptResult};
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html";

/// Parses `body` (after a prelude defining `log`, `check(condition, what)`
/// and `out()`), runs every task and returns the result plus the body's
/// `data-log` attribute, written by `out()`.
fn run(engine: &ScriptEngine, body: &str) -> (ScriptResult, String) {
    let html = format!(
        "<!doctype html><head><script>
         var log = [];
         var check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         var throws = (f, name, what) => {{ try {{ f(); }} catch (e) {{ check(e.name === name, what + ': ' + e.name); return; }} check(false, what + ' did not throw'); }};
         var out = () => document.body.setAttribute('data-log', log.join());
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

fn script(markup: &str, code: &str) -> String {
    format!("<body>{markup}<script>{code}\nout();</script>")
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn forms_elements_and_focus() {
    let engine = ScriptEngine::new().unwrap();
    element_interfaces(&engine);
    input_values(&engine);
    checkbox_radio_and_activation(&engine);
    select_and_textarea(&engine);
    forms_submission_and_reset(&engine);
    group_and_dirty_state(&engine);
    html_element_members(&engine);
    focus_and_blur(&engine);
    other_elements(&engine);
    rendering_reads_live_state(&engine);
    todomvc_es5_flow(&engine);
}

fn element_interfaces(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=d></div><svg id=v><rect id=rc /></svg>",
            "check(document.getElementById('v') instanceof SVGSVGElement && document.getElementById('rc') instanceof SVGGraphicsElement
               && !(document.getElementById('v') instanceof HTMLElement), 'svg');
             const svg = tag => document.createElementNS('http://www.w3.org/2000/svg', tag);
             check(svg('a') instanceof SVGAElement && svg('rect') instanceof SVGRectElement && svg('rect') instanceof SVGGeometryElement
               && svg('tspan') instanceof SVGTSpanElement && svg('linearGradient') instanceof SVGGradientElement
               && !(svg('title') instanceof SVGGraphicsElement) && svg('title') instanceof SVGTitleElement
               && Object.prototype.toString.call(svg('path')) === '[object SVGPathElement]', 'svg element interfaces');
             check(document.createElement('iframe') instanceof HTMLIFrameElement && document.createElement('iframe').contentWindow === null, 'iframe stub');
             const pairs = {div: HTMLDivElement, span: HTMLSpanElement, p: HTMLParagraphElement, h3: HTMLHeadingElement,
               ul: HTMLUListElement, li: HTMLLIElement, label: HTMLLabelElement, img: HTMLImageElement, canvas: HTMLCanvasElement,
               body: HTMLBodyElement, html: HTMLHtmlElement, head: HTMLHeadElement, title: HTMLTitleElement, meta: HTMLMetaElement,
               table: HTMLTableElement, tr: HTMLTableRowElement, td: HTMLTableCellElement, tbody: HTMLTableSectionElement,
               input: HTMLInputElement, textarea: HTMLTextAreaElement, select: HTMLSelectElement, option: HTMLOptionElement,
               button: HTMLButtonElement, form: HTMLFormElement, progress: HTMLProgressElement, details: HTMLDetailsElement,
               dialog: HTMLDialogElement, a: HTMLAnchorElement, section: HTMLElement, nosuchtag: HTMLUnknownElement,
               'my-widget': HTMLElement};
             for (const [tag, constructor] of Object.entries(pairs)) {
               const element = document.createElement(tag);
               check(Object.getPrototypeOf(element) === constructor.prototype, tag);
               check(element instanceof HTMLElement && element instanceof Element, tag + ' chain');
             }
             check(HTMLElement !== Element && Object.getPrototypeOf(HTMLElement.prototype) === Element.prototype, 'distinct HTMLElement');
             check(Object.prototype.toString.call(document.getElementById('d')) === '[object HTMLDivElement]', 'toStringTag');
             // Accessors are configurable prototype properties (React's value tracker wraps them).
             const value = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
             check(value.configurable && value.enumerable && typeof value.get === 'function' && typeof value.set === 'function', 'value accessor');
             check(!Object.prototype.hasOwnProperty.call(document.createElement('input'), 'value'), 'no own value');
             throws(() => value.get.call(document.createElement('div')), 'TypeError', 'brand');
             throws(() => new HTMLInputElement(), 'TypeError', 'illegal constructor');
             const image = new Image(30, 20);
             check(image instanceof HTMLImageElement && image.width === 30 && image.height === 20 && image.getAttribute('width') === '30', 'Image');
             check(image.complete && image.naturalWidth === 0, 'image state');
             image.src = 'pic.png';
             check(image.src === 'https://example.test/app/pic.png', 'src resolved');
             const option = new Option('Label', 'v', true, false);
             check(option instanceof HTMLOptionElement && option.text === 'Label' && option.value === 'v' && option.defaultSelected, 'Option');
             const canvas = document.createElement('canvas');
             check(canvas.width === 300 && canvas.height === 150 && canvas.getContext('2d') instanceof CanvasRenderingContext2D, 'canvas');
             canvas.width = 10;
             check(canvas.getAttribute('width') === '10', 'canvas width');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn input_values(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<input id=t value=initial>",
            "const t = document.getElementById('t');
             check(t.type === 'text' && t.value === 'initial' && t.defaultValue === 'initial', 'initial');
             t.defaultValue = 'changed';
             check(t.value === 'changed', 'clean value follows the attribute');
             t.value = 'a\\nb\\rc';
             check(t.value === 'abc' && t.getAttribute('value') === 'changed', 'sanitized dirty value');
             t.defaultValue = 'again';
             check(t.value === 'abc', 'dirty value stays');
             check(t.selectionStart === 3 && t.selectionEnd === 3 && t.selectionDirection === 'none', 'selection at end');
             t.setSelectionRange(1, 2, 'backward');
             check(t.selectionStart === 1 && t.selectionEnd === 2 && t.selectionDirection === 'backward', 'setSelectionRange');
             t.select();
             check(t.selectionStart === 0 && t.selectionEnd === 3, 'select');
             t.value = null;
             check(t.value === '', 'null is empty');
             const make = (type, attributes = {}) => {
               const input = document.createElement('input');
               input.type = type;
               for (const [name, value] of Object.entries(attributes)) input.setAttribute(name, value);
               return input;
             };
             const number = make('NUMBER');
             check(number.type === 'number', 'canonical type');
             number.value = '1e3';
             check(number.value === '1e3' && number.valueAsNumber === 1000, 'number');
             number.value = 'abc';
             check(number.value === '' && Number.isNaN(number.valueAsNumber), 'invalid number');
             number.valueAsNumber = 2.5;
             check(number.value === '2.5', 'valueAsNumber setter');
             number.stepUp(2);
             check(number.value === '4.5', 'stepUp');
             throws(() => number.selectionStart = 0, 'InvalidStateError', 'no selection for number');
             check(number.selectionStart === null, 'selectionStart null');
             const range = make('range', {min: '0', max: '10', step: '2'});
             check(range.value === '6', 'range default is the stepped midpoint');
             range.value = '15';
             check(range.value === '10', 'range clamped');
             range.value = '3';
             check(range.value === '4', 'range stepped');
             check(make('color').value === '#000000', 'color default');
             const color = make('color'); color.value = '#ABCDEF';
             check(color.value === '#abcdef', 'color lowercased');
             const date = make('date'); date.value = '2024-02-30';
             check(date.value === '', 'invalid date');
             date.value = '2024-02-29';
             check(date.valueAsNumber === Date.UTC(2024, 1, 29) && date.valueAsDate.getUTCDate() === 29, 'date');
             const email = make('email'); email.value = '  a@b.c \\n';
             check(email.value === 'a@b.c', 'email trimmed');
             const checkbox = make('checkbox');
             check(checkbox.value === 'on', 'default/on');
             checkbox.value = 'yes';
             check(checkbox.getAttribute('value') === 'yes', 'default mode sets the attribute');
             const file = make('file');
             throws(() => file.value = 'x', 'InvalidStateError', 'file value');
             const placeholder = make('text', {placeholder: 'p', maxlength: '5', min: '1'});
             check(placeholder.placeholder === 'p' && placeholder.maxLength === 5 && placeholder.min === '1' && placeholder.size === 20, 'reflection');
             placeholder.disabled = true; placeholder.readOnly = true; placeholder.required = true;
             check(placeholder.hasAttribute('disabled') && placeholder.hasAttribute('readonly') && placeholder.hasAttribute('required'), 'boolean reflection');
             const clone = t.cloneNode();
             check(clone.value === '', 'clones copy the dirty value');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn checkbox_radio_and_activation(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<input type=checkbox id=c><input type=radio name=g id=r1 checked><input type=radio name=g id=r2>
             <label id=l>Label <input type=checkbox id=inner></label><label for=c id=lf>For</label>
             <input type=checkbox id=dis disabled>",
            "const c = document.getElementById('c');
             c.addEventListener('click', e => log.push('click:' + c.checked));
             c.addEventListener('input', e => log.push('input'));
             c.addEventListener('change', e => log.push('change:' + e.bubbles));
             c.click();
             check(c.checked && !c.defaultChecked, 'toggled');
             c.addEventListener('click', e => e.preventDefault(), {once: true});
             c.click();
             check(c.checked, 'canceled click reverts');
             c.indeterminate = true;
             c.click();
             check(!c.checked && !c.indeterminate, 'indeterminate cleared');
             c.checked = true;
             c.defaultChecked = false;
             check(c.checked, 'dirty checkedness');
             const r1 = document.getElementById('r1'), r2 = document.getElementById('r2');
             r2.addEventListener('change', () => log.push('r2change'));
             r2.click();
             check(r2.checked && !r1.checked, 'radio group');
             r2.click();
             r1.checked = true;
             check(!r2.checked, 'setting checked unchecks the group');
             document.getElementById('l').click();
             check(document.getElementById('inner').checked, 'label click checks its control');
             document.getElementById('lf').click();
             check(!c.checked, 'label for');
             check(document.getElementById('lf').control === c && c.labels.length === 1 && c.labels[0].id === 'lf', 'labels');
             const disabled = document.getElementById('dis');
             disabled.click();
             check(!disabled.checked, 'disabled ignores click()');
             // A dispatched MouseEvent click also activates; a plain Event does not.
             c.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
             c.dispatchEvent(new Event('click', {bubbles: true}));
             check(c.checked, 'MouseEvent activation');",
        ),
    );
    assert_eq!(
        log,
        "click:true,input,change:true,click:false,click:false,input,change:true,r2change,click:false,input,change:true,click:true,input,change:true,click:true"
    );
}

fn select_and_textarea(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<select id=s><option value=a>A<optgroup label=g><option id=b selected>  B   b </option></optgroup><option disabled>C</select>
             <select id=m multiple><option selected>x<option selected>y<option>z</select>
             <select id=e><option disabled>first<option>second</select>
             <textarea id=t>line1\r\nline2</textarea>",
            "const s = document.getElementById('s'), b = document.getElementById('b');
             check(s.type === 'select-one' && s.length === 3 && s.options.length === 3, 'options');
             check(s.selectedIndex === 1 && s.value === 'B b' && b.selected && b.text === 'B b' && b.index === 1, 'selected option');
             s.value = 'a';
             check(s.selectedIndex === 0 && !b.selected && s.options[0].selected, 'value setter');
             s.selectedIndex = 2;
             check(s.value === 'C', 'selectedIndex setter');
             s.options[1].selected = true;
             check(s.selectedIndex === 1 && s.selectedOptions.length === 1 && s.selectedOptions[0] === b, 'option.selected');
             s.add(new Option('D', 'd'));
             s.add(new Option('Z', 'z'), 0);
             check(s.length === 5 && s.options[0].value === 'z' && s.options[4].value === 'd', 'add');
             s.remove(0);
             s.options.length = 2;
             check(s.length === 2 && s.options.item(1) === b, 'remove and length');
             s.options.selectedIndex = 0;
             check(s.value === 'a', 'collection selectedIndex');
             check(Object.prototype.toString.call(s.options) === '[object HTMLOptionsCollection]', 'collection type');
             const m = document.getElementById('m');
             check(m.type === 'select-multiple' && m.selectedIndex === 0 && m.selectedOptions.length === 2, 'multiple');
             m.options[2].selected = true;
             check(m.selectedOptions.length === 3, 'multiple keeps selections');
             check(document.getElementById('e').value === 'second', 'first enabled option');
             const t = document.getElementById('t');
             check(t.value === 'line1\\nline2' && t.defaultValue === 'line1\\nline2' && t.textLength === 11, 'textarea');
             t.defaultValue = 'x\\ry';
             check(t.value === 'x\\ny', 'raw value normalized');
             t.defaultValue = 'line1\\nline2';
             t.value = 'a\\r\\nb';
             check(t.value === 'a\\nb' && t.textContent === 'line1\\nline2' && t.selectionStart === 3, 'textarea dirty value');
             t.defaultValue = 'other';
             check(t.value === 'a\\nb' && t.type === 'textarea' && t.rows === 2 && t.cols === 20, 'textarea defaults');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn forms_submission_and_reset(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<form id=f action=search><input name=q value=x><input type=checkbox name=c checked><input type=checkbox name=u>
               <select name=s><option>one<option selected>two</select><textarea name=t>txt</textarea>
               <button id=b name=go value=1>Go</button><input type=reset id=r><input name=dis disabled value=no>
               <fieldset id=fs><input name=inner value=i></fieldset></form>
             <input form=f name=outside value=o id=o>",
            "const f = document.getElementById('f');
             check(f.elements.length === 11 && f.length === 11 && f.elements.namedItem('q').value === 'x', 'elements');
             check(f.elements.outside === document.getElementById('o') && document.getElementById('o').form === f, 'form attribute');
             check(f.method === 'get' && f.action === 'https://example.test/app/search' && f.enctype === 'application/x-www-form-urlencoded', 'attributes');
             check(document.getElementById('fs').elements.length === 1 && document.forms.length === 1 && document.forms[0] === f, 'collections');
             const data = new FormData(f);
             check([...data.keys()].join() === 'q,c,s,t,inner,outside' && data.get('s') === 'two' && data.get('c') === 'on', 'form data');
             const submitter = new FormData(f, document.getElementById('b'));
             check(submitter.get('go') === '1', 'submitter entry');
             f.addEventListener('submit', e => { log.push('submit:' + (e.submitter && e.submitter.id) + ':' + (e instanceof SubmitEvent)); e.preventDefault(); });
             f.addEventListener('reset', () => log.push('reset'));
             document.getElementById('b').click();
             f.requestSubmit();
             throws(() => f.requestSubmit(document.getElementById('o')), 'TypeError', 'non-submit submitter');
             f.elements.q.value = 'typed';
             f.elements.c.checked = false;
             f.elements.s.selectedIndex = 0;
             document.getElementById('r').click();
             check(f.elements.q.value === 'x' && f.elements.c.checked && f.elements.s.value === 'two', 'reset restores defaults');
             f.addEventListener('reset', e => e.preventDefault(), {once: true});
             f.elements.q.value = 'kept';
             f.reset();
             check(f.elements.q.value === 'kept', 'canceled reset');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "submit:b:true,submit:null:true,reset,reset,ok");
}

/// Radio group exclusivity and option selectedness from attributes, dirty
/// flags kept per element, the explicit no-selection state, type changes,
/// output and image-button form behaviour, label focus and setRangeText.
fn group_and_dirty_state(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<form id=f><input type=radio name=g id=g1 checked><input type=radio name=g id=g2 checked>
               <input type=radio name=h id=h1 checked><input type=radio name=h id=h2>
               <input type=radio name=k id=k1 checked><input type=radio name=k id=k2>
               <select id=s><option id=o1>a<option id=o2>b<option id=o3>c</select>
               <output id=out>dflt</output><input type=image name=im id=im><input id=t value=abc></form>
             <label for=lt id=lab>L</label><input id=lt>",
            "const $ = id => document.getElementById(id);
             check(!$('g1').checked && $('g2').checked, 'parsed group keeps the last checked');
             $('h2').setAttribute('checked', '');
             check(!$('h1').checked && $('h2').checked, 'checked attribute unchecks the group');
             $('k2').checked = true;
             $('k1').removeAttribute('checked');
             $('k1').setAttribute('checked', '');
             check($('k1').checked && !$('k2').checked, 'an unchecked group member stays clean');
             const extra = document.createElement('input');
             extra.type = 'radio'; extra.name = 'k'; extra.defaultChecked = true;
             $('f').append(extra);
             check(extra.checked && !$('k1').checked, 'inserted checked radio unchecks the group');
             const s = $('s');
             $('o1').selected = true;
             $('o3').setAttribute('selected', '');
             check(s.selectedIndex === 2, 'deselected option stays clean');
             s.selectedIndex = -1;
             check(s.selectedIndex === -1 && s.value === '' && s.selectedOptions.length === 0, 'no selection');
             s.value = 'b';
             check(s.selectedIndex === 1, 'value setter');
             s.value = 'zzz';
             check(s.selectedIndex === -1 && s.value === '', 'unmatched value');
             s.add(new Option('d'));
             check(s.selectedIndex === 0, 'option insertion reruns the selectedness algorithm');
             const o = new Option('t', 'v', true, false);
             check(!o.selected && o.defaultSelected, 'Option() selectedness');
             const t = $('t');
             t.value = 'dirty';
             t.type = 'checkbox';
             check(t.getAttribute('value') === 'dirty' && t.value === 'dirty', 'value mode to default');
             t.setAttribute('value', 'attr');
             t.type = 'text';
             check(t.value === 'attr', 'default mode to value clears the dirty flag');
             $('out').value = 'changed';
             $('f').reset();
             check($('out').value === 'dflt' && $('out').defaultValue === 'dflt', 'output reset');
             check([...new FormData($('f'), $('im')).keys()].join() === 'g,h,im.x,im.y,k' && $('h2').checked && extra.checked, 'image submitter coordinates');
             $('lab').click();
             check(document.activeElement === $('lt'), 'label click focuses its control');
             $('lt').value = 'abc';
             throws(() => $('lt').setRangeText('x', 10, 5), 'IndexSizeError', 'start after end');
             $('lt').setRangeText('x', 1, 10);
             check($('lt').value === 'ax', 'range clamped');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn html_element_members(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=d data-foo-bar=1 data-x=2 title=t lang=en><p>One <b>two</b></p><p>Three</p><span hidden>no</span><div>four<br>five</div></div>
             <div id=box style='position:relative; margin:10px; padding:5px; width:100px; height:50px'><span id=inner style='display:block; height:20px'>x</span></div>
             <a id=link href=#x>x</a><button id=btn>b</button><table><tr><td>a<td>b<tr><td>c</table>",
            "const d = document.getElementById('d');
             check(d.dataset.fooBar === '1' && d.dataset.x === '2' && 'fooBar' in d.dataset, 'dataset get');
             d.dataset.newValue = 'v';
             check(d.getAttribute('data-new-value') === 'v', 'dataset set');
             delete d.dataset.x;
             check(!d.hasAttribute('data-x') && Object.keys(d.dataset).join() === 'fooBar,newValue', 'dataset delete and keys');
             throws(() => { d.dataset['bad-name'] = 1; }, 'SyntaxError', 'dataset name');
             check(d.dataset === d.dataset, 'dataset identity');
             check(d.title === 't' && d.lang === 'en' && d.dir === '' && !d.hidden && d.accessKey === '', 'global attributes');
             d.hidden = true; d.dir = 'RTL';
             check(d.hasAttribute('hidden') && d.dir === 'rtl', 'reflection');
             d.hidden = false;
             check(d.tabIndex === -1 && document.getElementById('link').tabIndex === 0 && document.getElementById('btn').tabIndex === 0, 'tabIndex');
             d.tabIndex = 3;
             check(d.getAttribute('tabindex') === '3' && d.tabIndex === 3, 'tabIndex set');
             check(document.getElementById('link').draggable && !d.draggable, 'draggable');
             log.push(JSON.stringify(d.innerText));
             log.push(JSON.stringify(document.querySelector('table').innerText));
             const box = document.getElementById('box'), inner = document.getElementById('inner');
             check(box.offsetWidth === 110 && box.offsetHeight === 60, 'offset size ' + box.offsetWidth + 'x' + box.offsetHeight);
             check(inner.offsetParent === box && inner.offsetTop === 5 && inner.offsetLeft === 5, 'offset position ' + inner.offsetTop);
             check(box.offsetParent === document.body && document.body.offsetParent === null, 'offsetParent');
             const detached = document.createElement('div');
             detached.innerText = 'a\\nb';
             check(detached.innerHTML === 'a<br>b' && detached.innerText === 'ab' && detached.offsetWidth === 0, 'detached innerText');
             inner.outerText = 'replaced';
             check(box.textContent === 'replaced' && !inner.isConnected, 'outerText');",
        ),
    );
    assert_eq!(log, r#""One two\n\nThree\n\nfour\nfive","a\tb\nc""#);
}

fn focus_and_blur(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<input id=a autofocus><input id=b><div id=plain>p</div><div id=tab tabindex=0>t</div><button id=off disabled>x</button>",
            "check(document.activeElement === document.body, 'autofocus waits for the parsed document');
             addEventListener('load', () => {
             const a = document.getElementById('a'), b = document.getElementById('b');
             check(document.activeElement === a && a.matches(':focus'), 'autofocus');
             for (const element of [a, b]) {
               for (const type of ['focus', 'blur', 'focusin', 'focusout']) {
                 element.addEventListener(type, e => log.push(type + ':' + element.id + ':' + (e.relatedTarget && e.relatedTarget.id) + ':' + (e instanceof FocusEvent)));
               }
             }
             document.body.addEventListener('focusin', e => log.push('body-focusin:' + e.target.id));
             b.focus();
             check(document.activeElement === b && b.matches(':focus') && !a.matches(':focus'), 'focus moved');
             b.focus();
             document.getElementById('plain').focus();
             check(document.activeElement === b, 'not focusable');
             document.getElementById('off').focus();
             check(document.activeElement === b, 'disabled');
             document.getElementById('tab').focus();
             check(document.activeElement.id === 'tab', 'tabindex focusable');
             document.getElementById('tab').blur();
             check(document.activeElement === document.body, 'blur');
             b.focus();
             b.remove();
             check(document.activeElement === document.body, 'removed element loses focus');
             out();
             });",
        ),
    );
    assert_eq!(
        log,
        "blur:a:b:true,focusout:a:b:true,focus:b:a:true,focusin:b:a:true,body-focusin:b,blur:b:tab:true,focusout:b:tab:true,body-focusin:tab,focus:b:null:true,focusin:b:null:true,body-focusin:b"
    );
}

fn other_elements(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<progress id=p max=4 value=1></progress><progress id=q></progress><details id=d><summary id=s>S</summary>x</details>
             <dialog id=g></dialog><table id=t><tbody><tr><td>1</td></tr></tbody></table>",
            "const p = document.getElementById('p');
             check(p.value === 1 && p.max === 4 && p.position === 0.25 && document.getElementById('q').position === -1, 'progress');
             p.value = 9;
             check(p.value === 4, 'progress clamped');
             const d = document.getElementById('d');
             d.addEventListener('toggle', e => { log.push('toggle:' + e.newState); out(); });
             document.getElementById('s').click();
             check(d.open && d.hasAttribute('open'), 'summary toggles details');
             const g = document.getElementById('g');
             g.addEventListener('close', () => { log.push('close:' + g.returnValue); out(); });
             g.show();
             check(g.open, 'dialog open');
             check(!g.matches(':modal') && getComputedStyle(g).position === 'absolute', 'show is not modal');
             g.close('done');
             check(!g.open && getComputedStyle(g).display === 'none', 'dialog closed');
             g.showModal();
             check(g.matches(':modal') && getComputedStyle(g).position === 'fixed', 'showModal is modal');
             g.close();
             check(!g.matches(':modal'), 'closing ends modal');
             const t = document.getElementById('t');
             const row = t.insertRow(-1);
             row.insertCell().textContent = '2';
             check(t.rows.length === 2 && row.rowIndex === 1 && row.cells.length === 1 && t.tBodies.length === 1, 'table');
             t.deleteRow(0);
             check(t.rows.length === 1 && t.rows[0] === row, 'deleteRow');
             const head = t.createTHead();
             check(t.tHead === head && t.firstElementChild === head, 'createTHead');",
        ),
    );
    assert_eq!(log, "toggle:open,close:done,close:done");
}

fn rendering_reads_live_state(engine: &ScriptEngine) {
    let (result, _) = run(
        engine,
        &script(
            "<input id=t value=attr><input type=checkbox id=c><select id=s><option>a<option>b</select><textarea id=a>x</textarea>",
            "document.getElementById('t').value = 'typed';
             document.getElementById('c').click();
             document.getElementById('s').value = 'b';
             document.getElementById('a').value = 'area';",
        ),
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let doc = &result.document;
    let id = |value: &str| doc.get_element_by_id(value).unwrap();
    assert_eq!(doc.input_value(id("t")), "typed");
    assert!(doc.checkedness(id("c")));
    assert_eq!(doc.select_value(id("s")), "b");
    assert_eq!(doc.textarea_value(id("a")), "area");
    // The renderer's widgets read the same state.
    let texts = text_items(doc);
    assert!(texts.iter().any(|t| t == "typed"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "area"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "b"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "✓"), "{texts:?}");
}

/// The painted text runs of a document.
fn text_items(doc: &aero::dom::Document) -> Vec<String> {
    aero::render::layout(doc, 400)
        .unwrap()
        .items
        .into_iter()
        .filter_map(|item| match item {
            aero::render::DisplayItem::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

fn todomvc_es5_flow(engine: &ScriptEngine) {
    // The shape of Speedometer's TodoMVC-JavaScript-ES5 steps, without the harness.
    let log = run_log(
        engine,
        &script(
            "<section class=todoapp><input class=new-todo autofocus><ul class=todo-list></ul>
             <ul class=filters><li><a href='#/'>All</a><li><a href='#/active' id=active>Active</a></ul></section>",
            "const input = document.querySelector('.new-todo'), list = document.querySelector('.todo-list');
             let pending = '';
             input.addEventListener('change', () => { pending = input.value; });
             input.addEventListener('keypress', event => {
               if (event.keyCode !== 13) return;
               const item = document.createElement('li');
               item.innerHTML = '<input class=toggle type=checkbox><label></label><button class=destroy></button>';
               item.querySelector('label').textContent = pending;
               list.appendChild(item);
               input.value = '';
             });
             list.addEventListener('change', event => {
               if (event.target.classList.contains('toggle')) event.target.parentNode.classList.toggle('completed', event.target.checked);
             });
             list.addEventListener('click', event => {
               if (event.target.classList.contains('destroy')) event.target.parentNode.remove();
             });
             addEventListener('hashchange', () => { log.push('hash:' + location.hash); out(); });
             input.focus();
             check(document.activeElement === input, 'focused');
             input.value = 'Buy milk';
             input.dispatchEvent(new Event('change', {bubbles: true}));
             input.dispatchEvent(new KeyboardEvent('keypress', {keyCode: 13, which: 13, key: 'Enter', bubbles: true}));
             check(list.children.length === 1 && list.querySelector('label').textContent === 'Buy milk' && input.value === '', 'added');
             const toggle = list.querySelector('.toggle');
             toggle.click();
             check(toggle.checked && list.firstElementChild.classList.contains('completed'), 'completed');
             check(list.querySelectorAll('.toggle:checked').length === 1, ':checked');
             list.querySelector('.destroy').click();
             check(list.children.length === 0, 'removed');
             document.getElementById('active').click();
             log.push('done');",
        ),
    );
    assert_eq!(log, "done,hash:#/active");
}
