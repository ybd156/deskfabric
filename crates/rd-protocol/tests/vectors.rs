//! Protocol test vectors for `rd-protocol` (PROTOCOL.md §7 v1.1, §6, §9, §10).

use rd_protocol::envelope::rest_error_body;
use rd_protocol::frame::{
    FrameError, FrameHeader, GOLDEN_FRAME, GOLDEN_FRAME_HEADER, GOLDEN_FRAME_JPEG,
    MAX_FRAME_DIMENSION,
};
use rd_protocol::{
    apply_stream_configure, build_frame, close_code, validate_action_value, validate_frame,
    Envelope, EnvelopeError, ErrorCode, InputAction, KeyAction, PointerButton, Preset,
    FRAME_HEADER_LEN, KEY_CODES, MAX_FRAME_BYTES, MODIFIER_CODES,
};
use serde_json::json;

// ---------------------------------------------------------------- frame ---

#[test]
fn golden_vector_is_36_bytes_and_validates() {
    assert_eq!(GOLDEN_FRAME.len(), 36);
    let hdr = validate_frame(&GOLDEN_FRAME).expect("golden vector must validate");
    assert_eq!(hdr, GOLDEN_FRAME_HEADER);
    assert_eq!(
        hdr,
        FrameHeader {
            version: 1,
            flags: 1,
            seq: 1,
            capture_ts_ms: 1_798_000_000_000,
            width: 960,
            height: 540,
            jpeg_bytes: 12,
        }
    );
    assert!(hdr.is_keyframe());
    // Header re-encodes to the exact first 24 bytes.
    assert_eq!(&hdr.encode()[..], &GOLDEN_FRAME[..FRAME_HEADER_LEN]);
}

#[test]
fn golden_vector_roundtrip_builder() {
    let built = build_frame(1, 1_798_000_000_000, 960, 540, &GOLDEN_FRAME_JPEG);
    assert_eq!(&built[..], &GOLDEN_FRAME[..]);
    // The hex string from PROTOCOL.md §7.
    let hex: String = GOLDEN_FRAME.iter().map(|b| format!("{b:02X}")).collect();
    assert_eq!(
        hex,
        "5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9"
    );
}

fn minimal_valid(jpeg_len: usize) -> Vec<u8> {
    let mut jpeg = vec![0u8; jpeg_len];
    jpeg[0] = 0xFF;
    jpeg[1] = 0xD8;
    let n = jpeg.len();
    jpeg[n - 2] = 0xFF;
    jpeg[n - 1] = 0xD9;
    build_frame(7, 1_700_000_000_000, 1280, 720, &jpeg)
}

#[test]
fn boundary_vectors_from_protocol_v1_1() {
    // jpeg_bytes = 65536 (beyond the old u16 limit) → total 65560, legal.
    let f65536 = minimal_valid(65536);
    assert_eq!(f65536.len(), 65_560);
    let hdr = validate_frame(&f65536).unwrap();
    assert_eq!(hdr.jpeg_bytes, 65_536);
    assert_eq!(&f65536[20..24], &[0x00, 0x01, 0x00, 0x00]);

    // jpeg_bytes = 102400 (100 KiB, the ADR G2 test size) → total 102424, legal.
    let f100k = minimal_valid(102_400);
    assert_eq!(f100k.len(), 102_424);
    let hdr = validate_frame(&f100k).unwrap();
    assert_eq!(hdr.jpeg_bytes, 102_400);
    assert_eq!(&f100k[20..24], &[0x00, 0x01, 0x90, 0x00]);

    // jpeg_bytes = 524264 → total 524288, legal (exact upper bound).
    let fmax = minimal_valid(524_264);
    assert_eq!(fmax.len(), MAX_FRAME_BYTES);
    let hdr = validate_frame(&fmax).unwrap();
    assert_eq!(hdr.jpeg_bytes, 524_264);

    // jpeg_bytes = 524265 → total 524289 → FRAME_TOO_LARGE (fatal, close 4009).
    let fover = minimal_valid(524_265);
    assert_eq!(fover.len(), MAX_FRAME_BYTES + 1);
    let err = validate_frame(&fover).unwrap_err();
    assert_eq!(err, FrameError::TooLarge { len: 524_289 });
    assert_eq!(err.error_code(), ErrorCode::FrameTooLarge);
    assert!(err.is_fatal());
    assert_eq!(err.error_code().ws_close(), Some(close_code::FRAME_TOO_LARGE));

    // Smallest legal frame: 24 header + 4-byte JPEG `FF D8 FF D9` = 28 bytes.
    let fmin = minimal_valid(4);
    assert_eq!(fmin.len(), 28);
    assert_eq!(validate_frame(&fmin).unwrap().jpeg_bytes, 4);
}

#[test]
fn too_short_and_too_large() {
    assert_eq!(
        validate_frame(&[]).unwrap_err(),
        FrameError::TooShort { len: 0 }
    );
    assert_eq!(
        validate_frame(&GOLDEN_FRAME[..27]).unwrap_err(),
        FrameError::TooShort { len: 27 }
    );
    // Rule 1 of v1.1: lengths below 28 are invalid even if 24 + 4 header math would fit.
    let mut hdr_short = GOLDEN_FRAME[..24].to_vec();
    hdr_short[20..24].copy_from_slice(&3u32.to_be_bytes());
    assert!(matches!(
        validate_frame(&hdr_short).unwrap_err(),
        FrameError::TooShort { .. }
    ));

    // Oversized is checked before magic so a 600 KiB garbage blob is still
    // FRAME_TOO_LARGE → 4009.
    let junk = vec![0u8; MAX_FRAME_BYTES + 1];
    let err = validate_frame(&junk).unwrap_err();
    assert_eq!(err.error_code(), ErrorCode::FrameTooLarge);
}

#[test]
fn protocol_negative_examples_are_rejected_as_invalid_frame() {
    let base = GOLDEN_FRAME.to_vec();
    let invalid: Vec<(&str, Vec<u8>)> = vec![
        ("magic", {
            let mut f = base.clone();
            f[0..2].copy_from_slice(&[0x52, 0x45]);
            f
        }),
        ("version", {
            let mut f = base.clone();
            f[2] = 0x02;
            f
        }),
        ("flags=04 (reserved)", {
            let mut f = base.clone();
            f[3] = 0x04;
            f
        }),
        ("flags=02", {
            let mut f = base.clone();
            f[3] = 0x02;
            f
        }),
        ("jpeg_bytes=0", {
            let mut f = base.clone();
            f[20..24].copy_from_slice(&0u32.to_be_bytes());
            f
        }),
        ("jpeg_bytes=1", {
            let mut f = base.clone();
            f[20..24].copy_from_slice(&1u32.to_be_bytes());
            f
        }),
        ("jpeg_bytes 0x0000000D vs 12-byte payload", {
            let mut f = base.clone();
            f[20..24].copy_from_slice(&13u32.to_be_bytes());
            f
        }),
        ("jpeg_bytes 0x00010000 vs 36-byte frame", {
            let mut f = base.clone();
            f[20..24].copy_from_slice(&65_536u32.to_be_bytes());
            f
        }),
        ("missing EOI", {
            let mut f = base.clone();
            let n = f.len();
            f[n - 1] = 0x00;
            f
        }),
        ("missing SOI", {
            let mut f = base.clone();
            f[24] = 0x00;
            f
        }),
        ("width=0", {
            let mut f = base.clone();
            f[16..18].copy_from_slice(&0u16.to_be_bytes());
            f
        }),
        ("height=7681", {
            let mut f = base.clone();
            f[18..20].copy_from_slice(&(MAX_FRAME_DIMENSION + 1).to_be_bytes());
            f
        }),
        ("truncated payload (36 → 30)", base[..30].to_vec()),
        ("total exactly 24 (no payload)", base[..24].to_vec()),
    ];
    for (name, f) in invalid {
        match validate_frame(&f) {
            Ok(_) => panic!("{name} must be rejected"),
            Err(e) => {
                assert_eq!(e.error_code(), ErrorCode::InvalidFrame, "{name}");
                assert!(!e.is_fatal(), "{name}");
                assert_eq!(e.error_code().ws_close(), None, "{name}");
            }
        }
    }
    // flags=00 (KEYFRAME bit clear) is not reserved → legal per rule 2.
    let mut no_flag = GOLDEN_FRAME.to_vec();
    no_flag[3] = 0x00;
    assert!(validate_frame(&no_flag).is_ok());
}

#[test]
fn error_code_table_spot_checks() {
    use ErrorCode::*;
    let cases: &[(ErrorCode, &str, Option<u16>, Option<u16>, bool)] = &[
        (InvalidRequest, "INVALID_REQUEST", Some(400), None, false),
        (UnsupportedVersion, "UNSUPPORTED_VERSION", Some(400), Some(4005), false),
        (AuthRequired, "AUTH_REQUIRED", Some(401), Some(4001), false),
        (AuthFailed, "AUTH_FAILED", Some(401), Some(4002), false),
        (Forbidden, "FORBIDDEN", Some(403), Some(4006), false),
        (HostOffline, "HOST_OFFLINE", Some(409), Some(4008), true),
        (SessionBusy, "SESSION_BUSY", Some(409), Some(4007), true),
        (SessionNotFound, "SESSION_NOT_FOUND", Some(404), Some(4013), false),
        (PayloadTooLarge, "PAYLOAD_TOO_LARGE", Some(413), Some(4010), false),
        (FrameTooLarge, "FRAME_TOO_LARGE", Some(413), Some(4009), false),
        (InvalidFrame, "INVALID_FRAME", None, None, true),
        (InvalidAction, "INVALID_ACTION", Some(400), None, false),
        (UnsupportedAction, "UNSUPPORTED_ACTION", None, None, false),
        (ActionFailed, "ACTION_FAILED", None, None, true),
        (PairAttemptsExceeded, "PAIR_ATTEMPTS_EXCEEDED", Some(429), None, false),
        (RateLimited, "RATE_LIMITED", Some(429), Some(4004), true),
        (DeviceReplaced, "DEVICE_REPLACED", None, Some(4011), false),
        (HeartbeatTimeout, "HEARTBEAT_TIMEOUT", None, Some(4012), true),
        (Shutdown, "SHUTDOWN", None, Some(4014), true),
        (Internal, "INTERNAL", Some(500), Some(1011), true),
    ];
    for (code, name, http, ws, retry) in cases {
        assert_eq!(code.as_str(), *name);
        assert_eq!(code.http_status(), *http, "{name}");
        assert_eq!(code.ws_close(), *ws, "{name}");
        assert_eq!(code.retryable(), *retry, "{name}");
    }
    assert_eq!(close_code::PROTOCOL_ERROR, 4003);
}

// ---------------------------------------------------------------- input ---

#[test]
fn all_eight_input_actions_parse_and_validate() {
    let cases = vec![
        (json!({"kind":"pointer.move","x":0.25,"y":0.75}), "pointer.move"),
        (json!({"kind":"pointer.click","x":0.5,"y":0.5}), "pointer.click"),
        (
            json!({"kind":"pointer.click","x":1,"y":0,"button":"right","count":2}),
            "pointer.click",
        ),
        (json!({"kind":"pointer.down","x":0.1,"y":0.2,"button":"middle"}), "pointer.down"),
        (json!({"kind":"pointer.up","x":0.1,"y":0.2}), "pointer.up"),
        (
            json!({"kind":"pointer.scroll","x":0.5,"y":0.5,"delta_y":-3}),
            "pointer.scroll",
        ),
        (
            json!({"kind":"pointer.drag","from_x":0.1,"from_y":0.1,"to_x":0.9,"to_y":0.9}),
            "pointer.drag",
        ),
        (
            json!({"kind":"key","code":"Enter","action":"press","modifiers":["ControlLeft"]}),
            "key",
        ),
        (json!({"kind":"text","text":"hello\nworld\t!"}), "text"),
    ];
    for (v, name) in cases {
        let a = validate_action_value(&v).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected_kind = match &a {
            InputAction::PointerMove { .. } => "pointer.move",
            InputAction::PointerClick { .. } => "pointer.click",
            InputAction::PointerDown { .. } => "pointer.down",
            InputAction::PointerUp { .. } => "pointer.up",
            InputAction::PointerScroll { .. } => "pointer.scroll",
            InputAction::PointerDrag { .. } => "pointer.drag",
            InputAction::Key { .. } => "key",
            InputAction::Text { .. } => "text",
        };
        assert_eq!(expected_kind, name);
    }

    // Defaults per §6.1.
    let InputAction::PointerClick { button, count, .. } =
        validate_action_value(&json!({"kind":"pointer.click","x":0.5,"y":0.5})).unwrap()
    else {
        panic!()
    };
    assert_eq!(button, PointerButton::Left);
    assert_eq!(count, 1);
    let InputAction::Key { action, .. } = validate_action_value(&json!({"kind":"key","code":"F12"})).unwrap() else {
        panic!()
    };
    assert_eq!(action, KeyAction::Press);
    let InputAction::PointerDrag { duration_ms, .. } = validate_action_value(
        &json!({"kind":"pointer.drag","from_x":0,"from_y":0,"to_x":1,"to_y":1}),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(duration_ms, 300);

    // Unknown extra fields are ignored.
    assert!(validate_action_value(
        &json!({"kind":"pointer.move","x":0.5,"y":0.5,"pressure":0.9,"future_field":true})
    )
    .is_ok());
}

#[test]
fn input_action_negative_cases() {
    let bad = vec![
        ("not an object", json!("pointer.move")),
        ("missing kind", json!({"x":0.5,"y":0.5})),
        ("unknown kind", json!({"kind":"pointer.tap","x":0.5,"y":0.5})),
        ("x missing", json!({"kind":"pointer.move","y":0.5})),
        ("x > 1", json!({"kind":"pointer.move","x":1.0001,"y":0.5})),
        ("y < 0", json!({"kind":"pointer.move","x":0.5,"y":-0.001})),
        ("x is a string", json!({"kind":"pointer.move","x":"0.5","y":0.5})),
        ("count=3", json!({"kind":"pointer.click","x":0.5,"y":0.5,"count":3})),
        ("count=0", json!({"kind":"pointer.click","x":0.5,"y":0.5,"count":0})),
        ("bad button", json!({"kind":"pointer.click","x":0.5,"y":0.5,"button":"back"})),
        ("scroll both zero", json!({"kind":"pointer.scroll","x":0.5,"y":0.5,"delta_y":0})),
        ("scroll delta_y=21", json!({"kind":"pointer.scroll","x":0.5,"y":0.5,"delta_y":21})),
        ("scroll delta_x=-21", json!({"kind":"pointer.scroll","x":0.5,"y":0.5,"delta_x":-21,"delta_y":1})),
        ("scroll delta float", json!({"kind":"pointer.scroll","x":0.5,"y":0.5,"delta_y":1.5})),
        ("drag duration 49", json!({"kind":"pointer.drag","from_x":0,"from_y":0,"to_x":1,"to_y":1,"duration_ms":49})),
        ("drag duration 3001", json!({"kind":"pointer.drag","from_x":0,"from_y":0,"to_x":1,"to_y":1,"duration_ms":3001})),
        ("drag to_x missing", json!({"kind":"pointer.drag","from_x":0,"from_y":0,"to_y":1})),
        ("unknown key code", json!({"kind":"key","code":"ControlLeft"})),
        ("bad key action", json!({"kind":"key","code":"Enter","action":"hold"})),
        ("unknown modifier", json!({"kind":"key","code":"Enter","modifiers":["Shift"]})),
        ("five modifiers", json!({"kind":"key","code":"Enter","modifiers":["ShiftLeft","ShiftRight","ControlLeft","ControlRight","AltLeft"]})),
        ("duplicate modifier", json!({"kind":"key","code":"Enter","modifiers":["AltLeft","AltLeft"]})),
        ("empty text", json!({"kind":"text","text":""})),
        ("text with NUL", json!({"kind":"text","text":"a\u{0000}b"})),
        ("text with ESC", json!({"kind":"text","text":"\u{001b}"})),
        ("text with DEL", json!({"kind":"text","text":"a\u{007f}b"})),
        ("text with C1 control", json!({"kind":"text","text":"a\u{0085}b"})),
        ("text 1025 chars", json!({"kind":"text","text":"a".repeat(1025)})),
    ];
    for (name, v) in bad {
        match validate_action_value(&v) {
            Ok(a) => panic!("{name} must be rejected, got {a:?}"),
            Err(e) => assert_eq!(e.code, ErrorCode::InvalidAction, "{name}"),
        }
    }
    // Exactly 1024 scalars is legal (max 4 UTF-8 bytes each → ≤ 4096 bytes).
    assert!(validate_action_value(&json!({"kind":"text","text":"a".repeat(1024)})).is_ok());
    assert!(validate_action_value(&json!({"kind":"text","text":"汉".repeat(1024)})).is_ok());
    assert!(validate_action_value(&json!({"kind":"text","text":"😀".repeat(1024)})).is_ok());
    assert_eq!("😀".repeat(1024).len(), 4096);
    // Boundary coordinates 0 and 1 are legal.
    assert!(validate_action_value(&json!({"kind":"pointer.move","x":0,"y":1})).is_ok());
}

#[test]
fn key_and_modifier_tables_match_protocol() {
    assert_eq!(KEY_CODES.len(), 34);
    assert_eq!(KEY_CODES[0], "Enter");
    assert_eq!(KEY_CODES[KEY_CODES.len() - 1], "F12");
    assert!(KEY_CODES.contains(&"DpadCenter"));
    assert_eq!(MODIFIER_CODES.len(), 8);
    assert!(MODIFIER_CODES.contains(&"MetaRight"));
}

// ------------------------------------------------------------- envelope ---

#[test]
fn envelope_parse_ok_and_defaults() {
    let e = Envelope::parse(r#"{"type":"ping","id":"p-1"}"#).unwrap();
    assert_eq!(e.msg_type, "ping");
    assert_eq!(e.id.as_deref(), Some("p-1"));
    assert_eq!(e.payload, json!({}));
    assert_eq!(e.session_id, None);

    let raw = r#"{"type":"input","id":"in-1","session_id":"ses_0a1b2c3d4e5f6071","ts":1798000000000,"payload":{"action":{"kind":"pointer.click","x":0.5,"y":0.5}}}"#;
    let e = Envelope::parse(raw).unwrap();
    assert_eq!(e.msg_type, "input");
    assert_eq!(e.session_id.as_deref(), Some("ses_0a1b2c3d4e5f6071"));
    assert_eq!(e.ts, Some(1_798_000_000_000));
    assert!(validate_action_value(&e.payload["action"]).is_ok());

    // Round-trip through to_json preserves everything.
    let e2 = Envelope::parse(&e.to_json()).unwrap();
    assert_eq!(e, e2);
}

#[test]
fn envelope_errors_and_fatality() {
    let fatal = vec![
        ("not json", "{", EnvelopeError::InvalidJson(String::new())),
        ("not object", "[1,2,3]", EnvelopeError::NotObject),
    ];
    for (name, text, _) in fatal {
        let err = Envelope::parse(text).unwrap_err();
        assert!(err.fatal(), "{name}");
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{name}");
    }
    let err = Envelope::parse("{").unwrap_err();
    assert!(matches!(err, EnvelopeError::InvalidJson(_)));
    assert_eq!(Envelope::parse("[]").unwrap_err(), EnvelopeError::NotObject);

    let non_fatal = vec![
        ("missing type", r#"{"payload":{}}"#, EnvelopeError::MissingType),
        ("empty type", r#"{"type":""}"#, EnvelopeError::MissingType),
        ("type number", r#"{"type":1}"#, EnvelopeError::InvalidType),
        ("id too long", r#"{"type":"ping","id":"123456789012345678901234567890123"}"#, EnvelopeError::InvalidId),
        ("id empty", r#"{"type":"ping","id":""}"#, EnvelopeError::InvalidId),
        ("session empty", r#"{"type":"ping","session_id":""}"#, EnvelopeError::InvalidSessionId),
        ("ts string", r#"{"type":"ping","ts":"now"}"#, EnvelopeError::InvalidTs),
        ("payload array", r#"{"type":"ping","payload":[]}"#, EnvelopeError::PayloadNotObject),
    ];
    for (name, text, expected) in non_fatal {
        let err = Envelope::parse(text).unwrap_err();
        assert_eq!(err, expected, "{name}");
        assert!(!err.fatal(), "{name}");
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{name}");
    }
    // id of exactly 32 chars is legal.
    let ok32 = r#"{"type":"ping","id":"12345678901234567890123456789012"}"#;
    assert!(Envelope::parse(ok32).is_ok());
}

#[test]
fn error_envelope_shape_matches_protocol() {
    let e = Envelope::error(ErrorCode::InvalidAction, "x out of range", Some("in-42"));
    let v: serde_json::Value = serde_json::from_str(&e.to_json()).unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(v["payload"]["code"], "INVALID_ACTION");
    assert_eq!(v["payload"]["message"], "x out of range");
    assert_eq!(v["payload"]["retryable"], false);
    assert_eq!(v["payload"]["ref"], "in-42");

    let body = rest_error_body(ErrorCode::PairCodeInvalid, "pairing code is incorrect");
    assert_eq!(body["error"]["code"], "PAIR_CODE_INVALID");
    assert_eq!(body["error"]["retryable"], false);
}

// -------------------------------------------------------------- presets ---

#[test]
fn presets_and_clamping() {
    assert_eq!(Preset::parse("low"), Some(Preset::Low));
    assert_eq!(Preset::parse("ultra"), None);
    let low = Preset::Low.spec();
    assert_eq!((low.long_edge, low.fps, low.quality, low.preset), (640, 8, 55, "low"));
    let bal = Preset::Balanced.spec();
    assert_eq!((bal.long_edge, bal.fps, bal.quality), (960, 12, 65));
    let high = Preset::High.spec();
    assert_eq!((high.long_edge, high.fps, high.quality), (1280, 15, 72));

    // preset alone is echoed as that preset
    let s = apply_stream_configure(Some(Preset::High), None, None, None);
    assert_eq!(s.preset, "high");

    // explicit override makes it custom, then clamped
    let s = apply_stream_configure(Some(Preset::Balanced), Some(99), Some(4000), Some(1));
    assert_eq!(s.preset, "custom");
    assert_eq!((s.fps, s.long_edge, s.quality), (20, 1920, 40));
    let s = apply_stream_configure(None, Some(0), Some(1), Some(100));
    assert_eq!((s.fps, s.long_edge, s.quality), (1, 320, 85));
    assert_eq!(s.preset, "custom");
    // no preset + defaults → balanced values with "custom"? preset given as None
    // resolves to balanced base; since no preset was requested the name is custom.
    let s = apply_stream_configure(None, None, None, None);
    assert_eq!((s.fps, s.long_edge, s.quality), (12, 960, 65));
}
