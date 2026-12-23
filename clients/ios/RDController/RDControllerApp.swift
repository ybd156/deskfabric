import SwiftUI

/// RD 控制端 iOS 原生客户端（仅控制端）。
///
/// 结构：SwiftUI 配对/主机列表（RootView）+ 原生会话界面（SessionView）；
/// 协议与输入全部由 Swift 实现（ControllerClient / ControllerRestClient / Wire / InputAction / FrameCodec）。
@main
struct RDControllerApp: App {
    var body: some Scene {
        WindowGroup {
            RootView()
        }
    }
}
