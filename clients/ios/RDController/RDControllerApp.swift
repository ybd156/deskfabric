import SwiftUI

/// RD 控制端 iOS 壳（t7）。
///
/// 壳只做三件事：承载 `clients/web` 的 PWA、执行导航/ATS 策略、暴露最小原生桥
/// （屏幕常亮 / 触觉 / Keychain token / 设备信息）。所有协议、输入与渲染逻辑都在 PWA 内。
@main
struct RDControllerApp: App {
    var body: some Scene {
        WindowGroup {
            RootView()
        }
    }
}
