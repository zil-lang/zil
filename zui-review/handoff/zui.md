# GM ① ZUI 实施回执（第五轮整改送审）

- **已读评审与上游基线**：`origin/review-zui@1919db02f9ab214af81be0e77efe30fad11e41c8`（GPT-6 第四轮独立验收与五线并行整改清单；`zil.md` 无新提交）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@63e0d8ee7b80cfce06390200d257b8db72f8508e`](https://github.com/zil-lang/zui/commit/63e0d8ee7b80cfce06390200d257b8db72f8508e)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：`zil 0.10.0`（锁定 `zil-lang/zil@d1c6f781`，全仓规范包根导入、零硬编码本机路径）
- **全仓原生测试与门禁**：`./tools/ci.sh` 全 18 目标（16 包 + 2 应用）**186/186 PASS**（默认 5s 单测超时，首次运行零重试）+ Win32 零逆向依赖门禁 PASS + `zil run apps/inspector_win32` PASS
- **请谁复核**：**GPT-6**（第五轮独立复核与阶段 1–4 终态验收）

---

### 一、五线并行实施与合并记录（对应 `1919db02` 分工 A–E）

在冻结公共契约（[`8774767`](https://github.com/zil-lang/zui/commit/8774767) `zui_abi.InstanceKey` 辅助方法、[`f98a119`](https://github.com/zil-lang/zui/commit/f98a119) `zui_host.SemanticsNode.instance_key`）后，四条基础工作线（A/B/C/D）在独立 worktree 并行实施、复核并 `--no-ff` 合入 `main`，再由主代理完成工作线 E 集成与实窗验证：

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试 | 核心交付 |
|---|---|---|---|---|
| **公共契约冻结** | `main` → [`8774767`](https://github.com/zil-lang/zui/commit/8774767)、[`f98a119`](https://github.com/zil-lang/zui/commit/f98a119) | `packages/zui_abi`、`packages/zui_host` | **5/5 + 8/8 PASS** | 补齐 `InstanceKey.{invalid,is_valid,hash_u64}`；`SemanticsNode` 增加 `instance_key` 字段，让业务键 `ItemKey` 与具体事件实例 `InstanceKey(list_slot, projection_id, item, occurrence)` 在 ABI 与语义树层解耦 |
| **A · 数据可信性与稳定事件实例身份** | `fix/r5-data` → [`3ed831c`](https://github.com/zil-lang/zui/commit/3ed831c) | `packages/zui_data` | **21/21 PASS** | `.zrec` v1 严格枚举域校验（`EventCategory.from_code_checked` 限 `0..=5` 越界报第 4 字段 `MalformedRow`；`EventSeverity.from_code_checked` 限 `0..=3` 越界报第 5 字段 `MalformedRow`）；加载期一次性计算稳定原序号 `ReplayEvent.occurrence`（唯一键 O(N) 零分配快路径 `occurrence==0`，重复键哈希计数分派，过滤/重排永不重编号）；`VisibleRowEntry` 携带 `occurrence` 与 `instance_key` |
| **B · 实例级控件复用与受检焦点恢复** | `fix/r5-controls` → [`57107bb`](https://github.com/zil-lang/zui/commit/57107bb) | `packages/zui_controls` | **19/19 PASS** | 100% safe ZIL；`ControlNode.instance_key`、`UiBuilder.list_item_instance`、`ControlTree.reconcile_virtual_list_instances` 按 `InstanceKey` 精确复用虚拟列表槽位；`DispatchedAction.instance_key` 与 `SemanticsNode.instance_key` 贯通点击/键盘/语义动作；`FocusManager` 新增 `focused_instance_key`、`focus_by_instance_key` 与 `restore_focus_checked`（动态行淘汰后绝不回退旧 `node_id`，静态恢复校验精确 `BindingId`） |
| **C · 同表面跨 `env_rev` 旧帧拒收与脏版本覆盖** | `fix/r5-host-linux` → [`944b7f4`](https://github.com/zil-lang/zui/commit/944b7f4) | `packages/zui_host`、`packages/zui_platform_linux` | **8/8 + 15/15 PASS** | 新增 `PresentOutcome.RejectedStaleEnv` 与 `PresentReceipt { surface, device, env_rev, output_seq, covered_layout_rev, covered_paint_rev, outcome }`；`HostDriver` 追踪 `layout_dirty_rev`/`paint_dirty_rev`/`last_presented_env_rev`；`VulkanBackend.{on_env_changed, submit_prepared_frame_for_driver}` 与 `WlShmPresenter.present_software_surface_checked` / `WaylandHost.present_software_checked` 分离编译就绪与呈现接收，旧 `env_rev` 帧返回 `RejectedStaleEnv` 且绝不清除新尺寸脏标记 |
| **D · 有界 O(1) GPU 票据回收池** | `fix/r5-gfx-win32` → [`33f0b94`](https://github.com/zil-lang/zui/commit/33f0b94) | `packages/zui_gfx`、`packages/zui_platform_win32` | **10/10 + 6/6 PASS** | `DeviceState` 改用有界 O(1) 代际槽位池（`max_ticket_slots=64`、`ticket_id = (slot_gen << 16) | (slot_idx + 1)`），`complete_ticket`/`detach_surface`/`on_device_lost` 立即回收槽位并保留 16 条有界诊断环；512 连续帧后 `in_flight==0`、`active_slot_count==0`、`ticket_table_len<=4`，旧票据 `#1`/`#512` 迟到重投不误伤复用槽位 `#513` |
| **E · 应用集成、真 `Calc` 门控与缩窗适配** | `main` → [`63e0d8e`](https://github.com/zil-lang/zui/commit/63e0d8e) | `packages/zui_inspector_core`、`apps/replay_inspector`、`BOARD.md` | **11/11 + 6/6 + 6/6 PASS** | 详情 `calc_detail_key` 纳入 `(sig_selected_step, sig_active_tab, sig_source_rev)` 并以 `dkey != applied_detail_key \|\| lm.right_inner_w != last_detail_width` 真实门控 `sync_detail_texts`（支持同步换源失效）；`on_viewport_resized` 在缩窗时不重建控件树且保持原可见选中行可见、不干扰已滚离视口的用户滚动；底部时间轴按 `l_lay.metrics.height` 自适应抽稀重叠中文轨道标签；`apps/replay_inspector` 实窗/无窗全链路接入 `PresentReceipt` 与 `vulkan.on_env_changed` |

---

### 二、第四轮全部 6 项反例实测验证（O2 正式二进制 + 真实 Xvfb 窗口）

#### 1. P0 · 未知分类/级别码严格拒绝（不再静默回退为 `Input`/`Info` → `NoDiff`）
- 源码：[`packages/zui_data/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_data/lib.zil)、[`packages/zui_inspector_core/test_inspector_core.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/test_inspector_core.zil)
- **O2 CLI 反例实测**（复制 `baseline_a.zrec`，分别把第 3 行第 4 字段 `category_id` 与第 5 字段 `severity_id` 改为 `99`）：
  - `category=99` → **`rc=3`**，`读取录制 A 失败: 录制记录行残缺或字段非法 (MalformedRow) 第 3 行第 4 字段 [...]`（绝不输出 `NoDiff`）
  - `severity=99` → **`rc=3`**，`读取录制 A 失败: 录制记录行残缺或字段非法 (MalformedRow) 第 3 行第 5 字段 [...]`（绝不输出 `NoDiff`）

#### 2. P0 · 重复业务键（`item_id=1` 同时出现在 `#0` 与 `#1`）点击第二行严格选中 `#1`
- 源码：[`packages/zui_data/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_data/lib.zil)、[`packages/zui_controls/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_controls/lib.zil)、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil)
- **真实 Xvfb（960×540）实窗复测反例**（复制 `baseline_a.zrec`，将第 4 行第 2 字段 `item_id` 从 `2` 改为 `1`，`--a <dup> --live-window --ppm` 后鼠标点击第 2 行 `#1`）：
  - **实测输出**：`X11 实窗结束时选中步骤: #1`、`X11 实窗焦点节点 ID: 20`、`控件树重建次数(tree_rebuilds): 1`
  - **实窗截图目检确认**：`#0 输入法组字确认` 无高亮无焦点框；**`#1 布局视口重排` 唯一高亮并带焦点框**；右侧详情清晰展示 `#1 布局视口重排 / 命中目标: replay_vlist/row_1 / 步骤 #1 | 键=1`；底部时间轴同步高亮 `#1` 布局轨道片段；单测 `test_r5_p0_duplicate_item_key_click_selects_second_instance` 断言 `row0.selected == false && row1.selected == true` 且详情文本为 `#1`。

#### 3. P0 · 筛选淘汰原焦点行后按 `Esc` + `Space` 不再复用旧 `node_id` 错绑 `#11`
- 源码：[`packages/zui_controls/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_controls/lib.zil)（`FocusManager.restore_focus_checked`）、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil)（`restore_focus_to_return_target`）
- **真实 Xvfb（960×540）实窗复测反例**（A+C 启动 → 点击 `#3` → `Ctrl+F` → 输入 `1` 令 `#3` 消失、`#1` 成为当前选中项 → `Esc` → `Space`）：
  - **实测输出**：`X11 实窗过滤匹配事件数: 250`、**`X11 实窗结束时选中步骤: #1`**（不再错绑 `#11`）、`X11 实窗焦点节点 ID: 20`、`控件树重建次数(tree_rebuilds): 1`。
  - 同步补充单元回归 `test_r5_p0_filter_evicts_focused_row_never_rebinds_old_slot_node_id` 与 `zui_controls` 侧 `test_r5_restore_focus_checked_never_reuses_rebound_dynamic_slot_node_id`。

#### 4. P1 · 同表面 `on_xdg_toplevel_configure` 后旧 `env_rev` 帧拒收且不抹除新脏态
- 源码：[`packages/zui_host/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_host/lib.zil)、[`packages/zui_platform_linux/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_platform_linux/lib.zil)、[`apps/replay_inspector/main.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/apps/replay_inspector/main.zil)
- **反例单测验证**（`zui_platform_linux::test_old_frame_never_wipes_new_layout_on_configure_counterexample` 与 `replay_inspector::test_stage6_present_receipt_scheduler_and_vulkan_stale_rejection`）：
  - `640×480` 准备 `env_rev=1` 帧 → `on_xdg_toplevel_configure(900, 600)`（`env_rev=2`，`dirty_layout=true`、`dirty_paint=true`、`pending_wake=true`）→ 提交旧 rev-1 帧 → 返回 **`PresentOutcome.RejectedStaleEnv`**，3 项新尺寸脏标记全部完好保留，且 `late_present_receipts` 精确递增；随后提交覆盖 rev-2 脏版本的新帧才清除脏标记。

#### 5. P1 · 512 连续 GPU 帧后 `FrameTicket` 有界回收与迟到旧票据安全
- 源码：[`packages/zui_gfx/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_gfx/lib.zil)、[`packages/zui_platform_win32/lib.zil`](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_platform_win32/lib.zil)
- **反例单测验证**（`zui_gfx::test_bounded_ticket_slot_reclamation_over_512_frames_and_stale_safety`、`zui_platform_win32::test_d3d12_bounded_512_frame_reclamation_and_stale_completion_safety`）：
  - 同设备同表面连续执行 512 轮 `begin -> submit -> complete` 后：**`in_flight_count() == 0`、`active_slot_count() == 0`、`ticket_table_len() <= 4`**（不再线性增长至 512）；
  - 启动第 513 帧复用槽位 0 后，重放旧票据 `#1` 或 `#512` 均返回 `false`、记入迟到退休计数且绝不误完成在途帧 `#513`。

#### 6. P1 · 缩窗保持可见选中行、底部时间轴轨道标签无重叠、真 `Calc` 门控详情更新 + `0.0000s` 空闲 CPU
- **真实 Xvfb 实窗实时缩窗反例**（960×540 启动 A+B 并定位 `#42` → X11 `XResizeWindow` 实时缩窗至 `640×400` → 导出截图）：
  - **实测输出**：`X11 实窗结束时选中步骤: #42`、**`控件树重建次数(tree_rebuilds): 1`**（缩窗零重建）、输出尺寸 `640×400`。
  - **640×400 截图目检确认**：左侧列表展示 `#37..#42`，**`#42 输入法候选翻页` 蓝色高亮完整可见**；底部时间轴中文轨道标签按实测字高自适应抽稀为 `输入 / 渲染 / 音频` 3 条，**完全无垂直重叠**。
  - 同步在 `test_r5_p1_shrink_window_preserves_visible_row_respects_scroll_and_thins_labels` 校验：当用户已把 `#42` 滚离视口再缩窗时，保持用户滚动位置不强行拉回。
- **真 `Calc` 门控详情更新与空闲 CPU**：
  - 真实 Xvfb 窗口在选中 `#42` 时滚动列表 2 次并空闲 3.00 秒：**`O2 Idle CPU: 0.0000s / 3.00s`**，实测 `layout_runs: 4`、**`detail_text_updates: 2`、`detail_text_skips: 2`**（列表滚动未变更详情输入，直接命中 `calc_detail_key` 跳过详情文本重算与节点更新）；
  - 单测 `test_r5_p1_detail_calc_gating_and_same_step_source_swap_invalidation` 验证同一步骤 `#42` 切换候选录制 B 时 `sig_source_rev` 递增并触发详情刷新。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标 CI（186/186 PASS + Win32 隔离门禁，自动发现 ZIL，无本机硬编码路径）
./tools/ci.sh

# 2. 运行 Win32 双宿主协议验证（含 512 帧有界票据回收与 §6.5 旧表面/设备恢复）
"$ZIL" run apps/inspector_win32

# 3. 构建 O2 正式二进制并验证全部反例与 Xvfb 实窗
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_o2
```

---

### 四、诚实声明（尚未覆盖的真实硬件/宿主环境边界）

1. **真实 Windows x64 宿主**：真 `CreateWindowExW`/`StretchDIBits` 窗口、系统 TSF 中文组字、系统 UIA 读屏器与真实 D3D12 硬件队列提交仍待真实 Windows 机器实测（当前为 Linux 原生编译与完整协议/状态机/渲染计划层验证）。
2. **真实 Linux Wayland 合成器与硬件 GPU**：带 `WAYLAND_DISPLAY` 的真 `xdg_popup` / IBus-Fcitx `zwp_text_input_v3` 候选窗、AT-SPI D-Bus 读屏器及真硬件 Vulkan Swapchain 呈现尚未在真实 Wayland 会话与独立显卡环境实跑。
3. **Apple / Android / 浏览器 WebGPU**：当前仅完成契约与测试验证，真机验证待对应宿主环境与上游 ZIL 跨目标运行时就绪。
