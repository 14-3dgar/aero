//! Navigation-scoped native page renderer used by the desktop and headless
//! integration tests. Fetch policy belongs to the browser; no window references
//! cross resource workers or the renderer process boundary.
use crate::protocol::{self, RenderRequest};
use anyhow::Result;
use std::sync::Arc;

pub type PageFetch = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// Resource bytes belong to a navigation epoch, not to a viewport frame.
pub struct PageRenderer {
    client: PageClient,
    epoch: Option<u64>,
    resources: Option<crate::render_resources::RenderResources>,
    started: std::time::Instant,
    painted: Option<(u64, u32, u32, u32)>,
    resource_pool: crate::resources::ThreadedResourcePool,
}
enum PageClient {
    Static(crate::client::RendererClient),
    #[cfg(feature = "script")]
    Script(Box<crate::script::client::ScriptClient>),
}
impl PageRenderer {
    pub fn new(
        executable: &std::path::Path,
        scripts: bool,
        resource_pool: crate::resources::ThreadedResourcePool,
    ) -> Result<Self> {
        #[cfg(feature = "script")]
        let client = if scripts {
            PageClient::Script(Box::new(crate::script::client::ScriptClient::spawn(
                executable,
            )?))
        } else {
            PageClient::Static(crate::client::RendererClient::spawn(executable)?)
        };
        #[cfg(not(feature = "script"))]
        let client = {
            anyhow::ensure!(!scripts, "script feature is disabled");
            PageClient::Static(crate::client::RendererClient::spawn(executable)?)
        };
        Ok(Self {
            client,
            epoch: None,
            resources: None,
            started: std::time::Instant::now(),
            painted: None,
            resource_pool,
        })
    }
    pub fn click(
        &mut self,
        epoch: u64,
        node: Option<crate::dom::NodeId>,
        x: f32,
        y: f32,
    ) -> Result<Option<String>> {
        anyhow::ensure!(
            self.epoch == Some(epoch),
            "input belongs to a stale document"
        );
        #[cfg(feature = "script")]
        if let PageClient::Script(client) = &mut self.client {
            use crate::script::process::ClickTarget;
            let target = node.map_or(ClickTarget::Body, ClickTarget::Node);
            let (errors, _, href) = client.click(target, x, y)?;
            for error in errors {
                eprintln!("page input: {error}");
            }
            return Ok(href);
        }
        let _ = (node, x, y);
        Ok(None)
    }
    pub fn render(
        &mut self,
        epoch: u64,
        request: &mut RenderRequest,
        fetch_resource: &PageFetch,
    ) -> Result<Option<protocol::Frame>> {
        if self.epoch != Some(epoch) {
            let render_fetch = Arc::clone(fetch_resource);
            self.resources = Some(crate::render_resources::RenderResources::new(
                self.resource_pool
                    .render_loader(move |url| render_fetch(url)),
            ));
            self.painted = None;
            self.started = std::time::Instant::now();
            #[cfg(feature = "script")]
            if let PageClient::Script(client) = &mut self.client {
                if self.epoch.is_some() {
                    client.close()?;
                }
                let script_fetch = Arc::clone(fetch_resource);
                let loader = self.resource_pool.loader(move |url| script_fetch(url));
                let errors = client.open_progressive_with_loader(
                    request.html.clone(),
                    2000,
                    crate::script::ScriptView {
                        width: request.width,
                        height: request.height,
                        scroll_y: request.scroll_y,
                        url: request.url.clone(),
                        resources: request.resources.clone(),
                    },
                    Box::new(loader),
                )?;
                for error in errors {
                    eprintln!("page script: {error}");
                }
            }
            self.epoch = Some(epoch);
        }
        let resources = self.resources.as_mut().expect("navigation resources");
        let changed = resources.poll()?;
        if changed {
            self.painted = None;
        }
        request.resources = resources.inputs().to_vec();
        request.discovery_only = false;
        let frame = match &mut self.client {
            PageClient::Static(client) => {
                let key = (
                    resources.generation(),
                    request.width,
                    request.height,
                    request.scroll_y.to_bits(),
                );
                if self.painted == Some(key) {
                    return Ok(None);
                }
                let frame = client.render(request)?;
                self.painted = Some(key);
                frame
            }
            #[cfg(feature = "script")]
            PageClient::Script(client) => {
                // The retained DOM is authoritative; do not resend source bytes on every frame.
                request.html.clear();
                if changed {
                    client.update_render_inputs(request)?;
                }
                for error in client.advance_with_viewport(
                    self.started.elapsed().as_secs_f64() * 1000.,
                    Some(crate::script::ScriptViewport {
                        width: request.width,
                        height: request.height,
                        scroll_y: request.scroll_y,
                    }),
                )? {
                    eprintln!("page task: {error}");
                }
                let key = (
                    client.revision(),
                    request.width,
                    request.height,
                    request.scroll_y.to_bits(),
                );
                if self.painted == Some(key) {
                    return Ok(None);
                }
                let frame = client.render(request)?;
                self.painted = Some(key);
                frame
            }
        };
        #[cfg(feature = "script")]
        let missing = match &self.client {
            PageClient::Script(client) => frame
                .missing_resources
                .iter()
                .filter(|url| !client.stylesheet_pending(url))
                .cloned()
                .collect(),
            PageClient::Static(_) => frame.missing_resources.clone(),
        };
        #[cfg(not(feature = "script"))]
        let missing = frame.missing_resources.clone();
        resources.discover(&missing)?;
        Ok(Some(frame))
    }
    pub fn resources_loading(&self) -> bool {
        #[cfg(feature = "script")]
        if let PageClient::Script(client) = &self.client
            && client.is_loading()
        {
            return true;
        }
        self.resources
            .as_ref()
            .is_some_and(|resources| resources.is_loading())
    }
    pub fn process_id(&self) -> u32 {
        match &self.client {
            PageClient::Static(client) => client.process_id(),
            #[cfg(feature = "script")]
            PageClient::Script(client) => client.process_id(),
        }
    }
}
