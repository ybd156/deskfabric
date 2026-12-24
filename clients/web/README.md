# RD 控制端 PWA（`clients/web/`，t7）

零构建、零依赖（无 npm 包、无打包器、无转译）的响应式控制端：iOS Safari / 主屏 PWA / WKWebView 壳，以及任何现代桌面浏览器都能直接打开。负责中继账号登录/注册、配对、主机列表、发起会话、渲染远端 JPEG 帧、触摸/鼠标/键盘/方向键输入映射、`mode.set` 模式切换、流参数预设、统计与自动重连。

协议见 [docs/PROTOCOL.md](../../docs/PROTOCOL.md)（v1），安全要求见 [docs/SECURITY.md](../../docs/SECURITY.md) §9.1，设计背景与 iOS 能力矩阵见 [docs/spikes/ios.md](../../docs/spikes/ios.md)。

## 快速运行

```powershell
# 1) 起中继（Rust，监听 27183；中继会直接托管 clients/web 作为静态目录）
cd relay; cargo run --release
#    浏览器打开 http://127.0.0.1:27183/

# 2) 或者把静态目录设成任意位置
$env:RELAY_STATIC_DIR = 'D:\Documents\远程桌面\clients\web'; cargo run --release
```

中继托管时，`index.html` 等静态资源由 `relay/src/http.rs` 提供，并带安全响应头：

```
Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline';
  img-src 'self' blob: data:; connect-src 'self' ws: wss:; worker-src 'self'; manifest-src 'self';
  frame-ancestors 'none'; base-uri 'none'; form-action 'self'
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
X-Frame-Options: DENY
```

不在中继后面时（如用任意静态文件服务器）页面仍能用，但 `index.html` 里的 `<meta http-equiv="Content-Security-Policy">` 是第二道防线（不含 `frame-ancestors`，该指令在 meta 中无效）。

**HTTPS 要求**：Service Worker、`crypto.subtle` 与安全上下文特性只在 `https://` 或 `http://localhost` 下可用。真机 iOS 走中继前面的反向代理（Caddy/Nginx）终止 TLS；局域网明文只在壳的 Debug 构建里用于调试。

## 目录

```
clients/web/
  index.html                 单页（四个视图：账号登录/注册 / 配对 / 主机列表 / 会话 + 底部控制面板 sheet）
  app.js                     视图胶水：状态机订阅、WS/帧/输入/统计/模式/全屏/生命周期
  styles.css                 响应式样式（安全区 env()、横竖屏、sheet、D-pad、文本栏）
  manifest.webmanifest       standalone、theme #0b1220、图标 180/192/512
  sw.js                      应用壳缓存（先缓存后网络），绝不缓存 /api/、/ws、/healthz、非 GET
  icons/                     180/192/512 PNG（由 scripts/make-icons.mjs 生成）
  src/
    protocol.js              v1 信封/消息/输入动作/关闭码 校验，帧头 v1.1 解析（纯函数）
    input.js                 指针/触摸/键盘/方向键/文本 → v1 动作（纯函数 + InputController）
    frame.js                 JPEG 解码、按 contain 绘制到 canvas、帧序号/丢帧统计
    stats.js                 fps / 带宽 / RTT / 帧计数滚动统计（纯函数）
    state.js                 配对/连接/会话 UI 状态机（reducer，纯函数）
    reconnect.js             指数退避 + 抖动（纯函数，与 PROTOCOL §5.3 一致）
    features.js              运行时能力探测（安全区、软键盘视口、全屏、Wake Lock、SW…）
    api.js                   REST 客户端（/api/v1/auth/*、/api/v1/pairing/*、/api/v1/controller/*、/api/healthz）
    ws.js                    文本 WS 封装：hello 握手、ping/pong RTT、自动重连
  scripts/
    make-icons.mjs           生成 180/192/512 图标（纯 Node）
    smoke-browser.mjs        端到端冒烟：真实中继 + 模拟 host + 无头 Chrome (CDP) 22 项检查
    fixtures/smoke.jpg       真实 320×180 JPEG（56 KB 以内），供冒烟测试的模拟 host 发帧
  tests/
    protocol.test.mjs        信封/输入/帧头 v1.1（含 >64KB payload 与 100KB 帧边界）
    frame-input.test.mjs     坐标归一化（含信箱）、滚动档位、文本分片、键码、合并发送
    state.test.mjs           状态机（配对/连接/会话/断线/关闭码/重连/重放）
    static.test.mjs          静态守卫：无 HTML sink、CSP、manifest、SW 清单、localStorage 键、URL 白名单
    api-account.test.mjs     账号 API：注册/登录/me/登出、401 错误透传、claim 携带账号 Bearer
  screenshots/               smoke-browser.mjs 产出的截图
```

## 测试与验证

```powershell
cd clients\web
npm test                                        # node --test "tests/*.test.mjs" → 56/56
node scripts\smoke-browser.mjs                  # 真实中继 + 无头 Chrome → 22/22，截图到 screenshots/
node scripts\smoke-browser.mjs --keep-open      # 失败时保留页面/进程便于观察
```

`smoke-browser.mjs` 自己拉起中继（`tests/e2e/lib/relay.mjs` 的 `startRelay()`，随机端口，临时数据目录）、注册一个 `windows` 的模拟 host 并连上中继 WebSocket、接收 `session.invite` 并接受、以 12 fps 发 `320×180` 的真实 JPEG 帧（v1.1 头 + `tests/e2e/lib/frames.mjs` 的 `buildFrame`），然后用 CDP 驱动无头 Chrome（`CHROME_PATH` 或默认安装路径；移动视口 `390×844 @2x` + 触摸模拟）走完整流程。它检查：

| # | 检查 | 说明 |
|---|---|---|
| 1 | 中继托管 index.html（200） | 静态目录默认解析到 `clients/web` |
| 2 | 中继下发的 CSP 响应头 | 含 `default-src 'self'`、`frame-ancestors 'none'` |
| 3 | 首次进入显示配对视图 | |
| 4–5 | 生成 6 位配对码 → 输入 → 配对成功；token 进 `localStorage` | token 不进 URL（`/index.html`） |
| 6 | 主机列表显示名称 + 在线状态 | |
| 7 | 控制器 WS 连上并收到 `hello.ok` | |
| 8–9 | 模拟 host 收到 `session.invite` → 接受 → 进入会话视图 | |
| 10 | 画布上确实画出了真实 JPEG 帧（中心像素为蓝色矩形、角落仍是信箱区） | 按 `contain` 缩放，画布尺寸随视口 |
| 11 | HUD 出现数值 fps 与带宽 | `N fps · N KB` |
| 12–13 | 画布点按 → host 收到 `pointer.click`，坐标归一化为 `(0.5, 0.5)` | |
| 14 | `DpadUp` → host 收到 `key` `press` | |
| 15 | 文本栏输入 `hi 你好` → host 收到 `text`（含 CJK） | |
| 16–17 | 面板切到 `root` → host 收到 `mode.set{root}`；`mode.state` 反映为「当前生效：root · root 可用：是」 | |
| 18 | 统计表填充（帧率/已接收帧/丢帧/乱序/非法帧/流量/最近帧大小） | RTT 在冒烟时长内显示 `—`（未断言） |
| 19 | 结束会话回到主机列表 | |
| 20 | 刷新后 token 保留并重连 | |
| 21 | 全流程无 console error / CSP 违规 / 页面异常 | 忽略本脚本自身 `getImageData` 探测引起的 Chrome `willReadFrequently` 性能提示 |

真机（iOS Safari / 主屏 PWA / WKWebView）未验证 —— 见 [docs/spikes/ios.md](../../docs/spikes/ios.md) §10.2–§10.3。

## 实现要点

### 中继账号（登录 / 注册 / 退出）

- 启动时若 `localStorage['rd.account.token']` 存在，先用 `GET /api/v1/auth/me` 校验；缺失或被中继以 `401 AUTH_FAILED` / `AUTH_REQUIRED` 拒绝时显示 `#viewAuth` 登录/注册视图（两个 tab：登录 / 注册，注册 tab 带可折叠的「邀请码（可选）」输入；Enter 提交，内联错误直接显示中继返回的 `error.message`）。
- 登录 / 注册成功（`POST /api/v1/auth/login` / `POST /api/v1/auth/register`）后把 `user_token` 存入 `rd.account.token`、用户名存入 `rd.account.username`，然后继续原有配对流程；账号保存在中继服务器上（`relay/src/auth.rs` / `relay/src/http.rs`）。
- `POST /api/v1/pairing/claim` 携带 `Authorization: Bearer <账号 token>`；控制器 token 流程（`/api/v1/controller/*` 列表、WS `hello`）不变，账号 token 绝不发往 WS 或控制器 token 端点。claim 返回 `401 AUTH_REQUIRED` / `AUTH_FAILED` 时丢弃本机账号 token 并回到登录视图。
- 顶栏显示已登录用户名与「退出登录」按钮：先尽力发 `session.close` 并断开 WS/关闭会话，清除账号 token 与用户名并回到登录视图，再尽力调用 `POST /api/v1/auth/logout`（网络错误忽略）。

### 协议（v1）

- `hello` 必须 5 秒内发出，`token` **只**放消息体，不进 URL；`platform` 恒为 `ios`（Safari / 主屏 PWA / WKWebView 一致），桌面调试时为 `web`。
- 文本帧 ≤ 64 KiB、二进制帧 ≤ 512 KiB、传输帧上限 1 MiB；超限直接判协议错误并断开重连。
- 二进制帧格式 v1.1（24 字节头 + JPEG）：`"RD"`、version=1、flags(bit0=KEYFRAME)、seq(u32 BE)、capture_ts_ms(u64 BE)、width(u16 BE)、height(u16 BE)、jpeg_bytes(u32 BE)；JPEG 以 `FFD8` 开头 `FFD9` 结尾；`jpeg_bytes` 必须等于载荷长度。32 位以上全部大端。解析在 `src/protocol.js`（`parseFrameHeader` / `extractJpeg`）。
- 收到 `error` / 关闭码 4001/4003/4008/4010/4011 等按 `state.js` 的映射回到配对视图并给出文案（如 4011「身份被接管」）；`1001`/`1006`/`1012`/`1013` 走 `reconnect.js` 的 0.5→1→2→4→8→10 s 指数退避 + ±20% 抖动。
- `pagehide` 时若在会话中发 `session.close`（best effort），释放 host 侧会话。
- 切后台（`visibilitychange` 隐藏）：暂停帧渲染节流统计、手动 `wake` 关闭；回到前台若 WS 已断立即重连并从 `resume` 状态重新进入（必要时重新 `session.request`）。

### 渲染

- `src/frame.js`：`createImageBitmap(Blob)`（不可用时回退 `Image` + `object URL`）→ 按 `contain` 计算目标矩形（保持宽高比、居中、其余区域留黑）→ `ctx.drawImage` → 立即 `bitmap.close()` 释放。
- 画布像素尺寸 = 视口尺寸 × `devicePixelRatio`（上限 2），CSS 尺寸 100%；渲染在 `requestAnimationFrame` 中节流（最多每帧一次绘制，只画最新一帧），旧帧直接丢弃并计入 `dropped`。
- 帧序号 `seq` 用于 `已接收帧 / 丢帧（序号缺口）/ 乱序或重复 / 非法帧` 统计。

### 输入

- 画布上 `pointerdown/move/up`（CSS `touch-action: none`，手势全部由页面自己实现）：位移 ≤ 10 CSS px 判定为点按 → `pointer.click`；两次点按间隔 ≤ 260 ms → `count: 2`；按住不动 550 ms → `pointer.down`，之后的移动按 33 ms 节流发 `pointer.move`，抬起发 `pointer.up`；长按后拖拽 / 右键拖拽 → `pointer.drag`（`makeDrag(from, to, durationMs)`，默认 300 ms，夹在 `DRAG_DURATION_MIN..MAX` 内）。
- 滚轮 / 两指滑动 → `pointer.scroll`：`createScrollAccumulator`（28 px 一档）累积成整数档位，单次 `|delta| ≤ SCROLL_LIMIT(20)`；面板上的滚动按钮直接发 ±3 档。
- 坐标归一化到 `0..1` 并**按信箱（letterbox）折算**：落在黑边上的点击被夹到帧边界（`input.js` 的 `clamp01Round` + 渲染层的目标矩形完成）。
- D-pad（↑↓←→ + 中心 + 返回/主页/菜单）：只显示 `capabilities.input.keys` 里的键，点按发 `key` `press`（`code ∈ DpadUp/Down/Left/Right/Center/Back/Home/Menu/Enter`）；硬件键盘方向键/Enter/Esc 映射到对应 `code`，粘滞修饰键（Ctrl/Alt/Shift/Meta）通过 `modRow` 勾选，随下一个键一起发 `modifiers`。
- 文本栏：隐藏输入框锚定软键盘（零宽空格 `TEXT_SENTINEL` 保持光标在末尾），用 `textDiff(prev, next)` 计算增量并 `chunkText` 分片（每片 ≤ `TEXT_MAX_SCALARS(1024)` 码点且 ≤ `TEXT_MAX_BYTES(4096)` UTF-8 字节，代理对不拆开）后发 `text`；输入法组合期间（`compositionstart` → `compositionend`）不发送；回车或「发送」按钮发 `key` `Enter` 并清理已发送文本。
- 指针事件 60/s 合并：`pointer.move` 合并到 33 ms 节流窗口，只发最新坐标；`createPacer({rate: INPUT_RATE(55)})` 限制每秒最多 55 个输入动作（低于中继 60/s 的限流）。
- 按 `capabilities` 裁剪 UI：`input.pointer` 决定是否启用手势层；`input.keys` 决定 D-pad 哪些键可见；`input.text === 'none'` 禁用文本栏；`backend.remote_switch_allowed` 决定是否显示模式切换（否则只显示当前模式徽标）；`backend.fallback_reason` 映射成中文提示；`capture.secure_content_black` 时显示黑屏边界提示；`stream.state` 更新 HUD 的预设/分辨率。

### 模式与流参数

- 面板（底部 sheet）：「模式」段（自动 / 非 root / root）+ 当前生效徽标 + 可用性/回退原因；「画质」段（low / balanced / high 三档预设，发 `stream.configure`）；「统计」表；「诊断」表（UA、平台、安全区、DPR、全屏、SW、WS 状态等）。
- 请求 `mode.set` 后按钮进入 pending，直到收到对应 `mode.state`（或 5 s 超时提示）；`mode.state` 是唯一权威显示。

### 安全（SECURITY §9.1）

- 仅 `textContent` / `createElement`，全仓无 `innerHTML` / `outerHTML` / `insertAdjacentHTML` / `document.write`（`tests/static.test.mjs` 断言）。
- `localStorage` 只允许：`rd.account.token`、`rd.account.username`、`rd.controller.token`、`rd.controller.id`、`rd.controller.platform`、`rd.controller.name`、`rd.relay.url`、`rd.ui.preset`、`rd.ui.mode`。
- 中继地址只接受 `http(s)://` / `ws(s)://`；用户输入的查询参数不拼接进 DOM。
- 帧只在内存中解码，不落盘、不进缓存；SW 只缓存静态壳，跳过 `/api/`、`/ws`、`/healthz` 与所有非 GET 请求。
- 有原生壳桥（`window.webkit.messageHandlers.rd`）时：`wake` 走 `isIdleTimerDisabled`、配对/清除时 `token.set` 镜像进 Keychain（壳在文档开始前回填 `localStorage`）；无桥时完全走 Web API。

### Service Worker 缓存清单说明（与 SECURITY §9.1 的差异，已上报架构侧）

SECURITY §9.1 写的是「只缓存 index.html / app.js / styles.css / manifest」。本实现没有打包步骤、`app.js` 以 ES modules 加载 `src/*.js`，因此 SW 的 `SHELL` 额外包含：

```
./, index.html, app.js, styles.css, manifest.webmanifest,
icons/icon-180.png, icons/icon-192.png, icons/icon-512.png,
src/{protocol,input,frame,state,stats,reconnect,features,api,ws}.js
```

仍**全部是同源静态脚本/图片，不含任何 API 响应或帧数据**；`/api/`、`/ws`、`/healthz` 与非 GET 一律不进缓存（`tests/static.test.mjs` 断言 `SHELL` 与 `app.js` 的 import 图完全一致，避免漏缓存或夹带）。如果架构侧坚持 4 文件清单，需要引入打包步骤（把 `src/*` 打进 `app.js`），这会破坏「零构建」约束，建议更新 §9.1 文字。

## 已实现但未在桌面验证的项

- iOS 真机上的软键盘遮挡（`visualViewport` resize → `syncCanvas`，`interactive-widget=resizes-content`）、安全区 `env()` 实值、全屏（iOS Safari 无 Fullscreen API）、主屏 PWA 的 `display: standalone`、Wake Lock（iOS Safari 16.4+ 才支持，壳内走原生桥）、后台/锁屏断线与恢复。
- 高 DPR 小屏上的实际帧率与解码耗时。
- 防缩放/防误触在 iOS 上的效果：viewport `user-scalable=no` + CSS `touch-action: none` + `-webkit-touch-callout: none` + `overscroll-behavior: none`（**没有**用 `gesturestart` JS 拦截，iOS Safari 上仍是页面级 pinch 的潜在风险，需真机确认；见 docs/spikes/ios.md §13）。
- 多指手势（双指拖拽/滚动）的阈值手感。

真机验收步骤见 [docs/spikes/ios.md](../../docs/spikes/ios.md) §10.3。
