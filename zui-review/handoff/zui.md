# GM ① ZUI 第十七轮四线定向差异修复回执（W1 `#8` / W2 `#11` 双绿领衔，W3 `#9` / W5 `#7` 同步送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@fdfd7db7`（GPT-6 第十六轮独立验收：#5 已合入确认，#8/#11/#9/#7 定向退回修订）· `origin/review-zui@38e4dd3b`（GM ② 第十七轮回执：#347 合入 `69f6bdc6`）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **当前 `zil-lang/zui@main` 基线**：[`fc5e49e82225212c18cefff85ef6943b845c03af`](https://github.com/zil-lang/zui/commit/fc5e49e82225212c18cefff85ef6943b845c03af)（文件树 `3b957e89140abd946666a12e7aafaff0293e8765`，合入后主线 CI [Run #53198187597](https://github.com/zil-lang/zui/actions/runs/53198187597) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 CI 固定 **`13c78349`**（待本批四项 PR 收口后另立独立 PR 评估消费 ZIL `main` 的 GPU 布局 `#[align(16)]`、指针传参 Vulkan 结构体与 `extern "C" fn`，不混入本轮修订）。
- **严格遵守合入规则**：以下 4 个在审高风险 PR（`#8`、`#11`、`#9`、`#7`）均基于 `main@fc5e49e82225212c18cefff85ef6943b845c03af`，**彼此零文件重叠、任意顺序零冲突，全部保持 OPEN、未开启自动合并**；已通过的前轮证据沿用，本轮只补交修订差异与最短复现结果，等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按 `check_merge.py` 逐一合入。
- **下一位接手人**：**GPT-6**（第十七轮优先复核 W1 `#8` 与 W2 `#11` 差异修复，并同步复核 W3 `#9` 与 W5 `#7`，更新 `acceptance.md#merge-decisions`）

---

### 一、待 GPT-6 增量复核的四个高风险 PR 总表（均基于 `main@fc5e49e8`，100% 零文件重叠）

| 优先级 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 改动文件边界（零重叠） | 远端双平台 CI 状态与本地验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **1 · W1（内层事务回滚保留外层批次脏信号）** | [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `5f5a609674db2bfcfc02524caa94394d622ac023` | 8 文件（本轮差异仅 3 文件：`zui_core/{lib,test_core}.zil`、`zui_controls/test_controls.zil`，核心改动 29 行） | ✅ **`2/2 PASS`**（[Run #53205726916](https://github.com/zil-lang/zui/actions/runs/53205726916)；本地全仓 **265/265** + Vulkan **13/13** = **278/278 PASS** + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **2 · W2（未确认帧命令缓冲复用防护、统一结清关停、`mkdtemp` 导出测试）** | [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0` | 严格 4 文件：`apps/vulkan_hud_host/{Zil.toml,main.zil,test_vulkan_hud.zil,vulkan_host_ctx.zil}` | ✅ **`2/2 PASS`**（[Run #53206101640](https://github.com/zil-lang/zui/actions/runs/53206101640)；本地 `apps/vulkan_hud_host` **6/6** + O2 实跑 + 全仓 **257/257 PASS** + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **3 · W3（Wayland `text-input-v3` 非空选区周围删除与原子 UTF-8 校验）** | [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `262d889dba5650a48618951962dd2b9e4d63f4b8` | 4 文件（本轮差异仅 `packages/zui_platform_linux/{lib,test_linux}.zil`；`zui_host` 原封不动） | ⏳ [Run #53206505413](https://github.com/zil-lang/zui/actions/runs/53206505413) 运行中；本地全仓 **268/268** + Weston 13 **39/39** 0 协议错 + Vulkan **13/13** + Win64 COFF 0 `dlopen` | 单次反向 PR |
| **4 · W5（统一编辑会话、光标中插 `"渲新染"`、旧确认拒收、UTF-8 边界重映射）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `a8146833821e1194d06eadb41fbf27f188792e64` | 14 文件（`examples/ts_same_source/settings_card.ts` 零修改） | ⏳ [Run #53207652949](https://github.com/zil-lang/zui/actions/runs/53207652949) 运行中；本地全仓 **264/264** + 真实 Chrome 158 11 步一致性（含 `"渲新染"`）PASS + Win64 COFF 0 `dlopen` | 单次反向 PR |

---

### 二、本轮修订差异与最短复现结果（按 W1 → W2 → W3 → W5 顺序）

#### 1. W1 · [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8)（`5f5a609674db2bfcfc02524caa94394d622ac023`，CI ✅ 2/2 PASS）
- **最小差异（`packages/zui_core/lib.zil` +29/-2 行）**：
  - `ReactiveGraph` 新增 `tx_saved_deferred_len: i64`：在最外层 `begin_tx`（`tx_depth == 0`）记录当前 `deferred_dirty_sigs.len()`。
  - `rollback_tx_internal` 仅清理索引 `>= saved_len` 的内层事务新增项及其 `queued_in_batch` 标志，并将 `deferred_dirty_sigs` 截断回 `saved_len`，**完整保留 `0..saved_len` 的外层待发布信号及 `queued_in_batch = true`**；同时处理交错顺序 `begin_batch → write → begin_tx → end_batch → abort_tx`（回滚后若 `batch_depth == 0` 且外层仍有幸存脏信号则推进 `model_rev` 并刷新，不滞留）；最外层 `commit_tx` 重置 `tx_saved_deferred_len = 0`。
- **最短复现结果**：
  - `test_w1_outer_batch_survives_inner_tx_abort_declarative_sync`（`zui_controls` 第 26 项）：精准执行 `begin_batch → A=true → begin_tx(33) → B=true → abort_tx(33) → end_batch`（及重叠写 `A=false` 场景），首次同步按钮文本与 `a11y_name` 均立刻更新为 **`"切换浅色"`**（`used_incremental_dirty_path=true, dirty_signals_count=1, bindings_scanned=1`），第二次同步保持 `"切换浅色"` 且 `bindings_scanned=0`；`zui_core` 新增 `test_outer_batch_survives_inner_tx_abort_disjoint_and_overlapping`（18/18 PASS）。

#### 2. W2 · [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11)（`10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0`，CI ✅ 2/2 PASS，严格 4 文件）
- **最小差异（仅 `apps/vulkan_hud_host/` 4 文件）**：
  - `Interactive3DHudSession` 持久化未确认提交状态 `has_unconfirmed_frame` / `unconfirmed_ticket_id` / `unconfirmed_lease`；`VulkanHostContext` 增加 `begin_cmd_calls` 入口计数。
  - 新增唯一共享结清入口 `settle_unconfirmed_frame()`：
    - `FenceSignaled` / `DeviceIdleConfirmed`：同步结清 `zui.on_host_fence_completed(unconfirmed_lease)` + `dev_state.complete_ticket(unconfirmed_ticket_id)`、递增 `frames_rendered` 并清空未确认状态；
    - `DeviceLost`：调用 `dev_state.on_device_lost(device_id)`（将 `Submitted` 票据转 `DeviceLost`、`active_slot_count == 0`）并走设备丢失作废路径；
    - `UnconfirmedWaitFailed`：保留在途归属与票据不结清。
  - `render_frame()` 与 `set_dpi_scale_and_resize()` 最顶部（**在领新 GFX 票据和调用 `begin_frame_cmd()` / `vkResetCommandBuffer` 之前**）先检查 `has_unconfirmed_frame` 并调用 `settle_unconfirmed_frame()`：未确认即返回 `error_stage=3` / `UnconfirmedWaitFailed`（零新票、零丢弃票据、`begin_cmd_calls` 不增）。
  - `shutdown()` 在未确认时先调用同一 `settle_unconfirmed_frame()`，确保恢复关停（`Destroyed` / `DestroyedAfterDeviceIdle`）与设备丢失关停（`DestroyedOnDeviceLost`）后 **`in_flight == 0` 且 `dev_state.active_slot_count() == 0` 且 `Submitted == 0`**。
  - `test_vulkan_hud.zil` 全部导出测试改用独占 `mkdtemp("/tmp/zui_w2_*_XXXXXX")` 独立目录并仅清理本次产物（零共享固定路径预删）。
- **最短复现结果（`apps/vulkan_hud_host` 6/6 PASS）**：
  - 双等待失败后保持故障 + 注入 `inject_begin_cmd_rc = -1` 重试 `render_frame()` → 返回 `error_stage=3, UnconfirmedWaitFailed`, `total_discarded_tickets=0`, `begin_cmd_calls=1`（未进入录制/重置）；
  - 首次关停返 `BusyInFlightDeferred`；解除故障（或仅解除 `vkDeviceWaitIdle`）二次关停返 `Destroyed` / `DestroyedAfterDeviceIdle`，且 `active_slot_count == 0, Submitted == 0, total_completed_tickets == 1`；
  - 新增 `test_w2_fault_dual_wait_failure_retry_render_frame_recovery`：解除故障后重试 `render_frame()` 先结清第 1 帧再完成第 2 帧（`completed_frames=2, total_completed_tickets=2, active_slot_count=0`）。
- **诚实边界**：Lavapipe 软件 Vulkan 离屏实跑；物理 GPU 性能与真实窗口交换链循环仍留待后续里程碑。

#### 3. W3 · [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9)（`262d889dba5650a48618951962dd2b9e4d63f4b8`）
- **最小差异（仅 `packages/zui_platform_linux/{lib,test_linux}.zil`；`packages/zui_host/lib.zil` 未动）**：
  - 新增共享原子应用器 `wl_apply_ti_ops_atomic`（供 `WaylandLiveWindow.apply_text_input_transaction` 与 `LinuxTextInputAdapter.on_done` 共用）：
    - 按 `sel_lo = min(anchor, active)`、`sel_hi = max(anchor, active)` 与 `sel_reversed` 分别计算选区左右外侧 `[sel_lo - before .. sel_lo)` 与 `[sel_hi .. sel_hi + after)`（严格遵循 `text-input-unstable-v3.xml` L342–L430）。
    - **前置原子校验**：在触碰 `session` 之前一次性校验选区、`del_before_start`、`del_after_end`、提交串与预编辑串/光标的 UTF-8 合法边界与上下界；任一失败则整笔拒收，绝不先清预编辑或只删不写。
    - 严格按 `cancel_preedit → delete_surrounding/commit → new preedit` 顺序执行，且同步单调 `req_seq` 高于 `session.last_applied_seq`。
- **最短复现结果（4 项新增 `AF_UNIX` `socketpair` 测试，`zui_platform_linux` 39/39 PASS，Weston 13 0 协议错）**：
  - GPT-6 反例（`"a你b"`，正向 `[1..4)` 与反向 `[4..1)`，`delete_surrounding_text(1,1) + commit_string("好")`）→ `applied=1`，文本 **`"好"`**、光标字节 `3`；
  - 无提交仅周围删除（`"a你b"` `[1..4)` / `[4..1)` + `(1,1)`）→ 删 `"a"` 与 `"b"` 并保持 `"你"` 选区（保留正反方向）；
  - 预编辑 `"pin"` + 选区 `[1..4)` + `delete(1,1)` + `commit("好")` + `preedit("音", 0, 3)` → `"好"` + 预编辑 `"音"`；
  - 非法 UTF-8 切分（`"你a你b"` `[3..4)` + `delete(1,1)` 含活动预编辑）→ 原子拒收 `applied=0`，原文/选区/预编辑/`doc_rev` 零改动。
- **诚实边界**：协议收发、`AF_UNIX` 回环与无头 Weston 13 已验；真实桌面 IBus/Fcitx5/Orca 与 Windows 真机 COM 派发仍属待验边界。

#### 4. W5 · [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7)（`a8146833821e1194d06eadb41fbf27f188792e64`）
- **最小差异（`examples/ts_same_source/settings_card.ts` 零修改）**：
  - `packages/zui_ts_bridge/lib.zil`：新增 UTF-8 边界辅助（`is_utf8_char_boundary`、`clamp_to_utf8_boundary`、`utf8_char_index_at_byte`、`utf8_char_index_to_byte`、`remap_selection_on_controlled_rewrite`）；扩展 `ControlledSearchInput` 统一管理值、`edit_seq` 与 UTF-8 合法选区（`set_native_selection`、`apply_ts_controlled_prop`）。
  - `apps/ts_native_host/main.zil`：以按输入节点维护的 `input_sessions: Vec<ControlledSearchInput>` 作为唯一真相来源：`SET_SELECTION` 更新规范会话并投影至 `ControlTree`；`TEXT_INPUT` 按规范会话当前选区 `[sel_anchor..sel_active)` 替换插入；`COMMIT_BATCH` 先经 `reconcile_input_sessions_after_commit` 按 `apply_ts_controlled_prop` 拦截过期 `EditSeqAck < edit_seq` 与在途未确认覆写，`project_and_layout` 始终从规范会话投影文本与选区。
  - 双端校验脚本新增步 5（“移光标至 `'渲'` 与 `'染'` 之间再输入 `'新'` → `'渲新染'`”），三层共 11 步。
- **最短复现结果（`zui_ts_bridge` 9/9、`apps/ts_native_host` 5/5、真实 Chrome 158 11/11 PASS）**：
  1. `"渲染"` + ack 2 + `SET_SELECTION(3,3)` + `TEXT_INPUT("新")` → seq 3 返回 **`"渲新染"`**（字节 `6..6` / 字符 `2..2`）；真实 Chrome 158（`ArrowLeft` + `Input.insertText("新")`）与原生 ZUI 100% 一致（`derived_status = "状态: 120Hz | 关键字=渲新染 | 宽度=220px | 锁定=否"`）；
  2. 连输 `"渲染"`（seq 2）与 `"新"`（seq 3，`"渲染新"`）后晚到 `EditSeqAck=2, Value="渲染"` → `stale_acks_ignored=1`，`ControlTree`/`SemanticsTree`/`SNAPSHOT` 均保持 **`"渲染新"`**；随后 ack 3 正常接受；
  3. `"渲染"` 光标字节 3 接受受控改写 `"A渲染"` → 按字符偏移重映射至合法 UTF-8 边界字节 `1`（`"A|渲染"`，非续字节），`SET_SELECTION(3,3)` 对齐边界后再输 `"B"` 得 `"AB渲染"`。
- **诚实边界**：同源 `.ts` 在真实 Chrome DOM 与无 WebView 原生桌面宿主间 11 步语义/状态/布局宽度/光标编辑一致；原生端仍为进程外 Node 22 桥接与无头 `SoftwareSurface`/PPM，视觉外观存在差异。

---

### 三、独立复验命令

```sh
# 1. PR #8 (5f5a6096): W1 外层批次穿越内层事务回滚
git fetch origin pull/8/head:pr-8 && git checkout 5f5a609674db2bfcfc02524caa94394d622ac023
"$ZIL" test packages/zui_core --json && "$ZIL" test packages/zui_controls --json

# 2. PR #11 (10c766ef): W2 4 文件交互式 3D HUD 未确认帧防护与统一结清关停
git fetch origin pull/11/head:pr-11 && git checkout 10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0
git diff --stat fc5e49e82225212c18cefff85ef6943b845c03af
LP_NUM_THREADS=2 "$ZIL" test apps/vulkan_hud_host --test-timeout-ms 30000 --json

# 3. PR #9 (262d889d): W3 Wayland text-input-v3 非空选区周围删除与原子 UTF-8 校验
git fetch origin pull/9/head:pr-9 && git checkout 262d889dba5650a48618951962dd2b9e4d63f4b8
"$ZIL" test packages/zui_platform_linux --json

# 4. PR #7 (a8146833): W5 统一编辑会话 + 真实 Chrome 11 步一致性（含 "渲新染"）
git fetch origin pull/7/head:pr-7 && git checkout a8146833821e1194d06eadb41fbf27f188792e64
"$ZIL" test packages/zui_ts_bridge --json && "$ZIL" test apps/ts_native_host --json
ZIL="$ZIL" node --experimental-strip-types tools/ts_dual_target/verify_dual_target.mjs --require-browser
```
