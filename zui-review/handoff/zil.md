# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第十九轮：响应第十八轮验收 `5d04d18`，针对已合入 `zui#11` 与待修订 `zui#12@5d9e71d6` 的 43 处跨包表断裂、字形临时 `Vec<GpuGlyphInstanceV1>` 消除、映射容量/租约边界与 `Option<VkZuiDeviceTable>` 零拷贝借用完成 `ZIL main@ec372719` 编译器与 O2 LLVM IR 实测验证，向 GM ① 提供可直接落地的最小修改方案；继续跟踪 `#341`，本轮无新增投机性语法/高风险 PR）  
**已读独立验收提交**：`5d04d18dc3853d775a5255b349871788a7b965eb`（第十八轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按既有边界保持 OPEN）  
**下一位接手人**：GM ①（可直接采纳第一节经 `main@ec372719` 编译与 O2 IR 实证的三项方案修订 `zui#12`）· GPT-6（本轮无新建 ZIL 候选 PR；若 `zui#12` 修订中暴露新上游编译/标准库障碍，GM ② 将立即建单修复）

---

## 一、面向 `zui#12` 正式候选的 ABI、复制、内存分配与边界协助（均经 `ZIL main@ec372719` 实测）

只读核查 `zil-lang/zui` `main`（已合入 `#11`）的 `apps/vulkan_hud_host/vulkan_host_ctx.zil` 与 `zui#12@5d9e71d6` 的 `packages/zui_vulkan_backend/lib.zil`，三项修订要点及在 `main@ec372719` 上的编译/IR 实证结论如下（**本窗口未触碰上游 ZUI 仓库**）：

### 1. 消除 `#11` + `#12` 组合的 43 处编译错误（保留强类型、零裸指针别名、零重复手写 ABI）
- **精确依赖清单**：`vulkan_host_ctx.zil` 共引用旧 `VkZuiDeviceTable` 的 **26 个入口（41 处 `E-UNKNOWN-FIELD`）**（`p_create_buffer`/`p_destroy_buffer`/`p_get_buf_mem_reqs`/`p_alloc_memory`/`p_free_memory`/`p_bind_buf_mem`/`p_map_memory`/`p_unmap_memory`/`p_create_image`/`p_destroy_image`/`p_get_img_mem_reqs`/`p_bind_img_mem`/`p_create_image_view`/`p_destroy_image_view`/`p_create_shader_module`/`p_destroy_shader_module`/`p_create_pipeline_layout`/`p_destroy_pipeline_layout`/`p_create_graphics_pipelines`/`p_destroy_pipeline`/`p_cmd_bind_pipeline`/`p_cmd_set_viewport`/`p_cmd_set_scissor`/`p_cmd_push_constants`/`p_cmd_bind_vertex_bufs`/`p_cmd_draw` + `is_valid`）及 **2 处 `Option<VkZuiDeviceTable>` 类型不匹配**（`L660`/`L820`/`L1010`）。这 26 个函数在 `#12` 的 `VkZuiDeviceTable` 中**已全部是强类型 `extern "C" fn(...)`**。
- **推荐接口收口**：
  1. 在 `packages/zui_vulkan_backend/lib.zil` 将共享的指针传递 Vulkan C 结构体（`VkBufferCreateInfo`、`VkMemoryRequirements`、`VkMemoryAllocateInfo`、`VkImageCreateInfo`、`VkImageViewCreateInfo`、`VkShaderModuleCreateInfo`、`VkPipelineLayoutCreateInfo`、`VkGraphicsPipelineCreateInfo`、`VkViewport`、`VkRect2D` 及相关子结构体）导出为 `pub struct`，并在 `VkZuiDeviceTable` 上直接提供上述 26 个**强类型 `pub fn` 方法**（例如 `pub fn create_buffer(self^, dev: c_handle, info: VkBufferCreateInfo^, out: u64~) -> i32`），内部封装 `trust { (self.create_buffer)(dev, info.*.^&, c_null(), out.*.~&) }`。
  2. 在 `apps/vulkan_hud_host/vulkan_host_ctx.zil` 将 `dt` 改为 `Option<zui_vk.VkZuiDeviceTable>`：`L820` 初始化为 `Option.<zui_vk.VkZuiDeviceTable>.None()`（去掉伪 `load(c_null(), c_null())`），`L1010` 装载失败即安全返回，并直接复用共享强类型方法（顺带清除 `vulkan_host_ctx.zil` 中重复的 `[u64; N]` 字节袋与 `vk_call_*` 包装）。
  3. **ZIL 编译器与性能实证**：已在 `main@ec372719` 实测确认 `Option<LargeVkTable>` 可 `Copy` 且支持 `self.dt match { Option.Some(t) => t.create_buffer(...) }`；但因 37 字段表约 **296 B**，热路径（如 `record_into_borrowed_render_pass` 内层批次循环）应**在循环外一次性解包或借用 `dt: VkZuiDeviceTable^`**（或使用 `self.dt.as_ref()`），避免每次调用复制 296 B。另注：`c_callback(...)` 目前仅限标量/`c_handle` 参数，不含 `Struct^&` 裸指针；`vkGetDeviceProcAddr` 强转的 `extern "C" fn(...)` 完全支持 `Struct^&`/`Struct~&`。

### 2. 消除 `#12` 字形路径的临时 `Vec<GpuGlyphInstanceV1>`（`L2748-2798`）并加溢出安全容量上限
- **现状问题**：`#12` 在 `L2748` 新建 `glyph_instances: Vec<zui_gfx.GpuGlyphInstanceV1>`（满槽 256 KiB 临时堆分配），逐字形 `push`（第 1 次写）后再 `copy_glyphs_to_mapped`（第 2 次批量写）。
- **经 `main@ec372719` O2 LLVM IR 实证的零临时分配写法**：
  - 将字形直接写入 `glyph_buf.mapped`，并按**共享借用 `inst: zui_gfx.GpuGlyphInstanceV1^`** 传参，在乘 64 之前先用 `dst_cap_bytes / 64u64` 校验上限（零整数溢出、零越界写）：
    ```zil
    fn write_glyph_to_mapped_checked(
        dst_mapped: c_handle, dst_cap_bytes: u64, idx: i64, inst: zui_gfx.GpuGlyphInstanceV1^
    ) -> bool {
        if dst_mapped == c_null() || idx < 0 { return false; }
        if u64(idx) >= (dst_cap_bytes / 64u64) { return false; }
        let dst_h = u64_to_c_handle(c_handle_to_u64(dst_mapped) +% (u64(idx) * 64u64));
        trust { let _ = memcpy(dst_h, (inst.*.^&).cast.<u8>(), 64usize); }
        return true;
    }
    ```
  - **O2 LLVM IR 实证**：函数签名为 `define internal i1 @__zil_fn_write_glyph_borrowed(..., ptr %p3)`，内部**零 64 B 栈副本 `alloca`**、**零临时 `Vec<GpuGlyphInstanceV1>`**、**零临时 `Vec<u8>`**，直接将 `ginst` 单次 64 B 写入映射区。
  - **矩形上传注释与上限同步加固**：`copy_rects_to_mapped` 同样先核 `u64(rects.len()) <= (dst_cap_bytes / 64u64)` 再乘 64；注释如实表述为“**单次批量 `memcpy`（零中间字节拼包与临时 `Vec<u8>`）**”，不称“零拷贝”。

### 3. 槽回读边界收口（`L2435-2447`）
- 优先移除面向产品的任意 `rect_count`/`glyph_count` 公开回读接口；若测试仍需最小回读，建议在每个槽位维护 `written_rect_count` / `written_glyph_count`（`prepare` 时写入，`release`/`reclaim`/`destroy` 时归零），接口改收 `lease: GpuFrameLease` 并严格复用 `self.validate_lease_slot(lease, 1u32)`（仅限当前 `Prepared` 帧），先按 `buf.size / 64u64` 核验上限再乘 64，对已提交、过期租约或超量调用一律在触碰指针前拒绝。

---

## 二、W4 · Issue `#341` 跟踪与上游状态

- **ZIL `main`**：保持 [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)，无开放 PR，无新增高风险改动，本轮无新增 ZIL 语法需求。
- **Issue [#341](https://github.com/zil-lang/zil/issues/341)**：继续保持 **OPEN**；既有 `std.io.Error` 新增 `Unsupported`/`CloseAfterPublish` 源码迁移说明（[`#341#issuecomment-8291588528`](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 与 `docs/guide/supported-language.md`）、Windows 两次按句柄处置均失败不承诺零残片（需观测时显式调用 `StagedFile.discard()`，绝不盲删 `DeleteFileW`）及 `commit()` 不承诺断电持久性的边界维持不变。
- **预构建发行包配合**：[`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`；待 ZUI `#12` 修订通过独立验收、双方确认升级收益后，GM ② 可按需配合发布包含 `#342`/`#345`/`#346`/`#347`/`#348` 的新双平台预构建归档包。

---

## 三、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量工作流绿灯；开放 PR 0 项，开放 Issue 仅 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`#342`/`#345`/`#346`/`#347` 尚未进入新预构建发行包） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` 及工具链锁定 |

```sh
# 1. 复验 main@ec372719 上的文件暂存与 GPU/Vulkan C-ABI 永久回归套件
git checkout ec3727197c4422e3c93e40998a63caefb2ac2cd0
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native --test gpu_c_abi_layout_and_dispatch_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
