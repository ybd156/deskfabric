# relay — 远程桌面 MVP 中继与信令服务

Rust（axum 0.8 + tokio + tokio-tungstenite + rusqlite bundled SQLite）实现，协议契约见
[`docs/PROTOCOL.md`](../docs/PROTOCOL.md)、安全要求见 [`docs/SECURITY.md`](../docs/SECURITY.md)、
数据模型见 [`docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md) §7。

职责：设备注册与 token 鉴权、6 位配对码、配对关系、controller/host 会话状态机、消息路由
（`input` / `mode.*` / `stream.*` / `error`）、二进制 JPEG 帧校验与转发（有界队列 drop-oldest）、
心跳与断线清理、令牌桶与 REST 限流、SQLite 持久化、审计日志、托管 `clients/web` PWA 静态文件。
relay 不解析 JPEG 载荷（仅校验 24 字节帧头），不落盘帧，不保存 token 明文。

## 目录

```
relay/
├─ Cargo.toml            # 依赖：rd-protocol（path）、axum(ws)、tokio、tokio-tungstenite、rusqlite(bundled)、tower-http(fs)…
├─ .env.example          # 全部环境变量（占位值，不提交真实密钥）
├─ src/
│  ├─ main.rs            # 入口：加载配置 → 打开 SQLite → 监听 → 优雅退出（Ctrl+C）
│  ├─ config.rs          # 环境变量解析与默认值、静态目录探测、origin 归一化
│  ├─ http.rs            # AppState、REST 路由、安全响应头、静态托管、WS 升级、shutdown()
│  ├─ ws.rs              # WS：hello 鉴权 → hello.ok → 读写循环 → 心跳/超时 → 清理；全部消息处理
│  ├─ hub.rs             # 在线连接表、会话表（每 host/controller 至多一个活跃会话）、Outbox（有界队列 + drop-oldest）
│  ├─ store.rs           # SQLite：devices/controllers/pair_codes/pairings/audit_log；token 仅存 SHA-256
│  ├─ limits.rs          # 令牌桶限流（input 60/s burst 120；stream.configure 5/s；mode.set 1/2s）与连续超限计时
│  └─ util.rs            # CSPRNG id/token、sha256、常量时间比较、时间源
└─ tests/relay_api.rs    # 25 个集成测试（真实 TCP + 真实 WS 客户端）
```

## 构建与运行

```powershell
# 工具链：rustc/cargo 1.100.1（rustup 安装于用户目录；若 cargo 不在 PATH，先加入）
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path

# 测试（契约验收命令）
cargo test --manifest-path relay/Cargo.toml

# 调试构建并启动（默认 127.0.0.1:27183，DB data/relay.db）
cargo run --manifest-path relay/Cargo.toml

# 发布构建
cargo build --release --manifest-path relay/Cargo.toml
# 产物：relay/target/release/relay.exe（Windows）/ relay

# 启动（示例：回环 + 本地 PWA + 注册口令）
$env:RELAY_BIND="127.0.0.1"; $env:RELAY_PORT="27183"
$env:RELAY_DB_PATH="data/relay.db"
$env:RELAY_ENROLL_SECRET="<change-me>"
$env:RELAY_STATIC_DIR="clients/web"   # 可选；未设置时自动在 ./clients/web、../clients/web 查找
./relay/target/release/relay.exe
```

启动日志：`listening on http://127.0.0.1:27183 (public_url=…, proto=1, db=…, startup_ms=…)`。
启动失败（端口占用、DB 无法打开、非法 bind/port）以非零退出码结束，并在 stderr 输出
`relay: cannot bind …` / `relay: cannot open database …`。

`Ctrl+C`（Unix 另有 SIGTERM）触发优雅退出：关闭所有会话（`session.closed{reason:"relay_shutdown"}`）、
向每个连接发送 `error{code:"SHUTDOWN"}` 并 close `4014`，写 `shutdown` 审计后退出。

## 环境变量

见 [`.env.example`](.env.example)。要点：

| 变量 | 默认 | 说明 |
|---|---|---|
| `RELAY_BIND` | `127.0.0.1` | 监听地址。公网走 Cloudflare Tunnel / TLS 反代（`docs/DEPLOY.md`），仅可信局域网演示才设 `0.0.0.0` |
| `RELAY_PORT` | `27183` | 端口 |
| `RELAY_DB_PATH` | `data/relay.db` | SQLite 文件（WAL；`data/` 已 gitignore） |
| `RELAY_PUBLIC_URL` | `http://localhost:27183` | 对外 URL；用于同源校验（WS `Origin`、`POST /api/v1/pairing/claim`） |
| `RELAY_ENROLL_SECRET` | 空 | 非空时 `POST /api/v1/devices/register` 必须带 `X-Enroll-Secret`；为空时启动日志告警 |
| `RELAY_ALLOWED_ORIGINS` | 空 | 额外允许的浏览器 Origin（逗号分隔）；无 `Origin` 头的非浏览器客户端不受限 |
| `RELAY_TRUST_PROXY` | `0` | 为 `1` 时信任 `X-Forwarded-For` 首跳作为客户端 IP（限流/审计）；仅在回环反代后启用 |
| `RELAY_STATIC_DIR` | 自动探测 | 含 `index.html` 的 PWA 目录；缺失时禁用静态托管并告警 |
| `RELAY_LOG_LEVEL` | `info` | `error\|warn\|info\|debug`（`RUST_LOG` 优先） |
| `RELAY_AUDIT_RETENTION_DAYS` | `30` | 启动时清理更早的审计/过期配对码 |
| `RELAY_MAX_CONTROL_BYTES` | `65536` | 单条文本控制消息上限（范围 32768..1048576；超限 `PAYLOAD_TOO_LARGE`，连续 >10 次 close `4008`）。下限 32 KiB 以容纳 P2P 信令的 SDP/ICE（PROTOCOL §10） |
| `RELAY_MAX_FRAME_BYTES` | `524288` | 单帧上限（协议常量；超出 `FRAME_TOO_LARGE` + close `4009`） |
| `RELAY_SESSION_QUEUE_FRAMES` | `8` | controller 出站帧队列长度；满时丢弃最旧帧（drop-oldest）并计 `dropped` |
| `RELAY_REGISTER_PER_MIN` | `5` | 每 IP 每分钟注册次数（`RATE_LIMITED` 429） |
| `RELAY_CLAIM_PER_MIN` | `10` | 每 IP 每分钟配对码领取次数（`RATE_LIMITED` 429） |
| `RELAY_REQUIRE_ACCOUNT` | `1` | 为 `1` 时 host 注册与配对码领取都必须带账号会话 `Authorization: Bearer rdu_...`；`0` 时允许匿名（旧行为） |
| `RELAY_ALLOW_REGISTRATION` | `1` | 为 `0` 时关闭账号自助注册（只能由已有账号登录） |
| `RELAY_SIGNUP_CODE` | 空 | 非空时注册必须带同一邀请码（`signup_code` 字段，常量时间比较） |
| `RELAY_SESSION_TTL_DAYS` | `30` | 账号会话有效期（天） |
| `RELAY_MAX_HOSTS_PER_USER` | `20` | 单个账号可注册的 host 数上限（超出 `FORBIDDEN`） |
| `RELAY_AUTH_PER_MIN` | `20` | 每 IP 每分钟的账号注册/登录尝试次数（`RATE_LIMITED` 429） |

协议常量（不可通过环境变量放宽）：配对码 TTL 300 s、错误 5 次作废、同设备新码作废旧码、
每设备 5 s 一条 / 每小时 10 条码、`hello` 10 s 超时、心跳 15 s / 超时 45 s、invite 30 s、
input 60/s burst 120 且连续超限 5 s → close `4004`、`stream.configure` 5/s、`mode.set` 1 条/2 s。

## HTTP 接口（同源，无 CORS 头）

| 方法与路径 | 说明 |
|---|---|
| `GET /healthz` | `200 {"status":"ok","proto":1,"time":<ms>,"devices_online":N}` |
| `POST /api/v1/auth/register` | 注册账号 `{username, password, signup_code?}`；201 返回 `user_id` + `user_token`（`rdu_...`，仅此一次明文） |
| `POST /api/v1/auth/login` | 登录 `{username, password}`；200 返回与注册相同的会话字段 |
| `GET /api/v1/auth/me` | 校验账号会话（Bearer `rdu_...`）→ 200 `{user_id, username, proto}`；缺失令牌 401 `AUTH_REQUIRED`，无效/过期 401 `AUTH_FAILED` |
| `POST /api/v1/auth/logout` | 注销当前账号会话（Bearer）→ 200 `{"ok":true}` |
| `POST /api/v1/devices/register` | host 注册；`X-Enroll-Secret`（若配置）；`Authorization: Bearer rdu_...`（`RELAY_REQUIRE_ACCOUNT=1` 默认必填，否则 401 `AUTH_REQUIRED`；超账号 host 配额 403 `FORBIDDEN`）；201 返回 `device_id` + `device_token`（仅此一次明文） |
| `POST /api/v1/devices/token/rotate` | host token 轮换（Bearer）；旧 token 立即失效，旧 WS 收 `AUTH_FAILED` 并 close `4002` |
| `POST /api/v1/pairing/codes` | host 生成 6 位配对码（Bearer；5 s/条、10 条/小时） |
| `POST /api/v1/pairing/claim` | controller 领取配对码（原点校验 + IP 限流；账号模式下须带 `Bearer rdu_...` 且只能领取本账号名下的 host；错 5 次作废；成功返回 `controller_token` 与 host 信息） |
| `GET /api/v1/host/pairings` / `GET /api/v1/controller/pairings` | 列出配对（含 `online` 状态） |
| `DELETE /api/v1/host/pairings/{controller_id}` / `DELETE /api/v1/controller/pairings/{device_id}` | 解除配对；立即关闭相关活跃会话（`session.closed{reason:"unpaired"}` 等） |
| `GET /ws` | WebSocket（`hello` → `hello.ok` → 会话/帧/输入；Origin 非白名单在升级前 403） |
| `GET /`、`/assets/*` 等 | `clients/web` 静态文件（SPA 回退到 `index.html`）；未知 `/api/*` 返回 JSON 404 |

响应头：`X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer`、
`Permissions-Policy`、`Content-Security-Policy`（`default-src 'self'` 等）；`RELAY_PUBLIC_URL` 为 `https://`
时追加 `Strict-Transport-Security`。

## 持久化（SQLite，WAL）

`users`（账号：`user_id`、唯一 `username`、Argon2id `password_hash`、`disabled_at`）、`user_sessions`（账号会话 `token_hash`、`expires_at`）、
`devices`（host 身份、`token_hash`、`revoked_at`、所属账号 `user_id`）、`controllers`（`token_hash`）、
`pair_codes`（活跃码 + `attempts`、`used_at`、`expires_at`，不存明文码哈希以外的数据）、
`pairings`（host↔controller 配对）、`audit_log`（`ts,event,actor_type,actor_id,peer_id,ip,detail`）。
token 只存 `SHA-256(token)`（账号会话令牌 `rdu_...` 同样）；密码只存 Argon2id 哈希；配对码以常量时间比较；审计 detail 不写 token、配对码明文、输入文本、帧内容
（`text` 只记长度）。审计事件：`register`、`token_rotate`、`pair_code_create`、`pair_code_claim_ok`、
`pair_code_claim_fail`、`unpair`、`ws_auth_ok`、`ws_auth_fail`、`session_open`、`session_close`、
`rate_limit`、`invalid_frame`、`forbidden_route`、`shutdown`。

## 测试（`tests/relay_api.rs`，35 项，全部真实 HTTP/WS）

- REST：`register_validation_secret_and_audit`、`register_rate_limited_per_ip`、`token_rotate_invalidates_old_token_and_kicks_ws`、
  `pairing_code_flow_lists_unpair_and_errors`、`pairing_code_expiry_attempt_budget_and_supersede`、
  `claim_origin_check_and_rate_limit`、`healthz_and_security_headers`、`static_hosting_spa_fallback_and_api_404`、
  `binary_exits_nonzero_on_port_conflict_and_bad_db`
- WS 鉴权/生命周期：`ws_hello_ok_echoes_id_limits_and_ping`、`ws_hello_timeout`、`ws_auth_errors_and_audit`、
  `ws_origin_rejected_before_upgrade`、`ws_heartbeat_timeout_closes_4012`、`ws_device_replaced_closes_old_connection`
- 会话与路由：`session_request_errors_unpaired_offline_busy`（未配对 `FORBIDDEN`、离线 `HOST_OFFLINE`、`SESSION_BUSY`）、
  `session_invite_timeout_closes_both`、`session_non_member_and_role_violations`（非成员/角色越权 → `FORBIDDEN` + 审计 + close `4006`）、
  `session_flow_forwards_frames_input_and_control`（帧逐字节一致含 golden vector、input/mode/stream 转发、`mode.state`/`stream.state` 同步、关闭）、
  `frame_validation_errors`（非法帧 `INVALID_FRAME`、超限 `FRAME_TOO_LARGE` + `4009`）、
  `mode_set_and_stream_configure_validation`、`input_rate_limit_and_sustained_overflow_close`、
  `host_disconnect_notifies_controller_and_cleans_up`、`unpair_closes_active_session`、
  `graceful_shutdown_closes_sessions_and_audits`
- 断线重连：`host_disconnect_notifies_controller_and_cleans_up` 后再建会话、`ws_device_replaced_closes_old_connection` 后用同一身份重连。
- 单元测试在 `cargo test --manifest-path crates/rd-protocol/Cargo.toml`（帧头 golden vector、信封、动作校验）。

测试通过注入的时钟（`util::Clock`）推进协议定时（TTL/限流窗口/邀请超时/非法帧窗口），无需真实 sleep；
心跳超时测试使用真实定时器。

## 部署说明

- **本地/局域网演示**：`RELAY_BIND=127.0.0.1`（或受信 LAN 的 `0.0.0.0`）+ `RELAY_PUBLIC_URL=http://<host>:27183`；
  PWA 由 relay 同源托管（`clients/web`），浏览器打开 `http://<host>:27183/`。
- **公网/跨网**：`RELAY_BIND=127.0.0.1` + Cloudflare Tunnel（推荐，`docs/ADR-002`、`docs/DEPLOY.md`）或
  Caddy/Nginx TLS 反代（`https://` + `wss://`，TLS ≥ 1.2）→ `127.0.0.1:27183`；反代后设
  `RELAY_PUBLIC_URL=https://<host>`、`RELAY_TRUST_PROXY=1`、`RELAY_ALLOWED_ORIGINS`（如需额外源）。
  iOS WKWebView 的 ATS 要求非 localhost 必须 `wss://`，因此 iOS 演示需要 TLS 入口。
- **安全提醒**：MVP 无端到端加密，relay 可见帧与输入明文；仅部署在受信/自持环境（`docs/SECURITY.md` §11）。
- **进程管理**：单进程、单 SQLite 文件，不支持多实例（无共享存储）；`data/` 与 `*.db` 不入库。
- 容器与一键脚本由 t13 提供（`docker-compose.yml`、`scripts/run-relay.*`、`docs/DEPLOY.md`）。

## 已知限制 / 未在本机验证

- 公网 Cloudflare Tunnel 端到端冒烟由 t13 负责（`docs/DEPLOY.md` §7.3）。
- 未在 macOS/Linux 实机编译（代码无平台专属分支，仅 `wait_for_signal` 有 unix/非 unix 条件编译）。
- 多实例/水平扩展、审计导出 UI、E2E 加密不在 MVP。
