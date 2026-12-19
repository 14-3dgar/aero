//! The HTML event loop of one document: a timer heap ordered by (due time,
//! sequence), posted-task queues per task source, the animation-frame list
//! and idle callbacks. Callbacks stay in the realm: the bootstrap kernel keeps
//! a `Map<id, entry>`, Rust only schedules ids and the host calls the cached
//! kernel function `runTask(kind, id, arg)` for each callback it selects.
//! References: https://html.spec.whatwg.org/#event-loop-processing-model,
//! #timers, #animation-frames, https://w3c.github.io/requestidlecallback/.
use mozjs::{
    context::{JSContext, RawJSContext},
    jsapi::{self, CallArgs, Value},
    jsval::{DoubleValue, Int32Value, JSVal, NullValue, StringValue, UndefinedValue},
    rooted,
};
use std::{
    cell::RefCell,
    collections::{BinaryHeap, HashMap, VecDeque},
    ptr::NonNull,
    time::{Duration, Instant},
};

/// Length of one rendering opportunity (a 60 Hz display).
pub(super) const FRAME_MS: f64 = 1000. / 60.;
/// Longest idle period (requestIdleCallback's 50 ms deadline cap).
const IDLE_MS: f64 = 50.;
/// Posted tasks that may run in a row while a timer or frame is due.
const POSTED_STREAK: u32 = 8;
/// Timers nested deeper than this level wait at least `NESTED_MIN_MS`.
const NESTING_LEVEL: u32 = 5;
const NESTED_MIN_MS: f64 = 4.;
/// Global reserved slot holding the kernel's `runTask(kind, id, arg)`.
pub(super) const TASK_SLOT: u32 = 1;

/// How `performance.now()` and timer due times advance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockMode {
    /// Time moves only when the host advances it or a timer or frame runs, so
    /// runs are deterministic. Hosts without an asynchronous loader use it.
    Virtual,
    /// A monotonic clock with 5 µs resolution. Host timestamps ahead of it
    /// move it forward; it never moves back.
    Real,
}

struct Clock {
    mode: ClockMode,
    origin: Instant,
    floor: f64,
}
impl Clock {
    fn now(&self) -> f64 {
        match self.mode {
            ClockMode::Virtual => self.floor,
            ClockMode::Real => {
                let now = self.floor + self.origin.elapsed().as_secs_f64() * 1000.;
                (now * 200.).floor() / 200.
            }
        }
    }
    fn advance_to(&mut self, time: f64) {
        if time > self.now() {
            self.floor = time;
            self.origin = Instant::now();
        }
    }
}

/// Task sources of posted (non-timer) tasks; each keeps its own FIFO queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskSource {
    Networking,
    DomManipulation,
    UserInteraction,
    PostedMessage,
    HistoryTraversal,
}
impl TaskSource {
    const ALL: [Self; 5] = [
        Self::Networking,
        Self::DomManipulation,
        Self::UserInteraction,
        Self::PostedMessage,
        Self::HistoryTraversal,
    ];
}

/// Kernel task kinds (the `kind` argument of `runTask`).
pub(super) mod kind {
    pub const TIMER: i32 = 0;
    pub const FRAME: i32 = 1;
    pub const POSTED: i32 = 2;
    pub const IDLE: i32 = 3;
    pub const IDLE_TIMEOUT: i32 = 4;
    /// A realm's rendering-step observers (resize and intersection
    /// observations), after the frame's animation frame callbacks.
    pub const RENDER: i32 = 5;
}

/// Work SpiderMonkey finished off the JS thread (WebAssembly compilation
/// for its promise APIs) and hands back to run on it: `DispatchableRun`
/// settles the waiting promise. Helper threads push here; the event loop
/// runs them as `Task::Dispatch`.
struct Dispatched(*mut mozjs::glue::DispatchablePointer);
// SAFETY: SpiderMonkey hands the dispatchable over to be run on the JS
// thread; it is only moved here, never used, until that thread runs it.
unsafe impl Send for Dispatched {}
static DISPATCHED: std::sync::Mutex<Vec<Dispatched>> = std::sync::Mutex::new(Vec::new());
static DISPATCH_READY: std::sync::Condvar = std::sync::Condvar::new();
/// Off-thread tasks started and not finished (their dispatch is coming).
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How often a host polls while off-thread work is in flight.
const IN_FLIGHT_POLL_MS: f64 = 4.;
/// Longest a session without a host waits for off-thread work.
const IN_FLIGHT_WAIT: Duration = Duration::from_secs(10);

unsafe extern "C" fn dispatch_to_event_loop(
    _closure: *mut std::os::raw::c_void,
    dispatchable: *mut mozjs::glue::DispatchablePointer,
) -> bool {
    let Ok(mut queue) = DISPATCHED.lock() else {
        return false;
    };
    queue.push(Dispatched(dispatchable));
    DISPATCH_READY.notify_all();
    true
}
unsafe extern "C" fn async_task_started(
    _closure: *mut std::os::raw::c_void,
    _dispatchable: *mut jsapi::Dispatchable,
) {
    IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}
unsafe extern "C" fn async_task_finished(
    _closure: *mut std::os::raw::c_void,
    _dispatchable: *mut jsapi::Dispatchable,
) {
    let _ = IN_FLIGHT.fetch_update(
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
        |count| count.checked_sub(1),
    );
}
/// Lets SpiderMonkey hand off-thread work back to this runtime's thread
/// (without it WebAssembly.compile/instantiate reject).
pub(super) fn install_dispatch(cx: *mut RawJSContext) {
    // SAFETY: called once per runtime on its thread; the callbacks only
    // touch the thread-safe queue and counter above.
    unsafe {
        mozjs::glue::SetUpEventLoopDispatch(
            cx,
            Some(dispatch_to_event_loop),
            Some(async_task_started),
            Some(async_task_finished),
            std::ptr::null_mut(),
        );
    }
}
fn dispatch_pending() -> bool {
    DISPATCHED.lock().is_ok_and(|queue| !queue.is_empty())
}
fn in_flight() -> bool {
    IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) > 0
}
/// Runs the dispatched off-thread work (the body of `Task::Dispatch`).
pub(super) fn run_dispatched(cx: *mut RawJSContext) {
    let pending = DISPATCHED
        .lock()
        .map(|mut queue| std::mem::take(&mut *queue))
        .unwrap_or_default();
    for Dispatched(dispatchable) in pending {
        // SAFETY: on the runtime's thread, each dispatchable run exactly once.
        unsafe {
            mozjs::glue::DispatchableRun(
                cx,
                dispatchable,
                jsapi::Dispatchable_MaybeShuttingDown::NotShuttingDown,
            );
        }
    }
}

/// One selected task. A frame or idle period runs every listed callback, with
/// a microtask checkpoint after each one.
#[derive(Debug, PartialEq)]
pub(super) enum Task {
    /// Off-thread work handed back (`run_dispatched`); no kernel calls.
    Dispatch,
    Timer(u32),
    Posted(u32),
    Frame {
        ids: Vec<u32>,
        time: f64,
        /// Rendering-step ids (one per realm with layout observers), run
        /// after every animation frame callback.
        renders: Vec<u32>,
    },
    Idle {
        ids: Vec<u32>,
        deadline: f64,
    },
    IdleTimeout(u32),
}
impl Task {
    /// The kernel calls for this task: (kind, id, argument).
    pub(super) fn calls(self) -> Vec<(i32, u32, f64)> {
        match self {
            Task::Timer(id) => vec![(kind::TIMER, id, 0.)],
            Task::Posted(id) => vec![(kind::POSTED, id, 0.)],
            Task::IdleTimeout(id) => vec![(kind::IDLE_TIMEOUT, id, 0.)],
            Task::Dispatch => Vec::new(),
            Task::Frame { ids, time, renders } => ids
                .into_iter()
                .map(|id| (kind::FRAME, id, time))
                .chain(renders.into_iter().map(|id| (kind::RENDER, id, time)))
                .collect(),
            Task::Idle { ids, deadline } => ids
                .into_iter()
                .map(|id| (kind::IDLE, id, deadline))
                .collect(),
        }
    }
}

struct Timer {
    seq: u64,
    due: f64,
    delay: f64,
    repeat: bool,
    /// Timer nesting level of the task this timer runs as.
    nesting: u32,
}

/// Heap entry; stale when the timer was cleared or rescheduled (seq differs).
#[derive(PartialEq)]
struct Due {
    due: f64,
    seq: u64,
    id: u32,
}
impl Eq for Due {}
impl Ord for Due {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reversed: BinaryHeap is a max-heap and the earliest timer comes first.
        other
            .due
            .total_cmp(&self.due)
            .then(other.seq.cmp(&self.seq))
    }
}
impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

struct IdleRequest {
    id: u32,
    timeout: Option<f64>,
}

pub(super) struct EventLoop {
    clock: Clock,
    next_id: u32,
    seq: u64,
    heap: BinaryHeap<Due>,
    timers: HashMap<u32, Timer>,
    posted: [VecDeque<(u64, u32)>; 5],
    frames: Vec<u32>,
    frame_due: Option<f64>,
    /// Rendering-step ids of the realms that have layout observers. A frame
    /// runs for them only when the agent's render revision changed since the
    /// last step, or a step is forced (a new observation); without observers
    /// no frame is scheduled and no layout is done for them.
    renders: Vec<u32>,
    render_forced: bool,
    render_seen: Option<u64>,
    /// The agent's render revision (`host::revision`) at the last check.
    revision: u64,
    idle: Vec<IdleRequest>,
    /// A non-idle task ran since the last idle period.
    idle_ready: bool,
    last_idle: f64,
    /// Nesting level of the running timer task, 0 outside timer tasks.
    nesting: u32,
    streak: u32,
    /// Consecutive frames run without an idle period (anti-starvation for
    /// `requestIdleCallback` under a busy 60 Hz `requestAnimationFrame` loop).
    frame_streak: u32,
    /// Background tab throttling: suspends animation frames and clamps timers
    /// to at most 1 Hz while hidden.
    hidden: bool,
    last_bg_timer: Option<f64>,
}

const BACKGROUND_TIMER_MIN_MS: f64 = 1000.;

impl EventLoop {
    pub(super) fn new(mode: ClockMode) -> Self {
        Self {
            clock: Clock {
                mode,
                origin: Instant::now(),
                floor: 0.,
            },
            next_id: 1,
            seq: 0,
            heap: BinaryHeap::new(),
            timers: HashMap::new(),
            posted: Default::default(),
            frames: Vec::new(),
            frame_due: None,
            renders: Vec::new(),
            render_forced: false,
            render_seen: None,
            revision: 0,
            idle: Vec::new(),
            idle_ready: true,
            last_idle: f64::NEG_INFINITY,
            nesting: 0,
            streak: 0,
            frame_streak: 0,
            hidden: false,
            last_bg_timer: None,
        }
    }

    pub(super) fn set_hidden(&mut self, hidden: bool) {
        if self.hidden == hidden {
            return;
        }
        self.hidden = hidden;
        if !hidden {
            self.last_bg_timer = None;
            if !self.frames.is_empty() || self.render_wanted() {
                let now = self.clock.now();
                self.frame_due = Some(((now + 1e-9) / FRAME_MS).ceil() * FRAME_MS);
            }
        }
    }
    pub(super) fn now(&self) -> f64 {
        self.clock.now()
    }
    fn id(&mut self) -> anyhow::Result<u32> {
        let id = self.next_id;
        anyhow::ensure!(id < i32::MAX as u32, "task handles exhausted");
        self.next_id += 1;
        Ok(id)
    }
    fn sequence(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
    /// Schedules a timer with the HTML nesting clamp. `delay` is in ms; NaN
    /// and negative delays are 0.
    pub(super) fn set_timer(&mut self, delay: f64, repeat: bool) -> anyhow::Result<u32> {
        const MAX_TIMERS: usize = 65_536;
        anyhow::ensure!(self.timers.len() < MAX_TIMERS, "too many active timers");
        let id = self.id()?;
        let delay = if delay.is_finite() { delay.max(0.) } else { 0. };
        let nesting = self.nesting;
        let seq = self.sequence();
        let mut timer = Timer {
            seq,
            due: 0.,
            delay,
            repeat,
            nesting,
        };
        self.schedule(id, &mut timer);
        self.timers.insert(id, timer);
        Ok(id)
    }
    /// (Re)computes a timer's due time from its delay and nesting level.
    fn schedule(&mut self, id: u32, timer: &mut Timer) {
        let mut delay = timer.delay;
        if timer.nesting > NESTING_LEVEL && delay < NESTED_MIN_MS {
            delay = NESTED_MIN_MS;
        }
        timer.nesting += 1;
        timer.due = self.clock.now() + delay;
        self.heap.push(Due {
            due: timer.due,
            seq: timer.seq,
            id,
        });
    }
    pub(super) fn clear_timer(&mut self, id: u32) {
        self.timers.remove(&id);
        if self.heap.len() > self.timers.len().saturating_mul(2).saturating_add(1024) {
            self.heap.retain(|entry| {
                self.timers
                    .get(&entry.id)
                    .is_some_and(|timer| timer.seq == entry.seq)
            });
        }
    }
    pub(super) fn request_frame(&mut self) -> anyhow::Result<u32> {
        const MAX_FRAMES: usize = 4096;
        anyhow::ensure!(
            self.frames.len() < MAX_FRAMES,
            "too many pending animation frames"
        );
        let id = self.id()?;
        self.frames.push(id);
        if self.frame_due.is_none() {
            // Frames align to a fixed grid, strictly after the request time.
            let now = self.clock.now();
            self.frame_due = Some(((now + 1e-9) / FRAME_MS).ceil() * FRAME_MS);
        }
        Ok(id)
    }
    /// Registers a realm's rendering step; its first step is forced.
    pub(super) fn add_render(&mut self) -> anyhow::Result<u32> {
        let id = self.id()?;
        self.renders.push(id);
        self.render_forced = true;
        Ok(id)
    }
    pub(super) fn remove_render(&mut self, id: u32) {
        self.renders.retain(|render| *render != id);
    }
    /// Whether the rendering steps have work: observers exist and something
    /// may have changed since they last looked.
    fn render_wanted(&self) -> bool {
        !self.renders.is_empty() && (self.render_forced || self.render_seen != Some(self.revision))
    }
    /// The due time of the next frame: one with animation frame callbacks,
    /// or one only for the rendering steps. Suspended while hidden.
    fn pending_frame(&mut self) -> Option<f64> {
        if self.hidden {
            return None;
        }
        if !self.frames.is_empty() {
            return self.frame_due;
        }
        if !self.render_wanted() {
            return None;
        }
        let now = self.clock.now();
        Some(
            *self
                .frame_due
                .get_or_insert_with(|| ((now + 1e-9) / FRAME_MS).ceil() * FRAME_MS),
        )
    }
    pub(super) fn cancel_frame(&mut self, id: u32) {
        self.frames.retain(|frame| *frame != id);
        if self.frames.is_empty() {
            self.frame_due = None;
        }
    }
    pub(super) fn request_idle(&mut self, timeout: Option<f64>) -> anyhow::Result<u32> {
        const MAX_IDLE: usize = 4096;
        anyhow::ensure!(
            self.idle.len() < MAX_IDLE,
            "too many pending idle callbacks"
        );
        let id = self.id()?;
        let timeout = timeout
            .filter(|timeout| timeout.is_finite() && *timeout > 0.)
            .map(|timeout| self.clock.now() + timeout);
        self.idle.push(IdleRequest { id, timeout });
        Ok(id)
    }
    pub(super) fn cancel_idle(&mut self, id: u32) {
        self.idle.retain(|request| request.id != id);
    }
    pub(super) fn post(&mut self, source: TaskSource) -> anyhow::Result<u32> {
        const MAX_POSTED: usize = 65_536;
        let total: usize = self.posted.iter().map(VecDeque::len).sum();
        anyhow::ensure!(total < MAX_POSTED, "too many queued tasks");
        let id = self.id()?;
        let seq = self.sequence();
        self.posted[source as usize].push_back((seq, id));
        Ok(id)
    }
    /// The earliest live timer as (due, id), dropping stale heap entries.
    /// When the tab is hidden, clamps consecutive timer wakeups to >= 1000 ms.
    fn peek_timer(&mut self) -> Option<(f64, u32)> {
        while let Some(top) = self.heap.peek() {
            match self.timers.get(&top.id) {
                Some(timer) if timer.seq == top.seq => {
                    let due = if self.hidden {
                        self.last_bg_timer
                            .map_or(top.due, |last| top.due.max(last + BACKGROUND_TIMER_MIN_MS))
                    } else {
                        top.due
                    };
                    return Some((due, top.id));
                }
                _ => {
                    self.heap.pop();
                }
            }
        }
        None
    }
    fn idle_timeout(&self) -> Option<(f64, usize)> {
        self.idle
            .iter()
            .enumerate()
            .filter_map(|(index, request)| request.timeout.map(|due| (due, index)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }
    fn posted_front(&self) -> Option<usize> {
        TaskSource::ALL
            .iter()
            .map(|source| *source as usize)
            .filter(|index| !self.posted[*index].is_empty())
            .min_by_key(|index| self.posted[*index][0].0)
    }
    fn idle_runnable(&self, now: f64) -> bool {
        !self.idle.is_empty() && (self.idle_ready || now >= self.last_idle + IDLE_MS)
    }

    /// Selects the next task runnable at `horizon` (or now, if later).
    /// Posted tasks come first, unless a timer or frame that is due now has
    /// waited behind `POSTED_STREAK` of them (work due later in the horizon
    /// never overtakes runnable posted tasks). Between frames and timers the earlier one
    /// runs, the frame on ties. With nothing else runnable an idle period starts.
    /// Selecting a timer or frame advances the clock to its due time.
    pub(super) fn next(&mut self, horizon: f64) -> Option<Task> {
        self.nesting = 0;
        if dispatch_pending() {
            self.idle_ready = true;
            return Some(Task::Dispatch);
        }
        let now = self.clock.now();
        let limit = horizon.max(now);
        #[derive(Clone, Copy)]
        enum Timed {
            Frame,
            Timer(u32),
            IdleTimeout(usize),
        }
        let mut timed = None::<(f64, Timed)>;
        let mut consider = |due: f64, candidate: Timed| {
            if due <= limit && timed.is_none_or(|(best, _)| due < best) {
                timed = Some((due, candidate));
            }
        };
        if let Some(due) = self.pending_frame() {
            consider(due, Timed::Frame);
        }
        if let Some((due, id)) = self.peek_timer() {
            consider(due, Timed::Timer(id));
        }
        if let Some((due, index)) = self.idle_timeout() {
            consider(due, Timed::IdleTimeout(index));
        }
        if let Some(source) = self.posted_front()
            && (timed.is_none_or(|(due, _)| due > now) || self.streak < POSTED_STREAK)
        {
            self.streak += 1;
            self.idle_ready = true;
            let (_, id) = self.posted[source].pop_front().expect("non-empty queue");
            return Some(Task::Posted(id));
        }
        self.streak = 0;
        // Idle periods start when nothing is due yet; later work within the
        // horizon then runs with the clock moved to its due time.
        if timed.is_none_or(|(due, _)| due > now)
            && self.posted_front().is_none()
            && self.idle_runnable(now)
        {
            return Some(self.idle_period(now));
        }
        if let Some((due, candidate)) = timed {
            self.clock.advance_to(due);
            self.idle_ready = true;
            return Some(match candidate {
                Timed::Frame => {
                    self.frame_due = None;
                    self.frame_streak = self.frame_streak.saturating_add(1);
                    let renders = if self.render_wanted() {
                        self.render_forced = false;
                        self.render_seen = Some(self.revision);
                        self.renders.clone()
                    } else {
                        Vec::new()
                    };
                    Task::Frame {
                        ids: std::mem::take(&mut self.frames),
                        time: self.clock.now(),
                        renders,
                    }
                }
                Timed::Timer(id) => {
                    self.heap.pop();
                    if self.hidden {
                        self.last_bg_timer = Some(self.clock.now());
                    }
                    // An interval stays registered without a heap entry until
                    // `repeat_timer` reschedules it after its callback ran.
                    let timer = &self.timers[&id];
                    self.nesting = timer.nesting;
                    if !timer.repeat {
                        self.timers.remove(&id);
                    }
                    Task::Timer(id)
                }
                Timed::IdleTimeout(index) => Task::IdleTimeout(self.idle.remove(index).id),
            });
        }
        // Nothing else to run: a session on the virtual clock (no host
        // driving it) waits for off-thread work it started.
        if self.clock.mode == ClockMode::Virtual && in_flight() {
            let deadline = Instant::now() + IN_FLIGHT_WAIT;
            let mut queue = DISPATCHED.lock().ok()?;
            while queue.is_empty() && in_flight() && Instant::now() < deadline {
                queue = DISPATCH_READY
                    .wait_timeout(queue, Duration::from_millis(50))
                    .ok()?
                    .0;
            }
            if !queue.is_empty() {
                return Some(Task::Dispatch);
            }
        }
        None
    }

    /// Reschedules an interval from the end of its callback (HTML's timer
    /// initialization repeats after the handler ran), unless it was cleared.
    fn repeat_timer(&mut self, id: u32) {
        let seq = self.sequence();
        let Some(mut timer) = self.timers.remove(&id) else {
            return;
        };
        timer.seq = seq;
        self.schedule(id, &mut timer);
        self.timers.insert(id, timer);
    }

    /// Gives back the callbacks of a rendering step or idle period that did
    /// not run (the budget expired first); they run before newer ones.
    fn requeue(&mut self, kind: i32, ids: Vec<u32>, time: f64) {
        match kind {
            kind::FRAME | kind::RENDER => {
                // A frame's unrun calls may include its rendering steps,
                // which stay registered: the step is forced again instead.
                let (renders, frames): (Vec<u32>, Vec<u32>) =
                    ids.into_iter().partition(|id| self.renders.contains(id));
                if !renders.is_empty() || kind == kind::RENDER {
                    self.render_forced = true;
                }
                self.frames.splice(0..0, frames);
                self.frame_due = Some(self.frame_due.map_or(time, |due| due.min(time)));
            }
            kind::IDLE => {
                let requests = ids.into_iter().map(|id| IdleRequest { id, timeout: None });
                self.idle.splice(0..0, requests);
                self.idle_ready = true;
            }
            _ => {}
        }
    }

    fn idle_period(&mut self, now: f64) -> Task {
        self.idle_ready = false;
        self.frame_streak = 0;
        self.last_idle = now;
        let deadline = [
            Some(now + IDLE_MS),
            self.peek_timer().map(|(due, _)| due),
            self.pending_frame(),
        ]
        .into_iter()
        .flatten()
        .fold(f64::INFINITY, f64::min)
        .max(now);
        let ids = std::mem::take(&mut self.idle)
            .into_iter()
            .map(|request| request.id)
            .collect();
        Task::Idle { ids, deadline }
    }

    /// Runs an idle period right after an animation frame finishes if there is
    /// time remaining before the next frame, or if idle callbacks have been
    /// starved behind consecutive frames (W3C `requestIdleCallback` §4).
    fn idle_after_frame(&mut self) -> Option<Task> {
        if self.idle.is_empty() || self.posted_front().is_some() {
            return None;
        }
        let now = self.clock.now();
        let next_frame = self.pending_frame();
        let has_slack = next_frame.is_none_or(|due| due > now + 1.0);
        let starved = self.frame_streak >= 1;
        if !has_slack && !starved {
            return None;
        }
        let mut task = self.idle_period(now);
        if starved
            && let Task::Idle { deadline, .. } = &mut task
            && *deadline < now + 8.0
        {
            *deadline = now + 8.0;
        }
        Some(task)
    }

    /// The time at which the next task becomes runnable (now if one already
    /// is), or None when nothing is scheduled.
    pub(super) fn next_deadline(&mut self) -> Option<f64> {
        let now = self.clock.now();
        if self.posted_front().is_some() || self.idle_runnable(now) || dispatch_pending() {
            return Some(now);
        }
        [
            in_flight().then_some(now + IN_FLIGHT_POLL_MS),
            self.peek_timer().map(|(due, _)| due),
            self.pending_frame(),
            self.idle_timeout().map(|(due, _)| due),
            (!self.idle.is_empty()).then_some(self.last_idle + IDLE_MS),
        ]
        .into_iter()
        .flatten()
        .reduce(f64::min)
    }
}

thread_local! { static LOOP: RefCell<Option<EventLoop>> = const { RefCell::new(None) }; }

pub(super) struct LoopGuard;
impl LoopGuard {
    pub(super) fn install(mode: ClockMode) -> Self {
        LOOP.with(|slot| *slot.borrow_mut() = Some(EventLoop::new(mode)));
        Self
    }
}
impl Drop for LoopGuard {
    fn drop(&mut self) {
        LOOP.with(|slot| slot.borrow_mut().take());
    }
}

fn with_loop<R>(f: impl FnOnce(&mut EventLoop) -> R) -> Option<R> {
    LOOP.with(|slot| slot.try_borrow_mut().ok()?.as_mut().map(f))
}

pub(super) fn mode() -> ClockMode {
    with_loop(|event_loop| event_loop.clock.mode).unwrap_or(ClockMode::Virtual)
}
pub(super) fn now() -> f64 {
    with_loop(|event_loop| event_loop.now()).unwrap_or(0.)
}
/// Copies the agent's render revision into the loop when rendering steps
/// are registered (the loop never borrows the agent itself).
fn refresh_revision() {
    if with_loop(|event_loop| !event_loop.renders.is_empty()).unwrap_or(false) {
        let revision = super::host::revision();
        with_loop(|event_loop| event_loop.revision = revision);
    }
}
pub(super) fn note_scroll() {
    with_loop(|event_loop| {
        if !event_loop.renders.is_empty() {
            event_loop.render_forced = true;
        }
    });
}
pub(super) fn set_hidden(hidden: bool) {
    with_loop(|event_loop| event_loop.set_hidden(hidden));
}
pub(super) fn next(horizon: f64) -> Option<Task> {
    refresh_revision();
    with_loop(|event_loop| event_loop.next(horizon)).flatten()
}
pub(super) fn next_idle_after_frame() -> Option<Task> {
    refresh_revision();
    with_loop(|event_loop| event_loop.idle_after_frame()).flatten()
}
/// Ends the running task: timers set from host sources are not nested.
pub(super) fn end_task() {
    with_loop(|event_loop| event_loop.nesting = 0);
}
/// After an interval's callback: schedules its next run.
pub(super) fn repeat_timer(id: u32) {
    with_loop(|event_loop| event_loop.repeat_timer(id));
}
/// Returns unrun frame or idle callbacks (`kind`) to the front of their list.
pub(super) fn requeue(kind: i32, ids: Vec<u32>, time: f64) {
    with_loop(|event_loop| event_loop.requeue(kind, ids, time));
}
/// Moves the clock to a host timestamp (never backwards).
pub(super) fn advance_clock(time: f64) {
    with_loop(|event_loop| event_loop.clock.advance_to(time));
}
pub(super) fn next_deadline() -> Option<f64> {
    refresh_revision();
    with_loop(EventLoop::next_deadline).flatten()
}
/// Whether a task is runnable now.
pub(super) fn runnable() -> bool {
    refresh_revision();
    with_loop(|event_loop| {
        // The deadline first: a posted task's is the clock's now, which must
        // not come after the time it is compared with.
        let deadline = event_loop.next_deadline();
        let now = event_loop.now();
        deadline.is_some_and(|deadline| deadline <= now)
    })
    .unwrap_or(false)
}
/// Time until the next task is runnable, capped at 35 s; None when idle.
pub(super) fn delay() -> Option<Duration> {
    refresh_revision();
    with_loop(|event_loop| {
        let now = event_loop.now();
        event_loop
            .next_deadline()
            .map(|deadline| Duration::from_secs_f64(((deadline - now) / 1000.).clamp(0., 35.)))
    })
    .flatten()
}

fn number(args: &CallArgs, index: u32) -> f64 {
    let value = args.get(index).get();
    if value.is_int32() {
        f64::from(value.to_int32())
    } else if value.is_double() {
        value.to_double()
    } else {
        f64::NAN
    }
}
fn handle(args: &CallArgs, index: u32) -> Option<u32> {
    let value = number(args, index);
    (value.fract() == 0. && value >= 1. && value < f64::from(i32::MAX)).then_some(value as u32)
}

/// Runs an event-loop native. The loop is borrowed only inside `op`, which
/// never calls into the VM.
unsafe fn loop_native(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
    op: impl FnOnce(&mut EventLoop, &CallArgs) -> anyhow::Result<JSVal>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let args = CallArgs::from_vp(vp, argc);
        let result = with_loop(|event_loop| op(event_loop, &args))
            .unwrap_or_else(|| Err(anyhow::anyhow!("event loop is not available")));
        match result {
            Ok(value) => {
                args.rval().set(value);
                true
            }
            Err(error) => {
                let mut cx = JSContext::from_ptr(raw);
                let message = std::ffi::CString::new(error.to_string().replace('\0', " "))
                    .unwrap_or_default();
                mozjs::error::throw_type_error(&mut cx, &message);
                false
            }
        }
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

macro_rules! loop_native {
    ($(#[$doc:meta])* $name:ident, |$event_loop:ident, $args:ident| $body:expr) => {
        $(#[$doc])*
        pub(super) unsafe extern "C" fn $name(
            raw: *mut RawJSContext,
            argc: u32,
            vp: *mut Value,
        ) -> bool {
            unsafe { loop_native(raw, argc, vp, |$event_loop, $args| $body) }
        }
    };
}

loop_native!(
    /// `timerSet(delay, repeat)` → id.
    timer_set,
    |event_loop, args| {
        let repeat = args.get(1).get().is_boolean() && args.get(1).get().to_boolean();
        Ok(Int32Value(event_loop.set_timer(number(args, 0), repeat)? as i32))
    }
);
loop_native!(
    /// `timerClear(id)`.
    timer_clear,
    |event_loop, args| {
        if let Some(id) = handle(args, 0) {
            event_loop.clear_timer(id);
        }
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `frameRequest()` → id.
    frame_request,
    |event_loop, _args| Ok(Int32Value(event_loop.request_frame()? as i32))
);
loop_native!(
    /// `frameCancel(id)`.
    frame_cancel,
    |event_loop, args| {
        if let Some(id) = handle(args, 0) {
            event_loop.cancel_frame(id);
        }
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `idleRequest(timeout)` → id; a timeout of 0 or less means none.
    idle_request,
    |event_loop, args| Ok(Int32Value(
        event_loop.request_idle(Some(number(args, 0)))? as i32
    ))
);
loop_native!(
    /// `idleCancel(id)`.
    idle_cancel,
    |event_loop, args| {
        if let Some(id) = handle(args, 0) {
            event_loop.cancel_idle(id);
        }
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `postTask(source)` → id, with `source` an index of `TaskSource::ALL`.
    post_task,
    |event_loop, args| {
        let source = TaskSource::ALL
            .get(number(args, 0) as usize)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("unknown task source"))?;
        Ok(Int32Value(event_loop.post(source)? as i32))
    }
);
loop_native!(
    /// `renderAdd()` → id: registers the calling realm's rendering step
    /// (layout observers); the next frame runs it.
    render_add,
    |event_loop, _args| Ok(Int32Value(event_loop.add_render()? as i32))
);
loop_native!(
    /// `renderRemove(id)`: the realm has no layout observations left.
    render_remove,
    |event_loop, args| {
        if let Some(id) = handle(args, 0) {
            event_loop.remove_render(id);
        }
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `renderForce()`: the next frame runs the rendering steps even if
    /// nothing changed (a new observation's initial notification).
    render_force,
    |event_loop, _args| {
        event_loop.render_forced = true;
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `renderDone()`: a rendering step saw the agent as it is now.
    render_done,
    |event_loop, _args| {
        event_loop.revision = super::host::revision();
        event_loop.render_seen = Some(event_loop.revision);
        Ok(UndefinedValue())
    }
);
loop_native!(
    /// `now()`: the document's current high-resolution time.
    now_native,
    |event_loop, _args| Ok(DoubleValue(event_loop.now()))
);

/// `loopInit(runTask)`: stores the kernel the host calls for each task.
pub(super) unsafe extern "C" fn init(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let kernel = args.get(0).get();
        let global = jsapi::CurrentGlobalOrNull(raw);
        if !kernel.is_object() || global.is_null() {
            let Some(raw) = NonNull::new(raw) else {
                return false;
            };
            let mut cx = JSContext::from_ptr(raw);
            mozjs::error::throw_type_error(&mut cx, c"expected a task kernel");
            return false;
        }
        jsapi::JS_SetReservedSlot(global, TASK_SLOT, &kernel);
        args.rval().set(UndefinedValue());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `clone(value)`: a structured clone within this agent (no transfer).
pub(super) unsafe extern "C" fn structured_clone(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        rooted!(&in(cx) let value = args.get(0).get());
        rooted!(&in(cx) let mut clone = UndefinedValue());
        if !mozjs::rust::wrappers2::JS_StructuredClone(
            &mut cx,
            value.handle(),
            clone.handle_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
        ) {
            return false;
        }
        args.rval().set(clone.get());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `withIncumbent(fn, name, length)`: a function that calls `fn` (with the
/// same `this`) with the index of the incumbent realm, the realm of the
/// script that called it (-1 when no script did), before its own first four
/// arguments. Natives have no frame of their own, so the scripted caller is
/// the page script and not the engine's wrapper (window.postMessage needs
/// the caller's origin and window).
/// Reference: https://html.spec.whatwg.org/#incumbent.
pub(super) unsafe extern "C" fn with_incumbent(
    raw: *mut RawJSContext,
    argc: u32,
    vp: *mut Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        let target = args.get(0).get();
        if !target.is_object() || !jsapi::IsCallable(target.to_object()) {
            mozjs::error::throw_type_error(&mut cx, c"withIncumbent needs a function");
            return false;
        }
        let name = if args.get(1).get().is_string() {
            super::bindings::read_string(&cx, args.get(1).get().to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        let length = args.get(2).get();
        let length = if length.is_int32() {
            length.to_int32().max(0) as u32
        } else {
            0
        };
        let name = std::ffi::CString::new(name.replace('\0', "")).unwrap_or_default();
        let function = mozjs::rust::wrappers2::NewFunctionWithReserved(
            &mut cx,
            Some(incumbent_call),
            length,
            0,
            name.as_ptr(),
        );
        if function.is_null() {
            return false;
        }
        let object = jsapi::JS_GetFunctionObject(function);
        jsapi::js::SetFunctionNativeReserved(object, 0, &target);
        args.rval().set(mozjs::jsval::ObjectValue(object));
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

unsafe extern "C" fn incumbent_call(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        let caller = mozjs::rust::wrappers2::GetScriptedCallerGlobal(&cx);
        let incumbent = if caller.is_null() {
            -1
        } else {
            let mut slot = UndefinedValue();
            mozjs::glue::JS_GetReservedSlot(caller, super::realm::REALM_SLOT, &mut slot);
            if slot.is_int32() { slot.to_int32() } else { -1 }
        };
        let callee = args.callee();
        rooted!(&in(cx) let function = *jsapi::js::GetFunctionNativeReserved(callee, 0));
        rooted!(&in(cx) let this = args.thisv().get());
        let mut values = vec![Int32Value(incumbent)];
        values.extend((0..argc.min(4)).map(|index| args.get(index).get()));
        rooted!(&in(cx) let arguments = values);
        let handles = jsapi::HandleValueArray::from(&arguments);
        rooted!(&in(cx) let mut result = UndefinedValue());
        if !mozjs::rust::wrappers2::Call(
            &mut cx,
            this.handle(),
            function.handle(),
            &handles,
            result.handle_mut(),
        ) {
            return false;
        }
        args.rval().set(result.get());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

/// `origin(url?)`: the serialized origin of the document, or of an absolute
/// URL (null when it does not parse).
pub(super) unsafe extern "C" fn origin(raw: *mut RawJSContext, argc: u32, vp: *mut Value) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = NonNull::new(raw) else {
            return false;
        };
        let mut cx = JSContext::from_ptr(raw);
        let args = CallArgs::from_vp(vp, argc);
        let argument = args.get(0).get();
        let url = if argument.is_string() {
            match super::bindings::read_string(&cx, argument.to_string()) {
                Ok(text) => Some(text),
                Err(_) => return false,
            }
        } else {
            None
        };
        let url = url
            .unwrap_or_else(|| super::host::origin_url(super::host::current_realm(raw.as_ptr())));
        let serialized = url::Url::parse(&url)
            .ok()
            .map(|url| url.origin().ascii_serialization());
        let Some(serialized) = serialized else {
            args.rval().set(NullValue());
            return true;
        };
        let string = super::bindings::new_string(&mut cx, &serialized);
        if string.is_null() {
            return false;
        }
        args.rval().set(StringValue(&*string));
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn virtual_loop() -> EventLoop {
        EventLoop::new(ClockMode::Virtual)
    }

    #[test]
    fn timers_run_by_due_time_then_insertion_order() {
        let mut event_loop = virtual_loop();
        let late = event_loop.set_timer(10., false).unwrap();
        let first = event_loop.set_timer(5., false).unwrap();
        let second = event_loop.set_timer(5., false).unwrap();
        let cleared = event_loop.set_timer(1., false).unwrap();
        event_loop.clear_timer(cleared);
        assert_eq!(event_loop.next(4.), None);
        assert_eq!(event_loop.next_deadline(), Some(5.));
        assert_eq!(event_loop.next(100.), Some(Task::Timer(first)));
        assert_eq!(event_loop.now(), 5.);
        assert_eq!(event_loop.next(100.), Some(Task::Timer(second)));
        assert_eq!(event_loop.next(100.), Some(Task::Timer(late)));
        assert_eq!(event_loop.next(100.), None);
        assert_eq!(event_loop.next_deadline(), None);
    }

    #[test]
    fn nested_timers_are_clamped_after_five_levels() {
        let mut event_loop = virtual_loop();
        let mut id = event_loop.set_timer(0., false).unwrap();
        let mut times = Vec::new();
        for _ in 0..8 {
            assert_eq!(event_loop.next(1000.), Some(Task::Timer(id)));
            times.push(event_loop.now());
            // The callback schedules the next link of the chain.
            id = event_loop.set_timer(0., false).unwrap();
        }
        assert_eq!(times, [0., 0., 0., 0., 0., 0., 4., 8.]);
        // Outside timer tasks the level starts at 0 again.
        event_loop.end_task_for_test();
        let fresh = event_loop.set_timer(0., false).unwrap();
        assert_eq!(event_loop.next(1000.), Some(Task::Timer(fresh)));
        assert_eq!(event_loop.now(), 8.);
        // Intervals nest with every repetition.
        event_loop.end_task_for_test();
        let interval = event_loop.set_timer(1., true).unwrap();
        let mut times = Vec::new();
        for _ in 0..8 {
            event_loop.clear_timer(id);
            assert_eq!(event_loop.next(1000.), Some(Task::Timer(interval)));
            times.push(event_loop.now() - 8.);
            // The host reschedules an interval after its callback ran.
            event_loop.repeat_timer(interval);
        }
        assert_eq!(times, [1., 2., 3., 4., 5., 6., 10., 14.]);
    }

    #[test]
    fn frames_snapshot_callbacks_and_posted_tasks_precede_due_timers() {
        let mut event_loop = virtual_loop();
        let a = event_loop.request_frame().unwrap();
        let timer = event_loop.set_timer(0., false).unwrap();
        let b = event_loop.request_frame().unwrap();
        let message = event_loop.post(TaskSource::PostedMessage).unwrap();
        assert_eq!(event_loop.next(0.), Some(Task::Posted(message)));
        assert_eq!(event_loop.next(0.), Some(Task::Timer(timer)));
        assert_eq!(event_loop.next(0.), None);
        assert_eq!(
            event_loop.next(20.),
            Some(Task::Frame {
                ids: vec![a, b],
                time: FRAME_MS,
                renders: Vec::new(),
            })
        );
        // A frame requested during a frame waits for the next grid point.
        let c = event_loop.request_frame().unwrap();
        assert_eq!(event_loop.next_deadline(), Some(2. * FRAME_MS));
        assert_eq!(
            event_loop.next(100.),
            Some(Task::Frame {
                ids: vec![c],
                time: 2. * FRAME_MS,
                renders: Vec::new(),
            })
        );
    }

    #[test]
    fn work_due_later_never_overtakes_posted_tasks() {
        let mut event_loop = virtual_loop();
        let timer = event_loop.set_timer(100., false).unwrap();
        event_loop.request_frame().unwrap();
        let idle = event_loop.request_idle(None).unwrap();
        // A message chain: each task posts the next one.
        for _ in 0..20 {
            event_loop.post(TaskSource::PostedMessage).unwrap();
            assert!(matches!(event_loop.next(1000.), Some(Task::Posted(_))));
            assert_eq!(event_loop.now(), 0.);
        }
        assert!(matches!(
            event_loop.next(1000.),
            Some(Task::Idle { ids, .. }) if ids == [idle]
        ));
        assert!(matches!(event_loop.next(1000.), Some(Task::Frame { .. })));
        assert_eq!(event_loop.next(1000.), Some(Task::Timer(timer)));
    }

    #[test]
    fn intervals_repeat_from_the_end_of_their_callback() {
        let mut event_loop = virtual_loop();
        let interval = event_loop.set_timer(16., true).unwrap();
        assert_eq!(event_loop.next(100.), Some(Task::Timer(interval)));
        // While the callback runs the interval is not scheduled.
        assert_eq!(event_loop.next_deadline(), None);
        event_loop.clock.advance_to(36.);
        event_loop.repeat_timer(interval);
        assert_eq!(event_loop.next_deadline(), Some(52.));
        // Cleared from its own callback, it does not repeat.
        assert_eq!(event_loop.next(100.), Some(Task::Timer(interval)));
        event_loop.clear_timer(interval);
        event_loop.repeat_timer(interval);
        assert_eq!(event_loop.next_deadline(), None);
    }

    #[test]
    fn unrun_frame_and_idle_callbacks_are_requeued() {
        let mut event_loop = virtual_loop();
        let a = event_loop.request_frame().unwrap();
        let b = event_loop.request_frame().unwrap();
        assert_eq!(
            event_loop.next(20.),
            Some(Task::Frame {
                ids: vec![a, b],
                time: FRAME_MS,
                renders: Vec::new(),
            })
        );
        let c = event_loop.request_frame().unwrap();
        event_loop.requeue(kind::FRAME, vec![b], FRAME_MS);
        assert_eq!(event_loop.next_deadline(), Some(FRAME_MS));
        assert!(matches!(
            event_loop.next(20.),
            Some(Task::Frame { ids, .. }) if ids == [b, c]
        ));
        let idle = event_loop.request_idle(None).unwrap();
        assert!(matches!(event_loop.next(20.), Some(Task::Idle { .. })));
        event_loop.requeue(kind::IDLE, vec![idle], 0.);
        assert!(matches!(
            event_loop.next(20.),
            Some(Task::Idle { ids, .. }) if ids == [idle]
        ));
    }

    #[test]
    fn posted_tasks_cannot_starve_due_timers() {
        let mut event_loop = virtual_loop();
        let timer = event_loop.set_timer(0., false).unwrap();
        let mut order = Vec::new();
        for _ in 0..12 {
            event_loop.post(TaskSource::PostedMessage).unwrap();
        }
        while let Some(task) = event_loop.next(0.) {
            order.push(matches!(task, Task::Timer(id) if id == timer));
        }
        assert_eq!(
            order.iter().position(|timer| *timer),
            Some(POSTED_STREAK as usize)
        );
    }

    #[test]
    fn idle_periods_follow_other_work_and_timeouts_run_as_tasks() {
        let mut event_loop = virtual_loop();
        let idle = event_loop.request_idle(None).unwrap();
        let timed = event_loop.request_idle(Some(30.)).unwrap();
        let timer = event_loop.set_timer(20., false).unwrap();
        assert_eq!(
            event_loop.next(0.),
            Some(Task::Idle {
                ids: vec![idle, timed],
                deadline: 20.
            })
        );
        // A callback requested during the period waits for other work.
        let again = event_loop.request_idle(Some(100.)).unwrap();
        assert_eq!(event_loop.next(0.), None);
        assert_eq!(event_loop.next(1000.), Some(Task::Timer(timer)));
        assert_eq!(
            event_loop.next(1000.),
            Some(Task::Idle {
                ids: vec![again],
                deadline: 70.
            })
        );
        let late = event_loop.request_idle(Some(5.)).unwrap();
        assert_eq!(event_loop.next(1000.), Some(Task::IdleTimeout(late)));
        assert_eq!(event_loop.now(), 25.);
    }

    #[test]
    fn rendering_steps_run_only_when_observers_may_see_a_change() {
        let mut event_loop = virtual_loop();
        // Without observers nothing is scheduled.
        assert_eq!(event_loop.next_deadline(), None);
        let render = event_loop.add_render().unwrap();
        // The first step is forced (initial notifications).
        assert_eq!(event_loop.next_deadline(), Some(FRAME_MS));
        assert_eq!(
            event_loop.next(100.),
            Some(Task::Frame {
                ids: Vec::new(),
                time: FRAME_MS,
                renders: vec![render],
            })
        );
        // Nothing changed: no frame.
        assert_eq!(event_loop.next_deadline(), None);
        // A frame with callbacks but no change skips the steps.
        let a = event_loop.request_frame().unwrap();
        assert!(matches!(
            event_loop.next(100.),
            Some(Task::Frame { ids, renders, .. }) if ids == [a] && renders.is_empty()
        ));
        // A revision change schedules a frame for the steps alone.
        event_loop.revision = 7;
        assert_eq!(event_loop.next_deadline(), Some(3. * FRAME_MS));
        assert!(matches!(
            event_loop.next(100.),
            Some(Task::Frame { ids, renders, .. }) if ids.is_empty() && renders == [render]
        ));
        assert_eq!(event_loop.next_deadline(), None);
        // An unrun step is forced again and never becomes a frame callback.
        let b = event_loop.request_frame().unwrap();
        event_loop.render_forced = true;
        let Some(Task::Frame { time, .. }) = event_loop.next(100.) else {
            panic!("expected a frame");
        };
        event_loop.requeue(kind::FRAME, vec![b, render], time);
        assert!(matches!(
            event_loop.next(100.),
            Some(Task::Frame { ids, renders, .. }) if ids == [b] && renders == [render]
        ));
        event_loop.remove_render(render);
        event_loop.revision = 8;
        assert_eq!(event_loop.next_deadline(), None);
    }

    #[test]
    fn real_clock_is_monotonic_with_five_microsecond_resolution() {
        let mut event_loop = EventLoop::new(ClockMode::Real);
        let first = event_loop.now();
        assert!(((first * 200.).round() - first * 200.).abs() < 1e-6);
        std::thread::sleep(Duration::from_millis(2));
        let second = event_loop.now();
        assert!(second >= first + 2., "{first} {second}");
        event_loop.clock.advance_to(1000.);
        assert!(event_loop.now() >= 1000.);
        event_loop.clock.advance_to(10.);
        assert!(event_loop.now() >= 1000.);
        // Timers due by the host's horizon run before the real clock reaches them.
        let timer = event_loop.set_timer(500., false).unwrap();
        assert_eq!(event_loop.next(0.), None);
        assert_eq!(event_loop.next(2000.), Some(Task::Timer(timer)));
        assert!(event_loop.now() >= 1500.);
    }

    impl EventLoop {
        fn end_task_for_test(&mut self) {
            self.nesting = 0;
        }
    }
}
