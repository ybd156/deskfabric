# GitHub 仓库、推送与凭据规则（GITHUB）

> 适用：本仓库（Remote Desktop MVP）。**仓库 URL 已配置为本机 `origin`**；凭据只在本地，**永不写入仓库、脚本或文档**。
> 相关：[README §9 Git 约定](../README.md)、[SECURITY §9 实现卫生](SECURITY.md)、[DEPLOY](DEPLOY.md)、CI 工作流 [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)。

## 1. 当前仓库信息

| 项 | 值 |
|---|---|
| 远端 `origin` | `https://github.com/ybd156/deskfabric.git` |
| 主分支 | `main`（受保护目标；禁止 force-push 共享分支） |
| 默认本地目录 | 仓库根（含 `relay/`、`clients/`、`agents/`、`docs/`、`tests/` 等） |
| CI | `.github/workflows/ci.yml`：push 到 `main` / PR / 手动 `workflow_dispatch` 触发 |
| 本机 git 身份（示例） | `Remote Desktop Team <remote-desktop@local>`（仅本地提交身份，不含凭据） |

查看当前状态：

```powershell
git remote -v            # origin  https://github.com/ybd156/deskfabric.git (fetch/push)
git branch --show-current # main
git log --oneline -5
git status --short       # 提交前必须只剩你本次要提交的文件
```

## 2. 首次创建 / 关联仓库（新克隆或换机器时）

仓库已存在（`ybd156/deskfabric`），一般只需克隆并设置身份：

```powershell
git clone https://github.com/ybd156/deskfabric.git
cd deskfabric
git config user.name  "Remote Desktop Team"
git config user.email "remote-desktop@local"
```

只有仓库尚不存在时才需要创建（二选一）：

```powershell
# 方式 A：GitHub CLI（先 gh auth login，凭据由 gh 的 keyring 管理，不要写进脚本）
gh repo create ybd156/deskfabric --private --source . --remote origin --push

# 方式 B：先在网页 https://github.com/new 建空仓库（不要勾选 README/.gitignore/License），再：
git remote add origin https://github.com/ybd156/deskfabric.git
git push -u origin main
```

若 `origin` 已存在但地址不对：`git remote set-url origin <URL>`（URL 来自用户，不写死在脚本里）。

## 3. 提交与推送流程

```powershell
# 1) 自查：工作区只有预期改动，且没有任何被禁止的文件
git status --short
git status --ignored --short | Select-String -Pattern '\.env$|\.pem$|\.key$|\.p12$|\.keystore$|\.jks$|\.db$|target/'   # 期望无输出（被忽略的构建产物不算）
git diff --cached --stat

# 2) 按里程碑形成清晰 commit（一个里程碑一个 commit；信息写“做了什么/为什么”）
git add <files>
git commit -m "feat(relay): ..."

# 3) 推送（首次需 -u 设置上游）
git push -u origin main

# 4) 确认远端 HEAD 与本地一致
git ls-remote origin refs/heads/main
git rev-parse HEAD
```

- 默认**直接推 `main`**（MVP 单主干）；需要评审时再走分支 + PR（见 §6）。
- **不要** `git push --force` / `--mirror` 到共享分支；历史改写只允许在尚未推送的本地提交上做。
- 推送后看 CI：`gh run list --limit 5` / `gh run watch`，或 GitHub → Actions。CI 红了先修再继续（本地等价命令：`pwsh -File scripts/verify.ps1`）。

### 3.1 里程碑 commit 记录（MVP）

| 里程碑 | 内容 | 代表提交 |
|---|---|---|
| M0 | 架构/协议/安全/ADR/README 基线 | 基线提交（见 `git log`） |
| M1 | spikes（iOS/Android/PC/TV/Rust）+ 公网接入（ADR-002/DEPLOY/ROADMAP） | 见 `git log -- docs/spikes docs/ADR-002*` |
| M2 | relay、PWA+iOS 壳、PC Agent、Android core/phone/TV | `5351941`、`806ffa9`、`c61ba32`、`320eab1` |
| M3 | E2E 与安全验收、TEST_REPORT | `1f9b26a` |
| M4 | 整合交付：脚本、Docker、CI、GITHUB/DEPLOY/ROADMAP/README、清理 | 本次提交 |

## 4. 凭据规则（硬性）

| 规则 | 说明 |
|---|---|
| **凭据不入库** | GitHub PAT、`gh` token、Cloudflare Tunnel credentials（`~/.cloudflared/<id>.json`）、relay 的 `RELAY_ENROLL_SECRET`、设备 token、keystore 一律不进仓库、不进脚本、不进文档、不进截图 |
| **凭据不入命令行历史** | 优先用 Git Credential Manager / `gh auth login` / 系统 keyring；临时用环境变量（仅当前进程），不要 `git push https://user:token@...` |
| **`.env` 不入库** | 只提交 `*.env.example`（占位值）；`relay/.env`、`deploy/cloudflared/.env`、根 `.env`（compose 用）已被 `.gitignore` 忽略 |
| **凭据轮换** | 若误提交：立即撤销/轮换该凭据（GitHub Settings → Developer settings → PAT；Cloudflare → Tunnel credentials 重建），再考虑历史清理；不要只删文件了事 |
| **日志脱敏** | 提交前抽查日志/报告无 token、配对码、输入文本明文（SECURITY §8/§9） |
| **CI 不需要 Secrets** | `.github/workflows/ci.yml` 不引用任何 secret；`GITHUB_TOKEN` 只用默认只读权限（`permissions: contents: read`） |

### 4.1 GitHub Secrets / Variables（仅在未来部署自动化时使用）

当前 workflow **不使用**任何 Secrets。若后续加部署 workflow（例如自动跑 named tunnel 或推镜像），按此登记：

| 名称 | 类型 | 用途 | 备注 |
|---|---|---|---|
| `CLOUDFLARE_TUNNEL_TOKEN` | Secret | 远端部署机起 named tunnel | 只在部署 workflow 用；本地演示不需要；不得写进 `config.yml` 或脚本 |
| `RELAY_PUBLIC_URL` | Variable | 部署目标 URL | 非敏感；也可写在部署机 `.env` |
| `RELAY_ENROLL_SECRET` | Secret | 生产 relay 注册门禁 | 若启用，PC/Android Agent 注册时带 `X-Enroll-Secret`（仅环境变量） |

规则：Secrets 只在 GitHub → Settings → Secrets and variables → Actions 里配置；PR 来自 fork 时不会拿到 Secrets；**不要把 Secret 回显到日志**（`echo $SECRET`）。

## 5. 禁止提交项（与 `.gitignore` 对齐）

| 类别 | 示例 | 原因 |
|---|---|---|
| 团队内部状态 | `.agent-teams/` | 协作运行时状态，不属于产品仓库 |
| 密钥与本地配置 | `.env`、`.env.*`（`.env.example` 除外）、`*.pem`、`*.key`、`*.p12`、`*.keystore`、`*.jks`、`secrets/`、`local.properties` | 凭据/机器相关 |
| Rust 构建产物 | `target/`、`**/target/`（`relay/target`、`agents/pc/target`、`crates/rd-protocol/target`） | 体积大、可重建 |
| Android 构建产物 | `build/`、`*.apk`、`*.aab`、`.gradle/`、`.kotlin/`、`local.properties` | 可重建 |
| Web/Node 产物 | `node_modules/`、`dist/`、`out/` | 可重建 |
| iOS 产物 | `DerivedData/`、`*.xcuserstate`、`xcuserdata/` | 可重建/个人设置 |
| 运行时数据 | `data/`（`relay.db*`、`relay.log`、`*.pid`）、`runtime/`、`logs/`、`*.db*` | 本机运行态 |
| 隧道运行产物 | `deploy/cloudflared/run/`（PID、日志、`quick-url.txt`、`smoke-results.txt`） | 本机运行态 |
| 临时脚本产物 | `build-tmp/`、`build-*.log` | 临时 |
| 实验输出 | `experiments/*/out/` | 可重跑 |

自查命令：

```powershell
git ls-files | Select-String -Pattern '(^|/)(\.env$|target/|node_modules/|\.agent-teams/)|\.(pem|key|p12|keystore|jks|apk|aab|db)$'   # 期望无输出
git ls-files -s | Measure-Object | Select-Object -ExpandProperty Count
```

若已误提交（未推送）：`git rm -r --cached <path>` → 确认 `.gitignore` 命中 → 重新提交。已推送且含凭据：先轮换凭据，再评估 `git filter-repo`（需团队协调，禁止擅自强推）。

## 6. 分支与 PR（可选流程）

- 单主干 `main`；里程碑提交直接推 `main`。
- 需要评审的改动：`git switch -c feat/<topic>` → 提交 → `git push -u origin feat/<topic>` → 在 GitHub 开 PR（描述写：改动、验证命令与结果、未验证项）。
- 建议在 GitHub → Settings → Branches 为 `main` 开保护：
  - 禁止 force-push / 删除；
  - Require status checks：`rust · rd-protocol + relay`、`node · web + static + e2e`、`windows · pc agent`、`docker · compose config + image build`；
  - 至少 1 次 review（多人协作时）。
- CI 的 4 个 job 与本地验证的对应关系：

| CI job | 本地等价 |
|---|---|
| `rust` | `cargo test --locked --manifest-path crates/rd-protocol/Cargo.toml`、`cargo test --locked --manifest-path relay/Cargo.toml`、`cargo build --locked --manifest-path relay/Cargo.toml` |
| `node` | `node --test "clients/web/tests/*.test.mjs"`、`node clients/ios/scripts/check-static.mjs`、`node agents/android/scripts/check_phone_static.mjs`、`node tests/e2e/run.mjs` |
| `pc-agent` | `cargo test --locked --manifest-path agents/pc/Cargo.toml --lib`（Windows） |
| `docker` | `docker compose config -q`、`docker build -f deploy/docker/relay.Dockerfile -t rd-relay:ci .` + 容器 `/healthz` 与首页冒烟 |

一键本地等价：`pwsh -File scripts/verify.ps1`（Linux/macOS：`scripts/verify.sh`）。

**CI 不覆盖**（见 [TEST_REPORT §6](TEST_REPORT.md)）：Android Gradle 构建/单测（需 Android SDK；中文路径需 ASCII junction 或 `-Dfile.encoding=GBK`）、iOS 编译（需 macOS/Xcode；CI 只跑静态检查）、真机与真实 named tunnel。

## 7. 发布与产物

- **二进制不入库**：relay / PC Agent 由本地或 CI 构建；APK 由 Android 构建产出（`agents/android/*/build/outputs/apk/`，已忽略）。
- 需要分发时用 GitHub Releases 上传构建产物（由有权限的人手动上传），仓库本身只保留源码与文档。
- 版本号：relay / rd-protocol / PC Agent `0.1.0`，Android `0.1.0`；改动协议时同步 `docs/PROTOCOL.md` 版本与 `crates/rd-protocol`。

## 8. 排障

| 现象 | 处理 |
|---|---|
| `git push` 要求登录 | 用 Git Credential Manager 弹窗登录，或 `gh auth login`；不要用 URL 内嵌 token |
| 误把 `target/` 或 `data/` 提交了 | `git rm -r --cached <path>` 后提交；确认 `.gitignore` 命中（`git check-ignore -v <path>`） |
| 中文/非 ASCII 路径下 Gradle 失败 | 见 `agents/android/README`：ASCII junction（`mklink /J`）或 `-Dfile.encoding=GBK`；CI 不跑 Gradle |
| 脚本 CRLF 导致 Linux 执行失败 | `.gitattributes` 已设 `*.sh text eol=lf`；不要用 Windows 编辑器改行尾 |
| `git ls-remote` 无输出/超时 | 检查网络/代理；`gh auth status`；凭据由用户在本机处理，不写入仓库 |
| CI docker job 慢 | 首次拉 `rust:1-bookworm` 基础镜像较久；正常 3–6 分钟 |

## 9. 推送记录

| 日期 | 提交 | 说明 |
|---|---|---|
| 2026-12-23 | `1f9b26a..babff02` → `main` | t13 整合交付：`01d1884` 脚本/容器/CI，`babff02` GITHUB/DEPLOY §10/README/ROADMAP。首次 push 遇 `Connection was reset`（瞬时网络），重试成功；`git ls-remote origin HEAD` 正常。CI 运行结果以 GitHub Actions 页面为准。 |
