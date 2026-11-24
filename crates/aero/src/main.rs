use aero::{
    parser,
    protocol::{self, RenderRequest},
};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::{
    fs,
    io::{BufRead, Read},
    path::{Path, PathBuf},
};

#[cfg(feature = "desktop")]
mod desktop;

#[derive(Parser)]
#[command(name = "aero", about = "Aero experimental web engine")]
struct Args {
    /// Without a command, desktop builds open the bundled start page.
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Open a local document or http(s) URL in the GPUI desktop shell.
    #[cfg(feature = "desktop")]
    Open {
        input: PathBuf,
        /// Run pages without JavaScript (scripts run by default in builds with
        /// the script feature).
        #[arg(long)]
        no_scripts: bool,
        /// Accepted for compatibility: scripts are on by default.
        #[arg(long, hide = true)]
        scripts: bool,
        /// Run scripts with the benchmark limits, e.g.
        /// `aero open --benchmark "speedometer/index.html?startAutomatically"`.
        #[arg(long)]
        benchmark: bool,
    },
    /// Render a local HTML document or http(s) URL through an isolated renderer process.
    Render {
        input: PathBuf,
        #[arg(short, long, default_value = "artifacts/page.png")]
        output: PathBuf,
        #[arg(long, default_value_t = 800)]
        width: u32,
        #[arg(long, default_value_t = 600)]
        height: u32,
        #[arg(long, default_value_t = 0.)]
        scroll: f32,
        /// Save DOM, display list and timing diagnostics beside the PNG.
        #[arg(long)]
        diagnostics: bool,
    },
    /// Print the HTML5 parse tree, including inert template contents.
    Inspect { input: PathBuf },
    #[command(hide = true)]
    Renderer,
    #[cfg(feature = "script")]
    #[command(hide = true)]
    ScriptRenderer,
}

fn read_html(path: &Path) -> Result<Vec<u8>> {
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(parser::MAX_HTML_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= parser::MAX_HTML_BYTES,
        "HTML exceeds input size limit"
    );
    Ok(bytes)
}

/// Where a rendered document and its subresources come from.
enum Source {
    /// A local file: subresources load from its directory only (no network).
    Local(std::path::PathBuf),
    /// An `http(s):` document: subresources load over the network.
    Network(aero::net::Fetcher),
}

/// Renders through an isolated renderer, serving subresources from `source`.
fn render_child(request: &mut RenderRequest, source: &Source) -> Result<protocol::Frame> {
    let mut client = aero::client::RendererClient::spawn(&std::env::current_exe()?)?;
    let page = request.url.clone();
    client.render_with_resources(request, &mut |url| match source {
        Source::Local(root) => aero::subresource::fetch_local(root, url),
        Source::Network(fetcher) if aero::net::is_network_url(url) => {
            fetcher.fetch_resource_from(url, page.as_deref())
        }
        Source::Network(_) => None,
    })
}

/// Loads a document from a local path or an `http(s):` URL: (UTF-8 HTML, URL, source).
fn load_document(input: &Path) -> Result<(Vec<u8>, Option<String>, Source)> {
    let text = input.to_string_lossy();
    if aero::net::is_network_url(&text) {
        let fetcher = aero::net::Fetcher::new();
        let response = fetcher.fetch(&text)?;
        anyhow::ensure!(
            response.body.len() <= parser::MAX_HTML_BYTES,
            "HTML exceeds input size limit"
        );
        if response.status >= 400 {
            eprintln!(
                "warning: {} returned HTTP {}",
                response.url, response.status
            );
        }
        let html = aero::net::decode_html(&response.body, response.charset.as_deref());
        return Ok((html, Some(response.url), Source::Network(fetcher)));
    }
    let input = input
        .canonicalize()
        .with_context(|| format!("open {}", input.display()))?;
    let root = input
        .parent()
        .context("document has no directory")?
        .to_path_buf();
    Ok((
        read_html(&input)?,
        aero::subresource::file_url(&input),
        Source::Local(root),
    ))
}

/// Start page opened by `aero` with no command (the repo fixture, resolved
/// at build time; missing when the binary is moved out of the checkout).
#[cfg(feature = "desktop")]
const START_PAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/html/flex-start-page.html"
);

fn main() -> Result<()> {
    let Some(command) = Args::parse().command else {
        #[cfg(feature = "desktop")]
        if Path::new(START_PAGE).is_file() {
            return desktop::open(START_PAGE.into(), cfg!(feature = "script"), false);
        }
        use clap::CommandFactory;
        Args::command().print_help()?;
        return Ok(());
    };
    match command {
        #[cfg(feature = "desktop")]
        Action::Open {
            input,
            no_scripts,
            scripts,
            benchmark,
        } => {
            let scripts = benchmark || scripts || (cfg!(feature = "script") && !no_scripts);
            desktop::open(input, scripts, benchmark)?
        }
        #[cfg(feature = "script")]
        Action::ScriptRenderer => {
            aero::script::process::serve_stdio()?;
        }
        Action::Renderer => {
            let mut input = std::io::stdin().lock();
            let mut output = std::io::stdout().lock();
            while !input.fill_buf()?.is_empty() {
                let request = protocol::read_message(&mut input)?;
                protocol::write_message(&mut output, &protocol::render_request(request))?;
            }
        }
        Action::Inspect { input } => print!("{}", parser::parse(&read_html(&input)?)?.dump()),
        Action::Render {
            input,
            output,
            width,
            height,
            scroll,
            diagnostics,
        } => {
            let (html, url, source) = load_document(&input)?;
            let mut request = RenderRequest {
                version: protocol::VERSION,
                request_id: 1,
                html,
                width,
                height,
                scroll_y: scroll,
                url,
                resources: Vec::new(),
                discovery_only: false,
                diagnostics,
            };
            let frame = render_child(&mut request, &source)?;
            if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, &frame.png)?;
            if diagnostics {
                fs::write(output.with_extension("dom.txt"), &frame.dom)?;
                fs::write(output.with_extension("styles.txt"), &frame.styles)?;
                let resources: String = request
                    .resources
                    .iter()
                    .map(|r| match &r.bytes {
                        Some(bytes) => format!("loaded {:>9} {}\n", bytes.len(), r.url),
                        None => format!("refused           {}\n", r.url),
                    })
                    .chain(
                        frame
                            .missing_resources
                            .iter()
                            .map(|u| format!("unfetched         {u}\n")),
                    )
                    .collect();
                fs::write(output.with_extension("resources.txt"), resources)?;
                fs::write(
                    output.with_extension("display.json"),
                    serde_json::to_vec_pretty(&frame.display_list)?,
                )?;
                fs::write(
                    output.with_extension("timings.json"),
                    serde_json::to_vec_pretty(&frame.timings)?,
                )?;
            }
            println!(
                "Rendered {} nodes / {} display items to {}",
                frame.timings.nodes,
                frame.timings.display_items,
                output.display()
            );
        }
    }
    Ok(())
}
