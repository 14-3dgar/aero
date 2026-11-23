#![cfg(feature = "script")]
//! Node and Element gaps (PLAN.md step 6.4): Attr/NamedNodeMap, namespaced
//! attributes, ChildNode and insertAdjacent*, node comparison, CharacterData,
//! createElementNS, traversal, Range/Selection, client/scroll geometry and
//! elementFromPoint, CSSOM declarations and sheets, adoptedStyleSheets and
//! custom elements.
use aero::script::{ScriptEngine, ScriptResult};
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html";

/// Parses `body` (after a prelude defining `log`, `check(condition, what)`,
/// `throws(f, name, what)` and `out()`), runs every task and returns the
/// result plus the body's `data-log` attribute, written by `out()`.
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
fn node_element_gaps() {
    let engine = ScriptEngine::new().unwrap();
    attributes_and_namespaces(&engine);
    child_node_and_adjacent(&engine);
    comparison_and_namespaces(&engine);
    character_data(&engine);
    create_element_ns(&engine);
    traversal(&engine);
    ranges_and_selection(&engine);
    geometry(&engine);
    cssom_declarations(&engine);
    style_sheets(&engine);
    adopted_style_sheets(&engine);
    custom_elements(&engine);
    custom_element_parsing(&engine);
    custom_element_reaction_order(&engine);
    range_mutation_bounds(&engine);
}

fn attributes_and_namespaces(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=d class=c title=t data-x=1></div>",
            "const d = document.getElementById('d'), map = d.attributes;
             check(map instanceof NamedNodeMap && map.length === 4 && map === d.attributes, 'map');
             check(map[0].name === 'id' && map.item(1).value === 'c' && map.title.value === 't' && map['data-x'].value === '1', 'indexed and named');
             check(map.getNamedItem('TITLE').name === 'title' && map.getNamedItem('nope') === null, 'case-insensitive name');
             check([...map].map(a => a.name).join() === 'id,class,title,data-x', 'iteration');
             check(Object.keys(map).slice(0, 4).join() === '0,1,2,3', 'own keys');
             const attr = d.getAttributeNode('title');
             check(attr instanceof Attr && attr instanceof Node && attr.nodeType === 2 && attr.ownerElement === d && attr === map.title, 'Attr identity');
             attr.value = 'u';
             check(d.getAttribute('title') === 'u', 'live value');
             d.setAttribute('title', 'v');
             check(attr.value === 'v' && attr.nodeValue === 'v' && attr.textContent === 'v', 'live read');
             check(map.removeNamedItem('title') === attr && attr.ownerElement === null && attr.value === 'v' && !d.hasAttribute('title'), 'removeNamedItem');
             throws(() => map.removeNamedItem('title'), 'NotFoundError', 'remove missing');
             const fresh = document.createAttribute('Lang');
             check(fresh.name === 'lang' && fresh.ownerElement === null && fresh.value === '', 'createAttribute');
             fresh.value = 'en';
             check(d.setAttributeNode(fresh) === null && d.getAttribute('lang') === 'en' && fresh.ownerElement === d, 'setAttributeNode');
             const other = document.createElement('p');
             throws(() => other.setAttributeNode(fresh), 'InUseAttributeError', 'in use');
             check(d.removeAttributeNode(fresh) === fresh && !d.hasAttribute('lang'), 'removeAttributeNode');
             // toggleAttribute, getAttributeNames, hasAttributes.
             check(d.toggleAttribute('hidden') === true && d.hasAttribute('hidden'), 'toggle on');
             check(d.toggleAttribute('hidden') === false && !d.hasAttribute('hidden'), 'toggle off');
             check(d.toggleAttribute('hidden', false) === false && d.toggleAttribute('open', true) === true && d.toggleAttribute('open', true) === true, 'forced');
             throws(() => d.toggleAttribute('a b'), 'InvalidCharacterError', 'toggle name');
             check(d.getAttributeNames().join() === 'id,class,data-x,open' && d.hasAttributes() && !other.hasAttributes(), 'names');
             // Namespaced attributes.
             const XLINK = 'http://www.w3.org/1999/xlink';
             d.setAttributeNS(XLINK, 'xlink:href', '#a');
             check(d.getAttributeNS(XLINK, 'href') === '#a' && d.hasAttributeNS(XLINK, 'href') && !d.hasAttribute('href'), 'getAttributeNS');
             const ns = d.getAttributeNodeNS(XLINK, 'href');
             check(ns.prefix === 'xlink' && ns.localName === 'href' && ns.namespaceURI === XLINK && ns.name === 'xlink:href', 'ns attr');
             check(d.getAttributeNames().includes('xlink:href'), 'qualified name listed');
             d.setAttributeNS(null, 'plain', 'p');
             check(d.getAttribute('plain') === 'p' && d.getAttributeNS('', 'plain') === 'p', 'null namespace');
             d.removeAttributeNS(XLINK, 'href');
             check(!d.hasAttributeNS(XLINK, 'href') && ns.ownerElement === null, 'removeAttributeNS');
             throws(() => d.setAttributeNS(null, 'a:b', ''), 'NamespaceError', 'prefix without namespace');
             throws(() => d.setAttributeNS('urn:x', 'xmlns', ''), 'NamespaceError', 'xmlns namespace');
             throws(() => d.setAttributeNS('urn:x', '1a', ''), 'InvalidCharacterError', 'bad name');
             // Attribute records name the namespace.
             const records = [];
             const observer = new MutationObserver(list => {
               for (const r of list) records.push(r.attributeName + ':' + r.attributeNamespace + ':' + r.oldValue);
               log.push(records.join(';')); out();
             });
             observer.observe(d, {attributes: true, attributeOldValue: true});
             d.setAttributeNS(XLINK, 'xlink:title', 'one');
             d.setAttributeNS(XLINK, 'xlink:title', 'two');
             // Accessors are configurable prototype members.
             const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'attributes');
             check(desc.configurable && typeof desc.get === 'function', 'descriptor');
             check(Object.getOwnPropertyDescriptor(Element.prototype, 'toggleAttribute').configurable, 'method descriptor');",
        ),
    );
    assert_eq!(
        log,
        "title:http://www.w3.org/1999/xlink:null;title:http://www.w3.org/1999/xlink:one"
    );
}

fn child_node_and_adjacent(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<ul id=l><li id=a>a</li><li id=b>b</li><li id=c>c</li></ul>",
            "const l = document.getElementById('l'), [a, b, c] = ['a', 'b', 'c'].map(id => document.getElementById(id));
             const names = () => [...l.childNodes].map(n => n.nodeType === 1 ? n.id : '#' + n.data).join();
             b.before('x', a);
             check(names() === '#x,a,b,c', 'before with self-moving sibling: ' + names());
             b.after(c, 'y');
             check(names() === '#x,a,b,c,#y', 'after: ' + names());
             l.firstChild.remove(); l.lastChild.remove();
             const d = document.createElement('li'); d.id = 'd';
             b.replaceWith(d, 'z');
             check(names() === 'a,d,#z,c' && b.parentNode === null, 'replaceWith: ' + names());
             l.childNodes[2].replaceWith();
             check(names() === 'a,d,c', 'replaceWith nothing');
             // Detached nodes ignore before/after/replaceWith.
             b.before('q'); b.after('q'); b.replaceWith('q');
             check(b.parentNode === null, 'detached');
             l.prepend('p'); l.append('e');
             check(names() === '#p,a,d,c,#e', 'prepend/append');
             l.replaceChildren(a, 'w');
             check(names() === 'a,#w', 'replaceChildren: ' + names());
             // insertAdjacentElement / insertAdjacentText.
             const e = document.createElement('li'); e.id = 'e';
             check(a.insertAdjacentElement('afterend', e) === e && names() === 'a,e,#w', 'afterend');
             a.insertAdjacentText('beforebegin', 'B');
             a.insertAdjacentText('afterbegin', '0');
             a.insertAdjacentText('beforeend', '9');
             check(names() === '#B,a,e,#w' && a.textContent === '0a9', 'adjacent text');
             const detached = document.createElement('div');
             check(detached.insertAdjacentElement('beforebegin', document.createElement('i')) === null, 'no parent');
             throws(() => a.insertAdjacentText('middle', 'x'), 'SyntaxError', 'bad position');
             throws(() => a.insertAdjacentElement('afterend', 'text'), 'TypeError', 'not an element');
             // Document.appendChild when valid.
             const doc = document.implementation.createHTMLDocument('');
             doc.removeChild(doc.documentElement);
             check(doc.documentElement === null, 'removed root');
             const html = doc.createElement('html');
             check(doc.appendChild(html) === html && doc.documentElement === html, 'document appendChild');
             throws(() => doc.appendChild(doc.createElement('p')), 'HierarchyRequestError', 'second element');
             throws(() => doc.appendChild(doc.createTextNode('t')), 'HierarchyRequestError', 'text child');
             doc.appendChild(doc.createComment('c'));
             check(doc.lastChild.nodeType === 8, 'comment child');
             check(doc.replaceChild(doc.createElement('html'), html) === html, 'replace document element');
             const frag = doc.createDocumentFragment();
             frag.append(doc.createElement('a'), doc.createElement('b'));
             throws(() => doc.replaceChildren(frag), 'HierarchyRequestError', 'two elements');
             doc.replaceChildren(doc.createElement('html'));
             check(doc.childNodes.length === 1, 'replaceChildren on document');
             throws(() => l.insertBefore(document.createElement('i'), document.body), 'NotFoundError', 'stray reference');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn comparison_and_namespaces(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=a><p id=b>one</p><p id=c>two</p></div><svg id=s xmlns:x='urn:x'><g id='g'/></svg>",
            "const [a, b, c] = ['a', 'b', 'c'].map(id => document.getElementById(id));
             check(Node.DOCUMENT_POSITION_FOLLOWING === 4 && Node.prototype.DOCUMENT_POSITION_CONTAINED_BY === 16, 'constants');
             check(b.compareDocumentPosition(c) === Node.DOCUMENT_POSITION_FOLLOWING, 'following');
             check(c.compareDocumentPosition(b) === Node.DOCUMENT_POSITION_PRECEDING, 'preceding');
             check(a.compareDocumentPosition(b) === (16 | 4), 'contained by');
             check(b.firstChild.compareDocumentPosition(a) === (8 | 2), 'contains');
             check(a.compareDocumentPosition(a) === 0, 'same');
             const loose = document.createElement('i');
             const position = a.compareDocumentPosition(loose);
             check((position & 1) && (position & 32) && ((position & 6) === 2 || (position & 6) === 4), 'disconnected');
             check((loose.compareDocumentPosition(a) & 6) === (6 & ~(position & 6)), 'consistent order');
             const attr = b.getAttributeNode('id');
             check(b.compareDocumentPosition(attr) === (16 | 4) || (b.compareDocumentPosition(attr) & 4), 'attribute follows element');
             // isEqualNode / isSameNode.
             const copy = a.cloneNode(true);
             check(copy.isEqualNode(a) && !copy.isSameNode(a) && a.isSameNode(a), 'deep equal');
             copy.lastChild.setAttribute('data-x', '1');
             check(!copy.isEqualNode(a), 'attribute difference');
             const x = document.createElement('p'), y = document.createElement('p');
             x.setAttribute('a', '1'); x.setAttribute('b', '2'); y.setAttribute('b', '2'); y.setAttribute('a', '1');
             check(x.isEqualNode(y) && !x.isEqualNode(null) && document.createTextNode('t').isEqualNode(document.createTextNode('t')), 'attribute order ignored');
             // normalize merges adjacent text and drops empty text.
             const n = document.createElement('div');
             n.append('a', '', 'b', document.createElement('span'), 'c', 'd');
             n.lastChild.previousSibling.previousSibling.append('x', 'y');
             n.normalize();
             check(n.childNodes.length === 3 && n.firstChild.data === 'ab' && n.lastChild.data === 'cd' && n.childNodes[1].childNodes.length === 1, 'normalize');
             // getRootNode and namespace lookup.
             check(b.getRootNode() === document && loose.getRootNode() === loose, 'getRootNode');
             const s = document.getElementById('s'), g = document.getElementById('g');
             check(g.lookupNamespaceURI(null) === 'http://www.w3.org/2000/svg' && g.isDefaultNamespace('http://www.w3.org/2000/svg'), 'svg default namespace');
             check(b.lookupNamespaceURI(null) === 'http://www.w3.org/1999/xhtml' && b.lookupNamespaceURI('xml') === 'http://www.w3.org/XML/1998/namespace', 'html namespace');
             check(document.lookupNamespaceURI('nope') === null && b.lookupPrefix('http://www.w3.org/1999/xhtml') === null, 'lookups');
             s.setAttributeNS('http://www.w3.org/2000/xmlns/', 'xmlns:q', 'urn:q');
             check(g.lookupNamespaceURI('q') === 'urn:q' && g.lookupPrefix('urn:q') === 'q', 'xmlns attribute');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn character_data(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<p id=p>hello</p>",
            "const p = document.getElementById('p'), t = p.firstChild;
             check(t.length === 5 && t.substringData(1, 3) === 'ell' && t.substringData(3, 99) === 'lo', 'substring');
             t.appendData('!'); t.insertData(0, '>'); t.deleteData(1, 1); t.replaceData(0, 1, '<<');
             check(t.data === '<<ello!', 'editing: ' + t.data);
             throws(() => t.substringData(99, 1), 'IndexSizeError', 'offset');
             t.data = null;
             check(t.data === '' && t.length === 0, 'null data');
             t.data = 'one two';
             const second = t.splitText(3);
             check(t.data === 'one' && second.data === ' two' && t.nextSibling === second && p.childNodes.length === 2, 'splitText');
             check(t.wholeText === 'one two' && second.wholeText === 'one two', 'wholeText');
             throws(() => t.splitText(10), 'IndexSizeError', 'split offset');
             const loose = new Text('free');
             check(loose instanceof Text && loose.data === 'free' && loose.ownerDocument === document, 'Text constructor');
             check(loose.splitText(2).data === 'ee' && loose.data === 'fr', 'split detached');
             const comment = new Comment('c');
             check(comment.nodeType === 8 && comment.data === 'c' && new DocumentFragment().nodeType === 11, 'constructors');
             // Surrogate pairs use UTF-16 offsets.
             const emoji = document.createTextNode('a\\u{1F600}b');
             check(emoji.length === 4 && emoji.substringData(1, 2) === '\\u{1F600}', 'utf-16');
             // characterData records.
             const records = [];
             new MutationObserver(list => { for (const r of list) records.push(r.type + ':' + r.oldValue); log.push(records.join(';')); out(); })
               .observe(t, {characterData: true, characterDataOldValue: true});
             t.appendData('!');
             // ChildNode on character data.
             second.after('x'); second.before('y');
             check(p.textContent === 'one!y twox', 'char data ChildNode: ' + p.textContent);",
        ),
    );
    assert_eq!(log, "characterData:one");
}

fn create_element_ns(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "",
            "const SVG = 'http://www.w3.org/2000/svg', MATH = 'http://www.w3.org/1998/Math/MathML';
             const svg = document.createElementNS(SVG, 'svg'), rect = document.createElementNS(SVG, 'rect'), filter = document.createElementNS(SVG, 'filter');
             check(svg instanceof SVGSVGElement && rect instanceof SVGGraphicsElement && filter instanceof SVGElement && !(filter instanceof SVGGraphicsElement), 'svg interfaces');
             check(!(svg instanceof HTMLElement) && svg.namespaceURI === SVG && svg.tagName === 'svg' && svg.localName === 'svg', 'svg names');
             const camel = document.createElementNS(SVG, 'linearGradient');
             check(camel.localName === 'linearGradient' && camel.tagName === 'linearGradient', 'case kept');
             const math = document.createElementNS(MATH, 'math');
             check(math instanceof Element && !(math instanceof HTMLElement) && math.namespaceURI === MATH, 'mathml');
             const prefixed = document.createElementNS('urn:x', 'x:item');
             check(prefixed.prefix === 'x' && prefixed.localName === 'item' && prefixed.tagName === 'x:item', 'prefixed');
             const html = document.createElementNS('http://www.w3.org/1999/xhtml', 'div');
             check(html instanceof HTMLDivElement, 'html namespace');
             const none = document.createElementNS(null, 'thing');
             check(none.namespaceURI === null && none instanceof Element, 'null namespace');
             throws(() => document.createElementNS(null, 'a:b'), 'NamespaceError', 'prefix without namespace');
             throws(() => document.createElementNS(SVG, ''), 'InvalidCharacterError', 'empty name');
             svg.appendChild(rect);
             document.body.appendChild(svg);
             rect.setAttribute('width', '10');
             check(svg.querySelector('rect') === rect && rect.getAttribute('width') === '10', 'svg tree');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn traversal(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=r><p id=p1>a<b id=b1>b</b><!--c--></p><p id=p2 class=skip><i id=i1>i</i></p><p id=p3>z</p></div>",
            "const r = document.getElementById('r');
             const ids = (walker, step) => { const out = []; let n; while ((n = walker[step]())) out.push(n.id || n.nodeName); return out.join(); };
             check(NodeFilter.SHOW_ELEMENT === 1 && NodeFilter.FILTER_SKIP === 3 && NodeFilter.SHOW_COMMENT === 128, 'constants');
             const all = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT);
             check(all.root === r && all.whatToShow === 1 && all.filter === null && all.currentNode === r, 'walker state');
             check(ids(all, 'nextNode') === 'p1,b1,p2,i1,p3', 'elements forward');
             check(ids(all, 'previousNode') === 'i1,p2,b1,p1,r', 'elements backward');
             const mixed = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_COMMENT);
             check(ids(mixed, 'nextNode') === 'p1,b1,#comment,p2,i1,p3', 'with comments');
             // Filter callbacks: REJECT skips a subtree, SKIP only the node.
             const rejecting = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT, node => node.classList.contains('skip') ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT);
             check(ids(rejecting, 'nextNode') === 'p1,b1,p3', 'reject');
             const skipping = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT, {acceptNode: node => node.localName === 'p' ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_ACCEPT});
             check(ids(skipping, 'nextNode') === 'b1,i1', 'skip');
             const nav = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT);
             check(nav.firstChild().id === 'p1' && nav.nextSibling().id === 'p2' && nav.firstChild().id === 'i1' && nav.parentNode().id === 'p2', 'navigation');
             check(nav.lastChild().id === 'i1' && nav.nextSibling() === null && nav.parentNode().id === 'p2' && nav.previousSibling().id === 'p1', 'siblings');
             check(nav.parentNode() === r && nav.parentNode() === null, 'parent stops at root');
             nav.currentNode = document.getElementById('b1');
             check(nav.nextNode().id === 'p2', 'currentNode setter');
             const texts = document.createTreeWalker(r, NodeFilter.SHOW_TEXT);
             const data = []; while (texts.nextNode()) data.push(texts.currentNode.data);
             check(data.join('') === 'abiz', 'text walk');
             // Reentrant filters throw.
             let inner = null;
             const reentrant = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT, () => { inner.nextNode(); return 1; });
             inner = reentrant;
             throws(() => reentrant.nextNode(), 'InvalidStateError', 'reentrant');
             // NodeIterator.
             const it = document.createNodeIterator(r, NodeFilter.SHOW_ELEMENT);
             check(it.referenceNode === r && it.pointerBeforeReferenceNode === true, 'iterator state');
             check(ids(it, 'nextNode') === 'r,p1,b1,p2,i1,p3', 'iterator forward');
             check(it.pointerBeforeReferenceNode === false && it.referenceNode.id === 'p3', 'iterator end');
             check(ids(it, 'previousNode') === 'p3,i1,p2,b1,p1,r', 'iterator backward');
             const filtered = document.createNodeIterator(r, NodeFilter.SHOW_ALL, n => n.nodeType === 3 ? 1 : 3);
             const seen = []; let n; while ((n = filtered.nextNode())) seen.push(n.data);
             check(seen.join('') === 'abiz', 'iterator filter');
             check(document.createTreeWalker(r) .whatToShow === 0xFFFFFFFF, 'default whatToShow');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn ranges_and_selection(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=r><p id=p1>hello <b>bold</b> world</p><p id=p2>second</p></div>",
            "const r = document.getElementById('r'), p1 = document.getElementById('p1'), p2 = document.getElementById('p2');
             const range = document.createRange();
             check(range instanceof Range && range instanceof AbstractRange && range.startContainer === document && range.collapsed, 'new range');
             range.selectNodeContents(p1);
             check(range.toString() === 'hello bold world' && range.startOffset === 0 && range.endOffset === 3, 'selectNodeContents: ' + range.toString());
             range.setStart(p1.firstChild, 2);
             range.setEnd(p1.lastChild, 3);
             check(range.toString() === 'llo bold wo' && range.commonAncestorContainer === p1, 'text range');
             const clone = range.cloneContents();
             check(clone.childNodes.length === 3 && clone.textContent === 'llo bold wo' && p1.textContent === 'hello bold world', 'cloneContents');
             check(range.compareBoundaryPoints(Range.START_TO_START, range.cloneRange()) === 0 && Range.END_TO_START === 3, 'compare');
             check(range.isPointInRange(p1.childNodes[1], 0) && !range.isPointInRange(p2, 0) && range.comparePoint(p2, 0) === 1, 'points');
             check(range.intersectsNode(p1.childNodes[1]) && !range.intersectsNode(p2), 'intersects');
             const extracted = range.extractContents();
             check(extracted.textContent === 'llo bold wo' && p1.textContent === 'herld' && range.collapsed, 'extract: ' + p1.textContent);
             check(range.startContainer === p1 && range.startOffset === 1, 'collapsed after extract');
             // insertNode splits text.
             const ins = document.createRange();
             ins.setStart(p2.firstChild, 3);
             ins.insertNode(document.createElement('hr'));
             check(p2.childNodes.length === 3 && p2.childNodes[1].localName === 'hr' && p2.firstChild.data === 'sec', 'insertNode');
             // deleteContents across elements.
             const del = document.createRange();
             del.setStart(p1.firstChild, 1);
             del.setEnd(p2.lastChild, 1);
             del.deleteContents();
             check(r.textContent === 'hnd', 'deleteContents: ' + r.textContent);
             // surroundContents and selectNode.
             const s = document.createRange();
             s.selectNodeContents(p1);
             s.surroundContents(document.createElement('em'));
             check(p1.firstChild.localName === 'em' && s.startContainer === p1, 'surroundContents');
             s.selectNode(p2);
             check(s.startContainer === r && s.endOffset - s.startOffset === 1, 'selectNode');
             throws(() => s.setStart(p2, 99), 'IndexSizeError', 'offset');
             throws(() => s.setStartBefore(document), 'InvalidNodeTypeError', 'no parent');
             s.setEnd(r, 0);
             check(s.collapsed && s.startOffset === 0, 'end before start collapses');
             const fragment = s.createContextualFragment('<i>x</i>y');
             check(fragment.nodeType === 11 && fragment.childNodes.length === 2, 'createContextualFragment');
             const rect = s.getBoundingClientRect();
             check(rect instanceof DOMRect && s.getClientRects().length >= 0, 'rects');
             const covered = document.createRange(); covered.selectNodeContents(r);
             check(covered.getBoundingClientRect().width > 0, 'range rect');
             const sr = new StaticRange({startContainer: p2, startOffset: 0, endContainer: p2, endOffset: 1});
             check(sr.startContainer === p2 && !sr.collapsed && !(sr instanceof Range), 'StaticRange');
             // Selection.
             const sel = getSelection();
             check(sel === document.getSelection() && sel.rangeCount === 0 && sel.type === 'None' && sel.anchorNode === null, 'empty selection');
             sel.collapse(p2, 0);
             check(sel.rangeCount === 1 && sel.isCollapsed && sel.type === 'Caret' && sel.anchorNode === p2 && sel.focusOffset === 0, 'collapse');
             sel.extend(p2, 1);
             check(sel.type === 'Range' && sel.focusOffset === 1 && sel.direction === 'forward', 'extend');
             const picked = document.createRange(); picked.selectNodeContents(p2);
             sel.removeAllRanges();
             sel.addRange(picked);
             check(sel.getRangeAt(0) === picked && sel.toString() === p2.textContent && sel.containsNode(p2.firstChild), 'addRange');
             sel.setBaseAndExtent(p2, 1, p2, 0);
             check(sel.anchorOffset === 1 && sel.focusOffset === 0 && sel.direction === 'backward', 'backward');
             sel.collapseToStart();
             check(sel.isCollapsed && sel.anchorOffset === 0, 'collapseToStart');
             sel.selectAllChildren(r);
             check(sel.anchorNode === r && sel.focusOffset === r.childNodes.length, 'selectAllChildren');
             sel.removeAllRanges();
             throws(() => sel.getRangeAt(0), 'IndexSizeError', 'no range');
             throws(() => sel.collapseToEnd(), 'InvalidStateError', 'nothing selected');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn geometry(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<style>body{margin:0} #box{width:100px;height:50px;padding:5px;border:2px solid;overflow:auto}
              #inner{width:300px;height:400px} #spot{position:absolute;left:200px;top:300px;width:40px;height:40px}</style>
             <div id=box><div id=inner></div></div><span id=inline>x</span><div id=spot><b id=deep>t</b></div>",
            "const box = document.getElementById('box');
             check(box.clientTop === 2 && box.clientLeft === 2 && box.clientWidth === 110 && box.clientHeight === 60, 'client: ' + [box.clientWidth, box.clientHeight]);
             check(box.scrollWidth === 310 && box.scrollHeight === 410, 'scroll size: ' + [box.scrollWidth, box.scrollHeight]);
             check(document.getElementById('inline').clientWidth === 0 && document.createElement('div').clientHeight === 0, 'no box');
             check(document.documentElement.clientWidth === innerWidth && document.documentElement.clientHeight === innerHeight, 'root client');
             check(document.scrollingElement === document.documentElement && document.documentElement.scrollHeight >= innerHeight, 'scrolling element');
             box.scrollTop = 120;
             check(box.scrollTop === 120, 'scrollTop');
             box.scrollTop = 9999;
             check(box.scrollTop === 350, 'clamped: ' + box.scrollTop);
             box.scrollTop = -5;
             check(box.scrollTop === 0, 'clamped at zero');
             box.scrollLeft = 50; box.scrollBy(10, 20);
             check(box.scrollLeft === 60 && box.scrollTop === 20, 'scrollBy');
             box.scrollTo({top: 30});
             check(box.scrollTop === 30 && box.scrollLeft === 60, 'scrollTo options');
             box.scrollIntoView();
             document.getElementById('inner').scrollTop = 10;
             check(document.getElementById('inner').scrollTop === 0, 'no overflow');
             // elementFromPoint hits the topmost element; text reports its element.
             check(document.elementFromPoint(210, 310).id === 'spot', 'spot: ' + document.elementFromPoint(210, 310)?.id);
             check(document.elementFromPoint(5, 5) === box || box.contains(document.elementFromPoint(5, 5)), 'box');
             check(document.elementFromPoint(-1, 5) === null && document.elementFromPoint(5, 1e6) === null, 'outside');
             const stack = document.elementsFromPoint(210, 310);
             check(stack[0].id === 'spot' && stack.includes(document.body) && stack.at(-1) === document.documentElement, 'elementsFromPoint');
             const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
             check(desc.configurable && desc.set !== undefined, 'scrollTop descriptor');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn cssom_declarations(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=d style='color: red'></div>",
            "const d = document.getElementById('d'), s = d.style;
             s.setProperty('--gap', '4px');
             check(s.getPropertyValue('--gap') === '4px' && d.getAttribute('style').includes('--gap: 4px'), 'custom property: ' + d.getAttribute('style'));
             s.setProperty('--Case', 'x');
             check(s.getPropertyValue('--Case') === 'x' && s.getPropertyValue('--case') === '', 'custom names are case-sensitive');
             s.removeProperty('--gap');
             check(s.getPropertyValue('--gap') === '', 'remove custom');
             s.display = 'flex';
             check(s.display === 'flex', 'set');
             s.display = null;
             check(s.display === '' && !d.getAttribute('style').includes('display'), 'null clears');
             s.webkitTransform = 'translateX(2px)';
             check(s.transform.startsWith('translate') && s.WebkitTransform === s.transform && s.getPropertyValue('-webkit-transform') === s.transform, 'webkit alias: ' + s.transform);
             s.setProperty('-webkit-box-shadow', '0 0 1px red');
             check(s.getPropertyValue('box-shadow') !== '' && s.webkitBoxShadow === s.boxShadow, 'webkit setProperty');
             s.cssFloat = 'left';
             check(s.cssFloat === 'left' && s.getPropertyValue('float') === 'left', 'cssFloat');
             check(getComputedStyle(d).getPropertyValue('--Case') === 'x', 'computed custom property');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn style_sheets(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<style id=st media=screen>p { color: rgb(1, 2, 3) } @media (min-width: 1px) { .m { margin-left: 3px } }</style>
             <p id=p class=m>x</p>",
            "const st = document.getElementById('st'), p = document.getElementById('p');
             const sheet = st.sheet;
             check(sheet instanceof CSSStyleSheet && sheet.ownerNode === st && document.styleSheets.length === 1 && document.styleSheets[0] === sheet, 'styleSheets');
             check(sheet.media.mediaText === 'screen' && sheet.type === 'text/css' && sheet.href === null, 'sheet fields');
             const rules = sheet.cssRules;
             check(rules.length === 2 && rules[0] instanceof CSSStyleRule && rules[0].selectorText === 'p' && rules[0].type === 1, 'rules');
             check(rules[0].style.color === 'rgb(1, 2, 3)' && rules[0].parentStyleSheet === sheet, 'rule style');
             check(rules[1] instanceof CSSMediaRule && rules[1].media.mediaText === '(min-width: 1px)' && rules[1].cssRules[0].selectorText === '.m', 'media rule');
             check(getComputedStyle(p).color === 'rgb(1, 2, 3)', 'initial');
             check(sheet.insertRule('p { color: rgb(4, 5, 6) }', 2) === 2 && rules.length === 3, 'insertRule');
             check(getComputedStyle(p).color === 'rgb(4, 5, 6)', 'inserted rule applies');
             sheet.deleteRule(2);
             check(getComputedStyle(p).color === 'rgb(1, 2, 3)', 'deleted rule');
             rules[0].style.color = 'rgb(7, 8, 9)';
             check(getComputedStyle(p).color === 'rgb(7, 8, 9)' && rules[0].cssText.includes('rgb(7, 8, 9)'), 'rule style edit: ' + rules[0].cssText);
             rules[1].insertRule('.m { margin-left: 9px }', 1);
             check(getComputedStyle(p).marginLeft === '9px', 'grouping insert');
             throws(() => sheet.insertRule('p {', 99), 'IndexSizeError', 'index');
             throws(() => sheet.insertRule('a {} b {}'), 'SyntaxError', 'two rules');
             throws(() => sheet.deleteRule(9), 'IndexSizeError', 'delete index');
             // Changing the element's text recreates the sheet from it.
             st.textContent = 'p { color: rgb(10, 11, 12) }';
             check(getComputedStyle(p).color === 'rgb(10, 11, 12)' && sheet.cssRules.length === 1, 'text resets');
             sheet.disabled = true;
             check(getComputedStyle(p).color !== 'rgb(10, 11, 12)' && st.disabled, 'disabled');
             sheet.disabled = false;
             const link = document.createElement('link'); link.rel = 'stylesheet'; link.href = 'missing.css';
             document.head.appendChild(link);
             check(document.styleSheets.length === 2 && link.sheet.cssRules.length === 0 && link.sheet.href.endsWith('/app/missing.css'), 'link sheet');
             check(document.createElement('style').sheet === null, 'disconnected');
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}

fn adopted_style_sheets(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<p id=p>x</p><div id=host></div>",
            "const p = document.getElementById('p');
             const sheet = new CSSStyleSheet();
             check(sheet.cssRules.length === 0 && sheet.ownerNode === null, 'constructed');
             sheet.replaceSync('p { color: rgb(20, 30, 40) } @import url(x.css);');
             check(sheet.cssRules.length === 1, 'import dropped');
             check(Array.isArray(document.adoptedStyleSheets) && document.adoptedStyleSheets.length === 0, 'observable array');
             document.adoptedStyleSheets = [sheet];
             check(getComputedStyle(p).color === 'rgb(20, 30, 40)', 'adopted applies');
             sheet.insertRule('p { margin-top: 7px }');
             check(getComputedStyle(p).marginTop === '7px', 'adopted sheet changes apply');
             const second = new CSSStyleSheet({media: 'print'});
             second.replaceSync('p { color: rgb(1, 1, 1) }');
             document.adoptedStyleSheets.push(second);
             check(document.adoptedStyleSheets.length === 2 && getComputedStyle(p).color === 'rgb(20, 30, 40)', 'media list respected');
             second.media.mediaText = '';
             check(getComputedStyle(p).color === 'rgb(1, 1, 1)', 'later sheet wins');
             document.adoptedStyleSheets.pop();
             check(getComputedStyle(p).color === 'rgb(20, 30, 40)', 'pop');
             throws(() => { document.adoptedStyleSheets = [document.createElement('style')]; }, 'NotAllowedError', 'not a sheet');
             const owned = document.createElement('style'); document.head.appendChild(owned);
             throws(() => { document.adoptedStyleSheets = [owned.sheet]; }, 'NotAllowedError', 'not constructed');
             throws(() => owned.sheet.replaceSync('p{}'), 'NotAllowedError', 'replaceSync on element sheet');
             const root = document.getElementById('host').attachShadow({mode: 'open'});
             root.adoptedStyleSheets = [sheet];
             check(root.adoptedStyleSheets[0] === sheet && root.styleSheets.length === 0, 'shadow root adoption');
             sheet.replace('p { color: rgb(50, 60, 70) }').then(result => {
               check(result === sheet && getComputedStyle(p).color === 'rgb(50, 60, 70)', 'replace');
               document.adoptedStyleSheets = [];
               check(getComputedStyle(p).color === 'rgb(0, 0, 0)', 'removed');
               log.push('replaced'); out();
             });
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok,replaced");
}

fn custom_elements(engine: &ScriptEngine) {
    let (result, log) = run(
        engine,
        &script(
            "<x-early id=early a=1><span>child</span></x-early>",
            "class XEarly extends HTMLElement {
               static get observedAttributes() { return ['a', 'b']; }
               constructor() { super(); log.push('ctor:' + this.id + ':' + this.isConnected); }
               connectedCallback() { log.push('connected:' + this.id); }
               disconnectedCallback() { log.push('disconnected:' + this.id); }
               adoptedCallback(previous, next) { log.push('adopted:' + (next !== document)); }
               attributeChangedCallback(name, old, value) { log.push(`attr:${name}:${old}:${value}`); }
             }
             const early = document.getElementById('early');
             check(!(early instanceof XEarly) && early instanceof HTMLElement, 'not upgraded yet');
             check(customElements.get('x-early') === undefined, 'get before define');
             const defined = customElements.whenDefined('x-early');
             customElements.define('x-early', XEarly);
             check(early instanceof XEarly && customElements.get('x-early') === XEarly && customElements.getName(XEarly) === 'x-early', 'upgraded');
             early.setAttribute('b', '2');
             early.setAttribute('c', '3');
             early.removeAttribute('a');
             early.remove();
             document.body.appendChild(early);
             const made = document.createElement('x-early');
             check(made instanceof XEarly && made.localName === 'x-early' && !made.isConnected, 'createElement constructs');
             const direct = new XEarly();
             check(direct instanceof XEarly && direct.tagName === 'X-EARLY', 'new constructs');
             // Errors.
             throws(() => customElements.define('x-early', class extends HTMLElement {}), 'NotSupportedError', 'redefine');
             throws(() => customElements.define('nodash', class extends HTMLElement {}), 'SyntaxError', 'invalid name');
             throws(() => customElements.define('x-again', XEarly), 'NotSupportedError', 'constructor reuse');
             throws(() => customElements.define('x-fn', () => {}), 'TypeError', 'not a constructor');
             throws(() => new HTMLElement(), 'TypeError', 'HTMLElement not defined');
             throws(() => new HTMLDivElement(), 'TypeError', 'builtin constructor');
             customElements.whenDefined('nodash').catch(error => { log.push('whenDefined:' + error.name); out(); });
             defined.then(constructor => { log.push('defined:' + (constructor === XEarly)); out(); });
             // Clones and imports upgrade; innerHTML upgrades on connection.
             const clone = early.cloneNode(true);
             check(clone instanceof XEarly, 'clone upgraded');
             const box = document.createElement('div');
             box.innerHTML = '<x-early id=inner></x-early>';
             check(box.firstChild instanceof XEarly, 'fragment parsing upgrades while disconnected');
             document.body.appendChild(box);
             const inert = document.createElement('template');
             inert.innerHTML = '<x-early></x-early>';
             check(!(inert.content.firstChild instanceof XEarly), 'template contents stay inert');
             check(document.createRange().createContextualFragment('<x-early></x-early>').firstChild instanceof XEarly, 'contextual fragment upgraded');
             const other = document.implementation.createHTMLDocument('');
             other.adoptNode(made);
             customElements.upgrade(document.createElement('div'));
             // A constructor that throws leaves a failed element.
             class Broken extends HTMLElement { constructor() { super(); throw new Error('broken'); } }
             customElements.define('x-broken', Broken);
             const broken = document.createElement('x-broken');
             check(broken instanceof HTMLUnknownElement, 'failed element');
             const internals = new XEarly().attachInternals();
             internals.states.add('busy');
             check(internals.states.has('busy') && internals instanceof ElementInternals, 'internals');
             check(Object.getOwnPropertyDescriptor(window, 'customElements').configurable, 'registry descriptor');",
        ),
    );
    // The throwing constructor is reported, and createElement still returns.
    assert!(
        result.errors.len() == 1 && result.errors[0].contains("broken"),
        "{:?}",
        result.errors
    );
    assert_eq!(
        log,
        "ctor:early:true,attr:a:null:1,connected:early,attr:b:null:2,attr:a:1:null,disconnected:early,connected:early,\
         ctor::false,ctor::false,ctor:early:false,attr:b:null:2,ctor:inner:false,connected:inner,ctor::false,adopted:true,ctor::false,\
         whenDefined:SyntaxError,defined:true"
    );
}

fn custom_element_parsing(engine: &ScriptEngine) {
    let (result, log) = run(
        engine,
        "<body><script>
           customElements.define('x-item', class extends HTMLElement {
             static observedAttributes = ['v'];
             constructor() { super(); log.push('ctor:' + this.getAttribute('v')); }
             connectedCallback() { log.push('connected:' + this.getAttribute('v') + ':' + this.children.length); }
             attributeChangedCallback(name, old, value) { log.push('attr:' + value); }
           });
         </script>
         <x-item v=1><i></i></x-item>
         <script>log.push('script:' + (document.querySelector('x-item').constructor !== HTMLElement));</script>
         <x-item v=2></x-item>
         <script>document.addEventListener('DOMContentLoaded', () => out());</script>",
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        log,
        "ctor:1,attr:1,connected:1:1,script:true,ctor:2,attr:2,connected:2:0"
    );
}

fn custom_element_reaction_order(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<div id=root></div>",
            "customElements.define('x-outer', class extends HTMLElement {
               connectedCallback() {
                 log.push('outer');
                 // A nested operation runs its own reactions first.
                 const inner = document.createElement('x-inner');
                 this.appendChild(inner);
                 log.push('outer-done');
               }
             });
             customElements.define('x-inner', class extends HTMLElement {
               connectedCallback() { log.push('inner:' + this.parentNode.nodeName.toLowerCase()); }
               disconnectedCallback() { log.push('inner-gone'); }
             });
             const root = document.getElementById('root');
             const fragment = document.createDocumentFragment();
             fragment.append(document.createElement('x-outer'), document.createElement('x-outer'));
             root.appendChild(fragment);
             root.replaceChildren();
             // Shadow trees connect with their host.
             const host = document.createElement('div');
             host.attachShadow({mode: 'open'}).innerHTML = '<x-inner></x-inner>';
             document.body.appendChild(host);
             log.push('end');",
        ),
    );
    assert_eq!(
        log,
        "outer,inner:x-outer,outer-done,outer,inner:x-outer,outer-done,inner-gone,inner-gone,inner:#document-fragment,end"
    );
}

/// Range insertNode/surroundContents boundary updates and validity checks,
/// and case-preserving no-namespace attributes.
fn range_mutation_bounds(engine: &ScriptEngine) {
    let log = run_log(
        engine,
        &script(
            "<p id=q>hello</p><div id=d><i></i><b></b><u></u></div><div id=w><b id=b>ab</b>cd</div>",
            "const q = document.getElementById('q'), d = document.getElementById('d'), w = document.getElementById('w');
             const text = document.createRange();
             text.setStart(q.firstChild, 1); text.setEnd(q.firstChild, 4);
             text.insertNode(document.createElement('span'));
             check(text.toString() === 'ell' && text.endContainer === q.lastChild && text.endOffset === 3, 'split end: ' + text.toString());
             check(text.startContainer === q.firstChild && text.startOffset === 1, 'split start');
             const all = document.createRange();
             all.selectNodeContents(d);
             all.insertNode(document.createElement('em'));
             check(all.endOffset === 4 && d.firstChild.localName === 'em', 'insert shifts end');
             const moved = document.createRange();
             moved.selectNodeContents(d);
             moved.insertNode(d.lastChild);
             check(moved.endOffset === 4 && d.firstChild.localName === 'u', 'moved child: ' + moved.endOffset);
             // Validity is checked before the tree changes.
             const inside = document.createRange();
             inside.setStart(q.firstChild, 0);
             throws(() => inside.insertNode(q), 'HierarchyRequestError', 'ancestor');
             check(q.childNodes.length === 3 && q.firstChild.data === 'h', 'no split on failure');
             throws(() => inside.insertNode(document.doctype), 'HierarchyRequestError', 'doctype');
             check(document.doctype !== null && document.firstChild === document.doctype, 'doctype kept');
             // surroundContents rejects partially contained ancestors.
             const partial = document.createRange();
             partial.setStart(w.firstChild.firstChild, 1); partial.setEnd(w.lastChild, 1);
             throws(() => partial.surroundContents(document.createElement('u')), 'InvalidStateError', 'partial ancestor');
             check(w.childNodes.length === 2 && w.firstChild.textContent === 'ab' && w.lastChild.data === 'cd', 'tree unchanged: ' + w.innerHTML);
             // No-namespace attributes keep their case.
             q.setAttributeNS(null, 'myAttr', '1');
             check(q.getAttributeNS(null, 'myAttr') === '1' && q.getAttributeNames().includes('myAttr'), 'setAttributeNS case');
             const attr = document.createAttributeNS(null, 'Foo');
             q.setAttributeNode(attr);
             attr.value = 'v';
             check(q.getAttributeNS(null, 'Foo') === 'v' && q.attributes.length === 3, 'Attr value case: ' + q.getAttributeNames());
             log.push('ok');",
        ),
    );
    assert_eq!(log, "ok");
}
