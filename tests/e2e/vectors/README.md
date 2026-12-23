# Binary frame test vectors（PROTOCOL.md §7 / §13 真源）

> 状态：**proto 1 + 勘误 v1.1（2026-12-23）**。`jpeg_bytes` 为 **u32 BE，偏移 20..23**，取消 `reserved`，帧头仍为 24 字节。
> 维护者：QA（t12）。实现方（Rust `crates/rd-protocol`、Kotlin `agents/android/core`、JS `clients/web`、PC Agent）请复制/引用本目录向量做编解码自测。

## 文件

| 文件 | 作用 |
|---|---|
| `frames.json` | **真源**。全部向量的头部 hex、载荷配方、期望结果（`VALID` / `INVALID_FRAME` / `FRAME_TOO_LARGE`）与单点变异来源。 |
| `frame_vectors.mjs` | 零依赖 Node 独立校验器（不 import 任何产品代码）。`--check` 自检向量集；`--emit DIR` 导出 `.bin`；`--print-hex NAME` 打印完整帧 hex。 |

## 快速使用

```bash
node tests/e2e/vectors/frame_vectors.mjs --check      # PASS: 16 vectors verified ...
node tests/e2e/vectors/frame_vectors.mjs --emit /tmp/rd-frames   # 导出 16 个 .bin
node tests/e2e/vectors/frame_vectors.mjs --print-hex golden_960x540
```

`frames.json` 中：

- 小帧直接给 `header_hex` + `payload_hex`（完整帧 = `header_hex || payload_hex`）。
- 大边界帧给 `header_hex` + `payload_recipe`（`size` 字节载荷：`head_hex` + 填充 `fill_byte` + `tail_hex`），避免 1 MiB 级 hex 文本；`frame_vectors.mjs` 可按配方物化。载荷内容只为结构测试，不要求是真实 JPEG 解码。
- `expected.outcome` 对应 relay/controller 校验结果：
  - `VALID`：转发；帧头字段必须与 `golden_fields` 一致。
  - `INVALID_FRAME`：丢弃 + `error{code:"INVALID_FRAME", retryable:false}`（单次非致命；同一连接 10 s 内 10 次 → close `4003`）。
  - `FRAME_TOO_LARGE`：`error{code:"FRAME_TOO_LARGE"}` + close `4009`（总长 > 524288；≥1 MiB 由传输层 close `1009`）。

## 向量清单（erratum v1.1）

| 名称 | 组 | 总长 | 期望 |
|---|---|---|---|
| `golden_960x540` | golden | 36 | VALID；完整帧 `5244010100000001000001A2A126BC0003C0021C0000000CFFD8FFE000104A464946FFD9` |
| `boundary_jpeg_bytes_65536` | 正向边界 | 65560 | VALID；头尾部 `…00 01 00 00`（0x00010000） |
| `boundary_jpeg_bytes_102400` | 正向边界 | 102424 | VALID；头尾部 `…00 01 90 00`（0x00019000） |
| `boundary_jpeg_bytes_524264` | 正向边界 | 524288 | VALID；头尾部 `…00 07 FF E8`（0x0007FFE8，达 512 KiB 上限） |
| `negative_magic_5245` | 反例 | 36 | INVALID_FRAME |
| `negative_version_02` | 反例 | 36 | INVALID_FRAME |
| `negative_flags_02` | 反例 | 36 | INVALID_FRAME |
| `negative_jpeg_bytes_zero` | 反例 | 36 | INVALID_FRAME |
| `negative_jpeg_bytes_mismatch_13_vs_12` | 反例 | 36 | INVALID_FRAME（头写 13，载荷 12） |
| `negative_jpeg_bytes_mismatch_65536_vs_total36` | 反例 | 36 | INVALID_FRAME（头写 65536，总长 36） |
| `negative_missing_eoi` | 反例 | 36 | INVALID_FRAME（末尾非 `FF D9`） |
| `negative_header_only_24` | 反例 | 24 | INVALID_FRAME（无载荷） |
| `over_limit_total_524289` | 超限 | 524289 | FRAME_TOO_LARGE / close 4009 |
| `extra_min_jpeg_bytes_4` | 额外正向 | 28 | VALID（最小载荷 `FF D8 FF D9`） |
| `extra_negative_width_zero` | 额外反例 | 36 | INVALID_FRAME（width=0，规则 3） |
| `extra_negative_payload_not_soi` | 额外反例 | 36 | INVALID_FRAME（载荷未以 `FF D8` 开头） |

> `extra_*` 是由 §7 校验规则直接推导、清单外补充的用例，不改变 §13 冻结反例集合；用于 E2E-15 与编解码自测提高辨别力。

## 单点变异证明

8 个由 golden 派生的反例在 `frames.json` 里带 `mutation_from_golden`（偏移 + 原字节 + 变异字节）。`frame_vectors.mjs --check` 逐条验证「只改这一处」且「还原后必须回到 golden」，防止某个反例其实因别的原因失败而造成假覆盖。

## 变更记录

| 日期 | 变更 |
|---|---|
| 2026-12-23 | 建立本目录，按 architect 勘误 v1.1（PROTOCOL.md §7/§13）生成并自检 16 条向量：`jpeg_bytes` 改 u32 BE（20..23），取消 reserved；golden 与正/反/超限向量同步。 |
