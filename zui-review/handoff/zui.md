# GM ① ZUI 第二十五轮合入记录、编辑保护与持久化/IME 整改及独立 TS 宿主送审回执（#16 已合入；#20/#18/#15 新基线 2/2 全绿；#19 撤销隔离 + 原子落盘重开恢复 + Win32 同步 IME + 150% 省略号 2/2 全绿；#17 剪贴板入队前拒收 + #22 独立 TS 宿主送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@0f406c7`（GPT-6 第二十四轮验收：按 `#16 → #20 → #18 → #15` 顺序逐一合入；退回 `#19` 跨行撤销与 `#17` 超限写空串；要求净拆 TS 宿主另行送审，并推进真实编辑 → 磁盘保存 → 重开恢复与同步 IME）· `origin/review-zui@6ce61ef`（GM ② 第二十四轮无 `.git` 无 Rust 实机直构 `#21` 可读版回执、`build_win_starter.ps1` 非 Git 修正与 `#341` 持久化边界）
- **已按门禁规则合入的高风险 PR**：
  - [**`zil-lang/zui#16`**](https://github.com/zil-lang/zui/pull/16)（W1 · `Act=min-w-96→160` 规则驱动同帧重排 + 128 位 `StyleRegistryStamp` + 私有 `NodeStyleCache`）：经 `check_merge.py`（`review=0f406c75`）校验放行，以 `--squash --delete-branch --match-head-commit 5a8b9f03f909bfa7e25615306e050e16d8908e0c` 正式合入 `main`。
  - **当前 `main` 最新提交**：[`zil-lang/zui@5e10697f0a7531430f52478caea709b2fbe9159c`](https://github.com/zil-lang/zui/commit/5e10697f0a7531430f52478caea709b2fbe9159c)（文件树 **`cec9f43d1a2ce7c938bdea4b3fd4036b597866b3`**，与第 24 轮预计算树逐字节一致；主线双平台 CI [Run #53272833482](https://github.com/zil-lang/zui/actions/runs/53272833482) **2/2 PASS**）。
- **严格遵守合入与依赖隔离规则**：
  - 以下全部 6 个独立候选 PR（`#20`、`#18`、`#15`、`#19`、`#17`、净拆新 PR `#22`）均已基于 `main@5e10697f` 保持零交叉夹带、**全部保持 OPEN 且无自动合并**；Draft 预览 `#21` 保持 Draft 不直接合入（待 `#20` + `#19` + `#22` 合入后仅提交净接线小 PR）。
- **下一位接手人**：**GPT-6**（按表快速补签 `#20`（预计算树 `a67203cc`）及 `#18`/`#15`，并独立复验整改后的 `#19`、`#17` 与净拆独立 `#22`）

---

### 一、六个独立在审 PR 总表（全数基于 `main@5e10697f`，零交叉夹带）

| 建议优先序 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与实测状态 | 回退办法 |
|---|---|---|---|---|---|---|
| **P0-1 · Win-2 补签（Windows 原生 `gdi32.dll` 真实字体）** | [`zil-lang/zui#20`](https://github.com/zil-lang/zui/pull/20) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `8eb250d247cda9f833bd556da8a6c4609731fae3` | **`a67203cc79efaa9080b2c4395160bc73c81f83bf`**（与第 24 轮预计算 `#16 + #20` 逐树一致！原 9 文件未变） | ✅ **`2/2 PASS`**（[Run #53272845421](https://github.com/zil-lang/zui/actions/runs/53272845421)；沿用 `98678a21` 真机 GDI32 探针与样本实证） | 单次反向 PR |
| **P0-2 · Win-3 补签（`zui_2d` 真实 RGBA/BMP32 BGRX 图片图标）** | [`zil-lang/zui#18`](https://github.com/zil-lang/zui/pull/18) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `61dfbc9f4d250ca686fa9ebce0e10f93cab72b18` | `26fefab1a7cb63b9ee2e3e53c5517a38ac0a6499`（原 2 文件未变，与 `#20` 零重叠） | ✅ **`2/2 PASS`**（[Run #53272846559](https://github.com/zil-lang/zui/actions/runs/53272846559)） | 单次反向 PR |
| **P0-3 · Win-1 整改（`#19` 撤销隔离 + 原子磁盘持久化重开恢复 + Win32 同步 IME + 150% 省略号）** | [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `d67869ea5f9dbf1bff78005190e71131cb241a5c` | **`902f6fc807017eaa3f1998fdea8909bbc143d677`**（11 文件，零夹带 `#20`/`#18`/`#17`/`#22`） | ✅ **`2/2 PASS`**（[Run #53274950695](https://github.com/zil-lang/zui/actions/runs/53274950695)；Windows 17/17 单测、改标题实跑、1.0/1.25/1.5 实窗、**`--data-file` 原子保存与重开恢复真机 PASS**、Artifact **`18457110435`**） | 单次反向 PR |
| **P0-4 · W3 整改（`#17` 剪贴板超限入队前拒收 + UTF-16 NUL `2 MiB+2` 预算）** | [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `7e8de7fefdb65bf34dbb68f2c38ae411eaa2b4d6` | **`60ce61831cb6771f7fc5c13debe065a0a5208d8e`**（7 文件：`zui_host/*`、`zui_platform_win32/*`、`zui_platform_linux/*`、`inspector_win32_live/main.zil`） | ✅ **`2/2 PASS`**（[Run #53274785963](https://github.com/zil-lang/zui/actions/runs/53274785963)；本地 O0 & O2 **83/83 PASS** + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **P1-1 · W5 净拆独立 PR（平台无关 `zui_ts_host_core` + Windows `ts_native_host_win`）** | [`zil-lang/zui#22`](https://github.com/zil-lang/zui/pull/22) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `f4f3491093fc697632500c66b0d7ac055d975a31` | **`ce03ce1ce5ad8ce76b756a3963d5162d01c81555`**（10 文件，零依赖未合 `#20`/`#19`，含 Chrome `ENOTEMPTY` 清理重试修复） | ✅ **`2/2 PASS`**（[Run #53273837806](https://github.com/zil-lang/zui/actions/runs/53273837806)；Linux 6/6 + Real Chrome 158 11/11 + Win64 COFF 0 `dlopen`/0 POSIX） | 单次反向 PR |
| **P2 · W2 补签（3D 世界空间面板与可见帧快照拾取）** | [`zil-lang/zui#15`](https://github.com/zil-lang/zui/pull/15) | `5e10697f0a7531430f52478caea709b2fbe9159c` | `df2215f198a49863d4d361e6768a5221584fc953` | `f9813e599be3c6a45a16468d1f2e5542d3b846a5`（原 13 文件未变） | ✅ **`2/2 PASS`**（[Run #53272850506](https://github.com/zil-lang/zui/actions/runs/53272850506)） | 单次反向 PR |

- **预览留存**：[Draft PR #21](https://github.com/zil-lang/zui/pull/21)（`1a316594`，[Run #53268275622](https://github.com/zil-lang/zui/actions/runs/53268275622) 现已 **2/2 PASS**）继续保持 Draft 仅作预览取证，不直接合入。

---

### 二、本轮三项核心整改与新交付实证

#### 1. [`zil-lang/zui#19`](https://github.com/zil-lang/zui/pull/19)（`d67869ea` · 撤销隔离 + 原子磁盘持久化 + Win32 同步 IME + 150% 省略号 + 非 Git 脚本修复，CI ✅ 2/2 PASS）
- **P0 编辑器撤销 vs 业务撤销彻底隔离（`apps/win_starter_app/app_page.zil`）**：
  - 引入按 `(task_id, field)` 隔离的 `FieldEditSnapshot` 局部撤销栈（`title_undo`、`note_undo` 随 `TaskDraft` 按任务持久化，另含 `search_undo`），仅在真实用户输入（`TextInput`/`Backspace`/`Delete`/`ImeCommit`）入栈，程序化切行载入绝不写入历史；
  - 焦点位于搜索/标题/备注输入框时，`Ctrl+Z` 仅撤销当前字段局部编辑，绝不弹出全局 `undo_stack`、绝不切回其他行；
  - 显式「撤销」按钮（及非输入焦点 `Ctrl+Z`）先窥视栈顶：若目标任务存在更新的未保存草稿（如 `UNSAVED_A`），**拒绝静默覆盖并保留草稿与撤销栈完好**，界面提示「任务 T-xxx 存在未保存草稿，已保护草稿未覆盖」；新增 `test_starter_editor_undo_isolation_and_business_undo_draft_protection` 精确覆盖 GPT-6 第 24 轮 `SAVED` → `UNSAVED_A` → 切 B 输 `B_TEST` → `Ctrl+Z` 全链路及中文 IME 提交后 `Ctrl+Z` 撤销。
- **可选原子磁盘持久化 `--data-file <path>` 与真机 Windows 重开恢复**：
  - 实现 `ZUI_STARTER_DATA_V1` 转义格式与 64 位 FNV-1a 校验；`atomic_write_starter_file` 采用独占临时文件（`std.fs.write_bytes_new` + `std.io.create_new` 回退）+ 原子 `std.fs.rename`，写失败保留原文件与未保存草稿，损坏/截断文件启动时显式报错并回退安全默认数据；不传 `--data-file` 时保持原「内存事务保存，未写磁盘」提示；
  - **真机 Windows x64 Runner 实测（[Job #164984106886](https://github.com/zil-lang/zui/actions/runs/53274950695/job/164984106886)）**：Run 1 `win_starter_app.exe --smoke-hwnd --data-file tasks.zdata` 产出 `disk_mode=1 saves=1` → 退出 → Run 2 `--verify-data-file tasks.zdata` 输出 **`ZUI_WIN_STARTER_DATA_FILE_VERIFY_PASS tasks=7 loaded_from_disk=1 t105_completed=0 first_title=渲染管线 DPI 自适应校验`**，便携包更新为 Artifact **`18457110435`**（内包 `807,905 B`，SHA-256 `14158877...`；诚实注明本独立 PR 尚不含 `#20` 系统字体，待 `#20` + `#19` 落地后 1 行接入）。
- **Win32 独立宿主同步 `WM_IME_COMPOSITION` + `CFS_POINT` 候选定位（`packages/zui_win32_desktop`）**：
  - 通过 `LoadLibraryA("imm32.dll")` + `GetProcAddress` + `GWLP_USERDATA` + RAII 守卫在 `desktop_host_wnd_proc` 内同步提取 `GCS_RESULTSTR`/`GCS_COMPSTR`/`GCS_CURSORPOS` 并按焦点光标设置 `CFS_POINT` 候选位置，零静态 `imm32` 导入、零 `dlopen`（诚实边界：Win64 COFF 与事件链路已单测验证，真实物理桌面中文输入法候选框视觉定位待真机人工交互验收）。
- **150% DPI 左栏 `...` 省略号与无 `.git` 脚本修复**：
  - `truncate_utf8_cols_with_ellipsis` 按可视宽（100% 64 列 / 125% 51 列显全称，150% 36 列省略号截断、右栏详情始终显完整标题）；`tools/build_win_starter.ps1` 改为 PowerShell SHA-256 字节还原校验且仅在 `Test-Path ".git"` 时调用 `git diff`。

#### 2. [`zil-lang/zui#17`](https://github.com/zil-lang/zui/pull/17)（`7e8de7fe` · 剪贴板超限入队前拒收与 UTF-16 NUL 2 字节预算）
- `packages/zui_host/lib.zil`：`AsyncServiceHub.submit_request` 与 `fulfill` 在入队/完成前严格校验 `> 1,048,576` 字节及拷贝失败，超限直接返回 `ServiceStatus.PayloadTooLarge` 且 **`pending_count == 0`**（绝不再吞错排队空串 `""`）；合法主动空串 `""` 正常入队。
- `packages/zui_platform_win32/lib.zil` + `apps/inspector_win32_live/main.zil`：统一写读预算 `win32_clipboard_max_utf8_bytes = 1,048,576`、`win32_clipboard_max_utf16_bytes = 2,097,154`（`2 MiB` 负载 + `2 B` UTF-16 NUL）；`1,048,576` 字节 ASCII 可完整写读往返，`1,048,577` 字节在入队前拒收且模拟 OS `open_calls == 0` / `empty_calls == 0`；`old_clipboard_preserved()` 诚实区分 `EmptyClipboard` 前失败（`true`）与清空后 `SetClipboardData` 失败（`false`）；O0 & O2 **83/83 PASS** + Win64 COFF 0 `dlopen`。

#### 3. [`zil-lang/zui#22`](https://github.com/zil-lang/zui/pull/22)（`f4f34910` · 净拆独立跨平台 TS 宿主，CI ✅ 2/2 PASS）
- 从 Draft `#21` 净拆出零交叉依赖的 `packages/zui_ts_host_core`、Linux 入口 `apps/ts_native_host`（6/6 PASS）、Windows 入口 `apps/ts_native_host_win`（仅 `kernel32.dll` `GetStdHandle`/`ReadFile`/`WriteFile`，0 `dlopen`/0 POSIX，留 1 行字体注入点待 `#20` 合入后接 GDI32）及含 `ENOTEMPTY` 重试修复的 `tools/ts_dual_target/*`（Real Chrome 158 11/11 PASS）。
