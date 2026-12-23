# 路线图（ROADMAP）

> 状态：v2（t13 整合，2026-12-23）。MVP 的里程碑状态见 [README.md](../README.md) §8；本文件记录 **post-MVP** 的方向与准入条件。

## MVP（M0–M4）

| 里程碑 | 内容 | 关键约束 | 状态 |
|---|---|---|---|
| M0 架构与协议冻结 | ARCHITECTURE / PROTOCOL / SECURITY / ADR-001 / ADR-002 | 协议 v1 冻结（含 v1.1 勘误） | ✅ |
| M1 Spikes | iOS PWA、Android、TV、PC、Rust | 见 `docs/spikes/*.md` | ✅（未验证项见 TEST_REPORT §6） |
| M2 实现 | relay、PWA+iOS 壳、PC Agent、Android core/phone/TV | 仅经 relay；iOS 只做控制端 | ✅（iOS 壳未编译、Android 未真机） |
| M3 验收 | E2E + 安全验收（TEST_REPORT） | 不可验证项单列 | ✅ 22 用例：21 PASS / 0 FAIL / 1 SKIP |
| M4 整合交付 | README / DEPLOY / CI / GITHUB / 清理 | 不提交密钥与产物 | ✅（t13：脚本、compose、CI、GITHUB、§10） |

**MVP 非目标（不变）**：音频、文件传输、剪贴板、iOS host、**公网 P2P/WebRTC 直连**、多显示器、多 controller 同控、会话恢复、录制回放、账号体系、端到端加密、Tizen/webOS host、TV 作为 controller、macOS/Linux host、游戏手柄。

## post-MVP 候选（不阻塞 MVP）

| # | 主题 | 现状 / 触发条件 | 关联 ADR |
|---|---|---|---|
| P1 | **WebRTC P2P 数据面（ICE/STUN/TURN）** | **post-MVP 可选**：Tunnel 已解决「relay 可达」，P2P 只对「低延迟/省中转带宽」有收益；双端 CGNAT/对称 NAT 下打洞失败 → TURN 回退（仍走中继）。准入：真机测量显示 relay 延迟/带宽是瓶颈，且已有 ADR-003 设计（信令消息、DataChannel 帧封装、TURN 凭据、安全评审） | ADR-003（待建） |
| P2 | 端到端加密（relay 只见密文） | 公网部署且不信任 Cloudflare/relay 时 | ADR-004（原 ADR-003 顺延） |
| P3 | 文件传输 / 剪贴板 / 音频 | 需求确认后排期 | ADR-005 |
| P4 | ~~iOS 原生控制器（Swift 客户端替代 WKWebView 壳）~~ | **已完成（v0.6.0，ADR-003）**：iOS SwiftUI 原生控制端取代 WKWebView 壳；同时交付 Android 手机/TV 原生控制端与 PC `rd-pc-client` egui GUI | ADR-003 |
| P5 | 多 controller 同控、会话恢复/断点续传、录制回放 | 运营需求 | — |
| P6 | 账号体系 / 多租户 / 审计导出 | 多人部署 | — |
| P7 | Android TV `network_adb` 输入增强、多显示器采集 | 平台能力补齐 | — |
| P8 | 集群 / 多实例 relay（共享存储） | 单机容量不足 | — |

## 公网接入路线（ADR-002）

1. **现在（MVP）**：Cloudflare Tunnel（named 稳定 / quick 演示）→ relay `127.0.0.1:27183`；自托管 Caddy/Nginx 为同级备选。
2. **之后（可选）**：WebRTC P2P 数据面（P1）—— 信令仍经 relay（可由 Tunnel 承载），失败回退 relay/TURN；不做「无 relay 的纯 P2P 配对」。
3. 不做：在 MVP 内引入 frp/ngrok 等第三方穿透；把 relay 直接暴露公网明文。
