#![cfg(feature = "script")]
//! The live driver keeps working when it replaces its renderer.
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

/// A renderer started ahead of the page (aero::live::prespawn) serves it:
/// its frames reach the page that took it.
#[test]
fn a_prespawned_renderer_paints_the_first_page() {
    aero::live::prespawn(env!("CARGO_BIN_EXE_aero").into(), false);
    // Let it start and warm up before the page exists.
    std::thread::sleep(Duration::from_millis(1500));
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    open(
        &page,
        1,
        "<!doctype html><body style='margin:0;background:rgb(0,90,0)'>",
    );
    wait_for(&page, 1, [0, 90, 0]).unwrap();
}

/// Navigating past the point where the renderer is replaced by a fresh one
/// (every 20 documents) keeps painting each page.
#[test]
fn pages_keep_painting_across_renderer_recycling() {
    let page = LivePage::spawn(
        env!("CARGO_BIN_EXE_aero").into(),
        LiveOptions::default(),
        ThreadedResourcePool::new(),
        Arc::new(|| {}),
    );
    for epoch in 1..=45u64 {
        let shade = (epoch * 5) as u8;
        open(
            &page,
            epoch,
            &format!(
                "<!doctype html><body style='margin:0;background:rgb({shade},0,0)'>\
                 <script>document.body.dataset.n = '{epoch}';</script>"
            ),
        );
        wait_for(&page, epoch, [shade, 0, 0])
            .unwrap_or_else(|error| panic!("page {epoch}: {error}"));
    }
}
