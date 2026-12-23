//! Deterministic test doubles for capture and input backends.

use std::sync::{Arc, Mutex};

use rd_protocol::input::PointerButton;

use crate::capture::{CaptureBackend, FrameSource};
use crate::input::InputBackend;

#[derive(Debug, Clone, PartialEq)]
pub enum RecordedEvent {
    /// Absolute pixel inside the capture region (virtual-desktop physical px).
    Move(i32, i32),
    Button(PointerButton, bool),
    /// (delta_y notches, delta_x notches)
    Wheel(i32, i32),
    /// (virtual key, extended, down)
    Key(u16, bool, bool),
    Text(String),
}

/// Input backend that records every event instead of calling SendInput.
#[derive(Clone)]
pub struct FakeInput {
    pub events: Arc<Mutex<Vec<RecordedEvent>>>,
}

impl Default for FakeInput {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeInput {
    pub fn new() -> Self {
        FakeInput {
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn take(&self) -> Vec<RecordedEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl InputBackend for FakeInput {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn mouse_move_abs(&mut self, px: i32, py: i32) -> Result<(), String> {
        self.events.lock().unwrap().push(RecordedEvent::Move(px, py));
        Ok(())
    }

    fn mouse_button(&mut self, button: PointerButton, down: bool) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Button(button, down));
        Ok(())
    }

    fn mouse_wheel(&mut self, delta_y_notches: i32, delta_x_notches: i32) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Wheel(delta_y_notches, delta_x_notches));
        Ok(())
    }

    fn key_event(&mut self, vk: u16, extended: bool, down: bool) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Key(vk, extended, down));
        Ok(())
    }

    fn text_batch(&mut self, text: &str) -> Result<(), String> {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Text(text.to_string()));
        Ok(())
    }
}

/// Capture backend that produces synthetic frames with distinct first bytes so frame
/// sequencing can be asserted. Each `capture()` returns a new generation unless
/// `static_frames` is set (then it always reports `Unchanged` after the first frame).
/// `set_target` scales output dims with the same `fit_long_edge` rule as GDI capture.
pub struct FakeCapture {
    pub width: u32,
    pub height: u32,
    pub static_frames: bool,
    target_long_edge: u16,
    calls: u32,
    have_frame: bool,
}

impl FakeCapture {
    pub fn new(width: u32, height: u32) -> Self {
        FakeCapture {
            width,
            height,
            static_frames: false,
            target_long_edge: 1920,
            calls: 0,
            have_frame: false,
        }
    }

    pub fn static_frames(mut self) -> Self {
        self.static_frames = true;
        self
    }

    pub fn calls(&self) -> u32 {
        self.calls
    }
}

impl CaptureBackend for FakeCapture {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn source_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn output_size(&self) -> (u32, u32) {
        crate::capture::fit_long_edge(self.width, self.height, self.target_long_edge)
    }

    fn set_target(&mut self, long_edge: u16) -> Result<(), String> {
        self.target_long_edge = long_edge;
        Ok(())
    }

    fn capture(&mut self) -> Result<FrameSource, String> {
        self.calls += 1;
        if self.static_frames && self.have_frame {
            return Ok(FrameSource::Unchanged);
        }
        self.have_frame = true;
        let (w, h) = self.output_size();
        let px = (w as usize) * (h as usize);
        let mut bgra = vec![0u8; px * 4];
        // Gradient + generation marker so JPEG sizes stay stable and pixels differ.
        let gen = (self.calls % 250) as u8;
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) as usize) * 4;
                bgra[i] = ((x * 3 + y) % 256) as u8;
                bgra[i + 1] = ((y * 5 + gen as u32) % 256) as u8;
                bgra[i + 2] = ((x ^ y) % 256) as u8;
                bgra[i + 3] = 255;
            }
        }
        Ok(FrameSource::Fresh {
            width: w,
            height: h,
            bgra,
        })
    }
}
