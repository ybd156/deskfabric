# 部署与公网接入（DEPLOY）

> 状态：**v2（t13 整合，2026-12-23）**——公网接入（Cloudflare Tunnel）v1 已冻结；§10 补全一键启动脚本、Docker/compose、自托管反代示例与端口/防火墙约定；§7.3/§9 记录真隧道冒烟结果。
> 配套配置与脚本：`deploy/cloudflared/`。决策记录：[ADR-002](ADR-002-public-access-cloudflare-tunnel.md)。

## 1. 部署形态总览

| 形态 | 谁在用 | relay 监听 | 入口 | 状态 |
|---|---|---|---|---|
| 本机开发 | 开发/测试 | `127.0.0.1:27183` | `http://127.0.0.1:27183`（浏览器）/ `ws://127.0.0.1:27183/ws`；一键 `scripts/start-relay.ps1` / `scripts/demo.ps1` | ✅ 允许（仅 loopback） |
| 受信局域网演示 | PC/Android 浏览器 | `0.0.0.0:27183` | `http://<LAN-IP>:27183`（明文，`ws://`） | ⚠️ 仅受信实验网；iOS 不可用（ATS） |
| **公网（MVP 默认）** | iOS 真机、跨网络 | **`127.0.0.1:27183`**（`RELAY_BIND=127.0.0.1`） | **Cloudflare Tunnel** → `https://<tunnel-host>`（PWA + `/api/v1` + `/ws` 同源） | ✅ 本文件 §2–§7 |
| 公网（自托管备选） | 有公网 IP 的服务器 | `127.0.0.1:27183` | Caddy/Nginx 终止 TLS → `https://<your-domain>` | ✅ 同级备选（SECURITY §4.2） |
| Docker（`docker-compose.yml`） | 部署/演示 | 容器内 `0.0.0.0:27183`，宿主发布 `127.0.0.1:27183` | 同上任一入口（cloudflared 在宿主或旁路） | ✅ compose 已校验（§10.3）；镜像构建由 CI `docker` job 覆盖，本机 daemon 未运行未实测 |

**端口约定（用户新规，2026-12-23）**：全仓默认端口 **27183**（原 8787）。`RELAY_PORT` 可覆盖；改端口时同步：relay 的 `RELAY_PORT`、`RELAY_PUBLIC_URL`（含端口）、`deploy/cloudflared/config.yml` 的 `service`（或脚本 `-RelayPort` / `RELAY_PORT`）。
> 本机实测：`127.0.0.1:8787` 曾被无关本地服务占用 —— 换了默认端口后仍需确认 `27183` 空闲：`Get-NetTCPConnection -LocalPort 27183 -State Listen`（Windows）/ `ss -ltnp | grep 27183`（Linux）。

## 2. Cloudflare Tunnel 一览（边界先读）

- **cloudflared 是反向隧道，不是 P2P**：本机 cloudflared 主动出站连 Cloudflare 边缘（默认 QUIC/UDP 7844；被拦时 `--protocol http2` 走 TCP 7844），边缘把 `https://<hostname>` 的请求经隧道转到 `http://127.0.0.1:27183`。**没有公网 IP、没有端口映射、没有入站端口**。
- 流量路径：`controller → Cloudflare 边缘 → cloudflared → relay → cloudflared → Cloudflare 边缘 → host`。relay 仍然是唯一的数据面，**TLS 只在 Cloudflare 边缘终止，relay 看到明文 HTTP/WS 与明文帧**（MVP 无端到端加密，见 SECURITY §4.5/§11）。
- 真正的 P2P（WebRTC ICE/STUN/TURN）不在 MVP（ADR-002 §2、ROADMAP M5）；CGNAT / 对称 NAT 下仍走 relay。
- 托管内容：PWA 静态（`/`）、REST（`/api/v1/*`）、健康检查（`/healthz`）、WebSocket（`/ws`）—— 全部同源，一域名搞定，无 CORS。
- **管理面只走账号鉴权**：v1.7 起 `/api/v1/admin/*` 需要 `role=admin` 的账号 Bearer 令牌（首个注册用户/迁移时最早用户为 admin，可用 `RELAY_ADMIN_USERNAME` 指定）；SQLite 在本地 `data/`；cloudflared 的 metrics（可选）只绑 `127.0.0.1:20241`。

## 3. 安装 cloudflared（一次性）

| 平台 | 命令 | 校验 |
|---|---|---|
| Windows（本机已验证） | `winget install --id Cloudflare.cloudflared` 或直接下载官方 release：`https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe` 放到 `%LOCALAPPDATA%\cloudflared\cloudflared.exe`（本机实际路径） | `cloudflared --version` → 本机为 `2026.12.2 (built 2026-12-17T05:15 UTC)` |
| Windows（choco） | `choco install cloudflared` | 同上 |
| Linux（Debian/Ubuntu） | 按 Cloudflare 官方 apt 仓库（`pkg.cloudflare.com`）安装，或下载 `cloudflared-linux-amd64` 放 `/usr/local/bin/cloudflared` 并 `chmod +x` | `cloudflared --version` |
| Linux（二进制） | `curl -L -o /usr/local/bin/cloudflared https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64 && chmod +x /usr/local/bin/cloudflared` | 同上 |
| macOS | `brew install cloudflared` | 同上 |

脚本查找顺序：`CF_CLOUDFLARED` 环境变量 → `PATH` 中的 `cloudflared` → `%LOCALAPPDATA%\cloudflared\cloudflared.exe` / `%ProgramFiles%\cloudflared\cloudflared.exe`（Windows）或 `/usr/local/bin/cloudflared`（Linux/macOS）。

## 4. 启动 relay（回环 + 公网 URL）

```powershell
# Windows / PowerShell（手工设置；更简单的方式：pwsh -File scripts/start-relay.ps1 -Background -PublicUrl https://relay.example.com）
$env:RELAY_BIND        = '127.0.0.1'                       # 只监听回环
$env:RELAY_PORT        = '27183'                           # 默认即 27183
$env:RELAY_PUBLIC_URL  = 'https://relay.example.com'       # = 浏览器/客户端看到的公网 URL（无尾斜杠）
$env:RELAY_TRUST_PROXY = '1'                               # 仅因上面绑定回环才可信
$env:RELAY_STATIC_DIR  = 'clients/web'                     # PWA 托管（默认自动探测 clients/web）
$env:RELAY_DB_PATH     = './data/relay.db'
# $env:RELAY_ENROLL_SECRET = '<长随机串>'                    # 可选：register 需带 X-Enroll-Secret
```

```bash
# Linux / macOS
export RELAY_BIND=127.0.0.1 RELAY_PORT=27183 \
       RELAY_PUBLIC_URL=https://relay.example.com RELAY_TRUST_PROXY=1
```

| 变量 | 默认（按用户新规） | 说明 |
|---|---|---|
| `RELAY_BIND` | `127.0.0.1` | **公网部署必须回环**；`0.0.0.0` 仅受信局域网且必须 `RELAY_TRUST_PROXY=0` |
| `RELAY_PORT` | `27183` | 端口；改端口同步 PUBLIC_URL 与 tunnel `service` |
| `RELAY_PUBLIC_URL` | `http://127.0.0.1:27183` | 公网部署填 `https://<tunnel-host>`；Origin 校验真源 |
| `RELAY_TRUST_PROXY` | `0` | 反代/隧道后设 `1`（读 `X-Forwarded-For` 首跳作为客户端 IP） |
| `RELAY_ALLOWED_ORIGINS` | 空 | 额外允许的浏览器 Origin（逗号分隔，默认仅 PUBLIC_URL/同 Host） |
| `RELAY_ENROLL_SECRET` | 空 | 非空时 `POST /api/v1/devices/register` 需 `X-Enroll-Secret` |
| 其余（尺寸/帧/限流/审计） | 见 ARCHITECTURE §8.2 | 协议常量，不建议改 |

`deploy/cloudflared/relay.env.example` 是可复制的占位版本（不含真实密钥，`.env` 已 gitignore）。

## 5. 启动 tunnel

### 5.1 quick tunnel（免账号，演示 / 冒烟）

```powershell
# Windows：启动 cloudflared 并等 trycloudflare URL（写入 deploy/cloudflared/run/quick-url.txt）
deploy\cloudflared\start-tunnel.ps1 -Mode quick -RelayPort 27183
# 输出形如 PUBLIC_URL=https://<随机>.trycloudflare.com —— 拿它设 RELAY_PUBLIC_URL 后启动 relay
deploy\cloudflared\stop-tunnel.ps1
```

```bash
# Linux / macOS
deploy/cloudflared/start-tunnel.sh quick 27183 2>/dev/null || true   # 说明见脚本头
./deploy/cloudflared/stop-tunnel.sh
```

等价的手工命令：`cloudflared tunnel --url http://127.0.0.1:27183 --no-autoupdate`。
> quick tunnel 无 SLA、URL 每次变化、共享出口 IP 可能 429（本机实测见 §9）。只用于演示/冒烟；正式演示用 named。

### 5.2 named tunnel（稳定域名，需 Cloudflare 账号 + 域名）

```bash
# 一次性 setup（凭据只落在 ~/.cloudflared/，不入库）
cloudflared tunnel login                       # 浏览器授权该域名
cloudflared tunnel create rd-relay             # 产出 tunnel ID + ~/.cloudflared/<id>.json
cloudflared tunnel route dns rd-relay relay.example.com
# 把 tunnel ID 与 credentials-file 写进 deploy/cloudflared/config.yml（占位符 REPLACE_WITH_*）
cloudflared --config deploy/cloudflared/config.yml tunnel ingress validate   # 期望 OK
```

```powershell
deploy\cloudflared\start-tunnel.ps1 -Mode named -TunnelName rd-relay
deploy\cloudflared\stop-tunnel.ps1
```
```bash
deploy/cloudflared/start-tunnel.sh named rd-relay
deploy/cloudflared/stop-tunnel.sh
```

`deploy/cloudflared/config.yml` 要点（已校验，§9）：
- `ingress[0].hostname = relay.example.com` → `service: http://127.0.0.1:27183`（WebSocket `/ws` 自动按 `http://` 源代理，无需单独规则）；`ingress[-1]` 兜底 `http_status:404`（其它 hostname 在边缘直接拒绝）。
- `originRequest`: `connectTimeout: 5s`、`noHappyEyeballs: true`、`tcpKeepAlive: 30s`、`keepAliveTimeout: 90s`、`keepAliveConnections: 100`。
- `protocol: http2`（可选）：出站 UDP 7844 被拦时启用（走 TCP 7844）。
- `credentials-file` / `tunnel` 用占位符；真实值只在部署机本地文件里。
- 可选 `metrics: 127.0.0.1:20241`（只绑回环）。

### 5.3 文件清单与运行期产物

| 路径 | 作用 |
|---|---|
| `deploy/cloudflared/config.yml` | named tunnel 的 ingress 配置（占位符） |
| `deploy/cloudflared/relay.env.example` | relay + tunnel 环境变量占位（复制为 `.env` 使用） |
| `deploy/cloudflared/start-tunnel.ps1` / `stop-tunnel.ps1` | Windows 启停（PID 文件 `run/tunnel.pid`，日志 `run/tunnel*.log`） |
| `deploy/cloudflared/start-tunnel.sh` / `stop-tunnel.sh` | Linux/macOS 启停（同上） |
| `deploy/cloudflared/smoke/` | 冒烟：`origin_stub.mjs`（零依赖 Node HTTP+WS 回显源站）、`ws_echo_client.mjs`（Node ≥22 内置 WebSocket）、`smoke.ps1` |
| `deploy/cloudflared/run/` | **运行时产物**：PID、日志、`quick-url.txt`、`smoke-results.txt` —— 已 gitignore，不提交 |

## 6. 安全与运维

### 6.1 信任边界与明文
- TLS 终止在 **Cloudflare 边缘**；`Cloudflare 边缘 → cloudflared → relay` 为回环上的明文 `http/ws`；relay 仍能看到明文控制消息、输入与 JPEG 帧（MVP 无 E2E）。新增信任方 = Cloudflare 边缘（SECURITY §4.5、§11）。
- 需要「不信任第三方边缘」时：改用自托管 Caddy/Nginx（§1 备选）或等 ADR-004 E2E。
- 安全响应头（HSTS/CSP/nosniff 等）由 relay 设置；Cloudflare 的 SSL/TLS 模式应为 **Full (strict)**（或经 tunnel 的默认模式），不要设成 Flexible。

### 6.2 不暴露管理面
- admin 接口（`/api/v1/admin/*`）仅接受 admin 账号令牌（非 admin → 403，未登录 → 401）；`/healthz` 仅返回 `{status:"ok",...}`；SQLite 在本地；日志不写 token/配对码/输入文本。
- cloudflared metrics（若启用）只绑 `127.0.0.1:20241`；不要 `--metrics 0.0.0.0:...`。
- 不要把 `data/`、`.env`、`~/.cloudflared/*.json` 提交或打包进镜像。

### 6.3 代理头与 relay 信任
| 头 | Cloudflare 是否提供 | relay 用法 |
|---|---|---|
| `CF-Connecting-IP` | 是（真实客户端 IP） | 当前不直接读取；保留为后续审计字段 |
| `X-Forwarded-For` | 是（边缘写入客户端 IP；客户端自带的会被边缘处理） | `RELAY_TRUST_PROXY=1` 时取**首跳**作为限流/审计 IP（`relay/src/http.rs` `resolve_client_ip`） |
| `X-Forwarded-Proto` | 是（`https`） | 仅作信息；relay 不做基于 scheme 的重定向 |
| `Host` | 保留为 `relay.example.com` | `origin_allowed` 以 `RELAY_PUBLIC_URL` 或「Origin 主机 == Host」为准 |

> 规则：**`RELAY_TRUST_PROXY=1` 只在 `RELAY_BIND=127.0.0.1` 时使用**；若 relay 直接暴露 `0.0.0.0`，任何客户端都能伪造 `X-Forwarded-For` 绕过 IP 限流。

### 6.4 Cloudflare Access（可选，默认关闭）
- 默认**不启用**：`/ws` 与 `/api/v1/*` 由 relay 的 token/配对鉴权保护；Access 会拦截没有 Access cookie/JWT 的请求，host/PC/Android Agent 的 WSS/REST 只带设备 token，会被挡。
- 如要启用：对整个 hostname 加 Access 策略，并给每个 Agent 配 **Access service token**（`CF-Access-Client-Id` / `CF-Access-Client-Secret` 头），PWA 走浏览器登录（cookie）；**注意 M2 阶段 Agent 尚未实现这两个头**，启用前需先实现/确认。
- 可只在边缘对 `/`（PWA 静态）加 WAF 规则/地区限制，不要只保护 `/ws` 而漏 REST。

### 6.5 Origin / CORS
- 浏览器 WS 升级与 `POST /api/v1/pairing/claim` 校验 `Origin`：必须等于 `RELAY_PUBLIC_URL` 的源（或 `RELAY_ALLOWED_ORIGINS`），否则 403（relay 已实现，SECURITY §4.4）。`RELAY_PUBLIC_URL` 写错（例如还写着 `http://127.0.0.1:27183`）且 Host 不匹配时，PWA 的 WS 会 403。
- 同源部署 → `/api/v1/*` 不返回 `Access-Control-Allow-Origin`；不要为了跨域再开 `*`。CORS 预检（OPTIONS）由 relay 的 404/无 CORS 头自然拒绝 cross-origin 调用。
- Cloudflare 的「Always Use HTTPS」可开；「Automatic HTTPS Rewrites」可开；不要加会改写 `/ws` 响应头的 Transform Rule。

### 6.6 WebSocket：超时、心跳、消息大小
- 协议心跳：client 每 15 s 发 `ping`，30 s 无入站 → relay close 4012（PROTOCOL §9）。Cloudflare 边缘会清理长时间空闲的 WS 连接（公开资料约 100 s，待实网复测）→ **保持心跳，不要为省流量关闭**；断线由客户端自动重连并在 relay 侧清理会话。
- 单帧大小：二进制帧 ≤ **512 KiB**（`MAX_FRAME_BYTES`，PROTOCOL §7）；控制消息 ≤ 64 KiB；WS 单消息硬上限 1 MiB（超 → 1009）。这些都在 relay 端校验，tunnel 不改写载荷。
- `stream.configure` 默认 12 fps / 长边 960（PROTOCOL §8）；公网带宽有限时由控制器降档即可，无需改隧道。
- cloudflared 的 `keepAliveTimeout: 90s` 只作用于回源的空闲 HTTP 连接，不影响已升级的 WS。

### 6.7 限流
- relay 侧：注册 5/min、claim 10/min、配对码 5 次错即作废、生成码 5 s 间隔 / 10 次每小时、input 60/s（burst 120）、`stream.configure` 5/s、`mode.set` 2 s 间隔（PROTOCOL §12）。`RELAY_TRUST_PROXY=1` 后按真实客户端 IP（XFF 首跳）计。
- Cloudflare 侧（可选）：Security → WAF → Rate limiting rules 可对 `/api/v1/pairing/claim` 加一道，但阈值要宽于 relay（例如 30/min），避免与 relay 限流叠加误杀；不要对 `/ws` 做请求数限流（会断长连接）。
- 大量 429：先看是 relay 还是 trycloudflare 的（`quick tunnel provisioning failed with status 429` 是后者，仅影响建隧道）。

### 6.8 日志与隐私
- cloudflared 日志只记录请求元数据（URL 路径/状态）；`/ws` 升级后无 URL 参数，token 只在 `hello` 帧内（PROTOCOL §3）→ 不进访问日志。
- 仍需按 SECURITY §8/§9 抽检日志：无 token、配对码、输入文本明文。

## 7. 验证（可复现步骤）

### 7.1 静态校验（无需账号）
```powershell
cloudflared --version
cloudflared --config deploy/cloudflared/config.yml tunnel ingress validate      # 期望 OK
cloudflared --config deploy/cloudflared/config.yml tunnel ingress rule https://relay.example.com/ws   # 期望 Matched rule #0 → http://127.0.0.1:27183
cloudflared --config deploy/cloudflared/config.yml tunnel ingress rule https://other.example.com/      # 期望 http_status:404
```

### 7.2 冒烟脚本（源站 stub → quick tunnel → HTTPS → WSS）
```powershell
pwsh -NoProfile -File deploy/cloudflared/smoke/smoke.ps1 -Port 27183
# 端口被占时换空闲端口：-Port 27184
```
输出 `SMOKE|<项>|PASS|FAIL|SKIPPED|<证据>`；结果同时写 `deploy/cloudflared/run/smoke-results.txt`。
- exit 0 = 回环基线 + 公网隧道全通过；
- exit 3 = 回环基线通过、`TUNNEL_UNAVAILABLE`（未装 cloudflared、或 trycloudflare 429/被拦）；
- exit 1 = 真的失败。

### 7.3 真 relay 经隧道的冒烟步骤（t13 已执行 quick 模式，结果见文末）
1. 启动 relay：`RELAY_BIND=127.0.0.1 RELAY_PORT=27183 RELAY_TRUST_PROXY=1 RELAY_PUBLIC_URL=<tunnel-url>`。
2. `deploy\cloudflared\start-tunnel.ps1 -Mode quick`（或 named）→ 拿 `PUBLIC_URL`。
3. `GET https://<tunnel-url>/healthz` → 200 `{"status":"ok",...}`；`GET https://<tunnel-url>/` 返回 PWA `index.html`。
4. 用 `deploy/cloudflared/smoke/ws_echo_client.mjs` 的同类脚本或 QA 的 WS 客户端连 `wss://<tunnel-url>/ws`：hello → 配对 → 会话 → 双向帧（512 KiB 边界、64 KiB 控制消息、输入）。
5. 负向：带不在白名单的 `Origin` 头做 WS 升级 → 403；`pairing/claim` 超频 → 429（验证 XFF 取到真实 IP，而非 127.0.0.1）。
6. 记录：延迟（{本地直连, 经隧道} 的帧 RTT 中位数）、丢帧、重连次数、WS 空闲断开时间（确认 ≥ 心跳间隔的若干倍）。

**t13 执行结果（2026-12-23 16:26）**：`deploy\cloudflared\start-tunnel.ps1 -Mode quick -RelayPort 27183` 仍返回 `quick tunnel provisioning failed with status 429`（trycloudflare 限流，exit 2，累计第 4 次失败）；named tunnel 需 Cloudflare 账号 + 域名（无凭据，未执行）。因此 §7.3 的 3–6 步**未在隧道上实跑**；等价链路（relay + 节点 WS 客户端）已在 `tests/e2e` 的 22 个用例中覆盖。隧道可用后按上列 1–6 步补跑即可，不需要改任何配置。

### 7.4 iOS 真机
- `RELAY_PUBLIC_URL` 用 `https://<tunnel-host>`（ATS 要求）；iOS 壳内 WKWebView 直接打开该 URL；无需自签证书。

## 8. 故障排查

| 现象 | 原因 | 处置 |
|---|---|---|
| `quick tunnel provisioning failed with status 429` | trycloudflare 对该出口 IP 限流 | 稍后重试；换网络（手机热点）；或改用 named tunnel |
| cloudflared 起不来、日志 `failed to dial to edge with quic` | 出站 UDP 7844 被拦 | `--protocol http2`（或 config `protocol: http2`），走 TCP 7844 |
| 浏览器打开 `https://<host>` 显示 Cloudflare 1033/502 | 隧道不在线，或 relay 未监听 127.0.0.1:27183 | `Get-Process cloudflared`、`run/tunnel*.log`；确认 relay 的 `RELAY_PORT` 与 config `service` 一致 |
| PWA 的 WS 升级 403 | `RELAY_PUBLIC_URL` 不是 `https://<host>` 且 Origin 主机 ≠ Host | 设 `RELAY_PUBLIC_URL=https://<host>`（named 时固定，别写 `http://127.0.0.1:27183`） |
| 请求全是 429 且日志里 IP 是 127.0.0.1 | `RELAY_TRUST_PROXY` 未开 | 设 `RELAY_TRUST_PROXY=1`（仅回环绑定时） |
| `RELAY_PORT` 改了但隧道 502 | config.yml `service` / 脚本 `-RelayPort` 未同步 | 三处一致：relay 的 `RELAY_PORT`、public URL 端口、tunnel 目标 |
| 端口占用（本机 8787 曾有无关服务） | 默认端口被占 | `RELAY_PORT=27184` + 同步 PUBLIC_URL/隧道目标（见 §1） |
| 域名访问 404（`http_status:404`） | 访问的 hostname 不在 ingress 规则里 | 用 config.yml 里的 `hostname`，或补规则并重新 `ingress validate` |
| iOS 打不开（ATS） | 用了 `http://` 或自签 | 必须 `https://` + 公网受信证书（Tunnel 或 Let's Encrypt） |

## 9. 当前环境验证记录（2026-12-23）

| 项 | 结果 | 备注 |
|---|---|---|
| cloudflared 安装 | ✅ 2026.12.2 | `%LOCALAPPDATA%\cloudflared\cloudflared.exe` |
| ingress `validate` / `rule` | ✅ | 见 §7.1 输出 |
| 回环基线（stub + 512 KiB WS echo） | ✅ | `local_ws_echo PASS`（text RTT 9 ms，512 KiB RTT 55.5 ms） |
| quick tunnel 实网 | ⚠️ 未打通 | `status 429`（trycloudflare 限流，重试 3 次同结果）→ `SMOKE|tunnel|SKIPPED|TUNNEL_UNAVAILABLE`，exit 3 |
| named tunnel 实网 | ⚠️ 未执行 | 需 Cloudflare 账号 + 域名（浏览器授权），本环境无凭据 |
| 真 relay 经隧道 | ⚠️ 未执行 | quick tunnel 第 4 次仍 `status 429`；named tunnel 无凭据；步骤见 §7.3，等价链路由 `tests/e2e` 覆盖 |
| relay 一键启动 / 演示脚本 | ✅ | `scripts/start-relay.ps1 -Background -DebugBuild` → `/healthz` 200；`scripts/demo.ps1 -WithPcAgent -NoBrowser -DebugBuild` → relay + PC Agent + 配对码，`-Stop` 干净退出 |
| `scripts/verify.ps1` 全量验证 | ✅ | rd-protocol 13、relay 29、pc lib 48、web 单测、iOS static 15/15、Android static 15/15、e2e 21 PASS / 0 FAIL / 1 SKIP（共 22），日志 `data/verify-run.log` |
| `docker compose config` | ✅ | `docker-compose.yml` 语法与变量展开校验通过；本机 Docker daemon 未运行，镜像构建由 CI `docker` job 覆盖 |
| 本机 8787 端口 | 被无关服务 `q-dash-server` 占用 | 因此冒烟用 `-Port 8788`；默认已改 27183 |

## 10. 一键启动、容器、反代与 CI（t13）

### 10.1 本机一键启动

```powershell
# 前台/后台启动 relay（默认 127.0.0.1:27183，release；-DebugBuild 用 debug 二进制）
pwsh -File scripts/start-relay.ps1 -Background
pwsh -File scripts/start-relay.ps1 -Background -DebugBuild -PublicUrl https://relay.example.com
# 停止（按 data/relay.pid）
pwsh -File scripts/start-relay.ps1 -Stop

# 一键演示：relay +（可选）PC Agent + 6 位配对码 + 打开 PWA
pwsh -File scripts/demo.ps1 -WithPcAgent
pwsh -File scripts/demo.ps1 -Stop
```

- 脚本参数：`start-relay.ps1 [-Port 27183] [-Bind 127.0.0.1] [-PublicUrl URL] [-EnvFile path] [-DebugBuild] [-NoBuild] [-ForceBuild] [-Background] [-Stop]`；`.env` 查找顺序 `-EnvFile` > `relay/.env` > `deploy/cloudflared/.env`，已存在的进程环境变量优先。
- 默认值：`RELAY_BIND=127.0.0.1`、`RELAY_PORT=27183`、`RELAY_STATIC_DIR=<repo>\clients\web`、`RELAY_DB_PATH=<repo>\data\relay.db`、`RELAY_PUBLIC_URL=http://<bind>:<port>`。
- 后台运行写 `data/relay.pid`、`data/relay.log`、`data/relay.err.log`；`demo.ps1` 额外写 `data/pc-agent.pid`。这些文件与 `data/` 均不入库。
- bash 版本：`scripts/start-relay.sh`、`scripts/verify.sh`（同参数；`sh -n` 通过，本机无 bash 未实跑）。

### 10.2 自托管反代（TLS 终止，WebSocket 升级）

relay 监听 `127.0.0.1:27183`，由反代对外提供 HTTPS/WSS：

```env
RELAY_BIND=127.0.0.1
RELAY_PORT=27183
RELAY_TRUST_PROXY=1
RELAY_PUBLIC_URL=https://relay.example.com
```

**Caddy**（自动 HTTPS；`flush_interval -1` 关闭响应缓冲，保证帧实时转发）：

```caddyfile
relay.example.com {
    encode zstd gzip
    reverse_proxy 127.0.0.1:27183 {
        flush_interval -1
    }
}
```

**Nginx**（需显式转发 Upgrade/Connection，关闭 `/ws` 的缓冲与读写超时）：

```nginx
map $http_upgrade $connection_upgrade { default upgrade; '' close; }
server {
    listen 443 ssl http2;
    server_name relay.example.com;
    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;

    location /ws {
        proxy_pass http://127.0.0.1:27183;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }
    location / {
        proxy_pass http://127.0.0.1:27183;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
    }
}
```

### 10.3 Docker 与 docker-compose

```powershell
docker compose config -q          # 校验（本机已通过）
docker compose up --build -d      # 构建并后台启动；镜像基于 deploy/docker/relay.Dockerfile（多阶段：rust:1-bookworm 构建 → debian:bookworm-slim 运行）
docker compose logs -f relay
curl.exe http://127.0.0.1:27183/healthz
docker compose down
```

- 镜像内：relay 监听 `0.0.0.0:27183`，静态文件在 `/app/web`（即 `clients/web/`），数据卷 `rd-relay-data:/data`，非 root 用户（uid 10001），带 `HEALTHCHECK`。
- 宿主只发布 `127.0.0.1:27183:27183`；需要公网时由宿主上的 cloudflared（§7）或 §10.2 的反代接入。
- `RELAY_PUBLIC_URL` 等变量通过环境或根目录 `.env` 传入（`docker compose` 自动读取；`.env` 不入库）。
- 本机 Docker daemon 未运行，**镜像构建未在本机实测**；CI 的 `docker` job 做 `compose config` + `docker build` + 容器启动健康检查。

### 10.4 端口与防火墙

| 场景 | 入站端口 | 说明 |
|---|---|---|
| 本机开发 / 演示 | 无 | 只监听 `127.0.0.1:27183` |
| 自托管反代（同机） | TCP 443（+80 用于 ACME） | relay 仍只听 loopback；Windows 防火墙仅放行 443 |
| 局域网直连（无 TLS） | TCP 27183（专用网络） | 仅受信网络使用；`RELAY_BIND=0.0.0.0` 且 `RELAY_PUBLIC_URL=http://<lan-ip>:27183`；不要暴露到公网 |
| Cloudflare Tunnel | 无 | cloudflared 出站连接，无需开端口 |

### 10.5 一键验证与 CI

```powershell
pwsh -File scripts/verify.ps1        # 参数：-SkipE2E -SkipPc -SkipCargo
```

依次执行：rd-protocol 单测 → relay 单测 → PC Agent 单测（Windows）→ PWA 单测 → iOS 静态检查 → Android 静态检查 → relay debug 构建 → `tests/e2e`。2026-12-23 本机结果：**全过**（13 / 29 / 48 / web / 15/15 / 15/15 / build / 21 PASS·0 FAIL·1 SKIP），日志 `data/verify-run.log`。

CI 见 `.github/workflows/ci.yml`（4 个 job：`rust`、`node`、`pc-agent`、`docker`），与本地命令的对应关系与 Secrets 规则见 `docs/GITHUB.md`。

## 11. 生产默认中继 relay.683868.xyz（自托管，2026-12-24 上线）

四端客户端已内置 `https://relay.683868.xyz` 为默认中继（装机即用）。本节记录这台中继的部署形态，便于复现与升级。

| 项 | 值 |
|---|---|
| 服务器 | `192.168.150.100`（内网），公网 IP `203.88.113.214`；Debian 12，2C / 2G + 5G swap |
| 域名 | `relay.683868.xyz` → A 记录指向 `203.88.113.214`（当前经 Cloudflare **代理 / 橙云**：`104.21.29.64`、`172.67.148.139`；灰云直连也可，见 11.4） |
| 进程 | systemd `deskfabric-relay.service`，`/opt/deskfabric-relay/relay`，只监听 `127.0.0.1:27183` |
| 反代 | 1Panel OpenResty 容器（host 网络）：`/opt/1panel/www/conf.d/relay.683868.xyz.conf` + `/opt/1panel/www/sites/relay.683868.xyz/proxy/root.conf` |
| 证书 | `/opt/1panel/www/sites/relay.683868.xyz/ssl/{fullchain.pem,privkey.pem}`（DNS 生效前为自签占位，之后换 ACME） |
| 静态 PWA | `/opt/deskfabric-relay/web`（CI 产物 `relay-linux.tar.gz` 自带 `web/`） |
| 数据库 | `/opt/deskfabric-relay/relay.db`（SQLite） |

systemd 环境变量：

```ini
Environment=RELAY_BIND=127.0.0.1
Environment=RELAY_PORT=27183
Environment=RELAY_DB_PATH=/opt/deskfabric-relay/relay.db
Environment=RELAY_PUBLIC_URL=https://relay.683868.xyz
Environment=RELAY_TRUST_PROXY=1
Environment=RELAY_STATIC_DIR=/opt/deskfabric-relay/web
Environment=RELAY_LOG_LEVEL=info
```

账号体系（2026-12-24 起 relay 默认开启）：`RELAY_REQUIRE_ACCOUNT=1`（默认）要求 host 注册与配对码领取都带账号会话 `Bearer rdu_...`；`RELAY_ALLOW_REGISTRATION=1`（默认）允许应用内自助注册；建议在 systemd 里加 `Environment=RELAY_SIGNUP_CODE=<邀请码>` 收紧注册，或设 `RELAY_ALLOW_REGISTRATION=0` 关闭自助注册。其余可选项：`RELAY_SESSION_TTL_DAYS=30`、`RELAY_MAX_HOSTS_PER_USER=20`、`RELAY_AUTH_PER_MIN=20`。旧版本客户端（无登录界面）在账号模式下无法注册/配对，升级客户端即可；已有 host/controller 身份与配对关系不受影响（`user_id` 为空的历史 host 仍可被任一已登录账号凭配对码领取）。

OpenResty 反代（`proxy/root.conf`，必须保留 Upgrade/Connection 与长超时，`proxy_buffering off` 保证帧实时）：

```nginx
location ^~ / {
    proxy_pass http://127.0.0.1:27183;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $http_connection;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_http_version 1.1;
    proxy_read_timeout 3600s;
    proxy_send_timeout 3600s;
    proxy_buffering off;
    client_max_body_size 8m;
}
```

一键部署脚本见 `deploy/relay-server/setup-relay-server.sh`（上传 `relay-linux.tar.gz` 后 `ssh root@<host> 'bash -s' < deploy/relay-server/setup-relay-server.sh`）。

### 11.1 升级 relay

```powershell
gh run download <run-id> -n relay-linux -D artifacts\relay-linux
scp artifacts\relay-linux\relay-linux.tar.gz root@192.168.150.100:/opt/deskfabric-relay/
ssh root@192.168.150.100 'cd /opt/deskfabric-relay && tar -xzf relay-linux.tar.gz && systemctl restart deskfabric-relay && sleep 1 && systemctl is-active deskfabric-relay && curl -s http://127.0.0.1:27183/healthz'
```

CI（`.github/workflows/native-build.yml` 的 `relay-linux` job）每次推送都会产出 `relay-linux.tar.gz`（`relay` + `clients/web`）。

### 11.2 签发正式证书（DNS 生效后）

```bash
# 服务器上：HTTP-01 webroot 与 vhost 中 /.well-known/acme-challenge 一致
/root/.acme.sh/acme.sh --issue -d relay.683868.xyz -w /opt/1panel/apps/openresty/openresty/root --keylength ec-256
/root/.acme.sh/acme.sh --install-cert -d relay.683868.xyz --ecc \
  --fullchain-file /opt/1panel/www/sites/relay.683868.xyz/ssl/fullchain.pem \
  --key-file /opt/1panel/www/sites/relay.683868.xyz/ssl/privkey.pem \
  --reloadcmd "docker exec 1Panel-openresty-vb9a nginx -s reload"
```

（若 Cloudflare 走代理，HTTP-01 会打到 Cloudflare 边缘；此时用 DNS-01：`acme.sh --issue --dns dns_cf -d relay.683868.xyz`，需有效 `CF_Token`。）

### 11.3 验证

```powershell
curl.exe https://relay.683868.xyz/healthz                 # → {"devices_online":0,"proto":1,"status":"ok",...}
# 本机自测（DNS 未生效时）：curl -sk --resolve relay.683868.xyz:443:127.0.0.1 https://relay.683868.xyz/healthz
# WebSocket 升级（HTTP/1.1）：101 Switching Protocols
curl.exe -i --http1.1 -H "Connection: Upgrade" -H "Upgrade: websocket" -H "Sec-WebSocket-Version: 13" -H "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==" https://relay.683868.xyz/ws
```

2026-12-24 实测（服务器本机 `--resolve`）：`/healthz` 200、`/ws` 101、80→443 301、relay `active`。

2026-12-24 00:52（配好 DNS + 证书后，从本机经公网）：

```
https://relay.683868.xyz/healthz  → 200 {"devices_online":0,"proto":1,"status":"ok",...}（CF 边缘证书校验通过）
https://relay.683868.xyz/ws       → HTTP/1.1 101 Switching Protocols (Server: cloudflare)
```

2026-12-24 10:20（账号版中继上线，CI run `51489387993` 的 `relay-linux` 产物）：

```powershell
# 升级（先备份库；账号表由 relay 启动时自动迁移）
ssh root@192.168.150.100 'cp /opt/deskfabric-relay/relay.db /opt/deskfabric-relay/relay.db.bak-$(date +%Y%m%d-%H%M)-account'
scp artifacts\relay-account\relay-linux.tar.gz root@192.168.150.100:/opt/deskfabric-relay/relay-linux.tar.gz
ssh root@192.168.150.100 'cd /opt/deskfabric-relay && tar -xzf relay-linux.tar.gz && systemctl restart deskfabric-relay && systemctl is-active deskfabric-relay'
# 公网验收（均为预期拒绝，不创建任何账号）
curl.exe -s -X POST https://relay.683868.xyz/api/v1/devices/register -H "Content-Type: application/json" -d '{}'   # 401 AUTH_REQUIRED missing bearer token
curl.exe -s -X POST https://relay.683868.xyz/api/v1/auth/login -H "Content-Type: application/json" -d '{"username":"nobody","password":"whatever"}'  # 401 AUTH_FAILED invalid username or password
curl.exe -s https://relay.683868.xyz/ -o NUL -w "%{http_code}"   # 200，PWA 已含登录/注册视图
```

升级后日志确认：`accounts required: host registration and pairing claims need a logged-in relay account`。本次未设置 `RELAY_SIGNUP_CODE`，注册对公网开放（应用内自助注册）；如需收紧见 §11 账号体系段。iOS 端账号界面尚未经 macOS runner 编译验证（CI 的 ios job 多次排队取消），需在 macOS/Xcode 上跑一次 `xcodegen generate && xcodebuild test`。

### 11.4 Cloudflare 代理 + 1Panel 1PWAF 踩坑（2026-12-24 实测）

DNS 加好后经 Cloudflare（橙云）访问一直 403，页面是 1Panel 的「网站不存在」。排查结论：

1. **1PWAF 有自己的站点白名单**：`/opt/1panel/apps/openresty/openresty/1pwaf/data/conf/sites.json`（JSON 数组，每项 `{"key":"host","domains":["host"],"host":["host:80"]}`）。未登记的主机由 lua 直接返回 403 `unknown.html`，与 nginx vhost、1Panel 站点是否建好无关。
2. 该文件在 OpenResty **init 阶段读取并缓存**，`nginx -s reload` 不生效；必须 `docker restart 1Panel-openresty-vb9a`（约 3 秒，其它站点中断数秒）。重启后 `relay.683868.xyz/healthz` 经公网 IP 与 Cloudflare 均 200。
3. 配套两处（脚本里都做了，幂等）：`1pwaf/data/sites/relay.683868.xyz/config.json`（从已有站点模板复制，`"state":"on"` 全改 `"off"`，避免 WAF/CC 误杀长连接）；`1pwaf/data/db/waf/websites.db` 的 `websites(value)` 表登记主机名。
4. Cloudflare SSL/TLS 模式：源站为自签证书时 **Full** 可用；换成 ACME 正式证书后建议 **Full (strict)**。橙色代理下 WebSocket 空闲约 100 秒会被 CF 断开，relay 的 ping/pong 心跳（≤ 心跳周期）可保活；客户端真实 IP 取 `CF-Connecting-IP`（relay 开了 `RELAY_TRUST_PROXY=1`，按 `X-Forwarded-For` 取链首，CF 场景下即客户端 IP）。
5. 本次 ACME：`acme.sh --issue -d relay.683868.xyz -w /opt/1panel/apps/openresty/openresty/root --keylength ec-256`（HTTP-01 经 CF 回源 80 可通）。acme.sh 默认 CA 为 **ZeroSSL**：`issuer=ZeroSSL ECC DV SSL CA 3`，`notAfter=2027-03-23`。`--install-cert ... --ecc --fullchain-file .../ssl/fullchain.pem --key-file .../ssl/privkey.pem --reloadcmd "docker exec 1Panel-openresty-vb9a nginx -s reload"` 后源站证书 `Verify return code: 0 (ok)`。续期由 acme.sh 安装时写入的 cron 负责。
6. `deploy/relay-server/setup-relay-server.sh` 已包含以上全部步骤（1PWAF 注册 → 需要时重启容器 → 证书缺失才签发/安装），可安全重复执行。

### 11.6 v1.7 部署记录（2026-12-24 15:20 +08）

CI run `51531675085`（commit `1e2e4dd`）的 `relay-linux` 产物：账号会话、`/api/v1/controller/session`（`controller_id` 轮换同一控制器）、`/api/v1/account/devices`、`/api/v1/admin/*`、81 键键码、Web 纯净登录页/我的设备/后台管理/桌面直控。

```powershell
ssh root@192.168.150.100 'cp /opt/deskfabric-relay/relay.db /opt/deskfabric-relay/relay.db.bak-$(date +%Y%m%d-%H%M)-v17'
gh run download 51531675085 -n relay-linux -D artifacts\relay-linux-v17
scp artifacts\relay-linux-v17\relay-linux.tar.gz root@192.168.150.100:/opt/deskfabric-relay/relay-linux.tar.gz
ssh root@192.168.150.100 'cd /opt/deskfabric-relay && tar -xzf relay-linux.tar.gz && systemctl restart deskfabric-relay && systemctl is-active deskfabric-relay'
```

- 本机验证（临时 relay，`127.0.0.1:27999`，独立 `relay.db`）：注册 → 自动登录进入「我的设备」；管理页可打开（概览/用户管理/设备管理）；`POST /api/v1/devices/register` 201 后设备以「同账号 · 离线」出现；`/api/v1/controller/session` 带旧 `controller_id` 返回同一 id（轮换），不带则生成新 id。
- Web 缓存版本 `?v=` / `sw.js` `VER` 统一升到 `20261224c`（原为 `20261224b`），已随重打包的 `web/` 一起上线。
- **踩坑**：在 Windows 上用 bsdtar 解包再重打包会丢可执行位，`relay` 变成 `-rw-rw-rw-`，systemd 报 `203/EXEC`（`Failed to locate executable /opt/deskfabric-relay/relay: Permission denied`），公网 502。修法：`ssh ... 'chmod 755 /opt/deskfabric-relay/relay && chmod -R a+rX /opt/deskfabric-relay/web && systemctl restart deskfabric-relay'`。以后重打包需在服务器上 `chmod 755 relay`（或直接用 CI 产物不重打包）。
- 公网验收：`https://relay.683868.xyz/healthz` 200；`/index.html` 引 `?v=20261224c`；`/sw.js` `VER='20261224c'`。

### 11.5 安全说明

- relay 在 TLS 终止处之后看到明文帧（见 SECURITY §11，MVP 不做端到端加密）；请勿在共享主机上部署。
- `RELAY_ENROLL_SECRET` 当前未设置 = 新设备注册开放（仍需 6 位配对码才能建立配对）；如需收紧，在 systemd 里加 `Environment=RELAY_ENROLL_SECRET=<随机串>` 并让 host 端在「enroll secret」填同一个值。
- 限流默认：register 5/min、claim 10/min（`RELAY_REGISTER_PER_MIN` / `RELAY_CLAIM_PER_MIN` 可调）。
- 账号：密码以 Argon2id 存储；账号会话 `rdu_...` 只存 `SHA-256`，默认 30 天过期；注册/登录 20 次/分钟/IP。用户只要装客户端应用，在应用内注册/登录即可完成全部流程（不需要 Tailscale 等额外软件）。
