# GM ① ZUI 五工作线首批交付与未结 PR 总回执（W1 + W2 + W5 首发，W4 保持独立待验）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md) 五条并行工作线与新职责分工）· `origin/review-zui@e14abd03`（第十轮验收）· `origin/review-zui@a481e14`（GM ② `#342` 再送审）
- **ZUI 当前 `main` 基线**：[`zil-lang/zui@f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`](https://github.com/zil-lang/zui/commit/f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96)
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**。
- **严格遵守合入与边界规则**：全部 5 个高风险 PR（新增 W1+W5 `#6`、W2 `#5`，以及 W4 在审修复 `#3`、`#2`、`#4`）均基于 `main@f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` 独立开分支与 PR，**互不混入、均未合入、均未开启自动合并**。
- **下一位接手人**：**GPT-6**（按 [正确性 / 架构质量 / 产品价值](workstreams.md#review) 独立验收 W1+W5 `#6`、W2 `#5` 以及 W4 已全绿的 `#3`/`#2`/`#4`，并更新 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions)）· **GM ②**（对齐 W1 声明式属性写法与 W2 64B GPU 实例打包布局 / 宿主借用边界）。

---

### 一、全部待验收高风险 PR 总表（按 W1–W5 分线，未结 PR 全部保留）

| 工作线 | 仓库与 PR | `main` 基线完整 SHA | 候选头完整 SHA | 双平台 CI 状态与链接 | 回退办法 |
|---|---|---|---|---|---|
| **W1 + W5（优先）** | [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6) | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `fb0268db299629835efdb6fc44d50904ec43c2da` | ⏳ **`in_progress`**（[Run #53141872136](https://github.com/zil-lang/zui/actions/runs/53141872136)；本地 6 包 74/74 + Win64 COFF 0 `dlopen` 已通） | 单提交反向 PR（`git revert`），不改写历史 |
| **W2（优先）** | [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5) | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `a29b39ca8260b1dfdb95bdb633b895d6ef565ed7` | ⏳ **`Windows x64` PASS / `Linux x64` 运行中**（[Run #53141220033](https://github.com/zil-lang/zui/actions/runs/53141220033)；本地 Lavapipe O2 实渲像素断言、SPIR-V 校验、全单测与 Win64 COFF 0 `dlopen` 已通） | 单提交反向 PR（`git revert`），不改写历史 |
| **W4（UI-4 · P0）** | [`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3) | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `a4b78be649aab8e3a48ae5badb2ce3c73bacda57` | ✅ **2/2 PASS**（[Run #53137098111](https://github.com/zil-lang/zui/actions/runs/53137098111)：Linux 全通 + `windows-latest` 10 组含 `CompareStringOrdinal` 非 ASCII 双方未建输出实跑全通） | 完整变更集反向 PR（`git revert`） |
| **W4（UI-5）** | [`zil-lang/zui#2`](https://github.com/zil-lang/zui/pull/2) | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `6ddd6c835f85090571d497a2cd60dca5a4dd98b4` | ✅ **2/2 PASS**（[Run #53136734406](https://github.com/zil-lang/zui/actions/runs/53136734406)：Linux 224/224 + 无 `--ppm` 有界 release 等待 + Weston `wl_display[@#]1.error=0` + Windows 通过） | 完整变更集反向 PR（`git revert`） |
| **W4（G9.11）** | [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4) | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `ea00a2ba9003378dfda4d8b8fcb3df49002aba19` | ✅ **2/2 PASS**（[Run #53137464264](https://github.com/zil-lang/zui/actions/runs/53137464264)：单一 FIFO `cmd_chan` + 3 项屏障测试 + 异步 Weston smoke + `16,384` 阈值校准） | 完整变更集反向 PR（`git revert`）或 `--search-mode sync` |

---

### 二、W1 + W5 首发交付：ZIT/ZSS 一次声明 + 独立设置工作台复用（[`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6)）

- **用户动作与反例**：
  - **检查器真实调用端**：鼠标点击与键盘（Enter/Space）触发同一 `act_toggle_theme` 切换深浅色，以及紧凑/常规视口切换更新主题按钮与受控 `only_diff` 开关；
  - **W5 独立设置工作台（`packages/zui_settings_panel`）**：展开设置组（"渲染与外观设置"）→ 主题切换 → 受控开关（"启用高刷新帧限"）在"电源省电锁"激活时外部拒绝更新并**同步回滚视觉 `checked` 与无障碍语义 `checked`** → 禁用锁启用后验证显式 `dis:` 规则压过动态色并拦截鼠键触发 → 20 步连续拖拽（"UI 缩放/面板宽度"）→ `zui_core.CmdHistory` 保存/撤销 → `unmount_scope` 卸载作用域后继续写信号/派发旧动作（验证 `0` 更新、`0` 触发）。
- **责任变化（调用端前后对照）**：
  - **调用端删除的重复同步责任**（`packages/zui_inspector_core/lib.zil` 删除 **77 行**重复状态与补丁）：
    1. 删除 `dirty_theme_label: bool` 字段及 5 处手工置脏/清脏分支；
    2. 删除 `pull_reactive_theme` 中手工调用 `set_node_text` 补丁按钮文案的逻辑；
    3. 删除散落在 `build_persistent_tree`（L3191–3198）、`sync_responsive_chrome_in_place`（L3388–3393）、`pull_reactive_theme`（L3444–3464）的 **3 处主题按钮文案与样式格式化重复代码**，收敛为 1 处 `u.bound_btn(...)` 声明；
    4. 删除散落在 3 处的 `only_diff` 文案/样式/勾选态同步代码，收敛为 1 处 `u.controlled_switch(...)` 声明；
    5. `act_toggle_theme` 仅翻转唯一来源信号 `sig_dark_theme`。
  - **W5 独立业务复用动作（零检查器依赖）**：`packages/zui_settings_panel/Zil.toml` 仅依赖 `zui_abi`/`zui_core`/`zui_style`/`zui_controls`/`zui_host`/`zui_2d`/`zui_text`（**不导入 `zui_inspector_core`、`zui_data` 或任何平台包**），直接复用同一公开 `declare_bound_button` / `declare_controlled_switch` 承载业务动作：`act_settings_toggle_theme`、`act_settings_toggle_controlled_opt`、`act_settings_toggle_disabled_lock`、`act_settings_expand_group`、`act_settings_save`、`act_settings_undo`、`act_settings_drag_scale`、`act_settings_toggle_power_lock`，并暴露 `build_draw_list() -> zui_2d.DrawList` 供 W2 3D HUD 后续直接替换接入。
- **收益与代价**：
  - **收益**：静态常量保持快路径（`binding_subscriptions == 0`）；检查器主题切换 `tree_rebuilds == 0`、`layout_runs == 0`、`binding_paint_only_updates >= 1`、`binding_zss_reparses == 0`；20 步连续拖拽 `zss_reparses == 0`；显式 `dis:` 严格压过普通动态色；无需任何 ZIL 编译器特例或宏。
  - **代价**：`packages/zui_controls/lib.zil` 新增纯安全 ZIL 绑定引擎（~1,319 行），`packages/zui_style/lib.zil` 新增 `DynamicStyleParams`（+156 行）；静态节点零额外订阅开销。
- **本地验证**：`zui_style` 18/18、`zui_controls` 23/23、`zui_inspector_core` 16/16、`zui_settings_panel` 3/3、`apps/replay_inspector` 7/7、`apps/inspector_win32` 7/7（**74/74 PASS**）+ Win64 COFF 0 `dlopen` PASS。
- **未验边界**：PR `#6` 远端 CI [Run #53141872136](https://github.com/zil-lang/zui/actions/runs/53141872136) 运行中；W5 同源 TS 双目标（DOM vs 无 WebView 桌面）与 W3 中文 IME/读屏接入该设置表单将在后续独立 PR 推进。

---

### 三、W2 首发交付：原生 Vulkan 1.3 设备批绘 + 同设备 3D 宿主借用通道 HUD（[`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5)）

- **用户动作与反例（真实设备执行，非计划校验或 CPU 整图上传）**：
  - **后端 / 适配器 / 执行层 / 目标格式**：Vulkan 1.4.318（请求 1.3）· 适配器 **`llvmpipe (LLVM 20.1.2, 256 bits)`（Mesa 25.2.8）** · 明确标明为 **Software Vulkan CPU Device（`VK_PHYSICAL_DEVICE_TYPE_CPU`）** · 目标格式 **`VK_FORMAT_R8G8B8A8_UNORM (37)`** · 字形光栅：**FreeType 2 真实轮廓 R8_UNORM 图集**。
  - **构建期单一着色器源**：6 个 GLSL 450 源文件（`shaders/{zui_rect_sdf,zui_glyph_quad,host_3d_scene}.{vert,frag}`）由 `tools/compile_shaders.sh --check` 经 `glslangValidator -V --target-env vulkan1.3` + `spirv-val` 验证确定性 SPIR-V 输出，并与 `packages/zui_gfx` 新增的 64 字节 16 字节对齐 `GpuRectInstanceV1` / `GpuGlyphInstanceV1` 逐偏移（0/16/32/48/52）反射核对。
  - **Mode 1（独立设备批绘 480×320，O2 实跑）**：
    - 裁剪圆角矩形（`vkCmdSetScissor`）：`bg(8,8)=rgb(15,23,42)`、`clip_out(24,24)=rgb(15,23,42)`（裁剪外严格未污染）、`clip_in(100,90)=rgb(242,92,46)`；
    - 50% 预乘透明混合：`teal(235,60)=rgb(0,166,184)`、`blend_50pct(320,115)=rgb(120,114,153)`；
    - 预上传 FreeType 2 字形图集（`"ZUI VK 1.3 GPU"`）+ 缺字显式空心框降级（`prepass_uploads=1, in_pass_uploads=0, degraded_missing_glyphs=1`）。
  - **Mode 2（同设备 3D 宿主借用通道 HUD 480×320，O2 实跑）**：
    - 外部 3D 宿主单设备/单通道顺序执行：① 宿主 `vkCmdBeginRenderPass` 画 3D 背景天空与绿色棱柱 → ② **同开放 `VkRenderPass` 内**调用 `ZuiVulkanRenderer.record_into_borrowed_render_pass(cmd_buf, ...)` 叠加半透明裁剪 HUD 与字形（`zui_devices_created=0, zui_queues_submitted=0, zui_render_passes_ended=0, in_pass_uploads=0`）→ ③ ZUI 返回后**宿主重绑 3D 管线续画前景金色 3D 三角** → ④ 宿主单次 `vkCmdEndRenderPass` + `vkQueueSubmit` + `vkWaitForFences`；
    - 实测回读像素断言全通：`sky(460,12)=rgb(18,24,48)`（背景未清）、`3d_prism(240,210)=rgb(38,224,120)`、`hud_over_3d(240,98)=rgb(25,110,76)`（半透明叠 3D）、`bar_in(100,126)=rgb(36,201,237)`/`bar_out(250,126)=rgb(37,59,76)`（裁剪生效）、`fg_3d_gold(389,259)=rgb(255,214,20)`（后续 3D 绘制状态完好）。
- **责任变化**：
  - 新增独立叶子包 `packages/zui_vulkan_backend`（仅依赖 `zui_abi`/`zui_2d`/`zui_text`/`zui_gfx`，零 X11/Wayland/Win32/Inspector 依赖）；设备、渲染目标、屏障、通道起止与队列提交归宿主独占，ZUI 仅拥有通道前打包上传与通道内只读录制，三缓冲上传槽位按 `zui_gfx.FrameTicket` 严格分离 `submitted=2` / `completed=2` / `reclaimed=2`（`gfx_active_slots=0`）。
- **收益与代价**：
  - **首次管线创建 vs 稳态缓存帧**：Mode 1 冷态管线创建 `2.448 ms`、首帧总耗时 `17.691 ms` → 稳态缓存帧 **`1.172 ms`**（`pipelines_created=2, pipeline_cache_hits=2`）；Mode 2 冷态管线创建 `2.070 ms`、首帧 `17.808 ms` → 稳态 **`1.317 ms`**。
  - **代价**：新增独立 Vulkan 1.3 绑定包与 6 份编译后 `.spv` 资产（合计 ~11.8 KB）；Win64 目标不链接该包，COFF 保持 0 `dlopen`。
- **本地与 CI 验证**：`tools/compile_shaders.sh --check` 6/6 PASS、`zui_gfx` 12/12、`zui_vulkan_backend` 4/4、`apps/vulkan_hud_host` 1/1、Win64 COFF 0 `dlopen` PASS；远端 [Run #53141220033](https://github.com/zil-lang/zui/actions/runs/53141220033) 中 `Windows x64` 已 PASS，`Linux x64`（含 Lavapipe 实跑）运行中。
- **未验边界**：当前在 Software Vulkan CPU Device（`llvmpipe`）验证执行路径与像素正确性；硬件 GPU 性能、Windows D3D12 原生命令列表与 WARP、世界面板 UV 射线命中/遮挡、以及将 W1 的 `zui_settings_panel` 换入 3D 宿主 HUD 与外部引擎接入留待下一增量 PR。

---

### 四、W4 现有在审修复状态更新（保持独立，未混入 W1/W2）

第十一轮修订后的 3 个 W4 高风险 PR 已**全部完成双平台 6/6 CI 绿灯**（均基于 `main@f8a1bf6d`，继续保持开放等待 GPT-6 独立验收与签字）：
- **[`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3)**（`a4b78be6`，UI-4 P0）：✅ [Run #53137098111](https://github.com/zil-lang/zui/actions/runs/53137098111) 2/2 PASS（含 Linux 软链接+`..` 修复与 `windows-latest` 10 组含 `CompareStringOrdinal` 非 ASCII 实跑）。
- **[`zil-lang/zui#2`](https://github.com/zil-lang/zui/pull/2)**（`6ddd6c83`，UI-5）：✅ [Run #53136734406](https://github.com/zil-lang/zui/actions/runs/53136734406) 2/2 PASS（无 `--ppm` 有界 release 等待 + Weston `wl_display[@#]1.error=0`）。
- **[`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4)**（`ea00a2ba`，G9.11）：✅ [Run #53137464264](https://github.com/zil-lang/zui/actions/runs/53137464264) 2/2 PASS（单一 FIFO `cmd_chan` + 3 项屏障测试 + 异步 Weston smoke + `16,384` 校准阈值）。
