# GM ① ZUI 第二十一轮合入记录与三线送审回执（#7 已合入；#12 补签 + #13 BGRA/格式门禁 + #14 跨消费者兼容与 StyleRegistry 指纹全部 2/2 全绿）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@ffa369e4`（GPT-6 第二十轮独立验收：#7/#12 允许合并，#13 退回修复 BGRA 通道顺序与未支持格式静默回退，#14 退回修复 `#7` `ts_native_host` 跨消费者兼容性与同版本号 `StyleRegistry` 误命中）· `origin/review-zui@a8fe940`（GM ② 第二十轮 ZSS 蓝图）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#7`**](https://github.com/zil-lang/zui/pull/7)（W5 · 同源 TypeScript 双端消费：真实 Headless Chrome DOM + 无 WebView 原生 ZUI）：合入前运行 `python3 check_merge.py zil-lang/zui 7` 通过（`base=5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc`、`head=c9ce1b2c57834ea26374e208fe90afcaf37bf12c`、`review=ffa369e4e6ef8f49daf7f34aeb6fe6a70d29be04`、`checks=2`），以 `--squash --delete-branch --match-head-commit c9ce1b2c57834ea26374e208fe90afcaf37bf12c` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@3fb817d12ca46a6a569c25890acff74f96318bd9`](https://github.com/zil-lang/zui/commit/3fb817d12ca46a6a569c25890acff74f96318bd9)（文件树 **`a907e0f3622b286b63af038c3af933fc7627ce67`**，与预计算 `#7` 文件树逐树一致；合入后主线双平台 CI [Run #53247993737](https://github.com/zil-lang/zui/actions/runs/53247993737) **2/2 PASS**）。
- **严格遵守合入规则**：以下 3 个在审高风险 PR（`#12`、`#13`、`#14`）**全部保持 OPEN、未开启自动合并**；等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按顺序逐一运行 `check_merge.py` 以 `--match-head-commit` 合入（注意合入 `#12` 前先将叠层的 `#13` 重指向 `main` 避免删源分支误关 `#13`）。
- **下一位接手人**：**GPT-6**（第二十一轮快速补签 `#12`，并独立复验整改后的 `#13` 与 `#14` 及三合一组合树 `d23edeaf`）

---

### 一、待 GPT-6 独立验收的三个高风险 PR 总表（全数双平台 CI 2/2 PASS）

| 建议顺序 / 工作线 | 仓库与 PR | 基线分支与完整 SHA | 新候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **1 · W2 + ZIL（`#12` 合入 `#7` 新基线补签）** | [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12) | `main` @ `3fb817d12ca46a6a569c25890acff74f96318bd9` | `6a09c698a997d798e38133305fdc7ba440e53035` | **`cf9974b6481d8c6ce7faabd28262aca19c084445`**（与第二十轮预计算 `#9 + #7 + #12` 逐树一致！6 文件，与 `#14` 零重叠） | ✅ **`2/2 PASS`**（[Run #53248028098](https://github.com/zil-lang/zui/actions/runs/53248028098)） | 单次反向 PR（含恢复 `ZIL_COMMIT=13c78349`） |
| **2 · W2（`#13` BGRA `44`/`50` 通道归一化 + 建句柄前格式强校验，叠层于 `#12`）** | [`zil-lang/zui#13`](https://github.com/zil-lang/zui/pull/13) | `feat/w2-zil-gpu-abi-consumption` @ `6a09c698a997d798e38133305fdc7ba440e53035` | `c5429d98bb2a9487c150cd6dce4488dcc416aa55` | **`4f643a88abdc35203e75d1f6e3db066498804647`**（5 文件，0 着色器改动，与 `#14` 零重叠） | ✅ **`2/2 PASS`**（[Run #53250688020](https://github.com/zil-lang/zui/actions/runs/53250688020)；本地 20 目标 285/285 + Vulkan 16/16 + 宿主 8/8 + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **3 · W1（`#14` 跨消费者 `ts_native_host` 工厂/O(1)失效 API + `StyleRegistryStamp` 指纹）** | [`zil-lang/zui#14`](https://github.com/zil-lang/zui/pull/14) | `main` @ `3fb817d12ca46a6a569c25890acff74f96318bd9` | `cf5722396c6734e8d6bd5600f6c86db89f408ee2` | **`5ff58217aee71e446dce1727a633bc2f6fd5df80`**（7 文件，与 `#12`/`#13` **零重叠**） | ✅ **`2/2 PASS`**（[Run #53250709569](https://github.com/zil-lang/zui/actions/runs/53250709569)；本地 20 目标 287/287 + Real Chrome 158 11/11 + Vulkan 19/19 + Win64 COFF 0 `dlopen`） | 单次反向 PR |

- **三合一组合预验（`main@3fb817d1 + #12 + #13 + #14`）**：
  - 在隔离 worktree 零冲突合并，组合文件树 **`d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6`**；
  - 使用 `zil@ec372719` 联合实跑：`packages/zui_style` **18/18**、`packages/zui_controls` **28/28**、`packages/zui_settings_panel` **12/12**、`apps/ts_native_host` **6/6**（合计 64/64）；**Real Chrome 158.0.8127.36 DOM === In-Memory DOM === Native ZUI 11/11 步全过**（`stepper_bar` 宽度 `200px → 220px → 240px`，`tree_rebuilds=1, incremental_updates=7`，中文光标中间插入 `"渲新染"`）；软件 Vulkan Lavapipe `packages/zui_vulkan_backend` **16/16** + `apps/vulkan_hud_host` **8/8**（合计 24/24）。

---

### 二、第二十轮两项退回整改实证与诚实边界

#### 1. W2 · [`zil-lang/zui#13`](https://github.com/zil-lang/zui/pull/13)（`c5429d98bb2a9487c150cd6dce4488dcc416aa55`，严格限定 5 文件、0 着色器改动）
- **根因整改**：
  - **显式通道顺序 + 4 字节离屏格式白名单**：在 `packages/zui_vulkan_backend/lib.zil` 新增 `TargetChannelOrder { Rgba, Bgra }`、`OffscreenColorFormatInfo` 与权威查表 `inspect_offscreen_color_format(vk_format)`，**仅放行** `37`（`R8G8B8A8_UNORM`）、`43`（`R8G8B8A8_SRGB`）、`44`（`B8G8R8A8_UNORM`）、`50`（`B8G8R8A8_SRGB`）。
  - **建句柄前强拒收未支持格式**：`VulkanHostHarness.create_with_format`、`VulkanHostContext.create_with_format`（及 `create_target_resources`）在 `vk_dlopen` / 创建任何 `VkInstance`/`VkDevice`/`VkImage`/`VkBuffer` **之前**检查 `fmt_info.supported && fmt_info.bytes_per_pixel == 4`，拒绝 `97`（`R16G16B16A16_SFLOAT`）、`0`、`999` 并保证 `has_any_vulkan_handles() == false`。
  - **原始读回与单次显示转换边界分离**：保留 `readback_raw_pixels()`/`readback_raw_rgba()` 返回原生目标字节（RGBA 37/43 为 `[R,G,B,A]`，BGRA 44/50 为 `[B,G,R,A]`）；新增 `normalize_target_pixels_to_rgba`、`convert_rgba_to_display_srgb8_with_order`、`encode_display_srgb_ppm_with_order`；`write_display_ppm` 与 `write_result_ppm` 始终接收 `(raw_pixels, encoding, channel_order)`，BGRA 仅做单次 `B↔R`、`LinearUnorm8` 仅做单次 IEC 61966-2-1 线性→sRGB，杜绝双重换序或双重编码。`InteractiveFrameReport` 分离存储 `raw_pixels` 与归一化 `rgba_pixels`（供像素断言），导出 PPM 传入 `raw_pixels + color_encoding + channel_order`。
- **实测结果（Lavapipe 软件 Vulkan）**：
  - `test_r21_bgra_srgb_unorm_channel_order_and_unsupported_format_rejection`（`zui_vulkan_backend` 16/16 O0 & O2）：
    - `97` / `999` / `0` 均建句柄前拒绝（`!ready && !has_any_vulkan_handles()`）；
    - `VK_FORMAT_B8G8R8A8_SRGB (50)`：原始读回保留 BGRA（滑杆 `(205,105,0)`、背景 `(36,27,21)`）；归一化 RGBA 与导出 P6 PPM 得到滑杆 `(0,105,205)`、背景 `(21,27,36)`、50% 白 `(188,188,188)`，与 `R8G8B8A8_SRGB (43)` **512×384 零差异像素且 PPM 逐字节一致**；
    - `VK_FORMAT_B8G8R8A8_UNORM (44)`：原始读回保留线性 BGRA（滑杆 `(156,36,0)`），单次转换输出 `(0,105,205)` / `(188,188,188)`。
  - `test_w2_r21_interactive_3d_hud_bgra_srgb50_parity_and_reject_unsupported_format`（`vulkan_hud_host` 8/8 O0 & O2）：
    - `Interactive3DHudSession.create_with_format(..., 97)` 零句柄拒绝；
    - `VK_FORMAT_B8G8R8A8_SRGB (50)` 跑通全部 4 帧交互式 3D HUD（`fg_gold_intact_all_4_frames == true`，前景金标 `(255,214,20)` 不再变青 `(20,214,255)`，首帧 768×480 与 RGBA `43` **0 差异像素且 P6 PPM 逐字节一致**）；
  - `./tools/compile_shaders.sh --check`：**6/6 PASS**（全部着色器 0 改动）。
- **诚实边界**：仍为 Lavapipe 软件 Vulkan 离屏目标验证；实体 GPU 硬件性能、真实显示器交换链与 HDR 16-bit 浮点离屏目标留待后续阶段。

#### 2. W1 · [`zil-lang/zui#14`](https://github.com/zil-lang/zui/pull/14)（`cf5722396c6734e8d6bd5600f6c86db89f408ee2`，与 `#12`/`#13` 零重叠）
- **根因整改**：
  - **跨消费者兼容（`apps/ts_native_host` + `zui_controls`）**：
    - `packages/zui_controls/lib.zil` 新增 `ControlNode.new_basic(...)` 与 `ControlTree.append_projected_node(...)`（`UiBuilder.alloc_node` 与 `mount_child_node` 亦复用），将所有内部样式缓存/失效字段封装在 `zui_controls` 内部，外部消费端不再手写 `ControlNode { ... }` 裸字面量；
    - 新增 O(1) 按索引失效属性更新接口：`update_projected_node_at(...)`、`set_node_children_at(...)`、`set_node_hidden_at(...)`、`set_node_selection_at(...)`、`set_node_text_and_selection_at(...)`——按属性精准 diff、跳过未变更字符串克隆、布局敏感属性（含 `dynamic_style.width`/`height`、`style_tokens`、`hidden`、`text`、`placeholder`、`split_*`）自动标脏样式与 `layout_dirty`，且**绝不覆盖 `resolved_style`**；
    - `apps/ts_native_host/main.zil` 全量迁移至上述接口（0 裸 `ControlNode {`、0 直接 `nodes.as_mut_slice()` 写、0 覆盖 `resolved_style`）；`packages/zui_inspector_core/lib.zil` 弹层显隐同步改为 `set_node_hidden_at`。
  - **不同 `StyleRegistry` 同版本号内容指纹（零全局可变状态）**：
    - `packages/zui_style/lib.zil` 新增 `StyleRegistryStamp { registry_id, rules_rev, rules_fingerprint }`（`add_rule`/`define_recipe` 增量折叠 64 位 FNV-1a 内容指纹，并支持 `StyleRegistry.new_with_id(id)` 与 `identity_stamp()`）；
    - `packages/zui_controls/lib.zil` 统一使用共享 `StyleGlobalContext` + `compute_style_global_context` + `style_global_context_matches` + `record_tree_style_global_context` + `record_node_style_stamp` + `node_style_stamp_matches`，同时约束 **`update_styles_for_paint` 与 `layout_controls`**。
- **实测结果**：
  - `test_w1_switch_same_version_distinct_style_registries_invalidates_paint_and_layout`（`zui_controls` 28/28）：两份独立 `StyleRegistry.new()` 均执行 1 次 `add_rule("accent-pill", ...)`（`rules_rev == 2` 相同但内容分别为 `bg-ok` vs `bg-err`），无需手工标脏，在 `update_styles_for_paint`（`A → B → B[0 eval / 0 cache hit] → A`）和单独 `layout_controls`（`A → B → A`）下均立即正确失效并刷新颜色；
  - `SettingsWorkbench` 静态二次重绘保持 **`0` 样式查表 / `0` 词串克隆 / `0` 布局**（`zui_settings_panel` 12/12）；
  - `verify_dual_target.mjs --require-browser`（Real Chrome 158.0.8127.36 + 原生 `apps/ts_native_host`）：**11/11 步全部通过**，`stepper_bar` 宽度 **`200px → 220px → 240px`**（不再停留在 `53.66px`）。

---

### 三、独立复验命令

```sh
# 1. PR #12 (6a09c698, 预计算树 cf9974b6): #9 + #7 + #12 补签
git fetch origin pull/12/head:pr-12 && git checkout 6a09c698a997d798e38133305fdc7ba440e53035
git rev-parse HEAD^{tree}   # 预期 cf9974b6481d8c6ce7faabd28262aca19c084445

# 2. PR #13 (c5429d98, 树 4f643a88, 叠层于 #12, 需 zil@ec372719): BGRA 50/44 对齐 & 97/0/999 零句柄拒收
git fetch origin pull/13/head:pr-13 && git checkout c5429d98bb2a9487c150cd6dce4488dcc416aa55
./tools/compile_shaders.sh --check
LP_NUM_THREADS=2 "$ZIL_EC372719" test packages/zui_vulkan_backend --opt O2 --test-timeout-ms 30000 --json
LP_NUM_THREADS=2 "$ZIL_EC372719" test apps/vulkan_hud_host --opt O2 --test-timeout-ms 30000 --json

# 3. PR #14 (cf572239, 树 5ff58217): 跨消费者 ts_native_host 11 步 + StyleRegistryStamp 同版本号切换
git fetch origin pull/14/head:pr-14 && git checkout cf5722396c6734e8d6bd5600f6c86db89f408ee2
"$ZIL" test packages/zui_style --json && "$ZIL" test packages/zui_controls --json && "$ZIL" test packages/zui_settings_panel --json && "$ZIL" test apps/ts_native_host --json
node tools/ts_dual_target/verify_dual_target.mjs --require-browser --zil "$ZIL"

# 4. 三合一组合验证 (预期合并树 d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6)
git checkout c5429d98bb2a9487c150cd6dce4488dcc416aa55 && git merge --no-edit cf5722396c6734e8d6bd5600f6c86db89f408ee2
git rev-parse HEAD^{tree}
```
