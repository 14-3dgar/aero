//! Browser-side ownership of a renderer process. One in-flight request per client.
use crate::protocol::{self, Frame, RenderRequest, RenderResponse};
use anyhow::{Context, Result};
use std::{
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub(crate) struct ProcessClient<Response> {
    child: Arc<Mutex<Child>>,
    input: Option<ChildStdin>,
    responses: Receiver<Result<Response>>,
    reader: Option<JoinHandle<()>>,
    failed: bool,
}

/// A renderer response read by `ProcessClient`'s reader thread. Some replies
/// carry raw bytes right after the message (pixels), outside the JSON body.
pub(crate) trait Message: serde::de::DeserializeOwned + Send + 'static {
    /// The number of raw bytes that follow this message on the wire.
    fn trailer(&self) -> usize {
        0
    }
    fn attach(&mut self, _bytes: Vec<u8>) {}
    /// Sent by the renderer on its own (not a reply to the current request);
    /// delivered to the client's sink.
    fn unsolicited(&self) -> bool {
        false
    }
}

/// Receives a renderer's unsolicited messages on the reader thread.
pub(crate) type Sink<Response> = Box<dyn FnMut(Response) + Send>;
impl Message for RenderResponse {}

/// Largest raw trailer a renderer may send after one message.
const MAX_TRAILER: usize = 4096 * 4096 * 4;

fn read_response<Response: Message>(output: &mut impl std::io::Read) -> Result<Response> {
    let mut response: Response = protocol::read_message(output)?;
    let size = response.trailer();
    if size > 0 {
        anyhow::ensure!(size <= MAX_TRAILER, "IPC trailer exceeds limit");
        let mut bytes = vec![0; size];
        output
            .read_exact(&mut bytes)
            .context("truncated IPC trailer")?;
        response.attach(bytes);
    }
    Ok(response)
}

pub(crate) enum ProcessEvent<Request> {
    Done,
    Continue(Option<Request>),
}

impl<Response: Message> ProcessClient<Response> {
    pub(crate) fn spawn(executable: &Path, mode: &str) -> Result<Self> {
        Self::spawn_with_env(executable, mode, &[])
    }

    pub(crate) fn spawn_with_env(
        executable: &Path,
        mode: &str,
        env: &[(&str, &str)],
    ) -> Result<Self> {
        Self::spawn_with_sink(executable, mode, env, None)
    }

    pub(crate) fn spawn_with_sink(
        executable: &Path,
        mode: &str,
        env: &[(&str, &str)],
        mut sink: Option<Sink<Response>>,
    ) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg(mode)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start renderer")?;
        let input = child.stdin.take();
        let mut output = child.stdout.take().expect("piped renderer output");
        // Larger pipe capacity on Linux reduces context switches and mutex hold
        // time when streaming multi-megabyte RGBA frames from aero-raster.
        #[cfg(all(target_os = "linux", feature = "script"))]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                let _ = libc::fcntl(output.as_raw_fd(), libc::F_SETPIPE_SZ, 1024 * 1024);
            }
        }
        let (sender, responses) = mpsc::channel();
        let reader = thread::spawn(move || {
            loop {
                let response = read_response::<Response>(&mut output);
                if let Ok(message) = &response
                    && message.unsolicited()
                {
                    if let (Some(sink), Ok(message)) = (&mut sink, response) {
                        sink(message);
                    }
                    continue;
                }
                let terminal = response.is_err();
                if sender.send(response).is_err() || terminal {
                    break;
                }
            }
        });
        Ok(Self {
            child: Arc::new(Mutex::new(child)),
            input,
            responses,
            reader: Some(reader),
            failed: false,
        })
    }

    pub(crate) fn request<T: serde::Serialize>(&mut self, request: &T) -> Result<Response> {
        self.request_followups(request, |_| Ok(None))
    }

    /// A retained renderer can ask the host for resource bytes while its parser
    /// is paused. Follow-ups use the same request identity; only one operation
    /// is in flight, and any transport/protocol failure retires the owned child.
    pub(crate) fn request_followups<T: serde::Serialize>(
        &mut self,
        request: &T,
        mut followup: impl FnMut(&Response) -> Result<Option<T>>,
    ) -> Result<Response> {
        self.request_events(request, |response| {
            Ok(match followup(response)? {
                Some(request) => ProcessEvent::Continue(Some(request)),
                None => ProcessEvent::Done,
            })
        })
    }

    /// Notifications can continue an operation without writing a reply. Only
    /// explicit exchanges write input; each frame retains the outer identity.
    pub(crate) fn request_events<T: serde::Serialize>(
        &mut self,
        request: &T,
        mut event: impl FnMut(&Response) -> Result<ProcessEvent<T>>,
    ) -> Result<Response> {
        anyhow::ensure!(
            !self.failed,
            "renderer must be restarted after a transport failure"
        );
        let result = (|| {
            protocol::write_message(
                self.input.as_mut().context("closed renderer input")?,
                request,
            )?;
            loop {
                let response = self
                    .responses
                    .recv_timeout(Duration::from_secs(35))
                    .context("renderer response timeout or closed channel")??;
                match event(&response)? {
                    ProcessEvent::Done => return Ok(response),
                    ProcessEvent::Continue(None) => {}
                    ProcessEvent::Continue(Some(request)) => protocol::write_message(
                        self.input.as_mut().context("closed renderer input")?,
                        &request,
                    )?,
                }
            }
        })();
        if result.is_err() {
            self.failed = true;
            self.killer().kill();
        }
        result
    }

    pub fn process_id(&self) -> u32 {
        self.child.lock().map_or(0, |child| child.id())
    }

    /// Explicit lifecycle operation used by crash recovery and its integration test.
    pub fn terminate(&mut self) -> Result<()> {
        self.failed = true;
        let mut child = self
            .child
            .lock()
            .map_err(|_| anyhow::anyhow!("renderer lock poisoned"))?;
        child.kill().context("terminate owned renderer")
    }

    /// A handle that ends this renderer from another thread.
    pub fn killer(&self) -> RendererKiller {
        RendererKiller(Arc::clone(&self.child))
    }
}

/// Ends a renderer from another thread, such as the window's when the user
/// leaves a page that does not respond. The request waiting on it then fails.
/// A renderer that has already ended (and been reaped) is left alone.
#[derive(Clone)]
pub struct RendererKiller(Arc<Mutex<Child>>);
impl RendererKiller {
    pub fn kill(&self) {
        if let Ok(mut child) = self.0.lock() {
            let _ = child.kill();
        }
    }
    /// Whether the renderer process has exited (crashed, ran out of memory,
    /// was killed). Reaps it when it has.
    pub fn exited(&self) -> bool {
        self.0
            .lock()
            .is_ok_and(|mut child| child.try_wait().is_ok_and(|status| status.is_some()))
    }
}

impl<Response> Drop for ProcessClient<Response> {
    fn drop(&mut self) {
        self.input.take();
        // Never leave a renderer or blocking output reader behind on window close.
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Browser-side client for stateless render requests.
pub struct RendererClient {
    transport: ProcessClient<RenderResponse>,
}
impl RendererClient {
    pub fn spawn(executable: &Path) -> Result<Self> {
        Ok(Self {
            transport: ProcessClient::spawn(executable, "renderer")?,
        })
    }
    pub fn render(&mut self, request: &RenderRequest) -> Result<Frame> {
        let response = self.transport.request(request)?;
        if response.version != protocol::VERSION || response.request_id != request.request_id {
            let _ = self.transport.terminate();
            anyhow::bail!("stale or incompatible renderer response");
        }
        response.result.map_err(anyhow::Error::msg)
    }
    pub fn render_with_resources(
        &mut self,
        request: &mut RenderRequest,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Frame> {
        render_with_resources(request, fetch, &mut |request| self.render(request))
    }
    pub fn process_id(&self) -> u32 {
        self.transport.process_id()
    }
    pub fn terminate(&mut self) -> Result<()> {
        self.transport.terminate()
    }
}

/// Bounded resource loading shared by IPC and retained-document rendering.
pub fn render_with_resources(
    request: &mut RenderRequest,
    fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    render: &mut dyn FnMut(&RenderRequest) -> Result<Frame>,
) -> Result<Frame> {
    const MAX_ROUNDS: usize = 5;
    const MAX_RESOURCES: usize = 512;
    let mut frame = None;
    for round in 0..=MAX_ROUNDS {
        // Intermediate rounds only discover resources; the last one always paints.
        request.discovery_only = round < MAX_ROUNDS;
        let current = render(request)?;
        let missing: Vec<String> = current
            .missing_resources
            .iter()
            .filter(|url| !request.resources.iter().any(|r| &r.url == *url))
            .take(MAX_RESOURCES.saturating_sub(request.resources.len()))
            .cloned()
            .collect();
        if missing.is_empty() || round == MAX_ROUNDS {
            if current.png.is_empty() && request.discovery_only {
                // Over the resource budget: render once more with painting.
                request.discovery_only = false;
                request.request_id += 1;
                frame = Some(render(request)?);
            } else {
                frame = Some(current);
            }
            break;
        }
        for url in missing {
            let bytes = fetch(&url);
            request.resources.push(protocol::Resource { url, bytes });
        }
        request.request_id += 1;
        frame = Some(current);
    }
    request.discovery_only = false;
    let frame = frame.expect("at least one round");
    Ok(frame)
}
