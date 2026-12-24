# P2P 直连帧通道（WebRTC DataChannel）

> 状态：v1.6（2026-12-24）· 适用范围：Web PWA 控制端 ↔ Windows PC Agent（host）
> 信令协议见 [PROTOCOL.md](PROTOCOL.md) §10；失败时自动回退中继（relay），对用户无感。

## 1. 设计目标

- **优先直连**：控制端与主机在同一局域网 / 双方 NAT 可打洞时，画面帧走 WebRTC
  DataChannel 点对点传输，不经过中继服务器，降低延迟与中继带宽。
- **不行才中转**：任何一步失败（无 WebRTC、8 秒建连超时、ICE failed、DataChannel 关闭）
  都立刻回退到 WebSocket 二进制帧（现有中继通道），会话不中断。
- **控制面不变**：WS 上的控制消息、输入注入、`stream.state` 统计全程走中继，
  P2P 只承载二进制帧。

## 2. 信令（经中继 WS 转发，见 PROTOCOL §10）

| 消息 | 方向 | payload |
|---|---|---|
| `p2p.offer` | controller → host | `{session_id, sdp:{type:"offer", sdp}}` |
| `p2p.answer` | host → controller | `{session_id, sdp:{type:"answer", sdp}}` |
| `p2p.ice` | 双向 | `{session_id, candidate:{candidate, sdpMid, sdpMLineIndex, usernameFragment} \| null}` |
| `p2p.failed` | 双向 | `{session_id, reason}` |

- 只在已建立的会话内转发，envelope 的 `session_id` 必须与会话一致，方向错误丢弃。
- 中继不解析 SDP，只做长度与形状校验（SDP 上限 32 KB）。

## 3. 建连流程

1. 会话 `session.opened` 后，控制端检查 `capabilities.p2p === true` 且浏览器支持
   `RTCPeerConnection`，否则不发起，直接用中继。
2. 控制端创建 `RTCPeerConnection`（ICE 服务器：`stun:stun.cloudflare.com:3478`、
   `stun:stun.l.google.com:19302`），创建 DataChannel `frames`
   （`ordered:false, maxRetransmits:0`），发送 `p2p.offer`。
3. 主机（PC Agent，`webrtc-rs`）收到 offer → 设置远端描述 → 生成 answer → 发 `p2p.answer`；
   双方通过 `p2p.ice` 交换 trickle 候选。
4. DataChannel `open` 后，主机把二进制帧（24 字节头 + JPEG，与 WS 帧完全同格式，
   `seq` 连续）改由 DataChannel 发送；控制端在 DataChannel 上收到的帧走与 WS 二进制帧
   相同的解码/渲染管线。
5. 状态展示：Web 会话栏的通道徽标显示「P2P 直连」/「中继」。

## 4. 回退与边界

| 触发 | 行为 |
|---|---|
| 8 秒内 DataChannel 未 open | 控制端关闭 PC，发 `p2p.failed(reason:"timeout")`，继续 WS 中继 |
| `connectionState`/`iceConnectionState` 为 `failed`/`disconnected`/`closed` | 同上（`ice_failed`） |
| DataChannel 关闭 | 控制端发 `p2p.failed("dc_closed")`；主机立即恢复 WS 发帧 |
| 主机 `dc.send` 失败 | 主机该帧改走 WS，后续帧回 WS |
| `session.closed` / WS 断开 / 用户断开 | 双方关闭 PC 并清空状态 |
| 对称 NAT / 严格 UDP 防火墙 | ICE 失败 → 自动留在中继，无 TURN 服务器（如需可后续加 TURN） |

## 5. 安全

- P2P 帧通道使用 DTLS-SRTP 加密（WebRTC 内建），主机指纹随 SDP 交换。
- 信令仍经中继鉴权（会话绑定 + 角色方向校验）；中继看不到 DataChannel 内容。
- 仅 STUN，中继仍为控制面与回退通道；未引入任何新的公网监听端口（主机侧临时 UDP）。

## 6. 验证

- `clients/web`：`node --test "tests/*.test.mjs"` → 73 项（含 9 项 `p2p.test.mjs`，假
  `RTCPeerConnection` 覆盖建连、超时、回退、清理）。
- `agents/pc`：`cargo test` → 91 lib + 14 bin（含 7 项 p2p 纯逻辑单测）；
  `cargo test --lib loopback -- --ignored` 本机 loopback 建连验证 DataChannel 收发逐字节一致。
- 真机跨 NAT 场景依赖 STUN 可达性，未在 CI 覆盖。
