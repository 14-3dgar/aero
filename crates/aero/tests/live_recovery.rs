#![cfg(feature = "script")]
//! The live driver recovers from renderer-side failures.
use aero::{
    live::{LiveEvent, LiveOptions, LivePage},
    resources::ThreadedResourcePool,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Opens `html` as navigation `epoch` and waits until a frame of it has
/// `color` at its top-left pixel, or until it fails.
fn wait_for(page: &LivePage, epoch: u64, color: [u8; 3]) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(frame) = page.take_frame()
            && frame.epoch == epoch
            && frame.pixels[..3] == color
        {
            return Ok(());
        }
        for event in page.take_events() {
            if let LiveEvent::Failed {
                epoch: failed,
                error,
            } = event
                && failed == epoch
            {
                return Err(error);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err("timed out".into())
}

fn open(page: &LivePage, epoch: u64, html: &str) {
    let html = html.as_bytes().to_vec();
    page.open(
        epoch,
        Box::new(move || Ok((html, Some(format!("file:///fixture/{epoch}.html"))))),
        Arc::new(|_| None),
        (200, 100),
    );
}

/// One test per process: it sets the renderer's test-hook variable.
#[test]
fn a_panic_in_a_native_ends_the_page_and_the_next_page_works() {
    // SAFETY: the only test of this binary; no other thread reads the
    // environment yet.
    unsafe { std::env::set_var("AERO_TEST_HOOKS", "1") };
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    open(
        &page,
        1,
        "<!doctype html><body style='margin:0;background:rgb(0,0,200)'><script>
         setTimeout(() => {
           document.body.style.background = 'rgb(200,0,0)';
           globalThis[Symbol.for('aero.agent')].panic();
           document.body.style.background = 'rgb(0,200,0)';
         }, 100);
         </script>",
    );
    wait_for(&page, 1, [0, 0, 200]).unwrap();
    // The page fails instead of painting the state after the panic.
    wait_for(&page, 1, [0, 200, 0]).unwrap_err();
    open(
        &page,
        2,
        "<!doctype html><body style='margin:0;background:rgb(0,200,0)'>",
    );
    wait_for(&page, 2, [0, 200, 0]).unwrap();
}
