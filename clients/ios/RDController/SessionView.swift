import SwiftUI
import UIKit

/// 原生会话界面：显示远端 JPEG 帧，手势映射为 tap / drag / swipeScroll，提供按键、文字与画质控制。
struct SessionView: View {
    @ObservedObject var model: ControllerAppModel

    @State private var preset: StreamPreset = .balanced
    @State private var fpsSelection: Int = -1      // -1 = 跟随预设
    @State private var qualitySelection: Int = -1  // -1 = 跟随预设
    @State private var bitrateSelection: Int = -1  // -1 = 跟随预设；0 = 不限
    @State private var showSettings: Bool = false
    @State private var lastAppliedSpecKey: String = ""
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
        .sheet(isPresented: $showSettings) {
            StreamSettingsSheet(
                preset: $preset,
                fpsSelection: $fpsSelection,
                qualitySelection: $qualitySelection,
                bitrateSelection: $bitrateSelection,
                fpsLimit: fpsLimit,
                onPresetChange: {
                    fpsSelection = -1
                    qualitySelection = -1
                    bitrateSelection = -1
                    applyStreamSettings()
                },
                onApply: applyStreamSettings
            )
        }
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
                        fpsSelection = -1
                        qualitySelection = -1
                        bitrateSelection = -1
                        applyStreamSettings()
                    }
                }
            } label: {
                Label("画质", systemImage: "slider.horizontal.3")
                    .labelStyle(.titleAndIcon)
                    .font(.footnote)
            }
            Button {
                showSettings = true
            } label: {
                Label("帧率/画质/码率", systemImage: "gearshape")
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

    /// 被控端可接受的最高帧率：中继 `limits.max_stream_fps` 与采集能力 `capture.max_fps` 的较小值。
    private var fpsLimit: Int {
        let relayLimit = model.snapshot.maxStreamFps > 0 ? model.snapshot.maxStreamFps : StreamSpec.fpsMax
        if let cap = model.snapshot.capabilities?.capture.maxFps, cap > 0 {
            return min(relayLimit, cap)
        }
        return relayLimit
    }

    /// 变更即发送完整 spec：跟随预设的项取当前预设默认值，其余取用户选择。
    private func applyStreamSettings() {
        let base = preset.spec
        let fps = fpsSelection > 0 ? fpsSelection : base.fps
        let quality = qualitySelection > 0 ? qualitySelection : base.quality
        let bitrate = bitrateSelection >= 0 ? bitrateSelection : base.maxBitrateKbps
        let key = "\(preset.rawValue)|\(fps)|\(quality)|\(bitrate)"
        guard key != lastAppliedSpecKey else { return }
        lastAppliedSpecKey = key
        model.configureStream(preset, fps: fps, quality: quality, maxBitrateKbps: bitrate)
    }

    private var frameSummary: String {
        let snap = model.snapshot
        var parts: [String] = []
        if let st = snap.streamState {
            parts.append(String(format: "%.1f fps", st.actualFps))
            if st.actualKbps > 0 {
                parts.append(String(format: "%.1f Mbps", Double(st.actualKbps) / 1000.0))
            }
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

/// 画面参数面板：预设 + 帧率 / 画质 / 码率 三个 Picker，任何变更立即发送完整 stream.configure。
private struct StreamSettingsSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Binding var preset: StreamPreset
    @Binding var fpsSelection: Int
    @Binding var qualitySelection: Int
    @Binding var bitrateSelection: Int
    let fpsLimit: Int
    let onPresetChange: () -> Void
    let onApply: () -> Void

    private let fpsOptions: [Int] = [30, 60, 120, 144, 165]
    private let qualityOptions: [(value: Int, label: String)] = [
        (45, "流畅 45"),
        (55, "标准 55"),
        (65, "高清 65"),
        (75, "超清 75"),
        (85, "原画 85"),
    ]
    private let bitrateOptions: [(value: Int, label: String)] = [
        (0, "不限"),
        (2000, "2 Mbps"),
        (4000, "4 Mbps"),
        (8000, "8 Mbps"),
        (12000, "12 Mbps"),
        (20000, "20 Mbps"),
        (30000, "30 Mbps"),
        (50000, "50 Mbps"),
    ]

    private var presetBitrateLabel: String {
        let kbps = preset.spec.maxBitrateKbps
        if kbps <= 0 { return "不限" }
        return String(format: "%.1f Mbps", Double(kbps) / 1000.0)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("预设", selection: $preset) {
                        ForEach(StreamPreset.allCases) { p in
                            Text(p.title).tag(p)
                        }
                    }
                    .onChange(of: preset) { _ in
                        onPresetChange()
                    }
                } footer: {
                    Text("预设决定长边分辨率（流畅 640 / 均衡 960 / 高清 1280）与默认帧率、画质、码率。切换预设后其余三项回到「跟随预设」。")
                }

                Section {
                    Picker("帧率", selection: $fpsSelection) {
                        Text("跟随预设（\(preset.spec.fps) fps）").tag(-1)
                        ForEach(fpsOptions, id: \.self) { fps in
                            Text(fps > fpsLimit ? "\(fps) fps（超出上限）" : "\(fps) fps")
                                .tag(fps)
                                .disabled(fps > fpsLimit)
                        }
                    }
                    .onChange(of: fpsSelection) { newValue in
                        if newValue > fpsLimit {
                            fpsSelection = -1
                            return
                        }
                        onApply()
                    }
                } footer: {
                    Text("被控端最高 \(fpsLimit) fps（取中继 limits.max_stream_fps 与采集 max_fps 的较小值），超出的档位不可选。")
                }

                Section {
                    Picker("画质", selection: $qualitySelection) {
                        Text("跟随预设（\(preset.spec.quality)）").tag(-1)
                        ForEach(qualityOptions, id: \.value) { item in
                            Text(item.label).tag(item.value)
                        }
                    }
                    .onChange(of: qualitySelection) { _ in
                        onApply()
                    }
                } footer: {
                    Text("画质是 JPEG 编码质量（40–85）：数值越高细节越多，带宽与解码开销也越大。")
                }

                Section {
                    Picker("码率", selection: $bitrateSelection) {
                        Text("跟随预设（\(presetBitrateLabel)）").tag(-1)
                        ForEach(bitrateOptions, id: \.value) { item in
                            Text(item.label).tag(item.value)
                        }
                    }
                    .onChange(of: bitrateSelection) { _ in
                        onApply()
                    }
                } footer: {
                    Text("码率是编码器目标上限（kbps），0 表示不限；实际码率由被控端编码与自适应降档决定。")
                }
            }
            .navigationTitle("画面参数")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("完成") { dismiss() }
                }
            }
        }
    }
}

#Preview {
    SessionView(model: ControllerAppModel())
}
