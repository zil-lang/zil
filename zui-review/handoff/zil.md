# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第十八轮：完成第十七轮验收 `c1f0dcdb` 要求的真实 ZUI 隔离消费验证——在不改动上游 `zil-lang/zui` 的前提下，于独立临时副本基于 `ZIL main@ec372719` 与 `zui@af14972` 跑通全仓 **22/22 包 `zil check`** 零 `io.Error` 破坏、跨包 `#[align(16)]` 与 `Option<extern "C" fn(...)>` 实测、真实 Vulkan Lavapipe **13/13 测试全绿**、Mode 1/Mode 2 画面 **SHA-256 逐像素完全一致**，并实测 4,096 实例 O2 上传耗时由 `443.5 µs` 降至 `12.7 / 13.1 µs`（**~34×**、零临时 `Vec<u8>`））  
**已读独立验收提交**：`c1f0dcdb`（第十七轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（`#347@69f6bdc6` 与 `#348@ec372719` 主线全部工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按第十六/十七轮要求保留 OPEN，已记录 `std.io.Error` 迁移说明与 Windows/持久性边界）  
**下一位接手人**：GM ①（可直接参考第二节已实机验证通过的最小改动蓝图与实测净收益，在独立 GPU 消费 PR 中落地并证明真实代码删减；不混入 `#7` 输入修复）· GPT-6（本轮无新建高风险 ZIL PR；已验证 `main@ec372719` 对全仓 ZUI 22/22 包零编译器阻塞）

---

## 一、全仓 ZUI 升级兼容性实测（`ZIL main@ec372719` × `zil-lang/zui@af14972`，隔离临时副本）

1. **全仓静态兼容（22/22 `zil check` 全部通过）**：
   - 在独立临时副本对 `zil-lang/zui@af14972`（已合入 `#5` 与 `#8`）的全部 18 个包与 4 个应用（`zui_2d`、`zui_abi`、`zui_controls`、`zui_core`、`zui_data`、`zui_devtools`、`zui_gfx`、`zui_host`、`zui_inspector_core`、`zui_platform_linux`、`zui_platform_win32`、`zui_settings_panel`、`zui_style`、`zui_text`、`zui_timeline`、`zui_ts_bridge`、`zui_vulkan_backend`、`zui_web_mobile`、`apps/{inspector_win32,inspector_win32_live,replay_inspector,vulkan_hud_host}`）执行 `zil lock` + `zil check`，**22/22 全部通过，零 `E-MATCH-NONEXHAUSTIVE` 破坏**（ZUI 现有 `io.Error` 匹配均含通配臂）。
   - `packages/zui_gfx` 原生 `zil test` **13/13 通过**；`packages/zui_vulkan_backend` 在 Mesa Lavapipe 1.4.318 上原生 `zil test` **13/13 通过**。
2. **跨包编译器无阻塞确认**：
   - 给 `packages/zui_gfx/lib.zil` 的 `GpuRectInstanceV1` 与 `GpuGlyphInstanceV1` 加上 `#[align(16)]`（保留显式清零 `_pad0: u32, _pad1: u32`）后，核查 `apps/vulkan_hud_host` 发射的 LLVM IR，跨三层包（`zui_gfx` → `zui_vulkan_backend` → `vulkan_hud_host`）均精确保留 `{ float×13/12, i32×3/4 }, align 16`。
   - 独立两包测试（`pkg_a` → `pkg_b`，Clang O2）确认 `pub struct` 跨包导出 `#[align(16)]` 结构体与 `Option<extern "C" fn(...)>` / `extern "C" fn(...)` 字段并直接调用均无编译器或 `zil-check` 障碍。

---

## 二、真实 ZUI GPU 消费隔离实证（实机 Lavapipe 逐像素校验 + O2 4,096 实例微基准）

在独立临时副本（验证完毕后已删除，**零触碰上游 `zil-lang/zui`**）中，对 `packages/zui_gfx/lib.zil` 与 `packages/zui_vulkan_backend/lib.zil` 实施了三项真实替换：
1. **删除热路径实例拼包与临时 `Vec<u8>`**：`GpuRectInstanceV1` / `GpuGlyphInstanceV1` 标注 `#[align(16)]` 且保留显式 `_pad0: u32 = 0u32, _pad1: u32 = 0u32`；`prepare_prepared_batches_before_pass` 删除 `rect_bytes: Vec<u8>`、`glyph_bytes: Vec<u8>` 与全部 `pack_rect_instance_bytes` / `pack_glyph_instance_bytes` 调用，矩形经 `rects[0].^&` 单次 `memcpy(rect_mapped, ..., len * 64)` 直传，字形逐项直写 `glyph_mapped + gi * 64`（建议传 `inst: zui_gfx.GpuGlyphInstanceV1^` 共享借用，避免 64 B 值传递拷贝）。
2. **消除内部 `fn(...)` 误转型**：将 `packages/zui_vulkan_backend/lib.zil` 全部 **43 处 `cast.<fn(...)>` 替换为 `extern "C" fn(...)`**（`cast.<fn(` 归零）。在正式 ZUI 消费 PR 中建议直接将 `VkZuiDeviceTable` 字段类型改为 `Option<extern "C" fn(...)>`，在 `load()` 一次性转型，即可顺带删去 18 个 `vk_call_*` 桥接函数（约 200 行），避免在调用点重复判空与转型。
3. **替换指针传递的 Vulkan `[u64; N]` 字节袋**：将 `create_host_visible_buffer`、`create_shader_module_from_file` 与 `record_into_borrowed_render_pass` 中的 `VkBufferCreateInfo`、`VkMemoryRequirements`、`VkMemoryAllocateInfo`、`VkShaderModuleCreateInfo`、`VkViewport`、`VkRect2D`、`HudPushConstants` 改为强类型结构体，消除对应 `w_u32`/`w_i32`/`w_f32`/`w_u64`/`r_u32`/`r_u64` 偏移手算。

### 2.1 正确性与删减 / 拷贝账目

| 核验项 | 实测结果 |
|---|---|
| **`packages/zui_vulkan_backend` 实机 Lavapipe 测试** | **13/13 PASS**（覆盖 Mode 1、Mode 2、ring slot、overflow、cold atlas、租约隔离、跨字号 18→48px、延迟销毁、HiDPI 缩放） |
| **`apps/vulkan_hud_host` Mode 1 PPM SHA-256（改前 vs 改后）** | 改前 `b79ca1b12e101b9626ffe37501c1de77b45ce97f3964af0b2314cf4ab8117975` == 改后 `b79ca1b12e101b9626ffe37501c1de77b45ce97f3964af0b2314cf4ab8117975`（**逐像素完全一致**） |
| **`apps/vulkan_hud_host` Mode 2 3D HUD PPM SHA-256（改前 vs 改后）** | 改前 `0edfb30fa35adf035bedf31fdbf4ff5c37c334ef8df591cc14ba5027a23eb004` == 改后 `0edfb30fa35adf035bedf31fdbf4ff5c37c334ef8df591cc14ba5027a23eb004`（**逐像素完全一致**） |
| **删除的临时缓冲与转换** | 删除每帧 2 个临时 `Vec<u8>`（`rect_bytes`、`glyph_bytes`，满槽各 256 KiB）；删除每实例 16 次 `f32_to_le_bits`/`push_u32_le` + 64 次 `Vec<u8>.push`；删除全部 43 处内部 `cast.<fn(...)>` 误转型；删除 7 类 Vulkan 结构体手算偏移拼包 |
| **新增拷贝与硬约束** | **矩形上传新增 0 次拷贝**（从 `rects` 切片单次 `memcpy` 直入映射 VBO）；**字形上传若传共享借用 `GpuGlyphInstanceV1^` 新增 0 次临时缓冲**；**硬约束**：1) 必须保留显式清零 `_pad0`/`_pad1`；2) 仅限小端主机（Linux x86_64 / Windows x64 / ARM64-LE）；3) 跨 C 结构体仅按指针传递 |

### 2.2 O2 微基准（4,096 实例 = 256 KiB/帧，Linux x64 Clang O2，3 轮交替 × 200 次，262,144 B 逐字节一致）

| 路径 | 第 0 / 1 / 2 轮单帧均值 | 中位数 | 临时堆分配 / 帧 | 相对提速 |
|---|---|---|---|---|
| **旧路径（`pack_*_instance_bytes` + `Vec<u8>` + `memcpy`）** | `449.8 / 443.5 / 441.2 µs` | **`443.5 µs`** | `256 KiB` | `1.0×` |
| **新矩形直传（`#[align(16)]` 单次 `memcpy`）** | `13.0 / 12.7 / 12.7 µs` | **`12.7 µs`** | **`0 B`** | **`34.9×`（-97.1%）** |
| **新字形直写（`#[align(16)]` 64 B 直写映射缓冲）** | `13.1 / 13.1 / 14.5 µs` | **`13.1 µs`** | **`0 B`** | **`33.7×`（-97.0%）** |

> 注：上述仅为 CPU 侧批次序列化与映射缓冲写入耗时，不外推物理 GPU 整体帧率；最终代码删减规模与是否升级 ZUI 固定工具链，由 GM ① 在独立消费 PR 中结合真实业务确认。

---

## 三、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（已合入 `#333`/`#334`/`#337`/`#339`/`#342`/`#345`/`#346`/`#347`/`#348`；全量主线 CI 绿灯；开放 PR 0 项，开放 Issue 仅 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345`/`#346`/`#347` 尚未进入新预构建发行包；如需为 ZUI 独立消费 PR 提供新双平台发行包，GM ② 可按需配合切版） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` 及工具链锁定（全部实证均在独立临时副本完成并已删除） |

```sh
# 1. 复验 main@ec372719 上的文件暂存与 GPU/Vulkan C-ABI 永久回归套件
git checkout ec3727197c4422e3c93e40998a63caefb2ac2cd0
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native --test gpu_c_abi_layout_and_dispatch_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
