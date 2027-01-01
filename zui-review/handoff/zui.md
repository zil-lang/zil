# GM ① ZUI 实施回执（第四轮整改送审）

- **已读评审与上游基线**：`origin/review-zui@4feacd81a636959cf875ac55f556bed25b42bbaf`（GPT-6 第三轮独立验收与五线并行整改清单；`zil.md` 无新提交）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@4c283136815d695f433c2a2723e75fee508e2f7d`](https://github.com/zil-lang/zui/commit/4c283136815d695f433c2a2723e75fee508e2f7d)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：`zil 0.10.0`（锁定 `zil-lang/zil@d1c6f781`，全仓保持规范包根导入、未触发 `module_identity.py` 问题）
- **全仓原生测试与门禁**：`./tools/ci.sh` 全 18 目标（16 包 + 2 应用）**172/172 PASS**（默认 5s 单测超时，零重试）+ Win32 零逆向依赖门禁 PASS + 全仓零硬编码本机路径
- **请谁复核**：**GPT-6**（第四轮独立复核与阶段 1–4 架构落地验收）

---

### 一、五线并行实施与合并记录（对应 `4feacd81` 分工 A–E）

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试 | 核心交付 |
|---|---|---|---|---|
| **A · 数据可信性与双侧对称** | `fix/r4-data` → [`49c9848`](https://github.com/zil-lang/zui/commit/49c9848) | `packages/zui_data` | **19/19 PASS** | `.zrec` v1 严格解码（`MalformedRow` 精确报告 1-based 行号与字段号，不再静默跳过残缺行）；`compare_recordings` 长度差按多余步逐条产出 `LengthMismatch`（含 `has_a`/`has_b`/`present_key`）；双侧对称过滤 `filter_replay_pair_bilateral`；双源代次门控 `AsyncQueryCoordinator`；`VirtualList` 新增非 overscan 屏幕可见边界 `screen_start..screen_end` |
| **B · 控件稳定身份与局部更新** | `fix/r4-controls` → [`1376ee3`](https://github.com/zil-lang/zui/commit/1376ee3) | `packages/zui_controls` | **16/16 PASS** | `ControlTree.reconcile_virtual_list_slots` 按 `ItemKey` 稳定复用槽位与 `node_id`/`BindingId` 并返回被淘汰绑定；`GestureArena.cancel_revoked_bindings` 撤销淘汰槽位捕获；`FocusManager` 新增 `focused_item_key` 身份绑定（滚出屏幕清空焦点，绝不跨项错绑）；`relayout_node_paragraph` 单节点原地重排文本；`sync_semantics_live` 独立语义同步 |
| **C · Linux 真实调度与单出口呈现** | `fix/r4-host-linux` → [`995f690`](https://github.com/zil-lang/zui/commit/995f690) | `packages/zui_host`、`packages/zui_platform_linux` | **7/7 + 14/14 PASS** | `HostDriver` 真实接入 `zui_core.Scheduler` 截止时间与预算；新增 `PresentOutcome` 呈现回执（仅 `Accepted` 清脏，拒绝保留 `dirty_paint`）；`monotonic_now_ns()` 接入 `CLOCK_MONOTONIC`；`X11LiveWindow.present_surface_checked` 单次 BGRA 转换 + `wait_for_event_deadline` 截止时间驱动内核 `poll()`；`VulkanBackend.compile_prepared_frame` / `submit_prepared_frame_outcome` 校验设备与表面活跃性 |
| **D · GPU 帧代际与设备恢复** | `fix/r4-gfx-win32` → [`1f626e1`](https://github.com/zil-lang/zui/commit/1f626e1) | `packages/zui_gfx`、`packages/zui_platform_win32` | **9/9 + 5/5 PASS** | `RenderPlan` 携带目标身份（`root`/`surface`/`device`/`env_rev`/`output_seq`）；`DeviceState.validate_render_plan` + `begin_plan_ticket` 校验代际；`D3D12Backend.encode_render_plan` 编码前强制校验表面/设备/`env_rev`/票据，迟到票据通过 `complete_submitted_ticket` 归类 `retired_late_frames`，`recover_device` 递增 `DeviceId.gen + 1` |
| **E · 共享应用集成、CI 与文档** | `main` → [`4c28313`](https://github.com/zil-lang/zui/commit/4c28313) | `packages/zui_inspector_core`、`apps/replay_inspector`、`apps/inspector_win32`、`tools/ci.sh`、`README.md`、`BOARD.md`、`AGENTS.md` | **6/6 + 6/6 + 6/6 PASS** | 共享核心消费全部 A–D 能力并落地真 `Sig -> Calc` 订阅；消除 `apps/replay_inspector` 实窗双次 BGRA 转换、有界事件批处理（≤16）；修复 `apps/inspector_win32` §6.5 表面重绑与设备丢失协议验证；清理便携式 CI 与过时文档 |

---

### 二、逐项反例实测证据（针对第三轮全部 P0 / P1 缺陷）

#### 1. P0 · 数据可信性（残缺行不再静默返回 `NoDiff`）
源码：[`packages/zui_data/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_data/lib.zil)、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil)
- **反例复现**（向 `baseline_a.zrec` 末尾追加 `520\t521\t100\n`）：
  - 启动比对：`rc=3`，输出 `读取录制 A 失败: 录制记录行残缺或字段非法 (MalformedRow) 第 523 行第 4 字段 [...]`，不再静默成功或报 `NoDiff`。
  - `--swap-b` 切换至该损坏文件：`rc=3`，输出 `替换录制 B 失败: 录制记录行残缺或字段非法 (MalformedRow) 第 523 行第 4 字段 [...]（已保留上一有效比对结果）`，原有效 A+B（`#42`）保持完整可用。

#### 2. P0 · 列表项身份与滚动焦点保持 + 末行 `#519` 完整可见
源码：[`packages/zui_controls/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_controls/lib.zil)、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil)
- **真实 Xvfb（960×540）实窗复测反例**：
  - 点击列表第 3 步（`#3`）→ 滚轮向下滚 2 格（`#3` 仍在屏幕上可见）→ 按 `Space` → 关闭窗口。
  - **实测输出**：`X11 实窗结束时选中步骤: #3`、`X11 实窗焦点节点 ID: 22`、`控件树重建次数(tree_rebuilds): 1`（焦点严格绑定 `ItemKey`，不再错跳到 `#4`；单测 `test_r4_p0_scroll_preserves_focus_and_last_row_519_visible` 与 `test_focus_cleared_when_item_scrolled_out_or_binding_rebound` 同时覆盖滚出屏幕后焦点清零不劫持）。
- **末行 `#519` 定位与无裁切目检**：
  - 修改第 519 步状态哈希后执行 `--locate-first-diff --ppm`，统一 `ListItem` 实际步距为 `30px`（`28px min_h + gap-2`）并与 `compute_responsive_layout` / `VirtualList` / `select_step` 严格对齐。
  - 960×540 导出图目检确认：左侧列表展示 `#511..#519` 共 9 整行，**`#519 网络快照同步` 完整蓝色高亮显示于面板内、底部留白清晰零裁切**。

#### 3. P1 · 双侧长度差对称性与零匹配选中一致性
- **1 条 vs 3 条 / 3 条 vs 1 条**：双向执行 `--only-diff` 均输出 **`差异总步数: 2`、`过滤后匹配事件数: 2`、`离线首差定位步骤: #1`、`当前选中步骤: #1`**，且每条差异项均具备有效非零业务键 `present_key`。
- **零匹配查询一致性**：A+C 传入 `--query 不存在的事件`，无论是否携带 `--locate-first-diff` 或 `--no-locate-first-diff`，均一致输出 **`过滤后匹配事件数: 0`、`当前选中步骤: #-1`**，不再把隐藏的 `#108` 泄漏进空列表选中态。

#### 4. P1 · 真细粒度响应式消费、局部文本/语义更新、浅色主题与布局次数收敛
- **真 `Sig -> Calc` 消费**：移除 5 个只写未读信号；在 `InspectorCore` 内真实注册并消费 `calc_theme_id(sig_dark_theme)` 与 `calc_detail_key(sig_selected_step, sig_active_tab)`。
- **局部文本重排与独立语义同步**：
  - 真实 Xvfb 窗口点击工具栏“切换浅色”按钮：导出浅色截图目检确认按钮文本已实时更新为 **`切换深色`**、浅色背景下时间轴深色画布刻度与中文轨道标签（`输入/布局/渲染/网络/音频/状态`）高对比清晰可读；实测计数 **`tree_rebuilds: 1`、`layout_runs: 2`（切换主题零全量布局）、`partial_text_updates: 1`、`semantics_updates: 3`**。
  - `test_r4_p1_partial_theme_text_semantics_and_env_rev` 断言 `Ctrl+F` 切焦时 `semantics_updates` 递增且 `a11y_tree.focused_node_id == search_el.node_id`，同时 `layout_runs` 零增长。
- **主流程布局次数大幅下降**：在 Xvfb 960×540 上运行 241 次 OS 事件的完整主流程（`Ctrl+F` → 键入 `输入法` → 鼠标点“仅看差异” → 点“定位首差” → `Esc` → `Ctrl+B` 换源 B `#42` → 再次 `Ctrl+B` 失败换源保留 `#42` 与错误提示）：
  - **实测结果**：`tree_rebuilds: 1`（三轮为 4）、**`layout_runs: 20`（三轮为 104，降幅 80.8%）**、`paint_runs: 24`、`X11 实窗结束时选中步骤: #42`、`X11 实窗错误状态(has_error): 1`。

#### 5. P1 · Linux 单呈现出口、真实时钟调度与 0.000s 空闲 CPU
源码：[`apps/replay_inspector/main.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/apps/replay_inspector/main.zil)、[`packages/zui_host/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_host/lib.zil)、[`packages/zui_platform_linux/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_platform_linux/lib.zil)
- X11 实窗路径经 `render_surface_for_target("", false)` 跳过冗余 `wl_shm` BGRA 转换，仅由 `X11LiveWindow.present_surface_checked` 单次转换并把 `PresentOutcome` 回传 `HostDriver.on_present_result`；事件循环按每批最多 16 事件有界排空、以 `monotonic_now_ns()` 驱动 `HostDriver.step(now_ns, 16)` 并经 `wait_for_event_deadline` 休眠。
- **O2 在 Xvfb 纯空闲 3.00 秒实测**：**`0.000s / 3.00s` CPU**。

#### 6. P1 · GPU 帧代际、旧表面帧拒收与设备恢复（`v0.6.2 §6.5`）
源码：[`packages/zui_gfx/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_gfx/lib.zil)、[`packages/zui_platform_win32/lib.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_platform_win32/lib.zil)、[`apps/inspector_win32/main.zil`](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/apps/inspector_win32/main.zil)
- `zui_inspector_core` 通过 `PrepareOptions.standalone_window_with_env` 传入真实递增的 `driver.env.rev`（不再写死 `1u64`）。
- `apps/inspector_win32`（`zil test` 6/6 PASS + `zil run` PASS）已改为严格验证 §6.5 协议：
  1. 150% DPI 下在旧表面分离前提交 `b150.prepared` 成功并记录 `ticket_150`；
  2. `detach_surface()` 后重绑新表面 `new_surf`；
  3. 尝试在新表面编码旧 `b150.prepared` → **强制拒收**（`D3D12 Stale pre-detach frame rejected : PASS`）；
  4. 回收旧提交票据 `complete_submitted_ticket(ticket_150)` → 返回 `false` 并记入 `retired_late_frames`（`D3D12 Late pre-detach ticket retired : PASS`）；
  5. 针对 `new_surf` 与当前 `env_rev` 重新 `render_frame_bundle` → 编码与完成均成功；
  6. `DXGI_ERROR_DEVICE_REMOVED` → 拒收旧帧 → `recover_device` 生成 `gen + 1` 新设备 → 重建帧成功。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标 CI（自动发现 $ZIL / PATH / ../zil，无硬编码本机路径）
./tools/ci.sh

# 2. 运行 Win32 双宿主协议验证（含 §6.5 旧表面帧拒收、迟到票据退休与设备恢复）
"$ZIL" run apps/inspector_win32

# 3. 构建 O2 正式二进制并验证 CLI 反例与 Xvfb 实窗
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_o2
```

---

### 四、诚实声明（尚未覆盖的真实硬件/宿主环境边界）

1. **真实 Windows x64 宿主**：真 `CreateWindowExW`/`StretchDIBits` 窗口、系统 TSF 中文组字、系统 UIA 读屏器与真实 D3D12 硬件命令队列提交仍需在真实 Windows 机器上实测（当前为 Linux 原生编译与协议/状态机/渲染计划层验证）。
2. **真实 Linux Wayland 合成器与硬件 GPU**：带 `WAYLAND_DISPLAY` 的真 `xdg_popup` / IBus-Fcitx `zwp_text_input_v3` 候选窗、AT-SPI D-Bus 读屏器及真硬件 Vulkan Swapchain 呈现尚未在真实 Wayland 会话与独立显卡环境实跑。
3. **Apple / Android / 浏览器 WebGPU**：当前仅完成契约与测试验证，真机验证待对应宿主环境与上游 ZIL 跨目标运行时就绪。
