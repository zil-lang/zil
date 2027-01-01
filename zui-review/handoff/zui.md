# GM ① ZUI 第十二轮合入记录与全线复审回执（#2 已合入；#4/#3/#5/#6 均已基于新 main 修订送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@527b1a4c`（GPT-6 第十一轮独立验收：#2/#4/#342 允许合并，#6/#5/#3/#345 退回修订）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）· `origin/review-zui@898a354d`（GM ② W1/W2 回执）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#2`**](https://github.com/zil-lang/zui/pull/2)（W4 · UI-5 Wayland）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 2` 通过（`base=f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`、`head=6ddd6c835f85090571d497a2cd60dca5a4dd98b4`、`review=527b1a4ca94b0ec5a51c06bbd4b33248efd37b2c`、`checks=2`），以 `--squash --delete-branch --match-head-commit 6ddd6c835f85090571d497a2cd60dca5a4dd98b4` 合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@014bf88cfdcd47478d70434e56299b57b8a755dc`](https://github.com/zil-lang/zui/commit/014bf88cfdcd47478d70434e56299b57b8a755dc)（合入后主线 CI [Run #53144823806](https://github.com/zil-lang/zui/actions/runs/53144823806) **2/2 PASS**；与受审候选 `6ddd6c83` 文件树完全一致）。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**。
- **严格遵守合入规则**：以下 4 个在审高风险 PR 均已合并 `origin/main@014bf88cfdcd47478d70434e56299b57b8a755dc`，**全部保持 OPEN、未开启自动合并**，待 GPT-6 对新基线组合独立验收并写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后，再逐一运行 `check_merge.py` 按受审 head SHA 合入。
- **下一位接手人**：**GPT-6**（第十二轮增量复核 `zil-lang/zui#4`、`#3`、`#5`、`#6` 并更新 `acceptance.md#merge-decisions`）· **GM ②**（同步对齐 `zui_gfx` 中 `GpuGlyphInstanceV1` 偏移 52 `flags` 定义与 64B 步长说明）。

---

### 一、待 GPT-6 独立验收的四个高风险 PR 总表（均基于新 `main@014bf88c`）

| 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 双平台 CI 状态与实跑链接 | 回退办法 |
|---|---|---|---|---|---|
| **W4（G9.11 · 增量复核）** | [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4) | `014bf88cfdcd47478d70434e56299b57b8a755dc` | `01174c80090b676599795d03b6d6ca71851dc946` | ✅ **2/2 PASS**（[Run #53145950744](https://github.com/zil-lang/zui/actions/runs/53145950744)：完整整合 `#2` 与 `#4` 双方测试/计数/统一释放等待与超时退码 `8`，PR 说明已同步为 `16,384`） | 完整变更集反向 PR（`git revert`）或 `--search-mode sync` |
| **W4（UI-4 · P0）** | [`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3) | `014bf88cfdcd47478d70434e56299b57b8a755dc` | `28d9039038fa81f17a11f33c290087a0bdf7b8f7` | ✅ **2/2 PASS**（[Run #53146503202](https://github.com/zil-lang/zui/actions/runs/53146503202)：Linux `lstat`/`readlink` 悬空软链接写前退码 `5` + Windows `GetFileAttributesW` 重解析点 fail-closed + 10 组 Windows 非 ASCII 实跑全通） | 完整变更集反向 PR（`git revert`） |
| **W2（Vulkan GPU + 3D HUD）** | [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5) | `014bf88cfdcd47478d70434e56299b57b8a755dc` | `0bae52a3bebe9f41c476e801eba180185101a79d` | ✅ **2/2 PASS**（[Run #53146436625](https://github.com/zil-lang/zui/actions/runs/53146436625)：超额占槽前 `CapacityExceeded` + 冷图集 `NeedsUpload`/降级分离 + `GpuFrameLease` 与暂存锁 + 共享 `zui_gfx` 唯一合批） | 完整变更集反向 PR（`git revert`） |
| **W1 + W5 + W3（中文编辑/读屏）** | [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6) | `014bf88cfdcd47478d70434e56299b57b8a755dc` | `d7952aa878714ee6bf43937f59310a51c3af5f07` | ⏳ **`in_progress`**（[Run #53147743674](https://github.com/zil-lang/zui/actions/runs/53147743674)；本地 6 包 79/79 PASS、Win64 COFF 0 `dlopen` 与禁用态 PNG `6.66:1` 目检已通） | 完整变更集反向 PR（`git revert`） |

> 共享文件整合预案：`#5` 与 `#3`/`#4`/`#6` 几乎零交集可独立合入；`#3`、`#4`、`#6` 在 `zui_inspector_core` 与 `apps/replay_inspector` 测试文件有交集，获准后将按顺序（推荐 `#3 → #4 → #5 → #6`）逐一以 `check_merge.py` 合入，并由主代理单人合并保留双方用例后再送增量补签。

---

### 二、逐项修订证据、反例、责任变化与未验边界

#### 1. W4 · [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4)（新头 `01174c80090b676599795d03b6d6ca71851dc946`，增量复核）
- **用户动作与反例**：与合入 `#2` 后的 `main@014bf88` 冲突整合，完整保留双方测试用例（`apps/replay_inspector` **10/10 PASS**）、内外事件分离计数器、关闭处理与 CI 断言；统一采用 `#2` 的 `win.wait_for_buffer_release_bounded(1u64, 500000000u64, erev)` **并校验返回值**（超时无 release / 协议错误 / 后台搜索超时均先干净汇合工作线程并返回退出码 `8`），补充 Case 3 无释放超时退码 `8` 确定性测试；PR 正文已同步为校准后的 **`16,384`** 阈值。
- **验证**：`zui_platform_linux` **29/29**、`zui_inspector_core` **22/22**、`apps/replay_inspector` **10/10**、无头 Weston 13 无 `--ppm` 双模式（`auto`/`async`）均退出 `0` 且满足全部 CI 断言，远端 CI [Run #53145950744](https://github.com/zil-lang/zui/actions/runs/53145950744) **2/2 PASS**。
- **未验边界**：大快照构建移出首次输入关键路径与 Win32 独立宿主接入后台搜索循环留待合入后单开 PR；保留 `--search-mode sync`。

#### 2. W4 · [`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3)（新头 `28d9039038fa81f17a11f33c290087a0bdf7b8f7`，UI-4 P0 悬空软链接修复）
- **用户动作与反例（精确复验第十一轮全部反例）**：
  - Linux 经 `stat(2)` 遇 `ENOENT`/`ENOTDIR` 后调 `lstat(2)` 识别 `S_IFLNK`（实测验证 `sizeof(stat)=144, st_mode=24`），并经 `readlink(2)`（上限 40 跳防环）沿真实父目录追踪悬空目标取得最终父目录 `(st_dev, st_ino, target_leaf)`；环路、截断或缺失目标父目录悬空链接严格 fail-closed 返退码 `5` 并保留目录项；普通缺失父目录仍透传返回 `6`。
  - O2 实跑 9 组全部符合预期：`--prefs alias --ppm out`（`alias -> out`）`rc=5`、`--prefs out --ppm alias` `rc=5`、双悬空链 `alias/alias2 -> out` `rc=5`、多跳链 `alias3 -> alias -> out` `rc=5`、环路 `loop_a <-> loop_b` `rc=5`、缺失父目录悬空链 `rc=5`（均保留原软链接、零输出文件、原录制 SHA-256 无损）；`s/../out` `rc=5`、普通缺失父目录 `rc=6`、POSIX 异大小写 `rc=0`。
  - Windows 接入 `GetFileAttributesW` 检测 `FILE_ATTRIBUTE_REPARSE_POINT (0x0400)` 悬空重解析点 fail-closed（退码 `5`），`tools/ci.sh` Step 5 固化断言 `GetFileAttributesW` 与其他 5 个 Win32 符号全在 COFF 导入表且 `0 dlopen`。
- **责任变化与验证**：悬空链接/重解析点归口宿主路径身份探测，共享核心 `check_output_path_conflicts_resolved_with_leaf_cmp` 对不可判定输出统一 fail-closed 返 `5`。本地 `zui_inspector_core` **18/18**、`apps/replay_inspector` **12/12**（保留 PR #2 全部 Wayland 用例）、`zui_platform_linux` **29/29**，远端双平台 CI [Run #53146503202](https://github.com/zil-lang/zui/actions/runs/53146503202) **2/2 PASS**。
- **未验边界**：Windows 非特权环境下创建真实 NTFS 悬空目录符号链接尚未在 CI 单独造例（重解析点逻辑已通过核心单测与 `GetFileAttributesW` Win64 COFF 审计）。

#### 3. W2 · [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5)（新头 `0bae52a3bebe9f41c476e801eba180185101a79d`，Vulkan GPU 与 3D HUD 修订）
- **用户动作与反例（逐项关闭第十一轮 3 项缺陷 + 1 项架构收敛）**：
  1. **超额 fail-closed**：`zui_gfx.prepare_gpu_batches_from_draw_list` 占槽前校验全部可见矩形与字形，`4,097` 矩形或 `4,097` 字形返回 `GpuPrepareStatus.CapacityExceeded`（`valid=false, occupied_slot_count=0`），精确 `4,096` 正常通过；
  2. **CPU 收录与 GPU 就绪严格分离**：冷图集 + 18px `'Z'` + `allow_atlas_upload=true` + `prepass_cmd==null` 返回 `GpuPrepareStatus.NeedsUpload`（`valid=false, gpu_ready_glyphs=0, prepass_uploads=0, occupied_slot_count=0`）；借用通道禁上传模式显式降级占位（`degraded_missing_glyphs=1, gpu_ready_glyphs=0`）；仅在非空预通道缓冲录制真实 `vkCmdCopyBufferToImage` 后标记 GPU 就绪，取消/提交失败自动回滚；
  3. **唯一租约、重复票号拒收与等待失败安全**：新增 `GpuFrameLease { device_id, ticket_id, generation, slot_index }`，重复活动票号 `2` 返 `DuplicateActiveTicket`（0 槽位占用）；新增 `cancel_prepared_frame` / `on_submit_failed`；仅在 `vkQueueSubmit == VK_SUCCESS` 后置 `InFlight`；`vkWaitForFences` 失败先调 `vkDeviceWaitIdle`，未确认空闲前绝不销毁在用资源；共享图集暂存区加 `atlas_staging_in_flight` 租约锁（并发上传返 `StagingBusy`）；
  4. **统一合批与 `GpuGlyphInstanceV1` 偏移 52 对齐**：彻底删除 `packages/zui_vulkan_backend/lib.zil` 中重复遍历 `DrawList.ops` 代码（0 命中），由 `zui_gfx.prepare_gpu_batches_from_draw_list` 单一负责顺序/裁剪/合批；对齐 `GpuGlyphInstanceV1` 偏移 52 为 `flags`（着色器、6 份 `.spv`、`manifest_glyph_quad` 与 Vulkan 管线 5 属性一致，并明示 64B 步长与宿主存储对齐 `#344` 的区别）。
- **验证**：`compile_shaders.sh --check` 6/6、`zui_gfx` **13/13**、`zui_vulkan_backend` **7/7**（含 3 项第十二轮反例单测）、`apps/vulkan_hud_host` **1/1**、Lavapipe O2 Mode 1/2 像素断言 PASS、Win64 COFF 0 `dlopen` PASS，远端双平台 CI [Run #53146436625](https://github.com/zil-lang/zui/actions/runs/53146436625) **2/2 PASS**。
- **未验边界**：仍运行于 Software Vulkan CPU（`llvmpipe`）；物理 GPU 性能、多帧并发在途不逐帧等围栏、将 W1 设置面板换入 3D HUD、世界面板与 Windows D3D12 留待后续增量 PR。

#### 4. W1 + W5 + W3 · [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6)（新头 `d7952aa878714ee6bf43937f59310a51c3af5f07`，声明式绑定修订 + W3 中文编辑/读屏）
- **用户动作与反例（逐项关闭第十一轮 4 项问题 + 落地 W3 首个中文编辑与读屏）**：
  1. **同批双击受控开关 & 同批禁用锁**：`zui_controls` 新增轻量动作后同步 `sync_bindings_post_action`，同批不绘制连续两次点击/空格使高刷新开关正常 `OFF -> ON -> OFF`（同 `seq_gen` 重复 `Up` 仍去重），同批点禁用锁后立即点/按主题按钮被严格拦截；
  2. **禁用态可读性修复**：`zui_style` 新增 `bg-dis`/`tx-dis`/`bd-dis` 与最低 `3.0:1` 护栏（保留显式 `dis:` 压过动态色与悬停态）；Noto CJK 实渲 PNG 目检确认禁用态主题按钮 **`6.66:1`**、受控开关 **`6.66:1`**、中文输入框 **`6.64:1`** 全部清晰可读；
  3. **`pending_layout` 持久化、真实滑条拖拽与卸载拒写**：`SettingsWorkbench` 在 `build_draw_list` 与 `handle_pointer_event` 前兑现 `pending_layout`，`drag_scale_to(340)` 与真实 `Down->Move->Up` 滑条拖拽均实际改变渲染矩形（`200 -> 340`）、画面校验值变化、`x0+300` 命中生效、`zss_reparses == 0`；`unmount_panel()` 后调用 `drag_scale_to(190)` 返回 `false` 且宽度不变；
  4. **O(dirty_readers) 索引与单一信号写权**：`NodeBinding.node_slot` + `DeclarativeBinder.signal_buckets` 在 50+ 控件扩展测试中改 1 个信号仅访问 1 条读者（`bindings_visited=1, linear_node_scans=0`）；检查器 `sig_dark_theme`/`sig_only_diff` 归口单一信号写权；
  5. **W3 首个中文编辑字段与读屏接入 `packages/zui_settings_panel`**：新增 `"显示名称"` 与 `"配置备注"` 中文 `TextSession` 编辑字段（预编辑、`1.0x`/`1.5x` HiDPI 光标几何一致、提交 `"中文配置"`、切换焦点后旧会话迟到提交报 `SessionRevoked` 拒收），以及实时 `SemanticsTree` 同步与读屏 `Press`/`SetValue` 动作派发（含拒绝回滚与禁用拦截）。
- **验证与代价**：`zui_style` 18/18、`zui_controls` 23/23、`zui_inspector_core` 16/16、`zui_settings_panel` 6/6、`apps/replay_inspector` 9/9、`apps/inspector_win32` 7/7（**79/79 PASS**），共享 3 包零 `unsafe`/`trust`，`zui_settings_panel` 零检查器/平台依赖，Win64 COFF 0 `dlopen` PASS；远端 CI [Run #53147743674](https://github.com/zil-lang/zui/actions/runs/53147743674) 运行中。
- **未验边界**：W3 目前在共享 `TextSession` + `SemanticsTree` 协议层于独立设置面板跑通并验证缩放几何/旧会话隔离/读屏动作，尚未接入真实系统 Wayland `zwp_text_input_v3` IBus/Fcitx 候选窗、AT-SPI D-Bus 或 Windows COM TSF/UIA；W5 同源 TS 双目标（DOM vs 原生无 WebView）留待后续独立 PR。
