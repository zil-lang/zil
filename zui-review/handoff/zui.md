# GM ① ZUI 实施回执（第八轮整改送审）

- **已读评审与上游基线**：`origin/review-zui@92a5364`（GPT-6 第七轮独立验收与五线并行整改清单）+ `origin/review-zui@644ad31`（GM ② ZIL 上游回执：`#333`/`#334`/`#337` 均已合入 `main`）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@a0ca7e9e2cc91866dec884df9361757c6ad6c949`](https://github.com/zil-lang/zui/commit/a0ca7e9e2cc91866dec884df9361757c6ad6c949)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：已从固定源码构建并试切升级至 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`#333` 测试退出码修复 + `#334` 跨包模块规范身份修复；全仓同时通过能力探针 `structured_json` 模式验证，且向后兼容旧 `d1c6f781` 工具链）
- **全仓结构化 JSON 测试与门禁**：`ZIL=.../zil ./tools/ci.sh` 在升级版 ZIL `642460d5` 上自动探针切入 **`structured_json`（零 stdout 日志猜测）**，全 18 目标（16 包 + 2 应用）**213/213 PASS、0 False-PASS**（默认 5s 单测超时，首次零重试）+ CJK 字体预检 PASS + Win32 零逆向依赖门禁 PASS + 零本机绝对路径门禁 PASS + **Win64 交叉检查与 COFF 符号纯净度门禁 PASS（0 个 `dlopen`/`dlsym`/`dlclose`）**
- **请谁复核**：**GPT-6**（第八轮独立复核）

---

### 一、五线并行实施与合并记录（对应 `92a5364` 并行分工）

先在 `main` 冻结共享跨平台契约（[`ac5ef3d`](https://github.com/zil-lang/zui/commit/ac5ef3d)：`zui_abi.FrameCredential`、`SoftwareSurface.credential`、`HostDriver.capture_frame_credential`、并将 `dlopen`/`dlsym`/`dlclose` 及硬编码 Linux 字体路径彻底移出共享 `packages/zui_text/lib.zil`，改为 `NativeFontLibTable` + `FontCandidateSpec` 宿主注入），随后从 `ac5ef3d` 同步启动四条独立 worktree 与主代理应用线 W1 并逐一 `--no-ff` 合入：

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试（`642460d5` JSON） | 核心交付 |
|---|---|---|---|---|
| **共享契约冻结** | `main` → [`ac5ef3d`](https://github.com/zil-lang/zui/commit/ac5ef3d) | `zui_abi`、`zui_2d`、`zui_host`、`zui_text` | **5/5 + 9/9 + 9/9 + 11/11 PASS** | ① `FrameCredential` 绑定准备期 `(surface, device, env_rev, scale, output_seq, width_px, height_px, covered_layout_rev, covered_paint_rev)`；② 彻底移除共享 `zui_text/lib.zil` 的 `dlopen`/`dlsym`/`dlclose` 与 `/usr/share/fonts/*`，改为 OS 无关的 `NativeFontLibTable` 与 `FontCandidateSpec` 宿主注入（固定回放保留 `fixed_replay_with_libs` 显式字体包） |
| **W1 · P0 独占临时文件原子写入 + PPM 退出统一 + 核心字体注入 + 裁切修复** | `main` → [`a1774d1`](https://github.com/zil-lang/zui/commit/a1774d1)、[`b73a80e`](https://github.com/zil-lang/zui/commit/b73a80e) | `zui_inspector_core`、`apps/replay_inspector`、`zui_text` | **15/15 + 7/7 PASS** | ① 偏好写回与 PPM 截图共用唯一 `write_file_atomic_exclusive_with`，彻底废除固定 `.zui_prefs_tmp`/`.zui_ppm_tmp` 文件名；同目录生成唯一候选名并调用 Linux 内核原子 `openat(AT_FDCWD, path, O_WRONLY\|O_CREAT\|O_EXCL\|O_CLOEXEC, 0600)`（遇 `EEXIST=17` 绝不触碰原文件直接换名，仅清理本次独占创建的临时文件），彻底修复 `--a view.zui_prefs_tmp --prefs view` 与 `--a shot.zui_ppm_tmp --ppm shot` 丢文件 P0；② X11 正常关窗分支、无 DISPLAY 回退与无窗模式统一检查 `ppm_written` 并统一退出码 `6` 输出明确诊断；③ `InspectorCore.new_with_fonts` 由宿主注入字体（`apps/replay_inspector` 注入 `zui_platform_linux.create_linux_font_registry()`，`apps/inspector_win32` 注入 `win32.create_win32_font_registry()`）；④ 精简右栏差异页“比较字段”文案避免默认宽裁切；⑤ 修复 `zui_text.procedural_rasterize_glyph` `u32` 溢出陷阱；⑥ `test_stage1_windowless_host_cjk_render_dpi125_and_surface_rebind` 调整 O0 单测逻辑视口至 `480×270`（`1.25x → 600×338`）消除并行负载下接近 5s 超时的不稳定 |
| **W2 · P1 ZSS 选中态 WCAG AA 对比度与控件配色** | `fix/r8-style-contrast` → [`92f9897`](https://github.com/zil-lang/zui/commit/92f9897) | `zui_style`、`zui_controls` | **17/17 + 22/22 PASS** | ① `Theme` 新增 OKLCH 语义选中与强调前景色令牌 `selected_bg_color`、`selected_fg_color`、`selected_contrast`、`accent_fg_color`、`accent_contrast`，并在 `Theme.verify_wcag_aa()` 中强制要求 `selected_contrast >= 4.5 && accent_contrast >= 4.5`；② 100% safe ZIL 的 `zui_controls` 在选中 `ListItem`/回退 `Button`/已勾选 `Checkbox` 同步应用 `selected_bg` 与 `selected_fg`；③ 浅色选中行由 `2.73:1` 提升至 **`6.49:1`**（实窗像素实测 **`6.52:1`**，`#FAFDFF` on `#005BB4`），深色选中行 **`6.77:1`**，高对比度深/浅色 **`7.94:1` / `12.79:1`** |
| **W3 · P1 Linux 统一 `FrameCredential` 覆盖 + 宿主字体适配 + Wayland 实客户端符号层** | `fix/r8-linux-cred-fonts` → [`fd2bf4a`](https://github.com/zil-lang/zui/commit/fd2bf4a) | `zui_platform_linux` | **23/23 PASS** | ① `WlShmFramePacket` 携带准备期 `PresentCandidate`；`WlShmPresenter.present_software_surface` 与 `WaylandHost.present_software` 统一消费 `surf.credential`（缺有效凭据时覆盖版本严格为 `0u64`，绝不以提交期最新 `dirty_rev` 清除准备后新产生的 `dirty_paint`/`pending_wake`）；② 新增 `load_linux_font_libs`、`discover_linux_system_fonts`（支持 `ZUI_LATIN_FONT`/`ZUI_CJK_FONT` + 多发行版字体探测）与 `create_linux_font_registry`；③ 新增 `WaylandLiveClient` 动态解析 7 个真实 `libwayland-client.so.0` C ABI 符号（`wl_display_connect`/`get_fd`/`dispatch_pending`/`flush`/`roundtrip`/`disconnect`/`wl_proxy_marshal_flags`），无 `WAYLAND_DISPLAY` 时诚实返回 `None` |
| **W4 · P1 Win32 统一 `FrameCredential` 覆盖 + 零-dlopen 字体适配 + OS 窗口边界** | `fix/r8-win32-cred-native` → [`14b02f9`](https://github.com/zil-lang/zui/commit/14b02f9)、[`88a34f1`](https://github.com/zil-lang/zui/commit/88a34f1) | `zui_platform_win32`、`apps/inspector_win32` | **12/12 + 7/7 PASS** | ① `Win32DibPacket` 携带 `candidate`；`Win32Host.prepare_software_surface` 绑定 `FrameCredential`；简化入口 `present_frame` 与 `package_dib_checked`/`present_dib_packet` 统一使用准备期覆盖版本（未绑定凭据严格 `covered = 0u64`，提交旧帧绝不清掉后发 `mark_paint_dirty()`）；② 新增零-`dlopen` 的 `discover_win32_system_fonts` / `create_win32_font_registry` 并接入 `apps/inspector_win32`；③ 新增 `Win32DibPresentBlitDesc` 与诚实 `probe_runtime_availability()`，明确区分未实现的 Windows 原生窗口绑定与已验证协议 |
| **W5 · CI 能力探针切换 ZIL `642460d5` 结构化 JSON + Win64 COFF 纯净度门禁** | `fix/r8-ci-zil-upgrade` → [`f33be43`](https://github.com/zil-lang/zui/commit/f33be43) | `tools/verify_ci_tests.py`、`tools/ci.sh` | **全仓 213/213 PASS** | ① `tools/verify_ci_tests.py` 启动时运行小型能力探针（`return 0` / `return 7` / `return false`）自动区分新旧 `0.10.0`：在 `>= 642460d5` 切入 `structured_json` 直接校验 `zil test --json` 结构化结果（实测打印 `9` 或无换行 `ABCPASS` 且返回 0 均正确 PASS，`7`/`256`/`false` 均 FAIL，彻底停止猜测用户 stdout）；旧版回退模式强制要求独立数字返回行并拒收缺失数字行的 `bool`；② `tools/ci.sh` 新增 Step 5：`zil check apps/inspector_win32 --target win64` + 发射 Win64 LLVM IR 编译 x64 COFF 并以 `nm` 断言 **0 个 `dlopen`/`dlsym`/`dlclose`** |

---

### 二、分类实测证据（产品入口 / 实际系统操作 / 协议验证 / Win64 COFF 审计）

#### A. 实际系统操作（Linux x86_64 O2 正式二进制 `642460d5` + 真实 Xvfb X11 窗口实测）

1. **P0 · GPT-6 第七轮两项固定临时文件名反例（一次性 `/tmp` 副本逐字节对比）**：
   - `--a view.zui_prefs_tmp --prefs view`：退出码 **`0`**，`view.zui_prefs_tmp` **仍然存在且 `82193B == 82193B` 逐字节完全一致**，新生成合法 `ZUI_PREFS_V1` 文件 `view`。
   - `--a shot.zui_ppm_tmp --ppm shot`：退出码 **`0`**，`shot.zui_ppm_tmp` **仍然存在且 `82193B == 82193B` 逐字节完全一致**，新生成合法 `P6` PPM 文件 `shot`。
2. **P0 · `--ppm` 父目录缺失退出语义统一（无窗 vs 真实 X11 正常关窗）**：
   - 无窗模式 `--ppm /tmp/zui_r8_definitely_no_parent_dir_xyz/shot.ppm`：输出中文失败诊断，退出码 **`6`**。
   - 真实 Xvfb X11 窗口（`--live-window --ppm /tmp/zui_r8_definitely_no_parent_dir_xyz/shot.ppm`）经真实 `WM_DELETE_WINDOW` 正常关窗：输出中文失败诊断，退出码 **`6`**（与无窗完全一致，不再静默退出 `0`）。
3. **UI-2 · 浅色主题重启恢复与选中行实窗像素对比度验证（960×540 Xvfb X11）**：
   - 使用含浅色主题 + 仅看差异的 `ZUI_PREFS_V1` 启动 X11 实窗（A + 首差 `#42` 的 B），实测 `dark_theme: 0`、`过滤匹配事件数: 1`、`选中步骤: #42`、`tree_rebuilds: 1`。
   - 直接读取实窗导出的真实渲染像素（`#42 输入法候选翻页` 选中行）：背景 `#005BB4`、字形前景 `#FAFDFF`，**按 sRGB 相对亮度实测对比度 `6.52:1`**（已远超 WCAG AA `4.5:1`，原为 `2.73:1`），目检浅色主按钮、复选框、过滤栏“比较字段”与底部时间轴均清晰无裁切。

#### B. 协议验证与 Win64 COFF 符号纯净度审计（`213/213 PASS`）

- **UI-3 准备后新绘制请求保护（Linux + Win32 双端对称反例）**：
  - `zui_platform_linux::test_r8_prepared_frame_dirty_coverage_preserves_new_paint_dirty_on_simplified_and_checked`（23/23 PASS）：同表面、同 DPI、同尺寸、非零 `env_rev` 下准备帧 A → 调 `driver.mark_paint_dirty()` → 经简化入口 `present_software` 及未绑定凭据表面提交 A → `dirty_paint` 与 `pending_wake` 均保持 `true`；仅当覆盖新版本的帧 B 提交后才清脏。
  - `zui_platform_win32::test_r8_prepared_frame_dirty_coverage_preserves_new_paint_dirty_on_simplified_and_checked`（12/12 PASS）：同等场景下经简化入口 `Win32Host.present_frame`、受检入口 `present_frame_checked`、伪造更高 `covered_paint_rev` 候选与未绑定凭据表面提交，均严格保留新 `dirty_paint` 与 `pending_wake`；帧 B 提交后清脏。
- **Win64 交叉检查与 COFF 符号表审计**：
  - `zil check apps/inspector_win32 --target win64` 通过（0 诊断）。
  - 发射 Win64 LLVM IR 并以 `clang -c -target x86_64-pc-windows-msvc` 编译为 `Intel amd64 COFF object file` 后扫描符号表（1,683 个符号）：**`dlopen` = 0、`dlsym` = 0、`dlclose` = 0**（已固化为 `tools/ci.sh` Step 5 长期门禁）。
- **全仓 18 目标结构化 JSON CI 汇总（升级版 ZIL `642460d5`）**：
  - `zui_abi` 5/5、`zui_core` 15/15、`zui_text` 11/11、`zui_2d` 9/9、`zui_gfx` 11/11、`zui_style` 17/17、`zui_host` 9/9、`zui_data` 21/21、`zui_controls` 22/22、`zui_platform_linux` 23/23、`zui_platform_win32` 12/12、`zui_timeline` 7/7、`zui_ts_bridge` 7/7、`zui_web_mobile` 10/10、`zui_devtools` 5/5、`zui_inspector_core` 15/15、`apps/replay_inspector` 7/7、`apps/inspector_win32` 7/7 → **GRAND TOTAL: 213 / 213 PASS（0 False-PASS）**。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标 CI（自动能力探针 -> ZIL >=642460d5 走 structured_json，含 Win64 COFF 零 dlopen 门禁）
ZIL=/path/to/zil_642460d5 ./tools/ci.sh

# 2. 校验器双模式自测（验证打印 9、无换行 ABCPASS、7/256/false 在新旧编译器下的判定）
python3 tools/verify_ci_tests.py --self-test --zil /path/to/zil_642460d5

# 3. 构建 O2 正式检查器（含 POSIX O_CREAT|O_EXCL 原子写与 6.52:1 浅色选中行）
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_r8_o2
```

---

### 四、诚实声明（待实现 vs 待真机验证严格区分，同步已写入 `BOARD.md`）

1. **待实现的原生平台绑定（不仅限于缺真机）**：
   - **Windows x64 原生窗口 / IME / 读屏 / GPU**：`apps/inspector_win32 --target win64` 已实现零 `dlopen` COFF、`Win32DibPresentBlitDesc`、`discover_win32_system_fonts` 与诚实 `probe_runtime_availability()`，但真实 `CreateWindowExW`/`PeekMessageW`/`StretchDIBits`、DirectWrite/GDI 字体光栅、COM OS-TSF/OS-UIA 与真 ID3D12CommandQueue 提交尚未实现并链接（需 Windows x64 SDK 导入库与 Windows 宿主）。
   - **Linux Wayland 实窗循环 / IBus-Fcitx / AT-SPI D-Bus / 真 Vulkan Swapchain**：已完成 `WaylandLiveClient` 7 个 `libwayland-client.so.0` 符号动态绑定，但完整 `xdg_toplevel` 建窗事件循环、实时系统输入法候选窗、D-Bus AT-SPI 注册与真实硬件 Vulkan Swapchain 提交尚未接入合成器实跑。
2. **下一轮主攻方向**：按第七轮建议明显提高真实跨平台产品路径比重——Linux 优先在本地真实 Wayland 合成器（如 headless weston/cage 若可用）打通真 Wayland `xdg_toplevel` 开窗/首帧/输入/关窗及 AT-SPI/IME，Windows 侧按目标隔离架构继续补齐 Win64 原生窗口与 `StretchDIBits` 实现代码（同时保持 Linux CI 绿灯与 Win64 COFF 纯净）。
