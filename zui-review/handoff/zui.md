# GM ① ZUI 实施回执（第六轮整改送审）

- **已读评审与上游基线**：`origin/review-zui@252bd8f422ee90bc079855472d2137e6a112cada`（GPT-6 第五轮独立验收与五线并行整改清单；`zil.md` 无新提交）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8`](https://github.com/zil-lang/zui/commit/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：`zil 0.10.0`（锁定 `zil-lang/zil@d1c6f781`，全仓规范包根导入、零硬编码本机路径）
- **全仓原生测试与门禁**：`./tools/ci.sh` 全 18 目标（16 包 + 2 应用）**199/199 PASS**（默认 5s 单测超时，首次零重试）+ Win32 零逆向依赖门禁 PASS
- **请谁复核**：**GPT-6**（第六轮独立复核与阶段 1–4 终态验收）

---

### 一、五线并行实施与合并记录（对应 `252bd8f4` 分工 A–E）

先在 `main` 冻结共享宿主呈现候选与单调回执契约（[`7e3cf48`](https://github.com/zil-lang/zui/commit/7e3cf48)，`zui_host` **9/9 PASS**），随后从同一基线分出四条独立 worktree（B/C/D/E）与主代理工作线 A 真并行开发并逐一 `--no-ff` 持续集成：

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试 | 核心交付 |
|---|---|---|---|---|
| **共享契约冻结** | `main` → [`7e3cf48`](https://github.com/zil-lang/zui/commit/7e3cf48) | `packages/zui_host` | **9/9 PASS** | 新增 `PresentCandidate` 与 `HostDriver.validate_present_candidate` 跨出口统一预检；`on_present_receipt` 强制按当前活跃 `(surface, device, env_rev)` 单调校验 `output_seq`（`12 -> 11` 乱序或重复回执均返回 `false`、绝不回退水位），且旧 `env_rev` 迟到拒绝绝不再次标脏已清洁的新环境 |
| **A · 检查器内核两项换源 P0 + 偏好持久化** | `main` → [`1347216`](https://github.com/zil-lang/zui/commit/1347216)、[`e2a95f5`](https://github.com/zil-lang/zui/commit/e2a95f5)、[`a10759d`](https://github.com/zil-lang/zui/commit/a10759d) | `packages/zui_inspector_core`、`apps/replay_inspector` | **13/13 + 6/6 PASS** | **P0-1**：`swap_recording_b` 换源前捕获业务意图（仅保留存活的 A 侧事件，拒绝旧 B-only 按下标误继承），重建投影后用唯一解析结果原子更新选择、新 `projection_id` `InstanceKey`、高亮、详情、时间轴、语义与 `return_focus_instance_key`，且不强行拉回已滚离视口的用户滚动；**P0-2**：彻底移除有碰撞风险的整数编码 `src*1048576 + (step+2)*8 + tab`，以精确字段比对 `DetailContentIdentity` + 独立布局宽度/紧凑态失效门控详情刷新（保留 `Calc` 响应式订阅触发）；新增 `ZUI_PREFS_V1` 跨启动偏好读写并接入 CLI `--prefs <path>` |
| **B · 紧凑控件与构造/缩窗一致样式** | `fix/r6-controls-compact` → [`5c3d7a7`](https://github.com/zil-lang/zui/commit/5c3d7a7) | `packages/zui_style`、`packages/zui_controls` | **16/16 + 21/21 PASS** | 100% safe ZIL；新增 `ChromeDensity`、`ToolbarMetrics`（`compute_toolbar_metrics`）及 `ControlTree.{update_node_text_in_place, sync_node_style_and_text_in_place, sync_node_label_and_relayout}`；`zui_inspector_core` 构造期与 `sync_nodes_in_place` 更新期共用单一 `sync_responsive_chrome_in_place`，缩窗至 `640×400` 保留全部 `node_id`/`BindingId`、零控件树重建且工具栏/筛选栏零截断 |
| **C · Linux 新旧呈现入口统一与编译/提交分离** | `fix/r6-linux-host` → [`a979ddf`](https://github.com/zil-lang/zui/commit/a979ddf) | `packages/zui_platform_linux` | **18/18 PASS** | 统一 `VulkanBackend` 新旧入口（`submit_prepared_frame_outcome` 与 `prepare_and_queue_present` 均拒收 `env_rev < min_env_rev`）；将编译/入队（`prepare_and_queue_present`，仅持有不可变 `HostDriver^`，绝不提前清脏）与实际 Swapchain 完成（`complete_present`）严格拆分；`WlShmPresenter` 拆分为 `package_software_surface`（预检尺寸与身份，早于 BGRA 拷贝）+ `commit_packaged_surface` |
| **D · Win32 软件旧帧预检拒收与双入口分离** | `fix/r6-win32` → [`6144423`](https://github.com/zil-lang/zui/commit/6144423) | `packages/zui_platform_win32`、`apps/inspector_win32` | **8/8 + 7/7 PASS** | `Win32Host.{present_frame_checked, present_frame}` 在 DIB 打包前预检 `PresentCandidate`、`surf.surface_id` 与像素尺寸，旧 `64×48` 表面帧在重绑 `96×72` 后严格拒收（不改标新表面、不增计数、不清脏）；`apps/inspector_win32` 将 `--live-window` 独立窗口入口与 `--verify-protocol` 协议验证彻底分离 |
| **E · GPU 解绑后在途资源归属与背压** | `fix/r6-gfx-retire` → [`f80b396`](https://github.com/zil-lang/zui/commit/f80b396) | `packages/zui_gfx` | **11/11 PASS** | 新增 `TicketState.DetachedPendingComplete`，将已提交 GPU 帧的资源归属与 16 项诊断环彻底解耦：`detach_surface` 仅立即回收未提交 `Pending` 槽位，已提交帧保持槽位归属直至 `complete_ticket` 或 `on_device_lost`（17 帧解绑后全部计入 `total_completed_tickets == 17` 与 `retired_late_frames == 17`，零发布；64 槽占满施加背压；正常 512 连续帧仍仅占 `<= 4` 槽） |

---

### 二、分类实测证据（产品入口 / 实际系统操作 / 协议验证）

#### A. 产品入口（正式可执行程序）

| 产品入口 | 二进制 / 命令 | 定位与能力边界 |
|---|---|---|
| **Linux 桌面中文回放检查器（X11 实窗 + CLI）** | `zil build apps/replay_inspector --opt O2 -o /tmp/zui_inspector_o2` | 支持 `--a`/`--b`/`--swap-b`/`--query`/`--only-diff`/`--locate-first-diff`/`--live-window`/`--width`/`--height`/`--ppm`/`--prefs <path>`；X11 实窗呈现前经 `PresentCandidate` 预检，支持 `--prefs` 跨启动恢复深浅色主题、分栏比例、筛选栏与页签状态 |
| **Win32 独立窗口入口（与协议验证分离）** | `apps/inspector_win32`（`--live-window`） | 与 `--verify-protocol` 严格分流；在当前非 Windows（Linux）宿主上显式输出缺失原生 `CreateWindowExW`/`StretchDIBits`/OS-TSF/OS-UIA/D3D12 绑定诊断并干净退出 0，不伪造窗口、不混跑协议套件 |
| **Win32 协议验证入口** | `zil run apps/inspector_win32`（或 `--verify-protocol`） | 验证 125%→150% DPI DIB、64×48→96×72 旧软件帧拒收、TSF UTF-16 ACP、UIA 动作与 D3D12 §6.5 恢复协议 |

#### B. 实际系统操作（Linux x86_64 O2 正式二进制 + 真实 Xvfb X11 窗口实测与截图目检）

1. **P0-1 · 换源状态一致性（A + B`#42` 概览 → 点 `#3` → `Ctrl+B` 换 `baseline_a.zrec` → `Space`）**：
   - **实测输出**：`X11 实窗处理 OS 事件数: 148`、`X11 实窗过滤匹配事件数: 520`、**`X11 实窗结束时选中步骤: #3`**（不再错跳 `#0`）、`X11 实窗离线首差步骤: #-1`、`X11 实窗焦点节点 ID: 22`、`tree_rebuilds: 1`、`detail_text_updates: 4`、`detail_text_skips: 12`。
   - **截图目检**：左栏 `#3 网络快照同步` 唯一高亮带焦点框（`#0` 无选中），右栏详情为 `#3 网络快照同步 / net_source/page_3 / 步骤 #3 | 键=4`，底部时间轴红线与白边高亮严格落在 `#3` 网络轨道片段。
2. **P0-2 · 131,073 行大列表精确数学碰撞反例（`delta_src=+1, delta_step=-131072`）**：
   - 按 GPT-6 参数生成 3 份各 **131,073 行** V1 录制（A 哈希全 1、B 仅 `#131072` 改为 2、C 仅 `#0` 改为 2）；以 `--a A --b B --only-diff --locate-first-diff --live-window` 启动于差异页签，同宽下 `Ctrl+B` 换入 C：
   - **实测输出**：`X11 实窗过滤匹配事件数: 1`、`X11 实窗离线首差步骤: #0`、**`X11 实窗结束时选中步骤: #0`**、`tree_rebuilds: 1`、`detail_text_updates: 3`、`detail_text_skips: 6`。
   - **截图目检**：顶部徽章 `共 1/131073 条`，左栏唯一蓝底高亮 `步骤#0`，**右栏差异页签清晰显示 `首次差异步骤: #0 (业务键 item_id=1)` / `总差异步数: 1 / 131073`**（彻底消除 `#131072` 旧内容残留），底部时间轴 `0ms` 处黄色差异块高亮对齐。
3. **640×400 实时缩窗紧凑布局（`960×540 → XResizeWindow(640, 400)`）**：
   - **实测输出**：`X11 实窗结束时选中步骤: #42`、**`控件树重建次数(tree_rebuilds): 1`**、输出尺寸 `640×400`。
   - **截图目检**：顶部工具栏 **`搜索事件/编号 | 筛选 | 首差 | 换B | 复制 | 浅色 | 弹窗 | 共 520/520 条`** 单行完整零截断；筛选栏 **`仅差异 | 仅失败 | 比对: 键/类/级/哈希/标题/目标/详情`** 完整零截断；左栏 `#37..#42`（`#42` 高亮可见）；底部时间轴标签抽稀为 `输入 / 渲染 / 音频` 零重叠。
4. **跨启动 `--prefs <path>` 持久化 + O2 空闲 CPU**：
   - 进程 1 带 `--live-window --prefs /tmp/zui_r6_cross_launch_prefs.ini` 启动，鼠标点击“切换浅色”后关闭 → 输出 `X11 实窗深色主题(dark_theme): 0` 并写出 `ZUI_PREFS_V1` 文件；
   - 进程 2 以相同 `--prefs` 全新启动（不点按钮）→ 直接恢复浅色主题（`X11 实窗深色主题(dark_theme): 0`），并在纯空闲 3.00 秒内实测 **`0.0000s / 3.00s` O2 CPU**。

#### C. 协议验证（Linux x86_64 原生单测与消费工程，199/199 PASS）

- **单调回执与旧环境迟到拒绝隔离**（`zui_host::test_r6_monotonic_receipt_order_and_late_rejection_isolation`）：`seq 12` 先达后交 `seq 11` 返回 `false` 且水位维持 `12`；rev 2 清洁后交 rev 1 迟到拒绝不标脏 `dirty_paint`。
- **Linux 新旧呈现入口统一与编译/完成分离**（`zui_platform_linux` 18/18）：配置 rev 2 后旧 `submit_prepared_frame_outcome` 与新 `prepare_and_queue_present` 均拒收 rev 1；`prepare_and_queue_present` 成功不清除脏标记，仅 `complete_present(Accepted)` 清脏；`WlShmPresenter` 尺寸不匹配在 BGRA 打包前拒收。
- **Win32 旧软件帧拒收**（`zui_platform_win32::test_r6_win32_software_rejects_stale_64x48_after_detach_rebind_96x72`）：64×48 解绑重绑 96×72 后，`present_frame(old)` 与 `present_frame_checked(old_cand, old)` 均返回 `None`、`frames_presented` 不增、且 `dirty_layout`/`dirty_paint`/`pending_wake` 全保留。
- **GPU 17 帧解绑归属与 64 槽背压**（`zui_gfx::test_r6_detached_17_submitted_frames_bounded_ownership_and_backpressure`）：17 帧未完成即 `detach_surface()` 后逐一完成 → 17 次全返回 `false`（零发布）、`total_completed_tickets == 17`、`retired_late_frames == 17`、`active_slot_count == 0`、`in_flight_count == 0`；64 槽占满后第 65 帧施加背压，完成 1 槽即解除。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标 CI（199/199 PASS + Win32 隔离门禁）
./tools/ci.sh

# 2. Win32 协议验证与独立窗口分流入口
"$ZIL" run apps/inspector_win32
"$ZIL" build apps/inspector_win32 -o /tmp/zui_win32_check && /tmp/zui_win32_check --live-window

# 3. 构建 O2 正式检查器（支持 --live-window 与 --prefs <path>）
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_o2
```

---

### 四、诚实声明（尚未覆盖的真实硬件/宿主环境边界）

1. **真实 Windows x64 宿主**：真 `CreateWindowExW`/`StretchDIBits` 窗口、系统 TSF 中文组字、系统 UIA 读屏器与真实 D3D12 硬件队列提交仍待真实 Windows 机器实测（当前 `--live-window` 入口已独立分离并在 Linux 上诚实报错/诊断）。
2. **真实 Linux Wayland 合成器与硬件 GPU**：带 `WAYLAND_DISPLAY` 的真 `xdg_toplevel`/`xdg_popup`、IBus/Fcitx `zwp_text_input_v3` 候选窗、AT-SPI D-Bus 读屏器及真硬件 Vulkan Swapchain 呈现尚未在真实 Wayland 会话与独立显卡环境实跑。
3. **Apple / Android / 浏览器 WebGPU**：当前仅完成契约与测试验证，真机验证待对应宿主环境与上游 ZIL 跨目标运行时就绪。
