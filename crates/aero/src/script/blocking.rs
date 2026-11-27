//! Synchronous resource loads for natives (`importScripts`): while script
//! runs, the session's scheduler is reachable here and its loader asked for a
//! blocking request.
use super::scheduling::Scheduler;
use std::{cell::RefCell, rc::Rc};

type Shared = Rc<RefCell<Scheduler<'static>>>;

thread_local! {
    static SCHEDULER: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// Keeps the session's scheduler reachable until dropped.
pub(super) struct BlockingGuard(());

impl BlockingGuard {
    pub(super) fn install<'a>(scheduler: Rc<RefCell<Scheduler<'a>>>) -> Self {
        // SAFETY: only the lifetime is erased (same type and layout). The
        // guard is a local of the function that owns the loader the
        // scheduler borrows, and dropping it removes this reference before
        // that borrow ends, so the scheduler is never used past `'a`.
        let scheduler: Shared = unsafe { std::mem::transmute(scheduler) };
        SCHEDULER.with(|slot| *slot.borrow_mut() = Some(scheduler));
        Self(())
    }
}

impl Drop for BlockingGuard {
    fn drop(&mut self) {
        let scheduler = SCHEDULER.with(|slot| slot.borrow_mut().take());
        drop(scheduler);
    }
}

/// The bytes at `url` (None: a network error), waiting for them. Fails
/// outside a session or while the scheduler is in use.
pub(super) fn fetch(url: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let scheduler = SCHEDULER
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| anyhow::anyhow!("no session loader"))?;
    let mut scheduler = scheduler
        .try_borrow_mut()
        .map_err(|_| anyhow::anyhow!("the session loader is busy"))?;
    scheduler.blocking(url)
}
