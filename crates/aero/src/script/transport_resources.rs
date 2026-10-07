//! Renderer-side resource metadata exchange. Fetching belongs to the browser.
use super::{
    process::{self, Command, Reply, Request},
    resources::{ResourceCompletion, ResourceLoader},
};
use crate::{protocol, resources::ResourceKind};
use anyhow::{Context, Result};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::{BufRead, Write},
    time::Duration,
};

pub(super) struct TransportResources<'a, 'b, Input, Output> {
    io: &'a RefCell<(&'b mut Input, &'b mut Output)>,
    turn: &'a Cell<Option<u64>>,
    pending: HashMap<u64, (String, ResourceKind)>,
    failure: Option<String>,
}

impl<'a, 'b, Input: BufRead, Output: Write> TransportResources<'a, 'b, Input, Output> {
    pub fn new(
        io: &'a RefCell<(&'b mut Input, &'b mut Output)>,
        turn: &'a Cell<Option<u64>>,
    ) -> Self {
        Self {
            io,
            turn,
            pending: HashMap::new(),
            failure: None,
        }
    }

    fn identity(&self) -> Result<u64> {
        if let Some(error) = &self.failure {
            anyhow::bail!("resource transport failed: {error}");
        }
        self.turn
            .get()
            .context("resource request outside a host turn")
    }

    fn notify(&self, reply: Reply) -> Result<()> {
        let id = self.identity()?;
        process::respond(self.io.borrow_mut().1, id, Ok(reply))
    }

    fn exchange(&self, reply: Reply) -> Result<Command> {
        let id = self.identity()?;
        let mut io = self.io.borrow_mut();
        let (input, output) = &mut *io;
        process::respond(output, id, Ok(reply))?;
        let supplied: Request = protocol::read_message(input)?;
        anyhow::ensure!(
            supplied.version == protocol::VERSION && supplied.request_id == id,
            "invalid script resource response identity"
        );
        if let Command::ResourceFailure(error) = supplied.command {
            anyhow::bail!("browser resource failure: {error}");
        }
        Ok(supplied.command)
    }

    fn completion(
        &mut self,
        wait: bool,
        timeout: Option<u64>,
    ) -> Result<Option<ResourceCompletion>> {
        let notification = match timeout {
            Some(timeout_ms) => Reply::ResourceWait { timeout_ms },
            None => Reply::ResourcePoll { wait },
        };
        let Command::SupplyCompletion(reply) = self.exchange(notification)? else {
            anyhow::bail!("expected script completion response");
        };
        anyhow::ensure!(
            !wait || timeout.is_some() || reply.is_some(),
            "missing awaited script completion"
        );
        if let Some(reply) = &reply {
            let (url, kind) = self
                .pending
                .get(&reply.id)
                .context("unknown or repeated script completion")?;
            anyhow::ensure!(url == &reply.url, "script completion URL mismatch");
            kind.validate(&reply.bytes)?;
            // No token is consumed until every field has been validated.
            self.pending.remove(&reply.id);
        }
        Ok(reply)
    }
}

impl<Input: BufRead, Output: Write> TransportResources<'_, '_, Input, Output> {
    fn start_kind(&mut self, id: u64, url: &str, kind: ResourceKind) -> Result<()> {
        anyhow::ensure!(
            !self.pending.contains_key(&id),
            "repeated script request token"
        );
        anyhow::ensure!(
            self.pending.len() < super::loading::MAX_SCRIPT_RESOURCES,
            "script resource request limit exceeded"
        );
        self.notify(match kind {
            ResourceKind::Script => Reply::ResourceStarted {
                id,
                url: url.into(),
            },
            ResourceKind::Render => Reply::RenderResourceStarted {
                id,
                url: url.into(),
            },
        })?;
        self.pending.insert(id, (url.into(), kind));
        Ok(())
    }
}
impl<Input: BufRead, Output: Write> ResourceLoader for TransportResources<'_, '_, Input, Output> {
    fn start(&mut self, id: u64, url: &str) -> Result<()> {
        self.start_kind(id, url, ResourceKind::Script)
    }
    fn start_render(&mut self, id: u64, url: &str) -> Result<()> {
        self.start_kind(id, url, ResourceKind::Render)
    }
    fn poll(&mut self) -> Result<Option<ResourceCompletion>> {
        self.identity()?;
        if self.pending.is_empty() {
            return Ok(None);
        }
        self.completion(false, None)
    }

    fn wait(&mut self) -> Result<ResourceCompletion> {
        anyhow::ensure!(!self.pending.is_empty(), "no pending script resource");
        self.completion(true, None)?
            .context("missing awaited script completion")
    }
    fn wait_for(&mut self, timeout: Duration) -> Result<Option<ResourceCompletion>> {
        anyhow::ensure!(!self.pending.is_empty(), "no pending script resource");
        let timeout_ms = timeout.as_millis().min(35_000) as u64;
        self.completion(true, Some(timeout_ms))
    }

    fn cancel(&mut self, id: u64) {
        if self.pending.remove(&id).is_some()
            && let Err(error) = self.notify(Reply::ResourceCancelled { id })
        {
            self.failure.get_or_insert_with(|| format!("{error:#}"));
        }
    }

    fn blocking(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        let Command::SupplyResource(resource) =
            self.exchange(Reply::ResourceNeeded { url: url.into() })?
        else {
            anyhow::bail!("expected script resource response");
        };
        anyhow::ensure!(resource.url == url, "script resource response URL mismatch");
        Ok(resource.bytes)
    }
}
