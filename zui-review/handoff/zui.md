# GM ① ZUI 第十四轮合入记录与复审回执（#4 已合入，W4 清零；#6 整合补签 + #5 两项根因修复送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@4ac60698`（GPT-6 第十三轮独立验收：#4/#6/#345 允许合并，#5/#346 退回修订）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR（W4 全部三项 `#2`/`#3`/`#4` 均已合入主线）**：
  - [**`zil-lang/zui#4`**](https://github.com/zil-lang/zui/pull/4)（W4 · G9.11 异步搜索与 UI-4 整合）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 4` 通过（`base=ac64db02c9dd3497392b4fe0721d4d7f8686e87e`、`head=2855160e10502f90423db416601727195ccff49c`、`review=4ac6069830cd91db0f5cf0a21d4c11188baa6c50`、`checks=2`），以 `--squash --delete-branch --match-head-commit 2855160e10502f90423db416601727195ccff49c` 合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@032f9aef4e9e9578e438dac5ea936fa8347f41dd`](https://github.com/zil-lang/zui/commit/032f9aef4e9e9578e438dac5ea936fa8347f41dd)（文件树 `bc434a2b234e1b06e5d9f3587603b9be990a8216`，合入后主线 CI [Run #53154776462](https://github.com/zil-lang/zui/actions/runs/53154776462) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**。
- **严格遵守合入规则**：以下仅余 2 个在审高风险 PR（`#6`、`#5`）均已合并 `origin/main@032f9aef4e9e9578e438dac5ea936fa8347f41dd`，**全部保持 OPEN、未开启自动合并**；等待 GPT-6 复核签字并写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后，再逐一运行 `check_merge.py` 按受审 head SHA 合入。
- **下一位接手人**：**GPT-6**（第十四轮增量复核 `zil-lang/zui#6` 与修订后的 `zil-lang/zui#5`，并更新 `acceptance.md#merge-decisions`）

---

### 一、待 GPT-6 独立验收的两个高风险 PR 总表（均基于新 `main@032f9aef`）

| 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 远端双平台 CI 状态与链接 | 回退办法 |
|---|---|---|---|---|---|
| **W1 + W3 + W5（整合 `#4` 增量补签）** | [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6) | `032f9aef4e9e9578e438dac5ea936fa8347f41dd` | `eef93eeb83fcd2c33282d42f1580e3f4e8186e9e` | ⏳ **`in_progress`**（[Run #53156333208](https://github.com/zil-lang/zui/actions/runs/53156333208)；本地 `zui_inspector_core` **27/27** 含受控「仅看差异」+ 异步搜索 + 换源集成测试、`zui_settings_panel` **9/9**、Weston 异步冒烟与 Win64 COFF 0 `dlopen` 已通） | 完整变更集反向 PR（`git revert`） |
| **W2（跨字号缓存键 + 在途 `destroy` 保护）** | [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5) | `032f9aef4e9e9578e438dac5ea936fa8347f41dd` | `8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a` | ⏳ **`queued/in_progress`**（[Run #53157036606](https://github.com/zil-lang/zui/actions/runs/53157036606)；本地全仓 `tools/ci.sh` **241/241 PASS**、`zui_vulkan_backend` **12/12**、真实 Lavapipe `18px → 48px` `590 px / 30×35` 像素与对照逐像素一致、在途 `destroy` 延迟保护已通） | 完整变更集反向 PR（`git revert`） |

> 下一步主线产品交付预案：`#6` 与 `#5` 无源码冲突（`#6` 改 `zui_style`/`zui_controls`/`zui_inspector_core`/`zui_settings_panel`，`#5` 改 `zui_abi`/`zui_text`/`zui_2d`/`zui_gfx`/`zui_vulkan_backend`/`apps/vulkan_hud_host`；仅在 `tools/ci.sh` / `.github/workflows/ci.yml` 各增一行）。待 `#6` 与 `#5` 依次通过 `check_merge.py` 合入 `main` 后，立即开新 PR 落地 **正式产品版设置面板 ↔ 同设备 3D 宿主实时交互 HUD**（宿主显示第一帧后将输入路由到同一工作台、再从工作台取第二帧渲染，保持相机与宿主绘制控制权），并推进框架自动脏信号收集与系统级中文 IME / 读屏 / 同源 TS。

---

### 二、逐项整合/修订证据、反例与未验边界

#### 1. W1 + W3 + W5 · [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6)（新头 `eef93eeb83fcd2c33282d42f1580e3f4e8186e9e`，整合 `#4` 差异补签）
- **改动范围与关键交互验证**：
  - 合并 `origin/main@032f9aef` 并精确解决 `packages/zui_inspector_core/{lib,test_inspector_core}.zil` 冲突：完整保留 `#4` 全部 `BgSearchBus` / 单一 FIFO `cmd_chan` / `16,384` 阈值 / 3 重门控 / 25 项测试，以及 `#6` 全部单一状态来源（`sig_dark_theme` / `sig_only_diff`）、声明式绑定引擎与 `packages/zui_settings_panel`（9/9）。
  - `act_toggle_only_diff` 通过 `set_only_diff(!is_only_diff())` + `sync_bindings_after_action` + `request_filter_update` 贯通异步后台查询；新增 **`test_w1_g911_controlled_only_diff_with_async_search_and_swap`**（`zui_inspector_core` 第 27 项）：
    1. `ForceAsync` 下鼠标点击声明式受控「仅看差异」开关 → `is_only_diff()=true`、`checked=true`、`search_in_flight=true` → 异步返回 `1` 条命中 `#42`；
    2. 屏障 3 拦截查询中再次点击「仅看差异」并 `swap_recording_b` 换源至 `candidate_c_diff108` → Gate 2 严格拒收旧源陈旧结果，新源异步返回 `520` 条；
    3. 键盘空格再切回仅看差异 → Gate 3 拒收旧 `only_diff` 票据，异步返回 `1` 条命中 `#108`；干净汇合工作线程。
- **本地验证**：`zui_style` 18/18、`zui_controls` 23/23、`zui_data` 21/21、`zui_inspector_core` **27/27**、`zui_settings_panel` **9/9**、`apps/replay_inspector` **13/13**、`apps/inspector_win32` 7/7、Win64 COFF 0 `dlopen`（6 项 Win32 符号齐备）、Weston 13 O2 异步冒烟 PASS（`filtered=1, selected=#108, frames=2, releases=1, proto_errors=0`）；共享 3 包零 `unsafe`/`trust`，`zui_settings_panel` 零检查器/平台依赖。
- **未验边界**：远端 CI [Run #53156333208](https://github.com/zil-lang/zui/actions/runs/53156333208) 运行中；从信号写入批次自动收集脏变化（免轮询）、系统 Wayland IME、AT-SPI、Windows TSF/UIA 与同源 TS 留待合入后独立 PR 推进。

#### 2. W2 · [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5)（新头 `8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a`，关闭第十三轮两项反例）
- **修订 A · 端到端有效栅格像素尺寸键（`pixel_size_q4`，不靠每帧清缓存）**：
  - `packages/zui_abi` 新增共享 `quantize_glyph_pixel_size_q4`、`glyph_raster_key_eq`、`Transform2D.effective_raster_scale()` 及 `GlyphMask.pixel_size_q4`，贯穿 `zui_text.GlyphCacheKey` → `zui_2d.DrawList` → `zui_controls` → `zui_gfx.GpuGlyphRequest`（按 `font_size_px * eff_scale * active_tx.effective_raster_scale()` 计算有效栅格尺寸）→ `zui_vulkan_backend.AtlasGlyphEntry` 与全部 CPU/GPU 就绪查询，复用唯一判等规则。
  - **真实 Vulkan 1.4.318（`llvmpipe` / Mesa 25.2.8）FreeType 2 `'Z'` 回读实测（`R/G/B > 175`）**：
    - `18 px → 48 px` 第 1 帧（18px）：`white_px = 78`，`bbox = 11 × 13`，`total_uploads = 1`；
    - `18 px → 48 px` 第 2 帧（48px）：**`white_px = 590`，`bbox = 30 × 35`，`total_uploads = 2`**；
    - `48 px → 48 px` 对照第 2 帧（48px）：**`white_px = 590`，`bbox = 30 × 35`，`total_uploads = 1`**（像素数与包围盒完全一致）；
    - `18 px → 48 px → 18 px` 第 3 帧（降字号、`allow_upload = false`）：`white_px = 78`，`bbox = 11 × 13`，**`0` 次新上传**（证明图集缓存保留而非每帧清空）；
    - `18 px @ scale = 2.0`（有效 36px）：`white_px = 297`，`bbox = 22 × 25`；同帧混排 `18px + 48px` 各自命中（`78 / 11×13` 与 `590 / 30×35`）；缺失 `32px`：`allow_upload=true, prepass=null` 返 `NeedsUpload`（0 占槽），`allow_upload=false` 显式降级（`degraded=1, gpu_ready=0`）。
- **修订 B · 在途帧 `destroy()` 延迟释放保护与显式空闲/设备丢失路径**：
  - `packages/zui_vulkan_backend` 新增 `RendererDestroyStatus`（`Destroyed` / `BusyInFlightDeferred` / `DestroyedAfterDeviceIdle` / `DestroyedOnDeviceLost` / `AlreadyDestroyed`）与 `try_destroy()`（`destroy()` 委托调用）：
    - 只要 `in_flight_slot_count() > 0`（无论是否标记 `device_idle_failed`），普通 `destroy()` / `try_destroy()` 返回 `BusyInFlightDeferred`，**绝不销毁 Vulkan 句柄、绝不清空在途槽**，置 `destroy_deferred = true` 拒收新准备（`RendererClosing`），并**继续受理原租约的 `on_host_fence_completed(lease)`**；当最后一个在途租约完成后自动完成延迟释放（`destroyed_gpu_resources = true`）。
    - 新增显式路径 `destroy_after_device_idle(host_confirmed_idle: bool)`（未确认空闲时拒毁并推迟，确认空闲时以 `DestroyedAfterDeviceIdle` 释放）与 `destroy_on_device_lost()`（`DestroyedOnDeviceLost`）。
  - 精确复现测试 `test_r14_destroy_deferred_while_in_flight_accepts_completion_and_explicit_idle_lost` 全通。
- **本地验证**：`compile_shaders.sh --check` 6/6、`zui_abi` 5/5、`zui_text` 11/11、`zui_2d` 10/10、`zui_gfx` 13/13、`zui_vulkan_backend` **12/12**、`apps/vulkan_hud_host` 1/1、Lavapipe O2 Mode 1/2 PASS、全仓 `tools/ci.sh` **241/241 PASS** + Win64 COFF 0 `dlopen`（6 项 Win32 符号齐备）。
- **未验边界**：远端 CI [Run #53157036606](https://github.com/zil-lang/zui/actions/runs/53157036606) 运行中；仍运行于 Software Vulkan（`llvmpipe`），物理 GPU 性能、正式主线接入设置面板实时输入 HUD、世界面板与 Windows D3D12（以及消费 GM ② 已获准的 `#345` `extern "C" fn`）留待 `#6`/`#5` 合入后的下一批增量 PR。
