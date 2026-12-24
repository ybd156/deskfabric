import SwiftUI

/// 中继账号登录 / 注册界面：未登录或 `/auth/me` 拒绝本机账号会话时显示。
struct AccountView: View {
    @ObservedObject var model: ControllerAppModel

    var body: some View {
        NavigationStack {
            Form {
                accountSection
                submitSection
                if let err = model.accountErrorText {
                    errorSection(err)
                }
                advancedSection
            }
            .navigationTitle("RD 控制端")
        }
        .preferredColorScheme(.dark)
    }

    private var accountSection: some View {
        Section {
            Picker("方式", selection: $model.accountMode) {
                ForEach(AccountMode.allCases) { mode in
                    Text(mode.title).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .disabled(model.accountBusy)

            TextField("用户名", text: $model.accountUsernameInput)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .keyboardType(.asciiCapable)
                .textContentType(.username)
                .disabled(model.accountBusy)

            SecureField("密码", text: $model.accountPassword)
                .textContentType(model.accountMode == .register ? .newPassword : .password)
                .disabled(model.accountBusy)

            if model.accountMode == .register {
                TextField("邀请码（可选）", text: $model.accountSignupCode)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .disabled(model.accountBusy)
            }
        } header: {
            Text(model.accountMode == .login ? "登录中继账号" : "注册中继账号")
        } footer: {
            Text(model.accountMode == .login
                 ? "登录后即可配对被控端。账号会话保存在本机 Keychain，仅用于配对请求。"
                 : "用户名 3-32 位小写字母/数字/_ . -（以字母或数字开头），密码 8-128 位；部分中继需要邀请码。")
        }
    }

    private var submitSection: some View {
        Section {
            Button {
                model.submitAccount()
            } label: {
                HStack(spacing: 8) {
                    if model.accountBusy { ProgressView() }
                    Text(model.accountBusy
                         ? (model.accountMode == .login ? "登录中…" : "注册中…")
                         : (model.accountMode == .login ? "登录" : "注册"))
                }
            }
            .disabled(model.accountBusy || !canSubmit)
        }
    }

    private func errorSection(_ text: String) -> some View {
        Section {
            Text(text)
                .font(.footnote)
                .foregroundStyle(.red)
        } header: {
            Text("错误")
        }
    }

    private var canSubmit: Bool {
        let username = model.accountUsernameInput.trimmingCharacters(in: .whitespacesAndNewlines)
        if username.isEmpty || model.accountPassword.isEmpty { return false }
        return true
    }

    /// 与配对界面一致：默认已内置公网中继，自建/局域网调试才展开修改。
    private var advancedSection: some View {
        Section {
            DisclosureGroup {
                TextField("https://relay.example.com", text: $model.relayURLText)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                    .textContentType(.URL)
                    .disabled(model.accountBusy)
            } label: {
                Text("高级设置 · 自建中继")
            }
        } footer: {
            Text("默认已内置中继，无需填写。Release 构建只接受 https://；Debug 构建可填局域网 http:// 地址。")
        }
    }
}

#Preview {
    AccountView(model: ControllerAppModel())
}
