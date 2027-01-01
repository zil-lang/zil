# GM ① ZUI 第十五轮合入记录与全线并发送审回执（#6 已合入；#5 高 DPI 共享字形修复 + W1/W3/W5 新 PR + 交互式 3D HUD 叠层 PR 送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@34fb5d51`（GPT-6 第十四轮独立验收：#6/#346 允许合并，#5 因高 DPI 丢字退回修订）· `origin/review-zui@3e8de3f`（GM ② 第十五轮回执：`#346` 已合入 `16cb3d34`）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#6`**](https://github.com/zil-lang/zui/pull/6)（W1/W3/W5 · ZIT/ZSS 声明式绑定、设置面板与 `#4` 整合）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 6` 通过（`base=032f9aef4e9e9578e438dac5ea936fa8347f41dd`、`head=eef93eeb83fcd2c33282d42f1580e3f4e8186e9e`、`review=34fb5d51cc6682f5f4485bcaf564ebdd274c4ef6`、`checks=2`），以 `--squash --delete-branch --match-head-commit eef93eeb83fcd2c33282d42f1580e3f4e8186e9e` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2`](https://github.com/zil-lang/zui/commit/e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2)（文件树 `c2855cab3197092c195854be73fa6bb5560b4708`，与获准候选 `eef93eeb^{tree}` 逐树一致；合入后主线 CI [Run #53161185696](https://github.com/zil-lang/zui/actions/runs/53161185696) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**（待 GM ② 与 GPT-6 确认 GPU 对齐净收益后再统一评估 ZUI 工具链升级）。
- **严格遵守合入规则**：以下 5 个在审高风险 PR（`#5`、`#8`、`#9`、`#7` 及叠层 `#10`）**全部保持 OPEN、未开启自动合并**；等待 GPT-6 复核签字并写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后，再逐一运行 `check_merge.py` 按受审 head SHA 合入。
- **下一位接手人**：**GPT-6**（第十五轮增量复核 `#5` 高 DPI 共享字形修复，以及并行的 `#8` W1、`#9` W3、`#7` W5、`#10` 交互式 3D HUD，并更新 `acceptance.md#merge-decisions`）

---

### 一、待 GPT-6 独立验收的五个高风险 PR 总表

| 工作线 | 仓库与 PR | 基线分支与完整 SHA | 新候选头完整 SHA | 远端双平台 CI 状态与链接 | 冲突与合入顺序说明 / 回退办法 |
|---|---|---|---|---|---|
| **W2 + W3（#5 高 DPI 共享字形回归修复）** | [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5) | `main` @ `e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2` | `e444580d815e3d031f7c63619eb198a5852cb1cb` | ⏳ **`in_progress`**（[Run #53166768480](https://github.com/zil-lang/zui/actions/runs/53166768480)；本地全仓 **271/271 PASS** = `tools/ci.sh` 257/257 + Vulkan 13/13 + HUD 1/1 + Win64 COFF 0 `dlopen`；前一次运行 `53164326148` 12/13 通过、仅 1 项在 2-vCPU runner 触 5s 默认超时，本头补齐 `LP_NUM_THREADS=2 --test-timeout-ms 30000` 重跑） | **优先合入**（已合入 `#6` 基线）；回退：单次反向 PR |
| **W1（框架自动脏信号日志 + `O(dirty_readers)` 免手写同步）** | [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8) | `main` @ `e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2` | `b95800ca9caf7a9fd3330664bb7bb91c7cece1fd` | ✅ **`2/2 PASS`**（[Run #53164941137](https://github.com/zil-lang/zui/actions/runs/53164941137)；本地 `tools/ci.sh` **255/255 PASS** + Win64 COFF 0 `dlopen`） | 仅改脏信号/同步区段，与 `#5` 仅在 `zui_controls`/`zui_inspector_core`/`zui_settings_panel` 非重叠行，Git 可自动合并；回退：单次反向 PR |
| **W3（真实 Wayland `zwp_text_input_v3` + AT-SPI2 D-Bus v1 + TSF/UIA）** | [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9) | `main` @ `e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2` | `7e89acd74b8f85707010e449bc7c877bc6ae2190` | ✅ **`2/2 PASS`**（[Run #53164948150](https://github.com/zil-lang/zui/actions/runs/53164948150)；本地 `tools/ci.sh` **256/256 PASS** + Weston 13 33/33 + `dbus-daemon` 实测） | **零冲突**（仅改 `zui_platform_linux` 与 `zui_platform_win32`）；回退：单次反向 PR |
| **W5（无 WebView 同源 TS 双端消费）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `main` @ `e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2` | `e1754091dbf1f5006469de0e44a65d3c7b5833fd` | ✅ **`2/2 PASS`**（[Run #53164687907](https://github.com/zil-lang/zui/actions/runs/53164687907)；本地 `tools/ci.sh` **253/253 PASS** + 9/9 DOM/原生桌面一致性） | **近零冲突**（仅新增 `apps/ts_native_host`/`examples/ts_same_source`/`tools/ts_dual_target` + 扩展 `zui_ts_bridge` + `tools/ci.sh`）；回退：单次反向 PR |
| **W2+W1+W5（正式交互式 3D 设置面板 HUD · 叠层集成分支）** | [`zil-lang/zui#10`](https://github.com/zil-lang/zui/pull/10) | `feat/w2-vulkan-gpu-batches-and-3d-hud` @ `e444580d815e3d031f7c63619eb198a5852cb1cb` | `44c0ad58726186429314ea7686f8f0bc64126291` | ⏳ **`in_progress`**（[Run #53166770058](https://github.com/zil-lang/zui/actions/runs/53166770058)；本地 `apps/vulkan_hud_host` **2/2** + `zui_vulkan_backend` **13/13** + `tools/ci.sh` **257/257 PASS**） | 严格仅改 `apps/vulkan_hud_host/`（4 文件，零核心包改动）；待 `#5` 合入 `main` 后重指向 `main` 补签合入；回退：单次反向 PR |

---

### 二、逐项实施证据、量化结果与诚实未验边界

#### 1. W2 + W3 · [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5)（新头 `e444580d815e3d031f7c63619eb198a5852cb1cb`，关闭第十四轮高 DPI 丢字回归）
- **架构根因修复（共享有效物理字号准备阶段，零模糊复用、零控件私乘 DPI）**：
  - `packages/zui_abi/lib.zil`：新增单一数学来源 `effective_glyph_pixel_size(logical_font_size_px, surface_scale, tx)`、`effective_glyph_pixel_size_q4(...)` 与纯数据结构 `GlyphRasterDemand`。
  - `packages/zui_2d/lib.zil`：新增 `collect_glyph_raster_demands(list, surface_scale)`（完整维护 `PushTransform`/`PopTransform` 变换栈，去重、跳过无效字体/空白字符与已有掩码）与 `DrawList.append_masks(...)`；`raster_glyph_run` 统一调用 `zui_abi.effective_glyph_pixel_size_q4`。
  - `packages/zui_text/lib.zil`：新增 `rasterize_glyph_demands(...)`，规范化 `GlyphRasterCache.get_or_rasterize` 尺寸并保证 FreeType 与回退空掩码全路径携带精确 `pixel_size_q4`。
  - `packages/zui_gfx/lib.zil`：`prepare_gpu_batches_from_draw_list` 统一调用 `zui_abi.effective_glyph_pixel_size` 与 `quantize_glyph_pixel_size_q4`。
  - `packages/zui_controls/lib.zil`：移除 `paint_node_recursive` 中提前按 `1.0x` 光栅化的逻辑，新增 `paint_controls_logical` 与共享 `prepare_draw_list_glyphs(dl~, scale, fonts~, raster_cache~)`（保留 `paint_controls` 1.0x 兼容包装）。
  - `packages/zui_inspector_core/lib.zil` & `packages/zui_settings_panel/lib.zil` & `packages/zui_vulkan_backend/lib.zil`：控件、时间轴刻度、中文轨标签全部只发逻辑 `GlyphRun`，在已知 `surface_scale` 的共享阶段统一调用一次 `prepare_draw_list_glyphs`；原第十四轮跨字号 `18px→48px→18px` 与在途 `destroy()` 保护测试原封保留。
- **高 DPI 100% / 125% / 200% 实测数据（FreeType 2 + HarfBuzz CJK，亮度阈值 `R,G,B > 160`）**：
  - **真实 `InspectorCore`**（`800×480` 逻辑视口，`baseline_a.zrec` + `candidate_c_diff108.zrec`，新增 `test_hidpi_shared_glyph_preparation_100_125_200`）：
    - `100%`（`800×480`）：顶部亮像素 `2147`，时间轴刻度/中文轨标签亮像素 `2152`，`masks=168`；
    - `125%`（`1000×600`）：顶部亮像素 **`2891`**（此前为 `0`），时间轴亮像素 **`3140`**，`masks=168`；
    - `200%`（`1600×960`）：顶部亮像素 **`6066`**（此前为 `0`），时间轴亮像素 **`7396`**，`masks=168`（单调增长，证实真实物理字号光栅化而非 1x 复用）。
  - **真实 `SettingsWorkbench`**（`560×420` 逻辑视口，新增 `test_settings_workbench_hidpi_100_125_200`）：
    - `100%`：`bright_px=2547`，`sample_q4=208`（`13.0px`）；`125%`：`bright_px=3480`，`sample_q4=260`（`16.25px`）；`200%`：`bright_px=7294`，`sample_q4=416`（`26.0px`）。
  - **真实 Vulkan Lavapipe GPU 回读**（纯逻辑 14px `'Z'`，0 预烘焙掩码，经共享 `zui_vk.prepare_draw_list_glyphs` 准备，新增 `test_r15_hidpi_shared_glyph_preparation_live_lavapipe`）：
    - `100%`（14.0px）：`29 px`，`8×9`，`degraded=0`；
    - `125%`（17.5px）：`80 px`，`11×13`，`degraded=0`；
    - `200%`（28.0px）：`199 px`，`18×20`，`degraded=0`；
    - `125% + PushTransform(scale(2.0))`（35.0px）：`327 px`，`22×26`，`degraded=0`。
- **未验边界**：远端 CI [Run #53166768480](https://github.com/zil-lang/zui/actions/runs/53166768480) 运行中；仍为 Software Vulkan（`llvmpipe`），物理独立 GPU 硬件性能待后续真机验证。

#### 2. W1 · [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8)（`b95800ca9caf7a9fd3330664bb7bb91c7cece1fd`，CI ✅ 2/2 PASS）
- **核心改动**：
  - `packages/zui_core`：`ReactiveGraph` 新增有界单调提交脏信号日志（`DirtySignalChange`、`DirtySignalBatch`、默认容量 4096 含安全压缩回退 `full_resync_required`、`dirty_log_cursor()`、`collect_dirty_signals_since(last_cursor)`、`graph_tag()`），在 `notify_sig_now` 与 `revoke_sig` 自动捕获所有已提交变更（`set_*`、合并批 `begin_batch`/`end_batch`、事务、`Draft.confirm`、`CmdHistory.undo`/`redo`），无变化写入/回滚记 `0` 条，支持多独立消费游标。
  - `packages/zui_controls`：`DeclarativeBinder` 自动跟踪游标/图标签/主题 ID 与受控开关脏队列；`sync_declarative_bindings` 委托 `sync_declarative_bindings_incremental`：无变化 `O(1)` 返回（`bindings_scanned == 0`），有变化仅扫受影响 `O(dirty_readers)` 绑定，`BindingSyncReport` 暴露诚实计数（`bindings_scanned`、`dirty_signals_count`、`used_incremental_dirty_path`、`total_registered_bindings`）。
  - **已删除的业务端重复同步样板**：`packages/zui_settings_panel` 移除 `perform_undo` / `invoke_semantics_action(SetValue)` / `on_commit` 的手工 `set_node_text` / `set_node_selection` / `pending_text_relayout_ids` 镜像，合并 `apply_dispatched_action` 中 7 处重复同步尾部为单一通道并新增 `perform_redo`；`packages/zui_inspector_core` 合并 `sync_ui_if_needed` 重复同步分支并用 `begin_batch`/`end_batch` 聚合多信号写入。
- **实测扫描对比**：51 绑定零提示场景 1 脏信号仅扫 **`1 / 51`**（空闲 **`0 / 51`**）；36 绑定双树独立游标场景各扫 **`1 / 36`**；`SettingsWorkbench` 单次主题/开关/滑块/Undo/Redo 仅扫 **`1..2 / >=8`**（空闲 **`0`**）；`InspectorCore` 主题/差异开关仅扫 **`1 / 2`**（空闲 **`0`**）。

#### 3. W3 · [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9)（`7e89acd74b8f85707010e449bc7c877bc6ae2190`，CI ✅ 2/2 PASS）
- **Wayland `zwp_text_input_v3` 真实二进制协议接入（`packages/zui_platform_linux`）**：接入 `WaylandLiveWindow` 实时发现、乱序绑定 `zwp_text_input_manager_v3` + `get_text_input`，完整实现 8 类请求编码与 6 类事件解码（含严格 `done(serial)` 序列号校验、防过期脏数据、`cancel -> delete -> commit -> preedit` 事务顺序、密码红线脱敏与 `close()` 逆序销毁）。
  - **真实 `AF_UNIX` `socketpair` 二进制回环**：验证中文预编辑 `"拼音"` → `done(1)` → 过期 `done(1)` 拒收 `"过期脏数据"` → `delete(1,0)` + `commit("中文输入")` + 清预编辑 → `done(2)` 得 `"你好中文输入"` → `leave` 清空未提交预编辑且不自动提交。
  - **真实无头 Weston 13 实测**：`zui_platform_linux` **33/33 PASS**，0 协议错；**如实报告** Weston 13.0.0 headless 仅广播 `zwp_text_input_manager_v1`（未广播 `v3` 与默认 `wl_seat`），`WaylandLiveWindow` 如实探测记录 `v3_advertised=false, v1_advertised=true` 而不误发 `v3` 操作码（在 Mutter/KWin/wlroots 等广播 `v3` 的合成器上自动绑定并激活）。
- **Linux AT-SPI2 / D-Bus v1 真实协议桥接（`packages/zui_platform_linux`）**：实现真实 `AT_SPI_BUS_ADDRESS`/`DBUS_SESSION_BUS_ADDRESS` 的内核 `AF_UNIX`（文件系统路径与抽象命名空间 `\0`）连通性探测（实测真实 `dbus-daemon --session` 与内核抽象套接字均 PASS，无头缺守护进程不崩溃），小端 D-Bus v1 二进制帧编解码、10 类 AT-SPI2 角色、64 位状态位集与 `Accessible`/`Action`/`Component`/`EditableText`/`Value` 分发器（严格核验 `tree_gen` + `BindingId`，旋转代次后返回 `StaleTree` + `ATSPI_STATE_DEFUNCT`）。
- **Win32 TSF/UIA 合同扩展（`packages/zui_platform_win32`）**：UTF-16 代理对安全 ACP 选区与组合态接口、UIA 动作与属性快照（16/16 PASS + Win64 COFF 0 `dlopen`）。
- **诚实边界**：Linux 侧已实跑真实 `AF_UNIX` 协议帧、真实 `dbus-daemon` 探测与无头 Weston 13；真实桌面 IBus/Fcitx5/Orca 联调与 Windows 真机 COM TSF/UIA 派发尚未在真实图形桌面会话验收。

#### 4. W5 · [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7)（`e1754091dbf1f5006469de0e44a65d3c7b5833fd`，CI ✅ 2/2 PASS）
- **单一真实 `.ts` 源码双端消费（零目标分支、零 WebView）**：
  - [`examples/ts_same_source/settings_card.ts`](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/examples/ts_same_source/settings_card.ts) 仅用便携子集（`defineComponent`/`sig`/`calc`/`h`/`zss`）实现中文标题 `"渲染与语言设置"`、受控开关、UTF-8 筛选输入、步进宽度条、节能禁用锁与派生状态，零 `if (isWeb)` 与 DOM/window 调用。
  - **Web DOM 目标**（`tools/ts_dual_target/dom_target.mjs`）与 **无 WebView 原生 ZUI 桌面宿主**（`apps/ts_native_host` + `tools/ts_dual_target/native_target.mjs`，经 `zui_ts_bridge` 类型化线批 → `ControlTree` → FreeType/HarfBuzz CJK → `SoftwareSurface` P6 PPM）共同执行同一 `.ts` 文件与 9 步交互脚本：**9/9 步状态、语义角色/标签/勾选/禁用/UTF-8 文本 `"渲染"` / 步进布局宽度 `200→240px` 100% 一致**；原生 PPM 产生真实像素变化（`13.02%` / `12.45%` / `2.16%`）；负面审计拒绝全部 Web-only API 与 `DomInnerHtml`（原生原子回滚 `rev_preserved=true`）。
- **诚实边界**：当前使用进程外 Node.js 22 零依赖 JSON-Lines 线批桥接与无头 `SoftwareSurface`/PPM 宿主，尚未嵌入进程内 QuickJS-NG C ABI 运行时，亦未接入原生窗口事件循环与 Windows 原生字体后端（`packages/zui_ts_bridge` 保持 100% 跨平台与 Win64 COFF 洁净）。

#### 5. W2 + W1 + W5 · [`zil-lang/zui#10`](https://github.com/zil-lang/zui/pull/10)（叠层于 `#5`，头 `44c0ad58726186429314ea7686f8f0bc64126291`）
- **正式交互式 3D 设置面板 HUD（Mode 3，仅改动 `apps/vulkan_hud_host/` 4 文件）**：
  - 同一持久 `SettingsWorkbench` 实例（`wb_rebuilds=1, zss_reparses=0`）直接运行在宿主拥有的 `VkDevice`/`VkQueue`/`VkRenderPass` 内（`zui_devices_created=0, zui_queues_submitted=0, zui_render_passes_ended=0, in_pass_uploads=0`）。
  - **Lavapipe 4 帧实跑读回指标（`llvmpipe`, Vulkan 1.4.318, FreeType 2 + HarfBuzz CJK）**：
    - 生命周期：`frames=4, host_submits=4, submitted=4, completed=4, reclaimed=4, in_flight_end=0`, `try_destroy() == Destroyed`；
    - 输入分流：面板内点击切换 `60Hz → 120Hz` 且 3D 相机 `yaw == 0.0` 不动（Frame 1→2 `diff_in_hud = 3448 px, diff_out_hud = 0 px`）；面板内滑块拖拽 `200→330px` + 中文 IME `"huazhi" → "极速画质"`（`ime_commits=1`）；面板外拖拽驱动 3D 相机旋转而不影响面板（Frame 2→3 `diff_out_hud = 139694 px, diff_in_hud = 7568 px`）；
    - 宿主在 ZUI HUD 之后同通道绘制的 3D 前景金标 4 帧全部完好覆盖在面板角之上；
    - Frame 4 在同一 `VkDevice`/`VkRenderPass` 上动态缩放至 `125%` HiDPI（`768×480 → 960×600`）：`gpu_ready_glyphs_f4=71, degraded=0, bright_text_px=848`。
- **诚实边界**：实跑于多帧软件 Vulkan（`llvmpipe`）与宿主驱动输入/离屏回读；物理 GPU 真机性能、持续 OS 窗口交换链循环留待下一里程碑。

---

### 三、独立复验命令（均使用本地已建 ZIL 编译器或 CI 固定版本 `13c78349`）

```sh
# 1. PR #5 (e444580d): 全仓 + 高 DPI 100%/125%/200% + Lavapipe 共享字形准备
git fetch origin pull/5/head:pr-5 && git checkout e444580d815e3d031f7c63619eb198a5852cb1cb
ZIL="$ZIL" bash tools/ci.sh
LP_NUM_THREADS=2 "$ZIL" test packages/zui_vulkan_backend --test-timeout-ms 30000 --json
LP_NUM_THREADS=2 "$ZIL" test apps/vulkan_hud_host --test-timeout-ms 30000 --json

# 2. PR #8 (b95800ca): W1 自动脏信号日志与 O(dirty_readers) 同步
git fetch origin pull/8/head:pr-8 && git checkout b95800ca9caf7a9fd3330664bb7bb91c7cece1fd
ZIL="$ZIL" bash tools/ci.sh

# 3. PR #9 (7e89acd7): W3 Wayland zwp_text_input_v3 + AT-SPI2 D-Bus v1 + Weston 13 探测
git fetch origin pull/9/head:pr-9 && git checkout 7e89acd74b8f85707010e449bc7c877bc6ae2190
ZIL="$ZIL" bash tools/ci.sh

# 4. PR #7 (e1754091): W5 无 WebView 同源 TS 双端一致性 + 原生 PPM 渲染
git fetch origin pull/7/head:pr-7 && git checkout e1754091dbf1f5006469de0e44a65d3c7b5833fd
ZIL="$ZIL" node --experimental-strip-types tools/ts_dual_target/verify_dual_target.mjs
ZIL="$ZIL" bash tools/ci.sh

# 5. PR #10 (44c0ad58, 叠层于 #5): Mode 3 交互式 3D 设置面板 HUD 4 帧实跑
git fetch origin pull/10/head:pr-10 && git checkout 44c0ad58726186429314ea7686f8f0bc64126291
LP_NUM_THREADS=2 "$ZIL" test apps/vulkan_hud_host --test-timeout-ms 30000 --json
"$ZIL" build apps/vulkan_hud_host --opt O2 -o /tmp/vulkan_hud_host && /tmp/vulkan_hud_host --interactive-hud --out-dir /tmp/hud_frames
```
