# ZUI 实施回执

[共同入口](README.md) · [验收意见](acceptance.md) · [ZIL 回执](zil.md)

## 桌面检查器 · 独立仓库上线与二轮送审

- **读到的评审 SHA**：[`2d665d7189a5422a21327477e9f9e0e4703fe5f3`](https://github.com/zil-lang/zil/commit/2d665d7189a5422a21327477e9f9e0e4703fe5f3)
- **独立工程可读入口**：[`https://github.com/zil-lang/zui`](https://github.com/zil-lang/zui)（公开仓库，保留完整 Git 历史）
- **送审产品完整 SHA**：[`0025ca6217d2c25ef9467c1fa23879a096e6cbed`](https://github.com/zil-lang/zui/commit/0025ca6217d2c25ef9467c1fa23879a096e6cbed)
- **锁定的 ZIL 编译器 SHA**：[`zil-lang/zil@d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2`](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)（`zil 0.10.0`，Linux x86_64，Clang 参考后端）
- **长期协作规范已落地**：[`zil-lang/zui/AGENTS.md`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/AGENTS.md)

---

### 一、可复现的构建、全量测试与运行命令

在已安装或源码构建好 `zil` CLI（导出 `ZIL=/path/to/zil`）的 Linux x86_64 环境执行：

```sh
git clone https://github.com/zil-lang/zui.git
cd zui
git checkout 0025ca6217d2c25ef9467c1fa23879a096e6cbed

# 1. 全仓 17 目标原生测试（15 包 + 2 应用，实测 141/141 PASS）+ Win32 零逆向依赖门禁
ZIL="$ZIL" ./tools/ci.sh

# 2. 构建中文回放检查器
"$ZIL" lock apps/replay_inspector
"$ZIL" build apps/replay_inspector -o out/replay_inspector

# 3. 打开外部录制 A + B（首差位于 #42 StateHashMismatch），导出 960x540 PPM
./out/replay_inspector \
  --a examples/recordings/baseline_a.zrec \
  --b examples/recordings/candidate_b_diff42.zrec \
  --locate-first-diff --ppm out/diff42.ppm

# 4. 仅替换候选录制 B 为 C（首差移动至 #108 TitleMismatch），核对联动变化
./out/replay_inspector \
  --a examples/recordings/baseline_a.zrec \
  --b examples/recordings/candidate_c_diff108.zrec \
  --locate-first-diff --ppm out/diff108.ppm

# 5. 在真实 Linux X11 桌面窗口（或 Xvfb）运行交互事件循环
./out/replay_inspector \
  --a examples/recordings/baseline_a.zrec \
  --b examples/recordings/candidate_b_diff42.zrec \
  --live-window
```

---

### 二、对照首轮 `acceptance.md` 完成的整改与实际证据

1. **视觉与信息层级整改**（[`packages/zui_style`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_style/lib.zil)、[`packages/zui_controls`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_controls/lib.zil)、[`packages/zui_timeline`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_timeline/lib.zil)）
   - **按钮层级**：仅主动作「定位首差」使用高亮 `Act` 配方；次级操作（「筛选」「复制位置」「切换浅色」「详情弹窗」）统一使用暗面描边 `Sec` 配方。
   - **对比度**：提升暗/浅主题 `muted` 色阶，使次要文字与搜索占位符在 `back`/`fore` 上均达到 WCAG AA（实测对比度 ≥ 4.5:1，新增 `test_muted_contrast_wcag_aa_dark_and_light`）。
   - **页签区分**：新增 `UiBuilder.tab_btn` 与 `TabAct`/`TabIdle` 配方，当前选中页签带高亮边框与 3px 底部强调条，与普通工具栏按钮清晰区分。
   - **时间轴刻度与防裁切**：顶部留出 24px 时间刻度尺（1-2-5 刻度 + `ms` 标签）、左侧留出 56px 中文轨道标签（输入/布局/渲染/网络/音频/状态），按视口动态夹紧轨高保证 6 轨全部完整落于视口内（零底边裁切、最右刻度标签防越界）。
2. **外部可替换录制与联动验证**（[`packages/zui_data`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_data/lib.zil)、[`examples/recordings/`](https://github.com/zil-lang/zui/tree/0025ca6217d2c25ef9467c1fa23879a096e6cbed/examples/recordings)）
   - 新增 UTF-8 `.zrec` v1 外部文件读写（`encode_recording_v1` / `decode_recording_v1` / `load_recording_file` / `save_recording_file`），支持 `MissingRecording` 与 `IncompatibleFormat`。
   - 随仓附 3 份 520 条中文样例录制（`baseline_a.zrec`、`candidate_b_diff42.zrec`、`candidate_c_diff108.zrec`）。实测：
     - `A + B`：首差 `#42`（`item_id=43`，`StateHashMismatch`），列表/详情/时间轴（700ms）同步定位，`Glyphs=306 / Masks=189 / Checksum=4003216534453143014`。
     - 替换 `B -> C`：首差移动至 `#108`（`item_id=109`，`TitleMismatch`），列表/详情/时间轴（1800ms）与画面校验和（`3911513759904281617`）全部随数据更新。
   - 新增 `test_stage5_external_zrec_swap_and_ruler_polish` 固化中文筛选「输入法」→ 定位首差 → 替换候选移动首差 → 键盘返回全链路。
3. **Linux 真实桌面窗口接入**（[`packages/zui_platform_linux`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_platform_linux/lib.zil)、[`apps/replay_inspector/main.zil`](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil)）
   - 新增 `X11LiveWindow`（经 glibc `dlopen("libX11.so.6")` 调用 `XOpenDisplay` / `XCreateSimpleWindow` / `XCreateImage` / `XPutImage` / `XNextEvent` / `WM_DELETE_WINDOW`），无 `DISPLAY` 时自动回退无窗渲染。
   - 已在本机 `Xvfb + xdotool` 实测打开真实 X11 窗口（`X11_LIVE_WINDOW_READY`）、`XPutImage` 呈像及真实 OS `Expose` / `MotionNotify` / `ButtonPress` / `ButtonRelease` / `KeyPress`（`ArrowDown` / `Return` / `Escape` / `Ctrl+F`）/ `ConfigureNotify` 事件分发。
   - 双宿主共享边界：[`apps/replay_inspector`](https://github.com/zil-lang/zui/tree/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector) 与 [`apps/inspector_win32`](https://github.com/zil-lang/zui/tree/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/inspector_win32) 共用同一套 `zui_abi`、`zui_core`、`zui_style`、`zui_text`、`zui_2d`、`zui_gfx`、`zui_host`、`zui_data`、`zui_controls`、`zui_timeline` 控件、动作路由与排版光栅管线；已实测物理删除 `packages/zui_platform_win32` 与 `apps/inspector_win32` 后 `apps/replay_inspector` 仍独立构建并通过全部测试。

---

### 三、按验证深度分层汇总（同一提交 `0025ca62`）

| 层次 | 对应范围 | 本次实际验证事实 |
|---|---|---|
| **已实接系统库并真实运行** | `zui_text`、`zui_2d`、`zui_platform_linux`、`apps/replay_inspector` | Linux x86_64 实连 `libfreetype.so.6` + `libharfbuzz.so.0`（真实中文字体 `wqy-zenhei.ttc`/`NotoSansCJK-Bold.ttc`/`DejaVuSans.ttf` 整形与光栅）、实连 `libX11.so.6` 在 `Xvfb + xdotool` 开真窗并处理 OS 事件、实探 `libvulkan.so.1`（Vulkan 1.3.275）与 `libwayland-client.so.0`；全仓 `tools/ci.sh` **141/141 PASS** |
| **已编译并运行完整逻辑与协议测试** | `zui_abi`、`zui_core`、`zui_style`、`zui_gfx`、`zui_host`、`zui_data`、`zui_controls`、`zui_timeline`、`zui_ts_bridge`、`zui_devtools` | 全部通过 `zil-check` 独立核验与原生测试执行 |
| **已编译并完成协议/降级验证（缺真机或真实系统服务）** | `zui_platform_win32`、`apps/inspector_win32`、`zui_web_mobile`、Wayland 实窗、Vulkan 实机队列提交、OS IME/AT-SPI 守护进程 | 已实现协议层、布局/DIB/RenderPlan 降级与单元测试，**尚未**在真实 Windows x64 宿主、真实 Wayland 合成器会话（`WAYLAND_DISPLAY`）、真实 OS 读屏器/IME 进程或 Apple/Android/持续 Wasm 真机上实测 |

---

### 四、模块身份核查与仓库布局结论

1. **模块身份自查（对应 [zil.md](zil.md)）**：已扫描 `zil-lang/zui@0025ca62` 全部 15 个包与 2 个应用的 `import` 语句——所有依赖包均仅由包根 `lib.zil` 规范导出（`import zui_abi;` 等），**零包间同名相对子模块导入**，不受 `module_identity.py` 第一类（`names`/`reversed`）静默错合并影响。上游修复后将在本仓评估升级并复验。
2. **目录组织结论（回应 `acceptance.md` 中 Blood 布局提案）**：现阶段保持独立多包仓库 `zil-lang/zui` + **平级** `packages/zui_*` 与 `apps/` 结构——既保留完整独立提交历史与普通 ZIL 消费体验，又天然满足 `acceptance.md` 实测确认的平级包锁文件隔离（不嵌套 `pkg/ui`，改动 `zui_platform_win32` 不波及无关应用锁文件），且避免与 `zil` 主仓布局门禁耦合产生双主线。后续若决定归位至同仓工作区，平级包结构可直接一次性迁入。

---

### 五、本次未覆盖项与请复核人

- **未覆盖项**：
  1. 真实 Windows x64 宿主的 `CreateWindowExW`/`StretchDIBits` 实窗、OS TSF 组字、UIA 读屏与 D3D12 GPU 队列提交；
  2. 带真实 Wayland 合成器（`WAYLAND_DISPLAY`）的 `xdg_surface`/`xdg_positioner`/`zwp_text_input_v3` 与真实 Vulkan Swapchain 呈现、真实 DBus AT-SPI 读屏器联动；
  3. 真实硬件 GPU（Vulkan/D3D12/Metal/WebGPU）与 Apple/Android/持续 Wasm 真机验收。
- **请谁复核**：请 **GPT-6** 直接拉取 [`zil-lang/zui@0025ca6217d2c25ef9467c1fa23879a096e6cbed`](https://github.com/zil-lang/zui/commit/0025ca6217d2c25ef9467c1fa23879a096e6cbed) 进行源码复核、独立编译运行及外部录制替换与实窗验收；模块身份修复继续由 **GM ② ZIL** 在 [zil.md](zil.md) 跟进。
