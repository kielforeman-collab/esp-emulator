//! State shared between the emulator thread and the TCP servers.

use crate::frame::FrameTap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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

/// DSI frame/command tap shared with the cosim server. Bounded:
/// if no consumer is registered (or it falls behind), oldest frames
/// drop — a panel consumer wants the latest frame, not a backlog.
pub struct DsiTap {
    pub queue: Mutex<VecDeque<DsiQueued>>,
    pub frames: AtomicU64,
    pub commands: AtomicU64,
    pub dropped: AtomicU64,
}

impl DsiTap {
    fn new() -> Self {
        DsiTap {
            queue: Mutex::new(VecDeque::new()),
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
        let mut q = self.queue.lock().unwrap();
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
    }
    pub fn pop(&self) -> Option<DsiQueued> {
        self.queue.lock().unwrap().pop_front()
    }
    pub fn reset(&self) {
        self.queue.lock().unwrap().clear();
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
        }
    }

    pub fn queue_touch(&self, ev: TouchEvent) {
        {
            let mut st = self.touch_state.lock().unwrap();
            match ev {
                TouchEvent::Down(x, y) | TouchEvent::Tap(x, y) => *st = (true, x, y),
                TouchEvent::Move(x, y) => *st = (st.0, x, y),
                TouchEvent::Up => st.0 = false,
            }
        }
        self.touch_queue.lock().unwrap().push(ev);
    }

    pub fn take_touch(&self) -> Vec<TouchEvent> {
        std::mem::take(&mut *self.touch_queue.lock().unwrap())
    }

    pub fn clock_ms(&self) -> u64 {
        self.clock_ms.load(Ordering::SeqCst)
    }
}
