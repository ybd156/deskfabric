import SwiftUI

/// 根视图：未登录中继账号时显示账号界面；登录后进入中继地址、配对码配对、已配对主机列表与会话界面。
struct RootView: View {
    @StateObject private var model = ControllerAppModel()

    var body: some View {
        Group {
            if model.accountToken == nil {
                AccountView(model: model)
            } else {
                pairingView
            }
        }
        .preferredColorScheme(.dark)
        .fullScreenCover(isPresented: $model.showSession) {
            SessionView(model: model)
        }
    }

    private var pairingView: some View {
        NavigationStack {
            Form {
                accountSection
                hostsSection
                pairSection
                advancedSection
                statusSection
                if model.credentials != nil {
                    Section {
                        Button("忘记配对", role: .destructive) {
                            model.forgetPairing()
                        }
                    } footer: {
                        Text("忘记配对会删除本机的控制器凭据，需重新输入配对码。")
                    }
                }
            }
            .navigationTitle("RD 控制端")
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("刷新") {
                        Task { await model.refreshHosts() }
                    }
                    .disabled(model.accountToken == nil || model.busy)
                }
            }
        }
    }

    /// 已登录的中继账号 + 退出登录（调用 /auth/logout 并清除账号会话与控制器凭据）。
    private var accountSection: some View {
        Section {
            HStack {
                Text("当前账号")
                Spacer()
                Text(model.accountUsername)
                    .foregroundStyle(.secondary)
            }
            Button("退出登录", role: .destructive) {
                model.logout()
            }
            .disabled(model.busy || model.accountBusy)
        } header: {
            Text("中继账号")
        } footer: {
            Text("退出登录会注销中继账号会话，并删除本机的控制器凭据。")
        }
    }

    /// 默认使用内置公网中继（Info.plist `RelayPublicURL`）；只有自建/局域网调试才需要展开修改。
    private var advancedSection: some View {
        Section {
            DisclosureGroup {
                TextField("https://relay.example.com", text: $model.relayURLText)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                    .textContentType(.URL)
            } label: {
                Text("高级设置 · 自建中继")
            }
        } footer: {
            Text("默认已内置中继，无需填写。Release 构建只接受 https://；Debug 构建可填局域网 http:// 地址。")
        }
    }

    private var pairSection: some View {
        Section {
            TextField("6 位数字配对码", text: $model.pairCode)
                .keyboardType(.numberPad)
                .textContentType(.oneTimeCode)
            TextField("控制器名称", text: $model.controllerName)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            Button {
                model.pair()
            } label: {
                HStack(spacing: 8) {
                    if model.busy { ProgressView() }
                    Text(model.busy ? "配对中…" : "配对")
                }
            }
            .disabled(model.busy || model.pairCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        } header: {
            Text("配对")
        } footer: {
            Text("在被控端（电脑 / Android 手机 / Android TV）生成 6 位配对码，再在这里输入完成配对。")
        }
    }

    private var hostsSection: some View {
        Section {
            if model.hosts.isEmpty {
                Text("暂无设备：登录同一账号的主机会自动出现在这里，也可用配对码添加其他设备")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.hosts) { host in
                    hostRow(host)
                        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                            if host.source == HostSource.pairing {
                                Button("解除", role: .destructive) {
                                    model.unpair(host)
                                }
                            }
                        }
                }
            }
            Button {
                Task { await model.refreshHosts() }
            } label: {
                HStack(spacing: 8) {
                    if model.busy { ProgressView() }
                    Text("刷新主机列表")
                }
            }
            .disabled(model.busy)
        } header: {
            Text("我的设备")
        }
    }

    private func hostRow(_ host: HostInfo) -> some View {
        Button {
            if host.online {
                model.connect(host)
            }
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.name.isEmpty ? host.deviceId : host.name)
                        .font(.body.weight(.medium))
                    Text("\(Self.platformLabel(host.platform)) · \(host.sourceLabel) · \(host.online ? "在线" : "离线")")
                        .font(.caption)
                        .foregroundStyle(host.online ? Color.green : Color.secondary)
                    if let pairedAt = host.pairedAt, pairedAt > 0 {
                        Text("配对于 \(Self.pairedAtLabel(pairedAt))")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                Text(host.online ? "连接" : "离线")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(host.online ? Color.accentColor : Color.secondary)
            }
            .opacity(host.online ? 1 : 0.55)
        }
        .buttonStyle(.plain)
        .disabled(!host.online || model.busy)
    }

    private var statusSection: some View {
        Section {
            Text(model.statusText)
                .font(.footnote)
                .foregroundStyle(.secondary)
            if let err = model.errorText {
                Text(err)
                    .font(.footnote)
                    .foregroundStyle(.red)
            }
        } header: {
            Text("状态")
        }
    }

    static func platformLabel(_ value: String) -> String {
        switch value {
        case "windows": return "Windows"
        case "android_phone": return "Android 手机"
        case "android_tv": return "Android TV"
        case "ios": return "iOS"
        case "android": return "Android"
        default: return value
        }
    }

    static func pairedAtLabel(_ timestampMs: Int64) -> String {
        let date = Date(timeIntervalSince1970: TimeInterval(timestampMs) / 1000.0)
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy-MM-dd HH:mm"
        return formatter.string(from: date)
    }
}

#Preview {
    RootView()
}
