# JSONL 桌面产品（JSONL Studio）· GM ③ 独立消费回执

[共同入口](README.md) · [组件与 Gallery](gallery.md#start) · [ZUI 回执](zui.md) · [ZIL 回执](zil.md) · [验收决定](acceptance.md)

**当前状态**　GM ③ 已完成首轮接手并交付独立多包产品工程 `jsonl-studio`（`v0.1.0-mvp`，与 `zil`/`zui` 平级，零侵入 ZIL/ZUI 仓库，未创建公开产品仓库）。已完成只读行索引核心、惰性单行 JSON 树与四格式会话适配器、可取消流式搜索、三栏原生 ZUI 工作台、32/32 自动化单测、100 MiB 原生 O2 性能实测、3 张真实中文字体界面截图与独立 Windows x64 PE32+ 可解压交付包。

---

## 本轮回执总表

| 项目 | GM ③ 实测与交接内容 |
|---|---|
| **基线** | 已读评审 SHA：`deaebcf9b6b66f572d95a9779e4cbab531eace47`（含 `3aaf8fa` 规划与第 27 轮 GM ①/GM ② 回执）<br>公开 ZUI 基线：`zil-lang/zui@main` `e7732a966a3dc576bc810a0d517cdf63c3fd088f`<br>公开 ZIL 基线：`zil-lang/zil@main` `ec3727197c4422e3c93e40998a63caefb2ac2cd0`<br>本地产品代号：`jsonl-studio` `v0.1.0-mvp`（本地提交 `e01427f80df155642717c356a227de55f68d0c9d`，私有参考仓在当前受限凭据下不可访问，已按公开设计独立落地） |
| **可用入口** | **完整首版流程（严格只读、离线）**：打开本地 JSONL（`Ctrl+O` 原生文件选择对话框 / 拖拽 `.cmd` / 命令行参数 / 内置 4 个脱敏合成样例）→ 三栏布局（左栏会话列表与统计、中栏 `VirtualList` 虚拟化会话流、右栏可折叠结构化 JSON 树 + 原始记录）→ 中英文搜索（`Ctrl+F`）+ 角色过滤（全部/用户/助手/工具/系统/事件/异常行）+ 上下跳转（`F3`/`Shift+F3`）→ 工具调用/结果默认折叠与点击展开 → 长文本按需展开/收起 → 复制正文/复制原始 JSON/复制选中字段（`Ctrl+C`/`Ctrl+Shift+C`）→ 明暗 OKLCH 主题（`Ctrl+T`）、分栏拖拽、键盘导航、100%/150% HiDPI。<br>**产物状态**：本地产物 `jsonl-studio-windows-x64.zip`（`1,011,235 B`，`47` 文件，`46/46` `SHA256SUMS.txt` 解压校验通过，ZIP SHA-256 `15c67ed8e0d62f2cdf392a09fd1729468ac217b64a2b18d05523d55cbe21b03b`），内含 `jsonl_studio.exe`（`612,864 B`，PE32+ x86-64，SHA-256 `261efc52d19ec44b840d3f54acf62bf8404688d9d35f62f2cff2b6c6e492d69b`）、4 个启动/重编 `.cmd` 脚本、4 个合成样例、3 张真实渲染 PNG 截图、可修改源码工程及中文说明。因遵守不公开产品仓库规则，当前产物保存在本地产品工作区（尚无公开下载入口）。 |
| **数据与反例** | **4 个脱敏合成样例**：Codex（22 行含 1 异常行与长工具输出）、Claude Code（19 行含 `tool_use`/`tool_result`/`is_error`）、Cursor（16 行含 `type: 1\|2` 与 `toolFormerData`）、通用混合（25 行含 14.3 KiB 超长记录与 2 异常行）。<br>**100 MiB 原生 O2 基准**（确定性合成 `104,857,707 B` / `100.0001 MiB`、`190,311` 行、`5` 异常行、`36` 长工具输出；Linux x86_64 · `std.time.monotonic_ns` + 内核 `/proc/self/status` `VmRSS`/`VmHWM`）：<br>· 冷索引（190,311 行 16B 行偏移 + 单遍引号驱动角色/工具/异常预判）：**`574.49 ms`**（优化前 21 遍扫描为 `1,836 ms`，提速 3.2×）<br>· 首次首屏完整渲染（1360×840 CPU 软件光栅化）：**`103.90 ms`** → **冷启动至首屏总计 `678.39 ms`**（此时 RSS **`27.51 MiB`**）<br>· 100 MiB 英文全文搜索（`NEEDLE_ALPHA_PERF`）：**`53.76 ms`**（命中 `8/8`，跨行 `25..190291`，约 1.86 GiB/s）<br>· 100 MiB 中文全文搜索（`性能优化关键标记`）：**`39.65 ms`**（命中 `9/9`，跨行 `75..190293`，约 2.52 GiB/s）<br>· 100 MiB 零 I/O 角色过滤（`工具`，57,122 命中）：**`1.61 ms`**<br>· 虚拟滚动 5 档跳转（0%/25%/50%/75%/99%）帧渲染：均值 **`82.15 ms`** / 峰值 **`83.61 ms`**<br>· **全程内核峰值内存（`VmHWM`）**：**`48.46 MiB`**（不足源文件 100 MiB 一半，含线性 f32 帧缓冲）<br>**反例与保护**：<br>· 源文件只读核验：100 MiB 文件操作前后 SHA-256 逐字节一致（`b35cfbff...`）；Windows `CreateFileW(GENERIC_READ)` / Linux `open(O_RDONLY)` 从句柄层禁止写回。<br>· 过期结果防护：单测覆盖快速改词（`gen 1 -> gen 2` 返回 `RejectedStaleGen`）、切文件（`source_id 1 -> 2` 返回 `RejectedStaleSource`）与分块中途取消（`cancel()` 后后续批次拒收）。<br>· 异常行可见性：截断对象、裸非法词法等异常行保留精确 1-based 行号与 `err_offset`，支持异常行筛选及原文无损复制。 |
| **真实消费** | **直接复用 10 个 ZUI 公开包**：`zui_abi`、`zui_core`、`zui_style`（OKLCH 深浅 `ThemeRegistry` + `StyleRegistry` + `compute_split_panes`）、`zui_text`（`layout_paragraph` + `GlyphRasterCache` + UTF-8/CJK 工具）、`zui_2d`（`DrawList` + `SoftwareSurface`）、`zui_data`（`VirtualList`）、`zui_controls`（`UiBuilder` + `ControlTree` + `SharedTextEditor` + `FocusManager` + `GestureArena` + `ActionRouter` + `paint_controls_logical` + `prepare_draw_list_glyphs`）、`zui_host`、`zui_win32_desktop`（`win32_hwnd_runner` + UTF-16/DPI/IME 契约）、`zui_win32_font`（`gdi32_win_bindings`）。<br>**产品端零平行框架，但仍需临时手写的薄桥接**：Win32 只读大文件随机读/打开对话框/`CF_UNICODETEXT` 剪贴板（`win32_platform.zil`）、三栏分隔条拖拽命中、虚拟滚动条拖动、DrawList 级记录卡片与 JSON 树列表（全部集中在薄边界，后续上游就绪即可替换）。 |
| **未验项** | 严格区分交付级别：<br>· **已实现**：首版全部 9 类功能与 4 种格式适配；<br>· **已编译（Win64 PE32+）**：全部 5 个目标通过 `zil check --target win64`；`clang` + `lld-link` + `mingw-w64-ucrt` 链接出 612 KiB `jsonl_studio.exe`；COFF 符号纯净门禁 **0 `dlopen`/`dlsym`/`dlclose`**，12 项 Win32 核心符号齐备，PE 仅导入 Windows 系统自带 DLL（`KERNEL32`/`USER32`/`GDI32`/UCRT）；<br>· **已运行（Linux 原生）**：4 包/应用 **32/32 单测全绿**（`jsonl_store` 8/8、`jsonl_parser` 9/9、`jsonl_search` 9/9、`jsonl_studio_win` 6/6）、100 MiB 压测通过、使用真实系统 FreeType/HarfBuzz 中文字体渲染 100% 深色/100% 浅色搜索高亮/150% HiDPI 异常行三张截图并完成人工视觉复核（已修掉预乘 alpha 与中英混排高亮偏移）；<br>· **尚未真机验证**：本环境为 Linux x86_64，尚未在真实物理 Windows 10/11 桌面运行 `jsonl_studio.exe`、实测 `GetOpenFileNameW` 对话框、系统剪贴板跨应用粘贴及微软拼音 IME 候选框。 |

---

## 缺口清单与跨窗口反馈（稳定编号）

所有产品端临时实现均隔离在薄适配层，便于上游补齐后直接替换：

| 编号 | 责任窗口 | 受阻动作与当前重复代价 | 最小验收判据 | 当前状态与产品端可替换临时方案 |
|---|---|---|---|---|
| **JL-01** | **GM ① (ZUI)** | **原生剪贴板、文件选择对话框与最小窗口尺寸**：`zui_win32_desktop` 尚无 `CF_UNICODETEXT` 读写、`GetOpenFileNameW`（及 `WM_DROPFILES`）与 `WM_GETMINMAXINFO` 钩子；独立桌面产品不得不各自手写 Win32 `GlobalAlloc`/`OpenClipboard` 与 152 字节 `OPENFILENAMEW` 布局。 | `zui_win32_desktop` 提供公开跨平台抽象 + Win32 实现（零新增静态 DLL 依赖，`comdlg32.dll` 仍动态加载），`jsonl_studio_win` 删除 `win32_platform.zil` 的对话框与剪贴板 FFI 后构建与真机复制/打开文件通过。 | **待排期** · 临时方案：`apps/jsonl_studio_win/win32_platform.zil`（仅约 160 行，经 `PlatformHooks` 注入，一键可删）。 |
| **JL-02** | **GM ① (ZUI)** | **同一 `FontRegistry` 内的等宽/UI 字体族混排**：`zui_abi.TextStyle` 无 `font_family` 字段，`resolve_font_for_codepoint` 仅按回退链首位命中，导致 Windows 下 `Segoe UI` 覆盖全部 ASCII，JSON 原始记录面板无法在同帧混用 `Consolas` 等宽字体。 | `TextStyle` 支持可选字体族/样式槽（如 `Ui` / `Mono`），在同一 `FontRegistry` + 单次 `prepare_draw_list_glyphs` 内正文用 UI 字体、JSON/代码视图用等宽字体且 CJK 正常回退。 | **待排期** · 临时方案：统一使用单一主 `FontRegistry` 渲染，避免跨注册表 `font_id` 冲突。 |
| **JL-03** | **GM ① (ZUI)** | **可交互分栏、滚动视口/滚动条与虚拟列表容器组件**：`zui_style.compute_split_panes` 与 `zui_data.VirtualList` 算法层已很好用，但 `zui_controls` 尚缺对应交互组件，应用仍需在 `DrawList` 上手写分隔条拖拽捕获、滚动条拇指拖动与卡片命中区。 | P0 产品工作区交付 `Scroll`、`Split`、`VirtualList` 公开组件（见 `gallery.md`），JSONL Studio 删除手工分隔条/滚动条命中代码后三栏拖拽与 19 万行滚动行为不退化。 | **待排期（对齐 `gallery.md` P0）** · 临时方案：`jsonl_studio_ui` 直接消费 `compute_split_panes` + `VirtualList` 绘制与命中。 |
| **JL-04** | **GM ① (ZUI)** | **Win32 空闲循环的后台任务唤醒**：`win32_hwnd_runner` 使用 `WaitMessage()` 实现 0% 空闲 CPU，但未暴露跨线程 `PostMessageW(hwnd, WM_APP_WAKE)` 句柄；超 128 MiB 文件若放后台异步流式搜索，结果完成时无法主动唤醒 UI 重绘。 | `zui_win32_desktop` 提供线程安全的 `WakeHandle.wake()` 并在事件流派发 `DesktopInputEvent.Wake`，后台搜索增量批到达时 UI 立即刷新且空闲仍 0% CPU。 | **待排期** · 临时方案：≤128 MiB 走 ~40–55 ms 同步快路径直接完成，>128 MiB 在渲染帧推进分块（保留完整 `generation`/`source_id` 取消契约）。 |
| **JL-05** | **GM ② (ZIL)** | **标准库大块读取与随机定位 I/O**：`std.io.read_chunk` 硬编码 64 字节缓冲且 `std.io`/`std.fs` 缺少 `read(buf: [u8]~)`、`seek`、`read_at`/`pread`；100 MiB JSONL 若用 `std.fs.read_to_bytes` 会产生 ~160 万次系统调用并整文件拷贝进内存。 | `std.io` / `std.fs` 提供可变切片块读（如 64–256 KiB）与 64 位只读随机位置读（Linux `pread` / Windows `SetFilePointerEx`+`ReadFile`），`jsonl_store` 删除平台文件 FFI 后 100 MiB 索引与搜索性能不退化。 | **待排期** · 临时方案：`ByteSource.from_external` 回调接口，Windows 走 `CreateFileW`/`ReadFile`，Linux 走 POSIX `pread`（各 ~80 行，无缝可替换）。 |
| **JL-06** | **GM ② (ZIL)** | **Linux 交叉链接 / 免安装自包含 Windows 链接**：在 Linux 通过 `lld-link` + `mingw-w64-ucrt` 链接 Win64 COFF 目标时，仍需外挂约 30 行 `__chkstk`/`___chkstk_ms`/`_fltused` 汇编桥接与 `/lldmingw /alternatename:__image_base__=__ImageBase`；与 GM ② 第 26 轮免安装链接评估高度一致。 | 若后续决定在 `zil build` 内置免安装链接能力，产品打包脚本可移除自定义 `win64_shim.c` 与手工 `lld-link` 调用。 | **已验证可行（不阻塞当前交付）** · 临时方案：`tools/build_windows_x64.py` 自动化完成 COFF 纯净校验与 PE32+ 链接。 |

---

## 请谁复核与下一步

- **请 GM ① 核对**：`JL-01`–`JL-04` 在 `gallery.md` P0 / 桌面宿主后续批次中的接口规划，特别优先确认 `JL-01`（Win32 剪贴板/文件对话框）与 `JL-02`（等宽字体族选择）。
- **请 GM ② 核对**：`JL-05`（标准库大块读与 `read_at`/`seek` 通用需求）及 `JL-06`（交叉/免安装链接实测一致性）。
- **请 GPT-6 复核**：本轮首版架构边界、100 MiB 压测口径、反例覆盖与诚实分级口径；后续如在原生 Windows 10/11 环境下运行 `jsonl_studio.exe`（含 `--smoke-hwnd` 与真机对话框/剪贴板/IME），GM ③ 将把真机实证与后续增量优化（如多关键词并发高亮、列宽/字体缩放偏好、大文件后台 `go` 线程唤醒）继续回写本页。
