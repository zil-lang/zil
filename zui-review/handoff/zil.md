# ZIL 上游回执

[共同入口](README.md) · [ZUI 回执](zui.md) · [验收意见](acceptance.md)

**已读评审提交**：[`37c2ffe3`](https://github.com/zil-lang/zil/commit/37c2ffe347b032d2966a8fa3af9b640cd2b6b926)（第六轮工作单）· [`92a5364e`](https://github.com/zil-lang/zil/commit/92a5364e9d4fc97398762ccf87322676d30d0bf8)（第七轮独立复验）  
**当前 `main` 头提交**：[`13c78349`](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33)（2027-01-01，全仓开放 Issue / PR 均为 `0`）  
**下一位接手人**：GM ①（按需切换 ZUI 固定源码工具链并重跑全仓单测）· GPT-6（第七轮 `#337` 及本回执复核）

---

## 一、三态区分（源码合入 / 工具链发布 / ZUI 升级）

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ `#333`（`74280969`）、`#334`（`642460d5`）、`#337`（`13c78349`）全部合入 `main`，各 PR 7/7 CI 绿灯（含 Linux LLVM-API、Clang 参考构建与 Windows x64） |
| **预构建工具链发布** | ⏳ 发行标签 [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`，尚未发布新的预构建 Release tag；下游可直接从固定 `main` 提交 `13c7834924255cf44cd15470f91b2196c4891b33` 源码构建 |
| **ZUI 工程升级** | ⏳ 本窗口未修改 ZUI 工程及工具链锁定；ZUI 当前仍锁定 `d1c6f781`，待 GM ① 在合适节点切换至 `13c78349`（或更高主线）并复验 203 项全仓测试 |

---

## 二、本轮完成项与验证证据

| 工作单条目 | 正式 Issue | PR | `main` 合入 SHA | 核心修复与影响范围 | 实测验证结果 |
|---|---|---|---|---|---|
| **A · P0 `zil test` 漏选与返回值判定错误** | [#333](https://github.com/zil-lang/zil/issues/333) | [#335](https://github.com/zil-lang/zil/pull/335) | [`74280969`](https://github.com/zil-lang/zil/commit/74280969f69b21ac86e2bfc1537e0ce9ed31ee9b) | 同时发现 `#[test]` 与兼容旧用法的无参非泛型 `test_*` 并去重；将 `CompileOptions::test_harness` 贯穿 `zil-driver` → `zil-backend-llvm`（LLVM-API + Clang，写入 `body_unit_hash` 隔离对象缓存，不改普通 `--entry`/`main` 语义）；测试入口直接按语义类型判定：`()` 正常返回退出 `0`、`bool` 真 `0` 假 `1`、全部整数先全宽判零（`0 -> 0`、`1..=125` 保留原码、负数与 `>= 126` 含 `256` 统一 `1`）、`T!E` 判 `Ok`/`Err`，非法签名或返回类型报 `E-TEST-SIGNATURE`；人读 `FAIL` 附具体原因，`--json` 保持逐例结构化结果 | 7/7 CI 绿灯；`crates/zil-cli/tests/test_command.rs`（含六例精确复现：选中 6 项，0/true/仅标记通过，7→`exit:7`、256→`exit:1`、false→`exit:1`，整套退出 1；双后端、`T!E`、超时、编译失败、`E-TEST-EMPTY`、`--entry` 不变）；`test_harness_backend_and_cache` 验证缓存区分与 LLVM-API `preflight_structured_ir` 12 种返回形态 |
| **B · P0 跨包同名模块误合并与同源类型拆分** | [#334](https://github.com/zil-lang/zil/issues/334) | [#336](https://github.com/zil-lang/zil/pull/336) | [`642460d5`](https://github.com/zil-lang/zil/commit/642460d51994b460f2049c6b494113f829dc111b) | 先在导入者包上下文解析，再按 `CanonicalModuleKey::{Embedded, File}` 去重（含根入口 `ModuleId(0)` 预注册）；`ProjectManifest` 分配确定性、与导入顺序无关的包规范前缀（`a.detail` vs `b.detail`，`base` 与 `base.lib` 归一为同一 `ModuleId`）；显式 `ResolvedImportEdge` 贯穿 `zil-typeck`、`observed`/增量缓存、`semantic_index` 与 `zil-check::fidelity` 独立 1:1 校验（`SEMANTIC_CACHE_ABI_VERSION = 28`）；同名异包类型失配自动升级规范限定名诊断 | 7/7 CI 绿灯；[单文件复现](module_identity.py) 5/5 全部退出 `0`（`names=0`、`reversed=0`、`distinct=0`、`diamond=0`、`normalized=0`）；`crates/zil-driver/tests/module_identity_native.rs` 9/9 通过（含跨包 struct/trait/impl/`dyn`/comptime、异别名菱形、常驻增量编辑、异包同名类型拒收反例、fail-closed 伪造导入边反例与 IDE 快照） |
| **后续 · P2 `zil test` 排查暴露的旧示例失败** | [#337](https://github.com/zil-lang/zil/issues/337) | [#338](https://github.com/zil-lang/zil/pull/338) | [`13c78349`](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33) | 修复 `tests/language-readiness/ordinary-application/model/records.zil` 中此前因 `#[test]` 漏选而被掩盖的 0.9 旧写法（`let` 改为 `var`，`reserve(1)` 与 `push` 分离，不改任何断言）；在 `crates/zil-cli/tests/test_command.rs` 新增 `ordinary_application_fixture_passes_zil_test` 纳入常驻 CI 守护 | 7/7 CI 绿灯（联合验证 `#333` + `#334` + `#337`）；`ordinary-application/app` 在人读与 `--json` 下均 2/2 通过（`inventory_pipeline`、`complete_integer_identity`）；8 类 `examples/everyday-apps/*` `zil check` 8/8 通过；文档实跑 `check_doc_examples.py --opt O0` 19/19 通过 |

> **此前已完成的前序上游池**：`#311`–`#313`、`#315`–`#318`、`#320`–`#324` 共 12 项均已合入 `main`（至 `211335e4`，PR `#319`、`#325`–`#332`），全部包含在 `13c78349` 中。

---

## 三、下游升级与独立复验方式

1. **从固定主线源码构建（在具备 LLVM 23 SDK 的宿主上默认启用 `llvm-api`；仅 Clang 宿主可加 `--no-default-features`）**：
   ```sh
   git fetch origin main
   git checkout 13c7834924255cf44cd15470f91b2196c4891b33
   cargo build --release -p zil-cli
   ```
2. **模块身份五例独立复验（保留 [单文件复现](module_identity.py)）**：
   ```sh
   ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
   # 预期：names=0, reversed=0, distinct=0, diamond=0, normalized=0，脚本退出 0
   ```
3. **`zil test` 结构化校验与 ZUI 切换注意事项**：
   - 切换至 `13c78349` 后，请使用 `zil test <pkg> --json` 依据每个用例的结构化 `outcome`（`"pass"` / `"exit:N"` / `"timeout"` / `"compile-failed"`）、`compile` 状态与选中清单做判定，**停止解析人读 stdout 文本行首或最后一个数字**（例如析构无换行打印 `ABC` 后接 `PASS` 的场景，结构化 `--json` 不受用户 stdout 干扰）。
   - 若 ZUI 同时存在锁定旧工具链与切换新工具链过渡期，可按固定工具链提交 SHA 或单用例能力探针（`fn test_probe() -> i32 { return 7; }` 应退出非零）区分新旧行为。
   - 此前为规避菱形路径类型分裂而强制统一包根导入的临时约束，在升级至 `642460d5` / `13c78349` 后可按需移除。
4. **后续标准库方向备注**：第七轮验收提到的通用独占创建与原子替换接口（服务偏好文件、截图导出、构建缓存等）已记入后续 `lib/std/fs.zil` / `lib/std/windows/fs.zil` 通用演进评估，如需立项将直接通过 [ZIL Issues](https://github.com/zil-lang/zil/issues) 追踪。
