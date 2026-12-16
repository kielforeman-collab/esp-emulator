//! State shared between the emulator thread and the TCP servers.

use crate::frame::FrameTap;
use crate::lock::{wait_poison, LockPoison};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug, Clone, Copy)]
pub enum TouchEvent {
    Down(u16, u16),
    Move(u16, u16),
    Up,
    Tap(u16, u16),
}

/// One DSI event from the P4 model, queued for the cosim writer:
/// a host generic packet, or a complete scanned-out frame in the
/// guest framebuffer's own bytes (`raw_type` = bridge input format:
/// 0 = RGB888, 2 = RGB565, 12 = GRAY8).
#[derive(Debug, Clone)]
pub enum DsiQueued {
    Command {
        dt: u8,
        data: Vec<u8>,
    },
    Frame {
        width: u32,
        height: u32,
        raw_type: u32,
        /// Arc-shared with the control-tcp tap: scanout bytes move
        /// PSRAM -> queue with no copy (Phase 3).
        pixels: Arc<[u8]>,
    },
}

/// Outcome of [`DsiTap::wait_event`].
#[derive(Debug)]
pub enum DsiWait {
    /// Next queued event for the active consumer.
    Event(DsiQueued),
    /// A newer consumer claimed the stream; this writer must exit
    /// (single active consumer — audit M1).
    Superseded,
    /// Woken without an event (reset, consumer claim, or an
    /// explicit [`DsiTap::wake`], e.g. the reader hit EOF): the
    /// writer re-checks its alive/reset state and waits again.
    Woken,
}

/// DSI frame/command tap shared with the cosim server. Bounded:
/// if no consumer is registered (or it falls behind), oldest frames
/// drop — a panel consumer wants the latest frame, not a backlog.
///
/// The writer waits on `wake` instead of polling (audit M1):
/// `push`, `reset`, `claim_consumer`, and `wake` all notify.
/// `reset_gen` advances on every guest reset so the writer can
/// drop its encoder state (audit H5); `wake_gen` lets a waiter
/// tell a bare wake-up apart from a spurious one.
pub struct DsiTap {
    pub queue: Mutex<VecDeque<DsiQueued>>,
    wake: Condvar,
    reset_gen: AtomicU64,
    wake_gen: AtomicU64,
    next_consumer: AtomicU64,
    active_consumer: AtomicU64,
    pub frames: AtomicU64,
    pub commands: AtomicU64,
    pub dropped: AtomicU64,
}

impl DsiTap {
    fn new() -> Self {
        DsiTap {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            reset_gen: AtomicU64::new(0),
            wake_gen: AtomicU64::new(0),
            next_consumer: AtomicU64::new(0),
            active_consumer: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            commands: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }
    pub fn push(&self, ev: DsiQueued) {
        match &ev {
            DsiQueued::Frame { .. } => {
                self.frames.fetch_add(1, Ordering::SeqCst);
            }
            DsiQueued::Command { .. } => {
                self.commands.fetch_add(1, Ordering::SeqCst);
            }
        }
        let mut q = self.queue.lock_poison();
        // At most 4 frames queued; commands are small and kept.
        let queued_frames = q
            .iter()
            .filter(|e| matches!(e, DsiQueued::Frame { .. }))
            .count();
        if matches!(ev, DsiQueued::Frame { .. }) && queued_frames >= 4 {
            if let Some(pos) = q.iter().position(|e| matches!(e, DsiQueued::Frame { .. })) {
                q.remove(pos);
                self.dropped.fetch_add(1, Ordering::SeqCst);
            }
        }
        if q.len() > 4096 {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
        q.push_back(ev);
        drop(q);
        self.wake.notify_all();
    }
    /// Claim the stream for a newly registered consumer (audit
    /// M1): any previous writer is superseded and wakes to exit,
    /// so two connections can never steal events from each other.
    /// Returns this consumer's id, passed to [`Self::wait_event`].
    pub fn claim_consumer(&self) -> u64 {
        let id = self.next_consumer.fetch_add(1, Ordering::SeqCst) + 1;
        // Under the queue lock, so a waiter's active-check + pop
        // is atomic against the claim (no steal in the window).
        {
            let _q = self.queue.lock_poison();
            self.active_consumer.store(id, Ordering::SeqCst);
        }
        self.wake();
        id
    }
    /// Drain pop for the active consumer only: a superseded
    /// writer gets `None` and leaves queued events untouched.
    pub fn pop_for(&self, consumer: u64) -> Option<DsiQueued> {
        let mut q = self.queue.lock_poison();
        if self.active_consumer.load(Ordering::SeqCst) != consumer {
            return None;
        }
        q.pop_front()
    }
    pub fn reset_gen(&self) -> u64 {
        self.reset_gen.load(Ordering::SeqCst)
    }
    pub fn wake_gen(&self) -> u64 {
        self.wake_gen.load(Ordering::SeqCst)
    }
    /// Wake the writer without queueing an event (reader EOF,
    /// shutdown): it re-checks its own alive state.
    pub fn wake(&self) {
        self.wake_gen.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
    }
    /// Block until an event is queued, this consumer is
    /// superseded, or a bare wake-up lands after `seen_wake_gen`.
    /// Returns the outcome plus the wake generation to pass next
    /// time. No polling: `push`/`reset`/`claim_consumer`/`wake`
    /// notify the condvar.
    pub fn wait_event(&self, consumer: u64, seen_wake_gen: u64) -> (DsiWait, u64) {
        let mut q = self.queue.lock_poison();
        loop {
            if self.active_consumer.load(Ordering::SeqCst) != consumer {
                return (DsiWait::Superseded, self.wake_gen());
            }
            if let Some(ev) = q.pop_front() {
                return (DsiWait::Event(ev), self.wake_gen());
            }
            let gen = self.wake_gen();
            if gen != seen_wake_gen {
                return (DsiWait::Woken, gen);
            }
            q = wait_poison(&self.wake, q);
        }
    }
    pub fn reset(&self) {
        self.queue.lock_poison().clear();
        // Advance the generation even if the queue was empty: the
        // writer's encoder state is stale either way (audit H5).
        self.reset_gen.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }
}

pub struct BridgeState {
    pub tap: FrameTap,
    pub dsi: DsiTap,
    /// Emulated milliseconds (part clock / HUD source).
    pub clock_ms: AtomicU64,
    /// Queued touch input for the emulator thread.
    pub touch_queue: Mutex<Vec<TouchEvent>>,
    /// Last touch position/state, for `part touch state`.
    pub touch_state: Mutex<(bool, u16, u16)>,
    /// Guest reset requested over control-tcp.
    pub reset_requested: AtomicBool,
    pub chip_name: &'static str,
    /// Phase 1b board parts, when --cosim-board loaded any.
    pub parts: Option<crate::parts::SharedRouter>,
    /// Slice 2 channel routing (UART/SPI queues), same board.
    pub channels: Option<crate::parts::channels::PartBoard>,
    /// Panel-part render bands waiting for `part display
    /// render` polls (one band per poll, GUI contract).
    pub panel_render_queue: Mutex<VecDeque<Vec<u8>>>,
    /// Chip GPIO output/enable masks from the board callback,
    /// so part_on_pins sees driven levels (a watchdog's WDI),
    /// not only input levels.
    pub pin_output: AtomicU64,
    pub pin_enable: AtomicU64,
}

impl BridgeState {
    pub fn new(chip_name: &'static str) -> Self {
        BridgeState {
            tap: FrameTap::new(),
            dsi: DsiTap::new(),
            clock_ms: AtomicU64::new(0),
            touch_queue: Mutex::new(Vec::new()),
            touch_state: Mutex::new((false, 0, 0)),
            reset_requested: AtomicBool::new(false),
            chip_name,
            parts: None,
            channels: None,
            panel_render_queue: Mutex::new(VecDeque::new()),
            pin_output: AtomicU64::new(0),
            pin_enable: AtomicU64::new(0),
        }
    }

    pub fn queue_touch(&self, ev: TouchEvent) {
        {
            let mut st = self.touch_state.lock_poison();
            match ev {
                TouchEvent::Down(x, y) | TouchEvent::Tap(x, y) => *st = (true, x, y),
                TouchEvent::Move(x, y) => *st = (st.0, x, y),
                TouchEvent::Up => st.0 = false,
            }
        }
        // Bounded (audit high 7 class): a control client
        // flooding touch lines cannot grow this without
        // limit; the oldest events drop, the latest position
        // is what matters.
        let mut queue = self.touch_queue.lock_poison();
        if queue.len() >= 4096 {
            let excess = queue.len() - 4095;
            queue.drain(..excess);
        }
        queue.push(ev);
    }

    pub fn take_touch(&self) -> Vec<TouchEvent> {
        std::mem::take(&mut *self.touch_queue.lock_poison())
    }

    /// Whole pin-level word for part_on_pins: input levels,
    /// overridden by enabled chip outputs (released = high in
    /// the input word already).
    pub fn pin_levels(&self, input: u64) -> u64 {
        let enable = self.pin_enable.load(Ordering::SeqCst);
        let output = self.pin_output.load(Ordering::SeqCst);
        (input & !enable) | (output & enable)
    }

    pub fn clock_ms(&self) -> u64 {
        self.clock_ms.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd() -> DsiQueued {
        DsiQueued::Command {
            dt: 0x39,
            data: vec![1],
        }
    }

    #[test]
    fn wait_event_returns_queued_event() {
        let tap = DsiTap::new();
        let consumer = tap.claim_consumer();
        tap.push(cmd());
        let (wait, _) = tap.wait_event(consumer, tap.wake_gen());
        assert!(matches!(wait, DsiWait::Event(DsiQueued::Command { .. })));
        assert_eq!(tap.commands.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn new_claim_supersedes_previous_consumer() {
        // Audit M1: the old writer must not steal queued events.
        let tap = DsiTap::new();
        let first = tap.claim_consumer();
        let second = tap.claim_consumer();
        tap.push(cmd());
        let (wait, _) = tap.wait_event(first, tap.wake_gen());
        assert!(matches!(wait, DsiWait::Superseded));
        // The event is still there for the active consumer.
        assert!(tap.pop_for(first).is_none());
        let (wait, _) = tap.wait_event(second, tap.wake_gen());
        assert!(matches!(wait, DsiWait::Event(_)));
    }

    #[test]
    fn reset_clears_queue_and_advances_generation() {
        // Audit H5: generation advances even on an empty queue.
        let tap = DsiTap::new();
        let consumer = tap.claim_consumer();
        assert_eq!(tap.reset_gen(), 0);
        tap.push(cmd());
        tap.reset();
        assert_eq!(tap.reset_gen(), 1);
        assert!(tap.pop_for(consumer).is_none());
        tap.reset();
        assert_eq!(tap.reset_gen(), 2);
        // The reset wake-up is observable without blocking.
        let (wait, gen) = tap.wait_event(consumer, 0);
        assert!(matches!(wait, DsiWait::Woken));
        assert_eq!(gen, tap.wake_gen());
    }

    #[test]
    fn touch_queue_bounded() {
        let state = BridgeState::new("esp32s3");
        for i in 0..10_000u16 {
            state.queue_touch(TouchEvent::Move(i, i));
        }
        let taken = state.take_touch();
        assert_eq!(taken.len(), 4096);
        assert!(matches!(taken.last(), Some(TouchEvent::Move(9999, 9999))));
    }

    #[test]
    fn bare_wake_is_observable() {
        let tap = DsiTap::new();
        let consumer = tap.claim_consumer();
        let seen = tap.wake_gen();
        tap.wake();
        let (wait, gen) = tap.wait_event(consumer, seen);
        assert!(matches!(wait, DsiWait::Woken));
        assert_eq!(gen, seen + 1);
    }
}
