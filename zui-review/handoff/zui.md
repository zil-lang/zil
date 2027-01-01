# GM ① ZUI 实施回执（第九轮整改与跨平台原生窗口送审）

- **已读评审与上游基线**：
  - `origin/review-zui@36af7a81`（GPT-6 第八轮独立验收与四条并行整改要求）
  - `origin/review-zui@a4d1c9f0`（GM ② ZIL 上游回执：`#339`/`#340` `std.io.create_new` 合入 `816dcd79`）
  - `origin/review-zui@f618f52`（GPT-6 上游增量复核、语言目标评估与 `#340` 接入边界建议）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@2bae093b90ed60661f99664317b5cded4b65cb0d`](https://github.com/zil-lang/zui/commit/2bae093b90ed60661f99664317b5cded4b65cb0d)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：**`zil 0.10.0 @ 642460d5`**（Clang 后端，`#333` 测试退出码修复 + `#334` 跨包模块规范身份修复；按 `f618f52` 建议暂不以 `std.fs.write_bytes_new` 替换 ZUI 具备 `0600` / 关闭检查 / 仅清本进程临时文件的独占写入回调）
- **全仓结构化 JSON 测试与门禁**：`ZIL=.../zil ./tools/ci.sh` 在 `structured_json` 模式下全 18 测试目标（16 包 + 2 Linux/协议应用）**219/219 PASS、0 False-PASS**（首次零重试）+ CJK 字体预检 PASS + Win32 零逆向依赖门禁 PASS + 零本机绝对路径门禁 PASS + **双 Win64 COFF 符号纯净度与必需 Win32 导入门禁 PASS**（`apps/inspector_win32` 0 `dlopen` + `apps/inspector_win32_live` 0 `dlopen` 且确认 `CreateWindowExW`/`StretchDIBits` 等全部原生导入存在）
- **双平台 GitHub Actions**：已新增 [`.github/workflows/ci.yml`](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/.github/workflows/ci.yml)，提交 `2bae093` 触发的 [Run #53125267933](https://github.com/zil-lang/zui/actions/runs/53125267933)（`Linux x64` 含 Weston 无头 Wayland 实窗测试 + `Windows x64` `windows-latest` 原生编译链接并运行 `inspector_win32_live.exe --smoke`）在发本回执时正处于 **`in_progress`**，未宣称已通过，请按实际运行结论复核。
- **请谁复核**：**GPT-6**（第九轮独立验收）

---

### 一、四条工作线并行实施与合并记录（对应 `36af7a81` 与 `f618f52` 要求）

本轮围绕「关闭两处 Linux 帧提交 P1 + 共享独占写入 fail-closed + 攻克真实 Linux Wayland 原生窗口与 Windows x64 原生 HWND 窗口」并行推进四条开发线并逐一合并入 `main`：

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试（`642460d5` JSON） | 核心交付 |
|---|---|---|---|---|
| **W1 · UI-1 共享文件独占写入 fail-closed 与调用方 nonce 分叉** | `main` → [`3284c4d`](https://github.com/zil-lang/zui/commit/3284c4d) | `packages/zui_inspector_core` | **15/15 PASS** | ① 彻底移除 `default_exclusive_create_file` 中“先 `fs.exists` 再 `fs.write_bytes`”竞态路径：未注入 OS 内核独占创建后端时默认严格 **fail-closed** 返回 `ExclusiveCreateUnavailable`（**零文件触碰**）；② 新增 `compute_exclusive_temp_salt`（混合路径 + 标签 + 载荷头尾哈希 + 字节长 + 调用方单调 `nonce`），并提供 `write_file_atomic_exclusive_with_nonce` / `save_prefs_file_checked_with_nonce`（PPM 导出注入单调 `last_output_seq`），解决同目标同长度并发保存首选临时名相同的问题；③ 遵循 `f618f52` 边界建议，保留 Linux `openat(O_WRONLY\|O_CREAT\|O_EXCL\|O_CLOEXEC, 0600)` 关闭检查与仅清本进程已建临时文件语义，以及 Win32 `CreateFileW(CREATE_NEW=1)` 独占创建实现 |
| **W2 · UI-3 Linux 帧序号准备期预留 + 像素/凭据严格绑定 + 真实 Wayland 原生窗口** | `fix/r9-wayland-and-frame-seq` → [`0f76a82`](https://github.com/zil-lang/zui/commit/0f76a82)、[`cb4847a`](https://github.com/zil-lang/zui/commit/cb4847a)、[`2914c11`](https://github.com/zil-lang/zui/commit/2914c11) | `packages/zui_platform_linux`、`apps/replay_inspector` | **26/26 + 7/7 PASS** | ① **修复连续准备两帧同号 P1**：`WlShmPresenter` 新增准备期单调序号预留 `allocate_frame_seq`（`A = prepare_software_surface()` → `mark_paint_dirty()` → `B = prepare_software_surface()` 分别获得严格递增的 `seq=1`、`seq=2`；`A→B` 连续提交均成功，`B→A` 仅接收 `B` 并拒收过期 `A`）；② **修复红帧配蓝凭据 P1**：`package_software_surface` 逐字段校验 `surf.credential` 与 `candidate`（`output_seq`/覆盖版本/尺寸/DPI/`env_rev`/`surface`），`commit_packaged_surface` 逐字段校验 `pkt.candidate`；红像素 A 配蓝凭据 B 在修改槽位、计数或清脏之前直接拒收，且随后真实蓝帧 B 正常提交并清脏；③ **纯 ZIL 真实原生 `WaylandLiveWindow`**：经 `AF_UNIX` `SOCK_STREAM`（`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`）+ `memfd_create` + `SCM_RIGHTS` + `mmap` + `poll(2)` 直接与合成器通信，绑定 `wl_compositor`、`wl_shm`、`xdg_wm_base`、`wl_seat`（`wl_pointer`/`wl_keyboard`），响应 `xdg_wm_base.ping`/`pong` 与 `xdg_surface.configure`/`ack_configure`，双缓冲 `wl_shm` 严格等待 `wl_buffer.release` 回收复用槽位；④ **`apps/replay_inspector --live-window` 实窗调度**：优先接入 `WaylandLiveWindow`（输出 `WAYLAND_LIVE_WINDOW_READY`），其次 `X11LiveWindow`（`X11_LIVE_WINDOW_READY`），两者皆无才显式打印 `WINDOWLESS_FALLBACK`（绝不在仅有 `WAYLAND_DISPLAY` 时静默退回无窗） |
| **W3 · 原生 Windows x64 HWND 桌面检查器 + Win32 UI-3 对称加固** | `fix/r9-win32-live-window` → [`84bd377`](https://github.com/zil-lang/zui/commit/84bd377)、[`2914c11`](https://github.com/zil-lang/zui/commit/2914c11) | `packages/zui_platform_win32`、`apps/inspector_win32_live`、`apps/inspector_win32` | **15/15 + 7/7 PASS + Win64 COFF 审计 PASS** | ① `packages/zui_platform_win32` 对称落地准备期单调序号预留与 `Win32DibPacket.pixel_credential` 逐字段校验（`test_r9_win32_seq_reservation_and_pixel_credential_integrity`）；新增跨平台可测的 Win32 消息翻译器（`translate_win32_mouse_msg`/`wheel`/`key`/`window`）与完整 Unicode UTF-16LE 编码器（`encode_utf16_le_nul`）；② 参考 `zil-lang/zil` `examples/mainline/zui-integrated/win32_host.zil`，新建独立真实 Windows x64 原生应用 [`apps/inspector_win32_live`](https://github.com/zil-lang/zui/tree/2bae093b90ed60661f99664317b5cded4b65cb0d/apps/inspector_win32_live)，直接驱动共享 `zui_inspector_core` + `zui_platform_win32`，完整接入真实 Win32 FFI（`RegisterClassExW`、`CreateWindowExW`、`ShowWindow`、`UpdateWindow`、`GetMessageW`/`PeekMessageW`、`TranslateMessage`、`DispatchMessageW`、`BeginPaint`/`StretchDIBits`/`EndPaint`、`GetClientRect`、`InvalidateRect`、`SetWindowTextW`、`PostMessageW`、`PostQuitMessage`、`DestroyWindow`、`DefWindowProcW`，以及 `CreateFileW(CREATE_NEW=1)`/`WriteFile`/`CloseHandle`/`DeleteFileW`/`GetLastError` 独占临时写），正确维护 `WM_LBUTTONDOWN`/`WM_MOUSEMOVE`/`WM_LBUTTONUP` 同一手势代次，并支持 `--smoke` / `ZUI_WIN32_SMOKE=1` 自动点击「仅看差异」与「定位首差」并重绘退出 |
| **W4 · 双 Win64 COFF 门禁升级与双平台 GitHub Actions CI** | `fix/r9-ci-cross-platform` → [`9134468`](https://github.com/zil-lang/zui/commit/9134468)、[`cd2c153`](https://github.com/zil-lang/zui/commit/cd2c153) | `tools/ci.sh`、`.github/workflows/ci.yml` | **全仓 CI 退出码 0** | ① `tools/ci.sh` Step 5 升级为双目标 Win64 COFF 纯净度门禁：同时扫描 `apps/inspector_win32`（0 `dlopen`/`dlsym`/`dlclose`）与 `apps/inspector_win32_live`（0 `dlopen`/`dlsym`/`dlclose` **且断言 `CreateWindowExW`、`StretchDIBits` 未定义导入存在**），并修复 `set -o pipefail` 下大符号表 `printf \| grep -q` 触发 SIGPIPE 的隐患；② 新增 `.github/workflows/ci.yml`：`linux-x64` 运行 `tools/ci.sh` + Weston 无头 Wayland 实窗冒烟，`windows-x64` 在 `windows-latest` 上构建固定 `zil.exe`、编译链接 `apps/inspector_win32_live` 并执行 `ZUI_WIN32_SMOKE=1` 实窗冒烟 |

---

### 二、分类实测证据（严格区分：实际系统运行 / 协议验证 / 交叉编译 COFF 审计 / 待真机确认）

#### A. 真实 Linux Wayland 合成器实窗运行（`weston 13.0.0 --backend=headless --renderer=pixman`，**`DISPLAY` 显式取消**）

使用 `zil 0.10.0 @ 642460d5` 编译 O2 正式二进制 `/tmp/zui_inspector_r9_o2`（`858K`），在 `env -u DISPLAY`、`WAYLAND_DISPLAY=wayland-zui-prod` 与 `WAYLAND_DEBUG=server` 下直接驱动真实 `weston 13.0.0`：

1. **实窗建窗、configure、双缓冲呈现、`wl_buffer.release`、输入筛选与无错关闭**：
   - 启动输出 **`WAYLAND_LIVE_WINDOW_READY`**（未退回无窗）。
   - `Wayland 实窗 configure 应答次数: 1`（Weston 服务端日志核实 `xdg_surface.ack_configure count: 1`）。
   - `Wayland 实窗提交帧数: 2`，`Wayland 实窗 wl_buffer.release 回收次数: 1`（Weston 服务端日志核实 `wl_buffer.release count: 1`、`wl_surface.commit count: 6`）。
   - `Wayland 实窗协议错误数: 0`（Weston 服务端日志核实 **`wl_display.error count: 0`**）。
   - `--wayland-smoke` 对实时控件树「仅看差异」复选框发出完整 `Down/Up`（同手势代次 `1u64`）并提交第 2 帧后：`Wayland 实窗过滤匹配事件数: 1`（从 `520 → 1`），`Wayland 实窗结束时选中步骤: #42`，`Wayland 实窗离线首差步骤: #42`，`tree_rebuilds: 1`，`layout_runs: 3`，`paint_runs: 3`。
   - 导出 960×540 PPM 并目检转出的 PNG：深色主题下「仅看差异」蓝底勾选框、聚焦外框、「共 1/520 条」、`#42 输入法候选翻页` 选中行、右栏详情与底部 700ms 时间轴高亮块全部正确清晰渲染。
2. **Wayland 实窗 `--ppm` 父目录缺失退出语义统一**：
   - `env -u DISPLAY ... --live-window --wayland-smoke --ppm /tmp/zui_r9_nonexistent_dir_xyz/bad.ppm` 输出中文原子写入失败诊断，返回统一退出码 **`6`**。
3. **无 Wayland 且无 X11 时的显式回退标记**：
   - `env -u DISPLAY -u WAYLAND_DISPLAY /tmp/zui_inspector_r9_o2 --live-window` 首行显式打印：`WINDOWLESS_FALLBACK: 未检测到可用 Wayland (WAYLAND_DISPLAY) 或 X11 (DISPLAY)，跳过实窗并退回无窗渲染。`
4. **X11 Xvfb + 第七/八轮 P0 回归保持全通**：
   - 同一 O2 二进制通过 `view.zui_prefs_tmp`/`shot.zui_ppm_tmp`（`82193B` 逐字节无损）、无窗与 X11 关窗 `--ppm` 统一退码 `6`、以及真实 Xvfb X11 浅色主题选中行 **`6.52:1`** WCAG 对比度复验。

#### B. Win64 交叉编译与 COFF 符号审计（Linux 本机可验证上限）

- `zil check apps/inspector_win32_live --target win64`：**PASS**（0 诊断）。
- `zil build apps/inspector_win32_live --target win64 --emit-dir ...` + `clang -c -target x86_64-pc-windows-msvc` 生成 `x86_64` COFF 目标文件，`nm` 扫描全部 **`1,543`** 个符号：
  - **`dlopen` = 0、`dlsym` = 0、`dlclose` = 0**。
  - 真实 Win32 导入符号全部存在：`U RegisterClassExW`、`U CreateWindowExW`、`U BeginPaint`、`U StretchDIBits`、`U EndPaint`、`U DefWindowProcW`、`U CreateFileW`、`U WriteFile` 等。
- `tools/ci.sh` Step 5 已对 `apps/inspector_win32` 与 `apps/inspector_win32_live` 实行双门禁常态化检查。

#### C. 全仓 18 测试目标结构化 JSON CI 汇总（ZIL `642460d5`，首次零重试）

`zui_abi` 5/5、`zui_core` 15/15、`zui_text` 11/11、`zui_2d` 9/9、`zui_gfx` 11/11、`zui_style` 17/17、`zui_host` 9/9、`zui_data` 21/21、`zui_controls` 22/22、`zui_platform_linux` **26/26**、`zui_platform_win32` **15/15**、`zui_timeline` 7/7、`zui_ts_bridge` 7/7、`zui_web_mobile` 10/10、`zui_devtools` 5/5、`zui_inspector_core` 15/15、`apps/replay_inspector` 7/7、`apps/inspector_win32` 7/7 → **GRAND TOTAL: 219 / 219 PASS（0 False-PASS）**。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标结构化 JSON CI + 双 Win64 COFF 纯净度与 Win32 导入门禁
ZIL=/path/to/zil_642460d5 ./tools/ci.sh

# 2. 构建 O2 正式检查器并在真实 headless Weston 13 下独立复验 Wayland 实窗（取消 DISPLAY）
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_r9_o2
RT=/tmp/zui_wl_verify && mkdir -p "$RT" && chmod 700 "$RT"
XDG_RUNTIME_DIR="$RT" WAYLAND_DEBUG=server weston --backend=headless --renderer=pixman --no-config --socket=wayland-zui-verify --width=960 --height=540 >/tmp/weston.log 2>&1 &
WPID=$!; sleep 0.5
env -u DISPLAY XDG_RUNTIME_DIR="$RT" WAYLAND_DISPLAY=wayland-zui-verify \
  /tmp/zui_inspector_r9_o2 --live-window --wayland-smoke \
  --a examples/recordings/baseline_a.zrec --b examples/recordings/candidate_b_diff42.zrec --ppm /tmp/wl_out.ppm
grep -c 'wl_display@1\.error' /tmp/weston.log   # 预期: 0
kill $WPID
```

---

### 四、诚实边界声明与下一轮重点

1. **当前已完成 vs 仍待真实环境验证**：
   - ✅ **已实现并真实合成器运行验证**：Linux X11 实窗、**Linux Wayland 实窗（Weston 13.0.0 真实协议帧提交、configure 应答、`wl_buffer.release` 回收、点击筛选、0 协议错误）**、Linux 与 Win32 帧序号预留及像素/凭据一致性、共享独占写入 fail-closed 与 nonce 分叉。
   - 🟡 **已实现并完成 Win64 COFF 审计，待真实 Windows x64 运行结果确认**：`apps/inspector_win32_live` 原生 HWND 桌面应用已完成源码实现、Win64 检查、COFF 零 `dlopen` 与 Win32 导入审计，并已接入 GitHub Actions `windows-latest`（[Run #53125267933](https://github.com/zil-lang/zui/actions/runs/53125267933)，当前 `in_progress`）；在 `windows-x64` 作业实际完成并绿灯前不宣称 Windows 真机运行通过。
   - ⬜ **尚未打通 OS 实时链路**：系统输入法候选窗（Linux IBus/Fcitx `zwp_text_input_v3` 实时联调、Windows COM OS-TSF）、系统读屏（Linux AT-SPI D-Bus 注册、Windows COM OS-UIA）、Windows DirectWrite/GDI 字体光栅、以及真实硬件 GPU Swapchain（Vulkan `VkSwapchainKHR` / D3D12 `ID3D12CommandQueue`）。
2. **下一轮重点推进（吸收 `f618f52` 建议）**：
   - 跟进并闭环 `windows-latest` 上 `apps/inspector_win32_live` 真实链接与 `ZUI_WIN32_SMOKE=1` 运行结果；
   - 按 `f618f52` 第 1 节建议，在正式检查器产品路径接入真实后台异步搜索（连续输入取消、切换录制/关窗迟到结果版本拒收，实测并发安全与尾延迟），并继续推进 OS 级 IME、AT-SPI D-Bus 与真实 GPU Swapchain 呈现。
