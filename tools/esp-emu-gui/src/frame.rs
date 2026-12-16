//! Shared framebuffer between the cosim IO thread and the GUI thread.
//!
//! The IO thread publishes a complete frame (an `Arc<Frame>`) and bumps
//! a generation counter; the GUI thread presents only when the
//! generation has moved. The present path holds no lock while
//! rendering — it clones the `Arc` under a brief mutex, then renders
//! from the clone.

use std::sync::{Arc, Mutex};

/// Geometry the GUI will allocate for (audit medium 20):
/// nonzero, each axis at most 8192, at most 16 Mpx (the
/// bridge's 32 MiB RGB565 panel cap), checked products.
/// Guest/board/wire geometry outside this is refused, never
/// truncated or allocated from.
pub fn valid_geometry(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && (width as u64) * (height as u64) <= 16_000_000
}

/// RGBA byte length for valid geometry.
pub fn rgba_len(width: u32, height: u32) -> Option<usize> {
    if !valid_geometry(width, height) {
        return None;
    }
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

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
        // Implausible geometry falls back to a small blank
        // rather than allocating from it (audit medium 20);
        // callers that parse wire geometry refuse earlier
        // and log, this is the last gate.
        let (width, height) = if valid_geometry(width, height) {
            (width, height)
        } else {
            (2, 2)
        };
        Self {
            width,
            height,
            rgba: vec![0u8; rgba_len(width, height).unwrap_or(16)],
            content: false,
        }
    }
}

/// Frame, generation, and blank marker as one locked unit
/// (audit M1): publishing the frame and bumping the generation
/// as separate steps let a concurrent `get()` pair a new frame
/// with the old generation (frame skipped, counted coalesced)
/// or an old frame with the new generation (stale frame
/// presented and counted). Holding all three under one mutex
/// makes every `get()` a consistent snapshot.
struct SharedInner {
    frame: Arc<Frame>,
    generation: u64,
    /// Generation of the most recently published blank
    /// (`content=false`) frame, or 0 if none was ever published.
    /// A blank is published on geometry change and bumps the
    /// generation like a content frame, so a content present that
    /// skips over a blank generation must not count it as a
    /// coalesced (lost) content frame — see app.rs.
    blank_gen: u64,
}

/// Triple-buffered handoff: the IO thread swaps in a fresh `Arc<Frame>`
/// on each completed guest frame; the GUI thread reads the latest one.
///
/// Locks here (and in chrome.rs / control.rs) recover from
/// poisoning with `into_inner()` instead of `unwrap()` (audit
/// L1): no holder panics while holding these locks today, but if
/// one ever did, the frame/console handoff should degrade to
/// possibly-stale data, not take down the IO or GUI thread.
pub struct SharedFrame {
    inner: Mutex<SharedInner>,
}

impl SharedFrame {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            inner: Mutex::new(SharedInner {
                frame: Arc::new(Frame::blank(width, height)),
                generation: 0,
                blank_gen: 0,
            }),
        }
    }

    /// Publish a completed frame. Bumps the generation counter,
    /// atomically with the frame swap (same lock hold).
    pub fn publish(&self, frame: Arc<Frame>) {
        let is_blank = !frame.content;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.frame = frame;
        inner.generation += 1;
        if is_blank {
            inner.blank_gen = inner.generation;
        }
    }

    /// Latest frame plus its generation, as one snapshot.
    pub fn get(&self) -> (Arc<Frame>, u64) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.frame.clone(), inner.generation)
    }

    pub fn generation(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
    }

    /// Generation of the most recently published blank frame
    /// (0 = none published yet).
    pub fn blank_gen(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .blank_gen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implausible_geometry_never_allocates() {
        assert!(valid_geometry(1280, 800));
        assert!(!valid_geometry(0, 800));
        assert!(!valid_geometry(u32::MAX, u32::MAX));
        assert!(!valid_geometry(8192, 8192));
        assert_eq!(rgba_len(u32::MAX, 2), None);
        let f = Frame::blank(u32::MAX, u32::MAX);
        assert_eq!((f.width, f.height, f.rgba.len()), (2, 2, 16));
    }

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

    #[test]
    fn get_never_pairs_frame_with_wrong_generation() {
        // Audit M1: each published frame encodes its own publish
        // sequence in rgba[0]; the generation returned with it
        // must equal that sequence. The old publish/get split
        // the swap and the bump across the lock boundary, so a
        // racing get() could see frame N with generation N-1
        // (or N+1).
        let shared = Arc::new(SharedFrame::new(4, 4));
        let publisher = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                for seq in 1..=200u8 {
                    let mut f = Frame::blank(4, 4);
                    f.content = true;
                    f.rgba[0] = seq;
                    shared.publish(Arc::new(f));
                }
            })
        };
        let reader = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                for _ in 0..2000 {
                    let (f, gen) = shared.get();
                    if gen > 0 {
                        assert_eq!(f.rgba[0] as u64, gen);
                    }
                }
            })
        };
        publisher.join().unwrap();
        reader.join().unwrap();
        let (f, gen) = shared.get();
        assert_eq!(gen, 200);
        assert_eq!(f.rgba[0], 200);
    }

    #[test]
    fn poisoned_lock_still_publishes_and_reads() {
        // Audit L1: a panic while holding the lock must not take
        // down every later publish/get.
        let shared = SharedFrame::new(4, 4);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = shared.inner.lock().unwrap();
            panic!("poison the lock");
        }));
        let mut f = Frame::blank(4, 4);
        f.content = true;
        shared.publish(Arc::new(f));
        let (frame, gen) = shared.get();
        assert!(frame.content);
        assert_eq!(gen, 1);
        assert_eq!(shared.generation(), 1);
        assert_eq!(shared.blank_gen(), 0);
    }
}
