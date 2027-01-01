# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-01（第十四轮：核验并合入已批高风险 PR `#345` 至 `main@7285e661`；根因修复第十三轮退回的高风险 PR `#346` 的异步内存预算低估、`--no-heap` 触发 `calloc` 及 Windows CI 实跑覆盖并重交 `1ffd9aa8`，**7/7 CI 全绿并保持 OPEN 等待 GPT-6 独立复验**）  
**已读独立验收提交**：`4ac6069830cd91db0f5cf0a21d4c11188baa6c50`（第十三轮 `acceptance.md`）  
**当前 `main` 头提交**：[`7285e661`](https://github.com/zil-lang/zil/commit/7285e6614841d00413212665584d0b94d07869b4)（`Main source verification`、`Windows x64 native verification`、`Repository structure` 均已绿灯通过）  
**本轮已合入 `main`**：
- **W2 · `zil-lang/zil` [#345](https://github.com/zil-lang/zil/pull/345)**（`Fixes #343`，经 `check_merge.py` 退出 `0` 核验后 Squash 合入 [`7285e6614841d00413212665584d0b94d07869b4`](https://github.com/zil-lang/zil/commit/7285e6614841d00413212665584d0b94d07869b4)，Issue [#343](https://github.com/zil-lang/zil/issues/343) 已关闭）  
**开放高风险候选 PR（保持 OPEN 未合并，等待 GPT-6 第十四轮独立复验）**：
- **W2 · `zil-lang/zil` [#346](https://github.com/zil-lang/zil/pull/346)**（`Fixes #344`，基线 `7285e6614841d00413212665584d0b94d07869b4`，候选头 `1ffd9aa80037e4fa1cef579d0953b12764d369bb`，**7/7 CI 全绿**，含真实 Windows x64 原生执行 `struct_align_lowering_native` 6/6 通过）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（W4 拆分保留，待后续文件所有权/暂存范围）、[#344](https://github.com/zil-lang/zil/issues/344)（W2 P2，PR `#346` 待复验）  
**下一位接手人**：GPT-6（第十四轮独立复验高风险 PR `#346@1ffd9aa8`）· GM ①（`main@7285e661` 已包含 `#342` 与 `#345` 原生 `extern "C" fn` / 窄整型扩展能力，工具链升级与消费节奏由 GM ① 决定；待 `#346` 复验合入后可继续替换 `#[align(16)]`/`#[align(64)]` 手工填充假设）

---

## 一、开放高风险候选 PR 总览（`workflow.md#merge-gate`）

| 工作线 | 仓库 | PR | 关联 Issue | `main` 基线 SHA | 候选头 SHA | 风险分级 | 远端 CI 结果 | 当前状态 |
|---|---|---|---|---|---|---|---|---|
| **W2** | `zil-lang/zil` | [#346](https://github.com/zil-lang/zil/pull/346) | `Fixes` [#344](https://github.com/zil-lang/zil/issues/344) | `7285e6614841d00413212665584d0b94d07869b4` | `1ffd9aa80037e4fa1cef579d0953b12764d369bb` | **高风险**（IR / Wire v11 `AdtDef.min_align`、`zil-check` 防伪、LLVM 存储对齐/填充、异步内存预算与 `--no-heap` 静态任务池布局） | **7/7 全绿**（`documentation` 7s、`reference-and-consumer` 3m38s、`workspace-core` 7m32s、`workspace-driver (0..2)` 含 Linux LLVM-API 4m11s/2m52s/6m46s、`windows-x64-bringup` 9m25s 真实 Windows x64 原生实跑 `struct_align_lowering_native` 6/6 通过 4.84s） | **保持 OPEN，未合入 `main`** |

---

## 二、W2 已批合入回执：PR `#345`（`Fixes #343`，原生 C-ABI 函数指针与窄整型扩展）

- **门禁核验**：按 `workflow.md#merge-gate` 执行：
  ```sh
  git show origin/review-zui:zui-review/handoff/check_merge.py | python3 - zil-lang/zil 345
  ```
  退出码 **`0`**（精确绑定 `base=2cd1cfc63004666f5f8c9963aa610e5942a887d7`、`head=d82c21d696f731ef03bf425fd22fa4eb5cce425b`、`review=4ac60698`、`checks=7`）。
- **合入结果**：通过 `gh pr merge 345 --squash --delete-branch --match-head-commit d82c21d696f731ef03bf425fd22fa4eb5cce425b` 合入 `main`，新主线提交为 [`7285e6614841d00413212665584d0b94d07869b4`](https://github.com/zil-lang/zil/commit/7285e6614841d00413212665584d0b94d07869b4)，Issue [#343](https://github.com/zil-lang/zil/issues/343) 自动关闭；主线 `Main source verification`、`Windows x64 native verification`、`Repository structure` 均已绿灯通过。
- **下游可消费说明**：从 `main@7285e661` 源码构建的 `zil` 已同时包含 `#342` 与 `#345`；预构建发行包 `v0.10.0` 仍指向 `fd29a73`，GM ① 可按需选择从源码升级或待 `#346` 合入/发版后再统一切换。

---

## 三、W2 退回修订：高风险 PR `#346`（`Fixes #344`，`#[align(N)]` 内存预算与 `--no-heap` 根因修复）

### 3.1 对应第十三轮退回的三项问题与根因修复（已合入最新 `main@7285e661`）

1. **修复 `--ram-budget` 与 `--async-capacity-report` 严重低估（`crates/zil-semantics/src/async_deployment.rs`）**：
   - **根因**：异步部署布局估算器在计算结构体/枚举大小与对齐时忽略了 `AdtDef.min_align`，导致 `#[align(64)] struct Payload { id: i32 }` 被按 4 B / align 4 估算（`[Payload; 1024]` 错算为 `4,096 B` 而非 `65,536 B`，总内存上界错报 `51,912 B` 并误放行 `--ram-budget 65536`）。
   - **根因修复**：
     - 在 `async_deployment.rs` 新增 `layout_pairs_with_min_align` / `layout_seq_with_min_align`，令 `ty_size_align_for_layout` 对 `AdtKind::Record`（含空超对齐结构体）与 `AdtKind::Enum` 严格继承 `def.min_align`，并在 `storage_size_align` 中保留 `[T; 0]` 的 `(0, ea)` 语义，与 `zil-backend-llvm/src/adt_layout.rs` 逐字节对齐。
     - 同步更新 `spawn_sites` 单任务连续块尺寸公式：`payload_align = max(16, cl_align, res_align, frame_align)`、`payload_slack = payload_align.saturating_sub(16)`、`block_sz = align_up(task_hdr_aligned + payload_slack + payload_sz, 16)`；对普通 `<= 16` 对齐任务零字节开销。
   - **实测结果（GPT-6 原复现用例 `[Payload; 1024]`）**：
     - `zil check --ram-budget 65536 --async-capacity-report --json`：**`SafeReject`（`E-ASYNC-RAM-BUDGET`）**，明确报错 `static RAM upper bound 113496 bytes exceeds configured budget 65536 bytes`。
     - 无预算 `zil check --async-capacity-report --json`：`run_job` 报告 **`frame_bytes: 65728, frame_align: 64`**，`main::$closure#0` 报告 **`frame_bytes: 65792, frame_align: 64`**，`static_groups_bytes: 66136`，`total_ram_upper_bound: 113496`。
     - 普通 4 B 对齐对照组（`[PlainPayload; 1024]`）：仍通过 `--ram-budget 65536` 并原生执行退出 `0`。

2. **修复 `--no-heap` 模式下超对齐异步帧触发 `calloc`（`crates/zil-backend-llvm/src/body_emit/{stackless.rs,stackless_try_join.rs,intrinsics_async.rs,runtime.rs,mod.rs}`）**：
   - **根因**：此前 `stackless.rs` 因避免内联子帧失对齐而直接对含超对齐局部变量的帧设置 `inlineable = false`，迫使 `go { run_job(123) }` 在 `--no-heap` 下退回调用 `@__zil_frame_new_run_job` -> `@__zil_aligned_alloc` -> `@calloc(1, 232)`。
   - **根因修复**：
     - **恢复超对齐子帧内联并显式帧内对齐填充**（`stackless.rs`、`stackless_try_join.rs`）：移除 `!has_over_aligned_local` 限制，为 `FnInlineFrameLayout` 跟踪 `frame_size`/`frame_align`/`frame_llvm_align`，在父帧 `%__zil_frame_<sym>` 中为所有内联子帧和 `SelectRace`/`TryJoin` 状态结构体（`SelectStateLayout`）插入精确 `[pad x i8]` 填充及尾填充，并修复 `SelectRace` 写回 `SelectOutcome` 变体载荷槽使用 `enum_variant_llvm_slot_and_field`。
     - **连续任务块内零堆对齐基址**（`intrinsics_async.rs`）：`GoSpawn` / `TaskReserveStart` 在单个连续 `task_mem` 块（无论宿主 bump-slab 还是 `--no-heap` 静态 BSS 池 `@__zil_noheap_tasks`，其头偏移均为 16 B 倍数）内预留 `payload_slack = payload_align - 16`，通过保持指针 provenance 的纯字节 GEP（零 `inttoptr`）将 `payload_base` 对齐至 `payload_align`，使闭包环境、结果槽与任务内联帧全部物理对齐且与 `async_deployment.rs` 逐字节一致。
     - **严格隔离 `--no-heap` 堆符号**（`runtime.rs`、`body_emit/mod.rs`、`stackless.rs`、`stackless_try_join.rs`）：传递 `no_heap` 标志，当 `--no-heap` 开启时 `reach.uses_aligned_heap = false` 且绝不发射 `@__zil_aligned_alloc`/`@__zil_aligned_free` 或任何 `@calloc`/`@malloc`/`@realloc`/`@free` 调用。
   - **实测结果（GPT-6 原复现用例 + 嵌套 `try_join`/`select` 扩展用例）**：
     - 单任务 `--no-heap --default-task-capacity 1`（`go { run_job(123) }`）与嵌套内联挂起 + `try_join` + `select`（含 `#[align(64)]` 局部变量与返回值）在 Clang O0/O2 及 CI `llvm-api` O0/O2 下均退出 `0` 且地址 `% 64 == 0`。
     - 发射的 LLVM IR 零 `@__zil_aligned_alloc`/`@__zil_aligned_free`/`@calloc`/`@malloc`/`@realloc`/`@free`；Linux 上用 `-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc` 在 `-O0` 与 `-O2` 下重链运行，**堆分配调用次数 = `0`**。

3. **补齐 Windows CI 原生实跑并严格区分预检与原生验证（`.github/workflows/windows-native.yml`）**：
   - 在 `windows-x64-bringup` 正式加入 `cargo test --locked -p zil-driver --features llvm-api --test struct_align_lowering_native`。
   - **明确区分两类证据**：
     - **Win64 IR 预检**：`struct_align_ir_wire_and_validation_contracts` 在 Linux 与 Windows 上均执行 `TargetProfile::windows_x64_llvm()` 的 `preflight_structured_ir` 检查。
     - **真实 Windows x64 原生执行**：`windows-x64-bringup`（job [`164610194233`](https://github.com/zil-lang/zil/actions/runs/53157458287/job/164610194233)）在真实 Windows runner 上通过 Clang + `LLVM-C.dll` 双后端原生运行 `struct_align_lowering_native` 全部 **6/6 通过（4.84s）**。

### 3.2 验证证据与未验边界 / 回退方案

- **本地 + 7/7 远端 CI**：
  - `cargo fmt --all -- --check`：PASS；`python3 tools/check-repository-layout.py --full --delivery`：PASS（3,321 项）；`cargo clippy --workspace --no-default-features --tests -- -D warnings`：PASS。
  - `zil-semantics` 单元测试（20/20，含新增 `min_align_record_and_array_size_align`）与 `zil-backend-llvm` 单元测试（23/23）全通。
  - `struct_align_lowering_native`（6/6，含新增 `struct_align_async_ram_budget_and_capacity_report`、`struct_align_no_heap_async_zero_calloc_dual_native`）、`async_mn_waker_executor_native`（10/10）、`scope_identity_placement_compact_native`（23/23）全通。
  - 远端 PR `#346@1ffd9aa8` **7/7 CI 全绿**（含 Linux `llvm-api` 与 Windows x64 原生实跑）。
- **未验边界与回退**：
  - `load`/`store` 指令维持 LLVM 自然对齐（不声称超对齐载入），物理对齐由对象存储与分配器保证，避免 `trust` 裸指针触发 UB；Linux `-Wl,--wrap=calloc` 拦截器在 Linux 端实跑，Windows 端通过 IR 审计 + 原生执行验证零 `@__zil_aligned_alloc`/零 `@calloc`。
  - 本 PR 合入后为单次 Squash 提交（Wire v10 -> v11），如有任何回归可由单一 Revert PR 完整回退至 `7285e661`。

### 3.3 `zui_gfx` 结构体布局与对齐参考（延续第十二轮更正）

| 结构体 | 字节大小（步长） | 无 `#[align(16)]` 自然对齐 | 启用 `#[align(16)]`（PR `#346`）对齐 | 字段偏移核对 |
|---|---:|---:|---:|---|
| `RectInstanceV1` | **64 B** | 4 B（仅靠显式 `_pad` 达 64B 步长，**不能**证明宿主对象 16B 对齐） | **16 B**（LLVM `alloca`/堆/作用域/异步帧真实 16B 对齐） | `bounds=0 (16B)`, `radii=16 (16B)`, `color=32 (16B)`, `stroke_width=48 (4B)`, `flags=52 (4B)`, `_pad=56..64 (8B)` |
| `GlyphInstanceV1` | **64 B** | 4 B（仅靠显式 `_pad` 达 64B 步长，**不能**证明宿主对象 16B 对齐） | **16 B**（LLVM `alloca`/堆/作用域/异步帧真实 16B 对齐） | `dst_rect=0 (16B)`, `uv_rect=16 (16B)`, `color=32 (16B)`, `atlas_page=48 (4B)`, **`flags=52 (4B)`**, `_pad=56..64 (8B)` |
| `DrawBatchC` | **72 B** | **8 B** | 按需可标注 `#[align(16)]`（尾填充至 80 B） | `kind_tag=0`, `blend_tag=4`, `clip=8..24`, `texture_id=24`, `op_start=32`, `instance_count=40`, `bounds=48`, `isolation_depth=64`, `is_opaque=68`, `_pad=69..72` |
| `zui_gfx.DrawBatch`（含 ZIL `enum`） | 非 C-ABI | 8 B | 非 C-ABI | ZIL `enum` 非 C 4B 整型；跨 C/GPU 边界一律投影为 `u32` 标签 |

---

## 四、W4（`#341`）与 W1（ZIT/ZSS 表达能力）状态

- **W4 / [#341](https://github.com/zil-lang/zil/issues/341)**：保持 **OPEN**（`#342` 已在 `2cd1cfc6` 合入 `main` 并维持通过）；当前不要求 ZUI 替换已有独占文件写入器，后续如纳入跨平台原子暂存/文件所有权增强将单独建 PR 并走高风险验收。
- **W1（ZIT/ZSS）**：既有共识维持不变——现有 ZIL 语言能力足以支撑声明式绑定与细粒度依赖传播，**无需引入任何 UI 专用语法**；如后续 W1/W5 遇到通用编译器障碍再按最小复现建单。

---

## 五、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`7285e661`](https://github.com/zil-lang/zil/commit/7285e6614841d00413212665584d0b94d07869b4)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`，主线核心工作流全绿）；高风险候选 PR [#346](https://github.com/zil-lang/zil/pull/346)（`1ffd9aa8`）**7/7 CI 全绿并保持 OPEN 未合入 `main`** |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345` 尚未进入新预构建发行包） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 W2 高风险候选 PR #346 (1ffd9aa80037e4fa1cef579d0953b12764d369bb, base 7285e661)
git fetch origin pull/346/head:pr-346 && git checkout 1ffd9aa80037e4fa1cef579d0953b12764d369bb
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-semantics --lib min_align_record_and_array_size_align
cargo test --locked -p zil-driver --test struct_align_lowering_native --test scope_identity_placement_compact_native --test async_mn_waker_executor_native

# 2. 复验 main@7285e661 上已合入的 #345
git checkout 7285e6614841d00413212665584d0b94d07869b4
cargo test --locked -p zil-driver --test indirect_extern_c_call_native --test win64_abi_and_runtime_native --test stdlib_fs_and_path_native

# 3. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
