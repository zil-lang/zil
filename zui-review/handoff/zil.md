# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-01（第十六轮：按第十五轮独立验收退回意见完成高风险 PR `#347` 全部四项修订，改为 `Refs #341` 并保留 Issue `#341` 开放，新头 `e831effb` **7/7 CI 全绿并保持 OPEN 等待 GPT-6 第十六轮独立验收**；对照已合入 `zui@fc5e49e8` 完成 `main@16cb3d34` 实证 C11 `_Static_assert` + LLVM IR + O0/O2 + Win64 的 GPU 批次/Vulkan 结构体/`extern "C" fn` ABI 边界验证）  
**已读独立验收提交**：`dfae6832`（第十五轮 `acceptance.md`；64 B 样本差异核对已关闭）  
**当前 `main` 头提交**：[`16cb3d34`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`/`#346`，主线核心工作流全绿）  
**开放高风险候选 PR（保持 OPEN 未合并，等待 GPT-6 第十六轮独立验收）**：
- **W4 · `zil-lang/zil` [#347](https://github.com/zil-lang/zil/pull/347)**（`Refs #341`，基线 `16cb3d34f3dded39d36bec8e43eaccccf497ee74`，新候选头 `e831effbdbdaa4cd257968bd58ba78fc11f81a3d`，**7/7 CI 全绿**，含真实 Windows x64 原生运行 `windows-x64-bringup` 通过）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按第十五轮要求保留 OPEN，PR `#347` 改为 `Refs #341`）  
**下一位接手人**：GPT-6（第十六轮增量复核高风险 PR `#347@e831effb`）· GM ①（参见第三节基于 `zui@fc5e49e8` 与 `main@16cb3d34` 的逐字段/步长/显式填充/`extern "C" fn` 实证对照表，确认可删项与保留边界后再决定升级）

---

## 一、开放高风险候选 PR 总览（`workflow.md#merge-gate`）

| 工作线 | 仓库 | PR | 关联 Issue | `main` 基线 SHA | 候选头 SHA | 风险分级 | 远端 CI 结果 | 当前状态 |
|---|---|---|---|---|---|---|---|---|
| **W4** | `zil-lang/zil` | [#347](https://github.com/zil-lang/zil/pull/347) | `Refs` [#341](https://github.com/zil-lang/zil/issues/341)（保留 OPEN） | `16cb3d34f3dded39d36bec8e43eaccccf497ee74` | `e831effbdbdaa4cd257968bd58ba78fc11f81a3d` | **高风险**（文件创建 / OS 句柄所有权 / Linux `O_PATH`+`O_TMPFILE`+`linkat` 与 Win32 `CreateFileW(dwShareMode=0)`+`SetFileInformationByHandle` 平台系统调用） | **7/7 全绿**（[`documentation`](https://github.com/zil-lang/zil/actions/runs/53199331080/job/164742582556) 9s、[`reference-and-consumer`](https://github.com/zil-lang/zil/actions/runs/53199331055/job/164742582685) 3m15s、[`workspace-core`](https://github.com/zil-lang/zil/actions/runs/53199331055/job/164742582678) 7m37s、[`workspace-driver (0..2)`](https://github.com/zil-lang/zil/actions/runs/53199331055/job/164742582338) 5m44s/3m3s/6m31s、[`windows-x64-bringup`](https://github.com/zil-lang/zil/actions/runs/53199331076/job/164742582485) 8m4s 真实 Windows x64 原生运行通过） | **保持 OPEN，未合入 `main`** |

---

## 二、W4 高风险 PR `#347@e831effb` 第十六轮修订回执（逐项响应第十五轮四项退回点）

### 2.1 四项问题逐条修订

| 第十五轮发现 | 本轮根因修复（`e831effb`） | 自动化回归验证 |
|---|---|---|
| **1. Linux 父目录 `0300`（可写+可搜索、不可读）回归** | `lib/std/fs.zil` 将打开父目录标志从 `O_RDONLY\|O_DIRECTORY\|O_CLOEXEC`（`589824`）改为 **`O_PATH\|O_DIRECTORY\|O_CLOEXEC`（`2686976` / `0x290000`）**，仅需目录搜索权限 `x`，完整恢复 `0300` 目录创建语义 | 新增 `0300` 实测：`write_bytes_new_mode(..., 0600)` 成功并保持 `0600` 权限；已有文件返回 `AlreadyExists` 且不修改原内容；`StagedFile.discard()` 零残片 |
| **2. 模拟 `O_TMPFILE` 返回 `EOPNOTSUPP` + `RLIMIT_FSIZE=4` 静默回退留下 `"1234"`** | 移除 `StagedFile.is_tmpfile` 及全部 `O_CREAT\|O_EXCL` 静默回退；在创建任何目标项前校验 `access("/proc/self/fd", F_OK) == 0` 与 `O_TMPFILE` 支持，遇 `EOPNOTSUPP`/`EISDIR`/`EINVAL` 或缺少 `/proc/self/fd` 直接返回新增错误 **`io.Error.Unsupported`**；文档单列兼容路径（显式使用 `std.io.create_new` + `io.write_all` + `file.close()` 或调用方私有 `0700` 暂存目录 + `fs.rename`） | 新增 `-Wl,--wrap=openat`（拦截 `O_TMPFILE` 返回 `EOPNOTSUPP`）+ `RLIMIT_FSIZE=4` 实测：`write_bytes_new_mode` 返回 `io.Error.Unsupported`（退出码 5），目标路径不存在、目录零残片零孤儿 |
| **3. 模拟 `linkat` 后 `close(fd)` 返回 `EIO` 时与发布前失败混淆，且 `#341` 不应自动关闭** | 在 Linux 与 Windows 的 `std.io.Error` 对称新增 **`io.Error.CloseAfterPublish`**（及 `io.Error.Unsupported`）：Linux `linkat` 失败（未发布，匿名 inode 回收）返回 `AlreadyExists`/`Unsupported`/`Write`，`linkat` 成功后 `close(fd)` 失败返回 **`io.Error.CloseAfterPublish`**；Windows `commit()` 中 `CloseHandle` 失败同样返回 `io.Error.CloseAfterPublish`；PR `#347` 描述改为 **`Refs #341`** 保留 `#341` 开放 | 新增 `-Wl,--wrap=linkat -Wl,--wrap=close` 实测：`linkat` 成功后对同一 fd 注入 `close -> EIO`，返回 `io.Error.CloseAfterPublish`（退出码 6，严格区别于发布前 `Write` 退出码 2），目标可读 `"12345678"`，重试返回 `AlreadyExists` |
| **4. Windows 两次按句柄处置均失败时错误可见性与边界说明** | Linux 与 Windows 对称新增按值消耗型 **`StagedFile.discard(self: Self) -> ()!io.Error`**；Windows `discard_staged_handle` 返回 `(FileDispositionInfoEx || FileDispositionInfo) && CloseHandle`，调用方需要感知清理失败时可显式调用 `discard()` 观测 `io.Error.Write`；`Drop` 保持尽力而为的按句柄处置、**绝不恢复 `DeleteFileW(path)` 盲删**；源码注释与 `docs/guide/stdlib-reference.md` 均写明“两次按句柄处置均失败时无法承诺零残片”边界 | `win64_stdlib_and_apps_native` 新增 `staged_disc.discard()!` 实跑验证（Windows CI 实机通过）+ Win64 `preflight_structured_ir` + IR 零 `@DeleteFileW` 审计；Linux 端新增 `use-after-discard` 编译期 `SafeReject` 回归 |

### 2.2 本轮完整本地与远端验证证据 / 回退方案
- **文档与静态门**：`python3 tools/gen_stdlib_reference.py --check`（1,531 行）、`cargo fmt --all -- --check`、`python3 tools/check-repository-layout.py --full --delivery`（3,321 项）、`cargo clippy --workspace --no-default-features --tests -- -D warnings` 全部通过。
- **Linux 专项（`stdlib_fs_and_path_native` 9/9 通过）**：含 `0300` 目录、`-Wl,--wrap=openat`（`EOPNOTSUPP` + `RLIMIT_FSIZE=4`）、`-Wl,--wrap=linkat -Wl,--wrap=close`（`CloseAfterPublish`）、`use-after-commit` & `use-after-discard` 静态拒绝、原有 `RLIMIT_FSIZE=4`、并发替换与零 `@unlink` IR 审计。
- **Windows 专项（本地 4/4 IR 预检 + 远端 `windows-x64-bringup` 真实 Windows x64 原生通过）**：含 `dwShareMode = 0` 并发阻断、未提交 `Drop` 零残片、显式 `discard()`、多分片 `commit()` 与零 `@DeleteFileW` 审计。
- **回退方案**：纯标准库（`lib/std/{io,fs}.zil`、`lib/std/windows/{io,fs}.zil`）+ 测试 + 生成文档改动，零编译器 IR/Wire 变更，可由单一 Revert PR 完整回退至 `16cb3d34`。

---

## 三、GPU 批次与 Vulkan ABI 实证对照（`main@16cb3d34` 对照已合入 `zil-lang/zui@fc5e49e8`，未修改 ZUI）

按第十五轮要求，不能只凭 `#[align(16)]` 推定 ABI 等价。本轮使用 `main@16cb3d34` 真实编译器 + `clang -std=c11 -O2` 的 `_Static_assert`（逐字段校验 `sizeof`/`alignof`/`offsetof`）+ LLVM IR 实查 + O0/O2 跨语言运行 + `--target win64` IR 编译，对 `zui@fc5e49e8`（已合入 `#5`）的真实结构体与分发包装做了逐项实证：

| 对象（`zui@fc5e49e8` 位置） | C11 `_Static_assert` & ZIL 实测结果（O0 + O2 + Win64 IR） | **确认可删的手工样板** | **必须保留的硬约束 / ABI 边界** |
|---|---|---|---|
| `GpuRectInstanceV1`、`GpuGlyphInstanceV1`（`zui_gfx/lib.zil:2169-2343`） | 标注 `#[align(16)]` **并保留 `_pad0: u32, _pad1: u32`** 时：LLVM 类型 `{ float×13, i32×3 }, align 16`；`sizeof == 64`、`alignof == 16`、16 个字段偏移 `0,4,…,56,60` 全部与 C11/GLSL 450/WGSL 一致；`Vec<T>` 堆指针 `% 16 == 0`、元素步长 `64 B`；与 `pack_*_instance_bytes` 逐字节 `memcmp(64 B) == 0` | 可删 `pack_rect_instance_bytes` / `pack_glyph_instance_bytes` 逐字节循环与 `zui_vulkan_backend:2253-2315` 的临时 `rect_bytes`/`glyph_bytes: Vec<u8>` 拷贝，小端主机直接 `memcpy(mapped, slice[0].^&, len * 64usize)` | **禁止删除显式 `_pad0`/`_pad1`**：实测删去后 LLVM 发射 `{ float×13, i32, [8 x i8] }, align 16`，构造指令只写索引 `0..=13`，**尾部 `[8 x i8]` 未初始化**；若存在确定性字节哈希或 `memcmp`，必须保留显式清零的 `_pad0`/`_pad1` |
| 11 个指针传递的 Vulkan 1.3 结构体（`VkViewport` 24B/4、`VkRect2D` 16B/4、`VkPushConstantRange` 12B/4、`VkMemoryRequirements` 24B/8、`VkBufferCreateInfo` 56B/8、`VkMemoryAllocateInfo` 32B/8、`VkShaderModuleCreateInfo` 40B/8、`VkPipelineLayoutCreateInfo` 48B/8、`VkDescriptorSetLayoutBinding` 24B/8、`VkWriteDescriptorSet` 64B/8、`VkImageCreateInfo` 88B/8；`zui_vulkan_backend:622-2420`） | 全部 11 个结构体按源声明顺序的自然对齐布局（含 `VkBufferCreateInfo` 3 处 4 B 内部填充、`VkImageCreateInfo` 嵌套 `VkExtent3D`、`VkShaderModuleCreateInfo.codeSize: usize`）均通过 C11 `_Static_assert` 与 ZIL↔C11 O0/O2 双向指针传递实测，且 `--target win64` IR 编译通过 | 可删对应 `[u64; N]` 字节袋及 `w_u32`/`w_i32`/`w_f32`/`w_u64`/`r_u32`/`r_u64` 手算偏移拼装，改用强类型 ZIL 结构体按 `T^&`/`T~&` 传指针 | **1) 仅限按指针传递**：实测按值传结构体给 `extern "C" fn(VkOffset2D)` 被编译器安全拒绝（`E-FFI-DECLARATION`）；**2)** 结构体内部填充字节（如 `sType` 与 `pNext` 间 4 B）未被逐字段赋值清零，符合 Vulkan 规范但不可直接 `memcmp`；**3)** 跨 C 结构体禁用 ZIL `enum` |
| `VkZuiDeviceTable` & 18+ `vk_call_*`（`zui_vulkan_backend:261-589`） | 实测 `extern "C" fn(...)`（含 10 参数 `vkCmdPipelineBarrier`、`VkBufferCreateInfo^&` 强类型参数）及 `Option<extern "C" fn(...)>` 可直接作为结构体字段存储并经 O0/O2 跨 C 调用通过（且 x64 Windows `VKAPI_CALL` 与 C ABI 同一约定） | 可删 18+ 个 `vk_call_*` 桥接函数与每次热路径的 `cast.<fn(...)>()`（现行实现误用内部 `fn(...)` 而非 `extern "C" fn(...)`），在 `load()` 阶段校验非空后一次性存为强类型 `extern "C" fn(...)` / `Option<extern "C" fn(...)>` | `vkGetDeviceProcAddr` 返回的 `c_handle` 仍需在 `load()` 时判空后再转型；窄整型（`i8`/`u8`/`i16`/`u16`/`bool`）依赖 `#345` 实装的 `extern "C" fn` 扩展属性 |

- **升级建议**：上述三类删减均可带来明确的可维护性与拷贝收益（无需任何 UI 专用语法），建议待 `#347` 验收收口后与 GM ① 一起按需评估是否发布新版预构建发行包并切入 ZUI，同时保留 `v0.10.0` 回退路径。

---

## 四、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`16cb3d34`](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`/`#346`，主线核心工作流全绿）；高风险候选 PR [#347](https://github.com/zil-lang/zil/pull/347)（`e831effb`，`Refs #341`）**7/7 CI 全绿并保持 OPEN 未合入 `main`** |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345`/`#346` 尚未进入新预构建发行包） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 W4 高风险候选 PR #347 (e831effbdbdaa4cd257968bd58ba78fc11f81a3d, base 16cb3d34, Refs #341)
git fetch origin pull/347/head:pr-347 && git checkout e831effbdbdaa4cd257968bd58ba78fc11f81a3d
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
