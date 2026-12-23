import SwiftUI
import UIKit

/// 原生会话界面：显示远端 JPEG 帧，手势映射为 tap / drag / swipeScroll，提供按键、文字与画质控制。
struct SessionView: View {
    @ObservedObject var model: ControllerAppModel

    @State private var preset: StreamPreset = .balanced
    @State private var textInput: String = ""
    @State private var dragging: Bool = false
    @State private var dragStart: CGPoint = .zero
    @State private var dragStartAt: Date = Date()

    private let keyPad: [(String, String)] = [
        ("Back", "返回"), ("Home", "主页"), ("Enter", "确认"), ("Escape", "Esc"),
        ("Tab", "Tab"), ("Delete", "Del"), ("DpadUp", "↑"), ("DpadDown", "↓"),
        ("DpadLeft", "←"), ("DpadRight", "→"), ("DpadCenter", "OK"), ("Menu", "菜单"),
    ]
    private let keyPadColumns = [
        GridItem(.adaptive(minimum: 44), spacing: 6)
    ]

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            GeometryReader { geo in
                let aspect = imageAspect
                let rect = fittedRect(in: geo.size, aspect: aspect)
                ZStack {
                    if let image = model.frameImage {
                        Image(uiImage: image)
                            .resizable()
                            .interpolation(.medium)
                            .frame(width: max(rect.width, 1), height: max(rect.height, 1))
                            .position(x: rect.midX, y: rect.midY)
                    } else {
                        waitingView
                    }
                }
                .frame(width: geo.size.width, height: geo.size.height)
                .contentShape(Rectangle())
                .gesture(dragGesture(in: rect))
            }
            .ignoresSafeArea()

            VStack(spacing: 0) {
                topBar
                Spacer(minLength: 0)
                bottomBar
            }
        }
        .statusBarHidden(true)
        .onAppear {
            model.clearError()
        }
        .onDisappear {
            if model.showSession == false {
                model.endSession()
            }
        }
    }

    // MARK: - Pieces

    private var imageAspect: CGFloat {
        if let size = model.frameImage?.size, size.height > 0 {
            return size.width / size.height
        }
        return 16.0 / 9.0
    }

    private var waitingView: some View {
        VStack(spacing: 10) {
            if model.snapshot.stage == .failed || model.snapshot.stage == .closed {
                Image(systemName: "exclamationmark.triangle")
                    .font(.title2)
                    .foregroundStyle(.orange)
            } else {
                ProgressView().tint(.white)
            }
            Text(stageLabel)
                .font(.footnote)
                .foregroundStyle(.white.opacity(0.85))
            if let err = model.errorText {
                Text(err)
                    .font(.caption2)
                    .foregroundStyle(.red)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 24)
            }
        }
    }

    private var topBar: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(model.snapshot.hostName?.isEmpty == false ? model.snapshot.hostName! : "远程会话")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.white)
                Text(stageLabel)
                    .font(.caption2)
                    .foregroundStyle(.white.opacity(0.7))
            }
            Spacer()
            Menu {
                ForEach(StreamPreset.allCases) { p in
                    Button(p.title + (p == preset ? " ✓" : "")) {
                        preset = p
                        model.configureStream(p)
                    }
                }
            } label: {
                Label("画质", systemImage: "slider.horizontal.3")
                    .labelStyle(.titleAndIcon)
                    .font(.footnote)
            }
            Button("结束") {
                model.endSession()
            }
            .font(.footnote.weight(.semibold))
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.black.opacity(0.55))
    }

    private var bottomBar: some View {
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                TextField("发送文字到远端", text: $textInput)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .submitLabel(.send)
                    .onSubmit { sendTextNow() }
                Button("发送") { sendTextNow() }
                    .buttonStyle(.borderedProminent)
                    .disabled(textInput.isEmpty || !ControllerInput.textEnabled(caps: model.snapshot.capabilities))
            }
            LazyVGrid(columns: keyPadColumns, spacing: 6) {
                ForEach(keyPad, id: \.0) { item in
                    Button(item.1) {
                        model.sendKey(item.0)
                    }
                    .font(.caption.weight(.medium))
                    .frame(maxWidth: .infinity, minHeight: 34)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 8))
                    .foregroundStyle(.white)
                    .disabled(!ControllerInput.keyEnabled(caps: model.snapshot.capabilities, code: item.0))
                }
            }
            HStack(spacing: 12) {
                Text(frameSummary)
                    .font(.caption2)
                    .foregroundStyle(.white.opacity(0.65))
                Spacer()
                if let err = model.errorText {
                    Text(err)
                        .font(.caption2)
                        .foregroundStyle(.orange)
                        .lineLimit(2)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(.black.opacity(0.55))
    }

    private var stageLabel: String {
        let snap = model.snapshot
        switch snap.stage {
        case .idle: return "未连接"
        case .connecting: return "正在连接中继…"
        case .handshaking: return "正在握手…"
        case .ready: return "已就绪，正在请求会话…"
        case .requesting: return "等待被控端接受…"
        case .inSession:
            return snap.watchOnly ? "会话中（仅观看，无可注入采集后端）" : "会话中"
        case .reconnectWait: return "连接中断，第 \(max(snap.reconnectAttempt, 1)) 次重连…"
        case .closed: return "会话已关闭"
        case .failed: return "连接失败：\(snap.lastErrorCode ?? "UNKNOWN")"
        }
    }

    private var frameSummary: String {
        let snap = model.snapshot
        var parts: [String] = []
        if let st = snap.streamState {
            parts.append("\(st.actualFps) fps")
        }
        parts.append("帧 \(snap.frameSeq)")
        if snap.dropped > 0 { parts.append("丢弃 \(snap.dropped)") }
        if snap.reconnectAttempt > 0 && snap.stage == .reconnectWait {
            parts.append("重连 \(snap.reconnectAttempt)")
        }
        return parts.joined(separator: " · ")
    }

    // MARK: - Gesture mapping

    private func dragGesture(in rect: CGRect) -> some Gesture {
        DragGesture(minimumDistance: 0, coordinateSpace: .local)
            .onChanged { value in
                if !dragging {
                    dragging = true
                    dragStart = value.startLocation
                    dragStartAt = Date()
                }
            }
            .onEnded { value in
                defer { dragging = false }
                guard rect.width > 0, rect.height > 0 else { return }
                let start = value.startLocation
                let nx = normalize(start.x, min: rect.minX, size: rect.width)
                let ny = normalize(start.y, min: rect.minY, size: rect.height)
                let dx = value.translation.width
                let dy = value.translation.height
                let distance = hypot(dx, dy)

                if distance < 12 {
                    model.sendTap(x: nx, y: ny)
                    return
                }

                let caps = model.snapshot.capabilities
                let canScroll = ControllerInput.pointerEnabled(caps: caps, kind: InputAction.pointerScroll)
                let canDrag = ControllerInput.pointerEnabled(caps: caps, kind: InputAction.pointerDrag)
                if canScroll && abs(dy) >= abs(dx) {
                    model.sendSwipeScroll(x: nx, y: ny, dxPx: Double(dx), dyPx: Double(dy))
                } else if canDrag {
                    let ex = normalize(value.location.x, min: rect.minX, size: rect.width)
                    let ey = normalize(value.location.y, min: rect.minY, size: rect.height)
                    let dt = Int(Date().timeIntervalSince(dragStartAt) * 1000)
                    model.sendDrag(fromX: nx, fromY: ny, toX: ex, toY: ey, durationMs: dt)
                }
            }
    }

    private func normalize(_ value: CGFloat, min origin: CGFloat, size: CGFloat) -> Double {
        guard size > 0 else { return 0 }
        return Double(min(max((value - origin) / size, 0), 1))
    }

    private func fittedRect(in size: CGSize, aspect: CGFloat) -> CGRect {
        guard size.width > 0, size.height > 0, aspect > 0 else { return .zero }
        let containerAspect = size.width / size.height
        var w: CGFloat
        var h: CGFloat
        if containerAspect > aspect {
            h = size.height
            w = h * aspect
        } else {
            w = size.width
            h = w / aspect
        }
        return CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
    }

    private func sendTextNow() {
        let value = textInput
        guard !value.isEmpty else { return }
        model.sendText(value)
        textInput = ""
    }
}

#Preview {
    SessionView(model: ControllerAppModel())
}
