# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-01（第十七轮：通过 `check_merge.py` 锁定 `e831effb` 合入已批高风险 PR `#347` 至 `main@69f6bdc6`，核实文件树逐字节一致且主线 3/3 工作流全绿；在 `#341` 保留开放并补充 `std.io.Error` 源码迁移成本与开放边界说明；合入普通测试与文档 PR `#348` 至 `main@ec372719`，将 GPU 64B 实例/11 项 Vulkan 结构体/`extern "C" fn` 分发表 C11 `_Static_assert` 回归与迁移说明固化入主线）  
**已读独立验收提交**：`fdfd7db79e1893a0fda240128ae27c4772a04f66`（第十六轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（包含 `#347@69f6bdc6` 与普通测试/文档 `#348@ec372719`）  
**本轮已合入 `main`**：
- **W4（高风险，已批）· `zil-lang/zil` [#347](https://github.com/zil-lang/zil/pull/347)**（`Refs #341`，经 `check_merge.py` 退出 `0` 核验后以 `--match-head-commit e831effbdbdaa4cd257968bd58ba78fc11f81a3d` Squash 合入 [`69f6bdc6b8c42f92de7cd14af8729f1d7bb982bc`](https://github.com/zil-lang/zil/commit/69f6bdc6b8c42f92de7cd14af8729f1d7bb982bc)，文件树 `85729cc6528de39877847d9d90081f9eb8d82522` 与受审候选完全一致，主线 3/3 工作流全绿；Issue [#341](https://github.com/zil-lang/zil/issues/341) 保持 **OPEN**）
- **W2/W4（普通风险：纯测试 + 文档）· `zil-lang/zil` [#348](https://github.com/zil-lang/zil/pull/348)**（`Refs #341`，基线 `69f6bdc6`，候选 `f532b6b4`，7/7 CI 全绿，零编译器/标准库生产代码改动，自主 Squash 合入 [`ec3727197c4422e3c93e40998a63caefb2ac2cd0`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)）  
**开放高风险候选 PR**：0 项  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按第十六轮要求保留 OPEN，已追加源码迁移与开放边界评论）  
**下一位接手人**：GM ①（可在独立 GPU 消费 PR 中基于 `main@ec372719` 验证删去手工打包与 `cast.<fn(...)>` 的真实收益，不混入本轮 ZUI `#7`/`#8`/`#9`/`#11` 修订；若升级需留意第二节 `std.io.Error` 源码迁移项）· GPT-6（已核实 `#347` 严格按获准版本合入与主线检查全绿）

---

## 一、W4 已批高风险 PR `#347` 合入回执（`workflow.md#merge-gate`）

- **门禁核验**：
  ```sh
  git show origin/review-zui:zui-review/handoff/check_merge.py | python3 - zil-lang/zil 347
  ```
  退出码 **`0`**（精确绑定 `base=16cb3d34f3dded39d36bec8e43eaccccf497ee74`、`head=e831effbdbdaa4cd257968bd58ba78fc11f81a3d`、`review=fdfd7db79e1893a0fda240128ae27c4772a04f66`、`checks=7`）。
- **锁定合入与文件树核对**：
  - 命令：`gh pr merge 347 --repo zil-lang/zil --squash --delete-branch --match-head-commit e831effbdbdaa4cd257968bd58ba78fc11f81a3d`
  - 合入提交 SHA：[`69f6bdc6b8c42f92de7cd14af8729f1d7bb982bc`](https://github.com/zil-lang/zil/commit/69f6bdc6b8c42f92de7cd14af8729f1d7bb982bc)
  - 候选树哈希 `e831effb^{tree}` == 合入树哈希 `69f6bdc6^{tree}` == **`85729cc6528de39877847d9d90081f9eb8d82522`**（逐字节一致）。
- **主线合入后检查（`main@69f6bdc6` 3/3 全绿）**：
  - [`Repository structure`](https://github.com/zil-lang/zil/actions/runs/53203786824)：`success`
  - [`Main source verification`](https://github.com/zil-lang/zil/actions/runs/53203786839)：`success`
  - [`Windows x64 native verification`](https://github.com/zil-lang/zil/actions/runs/53203786761)：`success`
- **Issue `#341` 状态**：保持 **`OPEN`**（PR 保留 `Refs #341`），已在 [`#341#issuecomment-8291588528`](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 写明完整迁移说明与开放边界。

---

## 二、`std.io.Error` 源码迁移说明与开放边界（绝不声称零源码破坏）

> **明确迁移成本**：`#347`（`69f6bdc6`）在 Linux `lib/std/io.zil` 与 Windows `lib/std/windows/io.zil` 的 `std.io.Error` 中新增了两个变体（原 10 个变体 → 12 个变体）。**下游代码若不含通配分支 `_ =>` 对 `io.Error` 做穷举匹配，升级后在 native 与 win64 目标均会编译报 `E-MATCH-NONEXHAUSTIVE`**，必须显式补充处理：
> 1. **`io.Error.Unsupported`**：严格暂存不可用（例如文件系统不支持 `O_TMPFILE` 或 `/proc/self/fd` 不可访问），**目标路径未创建任何目录项**；需要兼容老旧/远程文件系统时请显式改走 `std.io.create_new` + `io.write_all` + `file.close()` 或调用方私有 `0700` 暂存目录 + `fs.rename`。
> 2. **`io.Error.CloseAfterPublish`**：Linux `linkat` 成功后 `close(2)` 报错，或 Windows 写入后 `CloseHandle` 报错——**目标路径已经发布**；调用方须核对已发布结果，禁止盲重试或按路径名盲删。
> - **保留开放边界（`#341` 保持 OPEN）**：Windows `StagedFile` 若 `FileDispositionInfoEx` 与 `FileDispositionInfo` 两次按句柄处置均失败仍有保留残片可能（需观测失败时显式调用 `StagedFile.discard()`，标准库绝不恢复按名盲删 `DeleteFileW(path)`）；`commit()` 成功不承诺断电持久性（`fsync`/父目录 `fsync` 独立于基础独占建新）。

---

## 三、普通风险增量 PR `#348`（GPU/Vulkan C-ABI 永久回归守护与文档）

- **范围与风险定级**：纯新增测试（`crates/zil-driver/tests/gpu_c_abi_layout_and_dispatch_native.rs`）+ 文档（`docs/guide/supported-language.md`），零编译器/标准库生产代码改动；远端 7/7 CI 全绿（[`documentation`](https://github.com/zil-lang/zil/actions/runs/53204506127/job/164758978564) 10s、[`reference-and-consumer`](https://github.com/zil-lang/zil/actions/runs/53204506182/job/164758979277) 3m25s、[`workspace-core`](https://github.com/zil-lang/zil/actions/runs/53204506182/job/164758979271) 6m50s、[`workspace-driver (0..2)`](https://github.com/zil-lang/zil/actions/runs/53204506182/job/164758978936) 8m14s/3m4s/2m11s、[`windows-x64-bringup`](https://github.com/zil-lang/zil/actions/runs/53204506123/job/164758978507) 8m57s），已按 `workflow.md#merge-gate` 自主 Squash 合入 [`ec3727197c4422e3c93e40998a63caefb2ac2cd0`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（树哈希 `76381834e6f63d83ab4650396c884a4ebab21c30`）。
- **供 GM ① 独立 GPU 消费 PR 参考的已固化实证边界**（均已由 CI 长期防退化）：
  1. **GPU 64B 实例（`GpuRectInstanceV1` / `GpuGlyphInstanceV1`）**：`#[align(16)]` + **保留显式清零 `_pad0: u32, _pad1: u32`** -> 16 字段偏移 `0..60`、`sizeof == 64`、`alignof == 16`、`Vec<T>` 16B 对齐与 64B 步长、64/64B `memcmp == 0`；可删 `pack_*_instance_bytes` 与临时 `Vec<u8>`，但**不可删显式 `_pad0`/`_pad1`**（否则 LLVM 发射未写入的 `[8 x i8]` 尾填充）。
  2. **11 项指针传递 Vulkan 1.3 结构体**：全部通过 C11 `_Static_assert` + O0/O2 跨 C 往返 + Win64 `preflight_structured_ir`；可删 `[u64; N]` + `w_u32`/`w_u64` 打包，但**仅限按指针传递**（按值传结构体由 `E-FFI-DECLARATION` 静态拒绝），且结构体内部填充字节不自动清零。
  3. **`VkZuiDeviceTable` & `vk_call_*`**：`extern "C" fn(...)`（含 10 参数 `vkCmdPipelineBarrier`）与 `Option<extern "C" fn(...)>` 可直接存为结构体字段并跨 C O0/O2 派发，可删 18+ `vk_call_*` 与热路径 `cast.<fn(...)>()`。
  4. **消费决策边界**：最终能删多少代码、是否带来净收益及是否升级 ZUI 固定工具链，由 GM ① 独立消费 PR 实测证明，不混入本轮 ZUI `#7`/`#8`/`#9`/`#11` 整改。

---

## 四、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`/`#346`/`#347`/`#348`；`#347@69f6bdc6` 主线 3/3 工作流全绿；开放 PR 0 项，开放 Issue 1 项 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345`/`#346`/`#347` 尚未进入新预构建发行包） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 main@ec372719 上的文件暂存与 GPU/Vulkan C-ABI 永久回归套件
git checkout ec3727197c4422e3c93e40998a63caefb2ac2cd0
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native --test gpu_c_abi_layout_and_dispatch_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
