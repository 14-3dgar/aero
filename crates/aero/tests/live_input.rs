#![cfg(feature = "script")]
//! Trusted user input (`Command::Input`): pointer, wheel and key events,
//! their default actions, page-owned scrolling and navigation requests.
use aero::script::{
    ScriptView, ScriptViewport,
    client::ScriptClient,
    process::{InputEvent, Modifiers},
    resources::ThreadedResources,
};
use std::path::Path;

const PAGE: &str = r##"<!doctype html><title>  Input
  test </title><style>
body { margin: 0; height: 3000px }
#box { position: absolute; left: 10px; top: 10px; width: 100px; height: 50px; background: rgb(0, 0, 200) }
#box:hover { background: rgb(0, 200, 0) }
#field { position: absolute; left: 10px; top: 100px; width: 150px; height: 24px }
#other { position: absolute; left: 200px; top: 100px; width: 80px; height: 24px }
#pick { position: absolute; left: 300px; top: 100px; width: 80px; height: 24px }
#link { position: absolute; left: 10px; top: 150px; width: 80px; height: 20px; display: block }
#jump { position: absolute; left: 100px; top: 150px; width: 80px; height: 20px; display: block }
#script { position: absolute; left: 200px; top: 150px; width: 80px; height: 20px; display: block }
#target { position: absolute; left: 0; top: 1200px; height: 10px; width: 10px }
#grab { position: absolute; left: 300px; top: 10px; width: 50px; height: 50px; cursor: url(hand.png) 4 4, grab }
</style>
<div id=box></div>
<form id=form action="next.html"><input id=field><input id=other>
<select id=pick><option>one<option disabled>two<option>three</select></form>
<a id=link href="next.html?x=1">Next</a><a id=jump href="#target">Jump</a>
<a id=script href="javascript:window.ran = (window.ran || 0) + 1">Run</a>
<div id=target></div><div id=grab><b>drag</b></div>
<!-- Prefetch hints are ignored (they once failed the whole session). -->
<script type=speculationrules>{"prefetch": [{"source": "list", "urls": ["next.html"]}]}</script>
<script>
  window.log = [];
  const record = e => log.push(e.type + ':' + (e.target.id || e.target.nodeName) + (e.isTrusted ? '' : ':untrusted'));
  for (const type of ['pointerover', 'pointerenter', 'mouseover', 'mouseenter', 'pointermove', 'mousemove', 'pointerout',
    'pointerleave', 'mouseout', 'mouseleave', 'pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick',
    'focus', 'blur', 'keydown', 'keypress', 'keyup', 'beforeinput', 'input', 'change', 'wheel'])
    document.getElementById('box').addEventListener(type, record);
  const field = document.getElementById('field');
  for (const type of ['focus', 'blur', 'keydown', 'keypress', 'keyup', 'beforeinput', 'input', 'change'])
    field.addEventListener(type, record);
  window.submits = 0;
  document.getElementById('form').addEventListener('submit', e => { submits++; e.preventDefault(); });
  window.scrolls = 0;
  addEventListener('scroll', () => scrolls++);
</script>"##;

fn view() -> ScriptViewport {
    ScriptViewport {
        width: 400,
        height: 300,
        scroll_y: 0.,
    }
}

fn open() -> ScriptClient {
    open_page(PAGE)
}

fn open_page(page: &str) -> ScriptClient {
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let errors = client
        .open_progressive_with_loader(
            page.as_bytes().to_vec(),
            2000,
            ScriptView {
                width: 400,
                height: 300,
                url: Some("https://example.test/dir/index.html".into()),
                ..Default::default()
            },
            Box::new(ThreadedResources::new(|_| None)),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    while client.is_loading() {
        advance(&mut client);
    }
    client
}

/// Runs due tasks with the page's own scroll offset.
fn advance(client: &mut ScriptClient) {
    let viewport = ScriptViewport {
        scroll_y: client.scroll_y(),
        ..view()
    };
    let errors = client.advance_with_viewport(0., Some(viewport)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
}

fn send(client: &mut ScriptClient, event: InputEvent) -> aero::script::client::InputOutcome {
    let outcome = client.input(event).unwrap();
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    outcome
}

fn check(client: &mut ScriptClient, condition: &str) {
    let errors = client
        .evaluate(format!(
            "if (!({condition})) throw Error('failed: ' + {condition:?} + ' log=' + JSON.stringify(log))"
        ))
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
}

const NONE: Modifiers = Modifiers {
    shift: false,
    control: false,
    alt: false,
    meta: false,
};

fn click(client: &mut ScriptClient, x: f32, y: f32) {
    for down in [true, false] {
        let (button, clicks, modifiers) = (0, 1, NONE);
        send(
            client,
            if down {
                InputEvent::PointerDown {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            } else {
                InputEvent::PointerUp {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            },
        );
    }
}

fn key(client: &mut ScriptClient, key: &str, text: Option<&str>, modifiers: Modifiers) {
    send(
        client,
        InputEvent::KeyDown {
            key: key.into(),
            code: String::new(),
            text: text.map(str::to_owned),
            repeat: false,
            modifiers,
        },
    );
    send(
        client,
        InputEvent::KeyUp {
            key: key.into(),
            code: String::new(),
            modifiers,
        },
    );
}

fn pixel(client: &mut ScriptClient, x: u32, y: u32) -> [u8; 3] {
    let frame = client.paint(view()).unwrap();
    let i = ((y * frame.width + x) * 4) as usize;
    [frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]]
}

#[test]
fn pointer_input_hovers_clicks_and_focuses() {
    let mut client = open();
    assert_eq!(pixel(&mut client, 50, 30), [0, 0, 200]);
    let outcome = send(
        &mut client,
        InputEvent::PointerMove {
            x: 50.,
            y: 30.,
            modifiers: NONE,
        },
    );
    assert_eq!(outcome.cursor, "default");
    check(
        &mut client,
        "log.join() === 'pointerover:box,pointerenter:box,mouseover:box,mouseenter:box,pointermove:box,mousemove:box'",
    );
    assert_eq!(pixel(&mut client, 50, 30), [0, 200, 0], ":hover applies");
    check(&mut client, "(log.length = 0, true)");
    click(&mut client, 50., 30.);
    check(
        &mut client,
        "log.join() === 'pointerdown:box,mousedown:box,pointerup:box,mouseup:box,click:box'",
    );
    check(&mut client, "(log.length = 0, true)");
    // Leaving the box ends its hover.
    send(
        &mut client,
        InputEvent::PointerMove {
            x: 300.,
            y: 250.,
            modifiers: NONE,
        },
    );
    check(
        &mut client,
        "log.join() === 'pointerout:box,pointerleave:box,mouseout:box,mouseleave:box'",
    );
    assert_eq!(pixel(&mut client, 50, 30), [0, 0, 200]);
    // CSS `cursor` (inherited; a custom image falls back to its keyword).
    for (x, y) in [(305., 15.), (340., 50.)] {
        let over = send(
            &mut client,
            InputEvent::PointerMove {
                x,
                y,
                modifiers: NONE,
            },
        );
        assert_eq!(over.cursor, "grab");
    }
    check(
        &mut client,
        "getComputedStyle(document.getElementById('grab')).cursor === 'grab'",
    );
    // Links report the pointer cursor; clicking one asks the host to
    // navigate to its absolute URL.
    let over_link = send(
        &mut client,
        InputEvent::PointerMove {
            x: 20.,
            y: 160.,
            modifiers: NONE,
        },
    );
    assert_eq!(over_link.cursor, "pointer");
    click(&mut client, 20., 160.);
    assert_eq!(
        client.take_navigation().as_deref(),
        Some("https://example.test/dir/next.html?x=1")
    );
    // Reloading asks the host to navigate to the document's own URL.
    check(&mut client, "(location.reload(), true)");
    assert_eq!(
        client.take_navigation().as_deref(),
        Some("https://example.test/dir/index.html")
    );
    // A javascript: link runs its script in a task, without navigating.
    click(&mut client, 210., 160.);
    advance(&mut client);
    check(&mut client, "window.ran === 1");
    assert!(client.take_navigation().is_none());
    client.close().unwrap();
}

#[test]
fn keyboard_input_edits_focused_fields_and_moves_focus() {
    let mut client = open();
    click(&mut client, 20., 110.);
    check(
        &mut client,
        "document.activeElement.id === 'field' && log.join() === 'focus:field'",
    );
    check(&mut client, "(log.length = 0, true)");
    key(&mut client, "h", Some("h"), NONE);
    key(&mut client, "i", Some("i"), NONE);
    check(&mut client, "field.value === 'hi'");
    check(
        &mut client,
        "log.slice(0, 6).join() === 'keydown:field,keypress:field,beforeinput:field,input:field,keyup:field,keydown:field'",
    );
    // The focused field paints a caret after its text.
    let focused = client.paint(view()).unwrap();
    key(&mut client, "ArrowLeft", None, NONE);
    let moved = client.paint(view()).unwrap();
    assert_ne!(
        focused.pixels, moved.pixels,
        "the caret moved with the selection"
    );
    key(&mut client, "!", Some("!"), NONE);
    check(
        &mut client,
        "field.value === 'h!i' && field.selectionStart === 2",
    );
    key(&mut client, "Backspace", None, NONE);
    check(&mut client, "field.value === 'hi'");
    // Control+A selects everything; typing replaces the selection.
    let control = Modifiers {
        control: true,
        ..NONE
    };
    key(&mut client, "a", None, control);
    key(&mut client, "x", Some("x"), NONE);
    check(&mut client, "field.value === 'x'");
    // Enter commits the edit (change) and submits the form implicitly.
    check(&mut client, "(log.length = 0, true)");
    key(&mut client, "Enter", None, NONE);
    check(&mut client, "log.includes('change:field') && submits === 1");
    // Tab moves focus to the next field (selecting its text) and blurs this one.
    key(&mut client, "Tab", None, NONE);
    check(
        &mut client,
        "document.activeElement.id === 'other' && log.includes('blur:field')",
    );
    let shift = Modifiers {
        shift: true,
        ..NONE
    };
    key(&mut client, "Tab", None, shift);
    check(&mut client, "document.activeElement.id === 'field'");
    // Copy and paste go through the host's clipboard.
    key(&mut client, "a", None, control);
    let copied = client
        .input(InputEvent::KeyDown {
            key: "c".into(),
            code: "KeyC".into(),
            text: None,
            repeat: false,
            modifiers: control,
        })
        .unwrap();
    assert_eq!(copied.clipboard.as_deref(), Some("x"));
    key(&mut client, "End", None, NONE);
    send(
        &mut client,
        InputEvent::Paste {
            text: "y\nz".into(),
        },
    );
    check(&mut client, "field.value === 'xy z'");
    // Arrow keys in a select skip disabled options.
    check(
        &mut client,
        "(document.getElementById('pick').focus(), document.activeElement.id === 'pick')",
    );
    key(&mut client, "ArrowDown", None, NONE);
    check(
        &mut client,
        "document.getElementById('pick').value === 'three'",
    );
    check(&mut client, "(field.focus(), true)");
    // Clicking elsewhere unfocuses; a change fires only after a new edit.
    check(&mut client, "(log.length = 0, true)");
    click(&mut client, 300., 250.);
    check(
        &mut client,
        "document.activeElement === document.body && log.join() === 'blur:field'",
    );
    client.close().unwrap();
}

#[test]
fn pages_scroll_themselves_from_wheel_keys_script_and_fragments() {
    let mut client = open();
    let wheel = |client: &mut ScriptClient, dy: f32| {
        send(
            client,
            InputEvent::Wheel {
                x: 300.,
                y: 250.,
                dx: 0.,
                dy,
                modifiers: NONE,
            },
        )
    };
    wheel(&mut client, 120.);
    assert_eq!(client.scroll_y(), 120.);
    advance(&mut client);
    check(&mut client, "scrollY === 120 && scrolls === 1");
    // Scrolling never leaves the scroll range (3000 - 300).
    wheel(&mut client, 10_000.);
    assert_eq!(client.scroll_y(), 2700.);
    wheel(&mut client, -10_000.);
    assert_eq!(client.scroll_y(), 0.);
    // Keyboard scrolling when no field has focus.
    key(&mut client, "End", None, NONE);
    assert_eq!(client.scroll_y(), 2700.);
    key(&mut client, "Home", None, NONE);
    assert_eq!(client.scroll_y(), 0.);
    // Script scrolling.
    check(
        &mut client,
        "(scrollTo(0, 400), scrollBy({top: 50}), scrollY === 450)",
    );
    advance(&mut client);
    assert_eq!(client.scroll_y(), 450.);
    // Frames and hit tests follow the page's offset.
    let frame = client
        .paint(ScriptViewport {
            scroll_y: client.scroll_y(),
            ..view()
        })
        .unwrap();
    assert_eq!(frame.scroll_y, 450.);
    assert_eq!(frame.title, "Input test");
    // A fragment link scrolls to its target without a navigation.
    check(&mut client, "(scrollTo(0, 0), true)");
    advance(&mut client);
    click(&mut client, 110., 160.);
    assert_eq!(client.scroll_y(), 1200.);
    assert!(client.take_navigation().is_none());
    check(&mut client, "location.hash === '#target'");
    client.close().unwrap();
}

const SCROLLERS: &str = r##"<!doctype html><style>
body { margin: 0; height: 3000px }
#list { position: absolute; left: 0; top: 0; width: 200px; height: 100px; overflow: auto }
#list div { height: 50px }
#hidden { position: absolute; left: 250px; top: 0; width: 100px; height: 100px; overflow: hidden }
#hidden div { height: 300px; background: rgb(200, 0, 0) }
</style>
<div id=list><div id=a style="background: rgb(200, 0, 0)"></div><div id=b style="background: rgb(0, 200, 0)"></div>
<div id=c style="background: rgb(0, 0, 200)"></div><div id=d></div><div id=e></div></div>
<div id=hidden><div></div><div id=deep style="background: rgb(0, 0, 200)"></div></div>
<script>
  window.log = [];
  window.listScrolls = 0;
  list.addEventListener('scroll', e => listScrolls += e.isTrusted && !e.bubbles ? 1 : 100);
  window.scrolls = 0;
  addEventListener('scroll', () => scrolls++);
</script>"##;

#[test]
fn scroll_containers_scroll_paint_and_hit_test_their_content() {
    let mut client = open_page(SCROLLERS);
    let wheel = |client: &mut ScriptClient, x: f32, dy: f32| {
        send(
            client,
            InputEvent::Wheel {
                x,
                y: 50.,
                dx: 0.,
                dy,
                modifiers: NONE,
            },
        )
    };
    assert_eq!(pixel(&mut client, 50, 25), [200, 0, 0]);
    // A thumb at the list's right edge shows it scrolls (overflow: hidden
    // shows none).
    assert_ne!(pixel(&mut client, 195, 10), [200, 0, 0]);
    assert_eq!(pixel(&mut client, 195, 90), [0, 200, 0]);
    assert_eq!(pixel(&mut client, 345, 10), [200, 0, 0]);
    // The wheel scrolls the innermost scroll container under the pointer.
    wheel(&mut client, 50., 60.);
    assert_eq!(client.scroll_y(), 0.);
    advance(&mut client);
    check(
        &mut client,
        "list.scrollTop === 60 && listScrolls === 1 && scrolls === 0",
    );
    // Its content paints, hit tests and reports geometry moved by the offset.
    assert_eq!(pixel(&mut client, 50, 25), [0, 200, 0]);
    check(
        &mut client,
        "document.elementFromPoint(50, 25) === b && b.getBoundingClientRect().top === -10",
    );
    // At the end of its range the viewport takes the scroll, and back.
    wheel(&mut client, 50., 1000.);
    check(&mut client, "list.scrollTop === 150");
    // The thumb moved to the end of its track.
    assert_ne!(pixel(&mut client, 195, 90), [255, 255, 255]);
    assert_eq!(pixel(&mut client, 195, 10), [255, 255, 255]);
    wheel(&mut client, 50., 30.);
    assert_eq!(client.scroll_y(), 30.);
    // (The list is under the pointer again once the page is back at the top.)
    wheel(&mut client, 50., -30.);
    check(&mut client, "list.scrollTop === 120 && scrollY === 30");
    wheel(&mut client, 50., -10_000.);
    check(&mut client, "list.scrollTop === 0 && scrollY === 30");
    wheel(&mut client, 50., -10_000.);
    assert_eq!(client.scroll_y(), 0.);
    // overflow: hidden scrolls for script only.
    wheel(&mut client, 300., 50.);
    check(&mut client, "hidden.scrollTop === 0 && scrollY === 50");
    check(
        &mut client,
        "(scrollTo(0, 0), hidden.scrollTop = 1000, hidden.scrollTop === 500)",
    );
    advance(&mut client);
    check(
        &mut client,
        "(hidden.scrollTop = 350, hidden.scrollLeft === 0)",
    );
    assert_eq!(pixel(&mut client, 300, 25), [0, 0, 200]);
    // scrollIntoView scrolls each container around the element.
    check(
        &mut client,
        "(deep.scrollIntoView(), e.scrollIntoView({block: 'end'}), hidden.scrollTop === 300 && list.scrollTop === 150)",
    );
    check(
        &mut client,
        "(a.scrollIntoView({block: 'nearest'}), list.scrollTop === 0)",
    );
    // Scrolling keys move the container last pressed.
    click(&mut client, 50., 50.);
    key(&mut client, "ArrowDown", None, NONE);
    check(&mut client, "list.scrollTop === 40 && scrollY === 0");
    key(&mut client, "End", None, NONE);
    check(&mut client, "list.scrollTop === 150 && scrollY === 0");
    client.close().unwrap();
}

#[test]
fn sliders_follow_the_pointer_and_arrow_keys() {
    // The thumb (16px) travels over the 100px between its half-widths.
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 }
        #r { position: absolute; left: 10px; top: 10px; width: 116px; height: 16px; margin: 0 }</style>
        <input id=r type=range><script>
          window.log = [];
          for (const type of ['input', 'change'])
            r.addEventListener(type, e => log.push(e.type + ':' + r.value + (e.isTrusted ? '' : ':untrusted')));
        </script>"#,
    );
    let at = |x: f32| (x, 18.);
    let (x, y) = at(10. + 8. + 25.);
    send(
        &mut client,
        InputEvent::PointerDown {
            x,
            y,
            button: 0,
            clicks: 1,
            modifiers: NONE,
        },
    );
    let (x, y) = at(10. + 8. + 75.);
    send(
        &mut client,
        InputEvent::PointerMove {
            x,
            y,
            modifiers: NONE,
        },
    );
    // Dragging past the end clamps to the maximum.
    send(
        &mut client,
        InputEvent::PointerUp {
            x: 300.,
            y,
            button: 0,
            clicks: 1,
            modifiers: NONE,
        },
    );
    check(&mut client, "log.join() === 'input:25,input:75,change:75'");
    check(
        &mut client,
        "(log.length = 0, document.activeElement === r)",
    );
    key(&mut client, "ArrowRight", None, NONE);
    key(&mut client, "Home", None, NONE);
    check(
        &mut client,
        "log.join() === 'input:76,change:76,input:0,change:0'",
    );
    client.close().unwrap();
}

#[test]
fn pointer_and_key_input_reach_the_documents_of_iframes() {
    // The child document gets the events at its own coordinates and the
    // focus for keys; the parent sees neither, and gets them back once the
    // pointer presses outside the frame.
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 }
        iframe { position: absolute; left: 50px; top: 40px; width: 200px; height: 100px; border: 0 }
        #outside { position: absolute; left: 300px; top: 40px; width: 60px; height: 20px; margin: 0 }</style>
        <iframe srcdoc="<style>body { margin: 0 } #check { position: absolute; left: 10px; top: 10px; width: 20px; height: 20px; margin: 0 }
          #field { position: absolute; left: 10px; top: 50px; width: 100px; height: 20px; margin: 0 }</style>
          <input id=check type=checkbox><input id=field>
          <script>window.log = []; for (const type of ['pointerenter', 'click', 'pointerleave'])
            addEventListener(type, e => log.push(e.type + ':' + (e.target.id || e.target.nodeName) + ':' + e.clientX + ',' + e.clientY + ':' + e.isTrusted), true);</script>"></iframe>
        <input id=outside><script>
          window.log = [];
          for (const type of ['click', 'keydown']) addEventListener(type, e => log.push(e.type + ':' + (e.target.id || e.target.nodeName)), true);
        </script>"#,
    );
    advance(&mut client);
    click(&mut client, 50. + 15., 40. + 15.);
    check(&mut client, "log.length === 0");
    check(
        &mut client,
        "frames[0].document.getElementById('check').checked",
    );
    check(
        &mut client,
        "frames[0].log.filter(entry => entry.startsWith('click')).join() === 'click:check:15,15:true'",
    );
    click(&mut client, 50. + 20., 40. + 60.);
    key(&mut client, "a", Some("a"), NONE);
    check(
        &mut client,
        "frames[0].document.getElementById('field').value === 'a'",
    );
    check(&mut client, "log.length === 0");
    click(&mut client, 310., 50.);
    key(&mut client, "b", Some("b"), NONE);
    check(
        &mut client,
        "outside.value === 'b' && log.join() === 'click:outside,keydown:outside'",
    );
    // Leaving the frame for the parent fires pointerleave in the child.
    check(
        &mut client,
        "frames[0].log.at(-1).startsWith('pointerleave')",
    );
    client.close().unwrap();
}

#[test]
fn new_tabs_open_from_links_and_window_open_with_user_activation() {
    use aero::script::process::OpenWindow;
    let mut client = open_page(
        r##"<!doctype html><style>body { margin: 0 } a { display: block; height: 20px }</style>
        <a id=blank href="a.html" target="_blank">blank</a>
        <a id=plain href="b.html">plain</a>
        <a id=named href="c.html" target="elsewhere">named</a>
        <a id=opener href="#" onclick="window.opened = open('d.html'); return false">open</a>
        <script>window.early = open('e.html');</script>"##,
    );
    let tab = |url: &str, background: bool| OpenWindow {
        url: format!("https://example.test/dir/{url}"),
        background,
    };
    // Without user activation window.open is blocked.
    assert!(client.take_open_windows().is_empty());
    check(&mut client, "window.early === null");
    // A target=_blank link opens a tab in front.
    click(&mut client, 5., 5.);
    assert_eq!(client.take_open_windows(), [tab("a.html", false)]);
    assert!(client.take_navigation().is_none());
    // Ctrl-click opens a plain link in a background tab; a middle click too.
    let control = Modifiers {
        control: true,
        ..NONE
    };
    for down in [true, false] {
        let (x, y, button, clicks, modifiers) = (5., 25., 0, 1, control);
        send(
            &mut client,
            if down {
                InputEvent::PointerDown {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            } else {
                InputEvent::PointerUp {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            },
        );
    }
    assert_eq!(client.take_open_windows(), [tab("b.html", true)]);
    for down in [true, false] {
        let (x, y, button, clicks, modifiers) = (5., 25., 1, 1, NONE);
        send(
            &mut client,
            if down {
                InputEvent::PointerDown {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            } else {
                InputEvent::PointerUp {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            },
        );
    }
    assert_eq!(client.take_open_windows(), [tab("b.html", true)]);
    assert!(client.take_navigation().is_none());
    // A target naming no frame opens a tab.
    click(&mut client, 5., 45.);
    assert_eq!(client.take_open_windows(), [tab("c.html", false)]);
    // window.open from a click handler opens one tab and returns null.
    click(&mut client, 5., 65.);
    assert_eq!(client.take_open_windows(), [tab("d.html", false)]);
    check(&mut client, "window.opened === null");
    // Opening used up the activation.
    check(&mut client, "open('f.html') === null");
    advance(&mut client);
    assert!(client.take_open_windows().is_empty());
    client.close().unwrap();
}

#[test]
fn dragging_selects_text_that_copies_as_shown() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0; font: 20px sans-serif; width: 300px }
        p { margin: 0 0 20px }</style>
        <p id=one>alpha   beta
        gamma</p><p id=two>delta epsilon</p>
        <script>window.copies = 0; addEventListener('copy', () => copies++);</script>"#,
    );
    let press = |client: &mut ScriptClient, x: f32, y: f32, clicks: u8, down: bool| {
        let (button, modifiers) = (0, NONE);
        send(
            client,
            if down {
                InputEvent::PointerDown {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            } else {
                InputEvent::PointerUp {
                    x,
                    y,
                    button,
                    clicks,
                    modifiers,
                }
            },
        );
    };
    // From the start of the first paragraph into the second one.
    press(&mut client, 1., 10., 1, true);
    send(
        &mut client,
        InputEvent::PointerMove {
            x: 60.,
            y: 50.,
            modifiers: NONE,
        },
    );
    press(&mut client, 60., 50., 1, false);
    check(
        &mut client,
        "getSelection().anchorNode === one.firstChild && getSelection().anchorOffset === 0",
    );
    check(&mut client, "getSelection().focusNode === two.firstChild");
    // Copying gives the text as shown: collapsed spaces, a line break
    // between the paragraphs.
    let control = Modifiers {
        control: true,
        ..NONE
    };
    let copied = send(
        &mut client,
        InputEvent::KeyDown {
            key: "c".into(),
            code: "KeyC".into(),
            text: None,
            repeat: false,
            modifiers: control,
        },
    )
    .clipboard
    .unwrap_or_default();
    assert!(copied.starts_with("alpha beta gamma\nd"), "{copied:?}");
    check(&mut client, "copies === 1");
    // A double press selects the word under the pointer.
    press(&mut client, 70., 10., 1, true);
    press(&mut client, 70., 10., 1, false);
    press(&mut client, 70., 10., 2, true);
    press(&mut client, 70., 10., 2, false);
    check(&mut client, "getSelection().toString() === 'beta'");
    // A plain press collapses it.
    press(&mut client, 70., 10., 1, true);
    press(&mut client, 70., 10., 1, false);
    check(&mut client, "getSelection().isCollapsed");
    client.close().unwrap();
}

#[test]
fn find_in_page_counts_matches_and_scrolls_to_the_active_one() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0; font: 20px sans-serif }</style>
        <p>Needle at the top, and a NEEDLE.</p><div style="height: 2000px"></div>
        <p id=far>the last needle</p>"#,
    );
    let find = |client: &mut ScriptClient, text: &str, backward: bool| {
        send(
            client,
            InputEvent::Find {
                text: text.into(),
                backward,
            },
        )
        .found
    };
    // A new query starts at its first match (case-insensitive).
    assert_eq!(find(&mut client, "needle", false), Some((3, 0)));
    check(&mut client, "scrollY === 0");
    // The same query again moves on, scrolling the match into view.
    assert_eq!(find(&mut client, "needle", false), Some((3, 1)));
    assert_eq!(find(&mut client, "needle", false), Some((3, 2)));
    check(&mut client, "scrollY > 1500");
    // Backward wraps around.
    assert_eq!(find(&mut client, "needle", true), Some((3, 1)));
    assert_eq!(find(&mut client, "missing", false), Some((0, 0)));
    assert_eq!(find(&mut client, "", false), Some((0, 0)));
    client.close().unwrap();
}

#[test]
fn selects_open_a_list_whose_choice_changes_them() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 } select { position: absolute; left: 10px; top: 10px; width: 100px; height: 20px }</style>
        <script>var log = [];</script>
        <select id=s onchange="log.push('change ' + this.value)" oninput="log.push('input')">
          <option>a<optgroup label=G><option disabled>b<option>c</optgroup><option>d</select>"#,
    );
    click(&mut client, 50., 20.);
    let popup = client
        .take_select_popup()
        .expect("the press opens the list");
    assert_eq!((popup.x, popup.y, popup.width), (10., 10., 100.));
    assert_eq!(popup.selected, 0);
    let entries: Vec<(&str, bool, bool, bool, i32)> = popup
        .options
        .iter()
        .map(|o| (o.label.as_str(), o.disabled, o.group, o.grouped, o.index))
        .collect();
    assert_eq!(
        entries,
        [
            ("a", false, false, false, 0),
            ("G", true, true, false, -1),
            ("b", true, false, true, 1),
            ("c", false, false, true, 2),
            ("d", false, false, false, 3),
        ]
    );
    send(&mut client, InputEvent::ChooseOption { index: 2 });
    check(
        &mut client,
        "s.value === 'c' && log.join() === 'input,change c'",
    );
    // Closing the list without a choice changes nothing.
    click(&mut client, 50., 20.);
    assert!(client.take_select_popup().is_some());
    send(&mut client, InputEvent::ChooseOption { index: -1 });
    check(&mut client, "s.value === 'c' && log.length === 2");
    client.close().unwrap();
}

#[test]
fn file_inputs_ask_for_files_and_hold_the_chosen_ones() {
    use aero::script::process::ChosenFile;
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 } input { position: absolute; left: 10px; top: 10px; width: 200px; height: 30px }</style>
        <script>var log = [], text = null;</script>
        <form id=form method=post enctype=multipart/form-data>
        <input type=file id=f name=upload multiple accept=".txt,image/*"
          oninput="log.push('input')" onchange="log.push('change ' + this.files.length); this.files[0].text().then(t => text = t)"
          oncancel="log.push('cancel')"></form>"#,
    );
    check(&mut client, "f.files.length === 0 && f.value === ''");
    click(&mut client, 50., 20.);
    let picker = client.take_file_picker().expect("the click asks for files");
    assert!(picker.multiple);
    assert_eq!(picker.accept, ".txt,image/*");
    let file = |name: &str, data: &str| ChosenFile {
        name: name.into(),
        mime: "text/plain".into(),
        last_modified_ms: 1000.,
        data: data.into(),
    };
    send(
        &mut client,
        InputEvent::ChooseFiles {
            files: Some(vec![file("a.txt", "aGk="), file("b.txt", "")]),
        },
    );
    check(
        &mut client,
        "log.join() === 'input,change 2' && f.files[0].name === 'a.txt' && f.files.item(1).size === 0 \
         && f.files[0].type === 'text/plain' && f.files[0].lastModified === 1000 \
         && f.value === 'C:\\\\fakepath\\\\a.txt' && f.files === f.files && text === 'hi' \
         && new FormData(form).getAll('upload').map(x => x.name).join() === 'a.txt,b.txt'",
    );
    // A canceled picker keeps the files and fires cancel.
    click(&mut client, 50., 20.);
    assert!(client.take_file_picker().is_some());
    send(&mut client, InputEvent::ChooseFiles { files: None });
    check(
        &mut client,
        "log.join() === 'input,change 2,cancel' && f.files.length === 2",
    );
    // Resetting the form clears them.
    check(
        &mut client,
        "form.reset(), f.files.length === 0 && f.value === ''",
    );
    client.close().unwrap();
}

#[test]
fn right_clicks_report_what_they_were_on_unless_the_page_cancels() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0; font: 20px sans-serif } a, p { display: block; height: 30px; margin: 0 }</style>
        <a href="/next">link</a><p id=own oncontextmenu="event.preventDefault()">own menu</p>"#,
    );
    let right = |client: &mut ScriptClient, y: f32| {
        for down in [true, false] {
            let (x, button, clicks, modifiers) = (10., 2, 1, NONE);
            send(
                client,
                if down {
                    InputEvent::PointerDown {
                        x,
                        y,
                        button,
                        clicks,
                        modifiers,
                    }
                } else {
                    InputEvent::PointerUp {
                        x,
                        y,
                        button,
                        clicks,
                        modifiers,
                    }
                },
            );
        }
    };
    right(&mut client, 10.);
    let menu = client.take_context_menu().expect("a menu for the link");
    assert_eq!(menu.link.as_deref(), Some("https://example.test/next"));
    assert_eq!((menu.x, menu.y, menu.editable), (10., 10., false));
    right(&mut client, 40.);
    assert_eq!(client.take_context_menu(), None, "the page showed its own");
    client.close().unwrap();
}

#[test]
fn escape_closes_the_modal_dialog_unless_its_cancel_is_canceled() {
    let mut client = open_page(
        "<!doctype html><dialog id=d><input id=i></dialog><script>window.log = [];\
         d.addEventListener('cancel', e => { log.push('cancel'); if (window.keep) e.preventDefault(); });\
         d.addEventListener('close', () => log.push('close'));\
         window.keep = true; d.showModal();</script>",
    );
    key(&mut client, "Escape", None, NONE);
    advance(&mut client);
    check(&mut client, "d.open && log.join() === 'cancel'");
    client.evaluate("window.keep = false".into()).unwrap();
    key(&mut client, "Escape", None, NONE);
    advance(&mut client);
    check(
        &mut client,
        "!d.open && !d.matches(':modal') && log.join() === 'cancel,cancel,close'",
    );
}

#[test]
fn viewport_resizes_fire_resize_and_media_query_changes() {
    let mut client = open_page(
        "<!doctype html><script>window.log = [];\
         addEventListener('resize', () => log.push('resize:' + innerWidth + 'x' + innerHeight));\
         const query = matchMedia('(max-width: 300px)');\
         query.addEventListener('change', e => log.push('change:' + e.matches + ':' + e.media));\
         </script>",
    );
    // Scrolling alone is no resize.
    let errors = client
        .advance_with_viewport(
            0.,
            Some(ScriptViewport {
                scroll_y: 5.,
                ..view()
            }),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    check(&mut client, "log.length === 0");
    let narrow = ScriptViewport {
        width: 250,
        height: 200,
        scroll_y: 0.,
    };
    let errors = client.advance_with_viewport(0., Some(narrow)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    check(
        &mut client,
        "log.join() === 'resize:250x200,change:true:(max-width: 300px)'",
    );
    // The same size again: nothing new.
    let errors = client.advance_with_viewport(0., Some(narrow)).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    check(&mut client, "log.length === 2");
}

#[test]
fn input_directional_selection_word_motion_textarea_and_undo_redo() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 }
        #i { position: absolute; left: 10px; top: 10px; width: 200px; height: 24px }
        #t { position: absolute; left: 10px; top: 50px; width: 200px; height: 80px }</style>
        <input id=i value="hello world foo"><textarea id=t>alpha beta
second line
third</textarea><script>window.log = [];</script>"#,
    );
    let ctrl = Modifiers {
        control: true,
        ..NONE
    };
    let shift = Modifiers {
        shift: true,
        ..NONE
    };
    let ctrl_shift = Modifiers {
        control: true,
        shift: true,
        ..NONE
    };

    // Focus input at index 0 and verify directional Shift+Arrow expands and shrinks cleanly.
    client
        .evaluate("i.focus(); i.setSelectionRange(0, 0);".into())
        .unwrap();
    key(&mut client, "ArrowRight", None, shift);
    key(&mut client, "ArrowRight", None, shift);
    key(&mut client, "ArrowRight", None, shift);
    check(
        &mut client,
        "i.selectionStart === 0 && i.selectionEnd === 3 && i.selectionDirection === 'forward'",
    );
    key(&mut client, "ArrowLeft", None, shift);
    check(
        &mut client,
        "i.selectionStart === 0 && i.selectionEnd === 2 && i.selectionDirection === 'forward'",
    );

    // Right-clicking selected text in <input> exposes the selection and editable flag.
    for down in [true, false] {
        send(
            &mut client,
            if down {
                InputEvent::PointerDown {
                    x: 20.,
                    y: 20.,
                    button: 2,
                    clicks: 1,
                    modifiers: NONE,
                }
            } else {
                InputEvent::PointerUp {
                    x: 20.,
                    y: 20.,
                    button: 2,
                    clicks: 1,
                    modifiers: NONE,
                }
            },
        );
    }
    let menu = client.take_context_menu().expect("context menu on input");
    assert!(menu.editable);
    assert_eq!(menu.selection, "he");

    // Word motion and word deletion ("hello world foo").
    client
        .evaluate("i.setSelectionRange(0, 0);".into())
        .unwrap();
    key(&mut client, "ArrowRight", None, ctrl);
    check(
        &mut client,
        "i.selectionStart === 5 && i.selectionEnd === 5",
    );
    key(&mut client, "Delete", None, ctrl);
    check(
        &mut client,
        "i.value === 'hello foo' && i.selectionStart === 5",
    );
    key(&mut client, "Backspace", None, ctrl);
    check(&mut client, "i.value === ' foo' && i.selectionStart === 0");

    // Undo / redo restores prior states.
    key(&mut client, "z", None, ctrl);
    check(&mut client, "i.value === 'hello foo'");
    key(&mut client, "z", None, ctrl);
    check(&mut client, "i.value === 'hello world foo'");
    key(&mut client, "z", None, ctrl_shift);
    check(&mut client, "i.value === 'hello foo'");
    key(&mut client, "y", None, ctrl);
    check(&mut client, "i.value === ' foo'");

    // Textarea vertical line motion and line-local Home/End.
    client
        .evaluate("t.focus(); t.setSelectionRange(3, 3);".into())
        .unwrap();
    key(&mut client, "ArrowDown", None, NONE);
    check(
        &mut client,
        "t.selectionStart === 14 && t.selectionEnd === 14",
    ); // "alpha beta\nsec|ond line"
    key(&mut client, "End", None, NONE);
    check(
        &mut client,
        "t.selectionStart === 22 && t.selectionEnd === 22",
    );
    key(&mut client, "Home", None, NONE);
    check(
        &mut client,
        "t.selectionStart === 11 && t.selectionEnd === 11",
    );
    key(&mut client, "ArrowUp", None, NONE);
    check(
        &mut client,
        "t.selectionStart === 0 && t.selectionEnd === 0",
    );
    client.close().unwrap();
}

#[test]
fn clipboard_events_provide_clipboard_data_and_respect_overrides() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 } input { position: absolute; left: 10px; top: 10px; width: 200px; height: 24px }</style>
        <input id=i value="abcdef"><script>
          window.log = [];
          window.blockPasteKey = false;
          i.addEventListener('copy', e => {
            log.push('copy:' + (e instanceof ClipboardEvent) + ':' + e.clipboardData.getData('text/plain'));
            e.clipboardData.setData('text/plain', 'CUSTOM');
            e.preventDefault();
          });
          i.addEventListener('paste', e => {
            log.push('paste:' + (e instanceof ClipboardEvent) + ':' + e.clipboardData.getData('text/plain'));
          });
          i.addEventListener('keydown', e => {
            if (window.blockPasteKey && e.ctrlKey && e.key.toLowerCase() === 'v') e.preventDefault();
          });
        </script>"#,
    );
    let ctrl = Modifiers {
        control: true,
        ..NONE
    };
    client
        .evaluate("i.focus(); i.setSelectionRange(1, 4);".into())
        .unwrap();

    // Custom copy via clipboardData.setData (copy's clipboardData starts empty per spec).
    let copy_outcome = send(
        &mut client,
        InputEvent::KeyDown {
            key: "c".into(),
            code: "KeyC".into(),
            text: None,
            modifiers: ctrl,
            repeat: false,
        },
    );
    assert_eq!(copy_outcome.clipboard.as_deref(), Some("CUSTOM"));
    check(&mut client, "log.join('|') === 'copy:true:'");

    // Paste delivers ClipboardEvent with clipboardData and inserts text.
    send(&mut client, InputEvent::Paste { text: "XYZ".into() });
    check(
        &mut client,
        "i.value === 'aXYZef' && log[1] === 'paste:true:XYZ'",
    );

    // Canceling Ctrl+V keydown suppresses the subsequent Paste event.
    client
        .evaluate("window.blockPasteKey = true;".into())
        .unwrap();
    send(
        &mut client,
        InputEvent::KeyDown {
            key: "v".into(),
            code: "KeyV".into(),
            text: None,
            modifiers: ctrl,
            repeat: false,
        },
    );
    send(
        &mut client,
        InputEvent::Paste {
            text: "BLOCKED".into(),
        },
    );
    check(&mut client, "i.value === 'aXYZef' && log.length === 2");
    client.close().unwrap();
}

#[test]
fn contenteditable_supports_typing_enter_backspace_and_paste() {
    let mut client = open_page(
        r#"<!doctype html><style>body { margin: 0 } #ed { position: absolute; left: 10px; top: 10px; width: 200px; height: 80px }</style>
        <div id=ed contenteditable="true">Hi</div><script>
          window.log = [];
          ed.addEventListener('beforeinput', e => log.push('bi:' + e.inputType));
          ed.addEventListener('input', e => log.push('in:' + e.inputType));
        </script>"#,
    );
    click(&mut client, 180., 20.);
    key(&mut client, "!", Some("!"), NONE);
    key(&mut client, "Enter", None, NONE);
    send(&mut client, InputEvent::Paste { text: "ok".into() });
    key(&mut client, "Backspace", None, NONE);
    check(
        &mut client,
        "ed.textContent === 'Hi!\\no' && log.includes('bi:insertText') && log.includes('in:insertText') && log.includes('in:insertFromPaste') && log.includes('in:deleteContentBackward')",
    );

    // Right-clicking contenteditable reports editable = true.
    for down in [true, false] {
        send(
            &mut client,
            if down {
                InputEvent::PointerDown {
                    x: 20.,
                    y: 20.,
                    button: 2,
                    clicks: 1,
                    modifiers: NONE,
                }
            } else {
                InputEvent::PointerUp {
                    x: 20.,
                    y: 20.,
                    button: 2,
                    clicks: 1,
                    modifiers: NONE,
                }
            },
        );
    }
    let menu = client
        .take_context_menu()
        .expect("context menu on contenteditable");
    assert!(menu.editable);
    client.close().unwrap();
}
