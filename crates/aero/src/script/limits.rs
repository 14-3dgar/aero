//! Resource limits for one script document. The default profile keeps the
//! conservative caps used for untrusted browsing; `benchmark` raises them for
//! long-running local workloads such as Speedometer.
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Nodes in all document arenas of the agent, detached storage included.
    pub max_nodes: usize,
    /// Cumulative text/attribute/markup bytes written through DOM mutations.
    pub mutation_bytes: usize,
    /// One external, dynamic inline or host-evaluated script, and one bridge request.
    pub script_bytes: usize,
    /// Cumulative external and dynamic inline script bytes.
    pub total_script_bytes: usize,
    /// External script and stylesheet requests per document.
    pub script_resources: usize,
    /// MutationObserver identities per realm; `None` is unbounded.
    pub observers: Option<usize>,
    /// Tasks run after load when no host driver retains the session.
    pub max_tasks: usize,
    /// Virtual milliseconds of timer activity simulated after load.
    pub task_horizon_ms: u32,
    /// Largest accepted active-VM budget per load or retained turn.
    pub max_budget: Duration,
    /// Console messages kept for host replies between drains.
    pub console_messages: usize,
    /// Realms of one agent at a time, the top-level one included (at most
    /// 1024, the realm bits of node kind codes).
    pub max_realms: usize,
    /// Exposes test-only hooks to pages (`aero.agent`'s `createRealm`).
    /// Off for real pages: browsing contexts come from iframes. Renderer
    /// processes also enable them with `AERO_TEST_HOOKS=1`.
    pub test_hooks: bool,
    /// GC heap of the agent's runtime; allocations beyond it fail with an
    /// out-of-memory error.
    pub heap_bytes: u32,
    /// Writable memory of a renderer process (at most half the machine's):
    /// a page that allocates without bound exhausts its own renderer, not
    /// the machine.
    pub memory_bytes: u64,
}

impl ScriptLimits {
    pub const DEFAULT: Self = Self {
        max_nodes: crate::parser::MAX_NODES,
        mutation_bytes: 16 * 1024 * 1024,
        script_bytes: crate::parser::MAX_HTML_BYTES,
        total_script_bytes: 16 * 1024 * 1024,
        script_resources: 512,
        observers: Some(4096),
        max_tasks: 10_000,
        task_horizon_ms: 5_000,
        max_budget: Duration::from_secs(30),
        console_messages: 1_000,
        max_realms: 16,
        test_hooks: false,
        heap_bytes: 1 << 30,
        memory_bytes: 4 << 30,
    };

    /// Local benchmark runs: large arenas and script bundles, unbounded
    /// observers, and a 60 s budget per load or turn with no total cap.
    pub fn benchmark() -> Self {
        Self {
            max_nodes: 8_000_000,
            mutation_bytes: 1024 * 1024 * 1024,
            script_bytes: 64 * 1024 * 1024,
            total_script_bytes: 512 * 1024 * 1024,
            script_resources: 8192,
            observers: None,
            max_budget: Duration::from_secs(60),
            console_messages: 100_000,
            max_realms: 256,
            heap_bytes: u32::MAX,
            memory_bytes: 8 << 30,
            ..Self::DEFAULT
        }
    }
}

impl ScriptLimits {
    /// Whether the test hooks are on (the field or `AERO_TEST_HOOKS=1`).
    pub(super) fn test_hooks(&self) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.test_hooks
            || *ENV.get_or_init(|| {
                std::env::var_os("AERO_TEST_HOOKS").is_some_and(|value| value == "1")
            })
    }
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
