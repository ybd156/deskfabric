import SwiftUI

/// 根视图：全屏 WKWebView + 加载/离线覆盖层。
struct RootView: View {
    @StateObject private var model = ShellModel()
    private let bg = Color(red: 0x0b / 255.0, green: 0x12 / 255.0, blue: 0x20 / 255.0)

    var body: some View {
        ZStack {
            bg.ignoresSafeArea()
            WebShellView(model: model).ignoresSafeArea()

            if model.state == .loading {
                ProgressView()
                    .progressViewStyle(.circular)
                    .tint(.white)
                    .padding(14)
                    .background(Color.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 12))
                    .allowsHitTesting(false)
                    .accessibilityLabel("正在连接中继")
            }

            if case .offline(let message) = model.state {
                OfflineOverlay(message: message, retry: { model.retry() })
            }
        }
        .preferredColorScheme(.dark)
    }
}

/// 离线覆盖层：「无法连接中继 · 重试」。重试调用 `ShellModel.retry()` → `webView.load`。
private struct OfflineOverlay: View {
    let message: String
    let retry: () -> Void

    var body: some View {
        ZStack {
            Color(red: 0x0b / 255.0, green: 0x12 / 255.0, blue: 0x20 / 255.0).ignoresSafeArea()
            VStack(spacing: 16) {
                Image(systemName: "wifi.exclamationmark")
                    .font(.system(size: 40, weight: .medium))
                    .foregroundStyle(.white.opacity(0.85))
                Text("无法连接中继")
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(.white)
                Text(message)
                    .font(.footnote)
                    .foregroundStyle(.white.opacity(0.65))
                    .multilineTextAlignment(.center)
                    .lineLimit(4)
                    .padding(.horizontal, 28)
                Button(action: retry) {
                    Text("重试")
                        .font(.body.weight(.semibold))
                        .foregroundStyle(.white)
                        .frame(minWidth: 140, minHeight: 44)
                        .background(Color(red: 0x2f / 255.0, green: 0x6b / 255.0, blue: 0xff / 255.0), in: Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("重试连接中继")
            }
            .padding(24)
        }
    }
}
