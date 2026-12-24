# SECURITY.md — 远程桌面 MVP 安全模型与验收清单（冻结）

> 状态：**FROZEN v1**（2026-12-23，t1）。协议字段见 [PROTOCOL.md](PROTOCOL.md)，部署与模块见 [ARCHITECTURE.md](ARCHITECTURE.md)。
> 本文给出：信任边界、威胁模型、凭据/配对/传输/授权/输入注入的安全控制、数据与日志纪律、安全验收清单、已知限制。
> 实现方（relay / PWA / PC Agent / Android core / TV）以本文的 MUST/SHOULD 条目为安全检查点；QA 以 §10 清单做安全验收。

---

## 1. 资产与信任边界

### 1.1 资产

| 资产 | 说明 | 最高影响 |
|---|---|---|
| 屏幕画面（JPEG 帧） | host 屏幕内容，可能含隐私/凭据 | 高：未授权者看到画面 |
| 输入能力 | 对 host 的点击/键盘/文本注入 | 高：未授权者操控设备 |
| host device_token | host 身份凭据 | 高：可冒充 host 接收控制/发送帧 |
| controller_token | controller 身份凭据 | 高：可向已配对 host 发起会话 |
| 6 位配对码 | 配对一次性凭据 | 中：300 s 内可被猜/撞库 |
| 配对关系 | host ↔ controller 授权记录 | 高：决定谁能控制谁 |
| relay 数据库 & 审计日志 | 设备元数据、哈希后的 token | 中：元数据泄露 |

### 1.2 信任边界

```
[ controller (浏览器/WKWebView) ] --TLS(生产必需)--> [ relay ] <--TLS(生产必需)-- [ host (PC/手机/TV) ]
          ▲  浏览器同源/PWA                   │  信任锚：鉴权、授权、路由       │
          │                                    │  可见明文帧（MVP 不做 E2E）     │
          └────────── 用户/局域网攻击者 ───────┴────── host 本机用户/其他 App ──┘
```

- **MVP 信任模型**：relay 是受信任的中枢（单操作者部署）。relay 能看到帧与输入明文（传输中由 TLS 保护，落盘不保存帧）。端到端加密（E2E）**不在 MVP**（§11），因此**不要把公网不可信的 relay 用于敏感场景**——写入 README 与 DEPLOY。
- host 本机不可信来源：同机其他 App（Android 沙箱；Window PC 其他进程）、局域网扫描者、恶意 controller（已配对但行为异常）、被入侵的 controller token 持有者。
- controller 侧不可信来源：恶意 host（已配对但发畸形帧/超限帧）、钓鱼页面（跨源 WS/CSRF）、浏览器本地存储被同源脚本读取（PWA 自身 XSS）。

---

## 2. 威胁模型与对策（STRIDE 摘要）

| 威胁 | 场景 | 对策（对应章节/协议） |
|---|---|---|
| 未授权配对 | 攻击者暴力猜 6 位码 | 300 s TTL、5 次错误作废、IP 限流 10 次/分钟、单次使用（§3、PROTOCOL §4.5） |
| 凭据窃取 | token 出现在 URL/日志/仓库 | token 只放 `hello.payload` 与 `Authorization` 头；日志脱敏；`.gitignore` 禁提交（§5、§8、§9） |
| 越权路由 | controller B 访问 A 的 host；controller 发二进制帧 | relay 基于配对关系+会话表强制校验方向与成员（§6） |
| 会话劫持 | 复用旧 `session_id` 或伪造 `controller_id` | `session_id` 由 relay CSPRNG 生成且绑定 WS 身份；关闭即作废；hello 的 `controller_id` 必须与 token 绑定（PROTOCOL §5.1、§5.4） |
| 输入注入滥用 | 非法坐标/未知动作/超大文本/字段注入 root 命令 | 协议白名单 + 范围校验（relay 与 host 双重）；root 后端 argv 级白名单，禁止 shell 拼接（§7、ARCHITECTURE §5.2） |
| DoS | 巨型帧、消息洪泛、无限缓冲、配对码刷取 | 64 KiB/512 KiB/1 MiB 上限；帧率硬上限 240 fps、码率上限 200000 kbps（`stream.configure` 越界 → `INVALID_REQUEST`，PROTOCOL §9）；令牌桶限流（input 60/s）；drop-oldest 有界队列；REST 限流（PROTOCOL §13） |
| 跨源劫持（CSWSH） | 恶意网页在用户浏览器向 relay 建 WS | WS 握手校验 `Origin`：默认仅同源，额外源由 `RELAY_ALLOWED_ORIGINS` 显式配置；token 不放 cookie，攻击页拿不到 token（§4.4） |
| XSS（PWA） | 设备名/错误信息注入 HTML | DOM 只用 `textContent`/属性赋值，禁止 `innerHTML` 拼接外部字符串；无第三方脚本/无 CDN；CSP（§9.3） |
| 恶意 host | 发送畸形帧耗尽 controller 内存 | 帧头校验 + 上限；controller 渲染前校验尺寸；`createImageBitmap` 失败丢弃 |
| 本机提权（root 后端） | controller 让 host 执行任意命令 | 白名单命令表 + 参数词法校验 + 无通用 shell；`remote_switch_allowed` 策略；host 本地审计（§7.3） |
| 安全桌面/DRM 越权 | 期望控制 UAC/锁屏/DRM | 明确不可行并写入边界，不作为缺陷（ARCHITECTURE §5.6、§9.3） |
| 供应链 | 依赖投毒/锁文件漂移 | 锁定依赖版本并提交 lockfile（`Cargo.lock`、`package-lock.json` 如使用 npm）；无 `postinstall` 第三方脚本；CI 仅在受信 runner 跑（§9.2） |

**不在 MVP 威胁模型内**：拥有 relay 主机 root 的对手；物理接触 host 并解锁设备的对手；侧信道（时序/功耗）；对抗国家级 APT；多租户间隔离（MVP 单操作者）。

---

## 3. 凭据体系

| 凭据 | 生成 | 传递 | 存储 | 生命周期 |
|---|---|---|---|---|
| host `device_token` | relay CSPRNG 32 字节 → `rdt_` + base64url(43) | 仅 `POST /devices/register`（或 rotate）HTTPS 响应体 | **relay**：`devices.token_hash = SHA-256(token)`；**host**：Android `EncryptedSharedPreferences`（Keystore 主密钥）/ Windows DPAPI 或凭据管理器（不可用则限制 ACL 的用户目录文件）；PWA 不保存 host token | 丢失则重新注册；`POST /devices/token/rotate` 立即作废旧 token 并断开旧 WS |
| `controller_token` | relay CSPRNG 同上 | 仅 `POST /pairing/claim` HTTPS 响应体 | **relay**：`controllers.token_hash`；**controller**：浏览器 `localStorage`（键 `rd.controller.token`）/ WKWebView 同一存储 | 撤销配对不清 token（token 可绑定多 host）；可在 PWA「解除本机全部配对」后清除本地 token |
| 6 位配对码 | relay CSPRNG，均匀 `000000`–`999999` | 由 host 通过已鉴权的 `POST /pairing/codes` 取得并在 host 屏幕显示；用户手输（或二维码，可选） | **relay**：`pair_codes` 表（仅活跃码；**MVP 明文存储，残余风险见 §11**；比对用常量时间比较；过期/使用后 `used_at` 置位）；**host**：仅内存/屏幕显示，不落盘 | TTL 300 s；单次使用；错误 5 次作废；同设备新码作废旧码 |
| 会话 `session_id` | relay CSPRNG 64 bit（16 hex） | WS 消息 | 仅内存 | 随会话 `CLOSED` 作废 |
| 账号会话 `user_token` | relay CSPRNG 32 字节 → `rdu_` + base64url(43) | 仅 `POST /api/v1/auth/register` / `login` HTTPS 响应体；之后放在 `Authorization: Bearer` 头 | **relay**：`user_sessions.token_hash = SHA-256(token)`；**客户端**：PC `controller.json`、Android EncryptedSharedPreferences、iOS Keychain、PWA `localStorage`（键 `rd.account.token`） | 默认 30 天（`RELAY_SESSION_TTL_DAYS`）；`POST /api/v1/auth/logout` 立即吊销；缺少 Authorization → 401 `AUTH_REQUIRED`，令牌已过期/已吊销/无效 → 401 `AUTH_FAILED`（客户端两者都应按未登录处理） |
| 账号密码 | 用户自选（8–128 字符，拒绝控制字符） | 仅注册/登录请求体（HTTPS） | **relay**：Argon2id 哈希（随机 16 字节盐），从不存明文、从不回显 | 无自助找回（MVP），由管理员改库；注册/登录每 IP 每分钟 20 次（`RELAY_AUTH_PER_MIN`） |

**规则**
- 任何凭据**不得**出现在 URL 查询串、日志、错误消息、崩溃报告、埋点中。
- token 比较 MUST 为常量时间（或先 SHA-256 再比较哈希）。
- 轮换/撤销立即生效：旧 token 的 WS 连接被 close `4002`；撤销配对立即关闭相关会话。
- PWA 不把 token 写入 URL/hash；`localStorage` 仅本键；不提供“记住配对码”。

### 3.1 中继账号（2026-12-24 新增）

- **作用**：让「只要装个应用、其他都在应用内搞定」成立——用户在客户端内注册/登录中继账号，自己的电脑、手机、电视都归属同一账号；`RELAY_REQUIRE_ACCOUNT=1`（默认）时 `POST /devices/register` 与 `POST /pairing/claim` 都必须带 `Authorization: Bearer rdu_...`（否则 401 `AUTH_REQUIRED`），host 注册时记入所属 `user_id`，claim 只允许 host 所属账号（或该 host 无主时任意已登录账号）领取，跨账号领取返回 `PAIR_CODE_INVALID` 并消耗一次尝试。
- **用户名规则**：3–32 位，`^[a-z0-9_.-]+$`，全库唯一（重名 400 `INVALID_REQUEST` "username is already taken"）。**密码**：8–128 字符，无控制字符；校验失败统一 401 `AUTH_FAILED` "invalid username or password"（不区分用户不存在与密码错误）；账号被禁用 → 403 `FORBIDDEN` "account is disabled"。
- **注册开关**：`RELAY_ALLOW_REGISTRATION=0` 关闭自助注册；`RELAY_SIGNUP_CODE=<邀请码>` 时注册请求必须带同一 `signup_code`（常量时间比较，错误 403 `FORBIDDEN` "invalid signup code"）。**配额**：单账号最多 `RELAY_MAX_HOSTS_PER_USER`（默认 20）个 host，超出 403 `FORBIDDEN`。
- **会话**：`user_sessions` 存 `token_hash` + `expires_at`；`GET /api/v1/auth/me` 用于客户端启动时校验本地令牌，401 即视为未登录。登出/过期后 host 注册与 claim 立即被拒；**已建立的 host/controller 身份（device_token / controller_token）与配对关系不因账号登出失效**（WS 鉴权仍按 §4.3 的 `hello` token）。
- **审计**：`auth_register`、`auth_login`、`auth_login_fail`、`auth_logout`、`auth_rate_limit`，detail 只记 `user_id`/用户名，不记密码与令牌。
- **向后兼容**：`RELAY_REQUIRE_ACCOUNT=0` 恢复旧行为（匿名注册与匿名 claim；已登录账号仍会绑定归属）。账号模式部署前已存在的 host（`user_id IS NULL`）仍可被任意已登录账号凭配对码领取，之后归属该账号。

---

## 4. 传输安全

### 4.1 明文通道边界

| 场景 | 允许 | 说明 |
|---|---|---|
| 本机开发/回环 | `http://127.0.0.1` / `ws://127.0.0.1` / `ws://localhost` | 仅限 loopback |
| 局域网演示（PC/Android 浏览器） | 可暂用 `http://<LAN-IP>:27183` | 明文可见，仅限受信实验网；README/DEPLOY 标注风险 |
| iOS WKWebView / 公网 / 跨网 | **必须** `https://` + `wss://` | ATS 默认拦截非 localhost 的 `ws://`；MVP 默认用 **Cloudflare Tunnel**（§4.5、ADR-002），备选 Caddy/Nginx TLS 反代（DEPLOY §1/§10） |

### 4.2 TLS 终止
- relay 自身不实现证书管理；由反代（Caddy 自动证书 / Nginx certbot）或 Cloudflare 边缘（§4.5）终止 TLS → 回源/隧道到 `127.0.0.1:27183`。TLS ≥ 1.2（推荐 1.3；Cloudflare 侧 SSL/TLS 模式用 Full (strict)）。
- 反代需转发 WebSocket Upgrade（`/ws`）与 `X-Forwarded-For`（relay 用于限流/审计时取可信代理头，需配置 `RELAY_TRUST_PROXY=1` 才信任）。
- 生产安全响应头（由 relay 或反代设置）：`Strict-Transport-Security`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Content-Security-Policy`（§9.3）、`Permissions-Policy`（关闭不需要的能力）。

### 4.3 WS 鉴权位置
- token **只**通过 WS 第一条 `hello` 消息传递，不通过 URL 查询参数或 `Sec-WebSocket-Protocol` 传（避免进入访问日志）。
- 5 s 内未完成 `hello` → close 4001；鉴权失败 → close 4002。

### 4.4 浏览器跨源保护
- relay 对浏览器发起的 WS 升级与 `POST /api/v1/pairing/claim` 校验 `Origin`：默认仅允许 `RELAY_PUBLIC_URL` 的源（同源 PWA 托管）；额外源必须在 `RELAY_ALLOWED_ORIGINS` 明确列白名单，未命中返回 403（WS 升级前拒绝）。
- 非浏览器客户端（无 `Origin` 头，如 PC Agent / Android OkHttp）不受 Origin 限制，但必须持有效 token。
- `POST /pairing/claim` 在账号模式下要求 `Authorization: Bearer rdu_...`（`RELAY_REQUIRE_ACCOUNT=1`，默认），并受 IP 限流 + 配对码尝试限制；响应体不含任何 host token。
- 不使用 Cookie 鉴权 → 天然免疫 CSRF；CORS：`/api/v1/*` 默认不返回 `Access-Control-Allow-Origin`（PWA 同源访问）。

### 4.5 公网接入：Cloudflare Tunnel（ADR-002）

- **形态**：`cloudflared` 反向隧道（出站 QUIC/UDP 7844，受阻走 HTTP/2 TCP 7844），**不是 P2P**；Cloudflare 边缘把 `https://<tunnel-host>` 的请求（PWA、`/api/v1`、`/healthz`、`/ws`）转到 `http://127.0.0.1:27183`。同一域名同源，Origin 校验/CORS 规则不变。
- **relay 绑定**：`RELAY_BIND=127.0.0.1`（默认）、`RELAY_PORT=27183`（默认）；入站面只有 cloudflared；无 admin 路由；cloudflared metrics（可选）只绑 `127.0.0.1:20241`。
- **代理头**：仅当 `RELAY_BIND=127.0.0.1` 且 `RELAY_TRUST_PROXY=1` 时，relay 才把 `X-Forwarded-For` 首跳（Cloudflare 边缘写入的客户端 IP）当作限流/审计 IP；**relay 暴露 `0.0.0.0` 时禁止开启**（可伪造头绕过 IP 限流）。`Origin` 以 `RELAY_PUBLIC_URL`（= `https://<tunnel-host>`）或「Origin 主机 == 请求 Host」为准（防 quick tunnel URL 变化时全断）。
- **可信边界变化**：TLS 终止在 Cloudflare 边缘；`Cloudflare 边缘 → cloudflared → relay` 为回环明文，relay 仍见明文帧与输入（MVP 无 E2E）。信任链 = 客户端 ↔ Cloudflare 边缘 ↔ 本机 relay；不信任第三方边缘时改用自托管反代或等 ADR-004 E2E。
- **Cloudflare Access**：默认**不启用**（会拦截只带设备 token 的 `/ws`、`/api/v1`）；若启用须整体保护 hostname 并给 Agent 配 Access service token（当前 Agent 未实现，DEPLOY §6.4）。
- **会话存活**：Cloudflare 边缘会清理长时间空闲的 WS（公开资料约 100 s，待实测）；协议心跳 15 s / 超时 30 s 必须保持开启。
- **证书/凭据**：named tunnel 的 `~/.cloudflared/*.json` 与 `cert.pem`、`RELAY_ENROLL_SECRET`、`RELAY_*` 密钥只在本机/部署机，不入库；`deploy/cloudflared/config.yml` 只含占位符；`deploy/cloudflared/run/`（PID/日志/URL）gitignore。
- **已知边界**：quick tunnel（`trycloudflare.com`）URL 随机、无 SLA、可能被限流 429（本机实测），只用于演示/冒烟；正式演示用 named tunnel。

---

## 5. 配对流程安全（6 位码）

| 控制 | 值/规则 |
|---|---|
| 码空间 | `10^6`；CSPRNG（`rand::rngs::OsRng` / `SecureRandom` / `crypto.getRandomValues`），拒绝可预测 PRNG |
| TTL | 300 s（relay 时钟）；过期 → `PAIR_CODE_EXPIRED`(410) |
| 尝试次数 | 每码最多 5 次错误；第 6 次起 `PAIR_ATTEMPTS_EXCEEDED`(429)，码作废（即使后续正确） |
| IP 限速 | claim 10 次/分钟/IP；code 生成 1 次/5 s、10 次/小时/设备 |
| 单次使用 | 成功 claim 即 `used_at` 置位；重放 → `PAIR_CODE_USED`(409) |
| 唯一活跃码 | 同一 host 生成新码时旧码立即失效（`invalidated_at`） |
| 比较 | 常量时间比较；不因“码不存在”与“码错误”返回不同响应结构（都 `PAIR_CODE_INVALID`） |
| 显示 | host 端显示 6 位码时提示「仅当面/可信渠道告知」；不在通知栏/日志打印码 |
| 熵评估 | 单码在限速前的盲猜成功率 ≤ 5/10⁶ ≈ 5×10⁻⁶；叠加 IP 限流（10/min）与 300 s TTL，在线暴力在 TTL 内最多约 50 次尝试 ≈ 5×10⁻⁵/码，可接受（MVP 局域网/受信部署） |

**配对绑定语义**：claim 成功后 controller 获得对该 host 的持久配对；host 本地可在 `GET /api/v1/host/pairings` 查看并用 `DELETE` 撤销（Android App 提供列表 UI/或至少提供 README 说明的 API 调用方式；MVP 至少实现 host 侧 `DELETE` 端点 + 手机/TV UI 的解除按钮可选）。撤销即关闭会话。

---

## 6. 授权模型与 relay 强制执行矩阵

relay 在每个入站消息上按 `(role, 连接身份, session 表中该 session 的 host/controller, 配对表)` 判定：

| 入站（发送方） | 消息/帧 | 允许条件 | 违规响应 |
|---|---|---|---|
| 未鉴权连接 | 非 `hello` 首条；5 s 无 hello | — | error `AUTH_REQUIRED` + close 4001 |
| `hello` 的 token 与 `device_id`/`controller_id`/`role`/`platform` 不匹配 | — | token 哈希 + 身份一致 | close 4002 `AUTH_FAILED` |
| controller | `session.request(host_device_id)` | 存在 pairing(controller, host) | error `FORBIDDEN`（不创建会话） |
| controller | `session.request` | host 在线且双方空闲 | error `HOST_OFFLINE` / `SESSION_BUSY` |
| host | `session.accept`/`reject` | `session_id` 为发给**本 host** 的 PENDING 会话 | error `SESSION_NOT_FOUND` / `FORBIDDEN` |
| controller | `input`/`mode.*`/`stream.configure` | 是 ACTIVE 会话的 controller 成员 | error `FORBIDDEN` + close 4006（伪造成员/跨会话） |
| host | `mode.state`/`stream.state`/`error`(ref) | 是 ACTIVE 会话的 host 成员 | 丢弃 + error（或 close 4006 视严重度） |
| host | 二进制帧 | 本 host 是某 ACTIVE 会话的 host | 无活动会话 → 丢弃并限频 `error SESSION_NOT_FOUND`；非 host 角色发二进制 → `FORBIDDEN` + close 4006 |
| controller | `session.close` | 是该会话成员 | 非成员 → `FORBIDDEN` |
| 任何已鉴权连接 | 未知 `type` / 非法 JSON / 非法字段 | — | error `UNSUPPORTED_TYPE`/`INVALID_REQUEST`；连续恶意 → close 4003 |
| 任何连接 | 超出限速 | 令牌桶 | error `RATE_LIMITED`；持续 → close 4004 |

- **单向转发**：`input`/`mode.*`/`stream.configure` 仅 C→H；`mode.state`/`stream.state`/`error(ref)` 仅 H→C；`session.invite` 仅 R→H；`session.opened/closed` 仅 R→C/H。方向不符 → `FORBIDDEN`。
- **会话隔离**：A 的帧只发给 `session.host == host_A && session.controller == controller_A` 的连接的 controller；relay 不广播。
- **host 侧二次校验**：host 忽略不在活动会话内的消息；对 `input` 再次做白名单与范围校验。

---

## 7. 输入注入安全

### 7.1 协议层白名单（relay 与 host 都校验）
- 动作 `kind` 仅 PROTOCOL §6.1 的 8 种；字段类型/范围严格校验（坐标 `[0,1]` 有限数、`count∈{1,2}`、`delta∈[-20,20]` 整数、`duration_ms∈[50,3000]`、`text` ≤1024 标量且无 C0/C1 控制字符（允许 `\n`、`\t`）、`key.code` 枚举、`modifiers` ⊆ 修饰键 ≤4）。
- 不合法 → `INVALID_ACTION`，不转发/不执行；`ref` 回指消息 `id`。
- 白名单外字段忽略（不解释为控制指令）。

### 7.2 非 root 注入边界
- Android：仅 `AccessibilityService` 公开 API（`dispatchGesture`、`ACTION_SET_TEXT`、`ACTION_CLICK`、`GLOBAL_ACTION_*`）；不用于绕过系统安全（锁屏、安全键盘、支付确认、系统权限弹窗不受支持；不尝试注入这些界面）。
- PC：`SendInput` 受 Windows 完整性级别约束（UIPI、UAC 安全桌面）——不尝试绕过；PC README 说明边界。

### 7.3 root 后端命令白名单（冻结，禁止扩充除非 ADR）
- **只允许** ARCHITECTURE §5.2 表中的可执行文件与子命令：`id`、`screencap -p`（stdout）、`input tap|swipe|roll|keyevent|text`、`wm size`。
- **禁止**：`sh -c` 任意字符串拼接、`pm`/`am`/`settings`/`rm`/`dd`/`cat`/重定向/管道/通配符；`input text` 非 ASCII（避免编码歧义与注入）；`input text` 中含 `[A-Za-z0-9_.%-]` 之外的字符或字面 `%s`（空格→`%s` 后 token 无法通过词法校验 → `UNSUPPORTED_ACTION`）。
- **参数构造**：每个 token MUST 通过 `^[A-Za-z0-9_.%-]+$` 校验（或纯整数且显式范围检查）；拒绝含空白/引号/`;|&$><\`` 的参数；`ProcessBuilder` 以参数数组调用（不经过本地 shell）；对 `su -c` 的单字符串命令，逐参数词法校验后再拼接空格分隔（因为所有参数已限定字符集，无元字符风险）。
- **执行超时** 3 s；连续 3 次失败触发回退非 root（状态机 ARCHITECTURE §5.5）。
- **审计**：每次 root 命令记录 `{ts, cmd, arg_len/summary}`，`text` 仅记录长度不记录内容；不写入屏幕内容。
- **用户同意**：root 仅在 host 设备已 root 且用户启用「允许 root 模式」后可用；`remote_switch_allowed=false` 时拒绝 controller 的 `mode.set`；host UI 必须显示当前 `active` 后端与回退原因。
- 设备安全建议（写入 README）：root 设备演示完恢复默认 `auto` 或 `nonroot`；不要把 root 设备暴露在不可信网络。

---

## 8. 数据与隐私

| 项 | 规则 |
|---|---|
| 屏幕帧 | 仅在内存与 WS 缓冲中转发；**不落盘**（relay、host、controller 均不写帧文件/不写浏览器 Cache/IndexedDB）；PWA 用 `URL.createObjectURL` 后 `revokeObjectURL`；SW 只缓存静态壳，**不缓存 `/api`、`/ws`、二进制帧** |
| 输入内容（`text`） | 不写日志明文；审计只记长度；host 端审计只记动作类型 |
| 帧头 `capture_ts_ms` | 仅用于统计，不持久化 |
| 配对码 | 不出现在日志（日志脱敏规则：6 位数字在配对上下文中一律 `***`）；DB 仅保留活跃码与过期/使用标记，过期后按周期清理（或启动清理） |
| token | 只存 SHA-256；日志/错误响应永不回显 |
| 审计日志 `audit_log` | 事件：`register`、`token_rotate`、`pair_code_create`、`pair_code_claim_ok`、`pair_code_claim_fail`、`unpair`、`ws_auth_ok`、`ws_auth_fail`、`session_open`、`session_close`、`rate_limit`、`invalid_frame`、`forbidden_route`、`shutdown`；字段：`ts,event,actor_type,actor_id,peer_id,ip,detail(JSON)`；**不含**帧、输入内容明文、token、配对码明文 |
| 保留期 | 审计日志保留 30 天或按部署配置；MVP 不提供 UI 导出 |
| IP 记录 | 用于限流与审计；本地回环/内网 IP 记录可接受；文档说明 |

---

## 9. 客户端/实现安全卫生

### 9.1 PWA（`clients/web/`）
- 纯静态、零第三方脚本、无 CDN、无统计埋点；零构建（无 `node_modules` 进入发布路径）。
- 外部数据（设备名、controller 名、错误描述）只用 `textContent`/`setAttribute` 写入，禁止 `innerHTML` 拼接；链接/URL 校验仅允许 `https?:`/`wss?:`。
- 安全响应头由 relay 设置：
  `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'`
  （`connect-src` 的 `ws:`/`wss:` 为 dev/生产兼容；生产反代可收紧为 `wss://<host>`。）
- `localStorage` 仅存 `rd.controller.token`、`rd.relay.url`（可选）、UI 偏好；不存配对码、不存帧。
- service worker 仅缓存 `index.html`、`app.js`、`styles.css`、`manifest`；`fetch` 处理器对 `/api/`、`/ws`、非 GET 直接放弃缓存。

### 9.2 仓库与依赖
- `.gitignore` 覆盖 `.agent-teams/`、`.env*`（除 `.env.example`）、`secrets/`、`*.pem/*.key/*.p12`、`target/`、`build/`、`dist/`、`*.apk/*.aab/*.keystore/*.jks`、`data/`、`runtime/`、`logs/`、`*.db*`。
- 提交 `Cargo.lock`（relay / pc-agent）锁定依赖；项目不使用 Python；Node 测试不引入运行时依赖（内置 `node:test`）。
- CI（t13）不得打印 secrets；不在 PR 中回显 `.env`；可选 `gitleaks`-style 简单扫描（正则 `rdt_[A-Za-z0-9_-]{43}`、`-----BEGIN .* PRIVATE KEY-----`）作为 CI 步骤。
- 示例配置（`.env.example`）只含占位值。

### 9.3 Android
- `android:usesCleartextTraffic="false"`（生产）；仅本地调试用 `network_security_config` 白名单。
- 导出组件最小化：AccessibilityService 必须 `android:exported="true"` + `BIND_ACCESSIBILITY_SERVICE` 权限；HostService 前台服务 `exported="false"`；不导出任何接受外部 Intent 的敏感能力。
- token 存 `EncryptedSharedPreferences`（Android Keystore）；日志不打印 token/帧。
- 应用不申请与功能无关的权限（不申请 READ_CONTACTS/LOCATION 等）。

### 9.4 Windows PC Agent
- token 存 DPAPI（`CryptProtectData`）或 `%LOCALAPPDATA%` 限制 ACL 的配置文件（写明）；配置文件与日志不存 token 明文。
- 仅监听出站连接（不开放本地端口）；不安装服务/驱动；不修改系统安全设置。
- 日志不含帧与输入文本明文。

---

## 10. 安全验收清单（QA 必须逐项 PASS/FAIL 记录，对应 PROTOCOL §14 / ARCHITECTURE §9.2）

| # | 检查 | 期望 |
|---|---|---|
| S-01 | 未配对 controller `session.request` | `error FORBIDDEN`，无会话创建 |
| S-02 | controller B 收到 A 的会话帧/输入；B 伪造 `session_id` 发 `input` | 收不到；`FORBIDDEN`/`SESSION_NOT_FOUND` |
| S-03 | 无 token、错 token、已轮换 token 的 WS `hello` | close 4002；轮换后旧 token 立即失效 |
| S-04 | 不发 `hello` 5 s；首条不是 `hello`；`proto=2` | close 4001 / 4001 / 4005 |
| S-05 | 配对码错误 5 次后第 6 次（含正确码） | `PAIR_ATTEMPTS_EXCEEDED` 429，码作废 |
| S-06 | 配对码重用、过期 | `PAIR_CODE_USED` 409 / `PAIR_CODE_EXPIRED` 410 |
| S-07 | claim 高频（>10/min/IP）与 register 高频 | `RATE_LIMITED` 429 |
| S-08 | controller 发二进制帧 | `FORBIDDEN` + close 4006 |
| S-09 | 非法帧（magic/version/长度/缺 FFD9）与超 512 KiB 帧 | `INVALID_FRAME`（10 次/10 s → 4003）；`FRAME_TOO_LARGE` + 4009；>1 MiB → 1009 |
| S-10 | 控制消息 > 64 KiB | `PAYLOAD_TOO_LARGE`，连接保持，不 OOM |
| S-11 | input 超速（60/s） | `RATE_LIMITED`，持续 5 s → 4004 |
| S-12 | 非法输入动作（坐标越界、未知 kind、非法键码、text 含控制字符、modifiers 超限） | `INVALID_ACTION`，不转发到 host |
| S-13 | 同身份重复连接 | 旧连接 close 4011 |
| S-14 | 心跳：30 s 无入站（可用测试配置缩短） | close 4012 + 会话 `session.closed` 清理 |
| S-15 | 撤销配对 / 轮换 host token | 会话立即关闭（`rejected:unpaired`），后续请求失败 |
| S-16 | 日志与 HTTP/WS 响应抽检：无完整 token、无配对码明文、无输入文本明文 | 通过 |
| S-17 | 浏览器跨源：非白名单 Origin 的 WS 升级与 claim | 403 拒绝 |
| S-18 | root 白名单静态审查：无 `sh -c` 拼接、无白名单外命令、参数词法校验、超时、连续失败回退 | 代码审查 PASS |
| S-19 | PWA CSP 头存在；无 `innerHTML` 外部数据；SW 不缓存 `/api`、`/ws` | 代码审查 + 响应头检查 PASS |
| S-20 | 仓库卫生：`git status` / 提交树不含 `.agent-teams/`、`.env`、`target/`、`*.apk`、`data/`、`*.db`、`deploy/cloudflared/run/`、`~/.cloudflared` 凭据、token 模式 | PASS |
| S-21 | 公网接入（ADR-002）：`RELAY_BIND` 默认 `127.0.0.1`；`RELAY_TRUST_PROXY=1` 只在回环绑定时使用且限流按 XFF 首跳生效；`RELAY_PUBLIC_URL=https://<tunnel-host>` 后 Origin 白名单仍拒非白名单源（403）；`config.yml` 无真实凭据、兜底 404；`run/` 未入库 | 配置/代码审查 + 隧道冒烟（DEPLOY §7.3）PASS；无账号环境记 `TUNNEL_UNAVAILABLE` |
| S-22 | P2P 信令（`p2p.offer/answer/ice/failed`，PROTOCOL §10）：非会话成员发送；host 发 `p2p.offer` / controller 发 `p2p.answer`；未知或已关闭会话；`payload.session_id` 与信封不一致；SDP 超过控制消息上限 | 非成员 `FORBIDDEN` + close 4006；方向不符 `FORBIDDEN`（连接保持）；会话不存在 `SESSION_NOT_FOUND`；不一致 `INVALID_REQUEST`；超限 `PAYLOAD_TOO_LARGE`；relay 不解析/不改写 SDP 内容（`payload` 原样转发） |

---

## 11. 已知限制与后续（安全）

| 限制 | 影响 | 后续 |
|---|---|---|
| **P2P 直连（v1.5）**：信令 `p2p.*` 经 WSS 由 relay 转发，relay 看到 SDP / ICE 明文（含候选地址：局域网 IP、STUN 映射的公网地址）；P2P 数据面（DataChannel `frames`）为 **WebRTC DTLS-SRTP 加密**通道，relay 看不到 P2P 流量；是否走 P2P 由两端协商，失败自动回退 WS 中继（中继明文边界同下条） | 本机候选地址会暴露给对端（仅限同一 ACTIVE 会话内的已配对 host/controller）；relay 运营者可见信令元数据（IP/端口）但看不到 P2P 帧内容 | 需要更强隐私时只配置 relay 中继（禁用 P2P）或自建 TURN；后续与 ADR-004 E2E 一起评估 |
| MVP **无端到端加密**：relay 可见明文帧与输入；默认公网接入（Cloudflare Tunnel）下 **Cloudflare 边缘也能看到明文**（TLS 在边缘终止） | 需信任 relay 运营者与 Cloudflare 边缘；敏感部署用自托管 TLS 反代 | ROADMAP：ADR-004 E2E（噪声协议/X25519 + 帧加密），relay 只做密文路由；ADR-002 §5 |
| 6 位码 + 300 s TTL 仅适合受信网络 | 公网暴露面需额外接入控制（VPN/反代 IP 白名单/Cloudflare Access/WAF 限流） | DEPLOY §6；后续可加 relay 侧接入码/SSO |
| quick tunnel（trycloudflare.com）无 SLA、URL 随机、可能 429 | 只适合演示与冒烟 | 正式演示用 named tunnel（DEPLOY §5.2） |
| 浏览器 PWA token 在 `localStorage`（XSS 可窃取） | 依赖 CSP + 无第三方脚本 | 后续考虑 WebCrypto 包装/短时 token |
| 账号体系为单用户单角色（无邮箱验证、无密码找回、无 2FA、无角色/管理员面）；`RELAY_SIGNUP_CODE` 未设且 `RELAY_ALLOW_REGISTRATION=1` 时任何人都能注册 | 公网中继需设邀请码或关闭自助注册 | 部署时设 `RELAY_SIGNUP_CODE`；post-MVP 加找回/2FA/管理面 |
| root 后端依赖设备已 root 与用户授权 | 安全边界靠白名单 + 用户同意 | 保持最小白名单；审计 |
| PC UAC/锁屏/DRM、Android FLAG_SECURE | 功能边界，非漏洞 | 写入 README 与 UI 提示 |
| 审计日志保留/轮转简单 | 磁盘增长 | 启动清理 + 大小上限（relay 配置） |
| **relay SQLite `pair_codes` 保存活跃配对码明文**（仅未过期/未使用码，TTL ≤ 300 s；实测 `audit_log`、日志、REST `/pairing/claim`、`/ice` 与 WS 响应均**不含**配对码明文） | 能读取 relay 主机 DB 文件者可在 TTL 内读到一个未用码；但仍需在 300 s 内以同一 IP（限流）持有效 `controller_token` 调用 `/pairing/claim`，且码单次使用/错 5 次作废 | relay 为单机单操作者部署，DB 文件随部署目录 ACL 保护、不出本机；后续改为存 `HMAC-SHA256(pepper, code)` 或加盐哈希（需把 claim 的查找改为按 `(code_hash)` 命中），作为 post-MVP 加固项；裁定：MVP 接受为残余风险（architect t15，QA t12 提出） |
