//! Script compatibility adapter over browser-owned resource work.
pub use crate::resources::{
    ResourceCompletion, ResourceLoader, ThreadedResourcePool, ThreadedResources,
};
use anyhow::Result;
use std::collections::VecDeque;

/// Compatibility adapter; a borrowed FnMut cannot safely run on fetch workers.
pub(super) struct SerialResources<'a, 'b> {
    pub loader: &'a mut super::ScriptLoader<'b>,
    pub ready: VecDeque<ResourceCompletion>,
}
impl ResourceLoader for SerialResources<'_, '_> {
    fn start(&mut self, id: u64, url: &str) -> Result<()> {
        let bytes = (self.loader)(url)?;
        self.ready.push_back(ResourceCompletion {
            id,
            url: url.into(),
            bytes,
        });
        Ok(())
    }
    fn poll(&mut self) -> Result<Option<ResourceCompletion>> {
        Ok(self.ready.pop_front())
    }
    fn wait(&mut self) -> Result<ResourceCompletion> {
        self.ready
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no serial resource completion"))
    }
    fn cancel(&mut self, id: u64) {
        self.ready.retain(|reply| reply.id != id);
    }
    fn blocking(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        (self.loader)(url)
    }
    fn supports_async(&self) -> bool {
        false
    }
}
