//! Experimental inline-script parser and explicit script-on-document harness.
use anyhow::{Context, Result};
use clap::Parser;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Parser)]
#[command(about = "Execute inline scripts while parsing local HTML, or an explicit --eval script")]
struct Args {
    input: PathBuf,
    #[arg(long)]
    eval: Option<PathBuf>,
    #[arg(short, long, default_value = "artifacts/script.png")]
    output: PathBuf,
    #[arg(long, default_value_t = 800)]
    width: u32,
    #[arg(long, default_value_t = 600)]
    height: u32,
    #[arg(long, default_value_t = 2000)]
    budget_ms: u64,
}
fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(aero::parser::MAX_HTML_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= aero::parser::MAX_HTML_BYTES,
        "input exceeds size limit"
    );
    Ok(bytes)
}
fn main() -> Result<()> {
    let args = Args::parse();
    let bytes = read(&args.input)?;
    let input = args.input.canonicalize()?;
    let root = input.parent().context("input directory")?;
    let url = aero::subresource::file_url(&input);
    let engine = aero::script::ScriptEngine::new()?;
    let budget = Duration::from_millis(args.budget_ms);
    let view = aero::script::ScriptView {
        width: args.width,
        height: args.height,
        url: url.clone(),
        ..Default::default()
    };
    let result = if let Some(path) = args.eval {
        let source = String::from_utf8(read(&path)?).context("script must be UTF-8")?;
        engine.execute_in_view(aero::parser::parse(&bytes)?, &[source], budget, view)?
    } else {
        let resource_root = root.to_owned();
        let mut resources = aero::script::resources::ThreadedResources::new(move |url| {
            aero::subresource::fetch_local(&resource_root, url)
        });
        engine.execute_html_with_loader(&bytes, budget, view, &mut resources)?
    };
    anyhow::ensure!(
        result.errors.is_empty(),
        "script failed: {}",
        result.errors.join("; ")
    );
    let mut request = aero::protocol::RenderRequest {
        version: aero::protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: args.width,
        height: args.height,
        scroll_y: 0.,
        url,
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: false,
    };
    let frame = aero::client::render_with_resources(
        &mut request,
        &mut |url| aero::subresource::fetch_local(root, url),
        &mut |request| aero::protocol::render_document_frame(&result.document, request),
    )?;
    if let Some(parent) = args.output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(&args.output, &frame.png)?;
    fs::write(
        args.output.with_extension("dom.txt"),
        result.document.dump(),
    )?;
    println!(
        "AERO_SCRIPT_PASS: {} nodes, {} ms script execution; {}",
        result.document.len(),
        result.elapsed.as_millis(),
        args.output.display()
    );
    Ok(())
}
