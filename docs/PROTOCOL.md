# PROTOCOL.md — 远程桌面 MVP 协议规范（v1，冻结）

> 状态：**FROZEN v1**（2026-12-23，t1）。任何实现方（relay / PC Agent / Android core / phone / TV / PWA / iOS 壳）
> 必须按本文实现；修改协议需经架构师（architect）书面变更并升 `proto` 版本。
> 相关文档：[ARCHITECTURE.md](ARCHITECTURE.md) · [SECURITY.md](SECURITY.md) · [ADR-001-stack.md](ADR-001-stack.md)

---

## 1. 总则与版本

| 项 | 值 |
|---|---|
| 协议版本号 `proto` | `1` |
| 编码 | 所有文本帧 UTF-8 JSON（无 BOM）；二进制帧见 §7 |
| 命名风格 | JSON 字段 `snake_case`；枚举值 `snake_case`；消息 `type` 使用 `点分小写` |
| ID 格式 | `dev_[0-9a-f]{16}`（host 设备）、`ctl_[0-9a-f]{16}`（controller）、`ses_[0-9a-f]{16}`（会话） |
| Token 格式 | `rdt_[A-Za-z0-9_-]{43}`（32 字节 CSPRNG 的 base64url 无填充） |
| 配对码 | 6 位十进制数字字符串，允许前导 0，`^[0-9]{6}$` |

**兼容性规则**
1. 接收方 MUST 忽略未知字段；未知 `type` → 回复 `error{code:"UNSUPPORTED_TYPE"}`（非致命，丢弃该消息）。
2. 缺失必填字段或字段类型错误 → `error{code:"INVALID_REQUEST"}`（非致命；`payload.ref` = 原消息 `id`）。
3. `proto != 1` 的 `hello` → 关闭连接，WS close `4005`，先发 `error{code:"UNSUPPORTED_VERSION"}`。
4. 协议演进：新增可选字段 / 新增 `type` 不升版本；破坏性变更必须 `proto=2` 并在 `hello.ok.proto` 协商。

---

## 2. 传输层

### 2.1 HTTP(S)

| 项 | 值 |
|---|---|
| 默认本地地址 | `http://127.0.0.1:27183`（WSS 部署见 SECURITY §4；端口由 `RELAY_PORT` 配置） |
| 静态资源 | `GET /`、`/assets/*` → `clients/web/` 下的 PWA（relay 托管） |
| 健康检查 | `GET /healthz`（见 §4.1） |
| REST 前缀 | `/api/v1/`，`Content-Type: application/json`，错误体见 §2.4 |
| 鉴权 | `Authorization: Bearer rdt_...`（host token 或 controller token）；账号接口与账号管理接口用 `Authorization: Bearer rdu_...`（§4.7–§4.9） |

### 2.2 WebSocket

| 项 | 值 |
|---|---|
| 端点 | `GET /ws`（升级 WebSocket；不携带 token 查询参数） |
| 握手 | 连接建立后客户端 MUST 在 **5 000 ms** 内发送第一条文本帧 `hello`（§5.1）；否则 relay 发 `error{code:"AUTH_REQUIRED"}` 并 close `4001` |
| 首条消息判定顺序（AWAIT_HELLO，澄清 v1.2） | ① 首条**不是文本帧**（二进制等）→ `error AUTH_REQUIRED` + close `4001`；② 文本 > 64 KiB → close `4001`；③ 文本**信封非法**（JSON 非法、缺 `type` 如 `{}`、字段类型错）→ `error`（`INVALID_REQUEST`/`PROTOCOL_ERROR`）+ close **`4003`**；④ 信封合法但 `type != "hello"` → `error AUTH_REQUIRED` + close **`4001`**；⑤ 5 000 ms 内未发首条 → close `4001`。即：**先按信封解析，信封非法 → 4003；信封合法但非 hello → 4001**。此后 `hello` 内容校验失败按 §5.1：`proto != 1` → `4005`；token/身份/平台不匹配 → `4002` |
| Origin 校验 | 浏览器发起的 WS 必须同源或命中 `RELAY_ALLOWED_ORIGINS`，否则 HTTP 403（见 SECURITY §4） |
| 文本帧上限 | 默认 64 KiB（`65536` 字节，UTF-8；`RELAY_MAX_CONTROL_BYTES` 可调，下限 32 KiB 以容纳 P2P SDP，§10）。超出 → `error{code:"PAYLOAD_TOO_LARGE"}`，丢弃该帧，不断开 |
| 二进制帧上限 | 512 KiB（`524288` 字节，含 24 字节头）。超出 → `error{code:"FRAME_TOO_LARGE"}` 并 close `4009` |
| 传输层硬上限 | **消息 > `1048576` 字节（1 MiB）** → relay 拒绝该消息并关闭连接，该消息 **MUST NOT** 被处理/转发；客户端**通常**观察到 close `1009`。参考实现（`relay/src/ws.rs`，commit `6149b62`）：WS 读上限设 `4 MiB`，由 relay 自行判定并 `close 1009`，关闭前短暂 drain 对端残留入站数据（≤500 ms）以免 TCP RST 吞掉 close 帧。若底层 WS 库在超限后无法发出 close 帧、客户端观察到连接重置（`1006`/null），同样视为合规。**恰好 `1048576` 字节** ≤ 1 MiB → 按 §7 第 6 条为 `FRAME_TOO_LARGE` + close `4009`（仅二进制帧；文本控制消息 > 64 KiB 已在更早阶段被拦截） |
| 转发语义（澄清 v1.2） | relay 转发 JSON 消息（controller↔host 的会话消息）时**重新序列化**：`type`/`id`/`payload` 原样，`session_id` 设为该会话 ID，`ts` 设为 relay 当前毫秒时间（入站可省略）。因此**转发后字节长度可与入站不同**（例：65536 → 65555）。接收方 MUST 按解析后的字段判断，不得按字节长度或原始字节比较；relay 不修改 `payload` |
| 连接角色 | `host`（PC / Android 手机 / Android TV）或 `controller`（PWA / iOS 壳 / 未来桌面端） |
| 同一身份重复连接 | 新连接顶掉旧连接：旧连接 close `4011 DEVICE_REPLACED`（同一 `device_id` 的 host，或同一 `controller_id` 的 controller） |

### 2.3 连接内消息顺序

- 同一 WS 连接内消息按发送顺序处理；relay MUST 保证 `session.opened` 先于该会话的任何二进制帧送达 controller。
- 同一会话内的 `input`／`stream.*`／`mode.*` 按到达顺序转发。

### 2.4 REST 错误体与 WS 错误帧

REST 错误（HTTP 4xx/5xx）：
```json
{"error": {"code": "PAIR_CODE_INVALID", "message": "pairing code is incorrect", "retryable": false}}
```
WS 错误帧（文本帧，非致命时连接保持）：
```json
{"type": "error", "id": "e-17", "payload": {"code": "INVALID_ACTION", "message": "x out of range", "retryable": false, "ref": "in-42"}}
```
- `ref`（可选）：触发本错误的消息 `id`。
- `ref` 规则（澄清 v1.2）：**非必填**。若触发消息带 `id` 且 relay 已解析出它（如 `INVALID_ACTION`、`INVALID_REQUEST`、`UNSUPPORTED_TYPE`、会话/限流类错误），relay SHOULD 回填 `ref` = 该 `id`；对无法关联到具体消息的错误（信封非法、控制消息 > 64 KiB 的 `PAYLOAD_TOO_LARGE`、二进制帧的 `FRAME_TOO_LARGE`/`INVALID_FRAME` 单次提示、心跳/会话级错误）可省略 `ref`。客户端 MUST 容忍 `ref` 缺失。
- `error` 帧的顶层 `id`/`session_id`/`ts` 均为**可选**：MVP relay 的 `error` 帧**不带顶层 `id`**（上方示例中的 `"id": "e-17"` 仅示意）；客户端 MUST 不依赖顶层 `id`。
- 转发时 relay 会补 `ts`/`session_id` 并重新序列化（见 §2.2「转发语义」）。
- 致命错误：发送 `error` 后按 §11 的 WS close code 关闭连接。

---

## 3. 角色与身份

| 角色 | 身份 | 凭据 | 说明 |
|---|---|---|---|
| host | `device_id` | `device_token`（`register` 时颁发） | Windows PC（`windows`）、Android 手机（`android_phone`）、Android TV/Google TV（`android_tv`） |
| controller | `controller_id` | `controller_token`（`pair/claim` 时颁发） | PWA/网页（`web`）/ iOS 原生（`ios`）/ Windows 原生（`windows`）/ Android 手机原生（`android`）/ Android TV 原生（`android_tv`） |
| 账号（user） | `user_id`（`usr_` + 16 hex） | `user_token`（`rdu_...`，`/api/v1/auth/register` 或 `login` 颁发） | 中继账号；`RELAY_REQUIRE_ACCOUNT=1`（默认）时 host 注册与 `pair/claim` 须带 `Authorization: Bearer rdu_...`，host 归属该账号（§4.7）。账号带 `role`：`admin` \| `user`（§4.7、§4.9） |
| relay | — | — | 配对、鉴权、会话授权、消息/帧路由、静态托管；不解析 JPEG 内容 |

`platform` 枚举：
- host `platform`：`windows` | `android_phone` | `android_tv`
- controller `client.platform`：`web` | `ios` | `windows` | `android` | `android_tv`

**信任关系**：controller 通过 6 位配对码获得对某一 host 的配对（`pairings` 记录）；此外，绑定到同一中继账号的 controller 与 host 之间视为同账号信任——即使没有显式 `pairings` 记录，`session.request` 也允许（v1.7，§5.4）。既未配对、又非同一账号 → `FORBIDDEN`。

---

## 4. REST API（`/api/v1`）

### 4.1 `GET /healthz`
200：
```json
{"status": "ok", "proto": 1, "time": 1798000000000, "devices_online": 2}
```

### 4.2 `POST /api/v1/devices/register` — host 注册
请求头：`X-Enroll-Secret: <RELAY_ENROLL_SECRET>`（仅当 relay 配置了该环境变量时必填）；`Authorization: Bearer rdu_...`（仅当 relay 开启账号门控 `RELAY_REQUIRE_ACCOUNT=1`（默认）时必填；带了则 host 归属该账号，缺少/失效 → 401 `AUTH_REQUIRED`）。
```json
{"name": "客厅电视", "platform": "android_tv", "client_version": "0.1.0"}
```
| 字段 | 类型 | 约束 |
|---|---|---|
| `name` | string | 1..64 字符，去除首尾空白，禁止控制字符 |
| `platform` | enum | `windows` \| `android_phone` \| `android_tv` |
| `client_version` | string | 可选，0..32 字符 |

201：
```json
{"device_id": "dev_3f9a1c02b7d4e615", "device_token": "rdt_...", "proto": 1, "server_time": 1798000000000}
```
错误：`INVALID_REQUEST`(400)、`AUTH_REQUIRED`(401，账号门控开启时缺少/失效的账号会话)、`FORBIDDEN`(403，enroll secret 错误/缺失，或该账号 host 数已达 `RELAY_MAX_HOSTS_PER_USER`)、`RATE_LIMITED`(429，默认 5 次/分钟/IP)。每次调用创建新设备；host 必须持久化 token 并在后续复用。

### 4.3 `POST /api/v1/devices/token/rotate` — 轮换 host token
鉴权：host token。body `{}`。200：`{"device_id":"dev_...","device_token":"rdt_<新>"}`。
旧 token 立即失效；旧 token 建立的 WS 连接被 close `4002`。

### 4.4 `POST /api/v1/pairing/codes` — host 生成 6 位配对码
鉴权：host token。body `{}`。201：
```json
{"code": "042917", "expires_at": 1798000300000, "ttl_s": 300}
```
规则：CSPRNG 均匀生成 `000000`–`999999`；TTL **300 s**；同一设备创建新码会立即作废该设备此前未使用的码；创建限速 1 次/5 s、10 次/小时/设备（超限 `RATE_LIMITED` 429）。同一配对码只允许 **5** 次错误尝试（第 6 次起 `PAIR_ATTEMPTS_EXCEEDED` 429，该码作废）。

### 4.5 `POST /api/v1/pairing/claim` — controller 用配对码领取 controller 凭据
鉴权：`RELAY_REQUIRE_ACCOUNT=1`（默认）时须带 `Authorization: Bearer rdu_...`（否则 401 `AUTH_REQUIRED`），且只能领取**本账号名下 host** 的配对码；`RELAY_REQUIRE_ACCOUNT=0` 时无需鉴权（持有配对码即证明）。
```json
{"code": "042917", "controller": {"name": "iPhone 15", "platform": "ios"}}
```
| 字段 | 约束 |
|---|---|
| `code` | `^[0-9]{6}$` |
| `controller.name` | 1..64 字符 |
| `controller.platform` | `web` \| `ios` \| `windows` \| `android` \| `android_tv` |

200：
```json
{
  "controller_id": "ctl_8b2d4e6f0a1c3e57",
  "controller_token": "rdt_...",
  "host": {"device_id": "dev_3f9a1c02b7d4e615", "name": "客厅电视", "platform": "android_tv"},
  "proto": 1
}
```
错误：`PAIR_CODE_INVALID`(400，码错误/不存在，或该码属于其他账号的 host——同样消耗一次尝试)、`PAIR_CODE_EXPIRED`(410)、`PAIR_CODE_USED`(409)、`PAIR_ATTEMPTS_EXCEEDED`(429)、`AUTH_REQUIRED`(401)、`RATE_LIMITED`(429，默认 10 次/分钟/IP)。
成功即消耗配对码（单次使用），写入 pairing（host ↔ controller）。重复领取同一码 → `PAIR_CODE_USED`。

### 4.6 配对管理

| 方法/路径 | 鉴权 | 说明 | 成功响应 |
|---|---|---|---|
| `GET /api/v1/host/pairings` | host token | 已配对 controller 列表 | 200 `{"controllers":[{"controller_id","name","platform","paired_at","online"}]}` |
| `GET /api/v1/controller/pairings` | controller token | 可见 host 列表（显式配对的 host + 同账号 host，v1.7，见 §4.8.4） | 200 `{"hosts":[{"device_id","name","platform","paired_at","online","source"}]}` |
| `DELETE /api/v1/host/pairings/{controller_id}` | host token | host 撤销某 controller | 204 |
| `DELETE /api/v1/controller/pairings/{device_id}` | controller token | controller 解除与某 host 的配对 | 204 |

- `online` 为 relay 当前 WS 在线状态（host 在线 / controller 在线）。
- 撤销配对立即生效：该 controller 与该 host 的任何 PENDING/ACTIVE 会话被关闭（`session.closed{reason:"rejected", detail:"unpaired"}`），后续 `session.request` 返回 `FORBIDDEN`。
- 不存在 → `NOT_FOUND`(404)。
- v1.7：`GET /api/v1/controller/pairings` 的 `hosts` 项新增 `source`（`"pairing"` \| `"account"`），且同账号合并进来的主机 `paired_at` 为 `null`（旧客户端须容忍 `paired_at` 可空）；语义见 §4.8.4。其余配对端点响应不变。

### 4.7 中继账号（`/api/v1/auth/*`，2026-12-24 新增）

账号让「只装应用、其他都在应用内完成」成立：在客户端内注册/登录后，host 注册与配对码领取都以账号令牌（`Authorization: Bearer rdu_...`）鉴权；`user_token` 只在注册/登录响应里出现一次，relay 只存 `SHA-256(token)`。

| 方法/路径 | 鉴权 | 请求体 | 成功响应 |
|---|---|---|---|
| `POST /api/v1/auth/register` | 无（Origin 校验 + IP 限流） | `{"username":"alice","password":"……","signup_code":"……"}`（`signup_code` 仅当 relay 设了 `RELAY_SIGNUP_CODE` 时必填） | 201 `{"user_id":"usr_…","username":"alice","role":"admin"\|"user","user_token":"rdu_…","expires_at":<ms>,"proto":1}` |
| `POST /api/v1/auth/login` | 无（Origin 校验 + IP 限流） | `{"username":"alice","password":"……"}` | 200，同上（含 `role`） |
| `GET /api/v1/auth/me` | `Bearer rdu_...` | — | 200 `{"user_id":"usr_…","username":"alice","role":"admin"\|"user","created_at":<ms>,"proto":1}` |
| `POST /api/v1/auth/logout` | `Bearer rdu_...` | `{}` | 200 `{"ok":true}`（该会话立即吊销） |

- `username`：3..32 字符，小写字母/数字/`_`/`.`/`-`，以字母或数字开头；`password`：8..128 字符、无控制字符。密码以 Argon2id 存储。
- 错误：`INVALID_REQUEST`(400，用户名/密码格式不合规)、409 `INVALID_REQUEST` "username is already taken"、401 `AUTH_FAILED` "invalid username or password"（不区分用户不存在与密码错误）、403 `FORBIDDEN` "account is disabled" / "account registration is disabled on this relay" / "invalid or missing signup code"、429 `RATE_LIMITED`（每 IP 每分钟 `RELAY_AUTH_PER_MIN`=20 次，注册与登录分别计数）。
- 会话有效期 `RELAY_SESSION_TTL_DAYS`（默认 30 天）；带**缺失**的 `Authorization` 头调用需登录的接口 → 401 `AUTH_REQUIRED`；带无效/过期/已登出的 `rdu_...` 令牌 → 401 `AUTH_FAILED`（`GET /auth/me`、`register`、`claim` 一致）。客户端对两种 401 都应清除本地账号令牌并提示重新登录。
- 账号登录**不替代** `device_token` / `controller_token`：WS 握手仍按 §5.1 用设备/控制器令牌；账号只决定「谁能注册 host、谁能领取该 host 的配对码」。
- `RELAY_REQUIRE_ACCOUNT=0` 时退回旧行为（匿名注册/领取），此时已登录账号仍会绑定 host 归属。
- **角色 `role`（v1.7）**：取值 `admin` \| `user`（`users.role`，默认 `'user'`）。注册时若当前没有任何 `admin`（含首个用户）或 `username` 归一化后等于环境变量 `RELAY_ADMIN_USERNAME`（可选），新用户为 `admin`；老库升级迁移后若没有任何 `admin`，最早注册（`created_at, rowid` 最小）的用户被提升为 `admin`。`role` 随 `/auth/register`、`/auth/login`、`/auth/me` 返回，客户端只读。
- 被禁用的账号（`disabled=true`）：登录 → 403 `FORBIDDEN` `"account is disabled"`；其全部 `user_sessions` 已被删除，旧令牌调 `/auth/me` 等需登录接口 → 401 `AUTH_FAILED`。

### 4.8 控制器会话与账号设备（v1.7 新增）

#### 4.8.1 `POST /api/v1/controller/session` — 账号换取 controller 凭据
鉴权：账号 `Authorization: Bearer rdu_...`；Origin 校验 + IP 限流（`RELAY_AUTH_PER_MIN`，与注册/登录分桶计数）。
```json
{"name": "Alice Web", "platform": "web", "controller_id": "ctl_8b2d4e6f0a1c3e57"}
```
| 字段 | 约束 |
|---|---|
| `name` | 可选；1..64 字符，去首尾空白、禁止控制字符；缺省或 `null` → `"Controller"` |
| `platform` | 必填；`web` \| `ios` \| `windows` \| `android` \| `android_tv`（与 §4.5 claim 同规则） |
| `controller_id` | 可选；本账号未吊销 controller 的 `ctl_…` 标识（客户端保存上次返回值后回传）。**控制器身份以服务端生成 id 为准，不按名称匹配**：带上该项 → 轮换该 controller 的令牌（并可更新其 `name`/`platform`）；未带、未知或属于其他账号 → 新建一行并生成新的 `ctl_…` id |

201：
```json
{"controller_id": "ctl_8b2d4e6f0a1c3e57", "controller_token": "rdt_...", "proto": 1}
```
- 创建的 controller 行写入 `user_id` = 当前账号。带有效 `controller_id` 时复用该行并**轮换**其 `controller_token`（旧 token 立即失效 → 401 `AUTH_FAILED`，旧 WS 连接被 close `4002`）；未带或无效则新建。同名同平台的多个控制端互不影响（名称只是显示名）。
- 错误：`INVALID_REQUEST`(400，`name`/`platform`/`controller_id` 不合规)、`AUTH_REQUIRED`(401)、`AUTH_FAILED`(401)、`RATE_LIMITED`(429)。
- 该 controller 与账号名下 host 的关系见 §4.8.4 / §5.4；它也仍可用 §4.5 配对码流程额外建立对具体 host 的显式配对。

#### 4.8.2 `GET /api/v1/account/devices` — 账号名下设备
鉴权：账号 `Bearer rdu_...`。200：
```json
{"devices": [{
  "device_id": "dev_3f9a1c02b7d4e615", "name": "Alice PC", "platform": "windows",
  "client_version": "0.2.0", "online": true, "last_seen_at": 1798000000000,
  "created_at": 1797990000000, "paired_controllers": 1
}]}
```
- 仅返回该账号名下**未吊销**的 host；`online` 为 relay 当前 WS 在线状态；`last_seen_at` 可为 `null`；`paired_controllers` 为与未吊销 controller 的显式配对数。
- 排序：`online=true` 优先，再按 `name`、`device_id` 升序。

#### 4.8.3 `DELETE /api/v1/account/devices/{device_id}` — 吊销账号名下设备
鉴权：账号 `Bearer rdu_...`。成功 → **204**（无响应体）。
- 效果：吊销该设备（其 `rdt_` 令牌立即失效，后续鉴权 401 `AUTH_FAILED`；在线 WS 被 close `4002`）；删除其全部 `pairings`；用 `close_session_between` 关闭其所有 PENDING/ACTIVE 会话（`session.closed{reason:"host_disconnected"}` / 对端 `controller_disconnected` 等价清理）；写审计 `account_device_delete`。
- 设备不存在或不属于该账号（不泄露存在性）→ 404 `NOT_FOUND`。

#### 4.8.4 `GET /api/v1/controller/pairings` 的合并语义（v1.7 更新）
鉴权：controller `Bearer rdt_...`。200：
```json
{"hosts": [{
  "device_id": "dev_...", "name": "Alice PC", "platform": "windows",
  "paired_at": 1798000000000, "online": false, "source": "pairing"
}, {
  "device_id": "dev_...", "name": "Zeta PC", "platform": "windows",
  "paired_at": null, "online": true, "source": "account"
}]}
```
- **显式配对**（`pairings` 表）的 host：`source="pairing"`，`paired_at` 为配对时间（数字）。
- 若该 controller 绑定了账号（`controllers.user_id` 非空），再并入该账号**全部未吊销** host：`source="account"`，`paired_at=null`；其他账号的 host 不会并入。
- 按 `device_id` 去重，**`pairing` 优先**（同一 host 既是显式配对又属同账号时只出现一次，`source="pairing"`、`paired_at` 为数字）。
- 排序：`online=true` 优先，再按 `name`、`device_id` 升序。
- 兼容性：旧客户端收到多出的 `source` 字段与可能为 `null` 的 `paired_at` 应按未知字段忽略 / 可空处理。

### 4.9 后台管理（`/api/v1/admin/*`，v1.7 新增）
鉴权：账号 `Authorization: Bearer rdu_...` 且 `role == "admin"`。无/过期/已登出令牌 → 401 `AUTH_REQUIRED` / `AUTH_FAILED`（同 §4.7）；有效令牌但 `role != "admin"` → 403 `FORBIDDEN` `"admin role required"`。写操作请求 Origin 校验并写审计。`RELAY_REQUIRE_ACCOUNT=0` 匿名模式下账号仍可用（首用户为 admin），但匿名请求无 admin 权限。

| 方法/路径 | 请求体 | 成功响应 |
|---|---|---|
| `GET /api/v1/admin/overview` | — | 200 `{"users":N,"devices":N,"online_devices":N,"controllers":N,"active_sessions":N}` |
| `GET /api/v1/admin/users` | — | 200 `{"users":[{"user_id","username","role","disabled":bool,"created_at","devices":N,"controllers":N}]}` |
| `PATCH /api/v1/admin/users/{user_id}` | `{"disabled": bool}` | 200 `{"user_id":"usr_…","disabled":bool}` |
| `DELETE /api/v1/admin/users/{user_id}` | — | 204 |
| `GET /api/v1/admin/devices` | — | 200 `{"devices":[{"device_id","name","platform","client_version","online","owner_user_id":string\|null,"owner_username":string\|null,"last_seen_at","created_at"}]}` |
| `DELETE /api/v1/admin/devices/{device_id}` | — | 204 |

- `overview`：`devices` = 未吊销 host 数；`controllers` = 未吊销 controller 数；`online_devices` = 当前 WS 在线的 host 数；`active_sessions` = hub 中当前会话数（PENDING+ACTIVE）。
- `users`：`devices`/`controllers` 为该用户名下未吊销设备/控制器数；含已禁用用户。
- `PATCH` 置 `disabled=true`：设置禁用标记并**删除该用户全部 `user_sessions`**（强制下线；旧令牌 401），写审计 `admin_user_disable`；`disabled=false` 恢复（审计 `admin_user_enable`）。不能禁用自己 → 400 `INVALID_REQUEST`；用户不存在 → 404 `NOT_FOUND`；`disabled` 非布尔 → 400 `INVALID_REQUEST`。
- `DELETE /admin/users/{user_id}`：不能删自己 → 400 `INVALID_REQUEST`；不存在 → 404 `NOT_FOUND`。删除用户、`user_sessions`、名下 controllers、devices（未吊销的吊销/删除）、其 `pairings` 与配对码，并关闭相关在线会话（`close_session_between` / `end_sessions_for`），在线 WS 连接被 close `4002`；审计 `admin_user_delete`。
- `DELETE /admin/devices/{device_id}`：效果同 §4.8.3（吊销设备、删除 pairings、关闭会话、审计 `admin_device_delete`），但**不校验归属**；不存在/已吊销 → 404 `NOT_FOUND`。
- `admin/devices` 返回全部未吊销设备（含无主设备，此时 `owner_user_id`、`owner_username` 为 `null`）。

---

## 5. WebSocket 消息

### 5.1 握手

**客户端 → relay：`hello`**（第一条消息，5 s 内）
```json
{
  "type": "hello",
  "id": "h-1",
  "payload": {
    "proto": 1,
    "role": "controller",
    "controller_id": "ctl_8b2d4e6f0a1c3e57",
    "token": "rdt_...",
    "client": {"name": "iPhone 15", "platform": "ios", "version": "0.1.0"}
  }
}
```
（host 的 `hello` 把 `controller_id` 换成 `device_id`（其已注册设备 ID），不带 `controller_id`。）
| 字段 | 适用角色 | 约束 |
|---|---|---|
| `proto` | 两者 | 必填，整数，必须为 `1` |
| `role` | 两者 | `host` \| `controller` |
| `device_id` | host | 必填，与 token 绑定的设备一致 |
| `controller_id` | controller | 必填，与 token 绑定的 controller 一致 |
| `token` | 两者 | host token 或 controller token（禁止放 URL） |
| `client` | 两者 | `{name, platform, version?}`；host 的 `platform` 必须是其注册时的值，controller 为 §3 的 controller 枚举；不一致 → `AUTH_FAILED` |

**relay → 客户端：`hello.ok`**
```json
{
  "type": "hello.ok",
  "id": "h-1",
  "payload": {
    "proto": 1,
    "role": "host",
    "device_id": "dev_3f9a1c02b7d4e615",
    "server_time": 1798000000000,
    "limits": {
      "hello_timeout_ms": 5000,
      "heartbeat_interval_ms": 10000,
      "heartbeat_timeout_ms": 30000,
      "invite_timeout_ms": 30000,
      "max_control_bytes": 65536,
      "max_frame_bytes": 524288,
      "max_input_msg_per_sec": 60
    }
  }
}
```
controller 的 `hello.ok` 用 `controller_id` 代替 `device_id`。

> **AWAIT_HELLO 判定顺序**（与 relay `ws.rs` 实现一致，测试 E2E-12 按此）：非文本首帧 → `4001`；文本 > 64 KiB → `4001`；信封非法（如 `{}`、非法 JSON）→ `error INVALID_REQUEST`/`PROTOCOL_ERROR` + close **`4003`**；信封合法但 `type != "hello"` → `error AUTH_REQUIRED` + close **`4001`**（详见 §2.2 与 §11.1）。

### 5.2 消息信封（所有 JSON 文本帧）

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `type` | string | 是 | 消息类型（§5.3 目录） |
| `id` | string | 否 | 1..32 字符，连接内唯一，用于关联 `error.payload.ref` |
| `session_id` | string | 会话态消息必填 | `ses_...`；仅 §5.3 中标注「会话态」的消息携带 |
| `ts` | int | 否 | 发送方时钟，Unix 毫秒 |
| `payload` | object | 是（缺省视作 `{}`） | 负载，见各消息定义 |

发送方 MUST 包含 `payload`（可为 `{}`）；接收方可把缺失的 `payload` 视作 `{}`。

### 5.3 消息目录（冻结）

方向记号：`C→R` controller→relay，`H→R` host→relay，`R→C` / `R→H` relay→客户端。
「转发」表示 relay 不改写负载、仅校验后投递给对端。

| `type` | 方向 | 会话态 | 说明 |
|---|---|---|---|
| `hello` / `hello.ok` | C/H→R / R→C/H | 否 | 握手（§5.1） |
| `ping` / `pong` | 任意→R / R→任意 | 否 | 应用层心跳/RTT（§8） |
| `error` | 任意方向 | 否 | 错误帧（§2.4、§11） |
| `session.request` | C→R | 否 | 请求会话 |
| `session.invite` | R→H | 是 | 有 controller 请求连接本 host |
| `session.accept` | H→R | 是 | host 接受 |
| `session.reject` | H→R | 是 | host 拒绝 |
| `session.opened` | R→C、R→H | 是 | 会话进入 ACTIVE |
| `session.close` | C/H→R | 是 | 主动关闭 |
| `session.closed` | R→C、R→H | 是 | 会话已结束（含原因） |
| `input` | C→R→H（转发） | 是 | 输入动作（白名单 §6） |
| `mode.get` | C→R→H（转发） | 是 | 查询 host 后端模式 |
| `mode.set` | C→R→H（转发） | 是 | 请求切换 `auto`/`root`/`nonroot` |
| `mode.state` | H→R→C（转发） | 是 | host 后端模式与能力状态（host 可主动推送） |
| `stream.configure` | C→R→H（转发） | 是 | 请求帧率/分辨率/质量 |
| `stream.state` | H→R→C（转发） | 是 | host 实际流参数（host 可主动推送） |
| `p2p.offer` | C→R→H（转发） | 是 | P2P SDP offer（§10） |
| `p2p.answer` | H→R→C（转发） | 是 | P2P SDP answer（§10） |
| `p2p.ice` | C↔R↔H（转发） | 是 | P2P ICE candidate，`candidate` 可为 `null`（§10） |
| `p2p.failed` | C↔R↔H（转发） | 是 | 本方 P2P 失败/放弃，回退中继（§10） |

> 未来扩展（非 MVP，勿实现）：`clipboard.*`、`file.*`、`audio.*`、`input.gamepad`。

### 5.4 会话消息详细定义

#### `session.request`（C→R）
```json
{"type": "session.request", "id": "c-1", "payload": {"host_device_id": "dev_3f9a1c02b7d4e615", "stream": {"preset": "balanced"}}}
```
| 字段 | 约束 |
|---|---|
| `host_device_id` | 必填；caller 必须已与 host 配对，**或**与 host 属同一账号（v1.7：controller 绑定的 `user_id` 非空且等于 host 的 `user_id`）。否则 `error FORBIDDEN` `"controller is not paired with host"` |
| `stream.preset` | 可选，`low` \| `balanced` \| `high`，缺省 `balanced` |

relay 行为：
- 创建 `session_id`，状态 `PENDING`，向 host 发 `session.invite`。
- 拒绝条件（对 caller 发 `error`，不创建会话）：既未配对又非同一账号 → `FORBIDDEN`；host 不在线 → `HOST_OFFLINE`（`retryable:true`）；host 已有 PENDING/ACTIVE 会话 → `SESSION_BUSY`；该 controller 连接已有 PENDING/ACTIVE 会话 → `SESSION_BUSY`。

#### `session.invite`（R→H）
```json
{"type": "session.invite", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"controller": {"controller_id": "ctl_...", "name": "iPhone 15", "platform": "ios"},
             "requested": {"preset": "balanced"}}}
```
host 必须在 **30 000 ms** 内回复 `session.accept` 或 `session.reject`；超时由 relay 关闭会话（`session.closed{reason:"timeout"}`）。

#### `session.accept`（H→R）
```json
{"type": "session.accept", "session_id": "ses_...",
 "payload": {"capabilities": {"...": "见 §5.5"}, "stream": {"preset": "balanced", "fps": 60, "long_edge": 960, "quality": 60, "max_bitrate_kbps": 12000}}}
```
- `capabilities` 必填（§5.5）；`stream` 必填（host 实际生效参数，已按 §9 钳制）。
- host 发送 `session.accept` 后即可开始发送二进制帧（顺序保证见 §2.3）。
- 若 host 无任何可用采集后端（`capabilities.backend.active == "none"` 或 `capabilities.capture.backend == "none"`），MUST 改发 `session.reject{reason:"unsupported"}`。

#### `session.reject`（H→R）
```json
{"type": "session.reject", "session_id": "ses_...", "payload": {"reason": "user_denied", "detail": "用户在主屏拒绝"}}
```
`reason` 枚举：`user_denied` \| `busy` \| `unsupported`；`detail` 可选（≤128 字符）。

#### `session.opened`（R→C、R→H）
发往 controller：
```json
{"type": "session.opened", "session_id": "ses_...",
 "payload": {"host": {"device_id": "dev_...", "name": "客厅电视", "platform": "android_tv"},
             "controller": {"controller_id": "ctl_...", "name": "iPhone 15", "platform": "ios"},
             "capabilities": {"...": "§5.5"},
             "stream": {"preset": "balanced", "fps": 60, "long_edge": 960, "quality": 60, "max_bitrate_kbps": 12000, "actual_fps": 0, "frame_seq": 0, "dropped": 0, "adaptive": "none"},
             "limits": {"max_frame_bytes": 524288, "max_stream_fps": 240, "max_bitrate_kbps": 200000, "max_input_msg_per_sec": 60}}}
```
（发往 host 时同样包含 `host`、`controller`、`capabilities`、`stream`。）
`limits` 字段说明：`max_frame_bytes` = 单帧上限（512 KiB，§7）；`max_stream_fps` = 帧率硬上限（240，§9）；`max_bitrate_kbps` = 码率上限（200000 kbps，§9）；`max_input_msg_per_sec` = 输入消息速率上限（60，§12）。

#### `session.close`（C 或 H → R）与 `session.closed`（R→C、R→H）
```json
{"type": "session.close", "session_id": "ses_...", "payload": {"reason": "user_closed"}}
{"type": "session.closed", "session_id": "ses_...", "payload": {"reason": "user_closed", "detail": null}}
```
`session.closed.reason` 枚举（冻结）：
| reason | 触发 |
|---|---|
| `user_closed` | 任一侧发 `session.close` |
| `rejected` | host 拒绝（`detail` = `user_denied`\|`busy`\|`unsupported`），或配对被撤销（`detail:"unpaired"`） |
| `timeout` | host 30 s 未响应 invite |
| `host_disconnected` | host WS 断开 |
| `controller_disconnected` | controller WS 断开 |
| `backend_lost` | host 采集后端在会话中失效（host 先发 `mode.state`，再 `session.close{reason:"backend_lost"}`） |
| `relay_shutdown` | relay 关闭（配合 WS close 4014） |
| `protocol_error` | 协议违规 |

会话关闭后：`session_id` 作废；host MUST 停止发送该会话帧；relay 拒绝任何引用旧 `session_id` 的消息（`error SESSION_NOT_FOUND`）。**MVP 不支持会话恢复**：重连后 controller 重新 `session.request`。

### 5.5 `capabilities` 对象（冻结）

```json
{
  "backend": {
    "requested": "auto",
    "active": "nonroot",
    "root_available": false,
    "fallback_reason": null,
    "remote_switch_allowed": true
  },
  "capture": {
    "backend": "media_projection",
    "max_fps": 15,
    "max_long_edge": 1280,
    "secure_content_black": true
  },
  "input": {
    "pointer": ["click", "scroll", "drag"],
    "keys": ["DpadUp", "DpadDown", "DpadLeft", "DpadRight", "DpadCenter", "Back", "Home", "Menu", "Enter"],
    "key_injection": "accessibility_nodes",
    "text": "accessibility"
  }
}
```
| 字段 | 枚举 / 说明 |
|---|---|
| `backend.requested` | `auto` \| `root` \| `nonroot`（控制器请求的意图） |
| `backend.active` | `root` \| `nonroot` \| `none`（实际生效后端；`none` = 无可用后端） |
| `backend.root_available` | bool，`su` 可用且返回 uid 0 |
| `backend.fallback_reason` | `null` \| `root_not_granted` \| `root_unsupported` \| `root_command_failed` \| `nonroot_permission_missing` \| `policy_disabled` |
| `backend.remote_switch_allowed` | bool，host 是否允许 controller 通过 `mode.set` 切换后端 |
| `capture.backend` | `media_projection` \| `root_screencap` \| `gdi` \| `dxgi` \| `none` |
| `capture.max_fps` / `capture.max_long_edge` | host 可提供的上限（int） |
| `capture.secure_content_black` | bool，存在 FLAG_SECURE/DRM 黑屏边界时为 `true`（提示 UI） |
| `input.pointer` | 支持的动作子集，元素 ∈ `move`\|`click`\|`down`\|`up`\|`scroll`\|`drag` |
| `input.keys` | 支持的 `key.code` 列表（§6.2）；空数组 = 不支持命名键 |
| `input.key_injection` | `sendinput` \| `root_input` \| `accessibility_nodes` \| `network_adb` \| `none` |
| `input.text` | `sendinput` \| `root_input` \| `accessibility` \| `none` |

controller MUST 以 `capabilities` 决定展示哪些控件；发送 host 不支持的动作时，host 回 `error UNSUPPORTED_ACTION`。

### 5.6 输入消息 `input`（C→R→H 转发）

```json
{"type": "input", "id": "in-42", "session_id": "ses_...",
 "payload": {"action": {"kind": "pointer.click", "x": 0.5123, "y": 0.4410, "button": "left", "count": 1}}}
```
- 坐标系：归一化 `[0,1]`，原点是**被采集画面**（host 主屏/当前采集区域）左上角；host 映射为 `px = floor(x * width)`，`py = floor(y * height)`，并钳制到 `[0, width-1]` / `[0, height-1]`。
- 数值必须是有限数（禁止 NaN/Infinity）；坐标建议保留 4 位小数。
- relay 做结构校验 + 范围校验（§6），不合法 → 不转发，向 sender 回 `error INVALID_ACTION`（`ref`=消息 `id`）；host MUST 再校验一次（纵深防御）。
- host 执行失败/不支持 → 向 controller 回 `error`：`code` ∈ `UNSUPPORTED_ACTION` \| `INVALID_ACTION` \| `ACTION_FAILED`，`ref` = 原 `input.id`（由 relay 转发 host 的 `error` 给该会话的 controller）。
- 限速：每会话 ≤ **60 条/秒**，突发 120（令牌桶，relay 执行）；超限 → `error RATE_LIMITED`（非致命，丢弃），持续超限 5 s → close `4004`。

---

## 6. 输入动作白名单（`input.payload.action`）

### 6.1 动作表

| `kind` | 字段 | 约束 | 说明 |
|---|---|---|---|
| `pointer.move` | `x`, `y` | `[0,1]` | 悬停/移动（仅 `pointer` 含 `move` 的 host；手机/TV 通常不支持） |
| `pointer.click` | `x`, `y`, `button?="left"`, `count?=1` | `button` ∈ `left`\|`right`\|`middle`（TV/手机仅 `left`）；`count` ∈ `{1,2}` | 点击/双击 |
| `pointer.down` | `x`, `y`, `button?="left"` | 同 `button` | 按下（配合 `pointer.move`/`pointer.up` 实现拖拽） |
| `pointer.up` | `x`, `y`, `button?="left"` | 同 `button` | 抬起 |
| `pointer.scroll` | `x`, `y`, `delta_x?=0`, `delta_y` | `delta_x`,`delta_y` 整数 `[-20,20]`，不同时为 0；`delta_y>0` = 向下 | 单位 `notch`（1 notch ≈ 一格滚轮） |
| `pointer.drag` | `from_x`, `from_y`, `to_x`, `to_y`, `duration_ms?=300` | 坐标 `[0,1]`；`duration_ms` 整数 `[50,3000]` | 手势拖拽 |
| `key` | `code`, `action?="press"`, `modifiers?=[]` | `code` ∈ §6.2；`action` ∈ `press`\|`down`\|`up`；`modifiers` ⊆ `MODIFIER_CODES`，≤4 个 | 命名键/方向键/组合键 |
| `text` | `text` | 1..1024 Unicode 标量，UTF-8 ≤ 4096 字节；允许 `\n`、`\t` 与可打印字符，禁止其他 C0/C1 控制字符 | 文本提交 |

未列出的 `kind` 或缺失必填字段 → `INVALID_ACTION`。未知多余字段忽略。`pointer.click` 等 `button` 在无右键能力的 host 上发 `right` → host 回 `UNSUPPORTED_ACTION`。

### 6.2 键码枚举（`key.code`，冻结）

```
Enter, Escape, Tab, Backspace, Delete, Insert, Home, End, PageUp, PageDown,
ArrowUp, ArrowDown, ArrowLeft, ArrowRight,
DpadUp, DpadDown, DpadLeft, DpadRight, DpadCenter, Back, Menu,
Space, F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM,
KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
Minus, Equal, BracketLeft, BracketRight, Backslash, Semicolon, Quote, Backquote,
Comma, Period, Slash
```
（v1.7 扩展：原 34 个键 + `KeyA..KeyZ` 26 + `Digit0..Digit9` 10 + `Minus, Equal, BracketLeft, BracketRight, Backslash, Semicolon, Quote, Backquote, Comma, Period, Slash` 11 = **81 个** `key.code`，向后兼容。）
`MODIFIER_CODES`（仅用于 `modifiers`）：`ShiftLeft, ShiftRight, ControlLeft, ControlRight, AltLeft, AltRight, MetaLeft, MetaRight`。

**跨平台映射表（host MUST 按此映射）**

| 协议 `code` | Windows (SendInput) | Android root (`input keyevent`) | Android 非 root / TV |
|---|---|---|---|
| `DpadUp/Down/Left/Right` | 方向键 VK_UP/DOWN/LEFT/RIGHT | `KEYCODE_DPAD_UP/DOWN/LEFT/RIGHT` | 见 ARCHITECTURE §5.4：API 31+ `accessibility_nodes` → `GLOBAL_ACTION_DPAD_UP/DOWN/LEFT/RIGHT`；API 28–30 → 方向焦点启发式且 `keys` 不得声明 `Dpad*`（`network_adb` 为预留枚举，MVP 不上报） |
| `DpadCenter` / `Enter` | VK_RETURN | `KEYCODE_DPAD_CENTER` / `KEYCODE_ENTER` | 无障碍节点点击 / `KEYCODE_DPAD_CENTER` |
| `Back` / `Escape` | VK_ESCAPE | `KEYCODE_BACK` / `KEYCODE_ESCAPE` | `GLOBAL_ACTION_BACK` / `KEYCODE_BACK` |
| `Home` | VK_HOME | `KEYCODE_HOME` | `GLOBAL_ACTION_HOME` |
| `Menu` | VK_APPS | `KEYCODE_MENU` | `KEYCODE_MENU` |
| `Space`, `Tab`, `Delete`, `Backspace`, `PageUp/Down`, `Arrow*`, `F1..F12`, `Insert`, `End` | 对应 VK | 对应 `KEYCODE_*`（无对应则 `UNSUPPORTED_ACTION`） | 按能力声明 |

- 不可打印字符不通过 `key` 发送，一律走 `text`。
- `text` 在 Android root 后端仅支持 ASCII 0x20–0x7E（`input text` 限制）；含非 ASCII 时 host 回 `UNSUPPORTED_ACTION` 并建议改用非 root `accessibility` 后端（见 ARCHITECTURE §5 已知边界）。此外因 host 对 `su -c` 参数做词法白名单（`^[A-Za-z0-9_.%-]+$`），含其他可打印 ASCII 标点或字面 `%s` 的文本同样回 `UNSUPPORTED_ACTION`（见 ARCHITECTURE §5.2）。
- `capabilities.input.keys` 是「当前生效后端 + 当前系统 API 级别」的精确子集：声明了就必须能执行，不能执行必须不声明（发送未声明键 → `UNSUPPORTED_ACTION`）。TV/手机非 root 的 `keys` 口径见 ARCHITECTURE §5.4 与 §5.3。

---

## 7. 二进制帧格式（screen frame，host→relay→controller）

relay 仅在**活动会话**内转发 host 的二进制帧给对应 controller；controller 发送二进制帧 → `error FORBIDDEN` 并 close `4006`。relay 校验帧头合法性（不解析 JPEG 内容），不合法处理见下。

**帧 = 24 字节定长头（大端）+ JPEG 字节流（SOI `FF D8` … EOI `FF D9`）**

| 偏移 | 长度 | 字段 | 类型 | 约束 |
|---|---|---|---|---|
| 0 | 2 | `magic` | bytes | 固定 `0x52 0x44`（ASCII `"RD"`） |
| 2 | 1 | `version` | u8 | 固定 `0x01` |
| 3 | 1 | `flags` | u8 | bit0 `KEYFRAME`（MJPEG 每帧都是完整帧，MVP 恒置 1）；bit1–7 保留必须为 0 |
| 4 | 4 | `seq` | u32 BE | 每个**会话**从 1 递增，回绕到 0 后继续（0 也是合法 seq）；`0` 保留给 host 未开始发送（`stream.state.frame_seq`） |
| 8 | 8 | `capture_ts_ms` | u64 BE | host 采集时刻（Unix 毫秒） |
| 16 | 2 | `width` | u16 BE | 1..7680 |
| 18 | 2 | `height` | u16 BE | 1..7680 |
| 20 | 4 | `jpeg_bytes` | u32 BE | 必须等于二进制消息总长 − 24；`4..524264`（即 `max_frame_bytes(524288) − 24`；无独立 reserved 字段，偏移 20..23 全部属于本字段） |

**校验规则（relay 与 controller 双向执行）**
1. 长度 ∈ [28, 524288]（24 字节头 + 至少 4 字节 JPEG）；`length == 24 + jpeg_bytes`；`jpeg_bytes ∈ [4, 524264]`；否则 `INVALID_FRAME`。
2. `magic/version/flags 保留位(==0)` 合法。
3. `width,height ∈ [1,7680]`；`jpeg_bytes ≥ 4`；`data[24]==0xFF && data[25]==0xD8`；`data[last-1]==0xFF && data[last]==0xD9`。
4. 帧数 `seq` 允许跳号（relay 可能丢帧）；controller 以最大 `seq` 统计丢帧 `drop = (seq - last_seq - 1)`。
5. relay 处理：不合法帧**丢弃**并发 `error{code:"INVALID_FRAME", retryable:true}`（对 sender 限频 1 条/秒）；同一连接 10 s 内累计 10 个非法帧 → close `4003`。
6. 二进制帧 > 512 KiB 且 ≤ 1 MiB（`524288 < length ≤ 1048576`，含恰好 `1048576`）→ `error{code:"FRAME_TOO_LARGE"}` 并 close `4009`；> 1 MiB 见 §2.2「传输层硬上限」：relay close `1009`（底层无法发 close 帧时可能为连接重置/`1006`——均合规），该帧 MUST NOT 被转发。
7. 背压策略：**drop-oldest**。relay 对每个 controller 连接维护有界发送队列（容量 8 帧 / 4 MiB，先到先服务）；队列满时丢弃**队头最旧帧**再入队新帧并计数 `frames_dropped`（仅日志/指标，不逐帧通知）。不缓冲超过上限。

**Golden vector（帧，36 字节）**
```
头  : 52 44 01 01 00 00 00 01 00 00 01 A2 A1 26 BC 00 03 C0 02 1C 00 00 00 0C
载荷: FF D8 FF E0 00 10 4A 46 49 46 FF D9   (12 bytes 伪 JPEG，仅用于结构测试)
完整: 5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9
字段: magic=RD version=1 flags=1(KEYFRAME) seq=1 capture_ts_ms=1798000000000
      width=960 height=540 jpeg_bytes=12 (u32 0000000C)
```
（`capture_ts_ms=1798000000000` → `0x000001A2A126BC00`；`960=0x03C0`；`540=0x021C`；`jpeg_bytes` 为例外：偏移 20..23 的 u32 BE。）

**边界向量（编解码器 MUST 自测）**
- `jpeg_bytes = 65536`（原 u16 上限之外的最小 100 KB 档）→ 头 `... 00 01 00 00`，合法，总长 65560；`jpeg_bytes = 102400`（100 KiB）→ 头 `... 00 01 90 00`，合法，总长 102424。
- `jpeg_bytes = 524264` → 总长 524288，合法（达上限）；`jpeg_bytes = 524265` → `FRAME_TOO_LARGE`（长度超过 512 KiB）。

---

## 8. 心跳、超时与重连

| 参数 | 值 | 执行方 |
|---|---|---|
| `hello` 超时 | 5 000 ms | relay（close 4001） |
| WS Ping 间隔 | 10 000 ms | relay 发 Ping（控制帧），客户端协议栈自动回 Pong |
| 心跳超时 | 30 000 ms 无任何入站帧（含 Pong/文本/二进制） | relay（close 4012 `HEARTBEAT_TIMEOUT`） |
| invite 超时 | 30 000 ms | relay（`session.closed{reason:"timeout"}`） |
| 应用层 `ping`/`pong` | 可选，客户端每 5–15 s 发一次测 hop RTT | 双方；relay 应答 `pong` |
| controller 重连退避 | 0.5, 1, 2, 4, 8 s，上限 10 s，±20% 抖动；重连后重新 `hello` → `session.request` | controller |
| host 重连退避 | 同上；重连后重新 `hello` | host |
| host 离线判定 | WS 断开即离线（`controller/pairings` 的 `online` 随之为 `false`） | relay |

`ping` / `pong` 示例：
```json
{"type": "ping", "id": "p-1", "payload": {"echo": 1798000000000}}
{"type": "pong", "id": "p-1", "payload": {"echo": 1798000000000, "server_time": 1798000000018}}
```
RTT(ms) = 收到 `pong` 的本地时间 − `echo`。

---

## 9. 流参数策略（帧率 / 分辨率 / 质量 / 码率）

| `preset` | `long_edge`（长边像素） | `fps` | `quality`（JPEG，1–100） | `max_bitrate_kbps`（kbps） | 适用 |
|---|---|---|---|---|---|
| `low` | 640 | 30 | 50 | 4000 | 弱网/移动蜂窝/低端手机 |
| `balanced`（默认） | 960 | 60 | 60 | 12000 | 默认 |
| `high` | 1280 | 60 | 70 | 25000 | 局域网 PC/TV 大屏 |

- 帧率支持标准刷新率档（30 / 60 / 120 / 144 / 165 … 上限 240），controller 可用 `stream.configure` 逐项覆盖。
- 硬上限（relay 校验 + host 钳制）：`fps ∈ [1, 240]`、`long_edge ∈ [320, 1920]`、`quality ∈ [40, 85]`、`max_bitrate_kbps ∈ [0, 200000]`（整数 kbps，`0` = 不限码率）。relay 在 `session.opened.payload.limits` 中通告 `max_stream_fps: 240`、`max_bitrate_kbps: 200000`（§5.4）。
- `max_bitrate_kbps`：编码目标码率上限（kbps）；`0` 表示不限。host 据此约束编码器码率（60 fps 1080p 可用 12000–25000；120/144/165 fps 视网络上调）。实现上，单帧 ≤ 2× 软预算（`1.5 × 码率/fps`）时直接发送并**拉长下一帧的采集起点**以守住平均码率；只有 > 2× 软预算才做一次降质重编码（最低 40），再发送并限速。重编码会额外耗一次 JPEG 编码时间，故不在轻微超预算时触发（Windows host 的 960×600 软件编码约 15–20 ms/次）。
- 采集短边按原宽高比缩放（向下取整、最小 1）；不放大（源小于目标则用源尺寸）。`width/height` 写入帧头。
- 多显示器：MVP 只采集 **主显示器/主屏**（PC primary monitor；Android 默认显示）。
- `stream.configure`（C→H 转发）：
```json
{"type": "stream.configure", "session_id": "ses_...",
 "payload": {"preset": "high", "fps": 144, "long_edge": 1280, "quality": 70, "max_bitrate_kbps": 25000}}
```
  字段全部可选；给 `preset` 时以预设值覆盖，再应用显式字段（`max_bitrate_kbps` 缺省沿用当前预设/基础值），最后按硬上限钳制；与预设不一致时 `preset` 回报 `"custom"`。未给 `preset` 时以 `balanced` 为基础值。host 应用后回 `stream.state`。
  relay 校验：`fps`、`long_edge`、`quality`、`max_bitrate_kbps` 必须为整数且落在上述区间；越界或类型错 → `error{code:"INVALID_REQUEST"}`（`payload.ref` = 原消息 `id`），不转发。
- `stream.state`（H→C 转发），host 在 `session.opened` 后首次以及任何变化时发送（≤1 条/秒）：
```json
{"type": "stream.state", "session_id": "ses_...",
 "payload": {"preset": "high", "fps": 60, "long_edge": 1280, "quality": 70,
             "max_bitrate_kbps": 25000, "actual_fps": 59.6, "actual_kbps": 18432,
              "frame_seq": 138, "dropped": 2, "adaptive": "none", "screen_available": true}}
```
| 字段 | 说明 |
|---|---|
| `preset` | 当前生效预设（自定义参数时为 `"custom"`） |
| `fps` / `long_edge` / `quality` / `max_bitrate_kbps` | 生效目标值（`max_bitrate_kbps`：0 = 不限） |
| `actual_fps` | host 实测最近 2 s 发送帧率（1 位小数） |
| `actual_kbps` | host 实测最近 2 s 实际发送码率（整数 kbps） |
| `frame_seq` | 最近已发送帧的 `seq` |
| `dropped` | host 侧因队列满而主动跳过的帧数（累计） |
| `screen_available` | host 当前能否采集屏幕（布尔，缺省视为 `true`）。`false` 表示桌面已锁屏 / 显示器休眠等导致采集暂时失败：**会话保持打开**，host 按 100 ms→200→400→800→1600→2 s 退避重试，恢复后自动继续推帧并置回 `true`；controller 应显示「主机屏幕暂不可用」提示而不是关闭会话 |

- **自适应降级（host 侧，自动）**：若最近 3 s 内 `actual_fps < 0.6×fps`，或最近 10 帧平均「采集+编码+发送」耗时 > `1.5 × (1000/fps) ms`，先降 `high→balanced`，再降 `balanced→custom`（`long_edge=720`、`quality=50`，保留 `balanced` 的 12 Mbps / 60 fps 目标；软件 JPEG 的 960×600 管线实测约 41 ms/帧、约 24 fps，720×450 约 28 ms/帧、约 54 fps）。`adaptive:"stepdown"` 并推送 `stream.state`。`custom` 之后继续按 `fps` 折半（60→30→16→8→6→4，不低于 4）。**不再自动降到 `low`**：`low` 的 4 Mbps 码率会让动态画面实际帧率低于 `balanced`（12 Mbps）；用户显式选择 `low` 时仍可继续下调 `fps`。只降不自动升，controller 可显式 `stream.configure` 重置。静止画面（`note_idle`，无发送帧）不参与帧率/耗时判定，不会触发降档。
- **暂停**：控制器切后台/断开后由心跳超时关闭会话并停止采集；MVP 不提供独立 `stream.pause`。

---

## 10. P2P 信令（`p2p.*`，v1.5 新增）

同一局域网 / 可打洞时，controller 与 host 通过 WebRTC 直连传输视频帧；打洞失败或策略禁止时**继续走 relay 中继**（§7 二进制帧格式不变）。relay 只做**会话内转发**：不解析 SDP / ICE 内容，不参与 DTLS 握手，也不感知数据面状态。

| `type` | 方向 | 会话态 | 说明 |
|---|---|---|---|
| `p2p.offer` | C→R→H | ACTIVE | controller 发起的 SDP offer |
| `p2p.answer` | H→R→C | ACTIVE | host 的 SDP answer |
| `p2p.ice` | 双向 C↔R↔H | ACTIVE | ICE candidate；`candidate` 可为 `null`（end-of-candidates） |
| `p2p.failed` | 双向 C↔R↔H | ACTIVE | 本方 P2P 失败/放弃，回退中继 |

消息形状（信封 `session_id` 必填；`payload.session_id` 可选，若出现 MUST 与信封一致）：

```json
{"type": "p2p.offer", "id": "po-1", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"session_id": "ses_0a1b2c3d4e5f6071", "sdp": {"type": "offer", "sdp": "v=0\r\n..."}}}
```
```json
{"type": "p2p.answer", "id": "pa-1", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"session_id": "ses_0a1b2c3d4e5f6071", "sdp": {"type": "answer", "sdp": "v=0\r\n..."}}}
```
```json
{"type": "p2p.ice", "id": "pi-1", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"session_id": "ses_0a1b2c3d4e5f6071",
             "candidate": {"candidate": "candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host",
                           "sdpMid": "0", "sdpMLineIndex": 0, "usernameFragment": "abcd"}}}
{"type": "p2p.ice", "id": "pi-2", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"session_id": "ses_0a1b2c3d4e5f6071", "candidate": null}}
```
```json
{"type": "p2p.failed", "id": "pf-1", "session_id": "ses_0a1b2c3d4e5f6071",
 "payload": {"session_id": "ses_0a1b2c3d4e5f6071", "reason": "ice_failed"}}
```

**转发规则**（与 `input` / `mode.*` / `stream.*` 会话消息一致）：
- relay 校验会话存在、处于 `ACTIVE` 且发送方是会话成员（controller 或 host），然后转发给**另一方**：controller 发出的只给 host，host 发出的只给 controller。
- 方向：`p2p.offer` 只能 controller 发（→ host）；`p2p.answer` 只能 host 发（→ controller）；`p2p.ice` / `p2p.failed` 双向。
- relay 原样转发 `payload`（仅按 §2.2 重新序列化并补 `ts` / `session_id`），**不解析** SDP / candidate。
- 错误语义：缺信封 `session_id`，或 `payload.session_id` 与信封不一致 → `INVALID_REQUEST`；会话不存在 / 已结束 / 非 ACTIVE → `SESSION_NOT_FOUND`；非会话成员 → `FORBIDDEN` 并 close `4006`；方向不符（host 发 `p2p.offer`、controller 发 `p2p.answer`）→ `FORBIDDEN`（非致命，连接保持）。
- 大小上限：受控制消息上限 `max_control_bytes` 约束（默认 64 KiB；`RELAY_MAX_CONTROL_BYTES` 可调，**下限 32 KiB**，配置下限在 relay 校验）。SDP 通常 2–6 KiB，足够容纳；超限按 `PAYLOAD_TOO_LARGE` 处理（§2.2）。

**数据面与回退**：
- 协商成功后建立 WebRTC `RTCPeerConnection`（DTLS-SRTP 加密）。视频帧走 DataChannel，通道名固定为 **`frames`**；每条 binary 消息 = 一个 §7 帧（24 字节头 + JPEG），与 WS 中继的二进制帧格式完全相同（§7）。控制消息（`input` / `stream.*` / `mode.*`）仍走 WS。
- 回退：任一方发送 `p2p.failed{reason}`（如 `ice_failed`、`unsupported`、`datachannel_closed`），或 controller 在超时内未进入 `connected` 状态，则双方继续使用 WS 中继发送 §7 帧；**P2P 失败不关闭会话**，也不产生 `session.closed`。
- 会话关闭后 `session_id` 作废，任何 `p2p.*` 消息一律 `SESSION_NOT_FOUND`；P2P 通道由双方自行关闭。
- 安全：信令经 WSS 加密传输，relay 转发 SDP / ICE 明文（见 SECURITY §11）；P2P 数据面为 WebRTC DTLS-SRTP 加密通道。

### 10.1 H.264 视频轨道（v0.3.2，向后兼容）

- controller 在 `p2p.offer` 中额外添加一个 `m=video` transceiver，方向 `recvonly`；不添加该 m-line 的旧 controller 仍走 §7 DataChannel JPEG 路径。
- host 检测到 offer 含 `m=video` 时，从 offer 中提取浏览器声明的 H.264 payload type 与 `a=fmtp`（优先 `packetization-mode=1`，如 `42001f` / `42e01f`），按**原样 fmtp + 相同 PT** 注册到 webrtc-rs MediaEngine，并在 `set_remote_description` **之前** `add_track`；answer 因此保留 `m=video` 并发送 `sendonly` 视频轨道，SSRC 随机生成。若 offer 未提供 H.264，则 answer 拒绝视频 m-line，仅保留 DataChannel/JPEG 回退。
- 视频轨道建立且 PeerConnection 处于 `connected` 后，host 用 H.264 实时编码并直接发送 Annex-B 采样；**此时不再发送 §7 JPEG 帧**，控制/输入消息仍走 WS。PC host 默认优先使用 Windows Media Foundation GPU H.264 MFT（NVENC/QSV/AMF 由驱动提供，输入 BGRA→NV12），不可用或 `DESKFABRIC_ENCODER=software` 时回退 OpenH264。编码后端写入日志（`H.264 encoder backend=... hardware=...`），按 `stream.configure` 的 fps 与 `max_bitrate_kbps` 控制。
- controller 收到 `ontrack` 后把轨道挂到 `#remoteVideo`，覆盖在 `#screen` 画布上仅负责显示；指针/键盘事件仍由画布捕获并按既有 `input` 消息发送，坐标仍按主机宽高归一化。
- controller 用 `requestVideoFrameCallback` 统计视频呈现帧率、H.264 帧数与画面尺寸，并显示在 HUD/统计面板；JPEG 路径继续使用帧序/字节统计。
- 回退：视频轨道未协商、未连接、编码失败或样本写入失败时，host 自动回到 §7 DataChannel JPEG（再失败回 WS 中继）；controller 隐藏视频层，继续用 `#screen` 画布显示。DPR/同队几何关系不变（§6）。

---

## 11. 错误码总表（冻结）

### 11.1 WS close codes

| code | 名称 | 含义 |
|---|---|---|
| 1000 | Normal | 正常关闭 |
| 1009 | Message Too Big | 超过传输层 1 MiB 硬上限（relay 拒绝并关闭；若底层 WS 库在超限后无法发送 close 帧，客户端可能观察为连接重置 `1006`——两者均合规，见 §2.2） |
| 1011 | Internal Error | relay 内部错误 |
| 4001 | `AUTH_REQUIRED` | 5 s 内未发送 `hello`；或首条消息不是 `hello`（非文本帧、文本 > 64 KiB、或**信封合法**但 `type != "hello"`）。注意：首条文本**信封非法**（含 `{}` 缺 `type`）优先按 `4003` |
| 4002 | `AUTH_FAILED` | token 无效/已轮换/角色或身份不匹配 |
| 4003 | `PROTOCOL_ERROR` | JSON 非法、信封非法（缺必填 `type` 如 `{}`、字段类型错）、连续非法帧（10 次/10 s）；AWAIT_HELLO 阶段的信封非法也在本码（§2.2） |
| 4004 | `RATE_LIMITED` | 持续超速（如 input > 60/s 达 5 s） |
| 4005 | `UNSUPPORTED_VERSION` | `proto != 1` |
| 4006 | `FORBIDDEN` | 越权路由（controller 发二进制帧、非会话成员发会话消息等） |
| 4007 | `SESSION_BUSY` | host 或 controller 已有未结束会话 |
| 4008 | `HOST_OFFLINE` | 目标 host 不在线 |
| 4009 | `FRAME_TOO_LARGE` | 二进制帧 `524288 < length ≤ 1048576`（含恰好 1 MiB；> 1 MiB 归 1009/1006，§2.2） |
| 4010 | `PAYLOAD_TOO_LARGE` | 控制消息 > 64 KiB（持续/恶意时关闭） |
| 4011 | `DEVICE_REPLACED` | 同一身份的新连接顶替旧连接 |
| 4012 | `HEARTBEAT_TIMEOUT` | 30 s 无入站帧 |
| 4013 | `SESSION_NOT_FOUND` | `session_id` 不存在/已关闭 |
| 4014 | `SHUTDOWN` | relay 正在关闭 |

### 11.2 错误码（REST `error.code` / WS `error.payload.code`）

| code | HTTP | WS close（致命时） | retryable | 说明 |
|---|---|---|---|---|
| `INVALID_REQUEST` | 400 | — | false | 字段缺失/类型错误/JSON 非法 |
| `UNSUPPORTED_TYPE` | — | — | false | 未知消息 `type`（非致命） |
| `UNSUPPORTED_VERSION` | 400 | 4005 | false | 协议版本不支持 |
| `AUTH_REQUIRED` | 401 | 4001 | false | 缺少/未完成鉴权 |
| `AUTH_FAILED` | 401 | 4002 | false | 凭据无效/已轮换/不匹配 |
| `FORBIDDEN` | 403 | 4006 | false | 未配对且非同账号/越权/非 admin 调管理接口/`remote_switch_allowed=false` 时 `mode.set` |
| `NOT_FOUND` | 404 | — | false | 资源不存在 |
| `HOST_OFFLINE` | 409 | 4008 | true | host 不在线 |
| `SESSION_BUSY` | 409 | 4007 | true | 对方或自己已有未结束会话 |
| `SESSION_NOT_FOUND` | 404 | 4013 | false | 会话不存在/已关闭 |
| `PAYLOAD_TOO_LARGE` | 413 | 4010 | false | 控制消息 > 64 KiB |
| `FRAME_TOO_LARGE` | 413 | 4009 | false | 帧 > 512 KiB |
| `INVALID_FRAME` | — | 4003（累计） | true | 帧头/JPEG 标记非法（单次非致命） |
| `INVALID_ACTION` | 400 | — | false | 输入动作字段/范围非法 |
| `UNSUPPORTED_ACTION` | — | — | false | host 不支持该动作/键码/文本 |
| `ACTION_FAILED` | — | — | true | host 执行动作失败（后端错误） |
| `PAIR_CODE_INVALID` | 400 | — | false | 配对码错误（消耗一次尝试） |
| `PAIR_CODE_EXPIRED` | 410 | — | false | 配对码过期（TTL 300 s） |
| `PAIR_CODE_USED` | 409 | — | false | 配对码已使用 |
| `PAIR_ATTEMPTS_EXCEEDED` | 429 | — | false | 配对码错误次数超限（5 次），该码作废 |
| `RATE_LIMITED` | 429 | 4004 | true | 频率超限 |
| `DEVICE_REPLACED` | — | 4011 | false | 同身份新连接顶替 |
| `HEARTBEAT_TIMEOUT` | — | 4012 | true | 心跳超时 |
| `SHUTDOWN` | — | 4014 | true | relay 关闭 |
| `INTERNAL` | 500 | 1011 | true | 内部错误 |

WS `error` 帧示例：`{"type":"error","payload":{"code":"RATE_LIMITED","message":"input rate exceeded","retryable":true,"ref":"in-42"}}`。
`message` 为简短英文/中文可读描述（≤200 字符），客户端 MUST 以 `code` 做逻辑判断，不得解析 `message`。

---

## 12. 状态机（线上可见状态，relay 为权威）

### 12.1 WS 连接（每个连接）

```mermaid
stateDiagram-v2
  [*] --> AWAIT_HELLO: TCP/WS 升级成功
  AWAIT_HELLO --> AUTHENTICATED: hello 校验通过 → hello.ok
  AWAIT_HELLO --> CLOSED: 5s超时/非文本首帧/文本>64KiB/type≠hello(4001) · 信封非法(4003) · hello内容非法(4002/4005)
  AUTHENTICATED --> AUTHENTICATED: ping/pong · 会话消息
  AUTHENTICATED --> CLOSED: 正常关闭1000 / 心跳超时4012 / 限流4004 / 协议错4003 / 被顶替4011 / relay 关闭4014
```

### 12.2 会话（relay 权威；controller 与 host 本地镜像）

```mermaid
stateDiagram-v2
  [*] --> PENDING: C session.request → R 创建 + R→H session.invite
  PENDING --> ACTIVE: H session.accept → R→双方 session.opened
  PENDING --> CLOSED: H session.reject / 30s timeout / 任一方断线 / 撤销配对
  ACTIVE --> CLOSED: session.close / 任一方断线 / backend_lost / relay_shutdown
  CLOSED --> [*]: R→双方 session.closed{reason}
```
- 只有 `ACTIVE` 状态转发 `input` / `mode.*` / `stream.*` / `p2p.*` / 二进制帧。
- 一条 WS 连接同一时刻最多参与 1 个 PENDING/ACTIVE 会话；一台 host 同时最多 1 个会话（MVP）。

### 12.3 后端模式（host 本地状态，经 `mode.state` 暴露线上）

`requested ∈ {auto, root, nonroot}`，`active ∈ {root, nonroot, none}`：

```mermaid
stateDiagram-v2
  [*] --> RESOLVING: 启动 / mode.set / 权限变化
  RESOLVING --> ROOT: requested=root 且 root 可用
  RESOLVING --> ROOT: requested=auto 且 root 可用
  RESOLVING --> NONROOT: requested=nonroot 且 非root 采集就绪（MediaProjection 已授权）
  RESOLVING --> NONROOT: root 不可用/失败 → 回退非root（fallback_reason）
  RESOLVING --> NONE: 非root 权限也不可用
  ROOT --> RESOLVING: 白名单命令连续失败3次 / su 失效
  NONROOT --> RESOLVING: 权限被系统撤销
  ROOT --> NONROOT: 回退（fallback_reason=root_command_failed）
  NONROOT --> NONE: 采集权限丢失
```
- `mode.set`（C→H 转发）：`{"type":"mode.set","session_id":"ses_...","payload":{"mode":"root"}}`；`mode ∈ auto|root|nonroot`。
  - `remote_switch_allowed=false` → relay 或 host 回 `error FORBIDDEN`，附带当前 `mode.state`。
  - 合法 → host 执行切换，无论成功/回退都回 `mode.state`（这是 `mode.set` 的唯一确认）。
- `mode.get`（C→H 转发）：`{"type":"mode.get","session_id":"ses_...","payload":{}}` → host 回 `mode.state`。
- `mode.state`（H→C 转发）：
```json
{"type": "mode.state", "session_id": "ses_...",
 "payload": {"requested": "auto", "active": "nonroot", "root_available": false,
             "fallback_reason": "root_not_granted", "remote_switch_allowed": true,
             "since": 1798000000000, "capabilities": {"...": "§5.5"}}}
```
- 「非 root 采集就绪」= `MediaProjection` 已授权（ARCHITECTURE §5.5 规则 2 裁定 R9）。`AccessibilityService` 未启用时仍可 `active="nonroot"`（仅观看）：`capabilities.input` 必须为 `pointer=[]`、`keys=[]`、`key_injection="none"`、`text="none"`，controller 只展示画面并提示在 host 上开启无障碍；host 不因缺少无障碍而关闭会话。
- 切换导致 `active == "none"` 时：host 先发 `mode.state`，再发 `session.close{reason:"backend_lost"}`。

### 12.4 controller 客户端视图（参考）

```
DISCONNECTED → CONNECTING → AUTHENTICATING → IDLE(已选 host)
IDLE --session.request--> REQUESTING --session.opened--> STREAMING
REQUESTING --error/session.closed--> IDLE
STREAMING --session.closed/断线--> IDLE 或 DISCONNECTED(自动重连退避)
```

---

## 13. 限流与配额（relay 默认值，可由环境变量覆盖）

| 项 | 默认 | 范围 |
|---|---|---|
| `register` 每 IP | 5 次/分钟 | 可配 |
| `pairing/codes` 每设备 | 1 次/5 s，10 次/小时 | 固定下限 |
| `pairing/claim` 每 IP | 10 次/分钟 | 可配 |
| `auth/register`、`auth/login` 每 IP | 20 次/分钟（分别计数） | 可配（`RELAY_AUTH_PER_MIN`） |
| `controller/session` 每 IP | 20 次/分钟（独立分桶） | 可配（`RELAY_AUTH_PER_MIN`） |
| 每配对码错误尝试 | 5 次 | 固定 |
| `input` 每会话 | 60 条/秒，突发 120 | 可配 |
| `stream.configure` 每会话 | 5 条/秒 | 固定 |
| `mode.set` 每会话 | 1 条/2 秒 | 固定 |
| 控制消息大小 | 64 KiB | 固定（协议常量） |
| 二进制帧大小 | 512 KiB | 固定（协议常量） |
| relay 每 controller 发送队列 | 8 帧 / 4 MiB，drop-oldest | 固定 |
| 配对码 TTL | 300 s | 固定（协议常量） |

---

## 14. 一致性测试向量

各语言实现（Rust `crates/rd-protocol`、Kotlin `agents/android/core`、JS `clients/web`）MUST 用以下向量自测编解码：
1. **帧头**：§7 Golden vector（`5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9`），以及 §7 边界向量（`jpeg_bytes=65536` 头 `...00010000`、`jpeg_bytes=102400` 头 `...00019000` 必须被接受；`jpeg_bytes=524264` 合法、`524265` 超限）。
   - 反例（必须拒绝 `INVALID_FRAME`）：`magic` 改 `5245`；`version=02`；`flags=02`；`jpeg_bytes=00000000`（<4）；`jpeg_bytes` 与长度不符（如头写 `0000000D` 而载荷 12 字节，或 `00010000` 而总长 36）；缺 `FFD9` 结尾；总长 24（无载荷）。
2. **JSON 信封**（语义等价，字段顺序无关）：
   - `{"type":"pointer.click","x":0.5,"y":0.5}` 的 `input.payload.action` 合法；
   - `x:1.2`、`count:3`、`delta_y:0`（与 `delta_x:0` 同时）、`text` 含 `\u0000` → `INVALID_ACTION`；
   - `ping` `echo` 原样回显。
3. **坐标映射**：`x=0.5,y=0.5` 对 960×540 → `(480, 270)`；`x=1.0,y=1.0` → `(959, 539)`。
4. 实现方应在各自测试目录内置一份上述向量副本（`tests/e2e/vectors/` 由 QA 统一维护为最终真源）。

---

## 变更记录

| 日期 | 版本 | 变更 |
|---|---|---|
| 2026-12-23 | v1（冻结） | 初版：REST 配对/注册、WS 握手、会话、输入白名单、24 字节帧头、错误码、心跳、流策略、测试向量 |
| 2026-12-23 | v1.1（勘误，实现前裁定，`proto` 仍为 1） | §7 帧头 `jpeg_bytes` 由 u16 改 **u32 BE（偏移 20..23）**，取消 `reserved` 字段（原约束 1..524264 与 u16 上限 65535 自相矛盾，>65535 字节的合法帧无法编码）；头长仍 24 字节；Golden vector 与 §14 正反例同步更新。裁定人 architect，提出人 relay-dev（t14）。 |
| 2026-12-23 | v1.1（澄清，无线上格式变化，`proto` 仍为 1） | §12.3 明确「非 root 采集就绪」= `MediaProjection` 已授权；`AccessibilityService` 未启用时仍可 `active="nonroot"`（仅观看，`capabilities.input.*` 为空/`none`）。§6.2 映射表：TV/手机非 root 的 D-pad 按 API 31+ `GLOBAL_ACTION_DPAD_*` / API 28–30 节点启发式（不得声明 `Dpad*`）；`network_adb` 为预留枚举，MVP 不上报。同步 ARCHITECTURE §5.4/§5.5 与 §10 R5/R9。裁定人 architect（t3 + t5 反证）。 |
| 2026-12-23 | v1.2（澄清，无线上格式变化，`proto` 仍为 1；QA t12 E2E 实测提出） | ① **AWAIT_HELLO 判定顺序**：首条帧先按信封解析——非文本/文本 > 64 KiB/信封合法但 `type != "hello"` → `4001`；信封非法（如 `{}` 缺 `type`）→ `4003`（§2.2、§5.1、§11.1、§12.1）。② **WS `error.ref` 可选**：仅当触发消息带 `id` 且 relay 解析出时回填；信封非法、控制消息超长、帧错误提示等可省略；`error` 顶层 `id` 可选（MVP relay 不发），客户端 MUST 容忍缺失（§2.4）。③ **转发语义**：relay 转发 JSON 消息时重新序列化并补 `ts`（relay 毫秒）与 `session_id`，`payload` 不变；转发后字节长度可不同于入站，接收方按解析后字段断言（§2.2、§2.4）。④ **> 1 MiB 帧**：relay 拒绝并关闭，该消息 MUST NOT 被转发/处理；客户端通常见 close `1009`，底层无法发 close 帧时表现为连接重置（`1006`），两者均合规（参考实现：WS 读上限 4 MiB + relay 自判 >1 MiB → 优雅 close `1009`、关闭前 drain ≤500 ms；恰好 1 MiB 仍为 `FRAME_TOO_LARGE`+`4009`）（§2.2、§7、§11.1）。⑤ 复核：`INVALID_FRAME` 的 `retryable` 在 §7 第 5 条与 §11.2 均为 `true`，无矛盾（QA 旧笔记误记，已撤销）。裁定人 architect，提出人 qa（t12）。 |
| 2026-12-23 | v1.3（扩展枚举，向后兼容，`proto` 仍为 1；原生 TV 控制端需要） | controller `client.platform` / `pair/claim controller.platform` 增加 `android_tv`；host 侧不变（`windows`/`android_phone`/`android_tv`）。relay 的 REST 与 WS 校验同步接受 `android_tv`；旧 SQLite 库启动时重建 `controllers` 表以扩展 CHECK 约束并保留原数据。裁定人 lead，提出人用户（四端原生互相控制需求）。 |
| 2026-12-24 | v1.4（新增接口，向后兼容，`proto` 仍为 1；用户要求「只装应用、应用内搞定」） | 新增 §4.7 账号接口 `/api/v1/auth/{register,login,me,logout}`；§4.2 `register` 与 §4.5 `claim` 在 `RELAY_REQUIRE_ACCOUNT=1`（默认）时须带 `Authorization: Bearer rdu_...`，host 归属账号、claim 仅限本账号 host；`RELAY_REQUIRE_ACCOUNT=0` 保留旧匿名行为；§13 增加 `auth` 限流。 |
| 2026-12-24 | v1.5（新增字段与消息类型，向后兼容，`proto` 仍为 1；用户要求高帧率 / 码率画质可选 / P2P 直连） | ① 帧率硬上限 20 → **240**（`FPS_MAX`，`limits.max_stream_fps=240`）。② §9 预设更新：`low` 640/30/50/4000、`balanced` 960/60/60/12000、`high` 1280/60/70/25000。③ 新增 `max_bitrate_kbps`（整数 kbps，0 = 不限，硬上限 200000）：`stream.configure` 可选项（越界/类型错 → `INVALID_REQUEST`）、`stream.state` 新增 `max_bitrate_kbps` 与 `actual_kbps`、`session.opened.limits` 新增 `max_bitrate_kbps: 200000`。④ 新增 §10 P2P 信令 `p2p.offer` / `p2p.answer` / `p2p.ice` / `p2p.failed`（relay 会话内转发，不解析 SDP；DataChannel 名 `frames`，回退继续走 WS 中继）；控制消息上限下限 32 KiB 以容纳 SDP。⑤ relay 静态资源（非 `/api`、非 `/ws`、非 `/healthz` 的 GET/HEAD）响应加 `Cache-Control: no-cache`。⑥ 原 §10–§13 顺延为 §11–§14。 |
| 2026-12-24 | v1.7（新增接口、字段与授权规则，向后兼容，`proto` 仍为 1；同账号设备直连 + 后台管理） | ① 账号新增 `role: "admin"\|"user"`（`/auth/register`、`/auth/login`、`/auth/me`），首用户/无 admin 时或 `RELAY_ADMIN_USERNAME` 命中的注册用户为 admin，老库迁移提升最早用户；禁用账号删除全部会话。② 新增 §4.8：`POST /api/v1/controller/session`（账号换取 controller，带 `controller_id` 时轮换该 controller 令牌，控制器身份为生成的 `ctl_…` id 而非名称）、`GET /api/v1/account/devices`、`DELETE /api/v1/account/devices/{device_id}`；`GET /api/v1/controller/pairings` 合并同账号主机并新增 `source`、`paired_at` 可空、去重与排序规则。③ 新增 §4.9 后台管理 `/api/v1/admin/{overview,users,users/{id},devices,devices/{id}}`。④ §5.4 `session.request` 授权扩展为「已配对 **或** 同账号」。⑤ §6.2 `key.code` 由 34 扩至 81（`KeyA..KeyZ`、`Digit0..Digit9`、`Minus/Equal/BracketLeft/BracketRight/Backslash/Semicolon/Quote/Backquote/Comma/Period/Slash`）。⑥ §13 增加 `controller/session` 限流。 |
| 2026-12-25 | 向后兼容新增字段与行为（`proto` 仍为 1） | ① `stream.state` 新增 `screen_available`（布尔，缺省 `true`）：host 采集暂时失败（锁屏/显示器休眠）时不再发 `session.close{reason:"backend_lost"}` 结束会话，而是保持会话、按 100 ms→2 s 退避重试并在恢复后自动继续，控制器显示「主机屏幕暂不可用」提示。② PC host 运行期间保持系统与显示器唤醒（`SetThreadExecutionState`），防止休眠/息屏导致采集中断。 |
