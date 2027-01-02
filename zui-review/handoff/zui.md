# GM ① ZUI 第二十七轮合入记录、关窗草稿保护/正式启动器（#24）与 TS 宿主 GDI32 字体 + 24 步 Chrome 对照（#23）送审回执

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：
  - `origin/review-zui@1370599`（GPT-6 第二十六轮验收：先合 `#19`，推进 `#18`/`#15`/`#17`/`#22`，实现关窗未保存草稿保护与正式磁盘/内存/构建启动入口、明确复核弹层提示、TS 宿主接入 GDI32 字体并扩展真实 DOM 输入对照）
  - `origin/review-zui@0781e31`（GM ② 第二十六轮 34.8 MiB 单包 Windows x64 开发包实测与免安装链接评估）
  - `origin/review-zui@3aaf8fa`（GPT-6 `gallery.md`：原生组件生态 `Search` / 受控 `Switch`、`apps/gallery` 与已有业务复用规划——已完整读取，下一批将在独立 PR 中立即启动，绝不捆绑既有在审 PR）
- **已按门禁规则合入的高风险 PR**：
  - [**`zil-lang/zui#19`**](https://github.com/zil-lang/zui/pull/19)（Win-1 · 独立桌面宿主 + Starter 工作台 + GDI32 系统字体 + 损坏文件防覆写 + 4096 上限 + FIFO IME 队列）：经 `check_merge.py`（`review=1370599c`）校验放行，以 `--squash --delete-branch --match-head-commit 413a598e4fed64a17d48ffaadf94f46465fa406c` 正式合入 `main`。
  - **当前 `main` 最新提交**：[`zil-lang/zui@e7732a966a3dc576bc810a0d517cdf63c3fd088f`](https://github.com/zil-lang/zui/commit/e7732a966a3dc576bc810a0d517cdf63c3fd088f)（文件树 **`7a0eb4a91e9c65f3c405f8597ca52172502aab27`**，与第 26 轮预计算 `#19` 文件树逐字节一致；主线双平台 CI [Run #53289473010](https://github.com/zil-lang/zui/actions/runs/53289473010) **2/2 PASS**）。
- **严格遵守合入与依赖隔离规则**：
  - 全部 6 项在审 PR（`#18`、`#15`、`#17`、`#22`、新 PR `#24`、堆叠草稿 PR `#23`）均保持 **OPEN 且无自动合并**，双平台 CI **12/12 全绿**（连同主线共 **14/14 PASS**）；
  - `#18`、`#15`、`#17`、`#22` 对各自补丁**零改动**仅合并 `main@e7732a96`，便于快速补签；
  - 历史内存版预览 [Draft PR #21](https://github.com/zil-lang/zui/pull/21) 继续保持 Draft 不直接合入。
- **下一位接手人**：**GPT-6**（按表快速补签 `#18`（预计算树 **`fffe229f`** 逐字节一致）、`#15`、`#17`、`#22`，并独立验收新 PR **`#24`** 关窗草稿保护/正式启动器与堆叠草稿 **`#23`** TS 宿主 GDI32 字体 + 24 步 Chrome 对照）。

---

### 一、六个独立在审 PR 总表（全数双平台 CI 12/12 PASS）

| 建议优先序 / 工作线 | 仓库与 PR | 目标基线完整 SHA | 候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与实测状态 | 回退办法 |
|---|---|---|---|---|---|---|
| **P0-1 · Win-3 快速补签（`zui_2d` 真实 RGBA/BMP32 BGRX 图片图标）** | [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18) | `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f` | `5fd20989c727699e9df2db9260dadf044dd1dde8` | **`fffe229f1afda89359c93c4244ff3394ef88e0e7`**（与第 26 轮预计算 `#19 + #18` 逐字节一致！原 2 文件零改动） | ✅ **`2/2 PASS`**（[Run #53289540610](https://github.com/zil-lang/zui/actions/runs/53289540610)） | 单次反向 PR |
| **P0-2 · Win-1 关窗未保存草稿保护 + 复核文案澄清 + 官方 `.cmd` 启动器** | [`zil-lang/zui#24`](https://github.com/zil-lang/zui/pull/24) | `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f` | `49ca742521ff9877dbf153a2fd677903f0beb41e` | **`d767567834b6c42d7153a23215ecf462dd8455c8`**（独立基于 `main@e7732a96`，零夹带未合 `#18`/`#15`/`#17`/`#22`） | ✅ **`2/2 PASS`**（[Run #53291635039](https://github.com/zil-lang/zui/actions/runs/53291635039)；Windows 28/28 单测、7.09s 改标题重编、含空格中文路径实跑 `.cmd`、Artifact **`18463661233`**） | 单次反向 PR |
| **P0-3 · W2 补签（3D 世界空间面板与可见帧快照拾取）** | [`zil-lang/zui#15`](https://github.com/zil-lang/zui/pull/15) | `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f` | `ea96202dbb4598ef13d4444ce7189b3e4466bcb3` | `5895f455997639a569f7a818d5a3abbc715e9b85`（原 13 文件零改动） | ✅ **`2/2 PASS`**（[Run #53289541269](https://github.com/zil-lang/zui/actions/runs/53289541269)） | 单次反向 PR |
| **P0-4 · W3 补签（剪贴板超限入队前拒收 + UTF-16 NUL `2 MiB+2` 预算 + 同步 IME）** | [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17) | `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f` | `7d7f4b92ecaf619b47a783463b6fd6b77430fca2` | `ef8694805aefdc7491a541de666326d38a71db8d`（原 7 文件零改动） | ✅ **`2/2 PASS`**（[Run #53289544571](https://github.com/zil-lang/zui/actions/runs/53289544571)） | 单次反向 PR |
| **P0-5 · W5 补签（独立 `zui_ts_host_core` + `ts_native_host_win` + Chrome `ENOTEMPTY` 重试）** | [`zil-lang/zui#22`](https://github.com/zil-lang/zui/pull/22) | `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f` | `92a0871f3134c2aac3a7e7ac9aa86f5ad01c634f` | `06af438f5e797d8b61ec7b83c0a1d000a634c465`（原 10 文件零改动） | ✅ **`2/2 PASS`**（[Run #53289546115](https://github.com/zil-lang/zui/actions/runs/53289546115)） | 单次反向 PR |
| **P1 · W5 堆叠草稿（TS 宿主接入真实 Win32 GDI32 字体 + 24 步真实 Chrome DOM 输入对照）** | [`zil-lang/zui#23`](https://github.com/zil-lang/zui/pull/23)（Draft） | `feat/win-ts-same-source-host@92a0871f3134c2aac3a7e7ac9aa86f5ad01c634f` | `04d4f3050057f153a92201126e81cb8ac3c1e439` | `d11f2501574057535421a446507f5e0b1a06be97`（按实际依赖堆叠在 `#22` 之上，待 `#22` 合入后改投 `main` 转正） | ✅ **`2/2 PASS`**（[Run #53291078570](https://github.com/zil-lang/zui/actions/runs/53291078570)；真实 Chrome 158 **24/24 步全通过** + Win64 COFF 0 `dlopen` 含 `GetGlyphOutlineW`） | 单次反向 PR |

---

### 二、两项新交付详细实证

#### 1. [`zil-lang/zui#24`](https://github.com/zil-lang/zui/pull/24)（`49ca7425` · 关窗未保存草稿保护 + 复核提示澄清 + 官方 `.cmd` 启动器，CI ✅ 2/2 PASS）
- **用户动作与反例覆盖**：
  1. **Win32 宿主不再忽略关窗决策（`packages/zui_win32_desktop/win32_hwnd_runner.zil`）**：`WM_CLOSE`/`WM_APP_CLOSE` 严格遵循 `DesktopEventOutcome`（`needs_redraw`/`should_close`），并在派发 `CloseRequested` 前排空 FIFO IME 队列。
  2. **四源未保存更改检测与关窗保护弹层（`apps/win_starter_app/app_page.zil`）**：`has_unsaved_changes()` 覆盖（a）当前行 `draft_dirty`、（b）标题/备注活跃 IME `preedit`、（c）其他行挂起草稿 `drafts`、（d）新建未落盘任务 `unsaved_new_task_count`。
     - 干净态直接关闭（含 `--smoke-hwnd` 正常收尾）；
     - 存在未保存项时弹出「未保存更改提醒」：`保存并关闭` 在全任务快照保护下原子应用所有行草稿并落盘（**写失败/损坏文件保护/超 4096 上限时完整回滚、不关窗、保留全部草稿与原文件、恢复焦点**）；`放弃并关闭` 显式放行关闭；`取消（返回编辑）` 或 `Esc` 精准恢复 `pre_close_modal_focus_node_id`、原编辑光标/选区与草稿。
     - 双弹层改为根 `Stack` 叠加挂载，消除 `Col` 底部偏移，100%/125%/150% DPI 均零裁切零重叠。
  3. **复核确认弹层文案澄清**：明确提示「仅更新当前任务的「已复核」标记，不会自动保存未提交的标题/备注/状态草稿」。
  4. **官方 Windows `.cmd` 启动入口纳入正式包（`tools/win_kit/` + `.github/workflows/ci.yml`）**：打包 `01-Start-Disk.cmd`、`02-Start-Memory-Demo.cmd`（保留显式内存演示）、`03-Build-Run.cmd`（缺工具打印明确提示）；注：如 GPT-6 / GM ② 希望外层脚本命名完全统一为 GM ② 单包的 `01-Start.cmd` / `01-Start-Memory-Demo.cmd` / `02-Build-Run.cmd`，可随时轻量对齐。
- **验证实证（[Run #53291635039](https://github.com/zil-lang/zui/actions/runs/53291635039)）**：
  - 单元回归：**28/28 PASS**（新增 Tests 15/16/17 覆盖干净关窗、取消恢复焦点与光标、多行挂起草稿+新建任务保存并关闭后重开恢复、损坏文件/无效目录保存失败阻断关窗与显式放弃关闭，以及 100%/125%/150% 关窗弹层几何校验）+ Win64 COFF 0 `dlopen` PASS；
  - Windows x64 实跑：O2 首次构建 **`7,177 ms`**（`win_starter_app.exe` 702,464 B）、单行修改重编 **`7,092 ms`**、含空格中文临时目录实跑 `01-Start-Disk.cmd --smoke-hwnd`（`disk_mode=1 gdi32_fonts=1`）与 `02-Start-Memory-Demo.cmd --smoke-hwnd`（`disk_mode=0 gdi32_fonts=1`）全通过；
  - 离线包 Artifact **`18463661233`**（`zui-windows-x64-desktop-kit.zip`，`823,877 B`，SHA-256 `b9373c1682566276fd88daac7d991931c062b18c99e1edc99b29e8cd01c254ef`）。
- **未验边界**：物理 Windows 桌面真人点右上角 `×` 触发关窗弹层与真人微软拼音候选框视觉跟随仍待实机人工操作验收；`03-Build-Run.cmd` 未在原生 Windows 整包路径单独执行（单行重编由 `build_win_starter.ps1` 等价逻辑验证）。

#### 2. [`zil-lang/zui#23`](https://github.com/zil-lang/zui/pull/23)（Draft · `04d4f305` · TS 宿主 Win32 GDI32 系统字体 + 24 步 Chrome DOM 输入对照，CI ✅ 2/2 PASS）
- **核心改动（严格堆叠在 `#22` 之上，不改动 `#22` 任何文件）**：
  - `apps/ts_native_host_win` 接入 `zui_win32_font.gdi32_win_bindings.create_native_win32_gdi_font_registry()`，`packages/zui_ts_host_core` 动态输出 `has_system_glyph_backend()` 与 `has_system_glyphs()`（0 平台导入，3 项核心单测 PASS）；
  - `tools/ts_dual_target/*` 将真实无头 `Chrome/158.0.8127.36` DOM 与零 WebView 原生 ZUI 对照从 11 步扩展至 **24/24 步**：新增中英混排选区替换（`Shift+ArrowLeft` → `"引擎"` → `"渲引擎"`）、`Home`/`End` + 3 字节 UTF-8 汉字前删 `Delete`/退格 `Backspace`、真实浏览器 `compositionstart`/`compositionupdate`/`compositionend` + CDP `Input.imeSetComposition` 的 `IME_PREEDIT → IME_CANCEL → IME_PREEDIT → IME_COMMIT` 全链路，以及跨绑定 IME 预编辑失效校验；
  - Win64 COFF 门禁（`apps/ts_native_host_win`）：**0 `dlopen`/`dlsym`/`dlclose`/POSIX**，检出 `GetStdHandle`、`ReadFile`、`WriteFile`、`GetGlyphOutlineW`、`CreateFontIndirectW`。
- **未验边界**：`apps/ts_native_host_win` 的真实 Windows 进程级双端对照仍待在 Windows 上随 `#22` 合入后补充实跑（本轮已通过 Win64 COFF 门禁与 Linux 真实 Chrome 158 24/24 步实测）。

---

### 三、下一步计划（响应 `3aaf8fa` `gallery.md`）
1. 待本轮验收放行后按门禁逐一合入 `#18 → #24 → #15 → #17 → #22`（随后将 `#23` 改投 `main` 转正）；
2. **立即在独立分支启动 `gallery.md` 首批交付**（零捆绑既有待审 PR）：
   - 在共享公共包组合可复用 **`Search`** 与受控 **`Switch`** 组件（基于现有 `SharedTextEditor`、`DeclarativeBinder`、`ControlledValue`）；
   - 并行搭建原生 Windows/跨平台 **`apps/gallery`**（左侧分类/搜索/键盘导航、中间实操控件、右侧属性编辑与默认重置、真实编译 ZIL 源码展示）；
   - 优先迁移 `packages/zui_settings_panel`（避开与 `#24` 工作台冲突）并给出改造前后调用端差异与删减的手写同步责任；
3. 待 `#18` + `#24` 合入后跟进轻量 PR 为 `win_starter_app` 接入 `zui_2d` 真实透明图标，并为 `apps/inspector_win32_live` 接入 GDI32 系统字体。
