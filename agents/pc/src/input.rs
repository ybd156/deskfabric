//! Input injection: protocol actions → physical pixels → Win32 `SendInput`.
//!
//! The executor is backend-agnostic (`InputBackend`), which lets unit tests assert the
//! exact event sequence (pixel targets, VK codes, extended flags) without touching the
//! real cursor; `SendInputBackend` is the production implementation.

use std::time::Duration;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, VIRTUAL_KEY,
};

use rd_protocol::input::{InputAction, KeyAction, PointerButton};

use crate::display::{normalize_to_px, to_absolute, ScreenMetrics};

pub const VK_RETURN: u16 = 0x0D;
pub const VK_TAB: u16 = 0x09;
pub const VK_SPACE: u16 = 0x20;

/// One wheel notch in `mouseData` units.
pub const WHEEL_DELTA: i32 = 120;

/// Error mapped onto protocol error codes (`UNSUPPORTED_ACTION` / `ACTION_FAILED`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    Unsupported(String),
    Failed(String),
}

impl InputError {
    pub fn code(&self) -> &'static str {
        match self {
            InputError::Unsupported(_) => "UNSUPPORTED_ACTION",
            InputError::Failed(_) => "ACTION_FAILED",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            InputError::Unsupported(m) | InputError::Failed(m) => m,
        }
    }
}

/// Protocol `key.code` → (virtual key, extended-key flag).
///
/// Follows PROTOCOL.md §6.2 Windows column: `Dpad*` map to arrow keys, `DpadCenter`/`Enter`
/// to VK_RETURN, `Back`/`Escape` to VK_ESCAPE, `Home` to VK_HOME, `Menu` to VK_APPS.
pub fn vk_for_code(code: &str) -> Option<(u16, bool)> {
    let v = match code {
        "Enter" | "DpadCenter" => (VK_RETURN, false),
        "Escape" | "Back" => (0x1B, false),
        "Tab" => (VK_TAB, false),
        "Backspace" => (0x08, false),
        "Space" => (VK_SPACE, false),
        "Delete" => (0x2E, true),
        "Insert" => (0x2D, true),
        "Home" => (0x24, true),
        "End" => (0x23, true),
        "PageUp" => (0x21, true),
        "PageDown" => (0x22, true),
        "ArrowUp" | "DpadUp" => (0x26, true),
        "ArrowDown" | "DpadDown" => (0x28, true),
        "ArrowLeft" | "DpadLeft" => (0x25, true),
        "ArrowRight" | "DpadRight" => (0x27, true),
        "Menu" => (0x5D, true),
        "ShiftLeft" => (0xA0, false),
        "ShiftRight" => (0xA1, false),
        "ControlLeft" => (0xA2, false),
        "ControlRight" => (0xA3, true),
        "AltLeft" => (0xA4, false),
        "AltRight" => (0xA5, true),
        "MetaLeft" => (0x5B, true),
        "MetaRight" => (0x5C, true),
        // Desktop key codes (protocol v1.7): letters, digits and OEM punctuation.
        "Minus" => (0xBD, false),
        "Equal" => (0xBB, false),
        "BracketLeft" => (0xDB, false),
        "BracketRight" => (0xDD, false),
        "Backslash" => (0xDC, false),
        "Semicolon" => (0xBA, false),
        "Quote" => (0xDE, false),
        "Backquote" => (0xC0, false),
        "Comma" => (0xBC, false),
        "Period" => (0xBE, false),
        "Slash" => (0xBF, false),
        _ => {
            if let Some(ch) = code.strip_prefix("Key").and_then(|s| s.as_bytes().first().copied()) {
                if code.len() == 4 && (b'A'..=b'Z').contains(&ch) {
                    return Some((0x41 + (ch - b'A') as u16, false));
                }
            }
            if let Some(d) = code.strip_prefix("Digit").and_then(|s| s.as_bytes().first().copied()) {
                if code.len() == 6 && (b'0'..=b'9').contains(&d) {
                    return Some((0x30 + (d - b'0') as u16, false));
                }
            }
            if let Some(n) = code.strip_prefix('F').and_then(|s| s.parse::<u16>().ok()) {
                if (1..=12).contains(&n) {
                    return Some((0x6F + n, false)); // F1 = 0x70 .. F12 = 0x7B
                }
            }
            return None;
        }
    };
    Some(v)
}

/// Low-level injection backend. Coordinates are physical pixels in virtual-desktop space.
pub trait InputBackend: Send {
    fn name(&self) -> &'static str;
    /// Absolute move to pixel (px, py) of the virtual desktop.
    fn mouse_move_abs(&mut self, px: i32, py: i32) -> Result<(), String>;
    fn mouse_button(&mut self, button: PointerButton, down: bool) -> Result<(), String>;
    /// One call = one SendInput batch; deltas are in notches (`delta_y > 0` = down).
    fn mouse_wheel(&mut self, delta_y_notches: i32, delta_x_notches: i32) -> Result<(), String>;
    fn key_event(&mut self, vk: u16, extended: bool, down: bool) -> Result<(), String>;
    /// Whole text in one SendInput batch (so Shift/Ctrl state cannot leak in between).
    fn text_batch(&mut self, text: &str) -> Result<(), String>;
}

/// Translates protocol `InputAction`s into backend calls.
#[derive(Clone)]
pub struct InputExecutor {
    metrics: ScreenMetrics,
}

impl InputExecutor {
    pub fn new(metrics: ScreenMetrics) -> Self {
        InputExecutor { metrics }
    }

    pub fn metrics(&self) -> ScreenMetrics {
        self.metrics
    }

    /// Normalised `[0,1]` → pixel inside the captured (primary) region.
    pub fn target_px(&self, nx: f64, ny: f64) -> (i32, i32) {
        normalize_to_px(
            nx,
            ny,
            self.metrics.primary_width,
            self.metrics.primary_height,
        )
    }

    async fn move_pointer(
        &self,
        backend: &mut dyn InputBackend,
        nx: f64,
        ny: f64,
    ) -> Result<(i32, i32), InputError> {
        let (px, py) = self.target_px(nx, ny);
        backend.mouse_move_abs(px, py).map_err(InputError::Failed)?;
        Ok((px, py))
    }

    /// Execute one validated protocol action. Never panics on bad data.
    pub async fn execute(
        &mut self,
        backend: &mut dyn InputBackend,
        action: &InputAction,
    ) -> Result<(), InputError> {
        match action {
            InputAction::PointerMove { x, y } => {
                self.move_pointer(backend, *x, *y).await?;
            }
            InputAction::PointerClick { x, y, button, count } => {
                self.move_pointer(backend, *x, *y).await?;
                let n = (*count).clamp(1, 2);
                for i in 0..n {
                    backend
                        .mouse_button(*button, true)
                        .map_err(InputError::Failed)?;
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    backend
                        .mouse_button(*button, false)
                        .map_err(InputError::Failed)?;
                    if i + 1 < n {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                }
            }
            InputAction::PointerDown { x, y, button } => {
                self.move_pointer(backend, *x, *y).await?;
                backend
                    .mouse_button(*button, true)
                    .map_err(InputError::Failed)?;
            }
            InputAction::PointerUp { x, y, button } => {
                self.move_pointer(backend, *x, *y).await?;
                backend
                    .mouse_button(*button, false)
                    .map_err(InputError::Failed)?;
            }
            InputAction::PointerScroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.move_pointer(backend, *x, *y).await?;
                backend
                    .mouse_wheel(*delta_y, *delta_x)
                    .map_err(InputError::Failed)?;
            }
            InputAction::PointerDrag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
            } => {
                let dur = (*duration_ms).clamp(50, 3000);
                self.move_pointer(backend, *from_x, *from_y).await?;
                backend
                    .mouse_button(PointerButton::Left, true)
                    .map_err(InputError::Failed)?;
                let steps = (dur / 15).clamp(2, 60);
                let step_ms = (dur / steps).max(1);
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let nx = from_x + (to_x - from_x) * t;
                    let ny = from_y + (to_y - from_y) * t;
                    let (px, py) = self.target_px(nx, ny);
                    backend.mouse_move_abs(px, py).map_err(InputError::Failed)?;
                    if i < steps {
                        tokio::time::sleep(Duration::from_millis(step_ms as u64)).await;
                    }
                }
                // Land exactly on the requested end pixel before releasing.
                self.move_pointer(backend, *to_x, *to_y).await?;
                backend
                    .mouse_button(PointerButton::Left, false)
                    .map_err(InputError::Failed)?;
            }
            InputAction::Key {
                code,
                action,
                modifiers,
            } => {
                let (vk, ext) = vk_for_code(code)
                    .ok_or_else(|| InputError::Unsupported(format!("unknown key code: {code}")))?;
                let mut mods: Vec<(u16, bool)> = Vec::with_capacity(modifiers.len());
                for m in modifiers {
                    let (mv, me) = vk_for_code(m)
                        .ok_or_else(|| InputError::Unsupported(format!("unknown modifier: {m}")))?;
                    mods.push((mv, me));
                }
                match action {
                    KeyAction::Press => {
                        for (mv, me) in &mods {
                            backend.key_event(*mv, *me, true).map_err(InputError::Failed)?;
                        }
                        backend.key_event(vk, ext, true).map_err(InputError::Failed)?;
                        backend.key_event(vk, ext, false).map_err(InputError::Failed)?;
                        for (mv, me) in mods.iter().rev() {
                            backend.key_event(*mv, *me, false).map_err(InputError::Failed)?;
                        }
                    }
                    KeyAction::Down => {
                        for (mv, me) in &mods {
                            backend.key_event(*mv, *me, true).map_err(InputError::Failed)?;
                        }
                        backend.key_event(vk, ext, true).map_err(InputError::Failed)?;
                    }
                    KeyAction::Up => {
                        backend.key_event(vk, ext, false).map_err(InputError::Failed)?;
                        for (mv, me) in mods.iter().rev() {
                            backend.key_event(*mv, *me, false).map_err(InputError::Failed)?;
                        }
                    }
                }
            }
            InputAction::Text { text } => {
                backend.text_batch(text).map_err(InputError::Failed)?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Win32 SendInput backend
// ---------------------------------------------------------------------------

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_input(vk: u16, extended: bool, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_input(unit: u16, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(format!(
            "SendInput sent {}/{} inputs: {}",
            sent,
            inputs.len(),
            std::io::Error::last_os_error()
        ))
    }
}

/// Production backend using Win32 `SendInput` (mouse + keyboard, absolute moves).
pub struct SendInputBackend {
    metrics: ScreenMetrics,
}

impl SendInputBackend {
    pub fn new(metrics: ScreenMetrics) -> Self {
        SendInputBackend { metrics }
    }
}

impl InputBackend for SendInputBackend {
    fn name(&self) -> &'static str {
        "sendinput"
    }

    fn mouse_move_abs(&mut self, px: i32, py: i32) -> Result<(), String> {
        let (ax, ay) = to_absolute(px, py, &self.metrics);
        send_inputs(&[mouse_input(
            ax,
            ay,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )])
    }

    fn mouse_button(&mut self, button: PointerButton, down: bool) -> Result<(), String> {
        let flag = match (button, down) {
            (PointerButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (PointerButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (PointerButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (PointerButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (PointerButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (PointerButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        send_inputs(&[mouse_input(0, 0, 0, flag)])
    }

    fn mouse_wheel(&mut self, delta_y_notches: i32, delta_x_notches: i32) -> Result<(), String> {
        let mut batch = Vec::with_capacity(2);
        if delta_y_notches != 0 {
            // Protocol: delta_y > 0 = scroll down; Win32: positive wheel = away/up.
            let data = ((-delta_y_notches) * WHEEL_DELTA) as u32;
            batch.push(mouse_input(0, 0, data, MOUSEEVENTF_WHEEL));
        }
        if delta_x_notches != 0 {
            let data = (delta_x_notches * WHEEL_DELTA) as u32;
            batch.push(mouse_input(0, 0, data, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&batch)
    }

    fn key_event(&mut self, vk: u16, extended: bool, down: bool) -> Result<(), String> {
        send_inputs(&[key_input(vk, extended, down)])
    }

    fn text_batch(&mut self, text: &str) -> Result<(), String> {
        let mut batch: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
        let mut buf = [0u16; 2];
        for ch in text.chars() {
            match ch {
                '\n' => {
                    batch.push(key_input(VK_RETURN, false, true));
                    batch.push(key_input(VK_RETURN, false, false));
                }
                '\t' => {
                    batch.push(key_input(VK_TAB, false, true));
                    batch.push(key_input(VK_TAB, false, false));
                }
                '\r' => {}
                _ => {
                    for unit in ch.encode_utf16(&mut buf) {
                        batch.push(unicode_input(*unit, true));
                        batch.push(unicode_input(*unit, false));
                    }
                }
            }
        }
        send_inputs(&batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeInput, RecordedEvent};

    fn exec() -> InputExecutor {
        InputExecutor::new(ScreenMetrics::fake(960, 540))
    }

    fn action(v: serde_json::Value) -> InputAction {
        serde_json::from_value(v).expect("valid action json")
    }

    #[tokio::test]
    async fn click_moves_then_presses() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.click","x":0.5,"y":0.5})),
        )
        .await
        .unwrap();
        assert_eq!(
            fake.take(),
            vec![
                RecordedEvent::Move(480, 270),
                RecordedEvent::Button(PointerButton::Left, true),
                RecordedEvent::Button(PointerButton::Left, false),
            ]
        );
    }

    #[tokio::test]
    async fn double_and_right_click() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.click","x":1.0,"y":1.0,"button":"right","count":2})),
        )
        .await
        .unwrap();
        let ev = fake.take();
        assert_eq!(ev[0], RecordedEvent::Move(959, 539));
        assert_eq!(
            &ev[1..],
            &[
                RecordedEvent::Button(PointerButton::Right, true),
                RecordedEvent::Button(PointerButton::Right, false),
                RecordedEvent::Button(PointerButton::Right, true),
                RecordedEvent::Button(PointerButton::Right, false),
            ]
        );
    }

    #[tokio::test]
    async fn move_down_up_scroll() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.move","x":0.25,"y":0.75})),
        )
        .await
        .unwrap();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.down","x":0.25,"y":0.75,"button":"middle"})),
        )
        .await
        .unwrap();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.up","x":0.25,"y":0.75,"button":"middle"})),
        )
        .await
        .unwrap();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.scroll","x":0.1,"y":0.2,"delta_y":3,"delta_x":-1})),
        )
        .await
        .unwrap();
        let ev = fake.take();
        assert_eq!(
            ev,
            vec![
                RecordedEvent::Move(240, 405),
                RecordedEvent::Move(240, 405),
                RecordedEvent::Button(PointerButton::Middle, true),
                RecordedEvent::Move(240, 405),
                RecordedEvent::Button(PointerButton::Middle, false),
                RecordedEvent::Move(96, 108),
                RecordedEvent::Wheel(3, -1),
            ]
        );
    }

    #[tokio::test]
    async fn drag_moves_through_steps_and_releases() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"pointer.drag","from_x":0.0,"from_y":0.0,"to_x":1.0,"to_y":1.0,"duration_ms":60})),
        )
        .await
        .unwrap();
        let ev = fake.take();
        assert_eq!(ev.first(), Some(&RecordedEvent::Move(0, 0)));
        assert_eq!(ev[1], RecordedEvent::Button(PointerButton::Left, true));
        assert_eq!(ev.last(), Some(&RecordedEvent::Button(PointerButton::Left, false)));
        // The end pixel is reached before the release.
        assert_eq!(ev[ev.len() - 2], RecordedEvent::Move(959, 539));
        let moves = ev
            .iter()
            .filter(|e| matches!(e, RecordedEvent::Move(_, _)))
            .count();
        assert!(moves >= 4, "moves={moves}");
    }

    #[tokio::test]
    async fn key_press_with_modifier_wraps_in_order() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"key","code":"Enter","modifiers":["ControlLeft"]})),
        )
        .await
        .unwrap();
        assert_eq!(
            fake.take(),
            vec![
                RecordedEvent::Key(0xA2, false, true),
                RecordedEvent::Key(0x0D, false, true),
                RecordedEvent::Key(0x0D, false, false),
                RecordedEvent::Key(0xA2, false, false),
            ]
        );
    }

    #[tokio::test]
    async fn key_down_up_and_extended_codes() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"key","code":"DpadUp","action":"down"})),
        )
        .await
        .unwrap();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"key","code":"DpadUp","action":"up"})),
        )
        .await
        .unwrap();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"key","code":"Menu"})),
        )
        .await
        .unwrap();
        assert_eq!(
            fake.take(),
            vec![
                RecordedEvent::Key(0x26, true, true),
                RecordedEvent::Key(0x26, true, false),
                RecordedEvent::Key(0x5D, true, true),
                RecordedEvent::Key(0x5D, true, false),
            ]
        );
    }

    #[tokio::test]
    async fn text_and_unknown_key() {
        let mut ex = exec();
        let mut fake = FakeInput::new();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"text","text":"héllo\n"})),
        )
        .await
        .unwrap();
        assert_eq!(fake.take(), vec![RecordedEvent::Text("héllo\n".into())]);

        let err = ex
            .execute(
                &mut fake,
                &action(serde_json::json!({"kind":"key","code":"Key1"})),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "UNSUPPORTED_ACTION");
        // Desktop key codes (v1.7) execute as plain non-extended down/up.
        fake.take();
        ex.execute(
            &mut fake,
            &action(serde_json::json!({"kind":"key","code":"KeyC","modifiers":["ControlLeft"]})),
        )
        .await
        .unwrap();
        assert_eq!(
            fake.take(),
            vec![
                RecordedEvent::Key(0xA2, false, true),
                RecordedEvent::Key(0x43, false, true),
                RecordedEvent::Key(0x43, false, false),
                RecordedEvent::Key(0xA2, false, false),
            ]
        );
        let err2 = ex
            .execute(
                &mut fake,
                &action(serde_json::json!({"kind":"key","code":"Enter","modifiers":["Super"]})),
            )
            .await
            .unwrap_err();
        assert_eq!(err2.code(), "UNSUPPORTED_ACTION");
    }

    #[test]
    fn vk_table_matches_protocol() {
        assert_eq!(vk_for_code("Enter"), Some((0x0D, false)));
        assert_eq!(vk_for_code("DpadCenter"), Some((0x0D, false)));
        assert_eq!(vk_for_code("Escape"), Some((0x1B, false)));
        assert_eq!(vk_for_code("Back"), Some((0x1B, false)));
        assert_eq!(vk_for_code("Home"), Some((0x24, true)));
        assert_eq!(vk_for_code("Menu"), Some((0x5D, true)));
        assert_eq!(vk_for_code("ArrowLeft"), Some((0x25, true)));
        assert_eq!(vk_for_code("DpadLeft"), Some((0x25, true)));
        assert_eq!(vk_for_code("PageDown"), Some((0x22, true)));
        assert_eq!(vk_for_code("F1"), Some((0x70, false)));
        assert_eq!(vk_for_code("F12"), Some((0x7B, false)));
        assert_eq!(vk_for_code("F13"), None);
        assert_eq!(vk_for_code("MetaRight"), Some((0x5C, true)));
        assert_eq!(vk_for_code("ShiftLeft"), Some((0xA0, false)));
        assert_eq!(vk_for_code("KeyA"), Some((0x41, false)));
        assert_eq!(vk_for_code("KeyZ"), Some((0x5A, false)));
        assert_eq!(vk_for_code("Digit0"), Some((0x30, false)));
        assert_eq!(vk_for_code("Digit9"), Some((0x39, false)));
        assert_eq!(vk_for_code("Minus"), Some((0xBD, false)));
        assert_eq!(vk_for_code("Equal"), Some((0xBB, false)));
        assert_eq!(vk_for_code("BracketLeft"), Some((0xDB, false)));
        assert_eq!(vk_for_code("BracketRight"), Some((0xDD, false)));
        assert_eq!(vk_for_code("Backslash"), Some((0xDC, false)));
        assert_eq!(vk_for_code("Semicolon"), Some((0xBA, false)));
        assert_eq!(vk_for_code("Quote"), Some((0xDE, false)));
        assert_eq!(vk_for_code("Backquote"), Some((0xC0, false)));
        assert_eq!(vk_for_code("Comma"), Some((0xBC, false)));
        assert_eq!(vk_for_code("Period"), Some((0xBE, false)));
        assert_eq!(vk_for_code("Slash"), Some((0xBF, false)));
        assert_eq!(vk_for_code("KeyAA"), None);
        assert_eq!(vk_for_code("Digit10"), None);
        assert_eq!(vk_for_code("Key1"), None);
        assert_eq!(vk_for_code("nope"), None);
    }

    #[test]
    fn every_protocol_key_code_maps() {
        for code in rd_protocol::input::KEY_CODES {
            assert!(vk_for_code(code).is_some(), "unmapped key code {code}");
        }
        for m in rd_protocol::input::MODIFIER_CODES {
            assert!(vk_for_code(m).is_some(), "unmapped modifier {m}");
        }
    }
}
