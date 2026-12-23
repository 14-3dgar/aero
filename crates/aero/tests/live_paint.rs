#![cfg(feature = "script")]
//! Live pages: off-thread paints, trusted input and the live driver.
use aero::{
    live::{LiveOptions, LivePage},
    resources::ThreadedResourcePool,
    script::{
        ScriptView, ScriptViewport,
        client::{PaintedFrame, ScriptClient},
        process::{InputEvent, Modifiers},
        resources::ThreadedResources,
    },
};
use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const PAGE: &[u8] = br#"<!doctype html><style>body{margin:0;background:#fff}
#box{position:absolute;left:10px;top:10px;width:80px;height:50px;background:rgb(0,200,0)}</style>
<body><div id=box></div><script>
document.getElementById('box').addEventListener('click', e => e.target.style.background = 'rgb(200,0,0)');
setTimeout(() => {}, 40);
</script>"#;

fn pixel(frame: &PaintedFrame, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * frame.width + x) * 4) as usize;
    [frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]]
}

fn viewport() -> ScriptViewport {
    ScriptViewport {
        width: 200,
        height: 100,
        scroll_y: 0.,
    }
}

fn open(client: &mut ScriptClient) {
    let errors = client
        .open_progressive_with_loader(
            PAGE.to_vec(),
            2000,
            ScriptView {
                width: 200,
                height: 100,
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            Box::new(ThreadedResources::new(|_| None)),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    while client.is_loading() {
        client.advance_with_viewport(0., Some(viewport())).unwrap();
    }
}

#[test]
fn async_paints_arrive_on_the_sink_and_pointer_input_hits_the_painted_layout() {
    let (sender, frames) = mpsc::channel();
    let mut client = ScriptClient::spawn_live(
        Path::new(env!("CARGO_BIN_EXE_aero")),
        &[],
        Box::new(move |frame| {
            let _ = sender.send(frame);
        }),
    )
    .unwrap();
    open(&mut client);
    let errors = client.advance_with_viewport(0., Some(viewport())).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    // The pending 40 ms timer is reported as a delay on the renderer's clock.
    let delay = client.next_delay_ms().expect("a scheduled timer");
    assert!((0. ..=40.).contains(&delay), "{delay}");

    let queued = client.paint_async(viewport(), 7, 1.).unwrap();
    assert!(queued.missing.is_empty());
    let frame = frames.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((frame.frame_id, frame.width, frame.height), (7, 200, 100));
    assert_eq!(frame.revision, queued.revision);
    assert_eq!(pixel(&frame, 40, 30), [0, 200, 0]);
    assert_eq!(pixel(&frame, 150, 80), [255, 255, 255]);

    for event in [
        InputEvent::PointerDown {
            x: 40.,
            y: 30.,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
        InputEvent::PointerUp {
            x: 40.,
            y: 30.,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    ] {
        let outcome = client.input(event).unwrap();
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    }
    assert!(client.take_navigation().is_none());
    client.paint_async(viewport(), 8, 1.).unwrap();
    let frame = frames.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(frame.frame_id, 8);
    assert_eq!(pixel(&frame, 40, 30), [200, 0, 0]);

    // A synchronous paint carries its pixels in the reply.
    let frame = client.paint(viewport()).unwrap();
    assert_eq!(frame.frame_id, 0);
    assert_eq!(frame.pixels.len(), 200 * 100 * 4);
    assert_eq!(pixel(&frame, 40, 30), [200, 0, 0]);
    assert!(
        frames.try_recv().is_err(),
        "synchronous paints do not reach the sink"
    );
    client.close().unwrap();
}

#[test]
fn live_page_runs_timers_on_its_own_and_presents_their_frames() {
    let html = br#"<!doctype html><style>body{margin:0} #box{width:100px;height:50px;background:rgb(0,0,200)}</style>
<div id=box></div><script>
let n = 0;
function tick() { if (++n < 5) setTimeout(tick, 10); else requestAnimationFrame(() => document.getElementById('box').style.background = 'rgb(0,200,0)'); }
setTimeout(tick, 10);
</script>"#
        .to_vec();
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    page.open(
        3,
        Box::new(move || Ok((html, Some("file:///fixture/live.html".into())))),
        Arc::new(|_| None),
        (200, 100),
    );
    // No host advances anything: the driver runs the timers and paints.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut green = false;
    while Instant::now() < deadline && !green {
        if let Some(frame) = page.take_frame() {
            assert_eq!(frame.epoch, 3);
            assert_eq!(
                frame.pixels.len(),
                (frame.width * frame.height * 4) as usize
            );
            let i = ((20 * frame.width + 20) * 4) as usize;
            green = frame.pixels[i..i + 3] == [0, 200, 0];
        }
        for event in page.take_events() {
            if let aero::live::LiveEvent::Failed { error, .. } = event {
                panic!("live page failed: {error}");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(green, "the timer-driven change was painted");
    drop(page);
}

#[test]
fn leaving_an_unresponsive_page_ends_its_renderer() {
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    let looping = b"<!doctype html><script>for (;;) {}</script>".to_vec();
    page.open(
        1,
        Box::new(move || Ok((looping, Some("file:///fixture/loop.html".into())))),
        Arc::new(|_| None),
        (200, 100),
    );
    std::thread::sleep(Duration::from_millis(1500));
    // The next document does not wait for the loop's 10 s budget.
    let start = Instant::now();
    let green = b"<!doctype html><body style='margin:0;background:rgb(0,200,0)'>".to_vec();
    page.open(
        2,
        Box::new(move || Ok((green, Some("file:///fixture/next.html".into())))),
        Arc::new(|_| None),
        (200, 100),
    );
    let mut painted = false;
    while start.elapsed() < Duration::from_secs(5) && !painted {
        if let Some(frame) = page.take_frame() {
            painted = frame.epoch == 2 && frame.pixels[..3] == [0, 200, 0];
        }
        for event in page.take_events() {
            if let aero::live::LiveEvent::Failed { epoch: 2, error } = event {
                panic!("the next page failed: {error}");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(painted, "the next page painted in {:?}", start.elapsed());
    // Closing the window does not wait for a looping page either.
    let looping = b"<!doctype html><script>for (;;) {}</script>".to_vec();
    page.open(
        3,
        Box::new(move || Ok((looping, Some("file:///fixture/loop.html".into())))),
        Arc::new(|_| None),
        (200, 100),
    );
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    drop(page);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn pages_stay_blank_until_their_head_stylesheets_load() {
    // A parser stylesheet still loading blocks rendering: no flash of the
    // unstyled page (as in browsers).
    let (release, released) = mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let page = br#"<!doctype html><link rel=stylesheet href="slow.css"><body style="margin:0">
        <div style="width:50px;height:50px;background:rgb(200,0,0)"></div>"#;
    let errors = client
        .open_progressive_with_loader(
            page.to_vec(),
            2000,
            ScriptView {
                width: 200,
                height: 100,
                url: Some("file:///fixture/index.html".into()),
                ..Default::default()
            },
            Box::new(ThreadedResources::new(move |url| {
                url.ends_with("slow.css").then(|| {
                    let _ = released
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10));
                    b"body { background: rgb(0, 0, 255) }".to_vec()
                })
            })),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    client.advance_with_viewport(0., Some(viewport())).unwrap();
    let frame = client.paint(viewport()).unwrap();
    assert_eq!(pixel(&frame, 10, 10), [255, 255, 255]);
    release.send(()).unwrap();
    while client.is_loading() {
        client.advance_with_viewport(0., Some(viewport())).unwrap();
    }
    let frame = client.paint(viewport()).unwrap();
    assert_eq!(pixel(&frame, 10, 10), [200, 0, 0]);
    assert_eq!(pixel(&frame, 100, 80), [0, 0, 255]);
}

#[test]
fn live_page_paints_canvas_animation_without_dom_mutations() {
    let html =
        br#"<!doctype html><style>body{margin:0;background:#fff}canvas{display:block}</style>
<canvas id=c width=100 height=100></canvas><script>
const ctx = document.getElementById('c').getContext('2d');
let step = 0;
function tick() {
  step++;
  ctx.fillStyle = step < 3 ? 'rgb(200,0,0)' : 'rgb(0,200,0)';
  ctx.fillRect(0, 0, 100, 100);
  if (step < 5) requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>"#
            .to_vec();
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    page.open(
        4,
        Box::new(move || Ok((html, Some("file:///fixture/canvas_raf.html".into())))),
        Arc::new(|_| None),
        (200, 120),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_red = false;
    let mut saw_green = false;
    while Instant::now() < deadline && !saw_green {
        if let Some(frame) = page.take_frame() {
            assert_eq!(frame.epoch, 4);
            let i = ((50 * frame.width + 50) * 4) as usize;
            let rgb = &frame.pixels[i..i + 3];
            if rgb == [200, 0, 0] {
                saw_red = true;
            } else if rgb == [0, 200, 0] {
                saw_green = true;
            }
        }
        for event in page.take_events() {
            if let aero::live::LiveEvent::Failed { error, .. } = event {
                panic!("live page failed: {error}");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_red, "initial canvas frame was painted");
    assert!(
        saw_green,
        "subsequent rAF canvas drawing painted without DOM mutations"
    );
    drop(page);
}

#[test]
fn hidden_tabs_throttle_raf_and_update_visibility_state() {
    let html = br#"<!doctype html><title>start</title><script>
let frames = 0;
let changes = [];
document.addEventListener('visibilitychange', () => {
  changes.push(document.visibilityState + ':' + document.hidden);
  document.title = changes.join(',') + '|f=' + frames;
});
function tick() {
  frames++;
  document.title = changes.join(',') + '|f=' + frames;
  requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>"#
        .to_vec();
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    page.open(
        5,
        Box::new(move || Ok((html, Some("file:///fixture/visibility.html".into())))),
        Arc::new(|_| None),
        (200, 120),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && page.take_frame().is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    // Hide the tab: frames must stop arriving while hidden and visibilityState becomes hidden.
    page.set_visible(false);
    std::thread::sleep(Duration::from_millis(80));
    let _ = page.take_frame(); // drain any pre-hide in-flight frame
    std::thread::sleep(Duration::from_millis(120));
    assert!(
        page.take_frame().is_none(),
        "hidden tab must not emit painted frames"
    );
    // Show the tab again: visibilitychange fires visible and rAF + painting resume.
    page.set_visible(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_visible = false;
    let mut saw_frame = false;
    while Instant::now() < deadline && !(saw_visible && saw_frame) {
        if page.take_frame().is_some() {
            saw_frame = true;
        }
        let title = page.title();
        if title.starts_with("hidden:true,visible:false|f=") {
            saw_visible = true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_frame, "resumed visible tab paints a frame");
    assert!(
        saw_visible,
        "visibilitychange fired hidden->visible (title={:?})",
        page.title()
    );
    drop(page);
}
