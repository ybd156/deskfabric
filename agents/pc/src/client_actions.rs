//! Pure helpers that turn native UI gestures into protocol `input.payload.action`
//! objects (PROTOCOL.md §6) and check them against the host's advertised
//! capabilities.
//!
//! Coordinates are normalized to `[0, 1]` over the displayed frame; scroll
//! deltas are integer notches in `[-20, 20]` with `delta_y > 0` = down.

use serde_json::{json, Value};

use rd_protocol::{validate_action_value, KEY_CODES, MODIFIER_CODES};

/// Maximum text length accepted by one `text` action (Unicode scalars).
pub const TEXT_MAX_SCALARS: usize = 1024;
/// Maximum UTF-8 bytes accepted by one `text` action.
pub const TEXT_MAX_BYTES: usize = 4096;
/// Scroll delta clamp (notches).
pub const SCROLL_MAX: i32 = 20;
/// Default pointer drag duration.
pub const DRAG_DEFAULT_MS: u32 = 300;

/// Normalize a pixel coordinate over an axis length into `[0, 1]`, rounded to
/// 4 decimals.
pub fn norm_coord(px: f32, extent: f32) -> f64 {
    if !(extent.is_finite() && extent > 0.0) || !px.is_finite() {
        return 0.0;
    }
    let v = (px as f64 / extent as f64).clamp(0.0, 1.0);
    (v * 10_000.0).round() / 10_000.0
}

/// Normalize a pixel point to `[0, 1]` coordinates; out-of-box positions are
/// clamped (the pointer may leave the frame while dragging).
pub fn norm_point(px: f32, py: f32, width: f32, height: f32) -> (f64, f64) {
    (norm_coord(px, width), norm_coord(py, height))
}

fn button_str(button: &str) -> &'static str {
    match button {
        "right" => "right",
        "middle" => "middle",
        _ => "left",
    }
}

/// `pointer.move` at a normalized position.
pub fn pointer_move(nx: f64, ny: f64) -> Value {
    let x = (nx.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    let y = (ny.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    json!({"kind": "pointer.move", "x": x, "y": y})
}

/// `pointer.click` (count clamped to 1..=2 per protocol).
pub fn pointer_click(nx: f64, ny: f64, button: &str, count: u32) -> Value {
    let x = (nx.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    let y = (ny.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    json!({
        "kind": "pointer.click",
        "x": x,
        "y": y,
        "button": button_str(button),
        "count": count.clamp(1, 2),
    })
}

/// `pointer.down` / `pointer.up`.
pub fn pointer_button(nx: f64, ny: f64, button: &str, down: bool) -> Value {
    let x = (nx.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    let y = (ny.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    json!({
        "kind": if down { "pointer.down" } else { "pointer.up" },
        "x": x,
        "y": y,
        "button": button_str(button),
    })
}

/// Clamp scroll notches to `[-20, 20]`.
pub fn clamp_scroll(dx: i32, dy: i32) -> (i32, i32) {
    (dx.clamp(-SCROLL_MAX, SCROLL_MAX), dy.clamp(-SCROLL_MAX, SCROLL_MAX))
}

/// `pointer.scroll`, or `None` when both deltas are zero (invalid per protocol).
pub fn pointer_scroll(nx: f64, ny: f64, dx: i32, dy: i32) -> Option<Value> {
    let (dx, dy) = clamp_scroll(dx, dy);
    if dx == 0 && dy == 0 {
        return None;
    }
    let x = (nx.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    let y = (ny.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    Some(json!({
        "kind": "pointer.scroll",
        "x": x,
        "y": y,
        "delta_x": dx,
        "delta_y": dy,
    }))
}

/// Convert egui `raw_scroll_delta` points into protocol notches.
///
/// egui reports positive Y when content moves down (natural scrolling), while
/// the protocol defines `delta_y > 0` as scrolling down; wheel-down therefore
/// maps to positive `delta_y`. One wheel notch is treated as ~50 points.
pub fn scroll_notches_from_points(points_x: f32, points_y: f32) -> (i32, i32) {
    let notch = 50.0f32;
    let x = (points_x / notch).round() as i32;
    let y = (-points_y / notch).round() as i32;
    clamp_scroll(x, y)
}

/// `pointer.drag` between two normalized points with clamped duration.
pub fn pointer_drag(from: (f64, f64), to: (f64, f64), duration_ms: u32) -> Value {
    let fix = |v: f64| (v.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    json!({
        "kind": "pointer.drag",
        "from_x": fix(from.0),
        "from_y": fix(from.1),
        "to_x": fix(to.0),
        "to_y": fix(to.1),
        "duration_ms": duration_ms.clamp(50, 3000),
    })
}

/// `key` action. Returns `Err` for codes/modifiers outside the frozen lists.
pub fn key_action(code: &str, action: &str, modifiers: &[String]) -> Result<Value, String> {
    if !KEY_CODES.contains(&code) {
        return Err(format!("协议不支持按键 `{code}`"));
    }
    if !matches!(action, "press" | "down" | "up") {
        return Err(format!("非法按键动作 `{action}`"));
    }
    let mut mods: Vec<String> = Vec::new();
    for m in modifiers {
        if MODIFIER_CODES.contains(&m.as_str()) && !mods.contains(m) && mods.len() < 4 {
            mods.push(m.clone());
        }
    }
    let v = json!({
        "kind": "key",
        "code": code,
        "action": action,
        "modifiers": mods,
    });
    validate_action_value(&v).map_err(|e| e.to_string())?;
    Ok(v)
}

/// A simple key press with no modifiers.
pub fn key_press(code: &str) -> Result<Value, String> {
    key_action(code, "press", &[])
}

/// Name of an egui modifier key → protocol modifier code (`Left` variant).
pub fn modifier_code(name: &str) -> Option<&'static str> {
    match name {
        "shift" => Some("ShiftLeft"),
        "ctrl" | "control" => Some("ControlLeft"),
        "alt" => Some("AltLeft"),
        "meta" | "cmd" | "command" | "super" => Some("MetaLeft"),
        _ => None,
    }
}

/// Strip control characters forbidden by the protocol (`\n` and `\t` stay),
/// and split text into chunks that satisfy the 1024-scalar / 4096-byte limits.
pub fn text_chunks(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect();
    if cleaned.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut scalars = 0usize;
    for ch in cleaned.chars() {
        let ch_len = ch.len_utf8();
        if scalars >= TEXT_MAX_SCALARS || cur.len() + ch_len > TEXT_MAX_BYTES {
            if !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
            }
            scalars = 0;
        }
        cur.push(ch);
        scalars += 1;
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

/// `text` actions for arbitrary UI input. Only `\r\n`/`\r` are normalized to
/// `\n` so multiline text fields don't inject stray carriage returns.
pub fn text_actions(text: &str) -> Vec<Value> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    text_chunks(&normalized)
        .into_iter()
        .map(|chunk| json!({"kind": "text", "text": chunk}))
        .collect()
}

/// Capability gate: is `action` allowed by the host's `session.opened`
/// capabilities? Mirrors `clients/web/app.js` `supported(action)`.
///
/// `pointer` = advertised pointer list, `keys` = advertised key codes,
/// `key_injection` / `text` flags.
#[derive(Debug, Clone, Default)]
pub struct CapabilityGate {
    pub pointer: Vec<String>,
    pub keys: Vec<String>,
    pub key_injection: bool,
    pub text: bool,
    /// True when the host advertised nothing; permit the whitelist and let the
    /// relay/host answer `UNSUPPORTED_ACTION`.
    pub permissive: bool,
}

impl CapabilityGate {
    pub fn from_parts(pointer: Vec<String>, keys: Vec<String>, key_injection: bool, text: bool) -> Self {
        let permissive = pointer.is_empty() && keys.is_empty();
        CapabilityGate {
            pointer,
            keys,
            key_injection,
            text,
            permissive,
        }
    }

    /// Returns whether `action` should be sent. Unknown kinds are rejected.
    pub fn allows(&self, action: &Value) -> bool {
        if self.permissive {
            return true;
        }
        let kind = action.get("kind").and_then(|x| x.as_str()).unwrap_or("");
        match kind {
            "pointer.move" => self.pointer.iter().any(|p| p == "move"),
            "pointer.click" => self.pointer.iter().any(|p| p == "click"),
            "pointer.down" => self.pointer.iter().any(|p| p == "down"),
            "pointer.up" => self.pointer.iter().any(|p| p == "up"),
            "pointer.scroll" => self.pointer.iter().any(|p| p == "scroll"),
            "pointer.drag" => self.pointer.iter().any(|p| p == "drag"),
            "key" => {
                if !self.key_injection {
                    return false;
                }
                let code = action.get("code").and_then(|x| x.as_str()).unwrap_or("");
                let action_kind = action.get("action").and_then(|x| x.as_str()).unwrap_or("press");
                action_kind == "press" && self.keys.iter().any(|k| k == code)
            }
            "text" => self.text,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_are_normalized_and_clamped() {
        assert_eq!(norm_coord(480.0, 960.0), 0.5);
        assert_eq!(norm_coord(0.0, 960.0), 0.0);
        assert_eq!(norm_coord(960.0, 960.0), 1.0);
        assert_eq!(norm_coord(1200.0, 960.0), 1.0);
        assert_eq!(norm_coord(-5.0, 960.0), 0.0);
        assert_eq!(norm_coord(10.0, 0.0), 0.0);
        assert_eq!(norm_coord(f32::NAN, 100.0), 0.0);
        assert_eq!(norm_point(480.0, 270.0, 960.0, 540.0), (0.5, 0.5));
        // round to 4 decimals
        assert_eq!(norm_coord(1.0, 3.0), 0.3333);
    }

    #[test]
    fn pointer_actions_validate_against_protocol() {
        let click = pointer_click(0.51234, 0.441, "left", 1);
        assert_eq!(click["kind"], "pointer.click");
        assert_eq!(click["x"], 0.5123);
        assert_eq!(click["y"], 0.441);
        assert_eq!(click["button"], "left");
        assert_eq!(click["count"], 1);
        assert!(validate_action_value(&click).is_ok());
        // right click, clamped count and unknown button falls back to left
        let right = pointer_click(0.5, 0.5, "right", 9);
        assert_eq!(right["count"], 2);
        assert!(validate_action_value(&right).is_ok());
        let weird = pointer_click(0.5, 0.5, "side", 0);
        assert_eq!(weird["button"], "left");
        assert_eq!(weird["count"], 1);
        assert!(validate_action_value(&weird).is_ok());
        assert!(validate_action_value(&pointer_move(0.25, 0.75)).is_ok());
        for down in [true, false] {
            let b = pointer_button(0.1, 0.2, "middle", down);
            assert!(validate_action_value(&b).is_ok());
            assert_eq!(b["kind"], if down { "pointer.down" } else { "pointer.up" });
        }
        let drag = pointer_drag((0.1, 0.1), (0.9, 0.9), 5);
        assert_eq!(drag["duration_ms"], 50);
        assert!(validate_action_value(&drag).is_ok());
        let drag = pointer_drag((0.1, 0.1), (0.9, 0.9), 99_999);
        assert_eq!(drag["duration_ms"], 3000);
        assert!(validate_action_value(&drag).is_ok());
    }

    #[test]
    fn scroll_clamps_and_rejects_zero() {
        assert!(pointer_scroll(0.5, 0.5, 0, 0).is_none());
        let s = pointer_scroll(0.5, 0.5, 0, 3).unwrap();
        assert_eq!(s["delta_y"], 3);
        assert!(validate_action_value(&s).is_ok());
        let s = pointer_scroll(0.5, 0.5, 50, -99).unwrap();
        assert_eq!((s["delta_x"].as_i64().unwrap(), s["delta_y"].as_i64().unwrap()), (20, -20));
        assert!(validate_action_value(&s).is_ok());
        // egui points → notches: wheel down (negative egui y) = positive protocol y
        assert_eq!(scroll_notches_from_points(0.0, -50.0), (0, 1));
        assert_eq!(scroll_notches_from_points(0.0, 50.0), (0, -1));
        assert_eq!(scroll_notches_from_points(120.0, 0.0), (2, 0));
        assert_eq!(scroll_notches_from_points(0.0, -10.0), (0, 0));
        assert_eq!(scroll_notches_from_points(0.0, -50_000.0), (0, 20));
    }

    #[test]
    fn key_actions_validate_and_filter_modifiers() {
        let k = key_press("Enter").unwrap();
        assert_eq!(k["kind"], "key");
        assert_eq!(k["code"], "Enter");
        assert_eq!(k["action"], "press");
        assert!(validate_action_value(&k).is_ok());
        let mods = vec![
            "ControlLeft".to_string(),
            "ControlLeft".to_string(),
            "AltLeft".to_string(),
            "bogus".to_string(),
        ];
        let k = key_action("ArrowLeft", "press", &mods).unwrap();
        assert_eq!(k["modifiers"], json!(["ControlLeft", "AltLeft"]));
        assert!(validate_action_value(&k).is_ok());
        assert!(key_action("KeyA", "press", &[]).is_ok());
        assert!(key_action("KeyZZ", "press", &[]).is_err());
        assert!(key_action("Enter", "hold", &[]).is_err());
        assert_eq!(modifier_code("ctrl"), Some("ControlLeft"));
        assert_eq!(modifier_code("shift"), Some("ShiftLeft"));
        assert_eq!(modifier_code("alt"), Some("AltLeft"));
        assert_eq!(modifier_code("meta"), Some("MetaLeft"));
        assert_eq!(modifier_code("x"), None);
    }

    #[test]
    fn text_is_sanitized_and_chunked() {
        assert!(text_chunks("").is_empty());
        assert!(text_chunks("\u{0000}\u{0007}").is_empty());
        assert_eq!(text_chunks("hello 世界"), vec!["hello 世界".to_string()]);
        assert_eq!(text_chunks("a\u{0000}b\n\tc"), vec!["ab\n\tc".to_string()]);
        // CRLF normalized to LF and split into actions
        let acts = text_actions("line1\r\nline2");
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0]["text"], "line1\nline2");
        assert!(validate_action_value(&acts[0]).is_ok());
        // > 1024 scalars → two actions, each valid
        let big = "汉".repeat(1500); // 1500 scalars, 4500 bytes
        let acts = text_actions(&big);
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[0]["text"].as_str().unwrap().chars().count(), 1024);
        assert_eq!(acts[1]["text"].as_str().unwrap().chars().count(), 476);
        for a in &acts {
            assert!(validate_action_value(a).is_ok());
        }
        // byte limit: 1024 chars of 4-byte emoji = 4096 bytes OK; mix with more
        let emoji = "😀".repeat(1024);
        let acts = text_actions(&emoji);
        assert_eq!(acts.len(), 1);
        assert!(validate_action_value(&acts[0]).is_ok());
    }

    #[test]
    fn capability_gate_matches_web_client_rules() {
        let gate = CapabilityGate::from_parts(
            vec!["move".into(), "click".into(), "scroll".into()],
            vec!["Enter".into(), "Escape".into()],
            true,
            true,
        );
        assert!(gate.allows(&pointer_click(0.5, 0.5, "left", 1)));
        assert!(gate.allows(&pointer_move(0.1, 0.1)));
        assert!(!gate.allows(&pointer_drag((0.1, 0.1), (0.9, 0.9), 300)));
        assert!(gate.allows(&pointer_scroll(0.5, 0.5, 0, 1).unwrap()));
        assert!(gate.allows(&key_press("Enter").unwrap()));
        assert!(!gate.allows(&key_press("F5").unwrap()));
        assert!(gate.allows(&text_actions("hi")[0]));
        // key_injection false blocks keys but text can stay enabled
        let gate = CapabilityGate::from_parts(vec!["click".into()], vec!["Enter".into()], false, true);
        assert!(!gate.allows(&key_press("Enter").unwrap()));
        assert!(gate.allows(&text_actions("hi")[0]));
        // permissive fallback permits everything whitelisted
        let p = CapabilityGate::from_parts(vec![], vec![], false, false);
        assert!(p.permissive);
        assert!(p.allows(&key_press("F7").unwrap()));
        // unknown kind is denied when not permissive
        let g = CapabilityGate::from_parts(vec!["move".into()], vec![], true, true);
        assert!(!g.allows(&json!({"kind": "shell.exec"})));
    }
}
