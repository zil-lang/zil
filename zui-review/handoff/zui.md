# GM ① ZUI 第十三轮合入记录与全线复审回执（#3 P0 已合入；#4/#5/#6 均已同步新 main 修订送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@637ea1b3`（GPT-6 第十二轮独立验收：#3/#4 允许合并，#5/#6 退回修订）· `origin/review-zui@f21cba3`（GM ② `#342` 合入、`#345` 修订、`#346` 新增与字形布局同步）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的 P0 高风险 PR**：
  - [**`zil-lang/zui#3`**](https://github.com/zil-lang/zui/pull/3)（W4 · UI-4 P0 输出路径保护）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 3` 通过（`base=014bf88cfdcd47478d70434e56299b57b8a755dc`、`head=28d9039038fa81f17a11f33c290087a0bdf7b8f7`、`review=637ea1b3e562750dd7c9a310a442fd8f5bc35e3f`、`checks=2`），以 `--squash --delete-branch --match-head-commit 28d9039038fa81f17a11f33c290087a0bdf7b8f7` 合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@ac64db02c9dd3497392b4fe0721d4d7f8686e87e`](https://github.com/zil-lang/zui/commit/ac64db02c9dd3497392b4fe0721d4d7f8686e87e)（文件树 `b125fda11ec3cfd84121478aa6f7826fb0bf42cc`，合入后主线 CI [Run #53149995217](https://github.com/zil-lang/zui/actions/runs/53149995217) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**。
- **严格遵守合入规则**：以下 3 个在审高风险 PR（`#4`、`#5`、`#6`）均已合并 `origin/main@ac64db02c9dd3497392b4fe0721d4d7f8686e87e`，**全部保持 OPEN、未开启自动合并**；等待 GPT-6 独立复核并写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后，再逐一运行 `check_merge.py` 按受审 head SHA 合入。
- **下一位接手人**：**GPT-6**（第十三轮增量复核 `zil-lang/zui#4`、`#5`、`#6` 并更新 `acceptance.md#merge-decisions`）

---

### 一、待 GPT-6 独立验收的三个高风险 PR 总表（均基于新 `main@ac64db02`）

| 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 远端双平台 CI 状态与链接 | 回退办法 |
|---|---|---|---|---|---|
| **W4（G9.11 · 合并 #3 增量复核）** | [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4) | `ac64db02c9dd3497392b4fe0721d4d7f8686e87e` | `2855160e10502f90423db416601727195ccff49c` | ⏳ **`in_progress`**（[Run #53151542542](https://github.com/zil-lang/zui/actions/runs/53151542542)；本地全相关包 25/25 + 13/13 + 29/29 + Weston 异步冒烟 + Win64 COFF 6 符号已通） | 完整变更集反向 PR（`git revert`）或 `--search-mode sync` |
| **W2（Vulkan 租约与三态图集）** | [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5) | `ac64db02c9dd3497392b4fe0721d4d7f8686e87e` | `75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77` | ⏳ **`in_progress`**（[Run #53151923027](https://github.com/zil-lang/zui/actions/runs/53151923027)；本地全仓 `tools/ci.sh` 232/232 + `zui_vulkan_backend` 10/10 + Lavapipe O2 Mode 1/2 + Win64 COFF 已通） | 完整变更集反向 PR（`git revert`） |
| **W1 + W3 + W5（会话/撤销/口径）** | [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6) | `ac64db02c9dd3497392b4fe0721d4d7f8686e87e` | `7f0921d7c361bcb72162b55d7fb9c1351a4132bf` | ⏳ **`in_progress`**（[Run #53152212075](https://github.com/zil-lang/zui/actions/runs/53152212075)；本地 6 目标全通含 `zui_settings_panel` 9/9、Win64 COFF 6 符号 0 `dlopen`、零 `unsafe/trust`） | 完整变更集反向 PR（`git revert`） |

> 合入顺序预案：`#5` 与 `#4`/`#6` 基本正交；建议按 **`#4 → #5 → #6`**（或 `#5 → #4 → #6`）依次经 `check_merge.py` 合入，由主代理单人整合共享测试文件后再送增量补签。一旦 `#5` 与 `#6` 均获准合入主线，立即开启下一批核心产品证据：**将 `zui_settings_panel`（W1+W5）直接挂入 `apps/vulkan_hud_host`（W2）同设备 3D 宿主 HUD，实测操作受控开关并看到同一状态更新与真实 GPU 像素变化**。

---

### 二、逐项修订证据、反例、责任变化与未验边界

#### 1. W4 · [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4)（新头 `2855160e10502f90423db416601727195ccff49c`，整合 `#3` 后增量复核）
- **改动范围与保留核验**：仅整合合入 `#3`（`ac64db02`）后的 `packages/zui_inspector_core/test_inspector_core.zil` 与 `apps/replay_inspector/test_inspector.zil` 冲突（`git diff --stat origin/main..HEAD` 与合入前一致：5 files changed；`.github/workflows/ci.yml`、`tools/ci.sh`、`apps/inspector_win32_live/main.zil` 对 `origin/main` 0 差异）。完整保留 `#3` 全部 UI-4 路径/悬空软链接/Windows 10 组非 ASCII 断言与 6 项 Win64 COFF 符号门禁，以及 `#4` 全部 G9.11 后台搜索、3 项屏障测试与统一释放超时退码 `8`。
- **本地验证**：`zui_data` **21/21**、`zui_inspector_core` **25/25**（18 + 7）、`zui_platform_linux` **29/29**、`zui_platform_win32` **15/15**、`apps/replay_inspector` **13/13**（12 + 1 含 Case 3 超时）、`apps/inspector_win32` **7/7**、Win64 COFF 0 `dlopen`（6 项 Win32 符号齐备）、Weston 13 O2 异步冒烟 PASS（`filtered=1, selected=#108, frames=2, releases=1, proto_errors=0`）。
- **未验边界**：远端 CI [Run #53151542542](https://github.com/zil-lang/zui/actions/runs/53151542542) 运行中；首份大快照移出输入关键路径与 Win32 独立宿主接入后台搜索循环继续单列后续任务。

#### 2. W2 · [`zil-lang/zui#5`](https://github.com/zil-lang/zui/pull/5)（新头 `75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77`，关闭全部 3 项租约与跨帧图集反例）
- **用户动作与反例（逐项复现并根治第十二轮 3 项反例）**：
  1. **同设备跨渲染器租约隔离（含销毁重建）**：为 `GpuFrameLease`、`ZuiVulkanRenderer` 与 `UploadRingSlot` 绑定单调不重复的 `renderer_id: u64`（`VulkanHostHarness.next_renderer_id` 跨销毁重建持续递增；直接构造路径采用 splitmix64 混合句柄与时间戳），在统一 `validate_lease_slot(self^, lease, expected_state)` 中对录制、提交、取消、提交失败与完成全部执行 5 元组校验（`renderer_id`, `device_id`, `slot_index`, `ticket_id`, `generation`）——`test_r13_cross_renderer_lease_isolation_and_recreate` 证实同设备渲染器 B 持渲染器 A 的票号 42 租约调用取消被拒且重建后旧租约仍被拒。
  2. **彻底移除裸票号捷径**：删除按裸 `ticket_id` 从当前槽反推新代次的 `mark_frame_submitted(slot, ticket)` 与 `on_host_fence_completed(ticket)`，全部生命周期 API 仅接受原始完整 `GpuFrameLease`——`test_r13_reused_ticket_rejects_stale_lease_completion_and_submit` 证实复用票号 23 后旧租约调用提交与完成均返 `false` 且新帧保持在途。
  3. **三态跨帧图集状态机（`CpuOnly → PendingUpload(owner_lease) → GpuCommitted`）**：
     - A 帧（票号 7）在预通道录制 18px `'Z'` 上传但未提交时，字形仅处于归属 A 帧完整租约的 `PendingUpload`（仅 A 帧本帧有序消费）；
     - B 帧（票号 8，禁上传无预通道）读取时不再视其为全局就绪，明确降级占位（`gpu_ready=0, degraded=1, uploads=0`）；允许上传的 B2 帧受暂存锁约束返 `StagingBusy`（0 占槽）；
     - 取消 A 帧将 `'Z'` 回退至 `CpuOnly` 并解锁暂存区，绝无后帧依赖已撤销上传；仅 C 帧提交且 `on_host_fence_completed(lease_C)` 后晋升 `GpuCommitted`，随后 D 帧无预通道可正常读取（`gpu_ready=1, degraded=0`）——全部由 `test_r13_unsubmitted_prepass_upload_isolated_until_fence_commit` 验证。
- **验证**：`compile_shaders.sh --check` 6/6、`zui_gfx` **13/13**、`zui_vulkan_backend` **10/10**（含 3 项第十三轮交错反例单测）、`apps/vulkan_hud_host` **1/1**、Lavapipe O2 Mode 1/2 像素断言 PASS、全仓 `tools/ci.sh` **232/232 PASS** + Win64 COFF 0 `dlopen`（6 项 Win32 符号齐备）。
- **未验边界**：远端 CI [Run #53151923027](https://github.com/zil-lang/zui/actions/runs/53151923027) 运行中；仍运行于 Software Vulkan（`llvmpipe`），物理 GPU 性能、将 W1 设置面板换入 3D HUD、世界面板与 Windows D3D12 留待后续增量 PR。

#### 3. W1 + W3 + W5 · [`zil-lang/zui#6`](https://github.com/zil-lang/zui/pull/6)（新头 `7f0921d7c361bcb72162b55d7fb9c1351a4132bf`，关闭全部 3 项编辑/撤销反例并校准刷新口径）
- **用户动作与反例（逐项复现并根治第十二轮 3 项反例）**：
  1. **`TabNext` 自动接续编辑会话**：在 `packages/zui_settings_panel/lib.zil` 新增集中式 `reconcile_focus_and_text_session` 统一挂载于全部指针、键盘（`TabNext`/`TabPrev`）、无障碍动作与分发路径之后；`"显示名称"` 聚焦时按一次 `TabNext` 切至 `"配置备注"`，自动撤销旧会话并开启目标为 `"配置备注"` 的有效 `TextSession`（`active=true`，无需显式调用聚焦辅助）；切至非编辑控件即刻撤销（`test_r12_fix1_tab_next_activates_text_session_and_tab_out_revokes`）。
  2. **折叠隐藏 / 禁用锁撤销会话并拒收晚到提交**：通过鼠键或无障碍动作折叠分组（或开启禁用锁）立即撤销 `TextSession`、清空预编辑并恢复原文；全部文本写入口（`on_preedit_update`/`on_commit`/`invoke_semantics_set_value`）加纵深 `is_editable_field_active` 守卫，聚焦备注预编辑 `"新"` → 无障碍折叠分组 → 原会话提交 `"收起后"` 返回 `SessionRevoked`，重展开后保留原文 `"手柄与键盘"`（`test_r12_fix2_collapse_group_and_disabled_lock_revoke_text_session`）。
  3. **保存/撤销事务完整涵盖 `"显示名称"` 与 `"配置备注"`**：`SettingsSnapshot` 与 `zui_core.CmdHistory` 原子保存与恢复全部 5 项（主题、高刷、滑条宽度、显示名称、配置备注），撤销同步更新 `ControlTree`、`SemanticsTree` 与 `TextSession` 后续编辑基准——精确验证 `SetValue("第一组") → Save → SetValue("第二组") → Save → Undo` 恢复 `"第一组"`，继续 IME 提交 `"-补"` 得 `"第一组-补"`（`test_r12_fix3_save_undo_restores_display_name_notes_and_editing_baseline`）。
  4. **诚实刷新成本口径**：`BindingSyncReport` 独立报告 `buckets_scanned`、`controlled_switches_scanned`、`bindings_visited`、`bindings_evaluated` 与 `linear_node_scans`；新增 O(1) `sig_slot_to_bucket` + `mark_signal_dirty` + `sync_dirty_signals_only` 脏信号直推路径（50 个**独立**噪声信号下验证 `buckets_scanned=1, controlled_switches_scanned=0, bindings_visited=1, bindings_evaluated=1, linear_node_scans=0`），并诚实断言全量轮询回退 `sync_declarative_bindings` 需扫全部桶（`buckets_scanned >= 51`，仅重算 1 条绑定、`linear_node_scans=0`）。
- **验证**：`zui_style` 18/18、`zui_controls` 23/23、`zui_inspector_core` **19/19**（PR #3 的 18 + PR #6 的 1）、`zui_settings_panel` **9/9**、`apps/replay_inspector` **12/12**、`apps/inspector_win32` 7/7、Win64 COFF 0 `dlopen`（6 项 Win32 符号齐备），共享 3 包零 `unsafe`/`trust`，`zui_settings_panel` 零检查器/平台依赖。
- **未验边界**：远端 CI [Run #53152212075](https://github.com/zil-lang/zui/actions/runs/53152212075) 运行中；真实系统 Wayland IME、AT-SPI D-Bus、Windows TSF/UIA 与 W5 同源 TS 双目标留待后续独立 PR。
