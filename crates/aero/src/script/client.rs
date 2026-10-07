//! Browser-side client for the experimental retained script renderer.
use super::process::{ClickTarget, Command, Reply, Request, Response};
use crate::{
    client::{ProcessClient, ProcessEvent},
    protocol::{self, Frame, RenderRequest},
};
use anyhow::Result;
use std::path::Path;

type ResourceFetcher<'a> = dyn FnMut(&str) -> Option<Vec<u8>> + 'a;

pub struct ScriptClient {
    transport: ProcessClient<Response>,
    next_id: u64,
    revision: u64,
    broker: Option<super::broker::ResourceBroker>,
    loading: bool,
}
impl ScriptClient {
    pub fn spawn(executable: &Path) -> Result<Self> {
        Ok(Self {
            transport: ProcessClient::spawn(executable, "script-renderer")?,
            next_id: 1,
            revision: 0,
            broker: None,
            loading: false,
        })
    }
    fn send(&mut self, command: Command) -> Result<Reply> {
        self.send_with_loader(command, None)
    }
    fn send_with_loader(
        &mut self,
        command: Command,
        mut fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Reply> {
        anyhow::ensure!(
            self.broker.is_none() || fetch.is_none(),
            "resource loader is already owned by this document"
        );
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("request ids exhausted"))?;
        let mut resources = 0;
        let broker = &mut self.broker;
        let result = self.transport.request_events(
            &Request {
                version: protocol::VERSION,
                request_id: id,
                command,
            },
            |response| {
                anyhow::ensure!(
                    response.version == protocol::VERSION && response.request_id == id,
                    "stale or incompatible script response"
                );
                if matches!(response.result, Ok(Reply::ResourceNeeded { .. })) {
                    resources += 1;
                    anyhow::ensure!(
                        resources <= super::loading::MAX_SCRIPT_RESOURCES,
                        "script resource request limit exceeded"
                    );
                }
                if let Some(broker) = broker
                    && let Ok(reply) = &response.result
                    && let Some(event) = broker.event(reply)?
                {
                    return Ok(match event {
                        ProcessEvent::Done => ProcessEvent::Done,
                        ProcessEvent::Continue(command) => {
                            ProcessEvent::Continue(command.map(|command| Request {
                                version: protocol::VERSION,
                                request_id: id,
                                command,
                            }))
                        }
                    });
                }
                let Ok(Reply::ResourceNeeded { url }) = &response.result else {
                    return Ok(ProcessEvent::Done);
                };
                Ok(ProcessEvent::Continue(Some(Request {
                    version: protocol::VERSION,
                    request_id: id,
                    command: Command::SupplyResource(protocol::Resource {
                        url: url.clone(),
                        bytes: fetch.as_mut().and_then(|fetch| fetch(url)),
                    }),
                })))
            },
        );
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                self.broker.take();
                self.loading = false;
                return Err(error);
            }
        };
        if response.version != protocol::VERSION || response.request_id != id {
            let _ = self.transport.terminate();
            anyhow::bail!("stale or incompatible script response");
        }
        let reply = response.result.map_err(anyhow::Error::msg)?;
        if let Reply::SessionFailed { error } = reply {
            self.broker.take();
            self.loading = false;
            anyhow::bail!(error);
        }
        match &reply {
            Reply::Ready {
                revision, loading, ..
            }
            | Reply::Clicked {
                revision, loading, ..
            }
            | Reply::Rendered {
                revision, loading, ..
            } => {
                self.revision = *revision;
                self.loading = *loading;
            }
            _ => {}
        }
        Ok(reply)
    }

    /// Owns one concurrent provider through parsing and all retained turns.
    /// Close or fatal session failure cancels outstanding resource work.
    pub fn open_with_loader(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(html, budget_ms, view, loader, false)
    }
    /// Return at the first pending script load so the host can paint or dispatch
    /// input. Later commands resume the same parser/realm without waiting for I/O.
    pub fn open_progressive_with_loader(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
    ) -> Result<Vec<String>> {
        self.open_owned(html, budget_ms, view, loader, true)
    }
    fn open_owned(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        loader: Box<dyn super::resources::ResourceLoader + Send>,
        progressive: bool,
    ) -> Result<Vec<String>> {
        view.validate()?;
        anyhow::ensure!(
            self.broker.is_none(),
            "close the current resource document before opening another"
        );
        self.broker = Some(super::broker::ResourceBroker::new(loader)?);
        let command = if progressive {
            Command::OpenProgressive {
                html,
                budget_ms,
                view,
            }
        } else {
            Command::OpenConcurrent {
                html,
                budget_ms,
                view,
            }
        };
        let result = self.send(command);
        match result {
            Ok(Reply::Ready { errors, .. }) => Ok(errors),
            Ok(_) => {
                self.broker.take();
                anyhow::bail!("unexpected concurrent open response")
            }
            Err(error) => {
                self.broker.take();
                Err(error)
            }
        }
    }
    pub fn open(&mut self, html: Vec<u8>, budget_ms: u64) -> Result<Vec<String>> {
        match self.send(Command::Open {
            html,
            budget_ms,
            url: None,
            resource_loading: false,
            view: None,
        })? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected open response"),
        }
    }
    pub fn open_with_resources(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        url: Option<String>,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Vec<String>> {
        self.open_with_resources_in_view(
            html,
            budget_ms,
            super::ScriptView {
                url,
                ..Default::default()
            },
            fetch,
        )
    }

    pub fn open_with_resources_in_view(
        &mut self,
        html: Vec<u8>,
        budget_ms: u64,
        view: super::ScriptView,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Vec<String>> {
        view.validate()?;
        match self.send_with_loader(
            Command::Open {
                html,
                budget_ms,
                url: view.url.clone(),
                resource_loading: true,
                view: Some(view),
            },
            Some(fetch),
        )? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected open response"),
        }
    }
    pub fn evaluate(&mut self, source: String) -> Result<Vec<String>> {
        self.evaluate_with_loader(source, None)
    }
    pub fn evaluate_with_resources(
        &mut self,
        source: String,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<Vec<String>> {
        self.evaluate_with_loader(source, Some(fetch))
    }
    fn evaluate_with_loader(
        &mut self,
        source: String,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Vec<String>> {
        match self.send_with_loader(Command::Evaluate { source }, fetch)? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected evaluation response"),
        }
    }
    pub fn click(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        self.click_with_loader(target, x, y, None)
    }
    pub fn click_with_resources(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        self.click_with_loader(target, x, y, Some(fetch))
    }
    fn click_with_loader(
        &mut self,
        target: ClickTarget,
        x: f32,
        y: f32,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<(Vec<String>, bool, Option<String>)> {
        match self.send_with_loader(Command::Click { target, x, y }, fetch)? {
            Reply::Clicked {
                errors,
                default_prevented,
                href,
                ..
            } => Ok((errors, default_prevented, href)),
            _ => anyhow::bail!("unexpected click response"),
        }
    }
    pub fn advance(&mut self, timestamp_ms: f64) -> Result<Vec<String>> {
        self.advance_with_viewport(timestamp_ms, None)
    }

    /// Supplies the current host viewport before timers and animation callbacks.
    pub fn advance_with_viewport(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
    ) -> Result<Vec<String>> {
        self.advance_with_loader(timestamp_ms, viewport, None)
    }
    pub fn advance_with_resources(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
        fetch: &mut ResourceFetcher<'_>,
    ) -> Result<Vec<String>> {
        self.advance_with_loader(timestamp_ms, viewport, Some(fetch))
    }
    fn advance_with_loader(
        &mut self,
        timestamp_ms: f64,
        viewport: Option<super::ScriptViewport>,
        fetch: Option<&mut ResourceFetcher<'_>>,
    ) -> Result<Vec<String>> {
        if let Some(viewport) = viewport {
            viewport.validate()?;
        }
        anyhow::ensure!(
            timestamp_ms.is_finite() && timestamp_ms >= 0.,
            "invalid frame timestamp"
        );
        match self.send_with_loader(
            Command::Advance {
                timestamp_ms,
                viewport,
            },
            fetch,
        )? {
            Reply::Ready { errors, .. } => Ok(errors),
            _ => anyhow::bail!("unexpected frame advance response"),
        }
    }
    /// Merge approved viewport/resource inputs before the next VM task, without
    /// painting, executing JS or resuming an initial parser/source dependency.
    pub fn update_render_inputs(&mut self, request: &RenderRequest) -> Result<()> {
        match self.send(Command::UpdateRenderInputs(request.clone()))? {
            Reply::Ready { errors, .. } if errors.is_empty() => Ok(()),
            _ => anyhow::bail!("unexpected render input update response"),
        }
    }
    pub fn render(&mut self, request: &RenderRequest) -> Result<Frame> {
        match self.send(Command::RenderRetained(request.clone()))? {
            Reply::Rendered { frame, .. } => Ok(*frame),
            _ => anyhow::bail!("unexpected render response"),
        }
    }
    pub fn render_with_resources(
        &mut self,
        request: &mut RenderRequest,
        fetch: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Frame> {
        crate::client::render_with_resources(request, fetch, &mut |request| self.render(request))
    }
    pub fn close(&mut self) -> Result<()> {
        match self.send(Command::Close)? {
            Reply::Closed => {
                self.broker.take();
                self.loading = false;
                Ok(())
            }
            _ => anyhow::bail!("unexpected close response"),
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Frame discovery skips stylesheets already owned by the native scheduler.
    pub fn stylesheet_pending(&self, url: &str) -> bool {
        self.broker
            .as_ref()
            .is_some_and(|broker| broker.pending_stylesheet(url))
    }
    pub fn is_loading(&self) -> bool {
        self.loading
    }
    pub fn process_id(&self) -> u32 {
        self.transport.process_id()
    }
    pub fn terminate(&mut self) -> Result<()> {
        let result = self.transport.terminate();
        self.broker.take();
        self.loading = false;
        result
    }
}
