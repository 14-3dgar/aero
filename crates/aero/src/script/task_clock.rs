//! Native timing observation; callbacks and their handles remain VM-owned.
use std::time::{Duration, Instant};

pub(super) struct TaskClock {
    origin: Instant,
    live: bool,
    floor: f64,
    next_timer: Option<f64>,
}
impl TaskClock {
    pub fn new(live: bool) -> Self {
        Self {
            origin: Instant::now(),
            live,
            floor: 0.,
            next_timer: None,
        }
    }
    pub fn now(&self) -> f64 {
        if self.live {
            self.floor + self.origin.elapsed().as_secs_f64() * 1000.
        } else {
            self.floor
        }
    }
    pub fn update(&mut self, clock: f64, next: Option<f64>) -> anyhow::Result<()> {
        anyhow::ensure!(clock.is_finite() && clock >= 0., "invalid task clock");
        anyhow::ensure!(
            next.is_none_or(|next| next.is_finite() && next >= 0.),
            "invalid timer deadline"
        );
        if clock > self.now() {
            self.floor = clock;
            self.origin = Instant::now();
        }
        self.next_timer = next;
        Ok(())
    }
    pub fn due(&self) -> bool {
        self.next_timer.is_some_and(|due| due <= self.now())
    }
    pub fn remaining(&self) -> Option<Duration> {
        self.next_timer
            .map(|due| Duration::from_secs_f64(((due - self.now()) / 1000.).clamp(0., 35.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timer_deadline_changes_do_not_rewind_clock_or_extend_due_time() {
        let mut clock = TaskClock::new(false);
        clock.update(5., Some(20.)).unwrap();
        assert_eq!(clock.remaining(), Some(Duration::from_millis(15)));
        clock.update(20., Some(20.)).unwrap();
        assert!(clock.due());
        clock.update(1., None).unwrap();
        assert_eq!(clock.now(), 20.);
        assert!(clock.remaining().is_none());
        assert!(clock.update(f64::NAN, None).is_err());
        assert!(clock.update(20., Some(f64::INFINITY)).is_err());
        let mut live = TaskClock::new(true);
        live.origin = Instant::now() - Duration::from_millis(20);
        live.update(0., Some(10.)).unwrap();
        assert!(live.due());
        assert!(live.now() >= 20.);
        live.update(1000., Some(1010.)).unwrap();
        live.origin = Instant::now() - Duration::from_millis(20);
        assert!(live.due());
        assert!(live.now() >= 1020.);
    }
}
