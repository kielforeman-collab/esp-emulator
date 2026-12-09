//! Shared framebuffer between the cosim IO thread and the GUI thread.
//!
//! The IO thread publishes a complete frame (an `Arc<Frame>`) and bumps
//! a generation counter; the GUI thread presents only when the
//! generation has moved. The present path holds no lock while
//! rendering — it clones the `Arc` under a brief mutex, then renders
//! from the clone.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// One complete guest frame, RGBA8, row-major.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, RGBA8.
    pub rgba: Vec<u8>,
    /// True when this frame holds completed guest content (a finished
    /// `DpiRows` frame). False for the blank frames published on
    /// startup / geometry change, which the GUI still renders (so the
    /// window is not black) but does not count as a presented guest
    /// frame — otherwise `presents` would exceed `frames received`
    /// by the blank count.
    pub content: bool,
}

impl Frame {
    pub fn blank(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            rgba: vec![0u8; (width * height * 4) as usize],
            content: false,
        }
    }
}

/// Triple-buffered handoff: the IO thread swaps in a fresh `Arc<Frame>`
/// on each completed guest frame; the GUI thread reads the latest one.
pub struct SharedFrame {
    inner: Mutex<Arc<Frame>>,
    generation: AtomicU64,
    /// Generation of the most recently published blank
    /// (`content=false`) frame, or 0 if none was ever published.
    /// A blank is published on geometry change and bumps the
    /// generation like a content frame, so a content present that
    /// skips over a blank generation must not count it as a
    /// coalesced (lost) content frame — see main.rs.
    blank_gen: AtomicU64,
}

impl SharedFrame {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            inner: Mutex::new(Arc::new(Frame::blank(width, height))),
            generation: AtomicU64::new(0),
            blank_gen: AtomicU64::new(0),
        }
    }

    /// Publish a completed frame. Bumps the generation counter.
    pub fn publish(&self, frame: Arc<Frame>) {
        let is_blank = !frame.content;
        *self.inner.lock().unwrap() = frame;
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if is_blank {
            self.blank_gen.store(gen, Ordering::SeqCst);
        }
    }

    /// Latest frame plus its generation.
    pub fn get(&self) -> (Arc<Frame>, u64) {
        let frame = self.inner.lock().unwrap().clone();
        (frame, self.generation.load(Ordering::SeqCst))
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Generation of the most recently published blank frame
    /// (0 = none published yet).
    pub fn blank_gen(&self) -> u64 {
        self.blank_gen.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_gen_tracks_blank_publishes() {
        let shared = SharedFrame::new(1280, 800);
        assert_eq!(shared.blank_gen(), 0);
        let mut content = Frame::blank(1280, 800);
        content.content = true;
        shared.publish(Arc::new(content));
        assert_eq!(shared.generation(), 1);
        assert_eq!(shared.blank_gen(), 0);
        shared.publish(Arc::new(Frame::blank(1280, 800)));
        assert_eq!(shared.generation(), 2);
        assert_eq!(shared.blank_gen(), 2);
        let mut content2 = Frame::blank(1280, 800);
        content2.content = true;
        shared.publish(Arc::new(content2));
        assert_eq!(shared.generation(), 3);
        // A later content publish does not move the blank marker.
        assert_eq!(shared.blank_gen(), 2);
    }
}
