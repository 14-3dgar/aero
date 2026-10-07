//! Renders a local HTML file in-process N times and prints per-phase timings
//! (for profiling without the renderer process): `render_bench <file> [runs] [width]`.
use aero::protocol::{self, RenderRequest};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let input = Path::new(
        &args
            .next()
            .expect("usage: render_bench <file> [runs] [width]"),
    )
    .canonicalize()?;
    let runs: usize = args.next().map_or(Ok(5), |r| r.parse())?;
    let width: u32 = args.next().map_or(Ok(800), |w| w.parse())?;
    let root = input.parent().expect("file has a directory").to_path_buf();
    let mut request = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: std::fs::read(&input)?,
        width,
        height: 600,
        scroll_y: 0.,
        url: aero::subresource::file_url(&input),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    for run in 0..runs {
        let frame = aero::client::render_with_resources(
            &mut request,
            &mut |url| aero::subresource::fetch_local(&root, url),
            &mut |r| {
                protocol::render_request(r.clone())
                    .result
                    .map_err(anyhow::Error::msg)
            },
        )?;
        let t = &frame.timings;
        println!(
            "run {run}: parse {}us style {}us layout {}us raster {}us",
            t.parse_us, t.style_us, t.layout_us, t.raster_us
        );
    }
    Ok(())
}
