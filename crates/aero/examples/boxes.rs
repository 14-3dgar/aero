//! Prints laid-out boxes for comparing against another engine:
//! `boxes <file> <pattern> [width] [height]` lists every element whose `tag#id.class`
//! contains `pattern` with the border box from its first hit region (blocks), or the
//! union of its line fragments (inline boxes). Same resource loading as `aero render`;
//! `<file>` may also be an `http(s):` URL.
use aero::dom::NodeKind;
use aero::protocol::{self, RenderRequest};
use aero::render::DisplayItem;
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: boxes <file> <pattern> [width] [height]";
    let input = args.next().expect(usage);
    let pattern = args.next().expect(usage);
    let width: u32 = args.next().map_or(Ok(800), |w| w.parse())?;
    let height: u32 = args.next().map_or(Ok(600), |h| h.parse())?;
    let fetcher = aero::net::Fetcher::new();
    let (html, url, root) = if aero::net::is_network_url(&input) {
        let response = fetcher.fetch(&input)?;
        let html = aero::net::decode_html(&response.body, response.charset.as_deref());
        (html, Some(response.url), None)
    } else {
        let input = Path::new(&input).canonicalize()?;
        let root = input.parent().expect("file has a directory").to_path_buf();
        (
            std::fs::read(&input)?,
            aero::subresource::file_url(&input),
            Some(root),
        )
    };
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: html.clone(),
        width,
        height,
        scroll_y: 0.,
        url,
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    let frame = aero::client::render_with_resources(
        &mut request,
        &mut |url| match &root {
            Some(root) => aero::subresource::fetch_local(root, url),
            None => fetcher.fetch_resource(url),
        },
        &mut |r| {
            protocol::render_request(r.clone())
                .result
                .map_err(anyhow::Error::msg)
        },
    )?;
    // Parsing is deterministic, so node indices match the renderer's document.
    let doc = aero::parser::parse(&html)?;
    let mut regions: std::collections::HashMap<u64, Vec<aero::render::Rect>> = Default::default();
    for item in &frame.display_list.items {
        if let DisplayItem::HitRegion { rect, node } = item {
            regions.entry(index(*node)).or_default().push(*rect);
        }
    }
    let mut stack = vec![doc.root];
    while let Some(id) = stack.pop() {
        let node = doc.node(id);
        let mut child = node.last_child;
        while let Some(c) = child {
            stack.push(c);
            child = doc.node(c).previous_sibling;
        }
        let NodeKind::Element(e) = &node.kind else {
            continue;
        };
        let mut label = e.name.local.to_string();
        if let Some(v) = e.attr("id") {
            label.push('#');
            label.push_str(v);
        }
        for class in e.attr("class").unwrap_or("").split_ascii_whitespace() {
            label.push('.');
            label.push_str(class);
        }
        if !label.contains(&pattern) {
            continue;
        }
        match regions.get(&index(id)) {
            Some(rects) => {
                let r = rects[0];
                println!(
                    "{label} x{:.1} y{:.1} w{:.1} h{:.1} ({} regions)",
                    r.x,
                    r.y,
                    r.width,
                    r.height,
                    rects.len()
                );
            }
            None => println!("{label} (no box)"),
        }
    }
    Ok(())
}

/// A node's arena index (the same in both parses), read through its serialized form.
fn index(node: aero::dom::NodeId) -> u64 {
    serde_json::to_value(node).expect("NodeId serializes")["index"]
        .as_u64()
        .expect("NodeId has an index")
}
