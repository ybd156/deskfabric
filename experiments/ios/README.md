# experiments/ios — iOS 控制端方案验证（t2 spike）

> 这是 **spike 实验件**，不是发布代码。发布实现位于 `clients/web/`（PWA）与 `clients/ios/`（WKWebView 壳），见 `docs/spikes/ios.md` §11 的 t7 交接清单。
> 本目录的协议是 **spike-0**（room 码 + 宽松 hello），与冻结的 `docs/PROTOCOL.md` v1（proto=1，token 鉴权、session.request/invite/accept 握手、`payload.action.kind` 命名）**不是同一套线上格式**；两者字段映射见 `docs/spikes/ios.md` §5 与 `src/protocol-lite.js`。

## 一键复跑（Windows / macOS / Linux 均可，零 npm 依赖）

前置：Node.js ≥ 22（本机 v24.21.0）；Chrome/Chromium（本机 Chrome 159，用于无头冒烟；可用 `--chrome <path>` 指定，或设 `CHROME_PATH`）。

```powershell
cd experiments/ios

# 1) 单元测试：帧头 v1.1 编解码、输入映射、mock-relay 握手与转发
node --test tests/frame-format.test.mjs tests/input-map.test.mjs tests/mock-relay.test.mjs
#   → tests 38 / pass 38 / fail 0

# 2) 桌面浏览器端到端冒烟（无头 Chrome + 真实 mock-relay + 真实 Node WS 主机）
node scripts/smoke-browser.mjs
#   → 38/38 checks passed；截图写入 screenshots/

# 3) 手工体验（桌面浏览器，推荐 Chrome DevTools 切手机视口 390×844）
node mock-relay.mjs --port 8787
#   打开 http://127.0.0.1:8787/ → 顶栏「本地演示」：内置 mock host，不连中继即可验证渲染/触摸/键盘/TV 遥控/能力探测
#   远程会话演示：打开 http://127.0.0.1:8787/?source=remote&room=123456（自动连中继；host 端用任意 WS 客户端按 spike-0 hello 接入，见 src/protocol-lite.js）
#   最省事的是跑 scripts/smoke-browser.mjs：它自起 mock-relay + Node 主机，跑完「配对→视频帧→点击转发」全链路
```

重新生成图标：`node scripts/make-icons.mjs`（纯 Node 手写 PNG 编码，无依赖）。

## 文件地图

| 文件 | 作用 |
|---|---|
| `index.html` / `styles.css` | 单页控制端（零构建、零第三方脚本）。布局：顶栏（状态/全屏/诊断抽屉）+ 舞台 canvas + HUD + 模式切换（触摸 / 触控板 / TV 遥控）+ 键盘与文本栏 + 诊断抽屉（能力探测、统计、日志） |
| `manifest.webmanifest` / `sw.js` / `icons/*` | PWA 安装与离线壳。SW **只缓存静态壳**（`./`、`index.html`、`styles.css`、`app.js`、`manifest.webmanifest`、图标），显式跳过 `/api/`、`/ws`、`/healthz`、跨域与非 GET |
| `src/app.js` | 控制端主逻辑：连接/重连（指数退避 + 抖动）、会话状态机、指针/滚轮/触摸手势/键盘/文本栏事件 → 输入动作、渲染循环、HUD、诊断抽屉、唤醒锁、全屏、`--app-height`（visualViewport） |
| `src/input-map.js` | 纯函数：`GestureMapper`（direct / trackpad / tv 三模式）、`keyToAction`、`mergeModifiers`、`diffTextInput`（哨兵输入框 + 码点差分，适配 iOS 软键盘无 keydown）、`reconnectDelay(attempt, rand)` |
| `src/frame-renderer.js` | RD v1.1 帧渲染：`createImageBitmap(Blob)` → `drawImage(ImageBitmap)`；不支持时回退 `Image + decode()`；统计 decoded/errors/fps/drop，连续 seq 丢帧计数 |
| `src/protocol-lite.js` | spike-0 消息构造/分类 + **v1.1 帧头** `parseFrameHeader` / `extractJpeg` / `jpegFromBinary`（与冻结协议一致） |
| `src/features.js` | 运行环境能力探测（WS binaryType、Pointer Events、`createImageBitmap(Blob)`、OffscreenCanvas、Wake Lock、Fullscreen API、SW、standalone、安全上下文、DPR、内存等），产出诊断表行 |
| `src/mock-host.js` | 合成桌面「主机」：960×600 画布 12 fps 渲染（窗口、图标、输入事件面板、seq/时间戳），`handleAction()` 把收到的输入记录并画到画面上；用于本地演示与冒烟断言 |
| `mock-relay.mjs` | 单文件 WS 中继（room 码、host/controller 角色、host 转发、controller 二进制直通、丢弃最旧队列、心跳）+ 静态文件服务器（带 CSP 响应头）+ `/healthz`；`--port`、`--host` |
| `tests/frame-format.test.mjs` | v1.1 帧头金向量、边界（宽度/长度/JPEG 魔数/截断/多帧粘包）、golden 36 字节帧 |
| `tests/input-map.test.mjs` | 手势三模式、坐标归一化、长按/双击/双指滚动/滚轮、键映射、粘滞修饰键、文本差分（含 emoji 代理对）、重连退避、帧渲染/协议纯函数 |
| `tests/mock-relay.test.mjs` | 中继：静态文件 + CSP 头、无 token 握手、房间配对、host 离线、输入转发、二进制帧直通、超限拒绝、重连 |
| `scripts/smoke-browser.mjs` | 无头 Chrome CDP 冒烟：起 mock-relay（随机空闲端口）→ 打开页面 → 断言本地帧/触摸/滚轮/键盘/文本/TV/诊断/SW → 再以真实 Node WS 主机跑「配对 → 视频帧 → 点击转发」→ 截图 → 退出码 0/1 |
| `scripts/make-icons.mjs` | 生成 `icon-180.png`（apple-touch-icon）与 `icon-512.png`（manifest） |
| `screenshots/` | 冒烟截图：`smoke-local.png`（触摸模式 + 本地演示）、`smoke-local-sheet.png`（诊断抽屉）、`smoke-tv.png`（TV 遥控）、`smoke-remote.png`（经中继远程会话） |

## 冒烟脚本覆盖了什么（`scripts/smoke-browser.mjs`，38 项）

- 本地演示：页面 `data-ready`、canvas 首帧解码（`decoded ≥ 4`、`frameWidth=960`、`errors=0`、`useBitmap=true`）、HUD 文本含 `fps · KB · ms · 丢`；
- 触摸（direct）：单击 → `click{count:1}`；双击 → 第二次 `count:2`；拖动 → `pointer.down + ≥3×pointer.move + pointer.up`；右键（鼠标右击）→ `click{button:'right'}`；双指滑动 → `scroll{dy>0}`；滚轮 → `scroll{dy>0}`；
- 键盘：可打印 `a` → `text("a")`；`Tab` → `key Tab down/up`；粘滞 `Ctrl` + `Tab` → `key{key:'Ctrl+Tab', code:'Tab', modifiers.ctrl:true}` 且 up 也带 `ctrl:true`；
- 文本栏：`你好a` → `text("你好a")` + 3×Backspace；`😀` → `text("😀")` + 1×Backspace（按 Unicode 码点而非 UTF-16 单元）；
- TV 模式：D-pad 显示、鼠标行隐藏、`ArrowUp` → `DpadUp down/up`、`OK` → `DpadCenter down/up`；
- 诊断抽屉：`capTable` 19 行、`statTable` 16 行；SW 注册成功（`scope /`）；
- 经中继远程会话（真实 WS 主机）：controller 收到 `welcome{hostOnline:true}` → 7 帧 320×200 v1.1 帧解码 `errors=0` → 点击（坐标按 16:9 信箱内容矩形换算）→ 主机收到 `{"type":"input","seq":1,"action":{"type":"click","x":0.3,"y":0.4,...}}`；
- 全程无 console error / 未捕获异常 / CSP 违规。

## 已知限制（spike 自身，不是产品缺陷）

1. spike-0 线上格式 ≠ v1：`hello` 无 token、`input.action` 用 `type` 而非 `kind`、`key` 用 `e.key` 名与布尔修饰键、滚动为浮点归一化增量、拖动为 down/move/up 序列。**t7 接入真实中继前必须加一层 v1 适配器**（见 `docs/spikes/ios.md` §5.4 的 8 条适配点）。
2. `mock-relay.mjs` 只实现 spike-0 房间转发，不含 v1 的鉴权/会话握手/限速/心跳超时；v1 中继由 t4 实现。
3. 所有 iOS 真机行为（Safari / 主屏 PWA / WKWebView）**未验证**；本目录只在桌面 Chrome 159 无头 + Node 24 上实测。详见 `docs/spikes/ios.md` §9。
4. `clients/ios/`（SwiftUI + WKWebView 壳、Xcode 工程）不在本 spike 范围（t7 交付），本机无 macOS/Xcode，无法编译。
