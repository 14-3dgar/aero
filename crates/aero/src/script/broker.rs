//! Browser-side document ownership of resource work and completion identity.
use super::{
    process::{Command, Reply},
    resources::{ResourceCompletion, ResourceLoader},
};
use crate::{client::ProcessEvent, protocol, resources::ResourceKind};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub(super) struct ResourceBroker {
    loader: Box<dyn ResourceLoader + Send>,
    pending: HashMap<u64, (String, ResourceKind)>,
    seen: HashSet<u64>,
    failure: Option<String>,
}
impl ResourceBroker {
    pub fn new(loader: Box<dyn ResourceLoader + Send>) -> Result<Self> {
        anyhow::ensure!(
            loader.supports_async(),
            "concurrent resource loader required"
        );
        Ok(Self {
            loader,
            pending: HashMap::new(),
            seen: HashSet::new(),
            failure: None,
        })
    }
    fn completion(&mut self, reply: ResourceCompletion) -> Result<ResourceCompletion> {
        let (url, kind) = self
            .pending
            .get(&reply.id)
            .context("unknown or repeated browser resource completion")?;
        anyhow::ensure!(
            url == &reply.url,
            "browser resource completion URL mismatch"
        );
        kind.validate(&reply.bytes)?;
        self.pending.remove(&reply.id);
        Ok(reply)
    }
    pub fn pending_stylesheet(&self, url: &str) -> bool {
        self.pending
            .values()
            .any(|(pending, kind)| *kind == ResourceKind::Render && pending == url)
    }
    pub fn event(&mut self, reply: &Reply) -> Result<Option<ProcessEvent<Command>>> {
        let command = match reply {
            Reply::ResourceStarted { id, url } | Reply::RenderResourceStarted { id, url } => {
                let kind = if matches!(reply, Reply::RenderResourceStarted { .. }) {
                    ResourceKind::Render
                } else {
                    ResourceKind::Script
                };
                anyhow::ensure!(
                    *id != 0 && !self.seen.contains(id),
                    "repeated browser script request token"
                );
                // Bounds the requests in flight; the renderer counts each
                // document's requests against its own limits. A long-lived
                // session (benchmark iframes reloading) starts many more.
                anyhow::ensure!(
                    self.pending.len() < super::loading::MAX_SCRIPT_RESOURCES,
                    "script resource request limit exceeded"
                );
                self.seen.insert(*id);
                self.pending.insert(*id, (url.clone(), kind));
                if self.failure.is_none()
                    && let Err(error) = match kind {
                        ResourceKind::Script => self.loader.start(*id, url),
                        ResourceKind::Render => self.loader.start_render(*id, url),
                    }
                {
                    // A start notification does not accept unsolicited input.
                    self.failure = Some(format!("{error:#}"));
                }
                return Ok(Some(ProcessEvent::Continue(None)));
            }
            Reply::ResourceCancelled { id } => {
                anyhow::ensure!(
                    self.pending.remove(id).is_some(),
                    "unknown browser resource cancellation"
                );
                self.loader.cancel(*id);
                return Ok(Some(ProcessEvent::Continue(None)));
            }
            Reply::ResourcePoll { wait } => {
                anyhow::ensure!(
                    !self.pending.is_empty(),
                    "resource poll without pending requests"
                );
                let result = if let Some(error) = self.failure.take() {
                    Err(anyhow::Error::msg(error))
                } else if *wait {
                    self.loader
                        .wait()
                        .and_then(|reply| self.completion(reply))
                        .map(Some)
                } else {
                    self.loader
                        .poll()
                        .and_then(|reply| reply.map(|reply| self.completion(reply)).transpose())
                };
                match result {
                    Ok(reply) => Command::SupplyCompletion(reply),
                    Err(error) => Command::ResourceFailure(format!("{error:#}")),
                }
            }
            Reply::ResourceWait { timeout_ms } => {
                anyhow::ensure!(
                    !self.pending.is_empty() && *timeout_ms <= 35_000,
                    "invalid browser resource wait"
                );
                let result = if let Some(error) = self.failure.take() {
                    Err(anyhow::Error::msg(error))
                } else {
                    self.loader
                        .wait_for(Duration::from_millis(*timeout_ms))
                        .and_then(|reply| reply.map(|reply| self.completion(reply)).transpose())
                };
                match result {
                    Ok(reply) => Command::SupplyCompletion(reply),
                    Err(error) => Command::ResourceFailure(format!("{error:#}")),
                }
            }
            Reply::ResourceNeeded { url } => match self.loader.blocking(url) {
                Ok(bytes) => Command::SupplyResource(protocol::Resource {
                    url: url.clone(),
                    bytes,
                }),
                Err(error) => Command::ResourceFailure(format!("{error:#}")),
            },
            _ => return Ok(None),
        };
        Ok(Some(ProcessEvent::Continue(Some(command))))
    }
}
impl Drop for ResourceBroker {
    fn drop(&mut self) {
        for (id, _) in self.pending.drain() {
            self.loader.cancel(id);
        }
    }
}
