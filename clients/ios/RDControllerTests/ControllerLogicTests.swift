import XCTest
@testable import RDController

/// 原生控制端纯逻辑单测：帧编解码、线协议、流配置、输入动作、限流与端点规范化。
final class ControllerLogicTests: XCTestCase {

    // MARK: - FrameCodec

    func testGoldenFrameDecodeAndReencode() {
        guard let data = FrameCodec.dataFromHex(FrameCodec.goldenFrameHex) else {
            return XCTFail("golden hex must decode")
        }
        guard case .success(let frame) = FrameCodec.decode(data) else {
            return XCTFail("golden frame must decode")
        }
        XCTAssertEqual(frame.header.seq, 1)
        XCTAssertEqual(frame.header.captureTsMs, 0x0000_01A2_A126_BC00)
        XCTAssertTrue(frame.header.isKeyframe)
        XCTAssertEqual(frame.header.width, 960)
        XCTAssertEqual(frame.header.height, 540)
        XCTAssertEqual(frame.jpeg.count, 12)

        let reencoded = FrameCodec.encodeFrame(
            seq: frame.header.seq,
            ts: frame.header.captureTsMs,
            width: frame.header.width,
            height: frame.header.height,
            jpeg: frame.jpeg,
            keyframe: frame.header.isKeyframe
        )
        XCTAssertEqual(reencoded, data)
        XCTAssertEqual(FrameCodec.tryDecode(data), frame)
    }

    func testFrameCodecRejectsMalformedFrames() {
        XCTAssertNil(FrameCodec.tryDecode(Data()))
        XCTAssertNil(FrameCodec.tryDecode(Data(repeating: 0x52, count: FrameCodec.headerSize)))
        XCTAssertNil(FrameCodec.tryDecode(Data([0x52, 0x44, 0x01])))

        guard let data = FrameCodec.dataFromHex(FrameCodec.goldenFrameHex) else {
            return XCTFail("golden hex must decode")
        }
        var badMagic = data
        badMagic[0] = 0x00
        XCTAssertNil(FrameCodec.tryDecode(badMagic))

        var badVersion = data
        badVersion[2] = 2
        XCTAssertNil(FrameCodec.tryDecode(badVersion))

        var badLength = data
        badLength[20] = 0xFF
        badLength[21] = 0xFF
        badLength[22] = 0xFF
        badLength[23] = 0xFF
        XCTAssertNil(FrameCodec.tryDecode(badLength))

        var badJpeg = data
        badJpeg[24] = 0x00
        XCTAssertNil(FrameCodec.tryDecode(badJpeg))
    }

    // MARK: - StreamSpec

    func testStreamSpecApplyConfigure() {
        XCTAssertEqual(
            StreamSpec.applyConfigure(preset: "high", fps: nil, longEdge: nil, quality: nil),
            StreamSpec.high
        )
        let overridden = StreamSpec.applyConfigure(preset: "high", fps: 10, longEdge: nil, quality: nil)
        XCTAssertEqual(overridden?.preset, "custom")
        XCTAssertEqual(overridden?.fps, 10)
        XCTAssertEqual(overridden?.longEdge, 1280)

        let clamped = StreamSpec.applyConfigure(preset: nil, fps: 999, longEdge: 10, quality: 1)
        XCTAssertEqual(clamped?.fps, StreamSpec.fpsMax)
        XCTAssertEqual(clamped?.longEdge, StreamSpec.longEdgeMin)
        XCTAssertEqual(clamped?.quality, StreamSpec.qualityMin)

        XCTAssertNil(StreamSpec.applyConfigure(preset: "ultra", fps: nil, longEdge: nil, quality: nil))
    }

    func testStreamStateParse() {
        let state = StreamState.parse([
            "preset": "balanced", "fps": 12, "long_edge": 960, "quality": 65,
            "actual_fps": 11.5, "frame_seq": 42, "dropped": 3, "adaptive": "none",
        ])
        XCTAssertEqual(state.spec, StreamSpec.balanced)
        XCTAssertEqual(state.actualFps, 11.5, accuracy: 0.001)
        XCTAssertEqual(state.frameSeq, 42)
        XCTAssertEqual(state.dropped, 3)
    }

    // MARK: - Envelope / messages

    func testEnvelopeParseAndRoundTrip() {
        guard let env = Envelope.parse(#"{"type":"ping","payload":{"echo":123}}"#) else {
            return XCTFail("ping envelope must parse")
        }
        XCTAssertEqual(env.type, MessageType.ping)
        XCTAssertEqual(env.payload["echo"] as? Int, 123)

        guard let encoded = env.encode(),
              let again = Envelope.parse(encoded) else {
            return XCTFail("envelope must round-trip")
        }
        XCTAssertEqual(again.type, env.type)
        XCTAssertEqual(again.payload["echo"] as? Int, 123)

        XCTAssertNil(Envelope.parse(#"{"payload":{}}"#))
        XCTAssertNil(Envelope.parse(#"{"type":"x","id":"012345678901234567890123456789012345"}"#))
        XCTAssertNil(Envelope.parse(#"{"type":"x","payload":[1,2]}"#))
    }

    func testControllerMessages() {
        let hello = ControllerMessages.hello(
            controllerId: "ctl_0123456789abcdef",
            token: "rdt_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ",
            clientName: "iPhone",
            platform: "ios",
            version: "0.1.0"
        )
        XCTAssertEqual(hello.type, MessageType.hello)
        XCTAssertEqual(hello.payload["proto"] as? Int, 1)
        XCTAssertEqual(hello.payload["role"] as? String, "controller")
        XCTAssertEqual(hello.payload["controller_id"] as? String, "ctl_0123456789abcdef")
        let client = hello.payload["client"] as? JSONDict
        XCTAssertEqual(client?["platform"] as? String, "ios")
        XCTAssertEqual(client?["version"] as? String, "0.1.0")

        let request = ControllerMessages.sessionRequest(hostDeviceId: "dev_0123456789abcdef", preset: "balanced", id: "c-1")
        XCTAssertEqual(request.type, MessageType.sessionRequest)
        XCTAssertEqual(request.id, "c-1")
        XCTAssertEqual(request.payload["host_device_id"] as? String, "dev_0123456789abcdef")
        let stream = request.payload["stream"] as? JSONDict
        XCTAssertEqual(stream?["preset"] as? String, "balanced")

        XCTAssertNil(ControllerMessages.streamConfigure(sessionId: "s1", id: "c-2"))
        let configure = ControllerMessages.streamConfigure(sessionId: "s1", id: "c-2", preset: "low")
        XCTAssertEqual(configure?.payload["preset"] as? String, "low")
        XCTAssertEqual(configure?.sessionId, "s1")
    }

    func testCredentialsValidation() {
        XCTAssertTrue(ControllerCredentials.isValid(
            controllerId: "ctl_0123456789abcdef",
            controllerToken: "rdt_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ"
        ))
        XCTAssertFalse(ControllerCredentials.isValid(controllerId: "ctl_XYZ", controllerToken: "rdt_short"))
        XCTAssertFalse(ControllerCredentials.isValid(
            controllerId: "dev_0123456789abcdef",
            controllerToken: "rdt_abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ"
        ))
    }

    // MARK: - InputAction

    func testInputActionBuilders() {
        XCTAssertNotNil(InputAction.pointerClick(x: 0.5, y: 0.5))
        XCTAssertNil(InputAction.pointerClick(x: 1.5, y: 0.5))
        XCTAssertNil(InputAction.pointerClick(x: 0.5, y: 0.5, button: "middle", count: 3))

        let drag = InputAction.pointerDrag(fromX: 0.1, fromY: 0.1, toX: 0.9, toY: 0.9, durationMs: 999_999)
        XCTAssertEqual(drag?.fields["kind"] as? String, InputAction.pointerDrag)
        XCTAssertNil(InputAction.pointerDrag(fromX: -0.1, fromY: 0, toX: 1, toY: 1))

        XCTAssertNotNil(InputAction.key(code: "Enter"))
        XCTAssertNil(InputAction.key(code: "Nope"))
        XCTAssertNotNil(InputAction.key(code: "ArrowUp", action: "down", modifiers: ["ShiftLeft"]))
        XCTAssertNil(InputAction.key(code: "ArrowUp", action: "hold"))

        XCTAssertNotNil(InputAction.text("hello 世界"))
        XCTAssertNil(InputAction.text(""))
    }

    func testInputActionParseRoundTrip() {
        guard let click = InputAction.pointerClick(x: 0.25, y: 0.75) else {
            return XCTFail("click builder must succeed")
        }
        let parsed = InputAction.parse(click.toWire())
        XCTAssertEqual(parsed, click)

        guard let key = InputAction.key(code: "Tab") else {
            return XCTFail("key builder must succeed")
        }
        XCTAssertEqual(InputAction.parse(key.toWire()), key)
        XCTAssertNil(InputAction.parse(["kind": "pointer.click", "x": 0.5]))
        XCTAssertNil(InputAction.parse(["kind": "unknown"]))
    }

    func testCapabilitiesAndInputGating() {
        let capsDict: JSONDict = [
            "backend": [
                "requested": "auto", "active": "nonroot",
                "root_available": false, "remote_switch_allowed": false,
            ],
            "capture": [
                "backend": "mediacodec", "max_fps": 15, "max_long_edge": 1280,
                "secure_content_black": true,
            ],
            "input": [
                "pointer": ["pointer.click", "pointer.drag", "pointer.scroll"],
                "keys": ["Enter", "Back", "DpadUp"],
                "key_injection": "adb_keyevent", "text": "adb_clipboard",
            ],
        ]
        guard let caps = Capabilities.from(capsDict) else {
            return XCTFail("capabilities must parse")
        }
        XCTAssertTrue(caps.hasCaptureBackend)
        XCTAssertEqual(caps.capture.maxFps, 15)
        XCTAssertTrue(ControllerInput.pointerEnabled(caps: caps, kind: InputAction.pointerScroll))
        XCTAssertTrue(ControllerInput.keyEnabled(caps: caps, code: "Enter"))
        XCTAssertFalse(ControllerInput.keyEnabled(caps: caps, code: "F12"))
        XCTAssertTrue(ControllerInput.textEnabled(caps: caps))
        XCTAssertNotNil(ControllerInput.tap(x: 0.5, y: 0.5, caps: caps))
        XCTAssertNotNil(ControllerInput.key(code: "Back", caps: caps))
        XCTAssertNil(ControllerInput.key(code: "F12", caps: caps))

        var noneDict = capsDict
        noneDict["backend"] = [
            "requested": "root", "active": "none", "root_available": false,
            "fallback_reason": "root_denied", "remote_switch_allowed": false,
        ]
        guard let noneCaps = Capabilities.from(noneDict) else {
            return XCTFail("none capabilities must parse")
        }
        XCTAssertFalse(noneCaps.hasCaptureBackend)
        XCTAssertEqual(noneCaps.backend.fallbackReason, "root_denied")
        // tap 只受 input.pointer 门控（与 Kotlin ControllerInput 一致）；无 pointer 能力时为 nil。
        var noPointer = capsDict
        noPointer["input"] = [
            "pointer": [], "keys": ["Enter"], "key_injection": "none", "text": "none",
        ]
        guard let noPointerCaps = Capabilities.from(noPointer) else {
            return XCTFail("caps without pointer must parse")
        }
        XCTAssertNil(ControllerInput.tap(x: 0.5, y: 0.5, caps: noPointerCaps))
    }

    func testInputLimiter() {
        var now: Int64 = 0
        let limiter = ControllerInputLimiter(maxPerSec: 10, burst: 3, nanoClock: { now })
        XCTAssertTrue(limiter.tryAcquire())
        XCTAssertTrue(limiter.tryAcquire())
        XCTAssertTrue(limiter.tryAcquire())
        XCTAssertFalse(limiter.tryAcquire())
        now += 100_000_000 // 100 ms → 1 token at 10/s
        XCTAssertTrue(limiter.tryAcquire())
        XCTAssertFalse(limiter.tryAcquire())
        now += 1_000_000_000
        XCTAssertTrue(limiter.tryAcquire())
        limiter.reset()
        XCTAssertTrue(limiter.tryAcquire())
    }

    // MARK: - RelayEndpoint

    func testRelayEndpointNormalize() {
        XCTAssertEqual(
            RelayEndpoint.normalize("  https://relay.example.com/  ")?.absoluteString,
            "https://relay.example.com"
        )
        XCTAssertEqual(
            RelayEndpoint.normalize("https://relay.example.com/app/?x=1#frag")?.absoluteString,
            "https://relay.example.com/app"
        )
        XCTAssertEqual(
            RelayEndpoint.normalize("https://relay.example.com:8443")?.absoluteString,
            "https://relay.example.com:8443"
        )
        XCTAssertNil(RelayEndpoint.normalize(""))
        XCTAssertNil(RelayEndpoint.normalize("ftp://relay.example.com"))
        XCTAssertNil(RelayEndpoint.normalize("http://relay.example.com"))
    }

    func testRelayEndpointWSURL() {
        let base = URL(string: "https://relay.example.com:8443")!
        XCTAssertEqual(RelayEndpoint.wsURL(for: base)?.absoluteString, "wss://relay.example.com:8443/ws")
        let defaultPort = URL(string: "https://relay.example.com:443")!
        XCTAssertEqual(RelayEndpoint.wsURL(for: defaultPort)?.absoluteString, "wss://relay.example.com/ws")
        let http = URL(string: "http://192.168.1.10:27183")!
        XCTAssertEqual(RelayEndpoint.wsURL(for: http)?.absoluteString, "ws://192.168.1.10:27183/ws")
    }
}
