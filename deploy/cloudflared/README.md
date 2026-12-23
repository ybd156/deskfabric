# deploy/cloudflared — 公网接入（Cloudflare Tunnel）

把本机 relay（`127.0.0.1:27183`）以 `https://<tunnel-host>` 暴露到公网（PWA + `/api/v1` + `/healthz` + `/ws` 同源）。
**这是反向隧道，不是 P2P**；决策见 [docs/ADR-002-public-access-cloudflare-tunnel.md](../../docs/ADR-002-public-access-cloudflare-tunnel.md)，完整步骤/排障见 [docs/DEPLOY.md](../../docs/DEPLOY.md) §2–§9。

## 文件

| 文件 | 说明 |
|---|---|
| `config.yml` | named tunnel 的 ingress（`relay.example.com → http://127.0.0.1:27183`，兜底 `http_status:404`）。`tunnel` / `credentials-file` 为占位符，真实值只放在部署机 `~/.cloudflared/`。校验：`cloudflared --config deploy/cloudflared/config.yml tunnel ingress validate` |
| `relay.env.example` | relay + tunnel 环境变量占位（复制为 `.env`，已 gitignore） |
| `start-tunnel.ps1` / `stop-tunnel.ps1` | Windows 启停：`-Mode quick`（免账号，URL 随机，演示/冒烟）或 `-Mode named -TunnelName rd-relay`；`-RelayPort` 默认 27183；PID/日志/quick URL 写到 `run/` |
| `start-tunnel.sh` / `stop-tunnel.sh` | Linux/macOS 同功能：`start-tunnel.sh [quick|named] [tunnel_name] [port]` |
| `smoke/smoke.ps1` | 冒烟：本地 stub 源站（`origin_stub.mjs`，零依赖 Node，`/healthz` + WS echo）→ quick tunnel → `https://…/healthz` 与 `wss://…/ws` 文本 + 512 KiB 二进制回显。`-Port` 默认 27183；exit 0 全过 / 3 `TUNNEL_UNAVAILABLE` / 1 失败；结果写 `run/smoke-results.txt` |
| `smoke/ws_echo_client.mjs` | 独立的 Node（≥22，内置 WebSocket）WS echo 客户端：`node ws_echo_client.mjs <https-or-http-url> [text]` |
| `run/` | **运行时产物**（PID、日志、`quick-url.txt`、冒烟结果）——已 gitignore，不提交 |

## 最少三步

```powershell
# 1) 启动隧道（quick 演示 / named 正式），拿到 PUBLIC_URL
deploy\cloudflared\start-tunnel.ps1 -Mode quick        # 或 -Mode named -TunnelName rd-relay
# 2) 启动 relay：RELAY_BIND=127.0.0.1 RELAY_PORT=27183 RELAY_TRUST_PROXY=1 RELAY_PUBLIC_URL=<PUBLIC_URL>
# 3) 冒烟（不依赖真 relay；真 relay 的隧道冒烟见 docs/DEPLOY.md §7.3，t13）
pwsh -NoProfile -File deploy\cloudflared\smoke\smoke.ps1 -Port 27183
deploy\cloudflared\stop-tunnel.ps1
```

## 硬规则

- relay 只绑 `127.0.0.1`；`RELAY_TRUST_PROXY=1` 只在这种部署下使用（读 `X-Forwarded-For` 首跳做限流/审计 IP）。
- 不把 `~/.cloudflared/*.json`、`cert.pem`、`.env`、`RELAY_ENROLL_SECRET` 提交或打包。
- 默认不在 `/ws` 上启用 Cloudflare Access（会挡只带设备 token 的 Agent）；若要启用见 DEPLOY §6.4。
- 本机验证记录（2026-12-23）：ingress validate OK；本地 stub WS echo PASS（text 9 ms / 512 KiB 55.5 ms）；quick tunnel 申请返回 429（trycloudflare 限流）→ 实网隧道未打通，named 需账号未执行；详见 DEPLOY §9。
