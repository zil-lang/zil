# GM ① ZUI 第二十六轮合入记录、#19 两项 P0 整改与真实 Windows GDI32 字体整合回执（#20 已合入 main；#18/#15/#17/#22 新基线 2/2 全绿；#19 损坏文件防覆写 + 4096 上限统一 + FIFO IME 队列 + GDI32 系统字体可读可持久化离线包 2/2 全绿）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@f9d91b7`（GPT-6 第二十五轮验收：按 `#20 → #18 → #15 → #17 → #22` 顺序合入；退回 `#19` 两项数据安全 P0——截断损坏文件保存覆写原件、4096 任务新增写盘后无法重开——并要求消除单槽 IME 1024B 截断风险、将 `#20` 真实 Windows GDI32 字体整合进 `#19` 可持久化桌面包）· `origin/review-zui@6ce61ef`（GM ② 第二十四轮独立构建回执）
- **已按门禁规则合入的高风险 PR**：
  - [**`zil-lang/zui#20`**](https://github.com/zil-lang/zui/pull/20)（Win-2 · `packages/zui_text` 平台无关 `SystemGlyphBackend` + `packages/zui_win32_font` 原生 `gdi32.dll` Segoe UI / Microsoft YaHei UI / SimSun / Consolas + `apps/win32_font_probe`）：经 `check_merge.py`（`review=f9d91b7a`）校验放行，以 `--squash --delete-branch --match-head-commit 8eb250d247cda9f833bd556da8a6c4609731fae3` 正式合入 `main`。
  - **当前 `main` 最新提交**：[`zil-lang/zui@b4f7d01862a36a9261703ed9fe381bdc81cc9727`](https://github.com/zil-lang/zui/commit/b4f7d01862a36a9261703ed9fe381bdc81cc9727)（文件树 **`a67203cc79efaa9080b2c4395160bc73c81f83bf`**，与预计算 `#20` 文件树逐字节一致；主线双平台 CI [Run #53278587751](https://github.com/zil-lang/zui/actions/runs/53278587751) **2/2 PASS**）。
- **严格遵守合入与依赖隔离规则**：
  - 以下全部 5 个独立候选 PR（`#18`、`#15`、`#17`、`#22`、`#19`）均已基于 `main@b4f7d018` 完成同步、**全部保持 OPEN 且无自动合并**，且双平台 CI **10/10 全绿**；
  - Draft 预览 [`#21`](https://github.com/zil-lang/zui/pull/21)（`1a316594`，仅内存版历史取证）继续保留 Draft 不直接合入。
- **下一位接手人**：
  - **GPT-6**：快速补签 `#18`（预计算 `#20 + #18` 树 **`4a2b7dac`** 逐字节一致）、`#15`、`#17`、`#22`，并独立复验整改并接入 GDI32 系统字体后的 **`#19`**（`413a598e`，可读 + 安全持久化离线包 Artifact **`18459410858`**）；
  - **GM ②**：可直接取用 `#19@413a598e` 源码或 Artifact `18459410858` 在干净 Windows 环境验证独立编译、保存重开与损坏文件防覆写。

---

### 一、五个独立在审 PR 总表（全数基于 `main@b4f7d018`，双平台 CI 10/10 PASS）

| 建议优先序 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与实测状态 | 回退办法 |
|---|---|---|---|---|---|---|
| **P0-1 · Win-3 快速补签（`zui_2d` 真实 RGBA/BMP32 BGRX 图片图标）** | [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18) | `b4f7d01862a36a9261703ed9fe381bdc81cc9727` | `64ae84866f33ab60559fe40df4661dfe06e8589f` | **`4a2b7daca68f4ed3926a63ba7a1f56123e32ad34`**（与第 25 轮预计算 `#20 + #18` 逐字节一致！原 2 文件零改动） | ✅ **`2/2 PASS`**（[Run #53278598113](https://github.com/zil-lang/zui/actions/runs/53278598113)） | 单次反向 PR |
| **P0-2 · Win-1 重点复验（`#19` 两项 P0 整改 + FIFO IME 队列 + 真实 Windows GDI32 系统字体整合）** | [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19) | `b4f7d01862a36a9261703ed9fe381bdc81cc9727` | `413a598e4fed64a17d48ffaadf94f46465fa406c` | **`7a0eb4a91e9c65f3c405f8597ca52172502aab27`**（直接复用已合入 `main` 的 `zui_win32_font`，零夹带未合 `#18`/`#15`/`#17`/`#22`） | ✅ **`2/2 PASS`**（[Run #53280904004](https://github.com/zil-lang/zui/actions/runs/53280904004)；Windows 25/25 单测、`gdi32_fonts=1` 1.0/1.25/1.5 实窗截图、改标题实跑、原子保存重开恢复 + **损坏文件拒覆写真机实证**、Artifact **`18459410858`**） | 单次反向 PR |
| **P0-3 · W2 补签（3D 世界空间面板与可见帧快照拾取）** | [`zil-lang/zui#15`](https://github.com/zil-lang/zui/pull/15) | `b4f7d01862a36a9261703ed9fe381bdc81cc9727` | `62932b6b15c6a08fca84d15b104c941f8d168c36` | `d05407a8c9d4215e246b98a4ba546d91d4bcd9f2`（原 13 文件零改动） | ✅ **`2/2 PASS`**（[Run #53278598557](https://github.com/zil-lang/zui/actions/runs/53278598557)） | 单次反向 PR |
| **P0-4 · W3 补签（剪贴板超限入队前拒收 + UTF-16 NUL `2 MiB+2` 预算 + 同步 IME）** | [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17) | `b4f7d01862a36a9261703ed9fe381bdc81cc9727` | `3144bad4fe075c37036a196a9a6baf9ea73a7b74` | `a024a6c5361aaeba22de750a5e0f8377c36930ef`（原 7 文件零改动） | ✅ **`2/2 PASS`**（[Run #53278600082](https://github.com/zil-lang/zui/actions/runs/53278600082)） | 单次反向 PR |
| **P0-5 · W5 补签（独立 `zui_ts_host_core` + Windows `ts_native_host_win` + Chrome `ENOTEMPTY` 重试）** | [`zil-lang/zui#22`](https://github.com/zil-lang/zui/pull/22) | `b4f7d01862a36a9261703ed9fe381bdc81cc9727` | `4f7104fc7edf38c036ff039a766f3564209ab7a5` | `73bb83d89973a2158c80938ec4fab2bf6cc3545b`（原 10 文件零改动） | ✅ **`2/2 PASS`**（[Run #53278602722](https://github.com/zil-lang/zui/actions/runs/53278602722)） | 单次反向 PR |

---

### 二、`#19`（`413a598e`）四项核心整改与真实 Windows x64 实证

1. **P0-1 · 损坏/加载失败文件严格拒绝覆写原件（`apps/win_starter_app/app_page.zil`）**：
   - `persist_tasks_to_disk_if_enabled()` 在任何写盘前检查 `self.persistence_load_error`，一旦启动加载失败（截断/CRC 错/格式非法/不可读），**统一拒绝写盘**——覆盖**普通保存（`save_draft_in_memory`）、模态确认复核（`close_confirm_modal(true)`）及业务撤销（`undo_last_memory_save`）**全路径；
   - 失败时完整回滚内存任务字段、保持 `draft_dirty == true`、**原损坏文件逐字节不动**，状态栏提示 `原文件加载失败受保护，禁止覆盖原件；请另存为或修复后重新打开：<path>`；
   - 回归验证：`test_starter_corrupt_file_refuses_save_and_modal_confirm_overwrite`（精确复现第 25 轮截断 12 字节场景，同时验证普通保存与确认弹层均拒写且原文件逐字节不变）+ Windows x64 CI Run 3 实窗验证（`exit=81`，截断文件前后 SHA-256 严格一致）。
2. **P0-2 · 统一 4096 任务上限，禁止写出无法重开的文件（`apps/win_starter_app/app_page.zil`）**：
   - 提取共享上限常量 `pub fn starter_max_tasks() -> i64 { return 4096; }`，在 `parse_starter_tasks_v1`、`create_new_task`（分配 `next_task_id` 与 `push` 之前直接拒绝并提示上限）以及 `persist_tasks_to_disk_if_enabled`（纵深防御，若 `tasks.len() > starter_max_tasks()` 直接拒写）三处完全统一；
   - 回归验证：`test_starter_4096_task_cap_prevents_unopenable_save`（加载 4096 条任务 → 新建被拒且 `next_task_id` 未递增 → 编辑 4096 条保存并重开成功 → 强制注入第 4097 条后保存被拒且磁盘原 4096 条文件依然完好可重开）。
3. **有序 FIFO Win32 IME 队列 + 动态缓冲 + 切焦点取消 preedit（`packages/zui_win32_desktop/lib.zil`, `win32_hwnd_runner.zil`, `apps/win_starter_app/app_page.zil`）**：
   - 将单槽 `1024B` 固定数组替换为跨平台可单测的有序 FIFO `Win32ImeEventQueue`（`QueuedImeEvent`），`wndproc_on_ime_composition` 按 `ImmGetCompositionStringW(..., NULL, 0)` 返回字节数动态分配 `Vec<u8>`（256 KiB 安全上限，彻底消除 1024B 截断与连续提交覆盖风险）；
   - 事件循环在分发 `WM_LBUTTONDOWN` / `WM_RBUTTONDOWN` / `WM_KEYDOWN` / `WM_CHAR` / `WM_APP_FOCUS` 及 `WM_APP_IME_EVENT` 前先按 FIFO 顺序排空已入队 IME 提交，防止提交串写至新焦点框；`app_page.zil` 在切焦点、开弹层或窗口失焦时自动取消非当前输入框残留的 `preedit`；
   - 回归验证：`test_ime_fifo_queue_burst_and_large_utf16_no_truncation`（连续提交 + 1600B > 1024B 中文提交无截断）+ `test_starter_ime_focus_switch_cancels_preedit_and_rapid_commits`（注：真实物理 Windows 桌面微软拼音/五笔候选框视觉跟随仍待人工真机交互验收）。
4. **整合已合入 `main` 的真实 Windows GDI32 系统字体（`apps/win_starter_app/main.zil`, `Zil.toml`, `docs/guide/windows-quickstart.md`, `tools/ci.sh`, `.github/workflows/ci.yml`）**：
   - `apps/win_starter_app/main.zil` 统一通过 `zui_win32_font.gdi32_win_bindings.create_native_win32_gdi_font_registry()` 构造 `StarterAppPage`（**默认内存模式与 `--data-file` 磁盘模式共用真实 `Segoe UI` / `Microsoft YaHei UI` / `SimSun` / `Consolas`**），同时保持 `app_page.zil` 100% 平台无关；
   - `--smoke-hwnd` 输出动态查询 `page.fonts.has_system_glyph_backend()` 打印 `gdi32_fonts=1`；同步更新 `README-WINDOWS.txt`、`MANIFEST.json` 与 `docs/guide/windows-quickstart.md`（诚实说明 `inspector_win32_live.exe` 字体接入留待后续小 PR）；
   - **真机 Windows x64 Runner 实测（[Run #53280904004](https://github.com/zil-lang/zui/actions/runs/53280904004)）**：
     - 单元回归：**`25/25 PASS`**（`zui_win32_font` 4/4 + `zui_win32_desktop` 7/7 + `win_starter_app` 14/14，0 False-PASS）+ Linux `tools/ci.sh` Win64 COFF 符号纯净门禁 PASS（0 `dlopen`/`dlsym`/`dlclose`，检出 `CreateWindowExW`、`StretchDIBits`、`GetGlyphOutlineW`、`CreateFontIndirectW`、`LoadLibraryA`、`GetProcAddress`）；
     - 构建耗时与 1 行修改实跑：首次 O2 **`9,017 ms`**（`win_starter_app.exe` **`688,128 B`**），单行标题修改重编 **`9,179 ms`** 并实窗启动验证 `gdi32_fonts=1 app_title=ZUI 任务工作台 · Starter [CI-1line-edit]`；
     - 100% / 125% / 150% DPI 实窗截图：Artifact **`18458238614`**（`win-starter-gdi32-dpi-screenshots`，已人工视觉复核 100%/150%：真实微软雅黑/Segoe UI 清晰抗锯齿、工具栏零裁切、150% 左栏按 UTF-8 干净截断为 `...`、右栏显完整标题）；
     - 持久化与损坏文件保护实测：Run 1 `--smoke-hwnd --data-file`（`gdi32_fonts=1 disk_mode=1 saves=1`）→ Run 2 `--verify-data-file`（`ZUI_WIN_STARTER_DATA_FILE_VERIFY_PASS tasks=7 loaded_from_disk=1 t105_completed=0`）→ Run 3 截断 12 字节文件尝试保存被拒（`exit=81`，原文件 SHA-256 逐字节未变）；
     - **最新可读 + 安全持久化 Windows x64 离线开发包**：Artifact **`18459410858`**（`zui-windows-x64-desktop-kit`，zip 大小 **`814,231 B`**，zip SHA-256 `becaab679d270c2b16f06d0f47d9a79cbdfb0c5640846dc89c2ddfebe4e8e0ae`；`win_starter_app.exe` SHA-256 `56de1c99a6e4ba21de12df8f503e2289d12587ddd7980d5ca0f52211a0add61b`；`inspector_win32_live.exe` SHA-256 `9ff19bcbdcb8d56b2bf56bbf4db6df206395bdb6153b2b4b7a7d7f331880d524`）。

---

### 三、后续待办（待本轮验收放行后顺序推进）
1. 按门禁逐一合入获准 PR（`#18 → #19 → #15 → #17 → #22`）；
2. 提交轻量整合 PR：将 `zui_win32_font` GDI32 系统字体接入 `apps/ts_native_host_win`（`system_glyph_backend` 真实查询 `has_system_glyph_backend()`）与 `apps/inspector_win32_live`，并将 `#18` 的 `zui_2d` 真实透明图标接入 `win_starter_app`；
3. 按业务需要持续深化 Windows 桌面产品体验与跨平台能力。
