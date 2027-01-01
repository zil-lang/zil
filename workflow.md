# 开发、复核与集成工作流

> 更新：2027-01-01 · 仅保留现行常驻规则。历史阶段性施工记录固定于 [`goal@e630d5f03`](https://github.com/zil-lang/zil/blob/e630d5f03/workflow.md)。

## 1. 分支与工作树

- **主线与看板隔离**：`main` 承载语言规范、活合同、源码、真实测试输入与产品门；`goal` 承载实时看板与协调记录，`goal` 永不合入 `main`。不在 `main` 中存放排期、过程报告或任务号文件；需要展开细化验收项时可在任务分支暂存 `.task/<ID>.md`，合入 `main` 前移除，仅保留正式合同与测试。
- **按完整功能链建分支**：一功能链一分支一 worktree，独立 `CARGO_TARGET_DIR`；共享 IR、公共 schema、根 `Cargo.toml`/`Cargo.lock` 与正式产品门由集成负责人单写协调。
- **操作禁忌**：禁止 `git reset --hard`、`git clean`、强推或在正在构建的工作树中切换分支。

## 2. 功能链实施与安全边界

- **整链贯通**：每批改动须覆盖完整链路（Source → CT → Typeck → Solve → 独立 Check → Lower/双后端原生 → 失败清理），不把局部字段、单测或只改准入不改下游的半成品当作交付。
- **单一语义源与独立核查**：`zil-solve` 与 `zil-check` 共享 `zil-semantics` 公开语义定义并各自独立求证；**不为 `zil-check` 另造独立语义系统**，且 `zil-check` 绝不信任求解器证书或跳过负例检查。
- **终态接口与模块化边界**：不为未发布研究版本保留历史兼容层；同根语义问题合并修复，不按测试文件逐项打补丁；避免继续膨胀超大单文件，按语义职责拆分模块与集成测试套件。
- **严格命名**：永久文件、模块、测试与工具以语义能力或不变量命名，不以临时任务号命名。

## 3. 留证规范（活证据优先、禁止过程留证堆积）

- **日常 PR 以可执行证据为准**：日常开发 PR 通过精确 Git 提交 SHA、自动化正反例测试与绿灯 CI 证明正确性；**禁止**向主树 `validation/` 追加一次性阶段 JSON 快照或手动复制的运行收据。
- **仅在冻结里程碑生成静态收据**：静态验收 JSON/Artifact 仅在冻结发布候选（Release Candidate）、正式里程碑签发或可重复性能基线对照时由自动化工具生成一份；`validation/` 主树仅保留活合同、清单与真实测试输入（见主树 `validation/README.md`）。
- **历史只读归档**：旧验收收据分别固定于 `28b3e37bb4d8a1fe8b146c72cf891fc99de32440:validation/results/` 与 `08da36ff0384144d795d6ada072a3a51a3eb9a68:validation/`，只读溯源，不再留在当前主树制造维护噪音。

## 4. 分层验证、提速与真实验收

- **本地快速开发环**：日常迭代优先使用 `python3 tools/dev-check.py --fast -p <crate>` 做秒级反馈（格式、增量布局、索引、一致性、crate 架构与目标测试）；发 PR 前执行 `python3 tools/dev-check.py --full` 跑通完整本地门（含 `clippy --all-targets -- -D warnings`）。
- **远端分层 CI（不降质量前提下提速）**：
  1. `repository-docs.yml`：所有 PR 必过（~30s，布局、计划、一致性、索引）；
  2. `verify-main.yml`：代码 PR 必过，拆分为并行 `workspace`（`fmt` + `clippy` + 全量测试 + `text-reference` + CI 自测，复用同一构建与 LLVM/Cargo 缓存）与 `reference-and-consumer`（Clang 参考构建 + State/Store 16/128/56）；
  3. `research-llvm.yml`：按路径触发（`crates/zil-backend-llvm/**`、`crates/zil-llvm-api/**`、`tools/llvm/**`、`tools/research/**`）+ 每日定时（nightly）+ 手动触发，不拖慢无关语言/标准库 PR；
  4. `alpha-acceptance.yml`：核心运行时/语言里程碑与发版候选按标签或手动触发，校验 Fixed Projects 21/21 与 Roam 42+24 原始非零 Artifact。
- **Fail-Closed 口径与正反例并重**：成功必须有非零选择、实际执行与完整返回值/清理顺序断言；`Unsupported`、`ResourceLimit`、超时、缺报告、零执行或基础设施失败一律判败。每项安全边界变更必须同时包含正向原生执行（Clang 与 LLVM-API × O0/O2）与最近安全负例（Source 及必要时的 Raw/Wire 伪造证书拒绝）。

<a id="merge-gate"></a>
## 5. ZIL 与 ZUI 的 PR 和合入前验收

本节是 `zil-lang/zil` 与 `zil-lang/zui` 的共同规则，适用于所有尚未合入的工作。两个产品仓向 main 提交改动均须走 PR。goal 和 review-zui 仍用原有协调流程，不能合入产品。实施者可自主认领 Issue、写代码、推候选分支、开 PR 和修订。PR 描述写明风险及理由、用户影响、验证、回退和关联项。按实际变化定风险，不能仅看标签、优先级或文件名。

### 哪些改动必须等待 GPT-6

- **高风险必须由 GPT-6 独立验收后才能合并。** 包括安全接受集、借用和生命周期、类型或语言语义、代码生成与 ABI、公共 API 或兼容性、并发调度与取消、原生 FFI、跨平台宿主、帧提交与资源回收、持久化与数据丢失风险，以及削弱测试、验证或合入约束的变更。混合 PR 按最高风险处理。风险有争议或影响不清先按高风险送审。禁止直推、代签、提前合并、自动合并或借其他 PR 带入未获准改动。
- **其他 PR 继续并行。** 文档、增强覆盖的测试、无边界变化的局部修复，完成既定复核和适用 CI 后可自主合入，无需等待 GPT-6。高风险只暂停合入。独立任务继续实施和交付，依赖任务可基于候选分支工作，待上游获准后分别核对差异。
- **开 PR 即可送审。** 通过[共享入口](https://github.com/zil-lang/zil/tree/review-zui/zui-review/handoff)交接。GM ① 写 zui.md，GM ② 写 zil.md，列出仓库、PR、main 基线和候选完整 SHA、受影响契约、正反例、消费证据、未验项与回退路径。CI、消费验证、独立审核可并行。实施者不能兼任验收人，共用 GitHub 账号时也不能相互代替。

### 合入、撤销与恢复

1. GPT-6 在 [acceptance.md](https://github.com/zil-lang/zil/blob/review-zui/zui-review/handoff/acceptance.md) 针对具体仓库、PR、基线与候选 SHA 记录结论和证据。**只有当前有效的「允许合并」才放行。** 未答复、退回、部分通过、撤销、无法读取或身份不符都停止该 PR 的合入。CI 全绿、Issue 关闭和旧轮验收均不替代该结论。
2. 合入前重新读取两支和验收记录。候选有变化须重新验收，main 前移则检查合并结果和依赖，由 GPT-6 对新组合补签，只复核受影响部分。高风险运行[交接页](https://github.com/zil-lang/zil/tree/review-zui/zui-review/handoff)的版本核对脚本，核实必需检查确已执行并通过，使用限定 head SHA 的合并操作。合入后对照实际文件树和合入 SHA，记录与受审版本的关系。脚本检查版本与决定，不能证明身份或代替分支保护。
3. 合入前可撤销许可、要求修订或关闭 PR。合入后原问题未解决则重开原单。局部问题另发修复 PR。严重回归先停止受影响的发布，评估依赖及还原后会重新出现的缺陷，再以反向提交 PR 撤销并带原失败用例重做。回退同样按风险验收，禁止改写历史。满足全部 Issue 条件才用 `Fixes`，部分完成用 `Refs`。分别记录源码合入、发行、下游采用。
4. **用 ZUI 真实收益决定语言特性去留。** GM ① 先确定现有方案、真实痛点、等价工作负载、收益指标与不可退化项。GM ② 只为可复现的语言障碍提出通用改进。相同行为与资源约束下，须能证明响应、内存、可维护性或安全有净收益，例如删掉重复清理责任或让真实误用在编译期被拒。计入新增复杂度、构建与其他平台成本。证据不足则保留原方案，允许记录「不采用」。仅通过示例、覆盖更多语法或增加用例不构成收益。

## 6. 合入后与看板维护

- 生产源码与测试冻结后，按精确提交 SHA 完成源码复核与远端 CI 验证再合入；合入后立即删除已合并的远端任务分支与本地临时 worktree。
- 涉及 `_zil_design.md` 或 `spec/` 的变更须同步运行 `tools/update-indexes.py` 与 `tools/check-conformance.py`，确保规范锚点、索引与源码实现一致。
- **看板轻量化硬规则**：[`goal.md`](goal.md) 承载 `G1–G10` 精简语言全景表与实时看板（`Doing` / `TODO` / 滚动 `Recently Done`），须控制在 **≤ 150 行 / 15 KB** 以内。`G1–G10` 全景表仅原地刷新各域状态；`Recently Done` 仅滚动保留最近 8–10 条，每条限一行（任务简述 + 关联域 + PR 链接 + 提交短 SHA）；**禁止**向 `goal.md` 粘贴 CI Run URL、耗时、单测明细、字节布局或 ABI 版本号流水账（这些信息由 Git 提交与 CI 自身保存）。每次小版本里程碑切换时，将旧版本历史收敛为顶部单一 Git SHA 归档指针并清理过时 `records/`。
- 更新 `goal` 前先 `git fetch origin goal` 核对远端 SHA，仅原地更新相关行，推送后确认远端 SHA。退役含未合并独有提交的历史分支前须确认已保全于 [`archive/source-history`](https://github.com/zil-lang/zil/tree/archive/source-history)。
