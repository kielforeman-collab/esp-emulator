//! State shared between the emulator thread and the TCP servers.

use crate::frame::FrameTap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy)]
pub enum TouchEvent {
    Down(u16, u16),
    Move(u16, u16),
    Up,
    Tap(u16, u16),
}

pub struct BridgeState {
    pub tap: FrameTap,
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
