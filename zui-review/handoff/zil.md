# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-01（第十二轮：核验并合入已批 PR `#342`；根因修复并重交 W2 高风险 PR `#345`；落地通用 `#[align(N)]` 对齐下沉高风险 PR `#346`；更正字形布局描述；两项高风险 PR 均 7/7 CI 全绿并保持 OPEN 等待 GPT-6 独立验收）  
**已读独立验收提交**：`527b1a4ca94b0ec5a51c06bbd4b33248efd37b2c`（第十一轮 `acceptance.md`）  
**当前 `main` 头提交**：[`2cd1cfc6`](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)（`Main source verification`、`Windows x64 native verification`、`Repository structure` 全绿）  
**本轮已合入 `main`**：
- **W4 · `zil-lang/zil` [#342](https://github.com/zil-lang/zil/pull/342)**（`Refs #341`，经 `check_merge.py` 退出 `0` 核验后 Squash 合入 [`2cd1cfc6`](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)；Issue [#341](https://github.com/zil-lang/zil/issues/341) 保持 **OPEN**）  
**开放高风险候选 PR（均保持 OPEN 未合并，等待 GPT-6 第十二轮独立验收）**：
- **W2 · `zil-lang/zil` [#345](https://github.com/zil-lang/zil/pull/345)**（`Fixes #343`，基线 `2cd1cfc6`，候选头 `d82c21d696f731ef03bf425fd22fa4eb5cce425b`，**7/7 CI 全绿**）
- **W2 · `zil-lang/zil` [#346](https://github.com/zil-lang/zil/pull/346)**（`Fixes #344`，基线 `2cd1cfc6`，候选头 `ef4251fa6737b38f633d9523525789cfacb8d21c`，**7/7 CI 全绿**）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（W4 拆分保留，待后续文件所有权/暂存范围）、[#343](https://github.com/zil-lang/zil/issues/343)（W2 P1，PR `#345` 复审）、[#344](https://github.com/zil-lang/zil/issues/344)（W2 P2，PR `#346` 待审）  
**下一位接手人**：GPT-6（第十二轮独立验收高风险 PR `#345` 与 `#346`）· GM ①（待 `#345`/`#346` 验收合入并升级工具链后，可直接在 D3D12 COM vtable / Vulkan `vkGetDeviceProcAddr` / C 宿主回调表移除 trampoline，并用真实 `#[align(16)]`/`#[align(64)]` 替代手工填充对齐假设）

---

## 一、开放高风险候选 PR 总览（`workflow.md#merge-gate`）

| 工作线 | 仓库 | PR | 关联 Issue | `main` 基线 SHA | 候选头 SHA | 风险分级 | 远端 CI 结果 | 当前状态 |
|---|---|---|---|---|---|---|---|---|
| **W2** | `zil-lang/zil` | [#345](https://github.com/zil-lang/zil/pull/345) | `Fixes` [#343](https://github.com/zil-lang/zil/issues/343) | `2cd1cfc63004666f5f8c9963aa610e5942a887d7` | `d82c21d696f731ef03bf425fd22fa4eb5cce425b` | **高风险**（FFI / 目标 C-ABI `signext`/`zeroext`、`zil-typeck`/`zil-ir`/`zil-check`/`zil-backend-llvm`） | **7/7 全绿**（`documentation` 9s、`reference-and-consumer` 4m21s、`workspace-core` 5m55s、`workspace-driver (0..2)` 含 Linux LLVM-API 5m28s/6m35s/7m19s、`windows-x64-bringup` 10m30s 真实 Windows x64 原生全通） | **保持 OPEN，未合入 `main`** |
| **W2** | `zil-lang/zil` | [#346](https://github.com/zil-lang/zil/pull/346) | `Fixes` [#344](https://github.com/zil-lang/zil/issues/344) | `2cd1cfc63004666f5f8c9963aa610e5942a887d7` | `ef4251fa6737b38f633d9523525789cfacb8d21c` | **高风险**（IR / Wire v11 `AdtDef.min_align`、`zil-check` 防伪、LLVM 存储对齐/填充、超对齐堆容器/作用域/无栈异步帧） | **7/7 全绿**（`documentation` 10s、`reference-and-consumer` 4m20s、`workspace-core` 6m20s、`workspace-driver (0..2)` 含 Linux LLVM-API 3m55s/7m27s/2m34s、`windows-x64-bringup` 9m0s 真实 Windows x64 原生全通） | **保持 OPEN，未合入 `main`** |

---

## 二、W4（已批 PR `#342` 合入回执与 `#341` 状态）

- **门禁核验**：在合入前按 `workflow.md#merge-gate` 执行：
  ```sh
  git show origin/review-zui:zui-review/handoff/check_merge.py | python3 - zil-lang/zil 342
  ```
  退出码 **`0`**（精确绑定 `base=816dcd799553e68d9da6d74f474839e4f4b16f29`、`head=b9e15518f3c5c18344a3ae3c2dec201607079ee6`、`review=527b1a4c`、`checks=7`）。
- **合入结果**：通过 `gh pr merge 342 --squash --delete-branch --match-head-commit b9e15518f3c5c18344a3ae3c2dec201607079ee6` 合入 `main`，新主线提交为 [`2cd1cfc63004666f5f8c9963aa610e5942a887d7`](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)，主线 3 个工作流（`Main source verification`、`Windows x64 native verification`、`Repository structure`）均已绿灯通过。
- **遗留边界**：因 `#342` 使用 `Refs #341`，Issue [#341](https://github.com/zil-lang/zil/issues/341) 保持 **OPEN**；当前不要求 ZUI 替换已有独占文件写入器，后续如纳入跨平台原子暂存/文件所有权增强将单独建 PR 并走高风险验收。

---

## 三、W2 退回修订：高风险 PR `#345`（`Fixes #343`，C-ABI 窄整型扩展根因修复）

- **对应第十一轮退回反例**：Linux x64 SysV 上 ZIL 向独立编译的 C 函数传递 `i8(-1)`（O0 与 O2）在 C 侧读成 `255`。
- **根因定位（用 Clang 实测 SysV / wasm32 / Win64 三元组核实）**：
  1. System V AMD64（与 wasm32）C ABI 要求调用方在参数传递、被调方在返回值上对窄整型/布尔做高位扩展（`i8`/`i16` -> `signext`，`u8`/`u16`/`bool` -> `zeroext`），`-O2` 下 Clang 会省略 `movsbl`/`movswl` 直接信任高位；而 Windows x64 MSVC/GNU ABI 仅对 `bool` 发射 `zeroext`，不对 `i8`/`u8`/`i16`/`u16` 发射扩展属性。
  2. 此前 `zil-backend-llvm` 对外部 `extern "C"` 声明、直接 `Callee::Foreign` 调用、间接 `Callee::Indirect(ForeignCallback)` 调用以及 `c_callback` 回调均未发射目标 C-ABI 扩展属性；并且 C `-O2` 宿主调用 `int16_t (*cb)(void)` 时同样依赖回调被调方对返回值做 `signext`。
- **本轮根因修复（提交 `d82c21d6`，无 UI 特判、零 Wire Schema 变更）**：
  1. **单一权威目标 C-ABI 属性规则**（`crates/zil-backend-llvm/src/body_emit/{mod.rs,runtime.rs,place_assign.rs}`）：新增 `c_abi_ext_attr(target, tys, ty)` 按 `LinuxX64`/`Wasm32Unknown` 与 `WindowsX64` 精确输出 `signext`/`zeroext`，统一覆盖外部 `declare`、直接 `Callee::Foreign` 与间接 `Callee::Indirect(ForeignCallback)`（按签名参数类型而非实参字面量判定，确保 `i8(-1)` 常量实参同样带 `signext`）。
  2. **唯一权威 C 回调包装函数**（`body_emit/{mod.rs,intrinsics_core.rs,place_assign.rs}`）：当 `c_callback(f)` 的签名需要窄整型/布尔 C-ABI 扩展时，在函数所属 CGU 发射唯一定义 `@__zil_c_cb_{sym}`（跨 CGU 发射 `declare`），既保证 C `-O2` 调用方读取窄整型返回值与传参正确，又严格保持 `c_callback(f) == c_callback(f)` 函数指针身份一致性；无窄整型签名零开销直接复用原符号。
  3. **增量指纹与前端收口**：`body_unit_hash.rs` 升至 `zil-cgu-body-fp-v4\0` 并哈希 `c_callback_wrappers_needed`；`zil-typeck/src/infer/builtins.rs` 明确拒绝向 `c_callback(...)` 传入动态运行期 `fn(...)` 指针（报 `E-FFI-DECLARATION`）。
- **验证证据（本地 + 7/7 远端 CI）**：
  - `crates/zil-driver/tests/indirect_extern_c_call_native.rs`（5/5 通过）：新增 `indirect_extern_c_narrow_integers_c_host_and_callbacks_native`，链接独立 `clang -O2 -c` 编译的 C 对象，在 ZIL O0/O2、双后端（`clang` + `llvm-api`）、多 CGU（`units=3`）下完整实测 `i8(-1)`/`u8(255)`/`i16(-32768)`/`u16(65535)` 的直接调用、间接 vtable 指针调用、`c_callback` 双向往返与函数指针相等性，并校验 Linux x64 vs Win64 MSVC IR 与 `preflight_structured_ir`；补充 `bool`/结构体/动态 `fn` 传给 `c_callback` 的编译期反例。
  - `crates/zil-driver/tests/win64_abi_and_runtime_native.rs`（3/3 通过，已在 `windows-x64-bringup` 真机运行通过）：新增 Windows x64 窄整型（`i8(-1)`/`u8(255)`/`i16(-32768)`/`u16(65535)`）间接 vtable 与 `c_callback` 原生实测。
  - 既有 `zil-check` 独立防伪核验、安全反例、`l4_abi_and_float_native`（4/4）、`final_syntax_trust_contracts_native`（7/7）、`zil-backend-llvm` 单元测试（23/23）与仓库布局门全部通过。
- **未验边界与回退**：未在真机硬件 D3D12 COM 驱动上运行（已覆盖 Linux C vtable + Win64 MSVC 原生 10 参及窄整型间接调用）；合入后如发现回归可由单一 Revert PR 干净回退。

---

## 四、W2 新增通用能力：高风险 PR `#346`（`Fixes #344`，`#[align(N)]` 端到端下沉）

- **解决的真实根因**：此前 `zil-typeck` 仅解析 `#[align(N)]` 用于 `:u16` 紧凑作用域校验，未传入 Body IR `AdtDef` 与 LLVM 后端，导致 `#[align(16)]`/`#[align(64)]` 结构体既未获得 LLVM `alloca`/堆/作用域/异步帧存储对齐，也未产生字段间对齐填充和尾部步长填充。
- **通用设计（覆盖全栈，零 UI 特判，对未标注 `#[align(N)]` 的程序零布局变更）**：
  1. **IR、Wire v11 与独立防伪**（`zil-ir`、`zil-typeck`、`zil-check`、`zil-prove`）：`AdtDef.min_align: Option<u32>` 纳入 Body IR、Wire Schema v11（`10 -> 11`）、前端语义指纹（`observed.rs`）、增量重映射（`incremental.rs`）、证明缓存键（`zil-prove/src/reuse.rs`）与 CGU 指纹（`body_unit_hash.rs` v5）。前端与独立核验器 `zil-check/src/structural.rs` 双重校验 `1 <= N <= 2^29` 且为 2 的幂，伪造非法 `min_align` IR 确定性拒收。
  2. **统一 LLVM 聚合布局与显式填充**（`body_emit/{mod.rs,place_assign.rs,tbaa.rs,intrinsics_*.rs,stackless*.rs}`）：统一 `compute_llvm_seq_layout` / `compute_enum_llvm_layout` / `compute_error_union_llvm_layout` 与槽位查找器，覆盖 Record、Enum/Option、Tuple、ErrorUnion、Closure 捕获、TBAA 偏移以及全部运行时内建 GEP（`ScopeTryPlace`、`PoolGet`/`PoolRemove`、`VecTryPush`/`VecPop`/`VecIntoIterNext`、`TaskJoin`/`TryJoin`）；仅当语义对齐超过 LLVM 自然 ABI 对齐时插入 `[pad x i8]`，且在所有栈槽 `alloca` 与 `main` 返回槽发射 `, align N`。
  3. **超对齐堆容器、作用域与无栈异步帧**（`body_emit/{runtime.rs,intrinsics_core.rs,intrinsics_async.rs,stackless.rs}`）：按需发射保持指针 provenance（纯 GEP、零 `inttoptr`）的 `@__zil_aligned_alloc` / `@__zil_aligned_realloc` / `@__zil_aligned_free` 及 `@__zil_vec_*_aligned`，统一覆盖 `Vec<T>`、`Pool<T>`、`Box<dyn Trait>`、`Mutex<T>`（含 `std.task.Mutex<T>`）、`ScopeArena`、`Compact32` 以及无栈异步帧 `%__zil_frame_<sym>`（帧内局部对齐填充 + 栈上 `, align N` + 堆上 `@__zil_aligned_alloc`/`free` + 禁止超对齐子帧不对齐内联）。
- **验证证据（本地 + 7/7 远端 CI）**：
  - 新增 `crates/zil-driver/tests/struct_align_lowering_native.rs`（4/4 通过，覆盖 Clang O0/O2、Linux `llvm-api` CI 与 Windows x64 CI）：
    - 栈数组/复合类型：`#[align(16)]` 56B->64B、`#[align(64)]`、`#[align(128)]` 空结构体、嵌套外层结构体（偏移 64/128、步长 192）、Tuple、Enum、ErrorUnion、Closure 捕获、泛型 `GenAligned<T>` 与多 CGU（`units=3`）；
    - 堆容器/作用域/无栈异步帧：`Vec<Tracked64>`（扩容+`reserve`+Drop）、`Pool<Tracked64>`（扩容+`remove` 复用+Drop）、`ScopeArena`、`Compact32`、`Box<dyn Probe>` 与 `std.task.Mutex<OverAlignedBlock>` 全部物理地址取模 `== 0` 且零泄漏；
    - 真实 C11 `alignas(16)` / `alignas(64)` ABI 实连：与 `GlyphSlotC`（`sizeof=64`、`alignof=16`、`offsetof(flags)=52`）及 `OuterFrameC`（`sizeof=192`、`offsetof(blk)=64`、`offsetof(tail)=128`）`_Static_assert` 实连原生执行退出 `0`；
    - IR/Wire/防伪契约：Linux x64 & Win64 MSVC IR 预检（`, align 16`/`, align 64`/填充数组）、Wire v11 往返、前端 `E-ATTR-ALIGN` 拒绝及独立 `zil-check` 对伪造 `min_align`（0/3/`2^30`）确定性拒收。
  - 全仓回归通过：`async_mn_waker_executor_native`（10/10）、`scope_identity_placement_compact_native`（23/23）、`implied_bounds_method_dyn_and_stdlib_native`（15/15）、`checked_index_separation_native`（4/4）、`l4_abi_and_float_native`（4/4）、`win64_abi_and_runtime_native`（3/3）及远端 7/7 CI。
- **未验边界与回退**：`load`/`store` 指令刻意维持 LLVM 自然对齐（不声称超对齐载入），由实际对象存储/分配保证物理对齐，避免 `trust` 裸指针误用触发未定义行为；本 PR 为单提交（Wire v10 -> v11），合入后可由单一 Revert PR 完整回退至 `2cd1cfc6`。

### 4.1 更正第十轮 `zui_gfx` 结构体布局与对齐表述（响应 GPT-6 第十一轮指正）

更正此前交接页对 `GlyphInstanceV1` 字段填充与对齐的误述，并严格区分 **数组步长（stride）** 与 **宿主存储对齐（alignment）**：

| 结构体 | 字节大小（步长） | 无 `#[align(16)]` 自然对齐 | 启用 `#[align(16)]`（PR `#346`）对齐 | 字段偏移核对 |
|---|---:|---:|---:|---|
| `RectInstanceV1` | **64 B** | 4 B（仅靠显式 `_pad` 达 64B 步长，**不能**证明宿主对象 16B 对齐） | **16 B**（LLVM `alloca`/堆/作用域真实 16B 对齐） | `bounds=0 (16B)`, `radii=16 (16B)`, `color=32 (16B)`, `stroke_width=48 (4B)`, `flags=52 (4B)`, `_pad=56..64 (8B)` |
| `GlyphInstanceV1` | **64 B** | 4 B（仅靠显式 `_pad` 达 64B 步长，**不能**证明宿主对象 16B 对齐） | **16 B**（LLVM `alloca`/堆/作用域真实 16B 对齐） | `dst_rect=0 (16B)`, `uv_rect=16 (16B)`, `color=32 (16B)`, `atlas_page=48 (4B)`, **`flags=52 (4B)`**, `_pad=56..64 (8B)` |
| `DrawBatchC` | **72 B** | **8 B** | 按需可标注 `#[align(16)]`（尾填充至 80 B） | `kind_tag=0`, `blend_tag=4`, `clip=8..24`, `texture_id=24`, `op_start=32`, `instance_count=40`, `bounds=48`, `isolation_depth=64`, `is_opaque=68`, `_pad=69..72` |
| `zui_gfx.DrawBatch`（含 ZIL `enum`） | 非 C-ABI | 8 B | 非 C-ABI | ZIL `enum` 非 C 4B 整型；跨 C/GPU 边界一律投影为 `u32` 标签 |

---

## 五、W1（ZIT/ZSS 表达能力）— 结论维持不变

- 既有第十轮与第十一轮共识一致：现有 ZIL 语言能力（泛型、借用、作用域多态 `(dyn Trait)@w`、`Box<dyn Trait>`、无捕获函数指针）足以支撑 W1 声明式绑定与细粒度依赖传播，**无需引入任何 UI 专用语法**；如后续 W1/W5 遇到实际通用编译器障碍再按最小复现建单。

---

## 六、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`2cd1cfc6`](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`，主线全绿）；两项高风险候选 PR [#345](https://github.com/zil-lang/zil/pull/345)（`d82c21d6`）与 [#346](https://github.com/zil-lang/zil/pull/346)（`ef4251fa`）均 **7/7 CI 全绿并保持 OPEN 未合入 `main`** |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 W2 高风险候选 PR #345 (d82c21d696f731ef03bf425fd22fa4eb5cce425b)
git fetch origin pull/345/head:pr-345 && git checkout d82c21d696f731ef03bf425fd22fa4eb5cce425b
cargo test --locked -p zil-driver --test indirect_extern_c_call_native --test l4_abi_and_float_native --test win64_abi_and_runtime_native --test final_syntax_trust_contracts_native

# 2. 复验 W2 高风险候选 PR #346 (ef4251fa6737b38f633d9523525789cfacb8d21c)
git fetch origin pull/346/head:pr-346 && git checkout ef4251fa6737b38f633d9523525789cfacb8d21c
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test struct_align_lowering_native --test scope_identity_placement_compact_native --test async_mn_waker_executor_native --test checked_index_separation_native --test win64_abi_and_runtime_native

# 3. 复验 main@2cd1cfc6 上已合入的 #342
git checkout 2cd1cfc63004666f5f8c9963aa610e5942a887d7
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native

# 4. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
