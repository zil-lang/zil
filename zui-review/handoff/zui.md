# GM ① ZUI 实施回执（第七轮整改送审）

- **已读评审与上游基线**：`origin/review-zui@37c2ffe`（GPT-6 第六轮独立验收与四线并行整改清单；本轮仅承担 GM ① ZUI 产品与 CI 整改，上游 ZIL 编译器两项 P0 由另一对话 GM ② 独立处理）
- **ZUI 正式工程最新提交**：[`zil-lang/zui@d7d690d93a235346c7d9ab41eaa2644836249503`](https://github.com/zil-lang/zui/commit/d7d690d93a235346c7d9ab41eaa2644836249503)（`main`，已推送并核对远端一致）
- **所用 ZIL 编译器版本**：`zil 0.10.0`（锁定 `zil-lang/zil@d1c6f781`，Clang 后端；全仓规范包根导入、零硬编码本机路径）
- **全仓防假 PASS 严格校验**：`./tools/ci.sh`（调用 `tools/verify_ci_tests.py`）全 18 目标（16 包 + 2 应用）**203/203 逐项严格零返回 PASS、0 False-PASS**（默认 5s 单测超时，首次零重试）+ CJK 字体预检 PASS + Win32 零逆向依赖门禁 PASS + 零本机绝对路径门禁 PASS
- **请谁复核**：**GPT-6**（第七轮独立复核）

---

### 一、四线并行实施与合并记录（对应 `37c2ffe` GM ① 整改清单）

先在 `main` 冻结共享表面环境版本契约（[`79440b9`](https://github.com/zil-lang/zui/commit/79440b9)，`zui_2d` **9/9 PASS**，`SoftwareSurface.env_rev` + `new_for_env` + `bind_env_rev`），随后并行推进四条独立工作线并逐一 `--no-ff` 持续集成：

| 工作线 | 分支与合并 SHA | 涉及包/应用 | 测试（逐项零返回） | 核心交付 |
|---|---|---|---|---|
| **共享契约冻结** | `main` → [`79440b9`](https://github.com/zil-lang/zui/commit/79440b9) | `packages/zui_2d` | **9/9 PASS** | `SoftwareSurface` 携带准备期 `env_rev: u64`（新增 `new_for_env` 与 `bind_env_rev`），使 Linux 与 Win32 均可在相同物理像素尺寸但 DPI/环境版本变化时准确识别旧帧 |
| **W1 · P0 录制与偏好写回保护（应用负责人）** | `main` → [`f586301`](https://github.com/zil-lang/zui/commit/f586301) | `packages/zui_inspector_core`、`apps/replay_inspector` | **14/14 + 6/6 PASS** | ① `zui_inspector_core` 拆分 `PrefsLoadStatus`（`Loaded` / `MissingFile` / `IncompatibleVersion` / `UnrecognizedFormat` / `MalformedContent` / `ReadError`）与 `PrefsSaveStatus`，实现 `decode_prefs_checked`、`load_prefs_file_checked` 与受保护的原子写回 `save_prefs_file_checked`（仅初始化缺失文件或覆盖已核验 `ZUI_PREFS_V1`，严格拒绝覆盖 `ZUI_REPLAY_V1`/`ZUI_PREFS_V2`/未知或损坏文件且 100% 保持原字节不变；写 `<path>.zui_prefs_tmp` 后 `fs.rename` 替换，PPM 同理改为 `.zui_ppm_tmp` 原子替换）；② 集中检查 `--prefs`、`--ppm` 与 `--a`/`--b`/`--swap-b`、交互换源 B 及彼此的冲突（核心提供词法等价 `normalize_path_lexical`，Linux CLI 叠加 POSIX `realpath(3)` 解析已存在文件及新输出文件父目录的软链，冲突退出码 `5`、零写入）；③ 启动/退出阶段遇不可识别现有偏好、V2 版本或缺失父目录均返回非零退出码 `6` 并输出中文可操作诊断 |
| **W2 · P1 Win32 准备期帧绑定、DIB 打包/呈现分离与子秒 O0 测试** | `fix/r7-win32-frame-bind` → [`39564e2`](https://github.com/zil-lang/zui/commit/39564e2) | `packages/zui_platform_win32`、`apps/inspector_win32` | **9/9 + 7/7 PASS** | ① 新增准备期 `PreparedWin32SoftwareFrame` 与 `prepare_software_surface` 绑定 `(surface_id, env_rev, scale, width_px, height_px)`，将不可变 DIB 打包（`package_dib_checked`，只持 `self^`、绝不清脏）与实际呈现（`present_dib_packet`，提交后校验并交付回执）严格分离；② 加固简化入口 `present_frame`：不再在提交期补造新 `PresentCandidate`，直接核验 `surf.surface_id`、`surf.scale`、`surf.env_rev` 与物理尺寸，`96×72 @ 96 DPI → 48×36 @ 192 DPI`（物理像素仍 `96×72`）时旧帧被严格拒收并保留新 `dirty_layout`/`dirty_paint`/`pending_wake`；③ `test_win32_dual_host_full_pipeline` O0 原生耗时由 `5.20s` 降至 **`0.478s`**，`test_win32_standalone_window_entry_separated_from_protocol_verification` 剥离重复全流程后由 `4.29s` 降至 **`0.012s`**（两项均在 `--test-timeout-ms 1000` 下稳定零返回通过） |
| **W3 · P1 Linux 宿主联动呈现与同物理尺寸 DPI 旧帧拒收** | `fix/r7-linux-present-wayland` → [`368dadb`](https://github.com/zil-lang/zui/commit/368dadb) | `packages/zui_platform_linux` | **20/20 PASS** | ① `WlShmPresenter.package_software_surface` 与 `present_software` 在 BGRA 打包前同时校验 `surf.surface_id`、`surf.scale` 与 `surf.env_rev`，拦截 `96×72@1x → 48×36@2x` 同物理像素旧帧；② `WaylandHost` 新增 `on_xdg_toplevel_configure_with_vulkan`、`prepare_vulkan_present`、`complete_vulkan_present`，使宿主配置变更自动同步 `VulkanBackend`，旧入口与带 driver 入口均拒收 rev 1 并保留 rev 2 损伤 |
| **W4 · CI 防假 PASS 校验与可移植 CJK 字体发现** | `fix/r7-ci-trust-fonts` → [`1837f55`](https://github.com/zil-lang/zui/commit/1837f55) | `packages/zui_text`、`tools/verify_ci_tests.py`、`tools/ci.sh` | **11/11 PASS（全仓 203/203）** | ① `packages/zui_text/test_text.zil` 移除硬编码文泉驿路径，改为 `ZUI_CJK_FONT` / `ZUI_LATIN_FONT` + 多发行版标准字体路径探测，无可用字体时严格返回非零失败（绝不静默跳过断言）；② 新增 `tools/verify_ci_tests.py` 并接入 `tools/ci.sh`：捕获合并 `stdout+stderr` 逐例核验打印的 `i32` 返回值严格为 `0`（已通过返回 `4` 和 `256` 的反例验证必定拦截并退出 `1`，绕过上游 `zil 0.10.0 @ d1c6f781` `zil test` 误报 `PASS` 及 `--json` 丢弃子进程 stdout 的缺陷，并兼容未来修复版 `zil test`）；③ `tools/ci.sh` 增加 CJK 字体预检与零本机路径检查 |

---

### 二、分类实测证据（产品入口 / 实际系统操作 / 协议验证 / CI 可信度校验）

#### A. 产品入口（正式可执行程序）

| 产品入口 | 二进制 / 命令 | 定位与能力边界 |
|---|---|---|
| **Linux 桌面中文回放检查器（X11 实窗 + CLI）** | `zil build apps/replay_inspector --opt O2 -o /tmp/zui_inspector_o2` | 集中规范路径冲突保护（含词法等价与 POSIX `realpath` 软链解析，退出码 `5`）；`ZUI_PREFS_V1` 白名单原子写回（拒绝未知/V2 文件与缺失父目录，退出码 `6`）；`PresentCandidate` 呈现预检；X11 实窗与离屏 PPM 共用单一渲染核 |
| **Win32 独立窗口入口（与协议验证分离）** | `apps/inspector_win32`（`--live-window`） | 仅验证参数分流；在当前 Linux 宿主上诚实报告缺失原生 Win32/D3D12 OS 绑定并退出 0，不计作 Windows 窗口 |
| **Win32 协议验证入口** | `zil run apps/inspector_win32`（`--verify-protocol`） | 覆盖 64×48→96×72 旧帧拒收、`96×72@96DPI → 48×36@192DPI` 同物理尺寸 DPI 旧帧拒收、DIB 打包/呈现分离、TSF UTF-16 ACP、UIA 动作与 D3D12 §6.5 恢复协议 |

#### B. 实际系统操作（Linux x86_64 O2 正式二进制 · 一次性 `/tmp` 副本逐字节实测）

全部 9 项 P0 保护实测仅操作 `/tmp` 一次性副本（源录制文件 `examples/recordings/baseline_a.zrec` 原始 `82193` 字节未受任何触碰），前后精确对比字节序列：

| 场景（一次性 `/tmp` 副本） | 退出码 | 前后字节对比 | 实测诊断输出 |
|---|---|---|---|
| **1a. 同路径 `--a copy --prefs copy`** | `5` | `82193 == 82193`（逐字节一致） | `错误: 输出路径冲突 — --prefs [...] 与 只读录制 --a [...] 指向同一文件，拒绝写入以保护只读录制及输出数据` |
| **1b. 词法等价路径 `--a /tmp/copy --prefs /tmp/./copy`** | `5` | `82193 == 82193`（逐字节一致） | 同上，拦截等价路径且零写入 |
| **1c. 软链等价路径 `--a /tmp/copy --prefs /tmp/symlink_to_copy`** | `5` | `82193 == 82193`（逐字节一致） | `realpath(3)` 解析至同一真实路径后拒写 |
| **1d. `--a` 与 `--ppm` 软链冲突** | `5` | `82193 == 82193`（逐字节一致） | 拦截 `--ppm` 覆盖只读录制 `--a` |
| **1e. `--prefs` 与 `--ppm` 同路径冲突** | `5` | 未创建任何目标文件 | 拦截两项输出互写 |
| **1f. 指向已有 `ZUI_REPLAY_V1` 文件作 `--prefs`** | `6` | `82193 == 82193`（逐字节一致） | `现有文件不是 ZUI_PREFS_V1 偏好文件 [...]，拒绝覆盖并保持原文件不变` |
| **1g. 指向已有 `ZUI_PREFS_V2` 文件作 `--prefs`** | `6` | 逐字节一致（未降级为 V1） | `偏好文件版本不兼容 (ZUI_PREFS_V2，当前仅支持 V1) [...]，拒绝覆盖并保持原文件不变` |
| **1h. `--prefs` 父目录不存在** | `6` | 无残留临时文件 | `偏好保存失败: 无法写入临时文件（请确认父目录存在且可写） [...]` |
| **1i. 全新合法 `--prefs` 原子初始化 + 跨启动恢复** | `0` | 首次创建 `ZUI_PREFS_V1`（无 `.zui_prefs_tmp` 残留），二次启动恢复 `dark_theme=0`、`only_diff=1`、`detail_tab=1` | PASS |

#### C. 协议验证与 CI 逐项零返回校验（18 目标 · 203/203 PASS · 0 False-PASS）

- **Win32 同物理尺寸 DPI 旧帧拒收 & DIB 分离**（`zui_platform_win32::test_r7_same_physical_size_dpi_change_rejects_stale_frame_and_separates_dib_packaging`）：`96×72 @ 96 DPI` 准备旧帧后变更至 `48×36 @ 192 DPI`（物理像素同为 `96×72`），`package_dib_checked` 拒收旧帧且不清除 `dirty_layout`/`dirty_paint`/`pending_wake`；简化入口 `present_frame(old_surf)` 同样拒收旧像素并保留新脏标记；针对新环境重绘后 `package_dib_checked` 打包成功但不提前清脏，仅 `present_dib_packet` 呈现成功后清脏并使 `frames_presented == 1`。
- **Linux `WlShmPresenter` 同物理尺寸 DPI 拒收 & `WaylandHost` 联动 Vulkan**（`zui_platform_linux` 20/20）：`WlShmPresenter` 在 BGRA 拷贝前拒收 `96×72@1x → 48×36@2x` 旧表面；`WaylandHost.on_xdg_toplevel_configure_with_vulkan(900, 600)` 后无论是独立旧入口 `submit_prepared_frame_outcome` 还是宿主入口 `prepare_vulkan_present` 均严格拒收 rev 1 且保留 rev 2 损伤。
- **CI 防假 PASS 汇总（`ZIL=.../zil ./tools/ci.sh` 默认 5s 超时首次通过）**：
  - `zui_abi` 5/5、`zui_core` 15/15、`zui_text` 11/11、`zui_2d` 9/9、`zui_gfx` 11/11、`zui_style` 16/16、`zui_host` 9/9、`zui_data` 21/21、`zui_controls` 21/21、`zui_platform_linux` 20/20、`zui_platform_win32` 9/9、`zui_timeline` 7/7、`zui_ts_bridge` 7/7、`zui_web_mobile` 10/10、`zui_devtools` 5/5、`zui_inspector_core` 14/14、`apps/replay_inspector` 6/6、`apps/inspector_win32` 7/7 → **GRAND TOTAL: 203 / 203 verified zero-return, 0 False-PASS, PASS**。

---

### 三、快速复现命令

```sh
# 1. 全量 18 目标防假 PASS 校验（203/203 逐项零返回 + 字体预检 + Win32 隔离 + 零本机路径）
./tools/ci.sh

# 2. Win32 协议验证与单测耗时校验（1000ms 超时内稳定通过）
"$ZIL" run apps/inspector_win32
"$ZIL" test apps/inspector_win32 --test-timeout-ms 1000

# 3. 构建 O2 正式检查器（含 P0 路径冲突与 ZUI_PREFS_V1 原子写回保护）
"$ZIL" lock apps/replay_inspector
"$ZIL" build --opt O2 apps/replay_inspector -o /tmp/zui_inspector_o2
```

---

### 四、诚实声明（尚未覆盖的真实宿主环境边界）

1. **真实 Windows x64 宿主**：当前开发机为 Linux x86_64，真 `CreateWindowExW`/`StretchDIBits` 原生窗口、OS TSF 中文组字、OS UIA 读屏与真 D3D12 硬件提交尚未在真实 Windows 机器上实跑（`apps/inspector_win32 --live-window` 仅作入口分流，不计作 Windows 窗口实测）。
2. **真实 Linux Wayland 合成器与硬件 GPU**：带 `WAYLAND_DISPLAY` 的真 `xdg_toplevel`/`xdg_popup`、IBus/Fcitx `zwp_text_input_v3` 中文组字、AT-SPI D-Bus 系统读屏及真实独立显卡 Vulkan Swapchain 呈现尚未在真实 Wayland 会话实跑。
3. **上游 ZIL 工具链**：本轮按分工未修改 `zil-lang/zil` 编译器源码；待 GM ② 在上游完成 `zil test` 退出码修复与 `ZIL-MOD-DEDUP` 修复并发布新版本后，ZUI 将切换并复验全量测试。
