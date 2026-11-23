//! Benchmark runner: loads a local page with the benchmark script limits, runs
//! its event loop in real time and prints a JSON summary on stdout. Console
//! output and script errors stream to stderr while the page runs.
use aero::script::{ScriptEngine, ScriptLimits, ScriptView, SessionAction, take_query_result};
use anyhow::{Context, Result};
use clap::Parser;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    about = "Run a local page (e.g. Speedometer) in the script engine and report its state",
    after_help = "The page runs on the real-time event loop. Without --until the run ends when \
                  nothing is scheduled (no timer, animation frame, posted task or idle \
                  callback) or at --max-seconds. Exit status 2 means --until never held."
)]
struct Args {
    /// HTML file path, `file:` URL, or a URL relative to --root (query allowed).
    page: Option<String>,
    /// Same as PAGE, e.g. "index.html?suites=TodoMVC-JavaScript-ES5".
    #[arg(long, conflicts_with = "page")]
    url: Option<String>,
    /// Directory the local loader may read; defaults to the page's directory.
    #[arg(long)]
    root: Option<PathBuf>,
    /// Stop once this expression is truthy (checked every --poll-ms).
    #[arg(long)]
    until: Option<String>,
    /// Expression whose JSON value is reported as `dump` at the end.
    #[arg(long)]
    dump: Option<String>,
    #[arg(long, default_value_t = 10.)]
    max_seconds: f64,
    #[arg(long, default_value_t = 100)]
    poll_ms: u64,
    /// Active VM budget per load or turn (benchmark profile allows up to 60 s).
    #[arg(long, default_value_t = 60)]
    budget_seconds: u64,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 800)]
    height: u32,
}

/// Resolves the page argument to (loader root, document URL).
fn locate(page: &str, root: Option<&Path>) -> Result<(PathBuf, String)> {
    let root = root
        .map(|root| {
            root.canonicalize()
                .with_context(|| format!("root {}", root.display()))
        })
        .transpose()?;
    if let Ok(url) = url::Url::parse(page) {
        anyhow::ensure!(url.scheme() == "file", "only file: URLs are loaded locally");
        let path = url
            .to_file_path()
            .map_err(|_| anyhow::anyhow!("invalid file URL"))?;
        let root = match root {
            Some(root) => root,
            None => path
                .canonicalize()?
                .parent()
                .context("page directory")?
                .to_owned(),
        };
        return Ok((root, url.into()));
    }
    let split = page.find(['?', '#']).unwrap_or(page.len());
    let (path, suffix) = page.split_at(split);
    if Path::new(path).is_file() {
        let path = Path::new(path).canonicalize()?;
        let root = match root {
            Some(root) => root,
            None => path.parent().context("page directory")?.to_owned(),
        };
        let url = aero::subresource::file_url(&path).context("page URL")?;
        return Ok((root, format!("{url}{suffix}")));
    }
    let root = root.with_context(|| format!("{page} is not a file; pass --root"))?;
    let base = url::Url::from_directory_path(&root)
        .map_err(|_| anyhow::anyhow!("invalid root directory"))?;
    Ok((root, base.join(page)?.into()))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Running,
    Until,
    Dump,
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();
    let page = args
        .page
        .as_deref()
        .or(args.url.as_deref())
        .context("pass a page path or --url")?;
    anyhow::ensure!(
        args.max_seconds.is_finite() && args.max_seconds > 0.,
        "--max-seconds must be positive"
    );
    let (root, url) = locate(page, args.root.as_deref())?;
    let html = aero::subresource::fetch_local(&root, &url)
        .with_context(|| format!("cannot read {url} under {}", root.display()))?;
    let engine = ScriptEngine::with_limits(ScriptLimits::benchmark())?;
    let resource_root = root.clone();
    let mut resources = aero::script::resources::ThreadedResources::new(move |url| {
        aero::subresource::fetch_local(&resource_root, url)
    });
    let view = ScriptView {
        width: args.width,
        height: args.height,
        url: Some(url.clone()),
        ..Default::default()
    };
    let max = Duration::from_secs_f64(args.max_seconds);
    let poll = Duration::from_millis(args.poll_ms.max(1));
    let start = Instant::now();
    let mut loaded = None;
    let mut errors = Vec::new();
    let mut phase = Phase::Running;
    let mut last_poll = start;
    let mut reached = args.until.as_ref().map(|_| false);
    let mut dump = None;
    let mut finishing = false;
    let result = engine.with_html_session_loader(
        &html,
        Duration::from_secs(args.budget_seconds),
        view,
        &mut resources,
        &mut |_, new_errors| {
            let elapsed = start.elapsed();
            loaded.get_or_insert(elapsed);
            for error in new_errors {
                eprintln!("[error] {error}");
                errors.push(error.clone());
            }
            if let Some(result) = take_query_result() {
                match phase {
                    Phase::Until => match result {
                        Ok(value) if truthy(&value) => {
                            reached = Some(true);
                            finishing = true;
                        }
                        Ok(_) => {}
                        Err(error) => eprintln!("[until] {error}"),
                    },
                    Phase::Dump => {
                        dump = Some(result);
                        return Ok(None);
                    }
                    Phase::Running => {}
                }
                phase = Phase::Running;
            }
            let idle = args.until.is_none() && aero::script::next_task_delay().is_none();
            if finishing || elapsed >= max || idle {
                return Ok(args.dump.clone().map(|dump| {
                    phase = Phase::Dump;
                    SessionAction::Query(dump)
                }));
            }
            if let Some(until) = &args.until
                && last_poll.elapsed() >= poll
            {
                last_poll = Instant::now();
                phase = Phase::Until;
                return Ok(Some(SessionAction::Query(until.clone())));
            }
            // Sleep until the next task is runnable (timers, frames and
            // idle callbacks report their deadlines), the next --until poll
            // or the end of the run. An Advance with timestamp 0 runs on the
            // document's real clock until it is idle or after a frame.
            let mut wait = aero::script::next_task_delay()
                .unwrap_or(Duration::MAX)
                .min(max.saturating_sub(elapsed));
            if args.until.is_some() {
                wait = wait.min(poll.saturating_sub(last_poll.elapsed()));
            }
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            Ok(Some(SessionAction::Advance(0.)))
        },
    );
    let result = result.with_context(|| format!("session for {url} failed"))?;
    let (dump, dump_error) = match dump {
        Some(Ok(value)) => (value, None),
        Some(Err(error)) => (Value::Null, Some(error)),
        None => (Value::Null, None),
    };
    let summary = json!({
        "url": url,
        "loadedMs": loaded.map(|loaded| loaded.as_secs_f64() * 1000.),
        "elapsedMs": start.elapsed().as_secs_f64() * 1000.,
        "untilReached": reached,
        "errors": errors,
        "consoleMessages": result.console.len(),
        "nodes": result.document.len(),
        "dump": dump,
        "dumpError": dump_error,
    });
    println!("{}", serde_json::to_string_pretty(&summary)?);
    // Return the status instead of `process::exit`, so the session and the
    // SpiderMonkey runtime are dropped before exit-time teardown.
    Ok(if reached == Some(false) {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}
