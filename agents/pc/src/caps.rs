//! `capabilities` payload (PROTOCOL.md §5.5) for this Windows host.

use serde_json::{json, Value};

use rd_protocol::input::KEY_CODES;

/// Hard ceiling this agent advertises for the GDI fallback (30 fps); DXGI
/// Desktop Duplication advertises 60 fps. See [`crate::capture::max_fps_for`].
pub const MAX_FPS_GDI: u8 = 30;
/// Hard ceiling for the DXGI Desktop Duplication backend.
pub const MAX_FPS_DXGI: u8 = 60;
pub const MAX_LONG_EDGE: u16 = 1920;

pub fn pointer_actions() -> Vec<&'static str> {
    vec!["move", "click", "down", "up", "scroll", "drag"]
}

/// Build the frozen `capabilities` object.
///
/// * `capture_backend`: active capture backend name (`gdi` | `dxgi` | `none`).
/// * `secure_content_black`: always `true` — Windows UAC / lock screen / Ctrl+Alt+Del
///   secure desktop is never capturable, and DRM-protected surfaces may render black.
pub fn capabilities_for(capture_backend: &str) -> Value {
    let available = capture_backend != "none";
    json!({
        "backend": {
            "requested": "auto",
            "active": if available { "nonroot" } else { "none" },
            "root_available": false,
            "fallback_reason": if available { Value::Null } else { Value::String("capture_unavailable".into()) },
            "remote_switch_allowed": false
        },
        "capture": {
            "backend": capture_backend,
            "max_fps": crate::capture::max_fps_for(capture_backend),
            "max_long_edge": MAX_LONG_EDGE,
            "secure_content_black": true
        },
        "input": {
            "pointer": pointer_actions(),
            "keys": KEY_CODES.to_vec(),
            "key_injection": "sendinput",
            "text": "sendinput"
        },
        // WebRTC DataChannel P2P is compiled into this agent (`crate::p2p`);
        // the controller only sends `p2p.offer` when this is true.
        "p2p": true
    })
}

/// `mode.state` payload for Windows: no root mode, no remote switching.
pub fn mode_state_payload() -> Value {
    json!({
        "requested": "nonroot",
        "active": "nonroot",
        "root_available": false,
        "switchable": false,
        "fallback_reason": Value::Null
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_shape() {
        let c = capabilities_for("gdi");
        assert_eq!(c["backend"]["requested"], "auto");
        assert_eq!(c["backend"]["active"], "nonroot");
        assert_eq!(c["backend"]["root_available"], false);
        assert_eq!(c["backend"]["remote_switch_allowed"], false);
        assert!(c["backend"]["fallback_reason"].is_null());
        assert_eq!(c["capture"]["backend"], "gdi");
        assert_eq!(c["capture"]["max_fps"], MAX_FPS_GDI);
        assert_eq!(c["capture"]["max_long_edge"], 1920);
        assert_eq!(c["capture"]["secure_content_black"], true);
        assert_eq!(c["input"]["pointer"], json!(["move", "click", "down", "up", "scroll", "drag"]));
        assert_eq!(c["input"]["keys"].as_array().unwrap().len(), KEY_CODES.len());
        assert_eq!(c["input"]["key_injection"], "sendinput");
        assert_eq!(c["input"]["text"], "sendinput");
        assert_eq!(c["p2p"], true);

        let none = capabilities_for("none");
        assert_eq!(none["backend"]["active"], "none");
        assert!(none["backend"]["fallback_reason"].is_string());
        assert_eq!(none["capture"]["max_fps"], 0);

        // DXGI Desktop Duplication advertises the 60 fps desktop rate.
        let dxgi = capabilities_for("dxgi");
        assert_eq!(dxgi["capture"]["backend"], "dxgi");
        assert_eq!(dxgi["capture"]["max_fps"], MAX_FPS_DXGI);
        assert_eq!(dxgi["capture"]["max_fps"], 60);
    }

    #[test]
    fn mode_state_shape() {
        let m = mode_state_payload();
        assert_eq!(m["active"], "nonroot");
        assert_eq!(m["root_available"], false);
        assert_eq!(m["switchable"], false);
    }
}
