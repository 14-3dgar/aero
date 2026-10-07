use aero::{
    client::RendererClient,
    protocol::{self, RenderRequest},
};
use std::path::Path;

fn request(id: u64) -> RenderRequest {
    RenderRequest {
        version: protocol::VERSION,
        request_id: id,
        html: b"<!doctype html><h1>Process test</h1><p>hello".to_vec(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: None,
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    }
}

#[test]
fn persistent_renderer_and_crash_recovery() {
    let executable = Path::new(env!("CARGO_BIN_EXE_aero"));
    let mut client = RendererClient::spawn(executable).unwrap();
    let pid = client.process_id();
    let first = client.render(&request(1)).unwrap();
    let second = client.render(&request(2)).unwrap();
    assert_eq!(client.process_id(), pid);
    assert_eq!(first.png, second.png);
    assert_eq!(image::load_from_memory(&first.png).unwrap().width(), 320);
    client.terminate().unwrap();
    assert!(client.render(&request(3)).is_err());
    drop(client);
    let mut restarted = RendererClient::spawn(executable).unwrap();
    assert!(restarted.render(&request(4)).is_ok());
}

#[test]
fn rejected_request_does_not_desynchronize_stream() {
    let mut client = RendererClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let mut bad = request(1);
    bad.width = 0;
    assert!(client.render(&bad).is_err());
    assert!(client.render(&request(2)).is_ok());
}

#[test]
fn linked_and_imported_stylesheets_load_through_the_browser_policy() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/html/external-styles.html")
        .canonicalize()
        .unwrap();
    let root = fixture.parent().unwrap().to_path_buf();
    let mut request = request(1);
    request.diagnostics = true;
    request.html = std::fs::read(&fixture).unwrap();
    request.url = aero::subresource::file_url(&fixture);
    let mut client = RendererClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let mut fetched = Vec::new();
    let frame = client
        .render_with_resources(&mut request, &mut |url| {
            fetched.push(url.to_owned());
            aero::subresource::fetch_local(&root, url)
        })
        .unwrap();
    // site.css, then theme.css discovered through @import; print and alternate sheets are never requested.
    assert_eq!(fetched.len(), 3, "{fetched:?}");
    assert!(fetched[0].ends_with("css/site.css"));
    assert!(fetched.iter().any(|u| u.ends_with("outside.css")));
    assert!(fetched.last().unwrap().ends_with("css/theme.css"));
    assert!(
        frame.styles.contains("color: rgb(200, 85, 61)"),
        "{}",
        frame.styles
    );
    assert!(!frame.styles.contains("background-color: rgb(255, 0, 0)"));
    assert!(frame.missing_resources.is_empty());
}

#[test]
fn images_load_decode_and_size_as_replaced_elements() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/html/images.html")
        .canonicalize()
        .unwrap();
    let root = fixture.parent().unwrap().to_path_buf();
    let mut request = request(1);
    request.width = 640;
    request.height = 480;
    request.html = std::fs::read(&fixture).unwrap();
    request.url = aero::subresource::file_url(&fixture);
    let mut client = RendererClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let frame = client
        .render_with_resources(&mut request, &mut |url| {
            aero::subresource::fetch_local(&root, url)
        })
        .unwrap();
    let sizes: Vec<(f32, f32)> = frame
        .display_list
        .items
        .iter()
        .filter_map(|i| match i {
            aero::render::DisplayItem::Image { rect, .. } => Some((rect.width, rect.height)),
            _ => None,
        })
        .collect();
    // natural PNG, JPEG width=80 (square), WebP height 32, inline 16px, block 50% of 608px.
    assert_eq!(
        sizes,
        [
            (160., 100.),
            (80., 80.),
            (32., 32.),
            (16., 16.),
            (304., 190.)
        ]
    );
    // The missing image was requested once and then rendered with its alt text.
    assert!(
        request
            .resources
            .iter()
            .any(|r| r.url.ends_with("missing.png") && r.bytes.is_none())
    );
    assert!(frame.display_list.items.iter().any(
        |i| matches!(i, aero::render::DisplayItem::Text { text, .. } if text.contains("[missing"))
    ));
}

#[test]
fn css_background_images_resolve_against_their_stylesheet() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/html/backgrounds.html")
        .canonicalize()
        .unwrap();
    let root = fixture.parent().unwrap().to_path_buf();
    let mut request = request(1);
    request.width = 480;
    request.height = 380;
    request.html = std::fs::read(&fixture).unwrap();
    request.url = aero::subresource::file_url(&fixture);
    let mut client = RendererClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let frame = client
        .render_with_resources(&mut request, &mut |url| {
            aero::subresource::fetch_local(&root, url)
        })
        .unwrap();
    let tiles: Vec<(f32, f32)> = frame
        .display_list
        .items
        .iter()
        .filter_map(|i| match i {
            aero::render::DisplayItem::BackgroundImage { tile, .. } => Some(*tile),
            _ => None,
        })
        .collect();
    // cover (448x120 area from 160x100), 20px tiles, 16x16 icon, 48x30 strip, contain 38x38.
    assert_eq!(tiles.len(), 5, "{tiles:?}");
    assert_eq!(tiles[1], (20., 20.));
    assert_eq!(tiles[2], (16., 16.));
    assert_eq!(tiles[3], (30., 30.));
    // `../img/...` inside css/ resolved relative to the stylesheet, not the document.
    assert!(
        request
            .resources
            .iter()
            .all(|r| !r.url.contains("/css/img/") && !r.url.contains("html/../"))
    );
}
