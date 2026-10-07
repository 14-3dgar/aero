//! Browser-side ownership of a renderer process. One in-flight request per client.
use crate::protocol::{self, Frame, RenderRequest, RenderResponse};
use anyhow::{Context, Result};
use std::{
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::Duration,
};

pub(crate) struct ProcessClient<Response> {
    child: Child,
    input: Option<ChildStdin>,
    responses: Receiver<Result<Response>>,
    reader: Option<JoinHandle<()>>,
    failed: bool,
}

pub(crate) enum ProcessEvent<Request> {
    Done,
    Continue(Option<Request>),
}

impl<Response: serde::de::DeserializeOwned + Send + 'static> ProcessClient<Response> {
    pub(crate) fn spawn(executable: &Path, mode: &str) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start renderer")?;
        let input = child.stdin.take();
        let mut output = child.stdout.take().expect("piped renderer output");
        let (sender, responses) = mpsc::channel();
        let reader = thread::spawn(move || {
            loop {
                let response = protocol::read_message(&mut output);
                let terminal = response.is_err();
                if sender.send(response).is_err() || terminal {
                    break;
                }
            }
        });
        Ok(Self {
            child,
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
            let _ = self.child.kill();
        }
        result
    }

    pub fn process_id(&self) -> u32 {
        self.child.id()
    }

    /// Explicit lifecycle operation used by crash recovery and its integration test.
    pub fn terminate(&mut self) -> Result<()> {
        self.failed = true;
        self.child.kill().context("terminate owned renderer")
    }
}

impl<Response> Drop for ProcessClient<Response> {
    fn drop(&mut self) {
        self.input.take();
        // Never leave a renderer or blocking output reader behind on window close.
        let _ = self.child.kill();
        let _ = self.child.wait();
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
