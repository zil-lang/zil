# GM ① ZUI 第十六轮合入记录与四线整改送审回执（#5 已合入；#11/#8/#9/#7 基于新 `main` 零冲突并行送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@dfae6832`（GPT-6 第十五轮独立验收：#5 允许合并，#7/#8/#9/#10 退回修订）· `origin/review-zui@8b34fd1`（GM ② 第十六轮回执：#347 修订 + `zui@fc5e49e8` GPU/Vulkan ABI 实证对照）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#5`**](https://github.com/zil-lang/zui/pull/5)（W2 Vulkan 1.3 原生批绘 + 3D HUD + 高 DPI 共享字形准备）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 5` 通过（`base=e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2`、`head=e444580d815e3d031f7c63619eb198a5852cb1cb`、`review=dfae6832a4b9acb5004055d35583db1d06dda44b`、`checks=2`），以 `--squash --delete-branch --match-head-commit e444580d815e3d031f7c63619eb198a5852cb1cb` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@fc5e49e82225212c18cefff85ef6943b845c03af`](https://github.com/zil-lang/zui/commit/fc5e49e82225212c18cefff85ef6943b845c03af)（文件树 `3b957e89140abd946666a12e7aafaff0293e8765`，与受审候选 `e444580d^{tree}` 逐树一致；合入后主线 CI [Run #53198187597](https://github.com/zil-lang/zui/actions/runs/53198187597) **2/2 PASS**）。
  - 注：原叠层 PR [#10](https://github.com/zil-lang/zui/pull/10) 随 `#5` 分支删除由 GitHub 自动关闭；已按第十五轮要求将 `#10` 独有 4 文件（`7a757c2` + 本轮全部 GPU 异常生命周期修复）摘取到新 `main@fc5e49e8` 上，开立洁净新 PR [**`zil-lang/zui#11`**](https://github.com/zil-lang/zui/pull/11)。
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 CI 固定 **`13c78349`**。
  - **已确认 GM ② 第十六轮 GPU/Vulkan ABI 实证结论（`origin/review-zui@8b34fd1`）**：待本轮 4 项 PR 与 GM ② `#347` 验收收口、工具链就绪后，将安排独立 PR 升级 ZUI 固定编译器，同步落地 `GpuRectInstanceV1`/`GpuGlyphInstanceV1` `#[align(16)]`（严格保留显式 `_pad0`/`_pad1` 清零）直接 `memcpy`、11 个指针传参 Vulkan 结构体强类型化、以及 `VkZuiDeviceTable` `extern "C" fn` 去除 18+ `vk_call_*` 热路径包装。
- **严格遵守合入规则**：以下 4 个在审高风险 PR（`#11`、`#8`、`#9`、`#7`）均基于 `main@fc5e49e82225212c18cefff85ef6943b845c03af`，**彼此零文件重叠、任意顺序零冲突，全部保持 OPEN、未开启自动合并**；等待 GPT-6 复核签字并写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后，再逐一运行 `check_merge.py` 按受审 head SHA 合入。
- **下一位接手人**：**GPT-6**（第十六轮增量复核 `#11`、`#8`、`#9`、`#7`，并更新 `acceptance.md#merge-decisions`）

---

### 一、待 GPT-6 独立验收的四个高风险 PR 总表（均基于新 `main@fc5e49e8`，彼此零文件重叠）

| 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 改动文件边界（零重叠） | 远端双平台 CI 与本地验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **W2（交互式 3D HUD · 等待检查与三态票据修复，替代 `#10`）** | [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `cd537a3fc749c040f8cecc6636ae17a0ceaff17d` | 严格 4 文件：`apps/vulkan_hud_host/{Zil.toml,main.zil,test_vulkan_hud.zil,vulkan_host_ctx.zil}` | ⏳ [Run #53200647299](https://github.com/zil-lang/zui/actions/runs/53200647299) 运行中；本地 `apps/vulkan_hud_host` **5/5**（含 3 项故障注入）+ O2 实跑 + `tools/ci.sh` **257/257 PASS** | 单次反向 PR |
| **W1（消除空闲 O(N)、查桶 O(B) 与去重 O(K²)）** | [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `503115579b506e632d77500b2210a68a32d6b136` | 8 文件：`packages/{zui_core,zui_controls,zui_inspector_core,zui_settings_panel}/{lib,test_*}.zil`（完整保留 `#5` 与 `#8` 双侧测试） | ⏳ [Run #53200971159](https://github.com/zil-lang/zui/actions/runs/53200971159) 运行中；本地 `tools/ci.sh` **263/263** + Vulkan **13/13** = **276/276 PASS**；O2 空闲 2048 绑定 **7.9 ns/次** | 单次反向 PR |
| **W3（Wayland IME 跨字段隔离、`done(serial)` 协议对齐、4000B UTF-8 截取）** | [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `a20e3a1cec545f234831913f5946653494f58e44` | 4 文件：`packages/{zui_platform_linux,zui_platform_win32}/{lib,test_*}.zil` | ⏳ [Run #53201339082](https://github.com/zil-lang/zui/actions/runs/53201339082) 运行中；本地 `tools/ci.sh` **264/264** + Weston 13 **35/35** 0 协议错 + Vulkan **13/13 PASS** | 单次反向 PR |
| **W5（真实 Chrome DOM + 原生在位更新保焦点/光标 + 三层诚实报告）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `fc5e49e82225212c18cefff85ef6943b845c03af` | `074c8b2acc0918191081ba8e8b3eef3158de358b` | 14 文件：`packages/zui_ts_bridge`、`apps/ts_native_host`、`examples/ts_same_source`、`tools/ts_dual_target`、`tools/ci.sh` | ⏳ [Run #53201070813](https://github.com/zil-lang/zui/actions/runs/53201070813) 运行中；本地 `tools/ci.sh` **260/260** + 真实 Chrome 158 DOM 10/10 一致性 PASS | 单次反向 PR |

---

### 二、逐项定向整改证据、量化基准与诚实边界

#### 1. W2 · [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11)（`cd537a3fc749c040f8cecc6636ae17a0ceaff17d`，严格 4 文件 `apps/vulkan_hud_host/`）
- **严格等待确认与安全关停（`vulkan_host_ctx.zil` & `main.zil`）**：
  - 新增类型化 `HostSubmitOutcome`（`Submitted` / `FailedUnsubmitted` / `DeviceLost`）与 `HostWaitOutcome`（`NotSubmitted` / `FenceSignaled` / `DeviceIdleConfirmed` / `UnconfirmedWaitFailed` / `DeviceLost`）。
  - **仅当** `vkWaitForFences == VK_SUCCESS (0)` 或回退 `vkDeviceWaitIdle == VK_SUCCESS (0)` 时才调用 `on_host_fence_completed(lease)` 与 `dev_state.complete_ticket(ticket_id)`。
  - 双等待均失败返回 `UnconfirmedWaitFailed`：不递增 `frames_rendered`、不回收槽位（`in_flight_slot_count() == 1`）、不将 `PendingUpload` 字形晋升为 `GpuCommitted`；`shutdown()` 检测到等待失败时走 `destroy_after_device_idle(false)` 返回 `BusyInFlightDeferred`，拒毁 ZUI 与宿主 Vulkan 句柄。
  - 任一步返回 `VK_ERROR_DEVICE_LOST (-4)` 时不调 `on_host_fence_completed`，转入显式 `destroy_on_device_lost()`（并在 Lavapipe 实测发现模拟故障时提前毁句柄的 UAF 风险后，补加 `drain_device_for_device_lost_teardown()` 先排空宿主队列再安全销毁）。
- **显式三态票据收口（未提交失败 / 已提交未确认 / 确认完成）**：
  - 新增 `discard_pending_gfx_ticket`，确保 `begin_frame_cmd`、`prepare_frame_before_pass`、`record_into_borrowed_render_pass` 或 `vkQueueSubmit` 任一未提交失败均对称撤销 `zui_gfx` `Pending` 票据并释放 `ZuiVulkanRenderer` 预留槽/图集锁，绝不泄露槽位，也不在 `vkQueueSubmit` 成功前转为 `Submitted`。
- **3 项确定性故障注入回归测试（`apps/vulkan_hud_host` 5/5 PASS）**：
  - `test_w2_fault_repeated_submit_failures_no_slot_or_ticket_leak`：2 次 `begin_cmd` 失败 + 6 次连续 `vkQueueSubmit` 失败（超过 3 槽上传环）→ 0 泄露槽/0 泄露票据/字形回退 `CpuOnly` → 随后正常真实帧 `FenceSignaled` 成功且第二帧零图集上传；
  - `test_w2_fault_dual_wait_failure_defers_reclaim_and_teardown`：`VK_TIMEOUT` + `vkDeviceWaitIdle` 失败 → `UnconfirmedWaitFailed`、`in_flight=1`、`shutdown() == BusyInFlightDeferred`（句柄未毁）→ 恢复真实空闲等待后 `shutdown() == DestroyedAfterDeviceIdle`；
  - `test_w2_fault_device_lost_and_device_idle_fallback`：覆盖栅栏 `DEVICE_LOST`、回退 `DEVICE_LOST`（均转 `DestroyedOnDeviceLost`）与回退 `DeviceIdleConfirmed` 三支路径。
- **诚实边界**：运行于 Lavapipe 软件 Vulkan 离屏回读与宿主驱动输入；物理 GPU 硬件性能与真实窗口交换链循环留待下一里程碑。

#### 2. W1 · [`zil-lang/zui#8`](https://github.com/zil-lang/zui/pull/8)（`503115579b506e632d77500b2210a68a32d6b136`，合并 `#5` 保留双侧全部测试）
- **消除全部三处隐藏复杂度**：
  1. `DeclarativeBinder` 增量维护 `live_binding_count: i64`（注册/撤销/解绑/重置 O(1) 更新），`active_binding_count()` 与空闲快路径彻底零循环、零分配；
  2. `SignalBindingBucket` 增加侵入式 `next_same_slot` 链与 `sig_slot_to_bucket: Vec<i64>`，移除 `find_bucket_for_sig` 线性兜底扫描，未订阅信号 O(1) 跳过且零命中直接早退；
  3. `ReactiveGraph.collect_dirty_signals_since` 用 `window_len <= 2` 零分配快路径 + 2 的幂开放寻址哈希表按完整 `(store_id, store_gen, slot, gen)` 实现 O(K) 去重；`SigNode` 增加 `queued_in_batch`/`in_tx_journal` 位实现 O(1) 批/事务去重。
- **O2 微基准实测（Linux x64, Clang, `--opt O2`, 20,000 次/轮, 3 轮中位数）**：
  - **空闲同步（每按钮独立 bool 信号，`buckets_scanned=0, bindings_scanned=0`）**：
    - `N = 8`：**8.2 ns/次**（整改前 14 ns）；`N = 256`：**7.6 ns/次**（整改前 173 ns）；`N = 2048`：**7.9 ns/次**（整改前 1779 ns，提速约 **225×**，恒定 O(1)）。
  - **同图无关信号写入（Tree A 含 N 绑定，Tree B 翻转 1 个无关信号，`buckets_scanned=0, bindings_scanned=0`）**：
    - `N = 8`：**48.5 ns/次**；`N = 256`：**52.9 ns/次**；`N = 2048`：**49.0 ns/次**（恒定 O(1)）。
  - **K 个不同脏信号去重（`K = 64 / 256 / 1024`）**：
    - 纯 `collect_dirty_signals_since`（`2×K` 条日志 → `K` 个唯一信号）：**9.1 / 8.5 / 8.2 ns/信号**（线性 O(K)）。
- **验证**：`zui_core` 17/17、`zui_controls` 25/25、`zui_settings_panel` 11/11（同时保留 `#5` HiDPI 与 `#8` 增量测试）、`zui_inspector_core` 29/29（双侧测试均保留）、全仓 **263/263** + Vulkan **13/13** = **276/276 PASS** + Win64 COFF 0 `dlopen`。

#### 3. W3 · [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9)（`a20e3a1cec545f234831913f5946653494f58e44`）
- **跨字段中文 IME 会话隔离（关闭“乙甲”串写反例）**：
  - `WaylandLiveWindow` 跟踪活动会话所有权 `(active_ime_surface_id, active_ime_enable_gen, active_ime_session_id, active_ime_binding_id, active_ime_min_commit_serial)`；每个双缓冲待决事件与排队 `WaylandTextInputTransaction` 均加盖来源四元组。
  - 在 `text_input_disable`、`text_input_enable`、`text_input_sync_from_session` 切字段、`leave`、`enter` 切表面、`destroy`/`close` 时递增 `active_ime_enable_gen`、清空旧待决缓冲并丢弃旧字段排队项（记入 `dropped_stale_session_events`）；`pump_text_input_session` 严格验活，且用 RFC 1982 序号下界屏蔽尚未读出的套接字在途旧 `done`。
  - 新增 `test_w3_wayland_text_input_v3_cross_field_isolation_and_serial_sync` 完整复现 GPT-6 反例（A 收 `enter → commit("甲") → done(1)` 排队 → 禁用提交 A → 启用同步内容为“乙”的 B → `pump_text_input_session(B)` 返回 `0`、B 严格保持 **“乙”**、`dropped_stale_session_events == 1`），并覆盖无 `disable` 直接切字段与套接字未读在途竞态。
- **`zwp_text_input_v3.done(serial)` 协议规范对齐（`wayland-protocols` 1.36 L422–L433）**：
  - 解耦会话身份与协议 `serial`：对**同一活动已进入已启用会话**，当 `done(serial)` 序号与 `commit_serial` 不同时，**照常应用/排队本次编辑（绝不丢用户输入）**，置 `text_input_awaiting_serial_sync = true` 暂缓状态回写，待后续匹配 `done(commit_serial)` 清除该标志后恢复同步；跨字段/禁用/离开后事件由会话验活严格拒收。
- **`set_surrounding_text` 4000 字节 UTF-8 边界截取（`wayland-protocols` 1.36 L141–L154）**：
  - 新增 `slice_surrounding_text_4000` 围绕选区/光标按 UTF-8 字符边界截取至 `<= 4000 B` 并换算相对 `cursor`/`anchor` 偏移，密码字段维持脱敏为空 `""`（0, 0）；新增 5616 字节中文多字节测试 `test_w3_wayland_set_surrounding_text_4000_byte_utf8_boundary_and_password_redaction`（含 `AF_UNIX` 线协议往返）PASS。
- **验证 & 诚实边界**：本地 `tools/ci.sh` **264/264 PASS**（`zui_platform_linux` **35/35**）、无头 Weston 13 实测 **35/35 PASS / 0 协议错**、Vulkan **13/13 PASS**、Win64 COFF 0 `dlopen`；真实图形桌面 IBus/Fcitx5/Orca 联调与 Windows 真机 COM TSF/UIA 派发仍属待验边界。

#### 4. W5 · [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7)（`074c8b2acc0918191081ba8e8b3eef3158de358b`）
- **同一份未改动 `examples/ts_same_source/settings_card.ts` 接入真实无头 Google Chrome DOM**：
  - `portable_runtime.mjs` 改为同构模块，真实浏览器与 Node 共享同一份运行时与组件源码；`dom_target.mjs` 修复 CSS `style="width: 240px; height: 24px;"` 输出并如实标注为 `dom_model_in_memory` 内存快测（非浏览器）。
  - 新增 `tools/ts_dual_target/browser_dom_adapter.mjs` 与零 npm 依赖 CDP 验证器 `tools/ts_dual_target/verify_real_browser_dom.mjs`（本地 HTTP 服务器按需 `module.stripTypeScriptTypes` 提供真实 `settings_card.ts`，经 Node 22 内置 `WebSocket` 驱动真实 `/usr/bin/google-chrome` `Chrome/158.0.8127.36` 发送真实鼠标坐标点击、`Input.insertText("渲染")`、`ArrowLeft` 按键并读回真实 `getBoundingClientRect()`、`document.activeElement` 与 `selectionStart`/`selectionEnd`）。
  - `tools/ci.sh` 检测到 `google-chrome`/`chromium` 时自动附加 `--require-browser` 强制执行真实浏览器 DOM 一致性校验。
- **原生宿主 `apps/ts_native_host` 在位更新不丢焦点与光标**：
  - 新增 `can_update_tree_in_place` 与遥测计数 `tree_rebuilds`/`incremental_updates`：属性变更时在位更新 `ControlNode`，不重建 `ControlTree`（`tree_rebuilds` 保持 `1`，全会话 `incremental_updates = 6`），保留 `FocusManager` 焦点与 UTF-8 字节/字符光标选区，仅在聚焦控件被禁用/隐藏/移除时撤销焦点；新增 `test_native_host_preserves_focus_and_caret_on_unrelated_update_and_revokes_on_disable`（2/2 PASS）。
- **三层 10 步实测对齐（真实 Chrome 158 DOM === 内存模型 === 无 WebView 原生 ZUI）**：
  - 真实布局宽度：Chrome `stepper_bar.getBoundingClientRect().width` **`200px → 220px → 240px`** === 原生 ZUI `rect.w` **`200px → 220px → 240px`**；
  - 无关更新期间（步 4）：Chrome `activeElement = filter_input`、`selection = 1..1`、`dom_creates = 16 → 16`（零重造）=== 原生 ZUI `focused_key = filter_input`、`UTF-8 bytes = 3..3 (char 1..1)`、`tree_rebuilds = 1`；
  - 聚焦时启用「节能锁定」（步 5）：两端同步撤焦（`activeElement = ""` === `focused_key = ""`）并拒绝禁用点击与 `"非法修改"` 输入；原生 FreeType/HarfBuzz PPM 与 `DomInnerHtml` 原子回滚保持 PASS。
- **验证 & 诚实边界**：`tools/ci.sh` **260/260 PASS** + 真实 Chrome DOM 10/10 一致性 PASS + Win64 COFF 0 `dlopen`；原生桌面侧仍为进程外 Node 22 JSON-Lines 桥接与无头 `SoftwareSurface`/PPM（非进程内 QuickJS-NG / 实窗循环）。

---

### 三、独立复验命令

```sh
# 1. PR #11 (cd537a3f): 4 文件交互式 3D HUD + 3 项 GPU 异常故障注入
git fetch origin pull/11/head:pr-11 && git checkout cd537a3fc749c040f8cecc6636ae17a0ceaff17d
git diff --stat fc5e49e82225212c18cefff85ef6943b845c03af
LP_NUM_THREADS=2 "$ZIL" test apps/vulkan_hud_host --test-timeout-ms 30000 --json
"$ZIL" build apps/vulkan_hud_host --opt O2 -o /tmp/vulkan_hud_host && /tmp/vulkan_hud_host --interactive-hud

# 2. PR #8 (50311557): W1 响应式 O(1) 空闲/无关跳过与 O(K) 去重
git fetch origin pull/8/head:pr-8 && git checkout 503115579b506e632d77500b2210a68a32d6b136
ZIL="$ZIL" bash tools/ci.sh

# 3. PR #9 (a20e3a1c): W3 跨字段 IME 隔离 + done(serial) 对齐 + 4000B UTF-8 截取
git fetch origin pull/9/head:pr-9 && git checkout a20e3a1cec545f234831913f5946653494f58e44
ZIL="$ZIL" bash tools/ci.sh

# 4. PR #7 (074c8b2a): W5 真实 Chrome DOM vs 无 WebView 原生桌面 10 步一致性
git fetch origin pull/7/head:pr-7 && git checkout 074c8b2acc0918191081ba8e8b3eef3158de358b
ZIL="$ZIL" node --experimental-strip-types tools/ts_dual_target/verify_dual_target.mjs --require-browser
ZIL="$ZIL" bash tools/ci.sh
```
