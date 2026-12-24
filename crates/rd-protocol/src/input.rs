//! Input action whitelist (PROTOCOL.md §6).
//!
//! `InputAction` is a typed, `serde`-deserialisable model of
//! `input.payload.action`. Unknown extra fields are ignored (serde default),
//! unknown `kind` / missing fields / wrong types / out-of-range values are
//! mapped to `INVALID_ACTION`.

use serde::Deserialize;
use serde_json::Value;

use crate::errors::ErrorCode;

/// Pointer button names (lowercase on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

impl Default for PointerButton {
    fn default() -> Self {
        PointerButton::Left
    }
}

/// Key action kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyAction {
    Press,
    Down,
    Up,
}

impl Default for KeyAction {
    fn default() -> Self {
        KeyAction::Press
    }
}

fn default_button() -> PointerButton {
    PointerButton::Left
}

fn default_count() -> u8 {
    1
}

fn default_key_action() -> KeyAction {
    KeyAction::Press
}

fn default_duration_ms() -> u32 {
    300
}

/// The eight whitelisted input actions (PROTOCOL.md §6.1).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind")]
pub enum InputAction {
    #[serde(rename = "pointer.move")]
    PointerMove { x: f64, y: f64 },
    #[serde(rename = "pointer.click")]
    PointerClick {
        x: f64,
        y: f64,
        #[serde(default = "default_button")]
        button: PointerButton,
        #[serde(default = "default_count")]
        count: u8,
    },
    #[serde(rename = "pointer.down")]
    PointerDown {
        x: f64,
        y: f64,
        #[serde(default = "default_button")]
        button: PointerButton,
    },
    #[serde(rename = "pointer.up")]
    PointerUp {
        x: f64,
        y: f64,
        #[serde(default = "default_button")]
        button: PointerButton,
    },
    #[serde(rename = "pointer.scroll")]
    PointerScroll {
        x: f64,
        y: f64,
        #[serde(default)]
        delta_x: i32,
        delta_y: i32,
    },
    #[serde(rename = "pointer.drag")]
    PointerDrag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default = "default_duration_ms")]
        duration_ms: u32,
    },
    #[serde(rename = "key")]
    Key {
        code: String,
        #[serde(default = "default_key_action")]
        action: KeyAction,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    #[serde(rename = "text")]
    Text { text: String },
}

/// Frozen key code enum (PROTOCOL.md §6.2).
pub const KEY_CODES: [&str; 81] = [
    "Enter",
    "Escape",
    "Tab",
    "Backspace",
    "Delete",
    "Insert",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "DpadUp",
    "DpadDown",
    "DpadLeft",
    "DpadRight",
    "DpadCenter",
    "Back",
    "Menu",
    "Space",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "KeyA",
    "KeyB",
    "KeyC",
    "KeyD",
    "KeyE",
    "KeyF",
    "KeyG",
    "KeyH",
    "KeyI",
    "KeyJ",
    "KeyK",
    "KeyL",
    "KeyM",
    "KeyN",
    "KeyO",
    "KeyP",
    "KeyQ",
    "KeyR",
    "KeyS",
    "KeyT",
    "KeyU",
    "KeyV",
    "KeyW",
    "KeyX",
    "KeyY",
    "KeyZ",
    "Digit0",
    "Digit1",
    "Digit2",
    "Digit3",
    "Digit4",
    "Digit5",
    "Digit6",
    "Digit7",
    "Digit8",
    "Digit9",
    "Minus",
    "Equal",
    "BracketLeft",
    "BracketRight",
    "Backslash",
    "Semicolon",
    "Quote",
    "Backquote",
    "Comma",
    "Period",
    "Slash",
];

/// Modifier codes allowed in `key.modifiers`.
pub const MODIFIER_CODES: [&str; 8] = [
    "ShiftLeft",
    "ShiftRight",
    "ControlLeft",
    "ControlRight",
    "AltLeft",
    "AltRight",
    "MetaLeft",
    "MetaRight",
];

/// Rejection reason for an input action. Always `INVALID_ACTION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionError {
    pub code: ErrorCode,
    pub message: String,
}

impl ActionError {
    fn new(message: impl Into<String>) -> Self {
        ActionError {
            code: ErrorCode::InvalidAction,
            message: message.into(),
        }
    }
}

impl core::fmt::Display for ActionError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ActionError {}

/// Parse and validate a `input.payload.action` JSON value.
pub fn validate_action_value(value: &Value) -> Result<InputAction, ActionError> {
    if !value.is_object() {
        return Err(ActionError::new("input.payload.action must be an object"));
    }
    let action: InputAction = serde_json::from_value(value.clone())
        .map_err(|e| ActionError::new(format!("invalid input action: {e}")))?;
    action.validate()?;
    Ok(action)
}

fn unit(x: f64, name: &str) -> Result<(), ActionError> {
    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
        return Err(ActionError::new(format!(
            "{name} out of range [0,1]: {x}"
        )));
    }
    Ok(())
}

impl InputAction {
    /// Range / enum-membership validation that serde cannot express.
    pub fn validate(&self) -> Result<(), ActionError> {
        match self {
            InputAction::PointerMove { x, y } => {
                unit(*x, "x")?;
                unit(*y, "y")?;
            }
            InputAction::PointerClick { x, y, count, .. } => {
                unit(*x, "x")?;
                unit(*y, "y")?;
                if !(1..=2).contains(count) {
                    return Err(ActionError::new(format!(
                        "count must be 1 or 2, got {count}"
                    )));
                }
            }
            InputAction::PointerDown { x, y, .. } | InputAction::PointerUp { x, y, .. } => {
                unit(*x, "x")?;
                unit(*y, "y")?;
            }
            InputAction::PointerScroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                unit(*x, "x")?;
                unit(*y, "y")?;
                if !(-20..=20).contains(delta_x) || !(-20..=20).contains(delta_y) {
                    return Err(ActionError::new("delta_x/delta_y out of range [-20,20]"));
                }
                if *delta_x == 0 && *delta_y == 0 {
                    return Err(ActionError::new("delta_x and delta_y are both zero"));
                }
            }
            InputAction::PointerDrag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
            } => {
                unit(*from_x, "from_x")?;
                unit(*from_y, "from_y")?;
                unit(*to_x, "to_x")?;
                unit(*to_y, "to_y")?;
                if !(50..=3000).contains(duration_ms) {
                    return Err(ActionError::new(format!(
                        "duration_ms out of range [50,3000]: {duration_ms}"
                    )));
                }
            }
            InputAction::Key {
                code, modifiers, ..
            } => {
                if !KEY_CODES.contains(&code.as_str()) {
                    return Err(ActionError::new(format!("unknown key code: {code}")));
                }
                if modifiers.len() > 4 {
                    return Err(ActionError::new("too many modifiers (max 4)"));
                }
                for (i, m) in modifiers.iter().enumerate() {
                    if !MODIFIER_CODES.contains(&m.as_str()) {
                        return Err(ActionError::new(format!("unknown modifier: {m}")));
                    }
                    if modifiers[..i].contains(m) {
                        return Err(ActionError::new(format!("duplicate modifier: {m}")));
                    }
                }
            }
            InputAction::Text { text } => validate_text(text)?,
        }
        Ok(())
    }
}

fn validate_text(text: &str) -> Result<(), ActionError> {
    let scalars = text.chars().count();
    if scalars == 0 || scalars > 1024 {
        return Err(ActionError::new(format!(
            "text length must be 1..1024 scalars, got {scalars}"
        )));
    }
    if text.len() > 4096 {
        return Err(ActionError::new(format!(
            "text UTF-8 length must be <= 4096 bytes, got {}",
            text.len()
        )));
    }
    for c in text.chars() {
        let allowed = c == '\n' || c == '\t' || !c.is_control();
        if !allowed {
            return Err(ActionError::new(format!(
                "text contains forbidden control character U+{:04X}",
                c as u32
            )));
        }
    }
    Ok(())
}
