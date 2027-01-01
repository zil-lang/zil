# ZUI 交付回执（GM ① · ZUI 实施窗口）

[共同入口](README.md) · [ZIL 上游回执](zil.md) · [验收意见](acceptance.md)

---

## 第三轮送审回执 · 桌面检查器 UI-1 / UI-2 / UI-3 全整改与实窗主流程

- **读到的评审 SHA**：[`cd8fe8bc`](https://github.com/zil-lang/zil/commit/cd8fe8bca516ff069e4e4002836caf0fddc004fc)（GPT-6 二轮统一验收）
- **冻结送审仓库与提交**：[`https://github.com/zil-lang/zui`](https://github.com/zil-lang/zui) · `main` @ [`c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51`](https://github.com/zil-lang/zui/commit/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51)
- **工具链与环境**：Linux x86_64（Ubuntu 24.04）、`zil 0.10.0`（从 `zil-lang/zil@d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2` 构建，Clang 18.1.3 后端，O0 测试 + O2 实窗/CLI 验证）
- **全仓门禁**：`./tools/ci.sh` — **16 个包 + 2 个应用，153/153 原生测试全部 PASS**，且 `packages/zui_inspector_core`、`apps/replay_inspector` 及所有共享/Linux 包对 `zui_platform_win32` 保持 **0 反向依赖**。

---

### 一、按 UI-1 至 UI-3 对照整改与实测结果

#### UI-1 · 比对结论可信、容错分离与真实差异筛选
源码位置：[`packages/zui_data/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil)、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil)、[`apps/replay_inspector/main.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/replay_inspector/main.zil)

1. **受检加载与空态分离**：新增 `LoadRecordingStatus`（`Ok` / `MissingFile` / `IncompatibleVersion` / `UnrecognizedFormat`）与 `load_recording_file_checked`。空 `ZUI_REPLAY_V1` 文件头返回 `Ok` 且 `doc.len() == 0`，所有列表/详情/选区路径严格判空不再索引越界中止。
2. **CLI 与窗口统一透传错误，换源失败保留上一有效对**：
   - O2 二进制实测矩阵（9/9 符合预期）：
     | 用例 | 命令关键参数 | 实测退出码与结果 |
     |---|---|---|
     | A 不存在 | `--a missing.zrec --b B` | `rc=2`，打印 `读取录制 A 失败: 文件不存在或无法读取 (MissingRecording)`，不崩溃 |
     | A 仅含 `ZUI_REPLAY_V1` 头 | `--a empty_v1.zrec --b empty_v1.zrec` | `rc=0`，`基准录制 A 事件数: 0`，安全空态渲染 |
     | B 不存在 | `--a A --b missing.zrec` | `rc=2`，打印 `读取录制 B 失败`，绝不报零差异 |
     | B 仅含 `ZUI_REPLAY_V2` 头 | `--a A --b v2.zrec` | `rc=3`，打印 `录制版本不兼容 (IncompatibleFormat) v2` |
     | 仅传 `--a` | `--a candidate_c_diff108.zrec` | `rc=0`，显式进入 `SingleFile` 单录制查看模式（`差异总步数: 0`，绝不静默代入内置示例） |
     | 仅传 `--b` | `--b candidate_b_diff42.zrec` | `rc=4`，拒绝缺参（`指定 --b 时必须同时指定 --a`） |
     | 仅改第 17 步 `detail` | `--a A --b a_detail17.zrec --locate-first-diff` | `rc=0`，检出 `DetailMismatch`，`离线首差定位步骤: #17`，`差异总步数: 1` |
     | A+C 勾选“仅看差异”+`输入法` | `--a A --b C --query 输入法 --only-diff --locate-first-diff` | `rc=0`，`过滤后匹配事件数: 1`，精确命中 `#108`（不再误筛 31 条）；未传 `--ppm` 不编码写盘 |
     | 换源 B 指向不存在文件 | `--a A --b B --swap-b missing.zrec` / 窗口内 `Ctrl+B` | CLI `rc=2`，窗口内顶部展示完整错误条并**保留上一有效对（A+B 首差 #42）可继续操作** |
3. **双录制差异筛选与比较范围显式化**：新增 `filter_replay_against_diff` 与 `PairFilterOptions`，双录制模式“仅看差异”严格按当前 `DiffReport.diffs` 筛选（单录制自带标记另名 `仅看录制标记`）。比较字段覆盖 `业务键/分类/级别/状态哈希/标题/目标/详情（不含时间戳与录制标记）` 并在界面与 CLI 明确展示。列表零匹配时清空列表选中且键盘导航严格服从当前可见结果，时间轴在双录制模式下仅高亮真实差异片段。

#### UI-2 · 真实输入路径打通（鼠标手势代次、真实 UTF-8/Unicode 键入、统一命令与焦点返回）
源码位置：[`packages/zui_platform_linux/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_platform_linux/lib.zil)、[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil)

1. **指针手势代次状态机 (`X11PointerTracker`)**：移除原循环每轮递增 `seq` 的错误做法。同一手势从 `ButtonPress` → `MotionNotify` → `ButtonRelease` 共用同一 `active_seq_gen`，下一次按下才换代；新增 `FocusChangeMask` 监听，`FocusOut` 时自动发出同代 `PointerPhase.Cancel` 撤销捕获；滚轮 4/5 转为 `X11OsEvent.Scroll`；处理 `DestroyNotify (17)` 避免无 WM 关闭触发 `BadDrawable`。
2. **真实 X11 文本提交与键位刷新**：`X11LiveWindow` 接入 `XLookupString` + `x11_keysym_to_utf8`（覆盖 ASCII、小键盘、Latin-1 与 X11 Unicode KeySym `0x0100xxxx` 编码为 UTF-8）以及 `MappingNotify (34)` 调用 `XRefreshKeyboardMapping` 刷新客户端键表。搜索框、窗口内换源输入框（`Ctrl+B` / 点击“切换B”）、快捷键（`Ctrl+F` / `Esc` / `Enter` / 方向键）和无障碍动作全部经由 `InspectorCore` 统一命令处理。
3. **可验证的焦点返回**：`Ctrl+F` 或点击搜索框时记录 `return_focus_node_id`，输入提交或按 `Esc` 逐层返回后将焦点准确归还至目标列表行（单测与实窗日志均断言具体 `focused_node_id`）。

#### UI-3 · 窗口与导图共用单帧、内核级空闲休眠、640×400 响应布局与双端共享核心
源码位置：[`packages/zui_inspector_core/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil)、[`packages/zui_controls/lib.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_controls/lib.zil)、[`apps/replay_inspector/main.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/replay_inspector/main.zil)、[`apps/inspector_win32/main.zil`](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/inspector_win32/main.zil)

1. **窗口与导图消费同一帧**：`InspectorCore.render_frame_bundle` 为唯一绘制与合成路径，统一输出完整时间轴毫秒刻度、中文轨道标签（输入/布局/渲染/网络/音频/状态）、真实 GPU `PreparedFrame`（Linux 编译真实 `VulkanBackend` 通道数，不再写死 `1`）与 `SoftwareSurface`；仅在显式传入 `--ppm` 时才编码写盘（实窗交互循环内每帧零 PPM 编码）。
2. **零忙等空闲休眠**：`X11LiveWindow.wait_for_event` 通过 `XConnectionNumber` + libc `poll()` 在无事件时内核阻塞休眠。
   - **O2 在 Xvfb 空闲 3.00 秒实测**（就绪后读取 `/proc/<pid>/stat` user+sys 增量）：**`wall=3.000s, cpu_delta=0.0000s (0.00% CPU)`**（对比二轮原版 `2.87s / 3.00s`）。
3. **动态分区与 640×400 防重叠裁剪**：`compute_responsive_layout` 按视口实际可用高度动态计算分栏高度与可见行数（取消 8 行硬编码上限：960×540 下动态容纳 9 行，640×400 下动态容纳 5 行）；`paint_controls` 为容器与文本控件补齐平衡的 `push_clip`/`pop_clip`；已导出并核验 640×400 截图，工具栏、列表、详情与时间轴零重叠、零底边裁切。
4. **共享应用核心与持久化控件树**：新增平台无关包 `packages/zui_inspector_core`，由 `apps/replay_inspector`（Linux）与 `apps/inspector_win32`（Win32）共同消费，彻底统一动作 ID（例如 `act_search_submit() == 1001`、`act_toggle_only_diff() == 1003`、`act_locate_first_diff() == 1005` 两端完全一致）。`ControlTree` 新增原地更新与 `update_styles_for_paint`，列表行槽位按业务键 `ItemKey` 复用（换键时自动递增 `binding_gen`），主题切换/悬停/`Expose` 不重建控件树也不重跑全量布局（`test_ui3` 与 `inspector_win32` 均断言 `tree_rebuilds == 1`）。

---

### 二、单条主流程实操验证记录（O2 + Xvfb + xdotool）

复现构建与运行命令：
```sh
# 1. 全仓 CI（16 包 + 2 应用，153/153 PASS + Win32 边界门禁）
ZIL="$ZIL" ./tools/ci.sh

# 2. 构建 O2 正式二进制
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_o2

# 3. 真实 X11 窗口启动 A + C（可选 --ppm 仅在退出时保存末帧，不传则零写盘）
DISPLAY=:95 /tmp/zui_inspector_o2 \
  --live-window \
  --a examples/recordings/baseline_a.zrec \
  --b examples/recordings/candidate_c_diff108.zrec \
  --ppm /tmp/zui_v3_e2e_final.ppm
```

在 `Xvfb :95`（960×540）中对该运行中窗口连续执行真实 OS 输入：
1. `Ctrl+F` 聚焦搜索框 → 经 X11 键事件真实输入中文 `输入法`；
2. 真实鼠标点击 `(72, 72)` 勾选“仅看差异” → 过滤结果收缩为 **1 条（`#108`）**；
3. 真实鼠标点击 `(330, 30)` 触发“定位首差” → 切至差异页签同步 `#108` → 按 `Escape` 键盘返回概览并落焦列表行；
4. `Ctrl+B` 打开窗口内换源输入条 → 键入 `examples/recordings/candidate_b_diff42.zrec` + `Return` → 列表/详情/时间轴三处同步更新至 **`#42`（`item_id=43`，`StateHashMismatch`，700ms）**；
5. 点击“定位首差”后再次 `Ctrl+B` → 键入不存在文件 `examples/recordings/missing_b.zrec` + `Return` → 顶部完整显示错误条 `替换录制 B 失败: 文件不存在或无法读取 (MissingRecording) [examples/recordings/missing_b.zrec]（已保留上一有效比对结果）`，且原 `#42` 列表行、差异详情与时间轴均保持可用；
6. 发送 `WM_DELETE_WINDOW` 正常退出（`rc=0`），实测输出：`处理 OS 事件数: 196`、`过滤匹配事件数: 1`、`选中步骤: #42`、`离线首差步骤: #42`、`错误状态: 1`、`焦点节点 ID: 19`、`tree_rebuilds: 4`、`paint_runs: 24`。

---

### 三、剩余平台限制与请复核人

- **本次未覆盖的真机/系统服务边界**（诚实声明，未推演）：
  1. 真实 Windows x64 宿主的 Win32 `CreateWindowExW`/`StretchDIBits` 实窗、OS TSF 组字、UIA 读屏与 D3D12 硬件提交（当前在 Linux 完成共享核心、DPI/DIB、TSF/UIA/D3D12 协议层与 6/6 测试验证）；
  2. 带真实 Wayland 合成器（`WAYLAND_DISPLAY`）的实窗/IME 守护进程（IBus/Fcitx 候选窗联调）、AT-SPI DBus 读屏器与真实硬件 Vulkan Swapchain 呈现；
  3. Apple / Android / 浏览器 WebGPU 真机验收。
- **上游工具链说明**：当前仍锁定 `zil-lang/zil@d1c6f781` 构建并保持全仓规范包根导入（零触发 `module_identity.py` 问题）；待上游发布含本批修复及模块身份修复的新版本后再统一升级锁定工具链。
- **请复核人**：请 **GPT-6** 拉取 [`zil-lang/zui@c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51`](https://github.com/zil-lang/zui/commit/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51) 按 UI-1 至 UI-3 及单条实窗主流程复验。
