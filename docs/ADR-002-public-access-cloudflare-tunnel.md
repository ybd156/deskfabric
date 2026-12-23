# ADR-002：公网接入（Cloudflare Tunnel）与 P2P 边界

| 字段 | 值 |
|---|---|
| 状态 | **已接受（Accepted）— MVP 默认** |
| 日期 | 2026-12-23 |
| 负责 | architect（t15） |
| 关联 | [ARCHITECTURE.md](ARCHITECTURE.md) §8/§12、[SECURITY.md](SECURITY.md) §4/§11、[DEPLOY.md](DEPLOY.md) §2–§8、[ROADMAP.md](ROADMAP.md)、`deploy/cloudflared/` |
| 编号说明 | 原决策索引（ARCHITECTURE §12）把 ADR-002 预留给「WebRTC/P2P」。本 ADR 合并「公网接入 + P2P 边界」两件事：**ADR-002 = 公网接入与 P2P 边界（本文）**；WebRTC/P2P 详细设计顺延为 post-MVP 的 **ADR-003**，后续依次 ADR-004 E2E 加密、ADR-005 文件/剪贴板/音频、ADR-006 iOS 原生控制器。索引已同步。 |

---

## 1. 背景

用户提出「P2P 打洞 / Cloudflare 打洞隧道」。需要回答两个问题，并把 MVP 的公网接入方式冻结下来：

1. MVP 的 relay 如何被公网（尤其 iOS 真机、跨网络）访问，而不需要公网 IP、路由器端口映射或自有服务器？
2. P2P（WebRTC）能不能替代 relay？如果能，什么时候做？

## 2. 术语与边界（先讲清）

| | **Cloudflare Tunnel（cloudflared）** | **真正的 P2P（WebRTC ICE / STUN / TURN）** |
|---|---|---|
| 本质 | **反向隧道**：本机 `cloudflared` 进程**主动出站**（默认 QUIC/UDP 7844，受阻时 HTTP/2 TCP 7844）连到 Cloudflare 边缘；边缘把 `https://<hostname>/…` 经这条已建立的长连接转发到本地 `http://127.0.0.1:27183` | 两端经信令交换 ICE 候选，STUN 发现公网映射后**同时向对方的地址发包**打洞，成功后数据在两台设备之间直连（DTLS-SRTP / SCTP DataChannel） |
| 是否需要公网 IP / 入站端口 | **不需要**。无端口映射、无入站监听、路由器无公网 IP 也行（出站连接可穿透 CGNAT） | 需要至少一端可被直连；**对称 NAT / 双端 CGNAT 下打洞失败**，必须退化到 TURN 中继 |
| 数据路径 | controller → Cloudflare 边缘 → tunnel → **relay** → tunnel → Cloudflare 边缘 → host | controller ↔ host（直连时）；打洞失败时 controller ↔ TURN ↔ host |
| 是不是「P2P」 | **不是**。它是「把本机服务安全暴露到公网的托管 Ingress」；流量仍经 Cloudflare 边缘与自建 relay，relay 仍见明文帧 | 是 |
| 能否替代 relay | 不替代。relay 仍负责设备注册、6 位配对码、token 鉴权、会话授权、输入白名单、转发与限流 | 可替代「数据面」转发，但**信令、配对、鉴权仍要 relay**（Tunnel 可以承载这些信令） |
| 对 MVP 的意义 | **MVP 默认的公网接入方式**（本文决策） | **post-MVP 可选（ADR-003）**；MVP 不做 |

**结论一句话**：Cloudflare Tunnel 解决的是「没有公网 IP 也能把 relay 以 HTTPS/WSS 暴露出去」，不是「打洞」。在双端 CGNAT（ARCHITECTURE H4）下真正的 P2P 依然不可行；CGNAT / 对称 NAT 用户继续走 relay（或 TURN），Tunnel 只负责让 relay 可达 —— 它也可以承载未来 WebRTC 的信令。

## 3. 决策

| # | 决策 | 说明 |
|---|---|---|
| **D1** | **MVP 默认公网接入 = Cloudflare Tunnel（`cloudflared`）** | 把 `https://<hostname>`（`/` PWA 静态、`/api/v1/*` REST、`/healthz`、`/ws` WSS）整体转发到本地 relay，**同源**，无需改协议 |
| **D2** | relay 只监听回环：`RELAY_BIND=127.0.0.1`、`RELAY_PORT=27183`（用户新规：默认端口统一 27183，原 8787；`RELAY_PORT` 可覆盖） | 入站面只有 cloudflared 一个进程；relay 不暴露管理面（无 admin 路由；cloudflared metrics 如需开启只绑 `127.0.0.1:20241`） |
| **D3** | `RELAY_PUBLIC_URL=https://<tunnel-hostname>`，且**仅当 relay 绑定回环时**设 `RELAY_TRUST_PROXY=1` | Origin 同源校验以 PUBLIC_URL 为真源（relay 另有「Origin 主机 == 请求 Host」兜底，quick tunnel 换 URL 时不至于全断）；`RELAY_TRUST_PROXY=1` 让限流/审计按 `X-Forwarded-For` 首跳（Cloudflare 写入的真实客户端 IP）计，**绑 0.0.0.0 时禁止开启**（可被伪造） |
| **D4** | 两种入口并存：**quick tunnel**（`trycloudflare.com`，免账号，演示/冒烟；URL 每次随机、无 SLA、可能被限流 429）与 **named tunnel**（自有域名 + Cloudflare 账号，稳定；生产/正式演示用） | 配置与脚本见 `deploy/cloudflared/`；named 的 `config.yml` 只放占位符，凭据文件在 `~/.cloudflared/`，不入库 |
| **D5** | **默认不在 `/ws` 上启用 Cloudflare Access** | Access 会在边缘拦截无 cookie/JWT 的请求，而 host/PC Agent/Android 的 WSS 与 REST 只带 `hello` 里的设备 token（PROTOCOL §3/§4）。若部署方启用 Access，必须确认真实客户端能通过（例如给 Agent 配 Access service token，并把 PWA 走浏览器登录）；属于部署方选项，见 DEPLOY §6.4 |
| **D6** | **WebRTC P2P 列为 post-MVP 可选（ROADMAP M5 / ADR-003）**；MVP 不做、也不阻塞 | 触发条件：post-MVP 立项 + 真机延迟/带宽/成本数据支持；实现需新增信令消息、DataChannel 帧封装、TURN 回退与独立安全评审 |
| **D7** | 自托管 TLS 反代（Caddy/Nginx + 自有域名）保留为**同级备选** | Cloudflare 不可用/合规不允许时，按 SECURITY §4.2 反代到 `127.0.0.1:27183`，relay 与协议不变 |

## 4. 备选方案对比

| 方案 | 需公网 IP / 入站端口 | TLS 证书 | 穿透 CGNAT | 成本 | 数据路径 | 结论 |
|---|---|---|---|---|---|---|
| **Cloudflare Tunnel（named）** | 否 / 否（出站 QUIC/HTTP2） | Cloudflare 边缘自动 | 是（出站） | 免费额度内可用（需域名） | 客户端→CF 边缘→relay→CF 边缘→host | ✅ **MVP 默认** |
| Cloudflare Tunnel（quick） | 否 / 否 | 自动（trycloudflare.com） | 是 | 免费、无 SLA、URL 随机、可能 429 | 同上 | ✅ 演示 / 冒烟 |
| Caddy/Nginx + 公网 IP | 是 / 是（80/443） | Let's Encrypt 自动 | 否（需公网 IP 或端口映射） | 需服务器/公网 | 客户端→反代→relay→反代→host | ✅ 备选（自托管） |
| ngrok / frp / 同类内网穿透 | 否 / 否 | 视产品 | 是 | 视产品（自带域名/限流） | 客户端→第三方→relay | ⛔ MVP 不引入（多一个第三方依赖；frp 需自备服务器） |
| relay 直接 `0.0.0.0:27183` 明文 | 是 / 是 | 无 | 否 | 0 | 明文 | ⛔ 仅受信局域网；公网禁止（ATS 也会拦 `ws://`） |
| **WebRTC P2P（ICE/STUN/TURN）** | 打洞成功时否；失败需 TURN | DTLS-SRTP | **对称 NAT/CGNAT 下失败** | 自建 STUN/TURN；TURN 有带宽成本 | 直连或经 TURN | 🕒 **post-MVP（ADR-003）** |

## 5. 后果

**正向**
- 免公网 IP、免端口映射、免自签证书；iOS WKWebView 的 ATS 要求（`https://`/`wss://`）天然满足；PWA、REST、WSS 全程同源，`Origin` 校验与 CSP 不变。
- cloudflared 只做出站连接，入站面为 0；relay 绑回环，管理面/数据库不在公网。
- quick tunnel 零账号即可验证整条公网链路；named tunnel 提供稳定域名给 iOS 壳/Agent 配置。

**代价 / 风险（必须知情）**
| 风险 | 说明 | 处置 |
|---|---|---|
| **TLS 终止在 Cloudflare** | Cloudflare 边缘 → cloudflared → relay 这一段在 relay 侧是明文 `http/ws`；relay 本就可见明文帧（MVP 无 E2E），信任链因此**额外包含 Cloudflare 边缘** | SECURITY §4.5/§11；敏感部署改用自托管反代或等 ADR-004 E2E |
| 延迟增加 | 路径多一跳（CF 边缘 ↔ cloudflared ↔ relay）；帧为实时 JPEG，对延迟敏感 | 选就近 Cloudflare colo；真机测量记入 TEST_REPORT；不可接受时改 Caddy 直连 |
| WebSocket 空闲超时 | Cloudflare 边缘会清理长时间无数据的 WS 连接（公开资料约 100 s，**待实网复测**） | 协议心跳 15 s / 超时 30 s（PROTOCOL §9）远短于该阈值：**保持心跳开启，不要为省流量关闭**；断线按 4012 + 自动重连处理 |
| quick tunnel 不稳定 | URL 每次变化；无 SLA；共享出口 IP 可能 429（本机实测见 §6） | 只用于演示/冒烟；正式演示用 named；URL 变化时同步 `RELAY_PUBLIC_URL`（relay 另有 Host 兜底） |
| 单点 | Cloudflare 边缘 / 单个 cloudflared 进程 | named tunnel 可跑多个 replica（同一 tunnel id 多连接）；本地进程由脚本 PID 管理；故障时回退自托管反代 |
| 代理头信任 | `X-Forwarded-For` / `CF-Connecting-IP` 可被客户端伪造，只有 Cloudflare 边缘写入的才可信 | relay 绑 `127.0.0.1` + `RELAY_TRUST_PROXY=1` 才读 XFF 首跳；绝不把 relay 直接暴露在公网同时开 trust_proxy |
| 源站限流叠加 | relay 已有 IP 限流（PROTOCOL §12）；Cloudflare 免费套餐的 WAF/速率限制若再开可能双杀 | 默认只依赖 relay 限流；启用 CF 限流时阈值放宽并留白名单 |
| 合规 | 流量经 Cloudflare 边缘 | 文档写明；企业内网场景用自托管反代 |

## 6. 验证与证据（2026-12-23，本机）

| 检查 | 结果 | 证据 |
|---|---|---|
| cloudflared 安装 | ✅ | `%LOCALAPPDATA%\cloudflared\cloudflared.exe`，`cloudflared version 2026.12.2 (built 2026-12-17T05:15 UTC)` |
| named 配置校验 | ✅ | `cloudflared --config deploy/cloudflared/config.yml tunnel ingress validate` → `OK` |
| ingress 规则匹配 | ✅ | `tunnel ingress rule https://relay.example.com/ws` → `Matched rule #0 → http://127.0.0.1:27183`；`https://other.example.com/` → `Matched rule #1 → http_status:404` |
| 回环基线（stub 源站） | ✅ | `deploy/cloudflared/smoke/smoke.ps1 -Port 8788`：`local_ws_echo PASS`（text + 512 KiB binary，RTT 9 ms / 55.5 ms） |
| quick tunnel 实网 | ⚠️ **未打通** | 本机出口 IP 申请 quick tunnel 返回 `quick tunnel provisioning failed with status 429`（trycloudflare 限流）；多次重试同结果 → 脚本报 `TUNNEL_UNAVAILABLE` 并以 exit 3 结束（不是产品失败） |
| named tunnel 实网 | ⚠️ **未执行** | 需要 Cloudflare 账号 + 域名（`cloudflared tunnel login` 浏览器授权），本环境没有凭据 |
| 512 KiB WS 帧经隧道 | ⚠️ 未验证 | 待 t6 relay 完成后的 t13 隧道冒烟（DEPLOY §7.3 可复现步骤） |

> 说明：本机 `127.0.0.1:8787` 被无关本地服务占用；冒烟脚本用 `-Port 8788` 避开，也顺便验证了 `RELAY_PORT` 覆盖路径。默认端口按用户新规为 **27183**。

## 7. 回退方案（触发即执行）

| 触发 | 回退 | 影响 |
|---|---|---|
| Cloudflare 不可用 / 合规不允许 / 延迟不可接受 | 自托管 TLS 反代（Caddy 自动证书或 Nginx certbot）→ `127.0.0.1:27183`；或带公网 IP 直接反代 | relay/协议/客户端不变，仅换 `RELAY_PUBLIC_URL` 与 DNS |
| quick tunnel 429 / 不可用 | 改用 named tunnel；或本机局域网 + `https://` 自签/内网 CA 演示 | 无代码改动 |
| relay 无法只绑回环（例如需要同时给局域网用） | `RELAY_BIND=0.0.0.0` 仅限受信网络且**关闭** `RELAY_TRUST_PROXY` | 按 SECURITY §4.1 标注风险 |
| P2P 立项被否 / 无收益 | 维持 relay 架构不变（默认结局） | 无 |

## 8. 修订记录

| 日期 | 版本 | 修订 |
|---|---|---|
| 2026-12-23 | 1.0 | 初版：MVP 默认公网接入 = Cloudflare Tunnel（quick 演示 / named 稳定）；relay 绑 127.0.0.1:27183；WebRTC P2P 列 post-MVP（ADR-003 顺延）；原 ADR-002 编号合并；默认端口 8787→27183 同步 |
