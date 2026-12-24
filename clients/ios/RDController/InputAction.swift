import Foundation

/// Wire input actions (PROTOCOL §5.6) and pure controller-side validation/gating.
/// Coordinates are normalized to [0,1]; the host maps them to its own pixel grid.
struct InputAction {
    let kind: String
    let fields: JSONDict

    // Kinds
    static let pointerMove = "pointer.move"
    static let pointerClick = "pointer.click"
    static let pointerDown = "pointer.down"
    static let pointerUp = "pointer.up"
    static let pointerScroll = "pointer.scroll"
    static let pointerDrag = "pointer.drag"
    static let key = "key"
    static let text = "text"

    static let buttons: Set<String> = ["left", "right", "middle"]
    static let scrollLimit = 20
    static let dragMinMs = 50
    static let dragMaxMs = 3000
    static let dragDefaultMs = 300
    static let maxTextScalars = 1024
    static let maxTextUTF8Bytes = 4096
    static let maxModifiers = 4

    /// Frozen key-code set (PROTOCOL §5.6): 81 codes, identical to the Android/Rust hosts.
    static let keyCodes: [String] = [
        "Enter", "Escape", "Tab", "Backspace", "Delete", "Insert", "Home", "End",
        "PageUp", "PageDown", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight",
        "DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter",
        "Back", "Menu", "Space",
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
        "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ",
        "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT",
        "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
        "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7",
        "Digit8", "Digit9",
        "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon",
        "Quote", "Backquote", "Comma", "Period", "Slash",
    ]

    static let modifierCodes: Set<String> = [
        "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight",
        "AltLeft", "AltRight", "MetaLeft", "MetaRight",
    ]

    static let keyActions: Set<String> = ["press", "down", "up"]

    /// `{"action": {...}}` payload fragment for an `input` envelope.
    func toWire() -> JSONDict { fields }

    // MARK: Validated builders (return nil when the action would be rejected as INVALID_ACTION)

    private static func unit(_ v: Double) -> Double? {
        guard v.isFinite, v >= 0.0, v <= 1.0 else { return nil }
        return v
    }

    static func pointerMove(x: Double, y: Double) -> InputAction? {
        guard let ux = unit(x), let uy = unit(y) else { return nil }
        return InputAction(kind: pointerMove, fields: ["kind": pointerMove, "x": ux, "y": uy])
    }

    static func pointerClick(
        x: Double, y: Double, button: String = "left", count: Int = 1
    ) -> InputAction? {
        guard let ux = unit(x), let uy = unit(y) else { return nil }
        guard buttons.contains(button), count == 1 || count == 2 else { return nil }
        return InputAction(
            kind: pointerClick,
            fields: ["kind": pointerClick, "x": ux, "y": uy, "button": button, "count": count]
        )
    }

    static func pointerDown(x: Double, y: Double, button: String = "left") -> InputAction? {
        guard let ux = unit(x), let uy = unit(y), buttons.contains(button) else { return nil }
        return InputAction(
            kind: pointerDown,
            fields: ["kind": pointerDown, "x": ux, "y": uy, "button": button]
        )
    }

    static func pointerUp(x: Double, y: Double, button: String = "left") -> InputAction? {
        guard let ux = unit(x), let uy = unit(y), buttons.contains(button) else { return nil }
        return InputAction(
            kind: pointerUp,
            fields: ["kind": pointerUp, "x": ux, "y": uy, "button": button]
        )
    }

    static func pointerScroll(x: Double, y: Double, deltaX: Int, deltaY: Int) -> InputAction? {
        guard let ux = unit(x), let uy = unit(y) else { return nil }
        let dx = min(max(deltaX, -scrollLimit), scrollLimit)
        let dy = min(max(deltaY, -scrollLimit), scrollLimit)
        if dx == 0 && dy == 0 { return nil }
        return InputAction(
            kind: pointerScroll,
            fields: ["kind": pointerScroll, "x": ux, "y": uy, "delta_x": dx, "delta_y": dy]
        )
    }

    static func pointerDrag(
        fromX: Double, fromY: Double, toX: Double, toY: Double, durationMs: Int = dragDefaultMs
    ) -> InputAction? {
        guard let fx = unit(fromX), let fy = unit(fromY), let tx = unit(toX), let ty = unit(toY) else {
            return nil
        }
        let d = min(max(durationMs, dragMinMs), dragMaxMs)
        return InputAction(
            kind: pointerDrag,
            fields: [
                "kind": pointerDrag,
                "from_x": fx, "from_y": fy,
                "to_x": tx, "to_y": ty,
                "duration_ms": d,
            ]
        )
    }

    static func key(code: String, action: String = "press", modifiers: [String] = []) -> InputAction? {
        guard keyCodes.contains(code), keyActions.contains(action) else { return nil }
        guard modifiers.count <= maxModifiers, modifiers.allSatisfy({ modifierCodes.contains($0) }) else {
            return nil
        }
        var fields: JSONDict = ["kind": key, "code": code, "action": action]
        if !modifiers.isEmpty { fields["modifiers"] = modifiers }
        return InputAction(kind: key, fields: fields)
    }

    static func text(_ value: String) -> InputAction? {
        let scalars = value.unicodeScalars.count
        guard scalars >= 1, scalars <= maxTextScalars else { return nil }
        guard value.utf8.count <= maxTextUTF8Bytes else { return nil }
        return InputAction(kind: text, fields: ["kind": text, "text": value])
    }

    /// Parse a wire `action` object back into a typed action (used for capability checks/tests).
    static func parse(_ fields: JSONDict) -> InputAction? {
        guard let kind = fields.str("kind") else { return nil }
        switch kind {
        case pointerMove:
            guard let x = fields.double("x"), let y = fields.double("y") else { return nil }
            return pointerMove(x: x, y: y)
        case pointerClick:
            guard let x = fields.double("x"), let y = fields.double("y") else { return nil }
            return pointerClick(
                x: x, y: y,
                button: fields.str("button") ?? "left",
                count: fields.int("count") ?? 1
            )
        case pointerDown:
            guard let x = fields.double("x"), let y = fields.double("y") else { return nil }
            return pointerDown(x: x, y: y, button: fields.str("button") ?? "left")
        case pointerUp:
            guard let x = fields.double("x"), let y = fields.double("y") else { return nil }
            return pointerUp(x: x, y: y, button: fields.str("button") ?? "left")
        case pointerScroll:
            guard let x = fields.double("x"), let y = fields.double("y") else { return nil }
            return pointerScroll(
                x: x, y: y,
                deltaX: fields.int("delta_x") ?? 0,
                deltaY: fields.int("delta_y") ?? 0
            )
        case pointerDrag:
            guard let fx = fields.double("from_x"), let fy = fields.double("from_y"),
                  let tx = fields.double("to_x"), let ty = fields.double("to_y") else { return nil }
            return pointerDrag(
                fromX: fx, fromY: fy, toX: tx, toY: ty,
                durationMs: fields.int("duration_ms") ?? dragDefaultMs
            )
        case key:
            guard let code = fields.str("code") else { return nil }
            return InputAction.key(
                code: code,
                action: fields.str("action") ?? "press",
                modifiers: fields.arr("modifiers") as? [String] ?? []
            )
        case text:
            guard let t = fields.str("text") else { return nil }
            return InputAction.text(t)
        default:
            return nil
        }
    }
}

/// Pure pointer/key/text mapping and capability gating (mirrors Kotlin `ControllerInput`).
enum ControllerInput {
    /// Pixels of a touch swipe that translate to one scroll notch.
    static let scrollStepPx: Double = 48.0

    static func clampUnit(_ v: Double) -> Double {
        if v.isNaN { return 0.0 }
        return min(max(v, 0.0), 1.0)
    }

    /// Pixel position inside a `width x height` view → normalized (x, y) clamped to [0,1].
    static func normalize(x: Double, y: Double, width: Int, height: Int) -> (Double, Double) {
        guard width > 0, height > 0 else { return (0.0, 0.0) }
        return (clampUnit(x / Double(width)), clampUnit(y / Double(height)))
    }

    /// Host pixel for a normalized coordinate: `floor(x * w)` clamped to `[0, w-1]`.
    static func pixel(normalized: Double, size: Int) -> Int {
        guard size > 0, normalized.isFinite else { return 0 }
        let raw = Int(floor(min(max(normalized, 0.0), 1.0) * Double(size)))
        return min(max(raw, 0), size - 1)
    }

    static func pointerEnabled(caps: Capabilities?, kind: String) -> Bool {
        guard let caps = caps else { return false }
        return caps.input.pointer.contains(kind)
    }

    static func keyEnabled(caps: Capabilities?, code: String) -> Bool {
        guard let caps = caps else { return false }
        return InputAction.keyCodes.contains(code) && caps.input.keys.contains(code)
    }

    static func textEnabled(caps: Capabilities?) -> Bool {
        guard let caps = caps else { return false }
        return caps.input.text != "none"
    }

    static func supportedKeys(caps: Capabilities?) -> [String] {
        InputAction.keyCodes.filter { keyEnabled(caps: caps, code: $0) }
    }

    static func tap(x: Double, y: Double, caps: Capabilities?) -> InputAction? {
        guard pointerEnabled(caps: caps, kind: InputAction.pointerClick) else { return nil }
        return InputAction.pointerClick(x: clampUnit(x), y: clampUnit(y))
    }

    static func drag(
        fromX: Double, fromY: Double, toX: Double, toY: Double,
        durationMs: Int = InputAction.dragDefaultMs, caps: Capabilities?
    ) -> InputAction? {
        guard pointerEnabled(caps: caps, kind: InputAction.pointerDrag) else { return nil }
        return InputAction.pointerDrag(
            fromX: clampUnit(fromX), fromY: clampUnit(fromY),
            toX: clampUnit(toX), toY: clampUnit(toY),
            durationMs: durationMs
        )
    }

    /// Touch swipe → scroll notches: dragging the finger up (negative dyPx) scrolls content
    /// down (`delta_y > 0`). Non-zero pixel input always yields at least one notch.
    static func swipeScroll(
        x: Double, y: Double, dxPx: Double, dyPx: Double,
        caps: Capabilities?, stepPx: Double = scrollStepPx
    ) -> InputAction? {
        guard pointerEnabled(caps: caps, kind: InputAction.pointerScroll) else { return nil }
        let step = stepPx <= 0.0 ? scrollStepPx : stepPx
        func notch(_ px: Double) -> Int {
            if px == 0.0 || px.isNaN { return 0 }
            let raw = Int((-px / step).rounded())
            if raw == 0 { return px > 0 ? -1 : 1 }
            return min(max(raw, -InputAction.scrollLimit), InputAction.scrollLimit)
        }
        return InputAction.pointerScroll(
            x: clampUnit(x), y: clampUnit(y),
            deltaX: notch(dxPx), deltaY: notch(dyPx)
        )
    }

    static func key(code: String, caps: Capabilities?) -> InputAction? {
        guard keyEnabled(caps: caps, code: code) else { return nil }
        return InputAction.key(code: code)
    }

    static func text(_ value: String, caps: Capabilities?) -> InputAction? {
        guard textEnabled(caps: caps) else { return nil }
        return InputAction.text(value)
    }
}

/// Token-bucket limiter for `input` messages: sustains `maxPerSec` per second with a `burst`
/// allowance (PROTOCOL §6.1: 60 msg/s, burst 120). Pure logic; injectable monotonic clock (ns).
final class ControllerInputLimiter {
    private let maxPerSec: Int
    private let burst: Int
    private let nanoClock: () -> Int64
    private var tokens: Double
    private var lastNs: Int64

    init(
        maxPerSec: Int = 60,
        burst: Int = 120,
        nanoClock: @escaping () -> Int64 = { Int64(DispatchTime.now().uptimeNanoseconds) }
    ) {
        self.maxPerSec = maxPerSec
        self.burst = burst
        self.nanoClock = nanoClock
        self.tokens = Double(burst)
        self.lastNs = nanoClock()
    }

    func tryAcquire() -> Bool {
        let now = nanoClock()
        let elapsedNs = max(0, now - lastNs)
        lastNs = now
        tokens = min(Double(burst), tokens + Double(elapsedNs) * Double(maxPerSec) / 1_000_000_000.0)
        if tokens < 1.0 { return false }
        tokens -= 1.0
        return true
    }

    func reset() {
        tokens = Double(burst)
        lastNs = nanoClock()
    }
}

extension InputAction: Equatable {
    /// `fields` is `[String: Any]` (not synthesized-Equatable), so compare via NSDictionary.
    static func == (lhs: InputAction, rhs: InputAction) -> Bool {
        guard lhs.kind == rhs.kind else { return false }
        return NSDictionary(dictionary: lhs.fields).isEqual(to: rhs.fields)
    }
}
