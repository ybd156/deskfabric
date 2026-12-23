# Spike：iOS 控制端技术路径（PWA + WKWebView）（t2）

- 状态：**定稿（桌面实测 + 平台事实研究）；全部 iOS 真机行为（Safari / 主屏 PWA / WKWebView）与 Swift 编译未验证**
- 适用版本：iOS 16.4+（Safari、主屏 PWA、WKWebView 壳）；实验验证环境为桌面 Chrome 159 无头 + Node.js 24（Windows）。
- 关联：`docs/ARCHITECTURE.md` §3.4（PWA + 薄壳选型）、§6（`clients/web/`、`clients/ios/` 目录）、§9.1/§9.3（验收门槛与不可验证项）；`docs/PROTOCOL.md` §5–§11；`docs/SECURITY.md` §4（传输）、§9（Web 客户端安全）；`docs/spikes/android.md`、`docs/spikes/tv.md`；实现任务 **t7**（`clients/web/` + `clients/ios/`）。
- 本 spike 的代码与脚本（实验件，**不进入发布构建**）：`experiments/ios/`（零 npm 依赖、零构建；文件地图与一键复跑见 `experiments/ios/README.md`）。

## 0. 结论速览（TL;DR）

1. **MVP 选型：一个零构建 PWA（`clients/web/`）+ 一个极薄 SwiftUI WKWebView 壳（`clients/ios/`）**；不写原生 SwiftUI 控制器。一套 JS 同时服务 iOS Safari、iOS 主屏 PWA、Android/PC 浏览器；协议/输入/渲染逻辑全部是可单测的纯函数；WKWebView 壳只补 PWA 在 iOS 上缺的几项原生能力（屏幕常亮、触觉、Keychain token、外链拦截、可选扫码配对）。原生 SwiftUI 控制器（`URLSessionWebSocketTask` + ImageIO）保留为 WKWebView 真机受阻时的**后置备选**（ARCHITECTURE §3.4 已冻结此顺序）。
2. **PWA 路径在 iOS 上成立，但有三条硬边界必须先接受**：
   - **必须 HTTPS + WSS**（公网/跨网）。iOS 上非 `localhost` 的 `http://` 不是安全上下文（无 Service Worker、无 Wake Lock），且 ATS 拦截 `ws://`；`https://` 页面也不能连 `ws://`（混合内容）。局域网 `http://<ip>:port` 只用于桌面调试。
   - **后台/锁屏即断**：iOS 挂起 JS 与 WebSocket，中继 30 s 心跳超时关闭会话（close 4012）；回前台后自动重连并重新 `session.request`。PWA 无后台保活；MVP 接受，体验为「切回来 1–3 s 重连」。
   - **iPhone 没有元素全屏 API**：`Element.requestFullscreen` 在 iPhone Safari 不可用（仅 iPadOS/macOS 支持；iPhone 上只有 `<video>` 可全屏）→ 全屏只能靠「添加到主屏幕」的 standalone PWA 或 WKWebView 壳；页内「全屏」按钮在 iPhone 上退化为引导提示（桌面/Android Chrome 可用）。
3. **输入映射已实现并验证（桌面）**：iOS 软键盘不给可打印键的 `keydown` → 哨兵输入框 + Unicode 码点差分（含 emoji 代理对）；硬件键盘/桌面浏览器走 `keydown`；TV 遥控 = D-pad 五键 + Back/Home/Menu + 键盘方向键映射；触摸 `direct` / 触控板 `trackpad` / `tv` 三模式；双指滑动 → 滚动，长按 560 ms → 右键，双指同点 → 右键。
4. **渲染**：`createImageBitmap(Blob)` → `drawImage(ImageBitmap)`（Safari 15+），失败回退 `Image.decode()` + objectURL（及时 revoke）。桌面实测 960×600 @12 fps：单帧解码 2.7–3.1 ms、24.7–27.4 KB、0 错帧、丢 0；解码慢时 `pending` 只保留最新帧并计 `dropped`。
5. **与冻结协议 v1 的差距**：spike 的线上格式是 **spike-0**（room 码 + 宽松 hello + `action.type` 命名），接入 t4 真实中继前必须加一层 v1 适配器——**8 条适配点见 §5.4**（布尔修饰键 → `MODIFIER_CODES` 数组；浮点滚动 → 整数档位累积；`pointer.down/move/up` 与 `pointer.drag` 按 `capabilities.input.pointer` 分流；**v1 无字母键码 → Ctrl+C 类快捷键暂不能发**；`text` 1024 标量/4096 B 分片；60/s 限速合并；`pointer.move` 仅 PC；坐标归一化按信箱内容矩形）。
6. **未验证**：全部 iOS 真机项（Safari / 主屏 PWA / WKWebView 的 WS 二进制、`createImageBitmap`、手势与缩放拦截、软键盘/IME、安全区、standalone、Wake Lock、全屏缺失、后台断线、WSS/ATS）以及 Swift 编译、Xcode 工程、App Store 审核。本机无 macOS/Xcode。真机验收清单见 §10。

### 证据等级图例

| 标记 | 含义 |
|---|---|
| `[A]` | Web 标准 / WebKit / Apple 官方文档层面的事实（无需设备即可确认） |
| `[实测-桌面]` | 本机桌面 Chrome 159 无头 + Node 24 实测，证据在 `experiments/ios/tests/`、`experiments/ios/scripts/smoke-browser.mjs`、`experiments/ios/screenshots/` |
| `[待真机]` | 依赖 iOS 设备行为，结论为设计预期，必须按 §10 清单实测后回填 |
| `[未验证]` | 本机无 macOS/Xcode，未编译 Swift、未建 Xcode 工程、未运行 WKWebView |

**本机环境自检（2026-12-23，Windows）**：Node.js **v24.21.0** 可用；Chrome **159**（`C:\Program Files\Google\Chrome\Application\chrome.exe`）可无头运行；**无 macOS、无 Xcode、无 xcrun/simctl、无 iOS 真机/模拟器、无 Safari**。因此本 spike 只有桌面浏览器实测数据；iOS 侧全部为平台事实 + 设计结论 + 待真机清单。

---

## 1. 范围与角色

| 项 | 结论 | 依据 |
|---|---|---|
| iOS 角色 | **只做 controller**（控制端）；不实现 iOS host | iOS 不向第三方 App 开放系统级屏幕采集与全局输入注入；团队目标已冻结「iOS 只做控制端」 |
| 支持的 host 类型 | `android_phone`、`android_tv`、`windows_pc` | 团队目标；UI 由 host 的 `capabilities` 驱动（PROTOCOL §5.5） |
| 传输 | 生产 `https://` + `wss://`；本机 `http://127.0.0.1` / `localhost` 仅调试 | SECURITY §4.1、§4.2 |
| 身份字段 | `hello.payload.client.platform = "ios"`；`client.name` 取设备名/型号 | PROTOCOL §5.1 |
| 不在 MVP | Web Push（iOS 16.4+ 仅主屏 PWA）、离线完整控制、蓝牙键盘全部快捷键、音频、剪贴板同步、文件传输、多屏 | ROADMAP |

PWA 同时是 PC/Android 浏览器的控制端（同一份 `clients/web/`）；本 spike 的实验件在桌面浏览器上验证的正是这套 controller 逻辑。

---

## 2. 平台事实：iOS Safari / 主屏 PWA 能力矩阵

| 能力 | iOS 结论 | 证据 | MVP 用法 / 降级 |
|---|---|---|---|
| WebSocket + `binaryType='arraybuffer'` | 支持；`binaryType` 可设 `arraybuffer`/`blob` | `[A]` | 显式设 `arraybuffer`；`features.js` 运行时探测 |
| WSS（TLS ≥ 1.2） | 支持；生产必须 | `[A]` | `wss://`；证书用公共 CA（Let's Encrypt 等） |
| `createImageBitmap(Blob)` | Safari 15+ 支持（含 Blob 输入） | `[A]` | 首选解码路径；抛错时自动回退 `Image.decode()` |
| `OffscreenCanvas` | Safari 16.4+ | `[A]` | 未使用（主线程 canvas 2D 足够，12 fps 预算宽裕） |
| `HTMLImageElement.decode()` | Safari 11.1+ | `[A]` | 回退路径（`Image` + objectURL + `decode()`） |
| Pointer Events（touch） | Safari 13+ | `[A]` | 全部手势基于 pointer events（含多指 `pointerId`） |
| `touch-action: none` | Safari 13+ | `[A]` | canvas 上禁用浏览器平移/缩放（`styles.css:224`） |
| `user-scalable=no` | iOS 10 起被 Safari 忽略 | `[A]` | 不依赖；靠 `touch-action` + 16 px 输入框 + 页面级 `gesturestart`（t7 补，见 §6.3） |
| `visualViewport` | iOS 13+ | `[A]` | `--app-height` 实时跟随可视视口（软键盘弹起时收缩） |
| `env(safe-area-inset-*)` + `viewport-fit=cover` | iOS 11+ | `[A]` | 顶栏/底栏/HUD/抽屉 padding；状态栏 `black-translucent` 下内容不被刘海/Home 条遮挡 |
| `100dvh` | Safari 15.4+ | `[A]` | CSS 回退值；运行时以 `--app-height` 为准 |
| Service Worker | Safari 11.1+ 支持 | `[A]` | 只缓存静态壳（`./`、`index.html`、`styles.css`、`app.js`、`manifest.webmanifest`、图标）；**不缓存** `/api/`、`/ws`、`/healthz`、跨域与非 GET；无 SW 也可用（渐进增强） |
| `localStorage` | 支持；ITP 对**未安装**站点 7 天未访问会清空脚本可写存储 | `[A]`/`[B]` | v1 只存 `rd.controller.token`（SECURITY §9.1）；被清 → 重新配对；壳内可用 Keychain 桥兜底（§8.4） |
| Screen Wake Lock | Safari 16.4+ | `[A]` | 特性探测；`release` 后回前台重新申请；低电量模式可能拒绝 → 静默降级；壳内用原生常亮兜底 |
| `Element.requestFullscreen` | **iPhone Safari 不支持**；iPadOS/macOS 支持 | `[A]` `[待真机]` | 全屏按钮：可用则调用，否则日志提示「添加到主屏幕」；壳内天然全屏 |
| Screen Orientation `lock()` | Safari 不支持 | `[A]` | 不锁方向；CSS 自适应横竖屏 |
| 主屏 PWA（standalone） | 支持（`apple-mobile-web-app-capable` + manifest；iOS 15.4+ 解析 manifest） | `[A]` | `display: standalone`、`apple-mobile-web-app-status-bar-style: black-translucent`、`apple-touch-icon` 180、`navigator.standalone` 检测 |
| Web Push | iOS 16.4+，仅主屏 PWA | `[A]` | 不在 MVP |
| 后台 / 锁屏 | JS 挂起、WebSocket 断开；回前台恢复 | `[A]` | `visibilitychange` → 重置退避 → 重连 → `hello` → `session.request`（§7） |
| 混合内容 | `https://` 页面禁止 `ws://` | `[A]` | 强制 `wss://`；本机调试才用 `http://127.0.0.1` |
| 内存 | `ImageBitmap` 解码后 RGBA ≈ `w×h×4`（960×600 ≈ 2.2 MB） | `[A]` | 绘制后 `bitmap.close()`（t7 必补）；`pending` 只留最新帧；objectURL 及时 revoke（已做） |
| 页面级双指缩放 | `touch-action: none` 只管元素；页面其他区域仍可 pinch | `[A]` | t7 在 `document` 监听 `gesturestart`/`gesturechange` 并 `preventDefault`（Safari 专有事件）；真机验证 |

---

## 3. 渲染管线与实测

### 3.1 帧格式（与 PROTOCOL §7 v1.1 一致）

24 字节大端帧头：`magic "RD"`（`0x52 0x44`）| `version=1` | `flags`（bit0 = KEYFRAME，MVP 恒 1）| `seq` u32 | `capture_ts_ms` u64 | `width` u16 | `height` u16 | `jpeg_bytes` u32（偏移 20..23，**等于总长 − 24**，无保留字段）。总长 `[25, 524288]`，`jpeg_bytes ∈ [4, 524264]`，JPEG 以 `FFD8` 开头 `FFD9` 结尾。

- 金向量（36 字节）：`5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9`。
- 实现：`experiments/ios/src/protocol-lite.js` 的 `parseFrameHeader` / `extractJpeg` / `jpegFromBinary`；单测 `tests/frame-format.test.mjs` 覆盖金向量、宽度/长度边界（24/25/524288/524289）、JPEG 魔数、截断、粘包（一帧 + 半帧）、`jpeg_bytes` 错位拒绝、100 KB 合法帧。`[实测-桌面]`

### 3.2 渲染流程（`src/frame-renderer.js`）

```
WS binary → ArrayBuffer → parseFrameHeader(v1.1) → jpegFromBinary → Blob
  → pending（新帧覆盖旧帧，dropped++）
  → pump(): createImageBitmap(blob) → ctx.drawImage(bitmap, containRect)   [首选，Safari 15+]
            失败 → objectURL → <img>.decode() → drawImage → revokeObjectURL [回退]
```

- 画布按 `ResizeObserver` 重算，backing store = CSS 尺寸 × `min(devicePixelRatio, 2)`（`frame-renderer.js:47–53`），`imageSmoothingQuality='medium'`；帧按 contain（信箱）绘制到内容矩形。
- 统计：`decoded` / `errors` / `dropped` / 瞬时 fps / `frameWidth`×`frameHeight` / `useBitmap`，HUD 一行显示。
- **t7 必补**：`drawImage` 之后调用 `bitmap.close()`（当前依赖 GC）；回退路径 `img.src=''` 再 revoke（已 revoke）。

### 3.3 坐标映射 `[实测-桌面]`

`computeContainRect(canvasW, canvasH, frameW, frameH)` 计算信箱内容矩形；指针 `clientX/Y` 减去内容矩形左上角再除以内容宽高，得到 `[0,1]` 归一化坐标（v1 原点 = 采集画面左上，host 侧 `px = floor(x*width)` clamp）。冒烟断言：390×540 画布（390×844 视口）上按内容矩形放置的点击点，远程主机收到 `{"type":"click","x":0.3,"y":0.4,...}`。

### 3.4 桌面实测数字（Chrome 159 无头，视口 390×844，DPR 2）`[实测-桌面]`

| 场景 | 帧 | 解码耗时 | 帧大小 | 错帧 | 丢帧 | 备注 |
|---|---|---|---|---|---|---|
| 本地演示（mock host） | 960×600 @12 fps | 2.7–3.1 ms | 24.7–27.4 KB | 0 | 0 | `useBitmap=true`；HUD 3–12 fps（无头 rAF 节流） |
| 经中继远程（Node 主机） | 320×200 | 未单独统计 | — | 0 | 0 | 7 帧全部解码；`welcome{hostOnline:true}` → 点击转发成功 |

### 3.5 iOS 预算（`[待真机]`）

- A14+ 上 960×600 JPEG → `ImageBitmap` 预计 4–10 ms（硬件加速解码），12 fps 预算 83 ms/帧，余量充足；16:10 手机屏 390×844 上内容显示约 390×244 CSS px（×2 DPR = 780×488 backing store）。
- 内存：单帧 Blob 25–70 KB + ImageBitmap ≈ 2.2 MB + canvas backing 1.5 MB；单帧峰值 < 5 MB。长会话 1 h 内存增长待真机（`bitmap.close()` 后应平稳）。
- 自适应：预设 `low 640/8/55`、`balanced 960/12/65`（默认）、`high 1280/15/72`；降级链与 `stream.configure` / `stream.state` 由 host/relay 决定，controller 只展示（PROTOCOL §9）。

---

## 4. 输入映射

### 4.1 三种交互模式

| 模式 | 适用 host | 说明 |
|---|---|---|
| 触摸 `direct`（默认） | 手机、TV、PC（PC 也可） | 舞台上的手势直接映射为绝对坐标动作 |
| 触控板 `trackpad` | PC（有 `pointer.move`） | 单指相对移动 + 点击；双指滚动；适合 PC 精确操作 |
| TV 遥控 `tv` | Android TV（及任意 host 的键盘操作） | D-pad 五键 + Back/Home/Menu 大按钮；键盘方向键/Enter/Esc 同步映射 |

### 4.2 手势 → 内部动作 → v1 动作

| 手势（pointer events） | 内部动作（spike-0） | v1 `action.kind` | 备注 |
|---|---|---|---|
| 单指点击（抬起时位移 ≤ `slop=0.02` 帧宽，且非长按） | `click{count:1}` | `pointer.click` | 坐标归一化到信箱内容矩形 |
| 双击（距上次同键点击 ≤ `tapTimeoutMs=300` ms、位移 ≤ `doubleTapSlop=0.04` 帧宽） | `click{count:2}` | `pointer.click{count:2}` | 冒烟：第一次 count 1、第二次 count 2 |
| 单指拖动（位移 > `slop=0.02` 帧宽） | `pointer{action:'down'}` + 多个 `move` + `up` | **PC**：`pointer.down`/`pointer.move`/`pointer.up`；**无 move 能力的 host**：在 up 时合成一次 `pointer.drag{from_x,from_y,to_x,to_y,duration_ms}` | 按 `capabilities.input.pointer` 分流（§5.4） |
| 长按（app 定时 560 ms，mapper 阈值 `longPressMs=550`，未移动） | `click{button:'right', longPress:true}` | `pointer.click{button:'right'}` | 仅 host 支持右键/长按时显示；否则忽略 |
| 双指滑动 | `scroll{dx,dy}`（归一化，如 `dy=0.0287`） | `pointer.scroll{delta_x,delta_y}` 整数档位 | 浮点累积到 ±1 档再发（§5.4） |
| 双指同点（两指按下后未滑动即抬起） | `click{button:'right'}` | `pointer.click{button:'right'}` | 冒烟已覆盖 |
| 滚轮（桌面） | `scroll{dy=0.1024}` 每格 | `pointer.scroll{delta_y:±1}` | 累积 |
| 触控板单指移动 | `pointer{action:'move', relative:true, dx,dy}` | `pointer.move{x,y}` | 仅 `capabilities.input.pointer` 含 `move` |
| TV D-pad 按钮 / 键盘方向键 | `key{key:'DpadUp',...}` | `key{code:'DpadUp'}` | 按下/抬起成对 |
| OK / Enter（TV 模式） | `key{key:'DpadCenter'}` | `key{code:'DpadCenter'}` | |
| Back / Esc / Backspace（TV 模式） | `key{key:'Back'}` | `key{code:'Back'}` | |
| Home `h` / Menu `m`（TV 模式） | `key{key:'Home'|'Menu'}` | `key{code:'Home'|'Menu'}` | |
| 桌面键盘可打印键 | `text{text}` | `text{text}` | 不走 `key`（v1 无字母键码） |
| 桌面键盘命名键（Tab/Enter/Esc/Backspace/Delete/Insert/Home/End/PageUp/PageDown/方向键/F1–F12） | `key{key,code,action:'down'|'up',modifiers{...}}` | `key{code,action,modifiers:[...]}` | 抬起事件沿用按下的 `key/code/modifiers`（冒烟：粘滞 Ctrl+Tab 的 up 也带 `ctrl:true`） |
| 文本栏（软键盘/IME） | 差分 → `text` / 连续 `Backspace` | `text` / `key{code:'Backspace',action:'press'}` | 见 §4.4 |

### 4.3 键盘与修饰键

- 映射（`src/input-map.js` `keyToAction`）：`ev.key` 直接作 `code`（Enter/Escape/Tab/Backspace/Delete/Insert/Home/End/PageUp/PageDown/ArrowUp/ArrowDown/ArrowLeft/ArrowRight/F1–F12 与 v1 枚举同名）；纯修饰键（Control/Alt/Shift/Meta/CapsLock/Fn）不单独发，改由粘滞按钮或事件自带 `ctrlKey/altKey/shiftKey/metaKey` 合并。
- 粘滞修饰键（触屏无硬件修饰键）：工具栏 `Ctrl / Alt / Shift / Meta` 四个一次性按钮；`applyStickyToActions` 合并进下一个 key/text 动作后清零；`syncStickyButtons` 同步高亮。`keydown` 时记录 `captureDown`（key→{key,code,modifiers}），`keyup` 原样复用。
- v1 修饰键：`modifiers` 是 `MODIFIER_CODES` 数组（`ShiftLeft/ShiftRight/ControlLeft/ControlRight/AltLeft/AltRight/MetaLeft/MetaRight`），MVP 统一映射为 `Left` 变体，最多 4 个；与 `key.code` 无关（`modifiers:["ControlLeft"]` 合法，见 PROTOCOL §6.1 校验）。
- 阻止默认：`PREVENT_KEYS` 集合内的键（Tab、方向键、Backspace、空格、F1–F12 等）在捕获阶段 `preventDefault()`，避免页面滚动/焦点移动；CapsLock/AltGraph/Dead/Unidentified 忽略。
- 浏览器/系统保留快捷键（Cmd+W、Cmd+R、Cmd+T 等）无法被网页拦截 `[A]`，文档明示不承诺。

### 4.4 iOS 软键盘与文本栏 `[待真机]`

- **事实**：iOS 软键盘输入不触发可打印键的 `keydown`（只给 `keydown key='Unidentified'`/`input` 事件）`[A]`；中文 IME 组词期间 `input` 事件带 `isComposing=true`。
- **实现**（`diffTextInput`，`tests/input-map.test.mjs` 已单测）：隐藏 `<input>` 的值始终以哨兵 `U+200B` 开头；每次 `input` 事件把「旧值 → 新值」按 **Unicode 码点**（`Array.from`）求公共前缀与公共后缀：
  - 新增部分 → `text{text}`（`😀` 计 1 个标量、不发代理对；`你好a` 一次发 `text("你好a")`）；
  - 删除部分 → 每个被删码点发一个 `Backspace`（冒烟：`你好a` 全删 → 3×Backspace；`😀` 删除 → 1×Backspace）；
  - 组词中（`isComposing`）只记录不发，`compositionend` 后一次性差分。
- 输入框 `font-size: 16px`（`styles.css:542`）避免聚焦缩放；位于底部安全区之上；键盘弹起时 `visualViewport` 高度变化 → `--app-height` 更新、舞台收缩（`app.js:1111`）。
- **t7 必补**：`text` 超过 1024 标量或 UTF-8 超过 4096 B 时按标量分片（每片 ≤ 1024 标量且 ≤ 4096 B，不拆代理对），或拒绝并提示；当前 spike 单次全发（测试文本都很短）。
- 软键盘候选/联想、第三方输入法、听写：以 `input` 事件为准，待真机验证。

### 4.5 各 host 能力差异（controller 必须按 `capabilities` 裁剪 UI）

| host | `input.pointer` | `input.keys` | 右键 | 控制器表现 |
|---|---|---|---|---|
| Android 手机（非 root） | `click`、`scroll`、`drag` | `DpadUp/Down/Left/Right/DpadCenter/Back/Home/Menu/Enter`（API 31+ 才有 Dpad） | 不支持（`click` 无右键语义 → 长按合成） | 隐藏悬停与右键；拖动在 up 时合成 `pointer.drag`；显示 D-pad 行（若 keys 含 Dpad*） |
| Android TV | `click`、`scroll`、`drag` | 含 D-pad/Back/Home/Menu/Enter | 不支持 | 默认建议 TV 模式 |
| Windows PC | `move`、`click`、`down`、`up`、`scroll`、`drag` | 命名键全集 | 支持 | 显示触控板/触摸；悬停 `pointer.move`；拖动实时 down/move/up |

发送 host 不支持的动作 → host 回 `error UNSUPPORTED_ACTION`（PROTOCOL §5.5）；controller 在 UI 层先行隐藏/禁用。

---

## 5. 协议适配：spike-0 → v1

### 5.1 差异总表

| 维度 | spike-0（`experiments/ios/`） | v1（`docs/PROTOCOL.md`，冻结） |
|---|---|---|
| 连接 | `ws://host/ws?room=123456&role=host|controller` | `wss://host/ws`，**无 query 参数**；token 只在 `hello` 里（SECURITY §4.3） |
| 握手 | `{type:'hello', v:'spike-0', device:{name,platform}}` → `welcome{role,room,hostOnline,controllers}` | `hello{proto:1, role:'controller', controller_id, token, client{name,platform:'ios',version}}` → `hello.ok{proto,role,controller_id,server_time,limits{...}}`；5 s 超时 → `error AUTH_REQUIRED` + close 4001 |
| 信封 | `{type, ...}` 扁平 | `{type, id?, session_id?, ts?, payload}` |
| 会话 | 无（进房即看） | `session.request` → relay 转 `session.invite` 给 host → `session.accept`/`reject` → `session.opened`；`session.close` → `closed`；30 s 邀请超时 |
| 输入消息 | `{type:'input', seq, action:{type:...}}` | `{type:'input', id:'i-1', session_id, payload:{action:{kind:...}}}`；文本帧 ≤ 64 KiB |
| 动作命名 | `type`: `click`/`scroll`/`pointer`/`key`/`text` | `kind`: `pointer.move`/`pointer.click`/`pointer.down`/`pointer.up`/`pointer.scroll`/`pointer.drag`/`key`/`text` |
| 坐标 | 归一化 `x,y ∈ [0,1]` | 同（`x,y` 归一化，原点 = 采集画面左上；`px=floor(x*width)` clamp） |
| 修饰键 | 对象 `{ctrl,alt,shift,meta}` | 数组 `["ControlLeft", ...]` ⊆ `MODIFIER_CODES`，≤ 4 |
| 滚动 | 浮点归一化 `dx,dy`（如 0.0287） | 整数 `delta_x/delta_y ∈ [-20,20]`（不能同时为 0；`delta_y>0` = 向下；单位 = 档） |
| 拖动 | `pointer.down` + `move` + `up` | 二选一：`pointer.drag{from_x,from_y,to_x,to_y,duration_ms}` 或 `pointer.down/move/up`（按能力） |
| 键名 | `e.key`（`'ArrowUp'`、`' '`、`'a'`…） | `key.code` 枚举（`ArrowUp`、`Space`、`DpadUp`…，**无字母/数字**）；`action ∈ press|down|up`；可打印字符一律走 `text` |
| 文本 | 1..任意 | 1..1024 Unicode 标量，UTF-8 ≤ 4096 B，允许 `\n\t`，其余 C0/C1 拒绝 |
| 限速 | 无 | 输入 ≤ 60 条/s，burst 120 → `error RATE_LIMITED`；持续 5 s → close 4004 |
| 心跳 | 服务端 ping 10 s；无客户端超时 | 同；30 s 无 pong → close 4012；controller 可选 5–15 s 应用层 ping/pong |
| 关闭码 | 无 | 4001–4014（PROTOCOL §10）；4011 = 同身份新连接顶替旧连接 |
| 帧 | RD v1.1（与 v1 相同） | 同（§7） |

### 5.2 v1 控制器时序（t7 实现）

```
WS connect (wss://relay/ws)
  → hello{proto:1, role:'controller', controller_id:'ctl_<rand>', token:'rdt_…', client:{name,platform:'ios',version}}
  → hello.ok{limits}            # 校验 proto==1；记录 limits 驱动心跳/限速
  → session.request{session_id?, host_id?, mode?}   # 新会话或重连续接
  → [relay → host session.invite → host accept] → session.opened{session_id, host{...}, capabilities{...}, stream{...}}
  → 收二进制帧 / 发 input；stream.state 更新 HUD；mode.state 更新后端徽标
  → 用户结束 / host 关闭 → session.close{reason} → closed
```

UI 状态机（PROTOCOL §11.4）：`DISCONNECTED → CONNECTING → AUTHENTICATING → IDLE → REQUESTING → STREAMING`（+ `RECONNECTING`）。顶栏状态点/文案与诊断日志按此映射。

### 5.3 重连与关闭码处理

- 退避：`reconnectDelay(attempt, rand)` = `min(500·2^attempt, 10000)` ms × `(1 ± 0.2·jitter)` → 0.5、1、2、4、8、10 s（±20%）；`reconnectAttempt` 在 `hello.ok` / `visibilitychange` / `pageshow` 重置。
- close/error → 退避重连 → `hello` → `session.request`（复用 `session_id` 续接；`SESSION_NOT_FOUND` 则回 IDLE 重新请求）。
- `4001 AUTH_REQUIRED` / `4002 AUTH_FAILED` → 停止自动重连，提示重新配对（token 失效）。
- `4011 DEVICE_REPLACED` → 停止自动重连，提示「已在其他设备打开」。
- `4012 HEARTBEAT_TIMEOUT` → 当作断线，退避重连。
- `4004 RATE_LIMITED` → 降速（合并输入）后继续；`4005 UNSUPPORTED_VERSION` → 提示刷新/升级。

### 5.4 spike → v1 适配器（t7 必做的 8 条）

1. **信封**：`sendInput` 改为 `{type:'input', id, session_id, payload:{action}}`；`id` 单调递增 `i-<n>`；文本帧大小自查 ≤ 64 KiB。
2. **kind 映射**：`click→pointer.click`、`scroll→pointer.scroll`、`pointer{action:'down'|'up'|'move'}→pointer.down|up|move`、`key→key`、`text→text`；坐标保持归一化，`x,y` 缺省时按 host 要求补齐（`pointer.scroll` 的 `x,y` 取最近指针位置或 0.5/0.5）。
3. **修饰键**：`{ctrl:true, shift:false,...}` → `["ControlLeft","ShiftLeft"]`（顺序固定：Control、Alt、Shift、Meta；≤ 4 个）。
4. **滚动整数化**：维护 `scrollAccum.x/y`；每次浮点增量累加，`|accum| ≥ 1` 时取 `trunc` 发整数档（`clamp [-20,20]`），余量保留；方向翻转时先清零；`delta_y>0` = 向下；`delta_x/delta_y` 不能同时为 0。
5. **拖动分流**：读 `capabilities.input.pointer`：含 `move`（PC）→ 实时 `pointer.down` + 节流 `pointer.move` + `pointer.up`；不含 `move` 但含 `drag`（手机/TV）→ 手势期间本地画轨迹，`pointerup` 时发一次 `pointer.drag{from_x,from_y,to_x,to_y,duration_ms:clamp(elapsed,50,3000)}`；两者都无 → 拖动退化为点击/忽略。
6. **键码白名单**：只发送 `capabilities.input.keys` 里有的 `code`；不在列表里的键（或 v1 无字母键码 → Ctrl+C 等）不发 `key`，给出轻提示「该快捷键暂不支持」。`e.key === ' '` → `code:'Space'`；`e.key` 与 v1 枚举不同名时用 `e.code` 映射（如 `e.code==='Space'`）。
7. **文本分片**：按码点切 ≤ 1024 标量且 UTF-8 ≤ 4096 B；非 `\n\t` 的 C0/C1 过滤；空串不发；`text` 能力为 `none` 时禁用文本栏。
8. **限速合并**：`pointer.move` 与拖动 `move` 16 ms 合并（保留最后坐标）；`scroll` 8–16 ms 合并；连续输入 ≤ 60/s，burst ≤ 120（令牌桶）；收到 `RATE_LIMITED` 时加倍合并间隔并提示。

**协议缺口（提交协议/架构侧知悉，MVP 不阻塞）**：
- (a) v1 `key.code` 无字母/数字键 → `Ctrl+C/V/Z/A`、`Alt+Tab`、`Win` 组合无法表达；MVP 不支持剪贴板快捷键。建议 v1.x 增补字母键码或 `shortcut` 字段。
- (b) v1 无「悬停」以外的鼠标右键语义 → `pointer.click{button:'right'}` 已覆盖；Android 非 root 不产生右键，长按由 host 侧按 `click` 处理。
- (c) `pointer.scroll` 的单位是「档」而 `GestureMapper` 产出归一化增量 → 由 controller 适配（第 4 条）；建议文档明示「1 档 ≈ 1 个鼠标滚轮刻度」。
- (d) 双击的 `count=2` 只对 `pointer.click` 有效；host 不支持双击时 controller 可退化为两次 `count=1`（`capabilities` 未单独声明，MVP 默认发 `count:2`，host 可合并）。

---

## 6. 全屏、安全区、视口与缩放

### 6.1 视口与安全区

- `viewport`：`width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content`（`interactive-widget` 仅 Chrome 系生效；iOS 用 `visualViewport`）。
- `--app-height` = `visualViewport.height`（`resize` 监听更新，`app.js:1111`）；CSS 回退 `100dvh`（`styles.css:21`）。根布局 `height: var(--app-height)`，`position: fixed` 防橡皮筋滚动，`overscroll-behavior: none`。
- 安全区：顶栏 `padding-top: calc(8px + env(safe-area-inset-top))`，底栏 `padding-bottom: calc(8px + env(safe-area-inset-bottom))`，左右同理（`styles.css:83/316/524/583/792`）；HUD 用 `safe-area-inset-left/right`（`styles.css:272`）。
- `black-translucent` 状态栏：内容延伸到状态栏下，由 `env(safe-area-inset-top)` 让出；主屏 PWA 与 WKWebView 壳（`.ignoresSafeArea()`）都依赖它。
- `manifest.webmanifest`：`display: standalone`、`orientation: any`、`theme_color/background_color: #0b1220`、`start_url: "./"`、图标 512 与 180（`icons/`）；`apple-mobile-web-app-capable=yes`、`apple-mobile-web-app-status-bar-style=black-translucent`、`apple-mobile-web-app-title=远程桌面`、`apple-touch-icon 180`（`index.html`）。

### 6.2 全屏

- 按钮逻辑（`app.js`）：`document.documentElement.requestFullscreen`（或 `webkitRequestFullscreen`）存在且可用 → 调用；否则日志 `requestFullscreen 不可用 → 建议 PWA standalone 模式` 并 toast 引导「分享 → 添加到主屏幕」。
- 桌面 Chrome 的 `requestFullscreen` 路径未纳入冒烟脚本（`[未验证-桌面]`）；**iPhone 预期不可用** `[A]` `[待真机]`；iPadOS Safari 支持元素全屏（待真机）；WKWebView 壳无地址栏，本身即全屏体验。
- 主屏 PWA 无地址栏，`navigator.standalone === true`（Safari 专属属性；其他浏览器用 `matchMedia('(display-mode: standalone)')`）。

### 6.3 防缩放 / 防误触

- 舞台 canvas `touch-action: none`（所有手势自己实现，含双指）；按钮 `touch-action: manipulation`（去 300 ms 点击延迟 + 禁双击缩放）；`-webkit-tap-highlight-color: transparent`；`user-select: none`（控制区）；`contextmenu` 在 canvas 与按钮上 `preventDefault`（长按不弹系统菜单）。
- **缺口**：页面级双指缩放未拦截（canvas 之外的顶栏/控制区/抽屉仍可触发 Safari pinch 缩放）。t7 必补：`document.addEventListener('gesturestart'/'gesturechange', e => e.preventDefault())`（Safari 专有），并在真机验证；同时 `body { touch-action: manipulation }` 不阻止 pinch，仅 `gesturestart` 有效 `[待真机]`。
- `-webkit-touch-callout: none`（长按链接/图片预览）t7 加到 canvas 与按钮。

### 6.4 横竖屏

- 不锁方向（iOS Safari 不支持 `screen.orientation.lock`）；竖屏为默认布局：顶栏 → 舞台（16:9 信箱）→ HUD → 模式切换 → 控制区；横屏时舞台变大、控制区仍可用（CSS 媒体查询已按 `max-height` 压缩）；真机横屏安全区（左右刘海）待测。

---

## 7. 后台、锁屏与生命周期

| 事件 | 行为 | 证据 |
|---|---|---|
| 切后台 / 锁屏 | iOS 挂起 JS 与 WebSocket；中继 30 s 心跳超时 → 关会话（close 4012）；host 停止推流 | `[A]` + PROTOCOL §8 |
| 回前台 | `visibilitychange`（visible）→ `reconnectAttempt=0`、清退避定时器、立即重连 → `hello` → `session.request`；Wake Lock 重新申请；`renderer.resize()` | `[A]` `[待真机]` |
| `pagehide` | 释放 Wake Lock；停止重连定时器（连接若仍在，由心跳超时收尾；t7 可选在 `pagehide` 发 `session.close` 以立即释放 host） | `[A]` |
| `pageshow`（bfcache） | 重置退避并重连 | `[A]` |
| 屏幕常亮 | Wake Lock（Safari 16.4+，需页面可见）；`release` 事件清空句柄；切后台自动释放，回前台重申请；低电量模式/不支持 → 静默降级，壳内原生常亮兜底 | `[A]` `[待真机]` |
| 后台保活 | PWA 不可能；WKWebView 可用 `beginBackgroundTask` 延长 ~30 s 仅够收尾，MVP 不做 | `[A]` |
| 来电/控制中心/通知下拉 | 可能触发 `visibilitychange` 或仅失焦；失焦不重连（只有 `hidden` 才重连） | `[待真机]` |
| 内存警告 | Safari 可能回收后台标签页 → 回前台整页重载；WKWebView 壳监听 `didReceiveMemoryWarning` 重载 | `[待真机]` |

**体验取舍**：切回后 1–3 s 重连 + 重新 `session.request`；host 侧若在会话关闭后停止采集，重开需要 host 重新授权（Android 手机每次会话授权）→ 真机验证时记录 host 侧行为（t9/t10 负责）。

---

## 8. WKWebView 壳设计（`clients/ios/`，t7 实现；本机未编译 `[未验证]`）

### 8.1 结构

- SwiftUI App（iOS 16+）→ `WebShellView: UIViewRepresentable` → `WKWebView`，加载 `RelayPublicURL`（Info.plist 键或构建配置注入，形如 `https://relay.example.invalid/`；**生产必须 https**）。
- 状态：`loading` / `loaded` / `offline`（`didFailProvisionalNavigation` 时显示 SwiftUI 覆盖层「无法连接中继 · 重试」，重试调用 `webView.reload()`）。
- 壳不承载协议逻辑：所有协议/输入/渲染在 PWA 内；壳只提供原生能力与导航策略。

### 8.2 WKWebView 配置

| 项 | 值 | 理由 |
|---|---|---|
| `defaultWebpagePreferences.allowsContentJavaScript` | `true` | PWA 需要 JS |
| `isInspectable` | DEBUG 下 `true`（iOS 16.4+） | Safari Web Inspector 调试 |
| `allowsBackForwardNavigationGestures` | `false` | 单页应用，禁边缘滑返 |
| `scrollView.isScrollEnabled` / `bounces` | `false` / `false` | 防橡皮筋，页面自管滚动 |
| `scrollView.contentInsetAdjustmentBehavior` | `.never` | 安全区交给 CSS `env()` |
| `webView.isOpaque` / 背景色 | `false` / `#0b1220` | 启动不白闪 |
| `mediaTypesRequiringUserActionForPlayback` | `[]`（无媒体） | 无音视频 |
| `WKUIDelegate` | 不实现 alert/confirm（页面不使用） | 减少桥接面 |
| 长按菜单 | CSS `-webkit-touch-callout: none` + 原生禁 `linkPreview` | 防误触 |

### 8.3 导航策略

- `decidePolicyFor navigationAction`：仅允许 `https://<relay host>` 同源导航留在 WebView；其余（外链、`mailto:`、其他 host）用 `SFSafariViewController` 打开；`target="_blank"` 同样走外链策略；`decidePolicyFor navigationResponse` 拒绝非 https。
- 禁止 `file://`、`http://`（生产）；Debug 配置可用 `NSAllowsLocalNetworking` 访问局域网 `http://<ip>`。

### 8.4 JS 桥（最小，PWA 侧特性探测后启用）

`window.webkit.messageHandlers.rd.postMessage({op, ...})`：

| op | 原生动作 | PWA 用途 |
|---|---|---|
| `wake` `{value:true|false}` | `UIApplication.shared.isIdleTimerDisabled = value` | 屏幕常亮（WKWebView 无 Wake Lock 时兜底） |
| `haptic` `{style:'light'|'medium'|'heavy'}` | `UIImpactFeedbackGenerator` | D-pad/按钮触觉反馈 |
| `token.get` / `token.set` `{value}` | Keychain 读写 | 替代 `localStorage` 存 `rd.controller.token`（防 ITP 清理）；PWA 优先 Keychain，回退 `localStorage` |
| `device.info` | 返回 `{name, model, systemVersion}` | `hello.client.name` |
| `pair.scan`（可选，后置） | `AVCaptureSession` 扫码 → 回调 `{relayUrl, token}` | 配对二维码 |

PWA 侧：`features.js` 探测 `window.webkit?.messageHandlers?.rd` 存在即启用桥（`window.__rdShell='ios'`）；无桥时全部走 Web API（Safari/桌面行为）。

### 8.5 ATS 与 HTTPS

- **Info.plist 不设 `NSAllowsArbitraryLoads`**；生产只允许 `https://` / `wss://`（TLS ≥ 1.2，公共 CA 证书）。WKWebView 与 `URLSession` 同样受 ATS 约束 `[A]`。
- **不为自签证书开 `NSExceptionDomains`**（生产）；开发期在 Debug 配置加 `NSAllowsLocalNetworking = true` 走局域网 `http://`/`ws://` 调试（仅调试构建）。
- 中继侧（t4）在反向代理（Caddy/Nginx）终止 TLS，带 HSTS、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、CSP（SECURITY §9.1）、`Permissions-Policy`（SECURITY §4.2）。
- 自签证书/内网 IP 证书在 iOS 上需要手动信任描述文件，不进入 MVP 验收。

### 8.6 平台识别

- 壳内 `navigator.userAgent`：含 `AppleWebKit`、`Mobile`，**不含 `Safari/`** `[A]`；再加桥注入 `window.__rdShell='ios'` 双保险。
- `hello.client.platform` 恒为 `"ios"`（Safari、主屏 PWA、WKWebView 三种形态一致）；`client.name` 取桥返回的设备名/型号，无桥时 `navigator.userAgent` 解析（`iPhone`/`iPad`）。

### 8.7 App Store 与分发

| 事项 | 结论 | 缓解 |
|---|---|---|
| Guideline 4.2 Minimum Functionality | 纯网页套壳可能被拒 | 壳带原生价值：常亮、触觉、Keychain、扫码配对、外链策略、离线重试页；MVP 先走 TestFlight / Ad Hoc（无需审核） |
| 5.1.1 隐私 | 无分析/追踪/账号 → App Privacy「不收集数据」；若启用相机扫码写 `NSCameraUsageDescription` | 明确不接第三方统计 SDK |
| 加密出口合规 | 仅标准 HTTPS → `ITSAppUsesNonExemptEncryption = false` | — |
| ATS | 全 HTTPS 无需例外申报 | — |
| 被拒备选 | TestFlight 分发，或推进原生 SwiftUI 控制器（§9） | 后置 |

**本机状态**：无 macOS/Xcode → 未建 Xcode 工程、未编译 Swift、未运行 WKWebView；t7 交付 `clients/ios/` 源码与工程文件（`.xcodeproj`/`Package.swift` 或 `project.yml`）并在 README 与 TEST_REPORT 标注「未构建」。

---

## 9. PWA + 薄壳 vs 原生 SwiftUI 控制器

| 维度 | PWA + 薄 WKWebView 壳（选定） | 原生 SwiftUI（`URLSessionWebSocketTask` + ImageIO） |
|---|---|---|
| 首版成本 | 一套 JS 同时覆盖 iOS/Android/PC 浏览器；壳 ~300 行 Swift | 需重写协议、状态机、输入、渲染、布局；仅 iOS |
| 代码复用 | 输入映射/渲染/协议校验全部纯函数，可 `node --test` | Swift 单测需 Xcode；与 Web 端不共享 |
| 渲染/解码 | `createImageBitmap` 硬件解码；WKWebView 内存/性能与 Safari 同引擎 | `CGImageSourceCreateThumbnailAtIndex` 可控；需自管队列 |
| 输入 | 触摸/键盘/文本栏已在 PWA 实现；软键盘行为同 Safari `[待真机]` | 原生 `UITextField`/按键事件最可控；需自建手势识别 |
| 全屏/常亮/触觉 | 全屏靠 standalone/壳；常亮 Wake Lock（16.4+）或壳原生；触觉经桥 | 原生全部直接可用 |
| 后台 | 同 Safari：挂起即断 | 可 `beginBackgroundTask` 延长 ~30 s，仍不能长连 |
| 分发 | PWA 免审核（主屏即用）；壳可选、TestFlight 先行 | 必须 App Store/TestFlight；审核同上 |
| 迭代速度 | 改 JS 即生效（中继托管） | 每次发版审核 |
| 主要风险 | WKWebView 行为差异（WS 二进制、手势、软键盘）、4.2 审核 | 工期翻倍；本机无 Xcode 无法验证；与 Web 端分叉 |

**决策（与 ARCHITECTURE §3.4 一致）**：MVP = 零构建 PWA（`clients/web/`，中继托管）+ 极薄 SwiftUI WKWebView 壳（`clients/ios/`，仅补原生能力与导航策略）。**触发原生备选的条件**：真机验证发现 WKWebView 无法稳定满足 ① WS 二进制帧解码 ② 多点触摸手势 ③ 软键盘文本输入 之一且无法绕过；届时协议层按 PROTOCOL 文档用 Swift 重写（纯函数边界已隔离，不依赖 JS）。

---

## 10. 已验证 / 未验证 与真机验收清单

### 10.1 已验证（桌面 Chrome 159 无头 + Node v24.21.0，2026-12-23）`[实测-桌面]`

- 单元测试 **38/38 通过**：`tests/frame-format.test.mjs`（v1.1 金向量、边界、粘包、错位拒绝）、`tests/input-map.test.mjs`（三模式手势、坐标归一化、长按/双击/双指/滚轮、键映射、粘滞修饰键、文本码点差分含 emoji、重连退避、渲染/协议纯函数）、`tests/mock-relay.test.mjs`（静态文件 + CSP 响应头、握手、房间配对、host 离线、输入转发、二进制直通、超限拒绝、重连）。
- 无头浏览器冒烟 **38/38 通过**（`scripts/smoke-browser.mjs`，退出码 0）：
  - 本地演示：`decoded ≥ 4`、960×600、`errors=0`、`useBitmap=true`、HUD 正常；截图 `screenshots/smoke-local.png`、`smoke-local-sheet.png`（诊断抽屉 19 行能力 + 16 行统计）。
  - 手势：单击 `click{count:1}`、双击第二次 `count:2`、拖动 `pointer.down + ≥3×move + pointer.up`、右击 `button:'right'`、双指滑动 `scroll{dy>0}`、滚轮 `scroll{dy>0}`。
  - 键盘/文本：`a → text("a")`；`Tab → key Tab down/up`；粘滞 Ctrl+Tab 的 down/up 均带 `modifiers.ctrl=true` 且 `key:'Ctrl+Tab'`；文本栏 `你好a → text("你好a") + 3×Backspace`；`😀 → text("😀") + 1×Backspace`。
  - TV 模式：`ArrowUp → DpadUp down/up`、`OK → DpadCenter down/up`、鼠标行隐藏（截图 `screenshots/smoke-tv.png`）。
  - 远程（真实 Node WS 主机经 mock-relay）：`welcome{hostOnline:true}` → 7 帧 320×200 `errors=0` → 点击归一化 `x:0.3, y:0.4` 转发成功（截图 `screenshots/smoke-remote.png`）。
  - SW 注册成功（scope `/`）；全程无 console error、无未捕获异常、无 CSP 违规。
- `--app-height` 随 `visualViewport` 变化；全屏按钮与 Wake Lock 在无头环境未验证（特性探测路径；桌面 Chrome 的 `requestFullscreen` 属浏览器标准能力 `[A]`，但本 spike 未断言）。

### 10.2 未验证（`[待真机]` / `[未验证]`）

1. iOS Safari：WS 二进制（`arraybuffer`）收帧、`createImageBitmap(Blob)` 解码、`pending` 丢帧策略在真机上的帧率与内存。
2. 主屏 PWA（standalone）：安装流程、`black-translucent` 状态栏与安全区、`navigator.standalone` 检测、SW 在 standalone 下的更新、ITP 清理 `localStorage`。
3. 触摸：Pointer Events 多指（`pointerId`）、`touch-action:none` 是否完全阻止舞台 pinch、页面级 pinch（已知缺口，t7 补 `gesturestart`）、长按系统菜单、双击缩放。
4. 软键盘：哨兵输入框的 `input` 事件、中文 IME 组词（`isComposing`）、emoji、听写、键盘弹起时 `visualViewport` 收缩与舞台布局、16 px 防缩放。
5. 硬件键盘（蓝牙/iPad）：`keydown` 到网页、粘滞修饰键、系统保留快捷键（Cmd+W 等）不可拦截。
6. 全屏按钮在 iPhone（预期不可用 → 提示）与 iPadOS（预期可用）的实际行为；Wake Lock 在 Safari 16.4+ 的申请/释放/低电量模式行为。
7. 后台/锁屏 → 回前台的断线与重连时序；中继 4012 关闭；host 侧重新授权/停止采集行为。
8. HTTPS/WSS：公共 CA 证书、TLS ≥ 1.2、ATS 放行；自签证书被拒（预期）；混合内容拦截（预期）。
9. WKWebView 壳：Swift 编译、Xcode 工程、加载、桥（常亮/触觉/Keychain/设备信息）、导航策略、离线重试页、内存警告重载、Web Inspector。
10. App Store 审核（4.2）、TestFlight 分发、相机扫码（若做）。
11. 性能：iPhone 上 HUD 帧率、单帧解码耗时、10 min/1 h 内存增长；低端机（A12 及以下）的 960×600@12 是否达标。
12. `text` 分片、60/s 限速、滚动整数档位、拖动 `pointer.drag` 合成等 v1 适配逻辑（t7 实现后单测 + 真机/桌面联调）。

### 10.3 真机验收清单（按优先级；每条给通过判据）

| # | 场景 | 通过判据 |
|---|---|---|
| 1 | Safari 打开 `https://<relay>/` → 配对 → 会话 | `hello.ok` 后 3 s 内 `session.opened`；HUD 显示 fps ≥ 10、丢帧率 < 5%；连续 5 min 无内存告警、无错帧 |
| 2 | 添加到主屏幕 → standalone 启动 | 无地址栏；顶栏不被状态栏/刘海遮挡；底栏在 Home 条之上；横竖屏布局不破 |
| 3 | 触摸手势（对 mock host 或 PC host） | 单击/双击/长按/拖动/双指滚动/双指点击 6 项在 host 端各产生 1 次预期动作，坐标误差 < 0.01 |
| 4 | 硬件键盘 | Tab/方向键/Enter/Esc/Backspace 各产生 key 动作；粘滞 Ctrl+Tab 的 up 带 ctrl |
| 5 | 软键盘文本栏 | 中文 IME 组词只发最终文本；emoji 计 1 个标量；删除发 Backspace；键盘弹起时舞台不被遮挡、HUD 可见 |
| 6 | 全屏与常亮 | iPhone：全屏按钮给出主屏引导（不报错）；Safari 16.4+：Wake Lock 生效 30 s 不锁屏；不支持时静默降级 |
| 7 | 后台/锁屏 30 s 回前台 | ≤ 5 s 内重连并重新开流；中继日志出现旧连接 4012；无重复会话泄漏 |
| 8 | HTTPS/WSS/ATS | 公共 CA 正常；自签被拒；`http://` 非 localhost 不可用（无 SW/无 Wake Lock） |
| 9 | WKWebView 壳（需 macOS/Xcode） | 编译通过；加载 https 中继；桥 4 项生效；外链走 SFSafariViewController；断网显示重试页 |
| 10 | 性能与稳定性 | 10 min 会话帧率 ≥ 10 fps、解码 ≤ 10 ms、内存增长 < 20 MB；切后台 5 次后仍可重连 |

---

## 11. t7 交接清单（`clients/web/` 与 `clients/ios/`）

**PWA（`clients/web/`）**
- 零构建 vanilla JS/CSS（无 npm 依赖、无打包步骤）；目录：`index.html`、`app.js`、`styles.css`、`manifest.webmanifest`、`sw.js`、`src/protocol.js`（v1 信封/校验/帧头）、`src/input.js`、`src/state.js`（状态机纯函数）、`src/renderer.js`、`src/ui.js`、`icons/`、`tests/`。以 `experiments/ios/` 为蓝本移植，删掉 mock-host / spike-0 分支。
- 协议：实现 §5.2 时序、§5.3 关闭码处理、§5.4 的 8 条适配；`hello` 的 `token` 只存 `localStorage['rd.controller.token']`（有壳桥时优先 Keychain）；`controller_id` 首次生成后持久化。
- UI 由 `capabilities` 驱动：`input.pointer` 决定触控板/悬停/右键/拖动方式；`input.keys` 决定 D-pad 与命名键；`input.text==='none'` 禁用文本栏；`backend.remote_switch_allowed` 决定 `mode.set` 控件；`backend.active`/`fallback_reason` 显示徽标与文案；`capture.secure_content_black` 提示黑屏边界；`stream.state` 更新 HUD。
- 安全：CSP 用响应头（SECURITY §9.1，含 `frame-ancestors 'none'`；**不要**放 `<meta>`，浏览器会忽略并报错）；仅 `textContent`，无 `innerHTML`；SW 缓存清单显式排除 `/api/`、`/ws`、`/healthz`；帧不落盘。
- 测试（`node --test clients/web/tests`）：信封校验、`input` 枚举校验（kind/code/button/modifiers/坐标范围/滚动整数/文本标量）、坐标归一化（含信箱）、退避、状态机纯函数、帧头 v1.1。桌面浏览器手工验收：配对 → 观看 → 点击 → 文本 → D-pad → `mode.set` 切换（fake host 即可）。
- 从本 spike 继承的必改项：`bitmap.close()`；页面级 `gesturestart` 拦截；`-webkit-touch-callout:none`；60/s 合并；滚动整数档位累积；`text` 分片；`key.code` 白名单；`pagehide` 可选 `session.close`。

**壳（`clients/ios/`）**
- SwiftUI App + `WebShellView`（§8）；`Info.plist`（`RelayPublicURL`、`NSCameraUsageDescription` 仅扫码时、`ITSAppUsesNonExemptEncryption=false`、无 ATS 任意放行）；工程文件（`.xcodeproj` 或 XcodeGen `project.yml`）+ README（构建步骤、ATS/HTTPS 说明、**未构建声明**）。
- 桥 4 项（wake/haptic/token/device.info）+ 可选 `pair.scan`；PWA 侧 `features.js` 探测后启用。
- 验收门槛（ARCHITECTURE §9.1）：工程与代码完整、Xcode 项目可打开（本机无 macOS → 标注未编译）；ATS/HTTPS 写入 README 与本 spike 文档。

---

## 12. 复跑命令与证据

```powershell
cd experiments/ios
node --test tests/frame-format.test.mjs tests/input-map.test.mjs tests/mock-relay.test.mjs   # 38/38
node scripts/smoke-browser.mjs                                                             # 38/38，截图 → screenshots/
node mock-relay.mjs --port 8787                                                            # 手工：http://127.0.0.1:8787/
```

证据文件：`experiments/ios/tests/*.test.mjs`、`experiments/ios/scripts/smoke-browser.mjs`、`experiments/ios/screenshots/{smoke-local,smoke-local-sheet,smoke-tv,smoke-remote}.png`、`experiments/ios/README.md`。本机环境：Node v24.21.0、Chrome 159（Windows），2026-12-23。

---

## 13. 风险与未决

| 风险 | 影响 | 缓解 / 下一步 |
|---|---|---|
| WKWebView 与 Safari 行为差异（WS 二进制、手势、软键盘） | 壳内不可用 | 真机清单第 9 项；触发条件满足时切原生 SwiftUI（§9） |
| 后台/锁屏断线 | 每次切回需重连 + host 重新授权 | 回前台自动重连 + 重新 `session.request`；后续可加 Web Push（16.4+ 主屏 PWA）通知 |
| v1 无字母键码 | Ctrl+C/V/Z 等快捷键不可用 | 提交协议侧评估 v1.x 增补；MVP 提示「暂不支持」 |
| 页面级 pinch 缩放 | 误触缩放页面 | t7 补 `gesturestart` 拦截 + 真机验证 |
| ITP 清 `localStorage` | token 丢失需重新配对 | 壳内 Keychain 桥；PWA 提示重新配对 |
| App Store 4.2 | 壳被拒 | TestFlight/Ad Hoc 先行；补原生价值点 |
| 自签证书/局域网 http | iOS 上不可用（非安全上下文 + ATS） | 生产强制 https/wss 公共 CA；Debug 才用 `NSAllowsLocalNetworking` |
| 真机性能未知 | 低端机可能 < 10 fps | 真机清单第 10 项；必要时默认 `low` 预设或降 `max_fps` |

**未决问题（需协议/架构侧知悉）**：① 是否在 v1.x 增补字母键码或 `shortcut` 字段；② `pagehide` 时 controller 是否应主动 `session.close`（建议：是，立即释放 host）；③ WKWebView 壳是否在 MVP 内交付 TestFlight 包（需 macOS 构建环境，本机不具备）。

---

## 14. t7 实现记录（2026-12-23）

本节记录 §11 交接清单的落地结果、与清单的偏差、以及重新跑过的证据。**PWA 在桌面 Chrome 上完成端到端验证；iOS 壳与 iOS 真机行为仍未验证。**

### 14.1 交付物

| 路径 | 内容 |
|---|---|
| `clients/web/index.html` + `app.js` + `styles.css` | 单页控制端：配对 / 主机列表 / 会话（画布 + HUD + 底部 sheet：模式、画质、键盘/文本、D-pad、修饰键、触控板按钮、统计、诊断） |
| `clients/web/src/protocol.js` | v1 信封/消息/输入动作/关闭码校验 + 帧头 v1.1 解析（`parseFrameHeader` / `extractJpeg`） |
| `clients/web/src/input.js` | 指针/触摸/键盘/方向键/文本 → v1 `input` 动作；`TAP_SLOP_PX=10`、`DOUBLE_TAP_MS=260`、`LONG_PRESS_MS=550`、`MOVE_THROTTLE_MS=33`、滚动 28 px 一档、文本按 1024 码点 / 4096 字节分片、限速 55/s |
| `clients/web/src/frame.js`、`stats.js`、`reconnect.js`、`state.js`、`features.js`、`api.js`、`ws.js` | 帧解码与 contain 绘制；fps/带宽/丢帧统计；退避重连；纯 reducer；运行时能力探测；REST 客户端；文本 WS 封装（hello/ping/pong） |
| `clients/web/sw.js`、`manifest.webmanifest`、`icons/` | 应用壳缓存（cache-first，跳过 `/api/`、`/ws`、`/healthz` 与非 GET）；standalone manifest；180/192/512 图标（`scripts/make-icons.mjs`） |
| `clients/web/tests/*.test.mjs`（4 个文件，49 用例） | 协议/输入/帧头、坐标与手势纯函数、状态机、静态守卫（无 HTML sink、CSP、manifest、SW 清单、localStorage 键、URL 白名单） |
| `clients/web/scripts/smoke-browser.mjs` | 真实中继 + 模拟 host（12 fps 真实 JPEG 帧）+ 无头 Chrome CDP，22 项断言 + 截图 → `clients/web/screenshots/` |
| `clients/ios/` | SwiftUI 壳：`RDControllerApp` / `RootView` / `WebShellView`（导航策略、外链 `SFSafariViewController`、离线覆盖层）/ `ShellConfig` / `URLPolicy`（含 7 个单测）/ `ShellBridge`（wake、haptic、token.get/set、device.info、pair.scan 未实现）/ `KeychainStore`；`Info.plist`（Release，无 ATS 放行）与 `Info-Debug.plist`（仅 `NSAllowsLocalNetworking`）；`project.yml`（XcodeGen）；`scripts/check-static.mjs`（15 项静态检查）；`README.md`（含未验证声明） |
| `clients/web/README.md`、`clients/ios/README.md` | 运行/测试命令、目录、协议要点、ATS/HTTPS、桥协议、已知差异 |

### 14.2 与 §11 交接清单的偏差（已对齐或需知悉）

1. **模块划分更细**：清单里的 `src/renderer.js`、`src/ui.js` 拆成 `frame.js`（渲染）、`stats.js`、`reconnect.js`、`features.js`、`api.js`、`ws.js`、`state.js`；UI 在 `index.html` + `app.js` + `styles.css`。零构建、零依赖不变。
2. **`<meta>` CSP 仍然保留**（`index.html`），作为中继响应头之外的第二道防线；不含 `frame-ancestors`（meta 中无效），中继下发的响应头才带 `frame-ancestors 'none'`。§11 写「不要放 `<meta>`」的理由是 `frame-ancestors` 会被忽略并报错；实际 meta 里没有该指令，Chrome 159 无 console 报错（冒烟第 21 项）。
3. **SW 缓存清单比 SECURITY §9.1 的 4 文件多**：无打包步骤时 `app.js` 以 ES modules 加载 `src/*.js`，因此 `sw.js` 的 `SHELL` 额外列出 `src/{protocol,input,frame,state,stats,reconnect,features,api,ws}.js` 与 3 个图标、`./`。仍全部是同源静态资源，不含 API 响应/帧；`tests/static.test.mjs` 断言 `SHELL` 与 `app.js` 的 import 图一致。**请架构侧更新 SECURITY §9.1 文字或要求引入打包**（见 `clients/web/README.md`）。
4. **`wake` 消息字段用 `value`**（按 §8.4）；`app.js` 配对成功/清除身份时额外发 `token.set` 把 token 镜像进 Keychain，壳在 `atDocumentStart` 回填 `localStorage`（PWA 协议流程不变）。壳另收到 `ready`（无动作）。
5. **`pair.scan` 未实现**：`ShellBridge` 返回 `{ok:false,error:"not_implemented"}`，Info.plist 未加相机权限；PWA 侧未调用。
6. **防缩放未用 `gesturestart` JS 拦截**：用 viewport `user-scalable=no` + CSS `touch-action: none` / `-webkit-touch-callout: none` / `overscroll-behavior: none`。iOS 上的页面级 pinch 仍列风险（§13）。
7. **壳未编译**：本机无 macOS/Xcode；iOS 侧所有断言都是静态检查（`clients/ios/scripts/check-static.mjs`），不是编译结果。

### 14.3 重新跑过的证据（2026-12-23，Node v24.21.0，Chrome 159 无头，Windows）

```
cd clients/web; npm test                          → tests 49, pass 49, fail 0
node clients/web/scripts/smoke-browser.mjs        → 22/22 checks passed（真实中继 + 模拟 host + 无头 Chrome，390×844@2x 触摸模拟）
node clients/ios/scripts/check-static.mjs         → 15/15 static checks passed
```

冒烟实测到的关键数字（一次运行）：会话 `ses_<16hex>`；canvas 780×1042（DPR2），帧中心像素 `rgba(57,162,255,255)`、信箱角 `rgb(0,0,0)`；HUD `7.6 fps · 5.5 KB`；统计表 `帧率 10.5 fps / 已接收帧 7 / 丢帧 0 / 乱序 0 / 非法帧 0 / 流量 38.8 KB · 592 kbps / 最近帧大小 5.5 KB`；host 收到的动作：`pointer.click(0.5,0.5)`、`key DpadUp press`、`text "hi 你好"`、`mode.set{root}`；`mode.state` → 「当前生效：root（请求：root）· root 可用：是」。截图：`clients/web/screenshots/smoke-hosts.png`、`smoke-session.png`。

冒烟期间修掉的问题（记录备查）：① `src/features.js` 的 `probe.style.cssText = …` 被 CSP `style-src 'self'` 拦截 → 改为逐属性赋值；② 模拟 host 的 `RawWS` 消息 `data` 是 `Buffer`、没有 `.type` → 用 `jsonType()` 解析后过滤；③ 冒烟脚本自身 `getImageData` 引起的 Chrome `willReadFrequently` 性能提示被计入 page error → 在日志收集里过滤；④ `mode.set` 由后台 responder 消费，避免与 `waitModeSet` 抢消息 → 改为轮询 `sim.modeRequests`。

### 14.4 仍未验证（iOS 侧）

- 壳的编译、链接、签名、在模拟器/真机启动（本机无 Xcode）。
- WKWebView 内：WebSocket 文本/二进制帧、`createImageBitmap`、Canvas 绘制、`visualViewport`、安全区 `env()`、软键盘、全屏、待机常亮（`isIdleTimerDisabled`）、触觉、Keychain 读写、`SFSafariViewController` 外链策略、离线覆盖层。
- Safari / 主屏 PWA 的同等项。完整清单与通过判据见 §10.2、§10.3。
