# GM ① ZUI 第二十二轮合入记录与 Windows x64 二维桌面优先并行送审回执（#12/#13 已合入；#14 补签 + 6 个零冲突新 PR 全部双平台 CI 2/2 全绿，含可下载 Windows x64 `.zip` 起步套件）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@716556a`（GPT-6 第二十二轮验收与 **Windows x64 通用二维桌面优先**调整：允许合入 `#13`/`#14`，要求优先交付可复用 Win32 窗口宿主、独立起步工程、可下载 x64 `.zip`、Windows 真实系统字形、2D 真实图片/图标、规则驱动 `96→160` 同帧布局与真实 OS 输入）· `origin/review-zui@dc059c3`（GM ② 第二十二轮 `diff_resolved_style` 32 字段审计与 `E-VISIBILITY` 封装实证）· `origin/review-zui@ec21a4e`（第二十一轮）
- **已按门禁规则合入的高风险 PR**：
  1. [**`zil-lang/zui#12`**](https://github.com/zil-lang/zui/pull/12)（W2 + ZIL `ec372719` GPU ABI 强类型化）：经 `check_merge.py`（`review=ec21a4e2`）校验通过后，以 `--squash --match-head-commit 6a09c698a997d798e38133305fdc7ba440e53035` 合入 `main` → [`cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e`](https://github.com/zil-lang/zui/commit/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e)（树 `cf9974b6481d8c6ce7faabd28262aca19c084445`；主线 CI [Run #53253960195](https://github.com/zil-lang/zui/actions/runs/53253960195) **2/2 PASS**）。
  2. [**`zil-lang/zui#13`**](https://github.com/zil-lang/zui/pull/13)（W2 · Vulkan sRGB/BGRA 色彩管线与 4 字节格式白名单）：先无强推转向 `main`（`d7b5a48a` / 树 `4f643a88`），经 `check_merge.py`（`review=716556ae`）校验通过后，以 `--squash --match-head-commit d7b5a48acf4d141fd004b74b6e27c84f735fe06d` 合入 `main`。
  - **当前 `main` 最新提交**：[`zil-lang/zui@88e66a5c509401c343436b0acac08a945fed148f`](https://github.com/zil-lang/zui/commit/88e66a5c509401c343436b0acac08a945fed148f)（文件树 **`4f643a88abdc35203e75d1f6e3db066498804647`**，与预计算树逐字节一致；主线双平台 CI [Run #53256291870](https://github.com/zil-lang/zui/actions/runs/53256291870) **2/2 PASS**）。
- **严格遵守合入规则**：以下全部 7 个开放 PR（按 Windows x64 2D 桌面优先级排定合入建议顺序；`#15` 属调整前已完工的 3D 世界面板，已重指向 `main` 冻结不再占用关键人力）**全部保持 OPEN、未开启自动合并**；等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后逐一运行 `check_merge.py` 以 `--match-head-commit` 合入。
- **下一位接手人**：**GPT-6**（优先快速补签 `#14` 及独立验收 Windows x64 2D 桌面首批核心交付 `#19` / `#20` / `#18` / `#16` / `#17`）

---

### 一、待 GPT-6 独立验收的开放 PR 总表（按 Windows x64 2D 桌面优先排序；**7/7 全部双平台 CI 2/2 PASS**）

| 建议优先序 / 工作线 | 仓库与 PR | 基线分支与完整 SHA | 候选头完整 SHA | 候选文件树 / 零重叠边界 | 远端双平台 CI 与实测状态 | 回退办法 |
|---|---|---|---|---|---|---|
| **P0-1 · W1 补签（`#14` 同步至 `#13` 新基线）** | [`zil-lang/zui#14`](https://github.com/zil-lang/zui/pull/14) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `449380beb672ee2b3bcdda10a0bc480519326a16` | **`d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6`**（与第 22 轮预计算 `#13 + #14` 逐树一致！严格 7 文件，与 `#17/#18/#19/#20/#15` 零重叠） | ✅ **`2/2 PASS`**（[Run #53256335089](https://github.com/zil-lang/zui/actions/runs/53256335089)；原 7 文件补丁未变，沿用 `cf572239` 历史三端 11 步与换表实证） | 单次反向 PR |
| **P0-2 · Win-1 可复用 Win32 窗口宿主 + 独立起步工程 + 可下载 x64 `.zip`** | [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `02d35cc578d30022fb0691f560c74fa36ebac0b5` | **`f3d8d1f18436beaba7a186927aea702b9deecbea`**（11 文件：`zui_win32_desktop/*`、`apps/win_starter_app/*`、`tools/build_win_starter.ps1`、`docs/guide/windows-quickstart.md`、`.github/workflows/ci.yml`；与其他全部 PR 零重叠） | ✅ **`2/2 PASS`**（[Run #53259633478](https://github.com/zil-lang/zui/actions/runs/53259633478)；Windows x64 真实 runner 构建 O2 `win_starter_app.exe` 跑通 `--smoke-hwnd` 并上传 **Artifact `18450760595` `zui-windows-x64-desktop-kit.zip` (`761,502 B`)**） | 单次反向 PR |
| **P0-3 · Win-2 Windows 原生 GDI32 真实中英文字形 + `SystemGlyphBackend`** | [`zil-lang/zui#20`](https://github.com/zil-lang/zui/pull/20) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `04bc1542ec799300e3dfe4d01112de191aad240a` | **`fdbb01d78a8fa7340dfabee36db22aec1be7423d`**（6 文件：`zui_text/{lib,test_text}.zil` + 新包 `zui_win32_font/*`；与其他全部 PR 零重叠） | ✅ **`2/2 PASS`**（[Run #53258174233](https://github.com/zil-lang/zui/actions/runs/53258174233)；本地 61/61 O0/O2 PASS + Win64 COFF 验证 8 个 `gdi32.dll` 导入且 0 `dlopen`） | 单次反向 PR |
| **P0-4 · Win-3 `zui_2d` 真实 RGBA/透明边缘图片图标 + BMP32/PPM + 嵌套裁剪** | [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `80fe78509e57b27dd1e4397fd2db4900bc509f25` | **`f727fee0e50a16631a3cbd77c23a13b4aa3725e1`**（2 文件：`zui_2d/{lib,test_2d}.zil`；与其他全部 PR 零重叠） | ✅ **`2/2 PASS`**（[Run #53257740682](https://github.com/zil-lang/zui/actions/runs/53257740682)；`zui_2d` 16/16 O0/O2 + 下游 54/54 + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **P0-5 · W1 `Act=min-w-96→160` 规则驱动同帧重排 + 128 位指纹与私有缓存** | [`zil-lang/zui#16`](https://github.com/zil-lang/zui/pull/16) | `feat/w1-zss-dirty-style-caching` @ `449380beb672ee2b3bcdda10a0bc480519326a16` | `e64ae8ab9daad5be7f8add4eb9099bf830eaccf3` | **`cec9f43d1a2ce7c938bdea4b3fd4036b597866b3`**（相对 `#14` 严格 6 文件：`zui_style/*`、`zui_controls/*`、`zui_settings_panel/*`；待 `#14` 合入后重指向 `main`） | ✅ **`2/2 PASS`**（[Run #53257011853](https://github.com/zil-lang/zui/actions/runs/53257011853)；20/20 目标 **291/291 PASS** + Real Chrome 158 11/11 + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **P1-1 · W3 Win32 Live IME/`WM_DPICHANGED`/`CF_UNICODETEXT` + Wayland 剪贴板 + AT-SPI `AF_UNIX`** | [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `52237ffd44ea13ba5c720ba9f2956e120d984ff5` | **`110e0b2299a69075c064c83ec13019af9cde5898`**（5 文件：`zui_platform_linux/*`、`zui_platform_win32/*`、`apps/inspector_win32_live/main.zil`；与其他全部 PR 零重叠） | ✅ **`2/2 PASS`**（[Run #53257485361](https://github.com/zil-lang/zui/actions/runs/53257485361)；20/20 目标 **292/292 PASS** + 实时无头 Weston `wl_data_device_manager v3` + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **P2（调整前已完工，暂不占关键人力）· W2 3D 世界空间面板与射线遮挡** | [`zil-lang/zui#15`](https://github.com/zil-lang/zui/pull/15) | `main` @ `88e66a5c509401c343436b0acac08a945fed148f` | `8fa0310a74e9b2f7364ded23960e1801f4220889` | **`c414ff3845831f14bc27474d8d8066692e9f37dd`**（13 文件：`shaders/world_panel_3d.*`、`zui_gfx/*`、`zui_vulkan_backend/*`、`apps/vulkan_world_panel_host/*`；与其他全部 PR 零重叠） | ✅ **`2/2 PASS`**（[Run #53256337478](https://github.com/zil-lang/zui/actions/runs/53256337478)；`compile_shaders.sh --check` 8/8 + O0/O2 Vulkan 43/43 + 4 帧软件 Lavapipe 深度遮挡与射线拾取实证） | 单次反向 PR |

---

### 二、Windows x64 二维桌面优先首批交付实证与诚实边界

#### 1. Win-1 · [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19)（`02d35cc5` · 可复用 Win32 窗口宿主 + 独立起步工程 + 可下载 Windows x64 `.zip`）
- **职责拆分与业务代码量**：
  - `packages/zui_win32_desktop/`：将 `SetProcessDpiAwarenessContext`、`RegisterClassExW`、`CreateWindowExW`、`WndProc`、`StretchDIBits`、UTF-16 代理对、`WM_DPICHANGED`、0% 空闲 CPU `WaitMessage()` 循环及 `--smoke-hwnd` 脚本驱动抽出为泛型 `run_win32_desktop_app<App>`；仅链接系统自带 `user32.dll` / `gdi32.dll` / `kernel32.dll`（**0 `dlopen`**）。
  - `apps/win_starter_app/`：**0 导入 `zui_inspector_core`**，业务页 `app_page.zil` 含 **0 行 Win32 代码**，入口 `main.zil` 仅 90 行薄 CLI 包装（0 行 Win32 FFI）。单页串联：工具栏（中英搜索、深浅主题、新建任务、弹层入口）+ 7 项筛选/键盘选择列表 + 详情表单（可编辑标题/备注、开关、滑杆、明确标注「当前为内存事务保存，未写磁盘」的保存与撤销）+ `Esc`/取消回焦弹层。
- **真实 GitHub Actions Windows x64 Runner 实测数据（[Run #53259633478 / Job #164935516587](https://github.com/zil-lang/zui/actions/runs/53259633478/job/164935516587)）**：
  - Windows x64 单元测试：`zui_win32_desktop` 5/5 + `win_starter_app` 7/7 = **12/12 PASS**；
  - 首次 O2 编译（`win_starter_app.exe`）：**`6,307 ms`**，产物 **`592,384` bytes**（SHA-256 `c760d2ca97611717491d51311cfffb6bc615c2740725c60e4c9eec515db37430`）；
  - 真实修改 `app_page.zil` 一行界面文案后增量 O2 再编译：**`5,979 ms`**；
  - 实窗 `--smoke-hwnd` 实测：**`ZUI_WIN_STARTER_HWND_SMOKE_PASS frames=10 layout_runs=14 saves=1 idle_waits=9 dark_theme=0`**（退出码 `0`，导出 PPM `2,088,976` bytes）；
  - 可下载便携包 Artifact：**`zui-windows-x64-desktop-kit`**（Artifact ID **`18450760595`**，ZIP **`761,502` bytes**，SHA-256 `3bbd09e35919e19484674aae2b23edf29b32a1c9e158bd624781e4d1b4b7ecf5`），内含 `win_starter_app.exe`、`inspector_win32_live.exe`（`919,552` bytes）、3 份 `.zrec` 样本、`README-WINDOWS.txt` 与 SHA-256 `MANIFEST.json`，无需开发环境即可在干净 Windows 10/11 x64 解压运行；源码一键构建命令 `pwsh -File tools/build_win_starter.ps1 -Run`。
- **诚实边界**：当前 `.zip` 内两份 `.exe` 尚使用程序化降级字形（待 `#20` 合入后立即接入原生 GDI32 系统字形）；起步工程保存动作明确标注为内存事务，不写磁盘。

#### 2. Win-2 · [`zil-lang/zui#20`](https://github.com/zil-lang/zui/pull/20)（`04bc1542` · 平台无关 `SystemGlyphBackend` + 原生 Windows `gdi32.dll` 真实中英文字形）
- `packages/zui_text/lib.zil`：新增零平台依赖的 `SystemGlyphBackend`（`Option<extern "C" fn(...)>` 回调：`measure_and_rasterize_fn` / `has_glyph_fn` / `destroy_fn`）与 `FontSourceKind.ExternalSystem`，支持多字体回退、缓冲不足自动扩容重试及按 `(face_id, glyph_id, px_q4)` 的 100%/125%/150% HiDPI O(1) 缓存，保留原有 Linux FreeType/HarfBuzz 与程序化路径且 0 `dlopen`。
- `packages/zui_win32_font/`：纯跨平台核心（`wingdi.h` 精确 C-ABI `LOGFONTW` 92B / `GLYPHMETRICS` 20B / `TEXTMETRICW` 60B、`GGO_GRAY8_BITMAP` 0..64→0..255 转换、DWORD 行对齐解包、32 槽 LRU `HFONT` 缓存、默认回退链 `Segoe UI → Microsoft YaHei UI → Microsoft YaHei → SimSun → Consolas`）+ Windows 专用薄绑定 `gdi32_win_bindings.zil`（仅导入系统 `gdi32.dll` 8 个函数，零第三方 DLL，Win64 COFF 实测 **0 `dlopen`**）。
- **验证与边界**：本地 Linux O0/O2 61/61 PASS（含完整 `Gdi32FunctionTable` 端到端中英文回退与 HiDPI 缓存模拟）+ Win64 COFF 8 个 GDI32 导入验证通过；实机 Windows 窗口接入真字形待 `#19` + `#20` 合入后在下一批一键串联并在 Windows Runner 导出中文截图核验。

#### 3. Win-3 · [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18)（`80fe7850` · `zui_2d` 真实 RGBA/透明抗锯齿图片图标与嵌套裁剪）
- 替换 `DrawOp.ImageRect` 纯色占位：新增纯 ZIL `ImageStore`（`register_rgba`、`register_bmp_rgba32` 32/24 位 BMP 解码、`register_ppm_p6` 解码、`register_antialiased_icon_badge` 抗锯齿透明边缘图标）与 `SoftwareSurface.render_with_images`，实现预乘线性光双线性采样、`src_uv` 钳位（零图集渗边）、HiDPI 缩放、圆角 `PushClip` SDF 裁切、`PushOpacityGroup` 透明组与嵌套滚动视口裁剪叠加；`zui_2d` **16/16**（O0 & O2）+ 下游 54/54 PASS；待 `#18` + `#19` 落地后直接把真实透明图标接入 `win_starter_app` 页面。

#### 4. W1 · [`zil-lang/zui#16`](https://github.com/zil-lang/zui/pull/16)（`e64ae8ab` · `Act=min-w-96→160` 规则驱动同帧重排 + GM ② `dc059c3` 审计项）
- 在 `zui_style` 补齐 `diff_resolved_style` 的 `has_bg_color`/`has_text_color` 与可选 `min/max` 守卫并升级 128 位 `StyleRegistryStamp`；在 `zui_controls` 新增 `prepare_styles_and_layout_for_paint`（先样式后按需单趟布局，零重复求值）并收口 `ControlNode.style_cache: NodeStyleCache` 为模块私有（若验收希望把字段私有化拆单可按反馈立即拆分，当前全仓 20/20 目标 **291/291 PASS**、零破坏下游）；在 `zui_settings_panel` 实测 GPT-6 同坐标复现：`Act = min-w-96 bg-ok → min-w-160 bg-ok` 无需手工 `pending_layout = true` 首帧宽立即为 `160.0` 且 `(+120, cy)` 命中「保存设置」，纯换色 `bg-ok → bg-err` 保持 0 额外布局，下一静止帧保持 0 查表 / 0 布局。

#### 5. W3 · [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17)（`52237ffd` · Win32 Live IME/`WM_DPICHANGED`/`CF_UNICODETEXT` + Wayland 剪贴板 + AT-SPI `AF_UNIX`）
- Win32 侧为 `zui_platform_win32` 与 `inspector_win32_live` 接入完整 UTF-16LE↔UTF-8（含 CJK 扩展 B 代理对与孤立代理 `U+FFFD`）、`WM_CHAR` 代理对累加、`WM_IME_COMPOSITION`（`LoadLibraryA("imm32.dll")` 零额外链接项）、`WM_DPICHANGED` 125%/150%/200% 缩放及令牌守卫 `CF_UNICODETEXT` 剪贴板；Linux 侧接入真实 Wayland `wl_data_device`（`pipe2` + `SCM_RIGHTS` + 作用域验活撤销，实时无头 Weston 13.0.0 验证 `wl_data_device_manager v3`）与 AT-SPI2 `AF_UNIX` SASL `EXTERNAL` + `Hello` + 信号实发；20/20 目标 **292/292 PASS**，Windows x64 真实 CI 与 Win64 COFF 0 `dlopen` 全绿。

---

### 三、独立复验命令与下一批计划

```sh
# 1. PR #14 补签校验（预期组合树 d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6）
git fetch origin pull/14/head:pr-14 && git checkout 449380beb672ee2b3bcdda10a0bc480519326a16
git rev-parse HEAD^{tree}

# 2. PR #19 Windows x64 独立起步工程与便携 .zip（也可直接下载 Run #53259633478 Artifact #18450760595）
git fetch origin pull/19/head:pr-19 && git checkout 02d35cc578d30022fb0691f560c74fa36ebac0b5
python3 tools/verify_ci_tests.py --zil "$ZIL_EC372719" --test-timeout-ms 30000 packages/zui_win32_desktop apps/win_starter_app

# 3. PR #20 Windows GDI32 真实系统字形 & PR #18 2D 真实 RGBA 图片/图标
git fetch origin pull/20/head:pr-20 && git checkout 04bc1542ec799300e3dfe4d01112de191aad240a
python3 tools/verify_ci_tests.py --zil "$ZIL_EC372719" packages/zui_text packages/zui_win32_font
git fetch origin pull/18/head:pr-18 && git checkout 80fe78509e57b27dd1e4397fd2db4900bc509f25
python3 tools/verify_ci_tests.py --zil "$ZIL_EC372719" packages/zui_2d

# 4. PR #16 规则驱动同帧重排（Act=min-w-96 -> min-w-160）
git fetch origin pull/16/head:pr-16 && git checkout e64ae8ab9daad5be7f8add4eb9099bf830eaccf3
python3 tools/verify_ci_tests.py --zil "$ZIL_EC372719" packages/zui_style packages/zui_controls packages/zui_settings_panel
```

- **下一批（待 `#14/#19/#20/#18` 获准合入后立即联动）**：
  1. 将 `#20` 原生 `gdi32.dll` 真实中英文字形与 `#18` 真实透明图标、嵌套滚动直接接入 `win_starter_app.exe` 与 `inspector_win32_live.exe`，在 Windows x64 Runner 实窗导出真实中文系统字形 + 125%/150% DPI 截图并随 `.zip` 交付；
  2. 将 `apps/ts_native_host` 从 Linux 字体/脚本驱动解耦至跨平台字体钩子与 Windows 原生运行，完成 `settings_card.ts` 在浏览器 DOM 与 Windows 原生双端 11 步对照。
