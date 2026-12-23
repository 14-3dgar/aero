#![cfg(feature = "script")]
//! Headless interactive UX benchmark (scroll, resize, hover) via `LivePage`.
//! Run with:
//! `AERO_BENCH_URL=https://www.youtube.com/ bash scripts/cargo.sh test --profile fast --features "desktop script" --test ux_bench -- --ignored --nocapture`
use aero::{
    live::{DocumentInput, LiveEvent, LiveOptions, LivePage},
    navigation::LoadedDocument,
    net::Fetcher,
    resources::ThreadedResourcePool,
    script::process::{InputEvent, Modifiers},
};
use std::{
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

fn median_ms(xs: &mut [u64]) -> f64 {
    if xs.is_empty() {
        return 0.;
    }
    xs.sort_unstable();
    xs[xs.len() / 2] as f64 / 1000.
}

fn p95_ms(xs: &mut [u64]) -> f64 {
    if xs.is_empty() {
        return 0.;
    }
    xs.sort_unstable();
    xs[(xs.len() * 95) / 100] as f64 / 1000.
}

#[test]
#[ignore = "network headless UX benchmark; set AERO_BENCH_URL"]
fn headless_ux_bench() {
    let urls: Vec<String> = match std::env::var("AERO_BENCH_URL") {
        Ok(u) if !u.is_empty() => u.split(',').map(str::to_owned).collect(),
        _ => vec![
            "https://www.youtube.com/".into(),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
            "https://www.bbc.com/news".into(),
            "https://github.com/rust-lang/rust".into(),
            "https://developer.mozilla.org/en-US/docs/Web/CSS".into(),
        ],
    };

    let exe = PathBuf::from(env!("CARGO_BIN_EXE_aero"));
    let pool = ThreadedResourcePool::new();
    let fetcher = Arc::new(Fetcher::new());

    for url in urls {
        let wake_pair = Arc::new((Mutex::new(0u64), Condvar::new()));
        let wake_tx = Arc::clone(&wake_pair);
        let page = LivePage::spawn(
            exe.clone(),
            LiveOptions {
                benchmark: false,
                bgra: true,
            },
            pool.clone(),
            Arc::new(move || {
                let (lock, cvar) = &*wake_tx;
                let mut g = lock.lock().unwrap();
                *g += 1;
                cvar.notify_all();
            }),
        );

        let wait_frame = |timeout: Duration| {
            let deadline = Instant::now() + timeout;
            let (lock, cvar) = &*wake_pair;
            loop {
                if let Some(frame) = page.take_frame() {
                    return Some(frame);
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return None;
                }
                let g = lock.lock().unwrap();
                let _ = cvar.wait_timeout(g, rem.min(Duration::from_millis(20)));
            }
        };

        let t0 = Instant::now();
        let fetcher_doc = Arc::clone(&fetcher);
        let url_doc = url.clone();
        let fetcher_sub = Arc::clone(&fetcher);
        let url_sub = url.clone();
        page.open_streaming(
            1,
            Box::new(move || {
                let response = fetcher_doc.navigate(&url_doc, None)?;
                let loaded =
                    LoadedDocument::from_response_with_fetcher(response, Some(fetcher_doc))?;
                if let Some(rx) = loaded.stream.as_ref().and_then(|s| s.take_receiver()) {
                    Ok(DocumentInput::Stream {
                        url: Some(loaded.url.clone()),
                        rx,
                    })
                } else {
                    Ok(DocumentInput::Complete {
                        html: loaded.full_html()?,
                        url: Some(loaded.url),
                    })
                }
            }),
            Arc::new(move |u| fetcher_sub.fetch_resource_from(u, Some(&url_sub))),
            (1200, 800),
        );

        // Wait up to 4s for initial load to settle.
        let mut first_paint_ms = None;
        let mut load_frames = 0u32;
        let settle_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < settle_deadline {
            if let Some(frame) = wait_frame(Duration::from_millis(100)) {
                load_frames += 1;
                if first_paint_ms.is_none() && frame.display_items > 0 {
                    first_paint_ms = Some(t0.elapsed().as_millis());
                }
            }
            for ev in page.take_events() {
                if let LiveEvent::Failed { error, .. } = ev {
                    eprintln!("=== {url} FAILED: {error} ===");
                }
            }
            if !page.is_loading()
                && first_paint_ms.is_some()
                && t0.elapsed() > Duration::from_secs(2)
            {
                break;
            }
        }

        // Phase 1: Scroll (25 wheel steps).
        let (mut s_lay, mut s_ras) = (Vec::new(), Vec::new());
        for _ in 0..25 {
            page.input(
                1,
                InputEvent::Wheel {
                    x: 600.,
                    y: 400.,
                    dx: 0.,
                    dy: 120.,
                    modifiers: Modifiers::default(),
                },
            );
            if let Some(f) = wait_frame(Duration::from_millis(150)) {
                s_lay.push(f.layout_us);
                s_ras.push(f.raster_us);
            }
        }

        // Phase 2: Resize (15 steps).
        let (mut r_lay, mut r_ras) = (Vec::new(), Vec::new());
        for i in 0..15 {
            page.resize(900 + i * 25, 650 + i * 12);
            if let Some(f) = wait_frame(Duration::from_millis(250)) {
                r_lay.push(f.layout_us);
                r_ras.push(f.raster_us);
            }
        }

        // Phase 3: Hover sweep (25 pointer moves).
        let (mut h_lay, mut h_ras) = (Vec::new(), Vec::new());
        for i in 0..25 {
            page.input(
                1,
                InputEvent::PointerMove {
                    x: 200. + (i as f32) * 32.,
                    y: 220. + ((i % 5) as f32) * 55.,
                    modifiers: Modifiers::default(),
                },
            );
            if let Some(f) = wait_frame(Duration::from_millis(120)) {
                h_lay.push(f.layout_us);
                h_ras.push(f.raster_us);
            }
        }

        let mut failures = Vec::new();
        for ev in page.take_events() {
            if let LiveEvent::Failed { error, .. } = ev {
                failures.push(error);
            }
        }
        eprintln!(
            "\n=== {url} ===\n  first_paint={first_paint_ms:?}ms load_frames={load_frames} failures={failures:?}\n  \
             scroll (n={:2}): layout med={:5.2}ms p95={:5.2}ms | raster med={:5.2}ms p95={:5.2}ms\n  \
             resize (n={:2}): layout med={:5.2}ms p95={:5.2}ms | raster med={:5.2}ms p95={:5.2}ms\n  \
             hover  (n={:2}): layout med={:5.2}ms p95={:5.2}ms | raster med={:5.2}ms p95={:5.2}ms",
            s_lay.len(),
            median_ms(&mut s_lay),
            p95_ms(&mut s_lay),
            median_ms(&mut s_ras),
            p95_ms(&mut s_ras),
            r_lay.len(),
            median_ms(&mut r_lay),
            p95_ms(&mut r_lay),
            median_ms(&mut r_ras),
            p95_ms(&mut r_ras),
            h_lay.len(),
            median_ms(&mut h_lay),
            p95_ms(&mut h_lay),
            median_ms(&mut h_ras),
            p95_ms(&mut h_ras),
        );
    }
}

#[test]
#[ignore = "network headless YouTube three-dots menu click benchmark"]
fn youtube_menu_click_bench() {
    let url = std::env::var("AERO_YT_URL")
        .unwrap_or_else(|_| "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into());
    let click_x: f32 = std::env::var("AERO_CLICK_X")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1140.);
    let click_y: f32 = std::env::var("AERO_CLICK_Y")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(28.);

    let exe = PathBuf::from(env!("CARGO_BIN_EXE_aero"));
    let pool = ThreadedResourcePool::new();
    let fetcher = Arc::new(Fetcher::new());
    let wake_pair = Arc::new((Mutex::new(0u64), Condvar::new()));
    let wake_tx = Arc::clone(&wake_pair);
    let page = LivePage::spawn(
        exe,
        LiveOptions {
            benchmark: false,
            bgra: false,
        },
        pool,
        Arc::new(move || {
            let (lock, cvar) = &*wake_tx;
            let mut g = lock.lock().unwrap();
            *g += 1;
            cvar.notify_all();
        }),
    );

    let wait_frame = |timeout: Duration| {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*wake_pair;
        loop {
            if let Some(frame) = page.take_frame() {
                return Some(frame);
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let g = lock.lock().unwrap();
            let _ = cvar.wait_timeout(g, rem.min(Duration::from_millis(10)));
        }
    };

    let fetcher_doc = Arc::clone(&fetcher);
    let url_doc = url.clone();
    let fetcher_sub = Arc::clone(&fetcher);
    let url_sub = url.clone();
    page.open_streaming(
        1,
        Box::new(move || {
            let response = fetcher_doc.navigate(&url_doc, None)?;
            let loaded = LoadedDocument::from_response_with_fetcher(response, Some(fetcher_doc))?;
            if let Some(rx) = loaded.stream.as_ref().and_then(|s| s.take_receiver()) {
                Ok(DocumentInput::Stream {
                    url: Some(loaded.url.clone()),
                    rx,
                })
            } else {
                Ok(DocumentInput::Complete {
                    html: loaded.full_html()?,
                    url: Some(loaded.url),
                })
            }
        }),
        Arc::new(move |u| fetcher_sub.fetch_resource_from(u, Some(&url_sub))),
        (1280, 800),
    );

    // Let YouTube hydrate for 9 seconds so the masthead and consent dialog are ready.
    let settle_deadline = Instant::now() + Duration::from_secs(9);
    let mut last_frame = None;
    let mut load_frames = 0u32;
    while Instant::now() < settle_deadline {
        if let Some(f) = wait_frame(Duration::from_millis(100)) {
            load_frames += 1;
            last_frame = Some(f);
        }
        for ev in page.take_events() {
            if let LiveEvent::Failed { error, .. } = ev {
                eprintln!("FAILED: {error}");
            }
        }
    }
    eprintln!(
        "Settled after {load_frames} frames (items={:?})",
        last_frame.as_ref().map(|f| f.display_items)
    );
    let out_dir = PathBuf::from("../../artifacts/tmp");
    let _ = std::fs::create_dir_all(&out_dir);

    // Dismiss EU cookie consent dialog ("Reject all") if present.
    for &(cx, cy) in &[(660., 724.), (640., 765.)] {
        eprintln!("=== DISMISS CONSENT ({cx}, {cy}) ===");
        page.input(
            1,
            InputEvent::PointerDown {
                x: cx,
                y: cy,
                button: 0,
                clicks: 1,
                modifiers: Modifiers::default(),
            },
        );
        page.input(
            1,
            InputEvent::PointerUp {
                x: cx,
                y: cy,
                button: 0,
                clicks: 1,
                modifiers: Modifiers::default(),
            },
        );
        let pause = Instant::now() + Duration::from_millis(250);
        while Instant::now() < pause {
            if let Some(f) = wait_frame(Duration::from_millis(50)) {
                last_frame = Some(f);
            }
        }
    }
    let dismiss_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < dismiss_deadline {
        if let Some(f) = wait_frame(Duration::from_millis(100)) {
            last_frame = Some(f);
        }
    }
    if let Some(ref f) = last_frame {
        let _ = image::RgbaImage::from_raw(f.width, f.height, f.pixels.clone())
            .map(|img| img.save(out_dir.join("yt_before.png")));
    }

    // Hover the three-dots button first (like a real user moving the mouse there).
    eprintln!("=== HOVER ({click_x}, {click_y}) ===");
    let t_hover = Instant::now();
    page.input(
        1,
        InputEvent::PointerMove {
            x: click_x,
            y: click_y,
            modifiers: Modifiers::default(),
        },
    );
    if let Some(f) = wait_frame(Duration::from_millis(500)) {
        eprintln!(
            "  hover frame at {:.2}ms: layout={:.2}ms raster={:.2}ms items={}",
            t_hover.elapsed().as_secs_f64() * 1000.,
            f.layout_us as f64 / 1000.,
            f.raster_us as f64 / 1000.,
            f.display_items
        );
    }

    // Drain any in-flight frames for 200ms before clicking.
    let drain_end = Instant::now() + Duration::from_millis(200);
    while Instant::now() < drain_end {
        let _ = wait_frame(Duration::from_millis(20));
    }

    // Now click (PointerDown + PointerUp) and time every frame for 1.5s.
    eprintln!("=== CLICK ({click_x}, {click_y}) ===");
    let t_click = Instant::now();
    page.input(
        1,
        InputEvent::PointerDown {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    page.input(
        1,
        InputEvent::PointerUp {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    let click_deadline = Instant::now() + Duration::from_millis(1500);
    let mut after_frame = None;
    while Instant::now() < click_deadline {
        if let Some(f) = wait_frame(Duration::from_millis(50)) {
            let ms = t_click.elapsed().as_secs_f64() * 1000.;
            eprintln!(
                "  click frame at {ms:6.2}ms: layout={:6.2}ms raster={:6.2}ms items={}",
                f.layout_us as f64 / 1000.,
                f.raster_us as f64 / 1000.,
                f.display_items
            );
            after_frame = Some(f);
        }
    }
    if let Some(ref f) = after_frame {
        let _ = image::RgbaImage::from_raw(f.width, f.height, f.pixels.clone())
            .map(|img| img.save(out_dir.join("yt_after.png")));
    }

    // Click again to close, then click a second time to time warm menu open.
    eprintln!("=== SECOND CLICK (close) ===");
    page.input(
        1,
        InputEvent::PointerDown {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    page.input(
        1,
        InputEvent::PointerUp {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    let close_deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < close_deadline {
        let _ = wait_frame(Duration::from_millis(50));
    }

    eprintln!("=== THIRD CLICK (warm open) ===");
    let t_warm = Instant::now();
    page.input(
        1,
        InputEvent::PointerDown {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    page.input(
        1,
        InputEvent::PointerUp {
            x: click_x,
            y: click_y,
            button: 0,
            clicks: 1,
            modifiers: Modifiers::default(),
        },
    );
    let warm_deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < warm_deadline {
        if let Some(f) = wait_frame(Duration::from_millis(50)) {
            let ms = t_warm.elapsed().as_secs_f64() * 1000.;
            eprintln!(
                "  warm  frame at {ms:6.2}ms: layout={:6.2}ms raster={:6.2}ms items={}",
                f.layout_us as f64 / 1000.,
                f.raster_us as f64 / 1000.,
                f.display_items
            );
        }
    }
}
