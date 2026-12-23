#![cfg(feature = "script")]
//! The canvas 2D context (GAPS.md G3) and `<canvas>` as a replaced element
//! (G4): context identity, the drawing state, pixels read back through
//! getImageData, text metrics against layout, and the bitmap in the page's
//! paint.
use aero::script::{ScriptEngine, SessionAction};
use std::time::Duration;

const URL: &str = "https://example.test/app/index.html";

/// Runs `code` after `markup` with `check`/`throws`/`px` helpers and returns
/// the `data-log` attribute the script's `log` array ends up in.
fn run(engine: &ScriptEngine, markup: &str, code: &str) -> String {
    let html = format!(
        "<!doctype html><head><style>body {{ margin: 0; font: 16px sans-serif }}</style><script>
         var log = [];
         var check = (condition, what) => {{ if (!condition) throw new Error('check failed: ' + what); }};
         var throws = (f, name, what) => {{ try {{ f(); }} catch (e) {{ check(e.name === name, what + ': ' + e.name); return; }} check(false, what + ' did not throw'); }};
         var px = (ctx, x, y) => Array.from(ctx.getImageData(x, y, 1, 1).data).join(' ');
         </script></head><body>{markup}<script>{code}\ndocument.body.setAttribute('data-log', log.join('|'));</script>"
    );
    let mut loader = |_: &str| -> anyhow::Result<Option<Vec<u8>>> { Ok(None) };
    let result = engine
        .execute_html_with_resources(
            html.as_bytes(),
            Duration::from_secs(10),
            Some(URL),
            &mut loader,
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let body = result.document.find_element("body").unwrap();
    let aero::dom::NodeKind::Element(element) = &result.document.node(body).kind else {
        unreachable!()
    };
    element.attr("data-log").unwrap_or_default().to_owned()
}

/// SpiderMonkey initializes once per process, so one test drives the engine.
#[test]
fn canvas_2d_context_and_layout() {
    let engine = ScriptEngine::new().unwrap();
    context_identity(&engine);
    state_stack_and_invalid_values(&engine);
    transforms_and_paths(&engine);
    fill_stroke_and_clip_pixels(&engine);
    styles_and_compositing_pixels(&engine);
    image_data_images_and_serialization(&engine);
    text_metrics_match_layout(&engine);
    bitmap_resets(&engine);
    canvas_layout(&engine);
    canvas_paints_its_bitmap(&engine);
    review_fixes(&engine);
    second_review_fixes(&engine);
    webgl_safety_and_limits(&engine);
}

fn context_identity(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c></canvas>",
        "const canvas = document.getElementById('c');
         const ctx = canvas.getContext('2d');
         check(ctx instanceof CanvasRenderingContext2D, 'interface');
         check(ctx === canvas.getContext('2d'), 'cached');
         check(ctx.canvas === canvas, 'canvas back pointer');
         check(canvas.getContext('webgl') === null && canvas.getContext('bitmaprenderer') === null, 'other ids');
         // A fresh canvas gets a WebGL context where EGL is available.
         check((gl => gl === null || typeof gl.drawArrays === 'function')(document.createElement('canvas').getContext('webgl')), 'webgl');
         throws(() => canvas.getContext(), 'TypeError', 'no id');
         throws(() => new CanvasRenderingContext2D(), 'TypeError', 'constructor');
         throws(() => CanvasRenderingContext2D.prototype.fillRect.call({}, 0, 0, 1, 1), 'TypeError', 'brand');
         check(Object.prototype.toString.call(ctx) === '[object CanvasRenderingContext2D]', 'tag');
         check(ctx.webkitBackingStorePixelRatio === undefined, 'no backing store ratio');
         check('fillRect' in ctx && Object.keys(CanvasRenderingContext2D.prototype).includes('lineWidth'), 'enumerable');
         check(ctx.getContextAttributes().alpha === true && !ctx.isContextLost(), 'attributes');
         const detached = document.createElement('canvas');
         check(detached.width === 300 && detached.height === 150, 'default size');
         check(detached.getContext('2d').getImageData(299, 149, 1, 1).data.length === 4, 'detached context');",
    );
}

fn state_stack_and_invalid_values(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c></canvas>",
        "const ctx = document.getElementById('c').getContext('2d');
         const members = {fillStyle: '#ff0000', strokeStyle: 'rgba(0, 0, 255, 0.5)', lineWidth: 3, lineCap: 'round',
           lineJoin: 'bevel', miterLimit: 4, lineDashOffset: 2, font: 'bold 20px serif', textAlign: 'center',
           textBaseline: 'middle', direction: 'rtl', globalAlpha: 0.5, globalCompositeOperation: 'multiply',
           imageSmoothingEnabled: false, imageSmoothingQuality: 'high', shadowOffsetX: 1, shadowOffsetY: 2,
           shadowBlur: 3, shadowColor: '#00ff00', filter: 'blur(2px)'};
         const initial = {};
         for (const key in members) initial[key] = ctx[key];
         check(initial.fillStyle === '#000000' && initial.lineWidth === 1 && initial.font === '10px sans-serif'
           && initial.shadowColor === 'rgba(0, 0, 0, 0)' && initial.globalCompositeOperation === 'source-over', 'initial');
         ctx.save();
         for (const key in members) ctx[key] = members[key];
         ctx.setLineDash([1, 2, 3]);
         ctx.translate(5, 6);
         for (const key in members) check(ctx[key] === members[key], 'set ' + key + ' ' + ctx[key]);
         check(ctx.getLineDash().join() === '1,2,3,1,2,3', 'odd dash doubled');
         ctx.restore();
         for (const key in members) check(ctx[key] === initial[key], 'restored ' + key);
         check(ctx.getLineDash().length === 0 && ctx.getTransform().isIdentity, 'restored dash and transform');
         ctx.restore();
         // Invalid values are ignored.
         ctx.lineWidth = 2;
         for (const bad of [0, -1, NaN, Infinity, 'x']) ctx.lineWidth = bad;
         check(ctx.lineWidth === 2, 'lineWidth');
         ctx.globalAlpha = 0.25; ctx.globalAlpha = 2; ctx.globalAlpha = -1; ctx.globalAlpha = NaN;
         check(ctx.globalAlpha === 0.25, 'globalAlpha');
         ctx.fillStyle = 'red'; ctx.fillStyle = 'not a color'; ctx.fillStyle = '';
         check(ctx.fillStyle === '#ff0000', 'fillStyle');
         ctx.fillStyle = 'rgba(10, 20, 30, 0.4)';
         check(ctx.fillStyle === 'rgba(10, 20, 30, 0.4)', 'fillStyle with alpha');
         ctx.lineCap = 'nope'; ctx.lineJoin = 'nope'; ctx.textAlign = 'middle'; ctx.textBaseline = 'center';
         check(ctx.lineCap === 'butt' && ctx.lineJoin === 'miter' && ctx.textAlign === 'start' && ctx.textBaseline === 'alphabetic', 'enums');
         ctx.font = 'nonsense'; ctx.font = '12px';
         check(ctx.font === '10px sans-serif', 'font');
         ctx.globalCompositeOperation = 'bogus';
         check(ctx.globalCompositeOperation === 'source-over', 'composite');
         ctx.setLineDash([1, -1]); ctx.setLineDash([NaN]);
         check(ctx.getLineDash().length === 0, 'dash');
         ctx.restore();
         ctx.save(); ctx.lineWidth = 9; ctx.reset();
         check(ctx.lineWidth === 1, 'reset');",
    );
}

fn transforms_and_paths(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c width=100 height=100></canvas>",
        "const ctx = document.getElementById('c').getContext('2d');
         ctx.setTransform(1, 2, 3, 4, 5, 6);
         let m = ctx.getTransform();
         check(m instanceof DOMMatrix && [m.a, m.b, m.c, m.d, m.e, m.f].join() === '1,2,3,4,5,6', 'getTransform');
         ctx.setTransform({a: 2, d: 3, e: 1});
         m = ctx.getTransform();
         check([m.a, m.b, m.c, m.d, m.e, m.f].join() === '2,0,0,3,1,0', 'setTransform(dict)');
         ctx.resetTransform(); ctx.translate(10, 20); ctx.scale(2, 3);
         m = ctx.getTransform();
         check([m.a, m.d, m.e, m.f].join() === '2,3,10,20', 'translate then scale');
         ctx.setTransform(); ctx.rotate(Math.PI / 2);
         m = ctx.getTransform();
         check(Math.abs(m.b - 1) < 1e-9 && Math.abs(m.c + 1) < 1e-9, 'rotate');
         ctx.translate(NaN, 1);
         check(Math.abs(ctx.getTransform().b - 1) < 1e-9, 'non-finite ignored');
         ctx.resetTransform();
         // Path2D: empty, from SVG data, copies and addPath.
         const square = new Path2D('M10 10 h20 v20 h-20 Z');
         check(square instanceof Path2D && ctx.isPointInPath(square, 15, 15) && !ctx.isPointInPath(square, 35, 15), 'svg path');
         const copy = new Path2D(square);
         const moved = new Path2D();
         moved.addPath(square, {e: 50});
         check(ctx.isPointInPath(copy, 20, 20) && ctx.isPointInPath(moved, 65, 15) && !ctx.isPointInPath(moved, 15, 15), 'copy and addPath');
         const built = new Path2D();
         built.moveTo(0, 0); built.lineTo(10, 0); built.quadraticCurveTo(10, 10, 0, 10); built.bezierCurveTo(0, 5, 0, 5, 0, 0);
         built.arc(50, 50, 5, 0, Math.PI * 2); built.ellipse(80, 80, 5, 3, 0, 0, Math.PI * 2); built.rect(60, 0, 10, 10);
         built.roundRect(0, 60, 20, 20, [4]); built.arcTo(0, 0, 10, 10, 2); built.closePath();
         check(ctx.isPointInPath(built, 50, 50) && ctx.isPointInPath(built, 80, 80) && ctx.isPointInPath(built, 65, 5) && ctx.isPointInPath(built, 10, 70), 'built path');
         throws(() => built.arc(0, 0, -1, 0, 1), 'IndexSizeError', 'negative radius');
         throws(() => built.ellipse(0, 0, 1, -1, 0, 0, 1), 'IndexSizeError', 'negative ellipse radius');
         throws(() => built.roundRect(0, 0, 1, 1, [1, 2, 3, 4, 5]), 'RangeError', 'too many radii');
         throws(() => ctx.fill('sideways'), 'TypeError', 'fill rule');
         // The default path is in canvas coordinates: later transforms do not move it.
         ctx.beginPath(); ctx.translate(40, 0); ctx.rect(0, 0, 10, 10); ctx.resetTransform();
         check(ctx.isPointInPath(45, 5) && !ctx.isPointInPath(5, 5), 'transformed default path');
         ctx.beginPath(); ctx.moveTo(0, 50); ctx.lineTo(100, 50); ctx.lineWidth = 4;
         check(ctx.isPointInStroke(50, 51) && !ctx.isPointInStroke(50, 55), 'isPointInStroke');
         // Even-odd versus nonzero.
         const rings = new Path2D('M0 0h40v40H0z M10 10h20v20H10z');
         check(ctx.isPointInPath(rings, 20, 20) && !ctx.isPointInPath(rings, 20, 20, 'evenodd'), 'fill rules');",
    );
}

fn fill_stroke_and_clip_pixels(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c width=100 height=100></canvas>",
        "const ctx = document.getElementById('c').getContext('2d');
         check(px(ctx, 5, 5) === '0 0 0 0', 'transparent start');
         ctx.fillStyle = 'red';
         ctx.fillRect(0, 0, 10, 10);
         check(px(ctx, 5, 5) === '255 0 0 255' && px(ctx, 15, 5) === '0 0 0 0', 'fillRect');
         ctx.clearRect(2, 2, 2, 2);
         check(px(ctx, 3, 3) === '0 0 0 0' && px(ctx, 5, 5) === '255 0 0 255', 'clearRect');
         ctx.save(); ctx.translate(50, 50); ctx.scale(2, 2);
         ctx.fillStyle = '#00ff00'; ctx.fillRect(0, 0, 5, 5);
         ctx.restore();
         check(px(ctx, 55, 55) === '0 255 0 255' && px(ctx, 61, 61) === '0 0 0 0', 'transformed fillRect');
         ctx.beginPath(); ctx.arc(30, 80, 8, 0, Math.PI * 2); ctx.fillStyle = 'blue'; ctx.fill();
         check(px(ctx, 30, 80) === '0 0 255 255' && px(ctx, 30, 70) === '0 0 0 0', 'arc fill');
         ctx.beginPath(); ctx.moveTo(0, 40); ctx.lineTo(100, 40); ctx.strokeStyle = '#000'; ctx.lineWidth = 2; ctx.stroke();
         check(px(ctx, 50, 39) === '0 0 0 255' && px(ctx, 50, 40) === '0 0 0 255' && px(ctx, 50, 42) === '0 0 0 0', 'stroke');
         ctx.strokeStyle = 'yellow'; ctx.lineWidth = 1; ctx.strokeRect(70.5, 0.5, 20, 20);
         check(px(ctx, 70, 10) === '255 255 0 255' && px(ctx, 80, 10) === '0 0 0 0', 'strokeRect');
         // Clipping.
         ctx.save(); ctx.beginPath(); ctx.rect(0, 90, 50, 10); ctx.clip();
         ctx.fillStyle = 'magenta'; ctx.fillRect(0, 85, 100, 15);
         ctx.restore();
         check(px(ctx, 10, 95) === '255 0 255 255' && px(ctx, 60, 95) === '0 0 0 0' && px(ctx, 10, 87) === '0 0 0 0', 'clip');
         ctx.fillStyle = 'magenta'; ctx.fillRect(60, 95, 2, 2);
         check(px(ctx, 60, 95) === '255 0 255 255', 'restore drops the clip');
         // Dashes leave gaps.
         ctx.clearRect(0, 0, 100, 100);
         ctx.beginPath(); ctx.setLineDash([5, 5]); ctx.moveTo(0, 20.5); ctx.lineTo(100, 20.5); ctx.strokeStyle = '#000'; ctx.stroke();
         check(px(ctx, 2, 20) === '0 0 0 255' && px(ctx, 7, 20) === '0 0 0 0', 'dash');
         // Text paints within its box.
         ctx.clearRect(0, 0, 100, 100);
         ctx.font = '30px sans-serif'; ctx.fillStyle = '#000'; ctx.textBaseline = 'top'; ctx.fillText('WWW', 0, 0);
         const data = ctx.getImageData(0, 0, 100, 40).data;
         let inked = 0;
         for (let i = 3; i < data.length; i += 4) if (data[i] > 128) inked++;
         check(inked > 100, 'fillText inks ' + inked);
         check(px(ctx, 50, 80) === '0 0 0 0', 'text stays in its box');",
    );
}

fn styles_and_compositing_pixels(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c width=100 height=20></canvas>",
        "const ctx = document.getElementById('c').getContext('2d');
         const gradient = ctx.createLinearGradient(0, 0, 100, 0);
         gradient.addColorStop(0, 'black'); gradient.addColorStop(1, 'white');
         throws(() => gradient.addColorStop(2, 'red'), 'IndexSizeError', 'stop offset');
         throws(() => gradient.addColorStop(0.5, 'nope'), 'SyntaxError', 'stop color');
         ctx.fillStyle = gradient;
         check(ctx.fillStyle === gradient, 'gradient style');
         ctx.fillRect(0, 0, 100, 10);
         const [left] = ctx.getImageData(5, 5, 1, 1).data, [right] = ctx.getImageData(95, 5, 1, 1).data;
         check(left < 30 && right > 225, 'linear gradient ' + left + ' ' + right);
         throws(() => ctx.createRadialGradient(0, 0, -1, 0, 0, 1), 'IndexSizeError', 'radial radius');
         throws(() => ctx.createLinearGradient(0, 0, NaN, 0), 'TypeError', 'non-finite gradient');
         check(ctx.createConicGradient(0, 50, 50) instanceof CanvasGradient, 'conic');
         // globalAlpha and composite operators.
         ctx.clearRect(0, 0, 100, 20);
         ctx.globalAlpha = 0.5; ctx.fillStyle = '#ff0000'; ctx.fillRect(0, 10, 10, 10);
         const half = ctx.getImageData(5, 15, 1, 1).data;
         check(half[0] === 255 && Math.abs(half[3] - 128) <= 1, 'globalAlpha ' + half.join());
         ctx.globalAlpha = 1;
         ctx.fillStyle = 'blue'; ctx.fillRect(20, 10, 10, 10);
         ctx.globalCompositeOperation = 'destination-out'; ctx.fillRect(20, 10, 5, 10);
         ctx.globalCompositeOperation = 'source-over';
         check(px(ctx, 22, 15) === '0 0 0 0' && px(ctx, 27, 15) === '0 0 255 255', 'destination-out');
         // A pattern from another canvas.
         const tile = document.createElement('canvas'); tile.width = 2; tile.height = 2;
         const tctx = tile.getContext('2d'); tctx.fillStyle = 'lime'; tctx.fillRect(0, 0, 1, 2);
         const pattern = ctx.createPattern(tile, 'repeat');
         check(pattern instanceof CanvasPattern, 'pattern');
         throws(() => ctx.createPattern(tile, 'diagonal'), 'SyntaxError', 'repetition');
         ctx.fillStyle = pattern; ctx.fillRect(40, 0, 10, 10);
         check(px(ctx, 42, 1) === '0 255 0 255' && px(ctx, 43, 1) === '0 0 0 0', 'pattern tiles');",
    );
}

fn image_data_images_and_serialization(engine: &ScriptEngine) {
    let log = run(
        engine,
        "<canvas id=c width=20 height=20></canvas><img id=i>",
        "const canvas = document.getElementById('c'), ctx = canvas.getContext('2d');
         const image = ctx.createImageData(2, 2);
         check(image instanceof ImageData && image.width === 2 && image.data.length === 16 && image.data.every(v => v === 0), 'createImageData');
         throws(() => ctx.createImageData(0, 2), 'IndexSizeError', 'zero size');
         throws(() => ctx.getImageData(0, 0, 0, 1), 'IndexSizeError', 'zero getImageData');
         image.data.set([10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]);
         ctx.putImageData(image, 3, 4);
         check(px(ctx, 3, 4) === '10 20 30 255' && px(ctx, 4, 5) === '100 110 120 255', 'putImageData');
         ctx.putImageData(image, 10, 10, 1, 1, 1, 1);
         check(px(ctx, 10, 10) === '0 0 0 0' && px(ctx, 11, 11) === '100 110 120 255', 'dirty rectangle');
         const read = ctx.getImageData(-1, 4, 5, 1);
         check(read.width === 5 && read.data.slice(0, 16).every(v => v === 0) && read.data[16] === 10 && read.data[19] === 255, 'getImageData outside');
         check(new ImageData(new Uint8ClampedArray(8), 1).height === 2, 'ImageData from data');
         throws(() => new ImageData(new Uint8ClampedArray(6), 1), 'InvalidStateError', 'bad data length');
         // drawImage of a canvas, scaled.
         const source = document.createElement('canvas'); source.width = 2; source.height = 2;
         const sctx = source.getContext('2d'); sctx.fillStyle = '#0000ff'; sctx.fillRect(0, 0, 2, 2);
         ctx.drawImage(source, 0, 10, 4, 4);
         check(px(ctx, 3, 13) === '0 0 255 255', 'drawImage canvas');
         throws(() => ctx.drawImage(source, 0), 'TypeError', 'argument count');
         throws(() => ctx.drawImage({}, 0, 0), 'TypeError', 'not an image source');
         const empty = document.createElement('canvas'); empty.width = 0;
         throws(() => ctx.drawImage(empty, 0, 0), 'InvalidStateError', 'zero-size canvas');
         // toDataURL, and drawing an <img> of it back.
         const url = source.toDataURL();
         check(url.startsWith('data:image/png;base64,') && canvas.toDataURL('image/jpeg').startsWith('data:image/jpeg;base64,'), 'toDataURL');
         check(empty.toDataURL() === 'data:,', 'empty toDataURL');
         const img = document.getElementById('i'); img.src = url;
         ctx.clearRect(0, 0, 20, 20);
         ctx.drawImage(img, 5, 5);
         check(px(ctx, 6, 6) === '0 0 255 255' && px(ctx, 8, 8) === '0 0 0 0', 'drawImage img');
         ctx.drawImage(img, 0, 0, 1, 1, 10, 10, 5, 5);
         check(px(ctx, 14, 14) === '0 0 255 255', 'drawImage source rectangle');
         canvas.toBlob(blob => { log.push(blob instanceof Blob && blob.type === 'image/png' && blob.size > 0); document.body.setAttribute('data-log', log.join('|')); });",
    );
    assert_eq!(log, "true");
}

fn text_metrics_match_layout(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c></canvas><span id=s style='font: 24px sans-serif'>Hello canvas</span>",
        "const ctx = document.getElementById('c').getContext('2d');
         ctx.font = '12px sans-serif';
         const small = ctx.measureText('Hello canvas');
         ctx.font = '24px sans-serif';
         const large = ctx.measureText('Hello canvas');
         check(small instanceof TextMetrics && small.width > 0 && large.width > small.width * 1.8, 'width grows ' + small.width + ' ' + large.width);
         const span = document.getElementById('s').getBoundingClientRect().width;
         check(Math.abs(large.width - span) < 1, 'matches layout ' + large.width + ' ' + span);
         check(large.fontBoundingBoxAscent > 0 && large.fontBoundingBoxDescent > 0 && large.actualBoundingBoxRight === large.width, 'box');
         check(ctx.measureText('').width === 0, 'empty');
         ctx.textAlign = 'center';
         check(Math.abs(ctx.measureText('abc').actualBoundingBoxLeft - ctx.measureText('abc').width / 2) < 1e-3, 'centered box');
         ctx.font = 'bold 24px serif';
         check(ctx.measureText('Hello canvas').width !== large.width, 'face changes width');",
    );
}

fn bitmap_resets(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=c width=10 height=10></canvas>",
        "const canvas = document.getElementById('c'), ctx = canvas.getContext('2d');
         ctx.fillStyle = 'red'; ctx.lineWidth = 5; ctx.fillRect(0, 0, 10, 10);
         canvas.width = 10;
         check(px(ctx, 5, 5) === '0 0 0 0' && ctx.lineWidth === 1 && ctx.fillStyle === '#000000', 'width setter resets');
         canvas.width = 30;
         ctx.fillRect(25, 5, 2, 2);
         check(px(ctx, 25, 5) === '0 0 0 255', 'larger bitmap');
         canvas.setAttribute('height', '5');
         check(px(ctx, 25, 5) === '0 0 0 0' && ctx.getImageData(0, 0, 30, 5).data.length === 600, 'attribute resets');
         ctx.fillRect(0, 0, 30, 5);
         canvas.removeAttribute('height');
         check(canvas.height === 150 && px(ctx, 0, 0) === '0 0 0 0', 'removed attribute');",
    );
}

fn canvas_layout(engine: &ScriptEngine) {
    run(
        engine,
        "<canvas id=a></canvas><canvas id=b width=40 height=20></canvas><canvas id=c width=40 height=20 style='width: 80px'></canvas>
         <canvas id=d width=40 height=20 style='height: 10px; display: block'></canvas>",
        "const rect = id => document.getElementById(id).getBoundingClientRect();
         const size = id => rect(id).width + 'x' + rect(id).height;
         check(size('a') === '300x150', 'default ' + size('a'));
         check(size('b') === '40x20', 'attributes ' + size('b'));
         check(size('c') === '80x40', 'css width keeps the ratio ' + size('c'));
         check(size('d') === '20x10', 'css height keeps the ratio ' + size('d'));
         check(document.getElementById('a').clientWidth === 300 && document.getElementById('a').clientHeight === 150, 'client size');
         document.getElementById('b').width = 600;
         check(size('b') === '600x20', 'after width change ' + size('b'));
         const fresh = document.createElement('canvas'); fresh.width = 50; fresh.height = 25; document.body.append(fresh);
         check(fresh.getBoundingClientRect().width === 50 && fresh.getBoundingClientRect().height === 25, 'inserted canvas');",
    );
}

fn canvas_paints_its_bitmap(engine: &ScriptEngine) {
    let mut step = 0;
    let mut painted = None;
    let result = engine
        .with_html_session(
            br#"<!doctype html><style>body { margin: 0 } canvas { display: block }</style>
            <canvas id=c width=50 height=20 style="width: 100px; height: 40px"></canvas><script>
            const ctx = document.getElementById('c').getContext('2d');
            ctx.fillStyle = 'rgb(200, 10, 20)'; ctx.fillRect(0, 0, 25, 20);
            ctx.fillStyle = 'rgb(0, 0, 255)'; ctx.fillRect(25, 0, 25, 20);
            </script>"#,
            Duration::from_secs(5),
            &mut |doc, errors| {
                assert!(errors.is_empty(), "{errors:?}");
                step += 1;
                if step == 1 {
                    let list = aero::render::layout(doc, 200)?;
                    painted = Some(aero::render::rasterize(&list, 100, 0.)?);
                    return Ok(Some(SessionAction::Advance(1.)));
                }
                Ok(None)
            },
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let image = painted.expect("a frame was painted");
    // The bitmap is scaled to the CSS size: 50 bitmap pixels per color, 100
    // CSS pixels wide; the page around it stays white.
    assert_eq!(image.get_pixel(10, 20).0, [200, 10, 20, 255]);
    assert_eq!(image.get_pixel(90, 20).0, [0, 0, 255, 255]);
    assert_eq!(image.get_pixel(150, 20).0, [255, 255, 255, 255]);
    assert_eq!(image.get_pixel(10, 60).0, [255, 255, 255, 255]);
}

/// Unbounded composite operators, radial gradient radii, unrestricted
/// maxWidth, path edges, styled text, whitespace in measureText, blank-canvas
/// patterns, font serialization and em sizes, and the clearRect fast path.
fn review_fixes(engine: &ScriptEngine) {
    run(
        engine,
        "<div style='font-size: 16px'><canvas id=c width=100 height=100></canvas></div>",
        "const canvas = document.getElementById('c');
         const ctx = canvas.getContext('2d');
         const reset = () => { ctx.globalCompositeOperation = 'source-over'; ctx.clearRect(0, 0, 100, 100); ctx.fillStyle = 'red'; ctx.fillRect(0, 0, 100, 100); };
         // copy, source-in and destination-in clear outside the shape.
         for (const op of ['copy', 'source-in', 'source-out', 'destination-in', 'destination-atop']) {
           reset();
           ctx.globalCompositeOperation = op;
           ctx.fillStyle = 'blue'; ctx.fillRect(0, 0, 10, 10);
           check(px(ctx, 50, 50) === '0 0 0 0', op + ' outside: ' + px(ctx, 50, 50));
         }
         reset(); ctx.globalCompositeOperation = 'copy'; ctx.fillStyle = 'blue'; ctx.fillRect(0, 0, 10, 10);
         check(px(ctx, 5, 5) === '0 0 255 255', 'copy inside');
         reset(); ctx.globalCompositeOperation = 'copy'; ctx.font = '20px sans-serif'; ctx.fillText('W', 0, 20);
         check(px(ctx, 80, 80) === '0 0 0 0', 'copy text');
         reset(); ctx.save(); ctx.beginPath(); ctx.rect(0, 0, 50, 100); ctx.clip();
         ctx.globalCompositeOperation = 'copy'; ctx.fillStyle = 'blue'; ctx.fillRect(0, 0, 10, 10); ctx.restore();
         check(px(ctx, 30, 50) === '0 0 0 0' && px(ctx, 70, 50) === '255 0 0 255', 'copy within the clip only');
         reset(); ctx.globalCompositeOperation = 'source-atop'; ctx.fillStyle = 'blue'; ctx.fillRect(0, 0, 10, 10);
         check(px(ctx, 50, 50) === '255 0 0 255', 'bounded operators keep outside pixels');
         ctx.globalCompositeOperation = 'source-over';
         // Radial gradients: two circles, and a shrinking concentric gradient.
         ctx.clearRect(0, 0, 100, 100);
         let g = ctx.createRadialGradient(40, 50, 20, 50, 50, 40);
         g.addColorStop(0, 'red'); g.addColorStop(1, 'blue');
         ctx.fillStyle = g; ctx.fillRect(0, 0, 100, 100);
         check(px(ctx, 55, 50) === '255 0 0 255', 'inside the start circle: ' + px(ctx, 55, 50));
         check(px(ctx, 1, 1) === '0 0 255 255', 'outside the end circle: ' + px(ctx, 1, 1));
         ctx.clearRect(0, 0, 100, 100);
         g = ctx.createRadialGradient(50, 50, 50, 50, 50, 0);
         g.addColorStop(0, 'red'); g.addColorStop(1, 'blue');
         ctx.fillStyle = g; ctx.fillRect(0, 0, 100, 100);
         const center = ctx.getImageData(50, 50, 1, 1).data;
         check(center[2] > 240 && center[0] < 15, 'shrinking gradient center: ' + center);
         check(px(ctx, 50, 1).startsWith('2'), 'shrinking gradient edge: ' + px(ctx, 50, 1));
         // maxWidth = Infinity draws; 0 and NaN do not.
         ctx.clearRect(0, 0, 100, 100); ctx.fillStyle = '#000'; ctx.font = '40px sans-serif';
         ctx.fillText('W', 0, 40, 0); ctx.fillText('W', 0, 40, NaN);
         check(Array.from(ctx.getImageData(0, 0, 100, 100).data).every(v => v === 0), 'no text for 0 / NaN');
         ctx.fillText('W', 0, 40, Infinity);
         check(Array.from(ctx.getImageData(0, 0, 100, 100).data).some(v => v !== 0), 'text for Infinity');
         // Points on the path are inside.
         ctx.beginPath(); ctx.rect(10, 10, 10, 10);
         check(ctx.isPointInPath(20, 15) && ctx.isPointInPath(15, 20) && ctx.isPointInPath(10, 10), 'edges');
         check(!ctx.isPointInPath(21, 15) && !ctx.isPointInPath(0, 0), 'outside');
         // Gradient text.
         ctx.clearRect(0, 0, 100, 100);
         g = ctx.createLinearGradient(0, 0, 100, 0); g.addColorStop(0, 'red'); g.addColorStop(1, 'blue');
         ctx.fillStyle = g; ctx.font = '100px sans-serif'; ctx.textBaseline = 'top';
         ctx.fillRect(0, 0, 0, 0); ctx.fillText('\\u2588\\u2588', 0, 0);
         const right = ctx.getImageData(90, 50, 1, 1).data, left = ctx.getImageData(5, 50, 1, 1).data;
         check(right[2] > right[0] && left[0] > left[2], 'gradient text: ' + right + ' / ' + left);
         ctx.textBaseline = 'alphabetic';
         // measureText maps ASCII whitespace to spaces.
         ctx.font = '20px sans-serif';
         check(ctx.measureText('a\tb').width === ctx.measureText('a b').width, 'whitespace');
         // A canvas without a context makes a transparent pattern.
         const blank = document.createElement('canvas'); blank.width = 4; blank.height = 4;
         check(ctx.createPattern(blank, 'repeat') instanceof CanvasPattern, 'blank pattern');
         // font serialization and em sizes.
         ctx.font = 'bold   20px  Arial';
         check(ctx.font === 'bold 20px Arial', 'serialized: ' + ctx.font);
         ctx.font = 'italic 12px \"Helvetica Neue\", sans-serif';
         check(ctx.font === 'italic 12px \"Helvetica Neue\", sans-serif', 'quoted: ' + ctx.font);
         ctx.font = '2em serif';
         check(ctx.font === '32px serif', 'em in document: ' + ctx.font);
         const detached = document.createElement('canvas').getContext('2d');
         detached.font = '2em serif';
         check(detached.font === '20px serif', 'em detached: ' + detached.font);
         // clearRect, aligned and not.
         ctx.globalCompositeOperation = 'source-over'; ctx.fillStyle = 'red'; ctx.fillRect(0, 0, 100, 100);
         ctx.clearRect(10, 10, 20, 20);
         check(px(ctx, 15, 15) === '0 0 0 0' && px(ctx, 9, 15) === '255 0 0 255' && px(ctx, 30, 15) === '255 0 0 255', 'aligned clear');
         ctx.setTransform(2, 0, 0, 2, 0, 0); ctx.clearRect(-10, -10, 1000, 1000); ctx.setTransform(1, 0, 0, 1, 0, 0);
         check(Array.from(ctx.getImageData(0, 0, 100, 100).data).every(v => v === 0), 'full clear');
         ctx.fillRect(0, 0, 100, 100); ctx.clearRect(10.5, 10, 10, 10);
         const edge = ctx.getImageData(10, 15, 1, 1).data[3];
         check(px(ctx, 15, 15) === '0 0 0 0' && edge > 100 && edge < 160, 'antialiased clear: ' + edge);",
    );
}

fn second_review_fixes(engine: &ScriptEngine) {
    run(
        engine,
        "<div style='font-size: 16px'><canvas id=c width=100 height=100></canvas></div>",
        "const canvas = document.getElementById('c');
         const ctx = canvas.getContext('2d');
         const empty = () => Array.from(ctx.getImageData(0, 0, 100, 100).data).every(v => v === 0);
         // Numbers after Z end the path data instead of looping forever.
         const p = new Path2D('M0 0 L10 10 Z 5 5');
         ctx.stroke(p); ctx.fill(new Path2D('M 0 0 h 10 v 10 z 1'));
         ctx.clearRect(0, 0, 100, 100);
         // repeat-x and repeat-y repeat along one axis only.
         const tile = document.createElement('canvas'); tile.width = 10; tile.height = 10;
         tile.getContext('2d').fillStyle = 'red'; tile.getContext('2d').fillRect(0, 0, 10, 10);
         ctx.fillStyle = ctx.createPattern(tile, 'repeat-x'); ctx.fillRect(0, 0, 100, 100);
         check(px(ctx, 5, 5) === '255 0 0 255' && px(ctx, 95, 5) === '255 0 0 255', 'repeat-x along: ' + px(ctx, 95, 5));
         check(px(ctx, 5, 50) === '0 0 0 0' && px(ctx, 50, 15) === '0 0 0 0', 'repeat-x across: ' + px(ctx, 5, 50));
         ctx.clearRect(0, 0, 100, 100);
         const shifted = ctx.createPattern(tile, 'repeat-y');
         shifted.setTransform(new DOMMatrix([1, 0, 0, 1, 30, 0]));
         ctx.fillStyle = shifted; ctx.fillRect(0, 0, 100, 100);
         check(px(ctx, 35, 95) === '255 0 0 255' && px(ctx, 35, 5) === '255 0 0 255', 'repeat-y along');
         check(px(ctx, 5, 5) === '0 0 0 0' && px(ctx, 45, 50) === '0 0 0 0', 'repeat-y across');
         ctx.clearRect(0, 0, 100, 100);
         ctx.fillStyle = ctx.createPattern(tile, 'no-repeat'); ctx.fillRect(0, 0, 100, 100);
         check(px(ctx, 5, 5) === '255 0 0 255' && px(ctx, 15, 5) === '0 0 0 0' && px(ctx, 5, 15) === '0 0 0 0', 'no-repeat');
         ctx.clearRect(0, 0, 100, 100);
         // Rectangles under mirroring and scaling transforms.
         ctx.fillStyle = 'blue'; ctx.setTransform(-1, 0, 0, 1, 100, 0); ctx.fillRect(0, 0, 10, 10);
         check(px(ctx, 95, 5) === '0 0 255 255' && px(ctx, 5, 5) === '0 0 0 0', 'mirrored fillRect');
         ctx.setTransform(2, 0, 0, 2, 0, 0); ctx.drawImage(tile, 10, 10);
         check(px(ctx, 25, 25) === '255 0 0 255' && px(ctx, 41, 41) === '0 0 0 0' && px(ctx, 19, 19) === '0 0 0 0', 'scaled drawImage');
         ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, 100, 100);
         // A two-circle gradient over a small shape matches the full fill.
         const g = ctx.createRadialGradient(40, 50, 20, 50, 50, 40);
         g.addColorStop(0, 'red'); g.addColorStop(1, 'blue');
         ctx.fillStyle = g; ctx.fillRect(0, 0, 100, 100);
         const whole = px(ctx, 70, 30);
         ctx.clearRect(0, 0, 100, 100); ctx.fillRect(60, 20, 20, 20);
         check(px(ctx, 70, 30) === whole && px(ctx, 50, 50) === '0 0 0 0', 'gradient in bounds: ' + px(ctx, 70, 30) + ' vs ' + whole);
         ctx.translate(10, 0); ctx.fillRect(-10, 0, 100, 100); const moved = px(ctx, 70, 30);
         ctx.clearRect(-10, 0, 100, 100); ctx.fillRect(50, 20, 20, 20); ctx.resetTransform();
         check(px(ctx, 70, 30) === moved, 'translated gradient in bounds: ' + px(ctx, 70, 30) + ' vs ' + moved);
         // Unbounded operators with shapes partly or wholly off the bitmap.
         const red = () => { ctx.globalCompositeOperation = 'source-over'; ctx.fillStyle = 'red'; ctx.fillRect(0, 0, 100, 100); };
         red(); ctx.globalCompositeOperation = 'source-in'; ctx.fillStyle = 'blue'; ctx.fillRect(-5, -5, 10, 10);
         check(px(ctx, 2, 2) === '0 0 255 255' && px(ctx, 50, 50) === '0 0 0 0', 'source-in at the edge');
         red(); ctx.globalCompositeOperation = 'source-in'; ctx.fillRect(200, 200, 10, 10);
         check(empty(), 'source-in off the bitmap');
         red(); ctx.globalCompositeOperation = 'destination-in'; ctx.lineWidth = 4;
         ctx.beginPath(); ctx.moveTo(10, 50); ctx.lineTo(90, 50); ctx.stroke();
         check(px(ctx, 50, 50) === '255 0 0 255' && px(ctx, 50, 60) === '0 0 0 0' && px(ctx, 50, 40) === '0 0 0 0', 'destination-in stroke');
         red(); ctx.globalCompositeOperation = 'copy'; ctx.fillStyle = g; ctx.fillRect(60, 20, 20, 20);
         check(px(ctx, 70, 30) === whole && px(ctx, 10, 10) === '0 0 0 0', 'copy with a gradient');
         ctx.globalCompositeOperation = 'source-over';
         // top, middle and bottom baselines are em-square lines.
         ctx.font = '20px sans-serif';
         ctx.textBaseline = 'top'; let m = ctx.measureText('x');
         check(Math.abs(m.emHeightAscent) < 1e-3 && Math.abs(m.emHeightDescent - 20) < 1e-3, 'top: ' + m.emHeightAscent);
         ctx.textBaseline = 'bottom'; m = ctx.measureText('x');
         check(Math.abs(m.emHeightDescent) < 1e-3 && Math.abs(m.emHeightAscent - 20) < 1e-3, 'bottom: ' + m.emHeightDescent);
         ctx.textBaseline = 'middle'; m = ctx.measureText('x');
         check(Math.abs(m.emHeightAscent - 10) < 1e-3 && Math.abs(m.emHeightDescent - 10) < 1e-3, 'middle: ' + m.emHeightAscent);
         // Relative sizes resolve; family names containing unit letters do not count.
         ctx.font = '1.5em Helvetica';
         check(ctx.font === '24px Helvetica', 'em with Helvetica: ' + ctx.font);
         ctx.font = '12px Helvetica, Arial';
         check(ctx.font === '12px Helvetica, Arial', 'Helvetica: ' + ctx.font);",
    );
}

fn webgl_safety_and_limits(engine: &ScriptEngine) {
    let status = run(
        engine,
        "<canvas id=c width=4 height=4></canvas>",
        "const canvas = document.getElementById('c');
         const gl = canvas.getContext('webgl2');
         if (!gl) {
           log.push('no-webgl');
         } else {
           const drain = () => { while (gl.getError() !== gl.NO_ERROR) {} };
           drain();

           // 1. Unbound ARRAY_BUFFER must be rejected without calling GLES with a raw offset.
           gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0x41414140);
           check(gl.getError() === gl.INVALID_OPERATION, 'unbound vertexAttribPointer');
           gl.vertexAttribIPointer(0, 4, gl.INT, 0, 0x41414140);
           check(gl.getError() === gl.INVALID_OPERATION, 'unbound vertexAttribIPointer');

           // 2. Unbound ELEMENT_ARRAY_BUFFER must be rejected on all indexed draw calls.
           gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0x41414140);
           check(gl.getError() === gl.INVALID_OPERATION, 'unbound drawElements');
           gl.drawElementsInstanced(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0x41414140, 1);
           check(gl.getError() === gl.INVALID_OPERATION, 'unbound drawElementsInstanced');
           gl.drawRangeElements(gl.TRIANGLES, 0, 2, 3, gl.UNSIGNED_SHORT, 0x41414140);
           check(gl.getError() === gl.INVALID_OPERATION, 'unbound drawRangeElements');

           // Negative counts/offsets/strides rejected.
           const vbo = gl.createBuffer();
           gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
           gl.bufferData(gl.ARRAY_BUFFER, -16, gl.STATIC_DRAW);
           check(gl.getError() === gl.INVALID_VALUE, 'negative bufferData size');
           const verts = new Float32Array([-1, -1, 3, -1, -1, 3]);
           gl.bufferData(gl.ARRAY_BUFFER, verts, gl.STATIC_DRAW);
           check(gl.getError() === gl.NO_ERROR, 'valid bufferData');

           gl.vertexAttribPointer(0, 2, gl.FLOAT, false, -4, 0);
           check(gl.getError() === gl.INVALID_VALUE, 'negative stride');
           gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 256, 0);
           check(gl.getError() === gl.INVALID_VALUE, 'oversized stride');
           gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, -4);
           check(gl.getError() === gl.INVALID_VALUE, 'negative attrib offset');

           // bufferSubData & copyBufferSubData bounds.
           gl.bufferSubData(gl.ARRAY_BUFFER, -4, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_VALUE, 'negative bufferSubData offset');
           gl.bufferSubData(gl.ARRAY_BUFFER, 24, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_VALUE, 'oob bufferSubData');
           const copyDst = gl.createBuffer();
           gl.bindBuffer(gl.COPY_WRITE_BUFFER, copyDst);
           gl.bufferData(gl.COPY_WRITE_BUFFER, 16, gl.STATIC_DRAW);
           gl.copyBufferSubData(gl.ARRAY_BUFFER, gl.COPY_WRITE_BUFFER, -4, 0, 4);
           check(gl.getError() === gl.INVALID_VALUE, 'negative copyBufferSubData');
           gl.copyBufferSubData(gl.ARRAY_BUFFER, gl.COPY_WRITE_BUFFER, 0, 0, 20);
           check(gl.getError() === gl.INVALID_VALUE, 'oob copyBufferSubData');
           gl.copyBufferSubData(gl.ARRAY_BUFFER, gl.COPY_WRITE_BUFFER, 0, 0, 8);
           check(gl.getError() === gl.NO_ERROR, 'valid copyBufferSubData');

           // Indexed and array draw bounds checks.
           const ebo = gl.createBuffer();
           gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, ebo);
           gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array([0, 1, 2]), gl.STATIC_DRAW);
           gl.enableVertexAttribArray(0);
           gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
           check(gl.getError() === gl.NO_ERROR, 'valid attrib setup');

           gl.drawElements(gl.TRIANGLES, -1, gl.UNSIGNED_SHORT, 0);
           check(gl.getError() === gl.INVALID_VALUE, 'negative drawElements count');
           gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, -2);
           check(gl.getError() === gl.INVALID_VALUE, 'negative drawElements offset');
           gl.drawElements(gl.TRIANGLES, 6, gl.UNSIGNED_SHORT, 0);
           check(gl.getError() === gl.INVALID_OPERATION, 'oob drawElements count');
           gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 4);
           check(gl.getError() === gl.INVALID_OPERATION, 'oob drawElements offset');
           gl.drawArrays(gl.TRIANGLES, 0, 4);
           check(gl.getError() === gl.INVALID_OPERATION, 'oob drawArrays count');
           gl.drawArrays(gl.TRIANGLES, -1, 3);
           check(gl.getError() === gl.INVALID_VALUE, 'negative drawArrays first');

           // 3. Uniform block with > 16 active uniforms (previously overflowed 16-int buffer).
           const vs = gl.createShader(gl.VERTEX_SHADER);
           gl.shaderSource(vs, `#version 300 es
             in vec2 pos;
             void main() { gl_Position = vec4(pos, 0.0, 1.0); }
           `);
           gl.compileShader(vs);
           check(gl.getShaderParameter(vs, gl.COMPILE_STATUS), 'vs compile');
           const fields = Array.from({length: 20}, (_, i) => 'vec4 u' + i + ';').join(' ');
           const sum = Array.from({length: 20}, (_, i) => 'u' + i).join(' + ');
           const fs = gl.createShader(gl.FRAGMENT_SHADER);
           gl.shaderSource(fs, `#version 300 es
             precision mediump float;
             layout(std140) uniform BigBlock { ${fields} };
             out vec4 color;
             void main() { color = vec4(0.0, 1.0, 0.0, 1.0) + (${sum}); }
           `);
           gl.compileShader(fs);
           check(gl.getShaderParameter(fs, gl.COMPILE_STATUS), 'fs compile: ' + gl.getShaderInfoLog(fs));
           const prog = gl.createProgram();
           gl.attachShader(prog, vs);
           gl.attachShader(prog, fs);
           gl.bindAttribLocation(prog, 0, 'pos');
           gl.linkProgram(prog);
           check(gl.getProgramParameter(prog, gl.LINK_STATUS), 'program link');
           const blockIdx = gl.getUniformBlockIndex(prog, 'BigBlock');
           check(blockIdx !== gl.INVALID_INDEX, 'block index');
           const ubo = gl.createBuffer();
           gl.bindBufferBase(gl.UNIFORM_BUFFER, 0, ubo);
           gl.bufferData(gl.UNIFORM_BUFFER, 20 * 16, gl.STATIC_DRAW);
           gl.uniformBlockBinding(prog, blockIdx, 0);
           const activeCount = gl.getActiveUniformBlockParameter(prog, blockIdx, gl.UNIFORM_BLOCK_ACTIVE_UNIFORMS);
           check(activeCount === 20, 'active uniforms count: ' + activeCount);
           const indices = gl.getActiveUniformBlockParameter(prog, blockIdx, gl.UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES);
           check(indices instanceof Uint32Array && indices.length === 20, 'uniform block indices: ' + (indices && indices.length));
           check(gl.getError() === gl.NO_ERROR, 'uniform block query clean');

           // Unknown pnames rejected by allowlist.
           gl.getParameter(0x9999);
           check(gl.getError() === gl.INVALID_ENUM, 'invalid getParameter pname');
           gl.getActiveUniformBlockParameter(prog, blockIdx, 0x9999);
           check(gl.getError() === gl.INVALID_ENUM, 'invalid uniform block pname');

           // Valid drawElements renders green pixels and exact-size readPixels succeeds.
           gl.useProgram(prog);
           gl.drawElements(gl.TRIANGLES, 3, gl.UNSIGNED_SHORT, 0);
           check(gl.getError() === gl.NO_ERROR, 'valid drawElements');
           const pxBuf = new Uint8Array(4);
           gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pxBuf);
           check(gl.getError() === gl.NO_ERROR, 'valid readPixels');
           check(pxBuf[0] === 0 && pxBuf[1] === 255 && pxBuf[2] === 0 && pxBuf[3] === 255, 'rendered pixel: ' + Array.from(pxBuf).join());

           // 4. Huge pixelStorei / undersized buffers rejected without OOM.
           const tex = gl.createTexture();
           gl.bindTexture(gl.TEXTURE_2D, tex);
           gl.pixelStorei(gl.UNPACK_SKIP_ROWS, -5);
           check(gl.getError() === gl.INVALID_VALUE, 'negative pixelStorei');
           gl.pixelStorei(gl.UNPACK_SKIP_ROWS, 100000000);
           gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(16));
           check(gl.getError() === gl.INVALID_OPERATION, 'huge UNPACK_SKIP_ROWS texImage2D');
           gl.pixelStorei(gl.UNPACK_SKIP_ROWS, 0);
           gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 4, 4, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(8));
           check(gl.getError() === gl.INVALID_OPERATION, 'undersized texImage2D');
           gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, -1, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
           check(gl.getError() === gl.INVALID_VALUE, 'negative texImage2D dims');
           gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(16));
           check(gl.getError() === gl.NO_ERROR, 'exact texImage2D');
           gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 100000000);
           gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_OPERATION, 'huge UNPACK_ROW_LENGTH texSubImage2D');
           gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 0);
           gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 2, 2, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_OPERATION, 'undersized texSubImage2D');
           gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.NO_ERROR, 'exact texSubImage2D');

           gl.pixelStorei(gl.PACK_SKIP_ROWS, 100000000);
           gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_OPERATION, 'huge PACK_SKIP_ROWS readPixels');
           gl.pixelStorei(gl.PACK_SKIP_ROWS, 0);
           gl.readPixels(0, 0, 2, 2, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_OPERATION, 'undersized readPixels');
           gl.readPixels(0, 0, -1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
           check(gl.getError() === gl.INVALID_VALUE, 'negative readPixels dims');

           // 5. Concurrent context cap evicts oldest contexts cleanly.
           const extra = [];
           for (let i = 0; i < 18; i++) {
             const el = document.createElement('canvas');
             el.width = 4; el.height = 4;
             const c = el.getContext('webgl2');
             check(c !== null, 'create context ' + i);
             extra.push(c);
           }
           check(gl.isContextLost() && gl.drawingBufferWidth === 0, 'original context evicted');
           check(extra[0].isContextLost() && extra[1].isContextLost(), 'oldest extra contexts evicted');
           for (let i = 2; i < extra.length; i++) {
             check(!extra[i].isContextLost() && extra[i].drawingBufferWidth === 4, 'recent context alive ' + i);
           }
           log.push('ok');
         }",
    );
    assert!(
        status == "ok" || status == "no-webgl",
        "unexpected status: {status}"
    );
}
