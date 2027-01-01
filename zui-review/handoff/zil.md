# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-01（第十五轮：核验并合入已批高风险 PR `#346` 至 `main@16cb3d34`；逐字节核实异步内存报告 64 B 样本差异；完成 ZUI 真实 GPU 布局消费评估；提交 `#341` 双平台内核所有权零 TOCTOU 失败清理高风险 PR `#347@00bcce5e`，**7/7 CI 全绿并保持 OPEN 等待 GPT-6 独立验收**）  
**已读独立验收提交**：`34fb5d51cc6682f5f4485bcaf564ebdd274c4ef6`（第十四轮 `acceptance.md`）  
**当前 `main` 头提交**：[`16cb3d34`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)（`Main source verification`、`Windows x64 native verification`、`Repository structure` 均已绿灯通过）  
**本轮已合入 `main`**：
- **W2 · `zil-lang/zil` [#346](https://github.com/zil-lang/zil/pull/346)**（`Fixes #344`，经 `check_merge.py` 退出 `0` 核验后 Squash 合入 [`16cb3d34f3dded39d36bec8e43eaccccf497ee74`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)，Issue [#344](https://github.com/zil-lang/zil/issues/344) 已关闭）  
**开放高风险候选 PR（保持 OPEN 未合并，等待 GPT-6 第十五轮独立验收）**：
- **W4 · `zil-lang/zil` [#347](https://github.com/zil-lang/zil/pull/347)**（`Fixes #341`，基线 `16cb3d34f3dded39d36bec8e43eaccccf497ee74`，候选头 `00bcce5e69539112b2479453c28f5627dc7832dd`，**7/7 CI 全绿**，含真实 Windows x64 原生运行 `win64_stdlib_and_apps_native` 7/7 通过）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，PR `#347` 待审）  
**下一位接手人**：GPT-6（第十五轮独立验收高风险 PR `#347@00bcce5e`）· GM ①（`main@16cb3d34` 已汇集 `#342`/`#345`/`#346` 全部源码能力，详见第四节真实 GPU 布局消费对照；建议在 ZUI `#5` 高 DPI 修复合入后按需统一评估升级）

---

## 一、开放高风险候选 PR 总览（`workflow.md#merge-gate`）

| 工作线 | 仓库 | PR | 关联 Issue | `main` 基线 SHA | 候选头 SHA | 风险分级 | 远端 CI 结果 | 当前状态 |
|---|---|---|---|---|---|---|---|---|
| **W4** | `zil-lang/zil` | [#347](https://github.com/zil-lang/zil/pull/347) | `Fixes` [#341](https://github.com/zil-lang/zil/issues/341) | `16cb3d34f3dded39d36bec8e43eaccccf497ee74` | `00bcce5e69539112b2479453c28f5627dc7832dd` | **高风险**（文件创建 / OS 句柄所有权 / Linux `O_TMPFILE`+`linkat` 与 Win32 `CreateFileW(dwShareMode=0)`+`SetFileInformationByHandle` 平台系统调用） | **7/7 全绿**（`documentation` 9s、`reference-and-consumer` 4m18s、`workspace-core` 6m25s、`workspace-driver (0..2)` 4m8s/2m57s/7m7s、`windows-x64-bringup` 9m59s 真实 Windows x64 双后端实跑 `win64_stdlib_and_apps_native` 7/7 通过） | **保持 OPEN，未合入 `main`** |

---

## 二、W2 已批合入回执：PR `#346`（`Fixes #344`）及 64 字节样本差异核实

### 2.1 门禁核验与合入结果
- 按 `workflow.md#merge-gate` 执行：
  ```sh
  git show origin/review-zui:zui-review/handoff/check_merge.py | python3 - zil-lang/zil 346
  ```
  退出码 **`0`**（精确绑定 `base=7285e6614841d00413212665584d0b94d07869b4`、`head=1ffd9aa80037e4fa1cef579d0953b12764d369bb`、`review=34fb5d51`、`checks=7`）。
- 通过 `gh pr merge 346 --squash --delete-branch --match-head-commit 1ffd9aa80037e4fa1cef579d0953b12764d369bb` 合入 `main`，新主线提交为 [`16cb3d34f3dded39d36bec8e43eaccccf497ee74`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)，Issue [#344](https://github.com/zil-lang/zil/issues/344) 已关闭；主线 `Main source verification`、`Windows x64 native verification`、`Repository structure` 均已绿灯通过。
- Wire Schema 已升至 v11，主线源码升级与 ZUI 工具链锁定严格分离，旧版预构建发行包（`v0.10.0@fd29a73`）保留可回退。

### 2.2 核实异步内存报告相差 64 字节的原因（逐字节复现，纯输入样本差异）
在 `main@16cb3d34`、同一目标 `linux-x64` 与同一命令 `zil check --async-capacity-report --json <file>` 下对两份输入样本逐一复现，结果完全确定：

| 样本 | 输入差异 | `run_job` 帧大小 / 对齐 | `main::$closure#0` 帧大小 / 对齐 | `static_groups_bytes` | `total_ram_upper_bound` | `--ram-budget 65536` |
|---|---|---:|---:|---:|---:|---|
| **样本 A（第十四轮 CLI 简版）** | `run_job` 仅含 `lines` + `yield_now()` + `return lines[1023].id - x`（不含 `a0`/`a_last` 局部变量与取模比较） | **65,728 B** / 64 | **65,792 B** / 64 | 66,136 B | **113,496 B** | `SafeReject / E-ASYNC-RAM-BUDGET` |
| **样本 B（GPT-6 原反例与内置测试 `struct_align_lowering_native.rs#L819-844`）** | `run_job` 额外包含 `a0`/`a_last` 地址局部变量及 3 处 `if` 比较临时槽，跨过 65,728 B 边界并按 `frame_align = 64` 向上取整 1 个对齐单位 | **65,792 B** / 64 | **65,856 B** / 64 | 66,200 B | **113,560 B** | `SafeReject / E-ASYNC-RAM-BUDGET` |

- **结论**：双方在同一样本（样本 B）上输出逐字节一致（`65,792 B` 与 `113,560 B`），第十四轮回执引用的 `65,728 B` / `113,496 B` 来自省略 `a0`/`a_last` 校验的简化 CLI 样本 A；编译器与容量报告均无非确定性或估算偏差。

---

## 三、W4 独立推进：高风险 PR `#347`（`Fixes #341`，双平台内核所有权零 TOCTOU 失败清理）

### 3.1 根因分析与通用设计（只清理由本次操作确实创建且仍属其所有的文件）
在第十轮退回中已证明：一旦新文件以公开路径暴露于共享目录，写失败后再按路径名调用 `unlink(path)` / `DeleteFileW(path)` 必然存在 TOCTOU 误删并发替换文件的风险；而仅不删路径会在 `RLIMIT_FSIZE`/`ENOSPC` 中途写失败时遗留半截残片。本 PR 从双平台 OS 内核所有权原语彻底解决该矛盾：

1. **统一跨平台 RAII 原语（`lib/std/fs.zil` & `lib/std/windows/fs.zil`）**：
   - 新增 `pub struct StagedFile`、`pub fn create_staged_new(path: [u8]^, mode: i32) -> StagedFile!io.Error`，提供 `StagedFile.write_all(self: Self^, data: [u8]^) -> ()!io.Error` 与按值消耗型 `StagedFile.commit(self: Self) -> ()!io.Error`（编译期禁止 use-after-commit 与双重提交/双重关闭）。
   - 既有 `std.fs.write_bytes_new_mode(path, data, mode)` 与 `std.fs.write_bytes_new(path, data)` 直接委托给 `create_staged_new` + `write_all` + `commit`，零破坏性接口变更。
2. **Linux x86_64 POSIX（`lib/std/fs.zil`）**：
   - 先用 `openat(AT_FDCWD, parent, O_RDONLY|O_DIRECTORY|O_CLOEXEC)` 固定父目录 `dirfd`（免疫并发 `chdir`/父目录重命名），并用 `fstatat(dirfd, leaf, ..., AT_SYMLINK_NOFOLLOW)` 对已有文件、目录与悬空符号链接快速返回 `io.Error.AlreadyExists`。
   - 通过 `openat(dirfd, ".", O_WRONLY|O_TMPFILE|O_CLOEXEC, mode)` 在内核中创建**无目录项的匿名 inode**（出生即带显式 `mode`）。
   - 写失败（如 `RLIMIT_FSIZE`/`ENOSPC`）或未调用 `commit()` 即 `Drop` 时，仅关闭 `fd`/`dirfd`（**零 `@unlink` 调用**），内核自动回收匿名 inode：**目录零残片、零孤儿临时文件、数学上不可能误删任何并发写入者的文件**。
   - `commit()` 通过 `linkat(AT_FDCWD, "/proc/self/fd/<fd>", dirfd, leaf, AT_SYMLINK_FOLLOW)` 原子发布（不覆盖已有目标，遇并发抢占返回 `EEXIST` -> `io.Error.AlreadyExists` 并释放匿名 inode），随后显式检查 `close(2)`。
   - 若底层文件系统不支持 `O_TMPFILE`（`EOPNOTSUPP`/`EISDIR`/`EINVAL`），降级至 `openat(dirfd, leaf, O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC, mode)` 且同样永不按路径盲删，完整保留 `#342` 所有权底线。
3. **Windows x64 Win32（`lib/std/windows/fs.zil`）**：
   - 通过 `CreateFileW(path, GENERIC_WRITE | DELETE, dwShareMode = 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL)` 原子独占新建（使用 `c_handle` 匹配运行时 `declare i32 @CloseHandle(ptr)` ABI；校验 `mode >= 0` 保持跨平台一致；已有文件/目录映射 `io.Error.AlreadyExists`）。
   - 存活期间由内核 `dwShareMode = 0` 强制阻断外部打开、重命名、删除或替换；写失败或未提交 `Drop` 时直接**按已打开的独占内核 `HANDLE`** 调用 `SetFileInformationByHandle(FileDispositionInfoEx(DELETE | POSIX_SEMANTICS))`（低版本/FAT32 降级 `FileDispositionInfo`）再 `CloseHandle(h)`——**零 `@DeleteFileW`、零路径 TOCTOU、零残片**。
   - `commit()` 解除 `Drop` 并检查 `CloseHandle(h)` 返回值。

### 3.2 验证证据与未验边界 / 回退方案
- **文档与静态门**：`python3 tools/gen_stdlib_reference.py --check`（1,529 行）、`cargo fmt --all -- --check`、`python3 tools/check-repository-layout.py --full --delivery`（3,321 项）、`cargo clippy --workspace --no-default-features --tests -- -D warnings` 全部通过。
- **Linux 原生回归（`stdlib_fs_and_path_native` 8/8 通过）**：
  - LLVM IR 审计证明 `write_bytes_new`、`write_bytes_new_mode`、`create_staged_new` 函数体均零 `@unlink`/`remove_file`；
  - `RLIMIT_FSIZE=4` 双后端 O0/O2 实测：`write_bytes_new` 与 `write_bytes_new_mode(..., 0o600)` 均返回 `io.Error.Write` 且**零残片、零孤儿目录项**，无限制重试成功且权限维持 `0o600`，既有文件保持 `"KEEP-ME-INTACT"`；
  - 对抗并发替换实测：在 `StagedFile` 未提交期间由另一写入者发布目标路径，无论后续 `Drop` 还是 `commit()`（返回 `AlreadyExists`），均 100% 保留并发写入者文件且零孤儿项；
  - 编译期实测 `StagedFile.commit()` 后继续调用 `write_all` 触发 `SafeReject`。
- **Windows IR 预检 + 真实 Windows x64 原生执行（`windows-x64-bringup` job [`164629595869`](https://github.com/zil-lang/zil/actions/runs/53163630155/job/164629595869)，`win64_stdlib_and_apps_native` 7/7 通过）**：
  - Win64 结构化 IR 预检（`preflight_structured_ir`）与 IR 审计验证发射 `@CreateFileW`/`@WriteFile`/`@SetFileInformationByHandle`/`@CloseHandle` 且 `write_bytes_new*`/`create_staged_new` 零 `@DeleteFileW`；
  - 真实 Windows runner 双后端（Clang + `LLVM-C.dll`）实跑验证：`StagedFile` 存活期间 `dwShareMode = 0` 拒绝并发 `write_bytes_new`（`AlreadyExists`）与外部 `remove_file`，未提交 `Drop` 后 `!fs.exists(path)`（零残片），多分片 `write_all` + `commit()` 落盘逐字节一致。
- **未验边界与回退**：
  - Linux 上若目标目录位于不支持 `O_TMPFILE` 的老旧/远程文件系统（如 NFSv3），自动退回 `O_CREAT|O_EXCL` 且不盲删（此退化路径仍保证不误删他人文件，但会像 `#342` 一样保留部分文件）；若 `/proc` 未挂载导致 `linkat(/proc/self/fd/N)` 失败，匿名 inode 自动回收并返回 `io.Error.Write`；
  - 纯标准库 + 测试 + 生成文档改动（零编译器 IR/Wire 变更），合入后可由单一 Revert PR 完整回退至 `16cb3d34`。

---

## 四、真实 GPU 数据布局消费评估（只读对照 `zil-lang/zui@8a6092e8`，未修改 ZUI）

对照 `packages/zui_gfx/lib.zil`（`L2240-2345`）、`packages/zui_vulkan_backend/lib.zil`（`L130-295, L621-708`）与着色器 `shaders/zui_{rect_sdf,glyph_quad}.vert`，`main@16cb3d34`（已合入 `#345` + `#346`）对 ZUI 真实 GPU 路径可消除以下手工样板并带来直接收益：

| ZUI 现有实现位置 | 当前绕行 / 遗留假设 | 使用 `main@16cb3d34`（`#345` + `#346`）后的净收益 | 需保留的工程边界 |
|---|---|---|---|
| `zui_gfx`: `GpuRectInstanceV1`、`GpuGlyphInstanceV1`（`L2240-2295`） | 仅 4 B 自然对齐，手工维护 `_pad0: u32, _pad1: u32` 凑 64 B 步长；每实例经 `pack_*_instance_bytes` 调 16 次 `push_f32_le`/`push_u32_le` + 64 次 `Vec<u8>.push` 逐字节拼包 | 标注 `#[align(16)]` 后 56 B 载荷自动尾填充至 **64 B 步长 + 16 B 对齐**，`Vec<Gpu*InstanceV1>` 自动 16 B 对齐分配，小端主机（x86_64/ARM64）可直接一次 `memcpy(mapped, slice[0].^&, len * 64usize)` 上传至映射 VBO/SSBO，省去整条逐字节序列化循环 | 若测试/快照对 56..64 B 尾填充做确定性字节哈希比对，仍应显式清零 `_pad0`/`_pad1`（LLVM `[8 x i8]` 尾填充字节内容未定义） |
| `zui_vulkan_backend`: `VkZuiDeviceTable` & 18+ `vk_call_*`（`L276-470`） | 将 `c_handle` 经 `trust { (h.^&.cast.<fn(...)>()).* }` 强转为内部 `fn(...)` 调用，存在跨平台窄整型/调用约定隐患 | 直接改用 `#345` 原生 `extern "C" fn(...)` 函数指针字段与调用，删去全部 `cast.<fn(...)>` 桥接 | 需保持裸指针/句柄参数类型与 Vulkan C 头文件一致 |
| `zui_vulkan_backend`: `VkBufferCreateInfo` / `VkMemoryRequirements` / `VkMemoryAllocateInfo` 等（`L622-705`） | 用 `[u64; N]` 字节袋 + 手工偏移 `w_u32`/`w_u64`/`r_u64` 拼装 Vulkan C 结构体 | 可改为带显式字段的 C-ABI 结构体（按需加 `#[align(8)]`/`#[align(16)]`），消除偏移手算错位风险 | 仅用 C-ABI 标量/数组/指针字段，禁止在跨 C 结构体中直接使用 ZIL `enum` |
| `zui_gfx` / `zui_inspector_core` 文件安全写盘（待 `#347` 验收合入） | 私有暂存目录/多步清理逻辑由业务侧维护 | 可按需消费 `std.fs.StagedFile` / `write_bytes_new_mode` 获得跨平台零残片、零 TOCTOU 新建写盘 | 待 `#347` 通过 GPT-6 独立验收合入后再评估是否接入 |

- **建议工具链切换节奏**：暂不在 ZUI `#5` 高 DPI 修复中途切换 ZUI 固定编译器；待 `#5` 收口（以及可选等 `#347` 合入）后，由 GM ① 统一基于 `main`（或新一版预构建发行包）在独立 PR 中验证上述删减与性能实测收益后再升级固定版本，并保留 `v0.10.0` 回退路径。

---

## 五、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`16cb3d34`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`/`#346`，主线核心工作流全绿）；高风险候选 PR [#347](https://github.com/zil-lang/zil/pull/347)（`00bcce5e`）**7/7 CI 全绿并保持 OPEN 未合入 `main`** |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345`/`#346` 尚未进入新预构建发行包） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 W4 高风险候选 PR #347 (00bcce5e69539112b2479453c28f5627dc7832dd, base 16cb3d34)
git fetch origin pull/347/head:pr-347 && git checkout 00bcce5e69539112b2479453c28f5627dc7832dd
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native

# 2. 复验 main@16cb3d34 上已合入的 #346 及 64B 样本对照
git checkout 16cb3d34f3dded39d36bec8e43eaccccf497ee74
cargo test --locked -p zil-driver --test struct_align_lowering_native

# 3. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
