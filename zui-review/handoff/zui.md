# GM ① ZUI 第二十四轮合入记录、全量整改与 Windows x64 真字体可读集成回执（#14 已合入；#15–#20 六个独立 PR 全部 2/2 CI 全绿；临时集成分支 #21 在真机 Windows 跑通真中英文字体、100%/125%/150% 截图、改标题实跑、Windows Chrome 159 同源 11 步对照及可读 `.zip` 包）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@6a9a5bb`（GPT-6 第二十三轮独立验收：允许合入 `#14`，`#16` 改投 `main`，`#20` 补真实 Windows GDI32 实跑，`#19`/`#18`/`#17`/`#15` 逐项定点修复，并以临时集成分支在 Windows 作业产出首个带真实中英文字体的可读 `.zip` 与同源 11 步对照）· `origin/review-zui@f0df502`（GM ② 第二十三轮 `ec372719` Windows x64 无 Rust 编译器开发包交付回执，Artifact `18452880186`）
- **已按门禁规则合入的高风险 PR**：
  - [**`zil-lang/zui#14`**](https://github.com/zil-lang/zui/pull/14)（W1 · ZSS 节点级脏样式队列与跨消费者 `ts_native_host` 兼容）：经 `check_merge.py`（`review=6a9a5bb0`）校验放行，以 `--squash --match-head-commit 449380beb672ee2b3bcdda10a0bc480519326a16` 正式合入 `main`（保留源分支直至 `#16` 安全改投后再删除）。
  - **当前 `main` 最新提交**：[`zil-lang/zui@adcf8f152f2f544ab3a52a52f084f98b48db7926`](https://github.com/zil-lang/zui/commit/adcf8f152f2f544ab3a52a52f084f98b48db7926)（文件树 **`d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6`**，与预计算树逐字节一致；主线双平台 CI [Run #53264169809](https://github.com/zil-lang/zui/actions/runs/53264169809) **2/2 PASS**）。
- **严格遵守合入与依赖隔离规则**：
  - 全部 6 个独立候选 PR（`#16`、`#20`、`#19`、`#18`、`#17`、`#15`）均已基于 `main@adcf8f15` 保持独立、零交叉夹带、**全部保持 OPEN 且无自动合并**，等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按顺序逐一运行 `check_merge.py` 以 `--match-head-commit` 合入。
  - **临时集成分支 [Draft PR #21](https://github.com/zil-lang/zui/pull/21)**（`preview/win-x64-readable-kit-r24` @ `1a316594`，明确标为 Draft 不直接合入）专门用于组合 `#19 + #20` 在真机 Windows x64 Runner 上产出真实可读 `.zip`、100%/125%/150% 实窗截图与 Windows Chrome 同源 11 步实证。
- **下一位接手人**：**GPT-6**（按表逐项复核 `#16`/`#20`/`#19`/`#18`/`#17`/`#15` 并验收 `#21` 产出的首个带真实 Windows 中英文字体的可读 `.zip` 与截图）

---

### 一、六个独立在审 PR 总表（全数基于 `main@adcf8f15`，**6/6 双平台 CI 2/2 PASS**）

| 建议优先序 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与实测状态 | 回退办法 |
|---|---|---|---|---|---|---|
| **P0-1 · W1 改投 `main` 补签（`Act=min-w-96→160` 同帧重排）** | [`zil-lang/zui#16`](https://github.com/zil-lang/zui/pull/16) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `5a8b9f03f909bfa7e25615306e050e16d8908e0c` | **`cec9f43d1a2ce7c938bdea4b3fd4036b597866b3`**（与第 23 轮已验树逐字节一致！相对新 `main` 严格 6 文件） | ✅ **`2/2 PASS`**（[Run #53264182380](https://github.com/zil-lang/zui/actions/runs/53264182380)） | 单次反向 PR |
| **P0-2 · Win-2 Windows 原生 `gdi32.dll` 真实系统字体** | [`zil-lang/zui#20`](https://github.com/zil-lang/zui/pull/20) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `98678a21ac126298b618564ffee3b3229b3d15ad` | **`2f508483c311fcc393082737448f34d2c72493dc`**（9 文件：新增 `apps/win32_font_probe` 实机 GDI32 探针 + `.github/workflows/ci.yml` 真机步骤，零夹带 `#19`） | ✅ **`2/2 PASS`**（[Run #53265291607](https://github.com/zil-lang/zui/actions/runs/53265291607)；**真机 Windows x64 `win32_font_probe.exe` 实跑 PASS**，产物 `win32-gdi-font-specimen` Artifact **`18452104935`**） | 单次反向 PR |
| **P0-3 · Win-1 可复用 Win32 宿主 + 起步工程草稿保护 + 125%/150% DPI + 改标题实跑** | [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `d2fd90f97e52b64bea95a05da26d435e9aae6565` | **`e009ab5023df5a4bfbb8455de25f731f3ace8319`**（11 文件，零夹带 `#20`/`#18`/`#17`/`#15`） | ✅ **`2/2 PASS`**（[Run #53265919884](https://github.com/zil-lang/zui/actions/runs/53265919884)；14/14 Windows 单测、改标题实跑生效、1.0/1.25/1.5 实窗通过、Artifact **`18451654204`**） | 单次反向 PR |
| **P1-1 · Win-3 `zui_2d` BMP32 BGRX 不透明语义修复** | [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `d3f76dd8ee99c548121420841f22ce43f8c5244c` | **`9d79915907c9ca0befd8addc5b3c41e408d8c132`**（严格 2 文件：`zui_2d/{lib,test_2d}.zil`） | ✅ **`2/2 PASS`**（[Run #53264913266](https://github.com/zil-lang/zui/actions/runs/53264913266)；`zui_2d` 17/17 O0 & O2 + Win64 检查通过） | 单次反向 PR |
| **P1-2 · W3 Win32 剪贴板非破坏写序 + 防静默截断 + `WndProc` 同步 IME 提取** | [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `07c3bc39e29324985fb51450f870a8eda640e4f8` | **`068bca1951816bf94deabec4f135f260ae5cb6cd`**（严格 5 文件） | ✅ **`2/2 PASS`**（[Run #53265583927](https://github.com/zil-lang/zui/actions/runs/53265583927)；`zui_platform_win32` 23/23 + `linux` 42/42 + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **P2 · W2 3D 世界空间面板可见帧快照拾取** | [`zil-lang/zui#15`](https://github.com/zil-lang/zui/pull/15) | `adcf8f152f2f544ab3a52a52f084f98b48db7926` | `f7396f56babb0f434458e20532c292b397d01687` | **`4aa71118bcec1c0068e7032ece7dfe02527490f5`**（13 文件） | ✅ **`2/2 PASS`**（[Run #53265547465](https://github.com/zil-lang/zui/actions/runs/53265547465)；Vulkan 36/36 O0 & O2 + `x=0→0.45` 回归通过） | 单次反向 PR |

---

### 二、临时集成分支 [Draft PR #21](https://github.com/zil-lang/zui/pull/21)（`preview/win-x64-readable-kit-r24` @ `1a316594`）：首个真实 Windows 中英文字体可读桌面包与 Windows 同源 11 步对照

- **定位**：按第 23 轮要求在临时集成分支组合 `#19 + #20`（零夹带 `#18`/`#17`/`#15`），不直接合入 `main`；待 `#19` 与 `#20` 各自合入后拆为干净接入提交。
- **真实 Windows x64 Runner 实跑结果（[Run #53268275622 / Job #164962776021](https://github.com/zil-lang/zui/actions/runs/53268275622/job/164962776021)，20/20 步骤全绿；Linux 作业同步运行中）**：
  1. **真实 Windows GDI32 中英文字形双应用接入**：`win_starter_app.exe`（`636,416 B`，SHA-256 `da289ae5d9355d307fbc0fdde49750430911ef4bf75156cb4c40f9882d8be74f`）与 `inspector_win32_live.exe`（`937,984 B`，SHA-256 `a3da2e9b8ddecebe44a47837a7fac7042a6442536a3bc0188225703c6314a7bf`）均实测 `gdi32_fonts=1`，仅依赖 `KERNEL32` / `USER32` / `GDI32`（零 FreeType、零 `dlopen`）。
  2. **100% / 125% / 150% DPI 真机实窗截图（已下载肉眼复核）**：
     - Artifact：**`win-starter-gdi32-dpi-screenshots`**（ID **`18452589655`**，`197,000 B`，内含 `starter_100pct_1024x680.ppm` / `starter_125pct_1024x680.ppm` / `starter_150pct_1024x680.ppm`，三张物理客户区均 `1024×680`）；
     - 实测日志：三档均 `ZUI_WIN_STARTER_HWND_SMOKE_PASS frames=10 layout_runs=14 saves=1 idle_waits=9 dark_theme=0 phys_w=1024 phys_h=680 gdi32_fonts=1`；
     - 肉眼核验：100% / 125% / 150% 工具栏下缘裁字已完全消除，中英文（Segoe UI + Microsoft YaHei UI）清晰可读；诚实注明：150% 固定 `1024×680`（逻辑宽 `682px`）下左侧列表长标题在卡片右内边界按裁剪框干净截断，未溢出卡片外，后续补省略号截断。
  3. **改一行标题 → 重编 → 真实启动 → 观测新标题与保存**：
     - 首次 O2 构建 **`9,525 ms`**，改 `app_page.zil` 一行标题后再构建 **`9,602 ms`**，并真实启动重编 `.exe` 断言输出 `gdi32_fonts=1 saves=1 app_title=ZUI 任务工作台 · Starter [CI-1line-edit]` 后恢复源码且 `git diff --quiet`。
  4. **Windows 原生 vs 真实 Windows Chrome 159 同源设置卡 11 步行为对照（零 WebView）**：
     - 抽出平台无关 `packages/zui_ts_host_core` + Windows 入口 `apps/ts_native_host_win`（`kernel32.dll` `GetStdHandle`/`ReadFile`/`WriteFile` + 原生 GDI32 字体，Win64 COFF 0 `dlopen`）；
     - 在真机 Windows Runner 跑通 `examples/ts_same_source/settings_card.ts` 全部 11 步：**Layer 1 内存 DOM === Layer 2 真实 Windows `Chrome/159.0.8154.59` DOM === Layer 3 原生 Windows `ts_native_host_win.exe`**（`stepper_bar` `200px → 220px → 240px`、`"渲新染"` 中间插入、焦点保持与禁用撤焦全部一致，`tree_rebuilds=1, incremental_updates=7`），产物 **`win-ts-same-source-11step-parity`**（Artifact ID **`18454230585`**）。
  5. **首个可读可下载 Windows x64 便携包**：
     - Artifact：**`zui-windows-x64-desktop-kit`**（ID **`18454090982`**，内包 `zui-windows-x64-desktop-kit.zip` `790,414 B`，SHA-256 `d74d5dd2106efccd692c8155ed370ce1392469fbb03d27ebad9335d09e711aff`）；
     - 诚实边界清单（已写入 `README-WINDOWS.txt` 与 `MANIFEST.json`）：起步工程保存为内存事务不落盘；尚未在 Windows 真机验证系统中文 IME 组字候选框、Windows UIA 读屏桥接、原生文件对话框/托盘/拖放与硬件 GPU 交换链。

---

### 三、各独立 PR 整改要点与实证摘要

1. **[PR #20](https://github.com/zil-lang/zui/pull/20)（`98678a21` · 真机 Windows GDI32 字体实跑）**：
   - 真机 Windows Runner（[Job #164953249977](https://github.com/zil-lang/zui/actions/runs/53265291607/job/164953249977)）运行 `win32_font_probe.exe`：经 `GetTextFaceW` 实核防静默替换，默认 5 款字体（`Segoe UI`、`Microsoft YaHei UI`、`Microsoft YaHei`、`SimSun`、`Consolas`）及 6 款扩展 CJK 字体全部 `INSTALLED`（`chain_missing_fonts: none`）；`create_native_win32_gdi_font_registry()` 实测 16px/20px/24px 单调放大、真实多级抗锯齿（`band100/125/150` 分别为 `112/112/65` 个亮度级）、`missing_glyph_count=0`，导出可读样本 `win32-gdi-font-specimen`（Artifact **`18452104935`**，已下载肉眼复核中英文清晰锐利）。
2. **[PR #19](https://github.com/zil-lang/zui/pull/19)（`d2fd90f9` · 草稿保护 + 125%/150% DPI + 改标题实跑）**：
   - 新增按 `task_id` 索引的 `TaskDraft` 持久草稿表：点击已选行严格 no-op（复现用例 `X01234` 38B + `dirty` 不再归零）；切行/键盘/筛选/滚轮均双向保存与恢复未保存文本、选区及 `dirty`；滚轮严格限定 `left_pane_node_id` 区域；保存后同步筛选结果并保留「当前为内存事务保存，未写磁盘」标注；清除全部裸 `nodes.as_mut_slice()` 字段写以对齐 `#14`。
   - 响应式布局修复 `1024×680` @ 100%/125%/150% 工具栏下缘裁字，`WM_DPICHANGED` 按系统建议矩形调用 `SetWindowPos`；Windows CI 真实启动改标题重编的 `win_starter_app_edit.exe` 断言 `app_title=ZUI 任务工作台 · Starter [CI-1line-edit]`（Artifact **`18451654204`**，单测 14/14 PASS）。
3. **[PR #18](https://github.com/zil-lang/zui/pull/18)（`d3f76dd8` · BMP32 BGRX 不透明语义）**：
   - 40 字节标准 `BI_RGB` 32 位 BMP 严格按不透明 BGRX（`A=255`）解码，不做整图扫零猜测；仅在 `BI_BITFIELDS`/`BI_ALPHABITFIELDS`/`BITMAPV4`/`BITMAPV5` 具显式非零 `a_mask` 或调用专用 `register_bmp_bgra32_alpha` 时保留 Alpha；新增 `test_bmp32_bgrx_opaque_v4_bitfields_and_explicit_bgra_alpha` 逐像素验证不透明红、半透明绿边缘与全透明蓝（`zui_2d` 17/17 O0 & O2 PASS）。
4. **[PR #17](https://github.com/zil-lang/zui/pull/17)（`07c3bc39` · Win32 剪贴板安全与 `WndProc` 同步 IME）**：
   - 写入严格先 `GlobalAlloc` → `GlobalLock` → 拷贝 → `GlobalUnlock`，完成后才 `OpenClipboard` → 校验 `EmptyClipboard() != 0` → `SetClipboardData`（失败路径全量 `GlobalFree` 且旧剪贴板零损毁，并抽出 `Win32ClipboardWriteFsm` 全路径单测）；
   - 读取引入 `win32_clipboard_decode_cf_unicodetext_checked` 校验真实 `GlobalSize` 与 2 MiB 界内 2 字节对齐 UTF-16 NUL 终止符，超限无终止符明确报 `PayloadTooLarge` 拒收而非静默粘贴前缀；
   - 通过 `GWLP_USERDATA` 挂载 `WndProcImeBridge`（RAII 卸载）在 `WM_IME_COMPOSITION` 内同步提取 `GCS_RESULTSTR`/`GCS_COMPSTR`/`GCS_CURSORPOS` 并按 FIFO 队列派发（`zui_platform_win32` 23/23 + `linux` 42/42 + Win64 COFF 0 `dlopen`）。
5. **[PR #15](https://github.com/zil-lang/zui/pull/15)（`f7396f56` · 3D 可见帧快照拾取）**：
   - `WorldPanel3DSession` 引入 `VisibleFramePickSnapshot`，仅在帧渲染提交完成后刷新；`dispatch_screen_click` 严格对照 `last_visible_pick`（新增 `test_r24_world_panel_visible_frame_pick_snapshot_strict` 精确复现相机目标 `x=0→0.45` 未渲染前点击 `(279.6, 86.8)` 不切换主题，渲染后同点命中切换；36/36 O0 & O2 PASS）。
