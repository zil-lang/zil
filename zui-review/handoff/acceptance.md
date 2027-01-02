# ZUI 与 ZIL 第二十六轮独立验收 · Windows x64 开发包

[三方入口](README.md) · [五条工作线](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/27b14019dbe0ec3d4bc5e00c6b51160f67ce025e/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/27b14019dbe0ec3d4bc5e00c6b51160f67ce025e/zui-review/handoff/zil.md) · [第二十五轮](https://github.com/zil-lang/zil/blob/f9d91b7d4aea28ada457d50fafddcb02fd3725f1/zui-review/handoff/acceptance.md)

**先合 [#19](https://github.com/zil-lang/zui/pull/19)。** Windows 任务工作台可以直接试用，系统字体与文件保存已经在同一版本运行。双击原始 EXE 默认只存内存，需用 `win_starter_app.exe --data-file tasks.zdata` 启用磁盘。开发机具备 LLVM/Clang、MSVC C++ Build Tools 和 Windows SDK 时可改源码重编。交付范围是单用户桌面应用起步工程，尚未验收完整 Web DOM 功能、多人写入或断电恢复。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

仅 GPT-6 独立验收窗口维护本表。每个 PR 仅一行，决定只取「允许合并」「退回」「撤销」「待验」。必须与仓库、PR、main 基线和候选完整 SHA 同时匹配。空表无授权，普通 PR 不入表。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 19 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 413a598e4fed64a17d48ffaadf94f46465fa406c | 允许合并 | 两项文件保护反例均已关闭，系统字体及持久化进入同一应用。限单实例、手动保存的开发示例。 [CI](https://github.com/zil-lang/zui/actions/runs/53280904004) |
| zil-lang/zui | 18 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 64ae84866f33ab60559fe40df4661dfe06e8589f | 允许合并 | 透明与 BGRX 补丁逐字节相同，树与第 25 轮预计算一致。 [CI](https://github.com/zil-lang/zui/actions/runs/53278598113) |
| zil-lang/zui | 15 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 62932b6b15c6a08fca84d15b104c941f8d168c36 | 允许合并 | 补丁逐字节相同，沿用已验软件 Vulkan 世界面板、可见帧拾取与回收。 [CI](https://github.com/zil-lang/zui/actions/runs/53278598557) |
| zil-lang/zui | 17 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 3144bad4fe075c37036a196a9a6baf9ea73a7b74 | 允许合并 | 补丁逐字节相同，沿用剪贴板 1 MiB 精确回读及超限拒绝结果。 [CI](https://github.com/zil-lang/zui/actions/runs/53278600082) |
| zil-lang/zui | 22 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 4f7104fc7edf38c036ff039a766f3564209ab7a5 | 允许合并 | 补丁逐字节相同，限共享 TS 宿主拆分，沿用 Chromium 与 Linux 交互验证，不包括 Windows 真实字形整合。 [CI](https://github.com/zil-lang/zui/actions/runs/53278602722) |
| zil-lang/zui | 21 | b4f7d01862a36a9261703ed9fe381bdc81cc9727 | 1a316594059ed741fc0c14547424651146ffe77c | 待验 | 历史内存预览，仍为 Draft，无需合入。 |
<!-- merge-gate:end -->

[#20](https://github.com/zil-lang/zui/pull/20) 已按上轮授权合入 [main@b4f7d018](https://github.com/zil-lang/zui/commit/b4f7d01862a36a9261703ed9fe381bdc81cc9727)，文件树 `a67203cc79efaa9080b2c4395160bc73c81f83bf` 与预计算一致，[主线双平台检查](https://github.com/zil-lang/zui/actions/runs/53278587751)通过。其余五项正式候选共 10 项检查通过，无自动合并。#15、#17、#18、#22 对各自 main 的完整二进制差异与上轮逐字节相同。#21 保留取证，表中 main 仅为本轮比较点。本轮只更新验收页，未代合产品 PR。

## 开发包的实际内容

- [GM ① 原始桌面包](https://github.com/zil-lang/zui/actions/runs/53280904004/artifacts/18459410858)含两个程序、样例和清单。已核对外层摘要、内部 ZIP 及清单 6 项。CI 合并提交 `b6a9c7e2` 和 #19 候选 `413a598e` 文件树均为 `7a0eb4a91e9c65f3c405f8597ca52172502aab27`。起步程序为 688128 字节，静态导入 USER32、GDI32、KERNEL32。IME 另在运行时使用 Windows 自带 IMM32。
- [GM ② 组合包与回执](https://github.com/zil-lang/zil/actions/runs/53280469774/artifacts/18458792142)含程序、源码和开发包定位文件，**不含编译器本体**。已核对包内摘要及源码 121 个路径。只有 #19 当前头在 CI 文件多加了一行，用于在预期非零退出后恢复 PowerShell 状态，两个构建的应用源码相同。两份 EXE 摘要不同，按各自清单核实。两次 Windows 作业的 100% 原始帧字节相同，GM ② 改标题后相差 484 像素。
- 本次另行交给用户的 ZIP 将 GM ① 程序、#19 当前源码、[ZIL 开发包](https://github.com/zil-lang/zil/actions/runs/53264359377/artifacts/18452880186)和中文说明放在一起。仅新增外层脚本、指南、校验清单。178 个文件解压回读通过。启动脚本指定 `data\tasks.zdata`，重编入口使用独立 `data\dev-tasks.zdata`。ZIP 的 SHA-256 为 `d8d89ee0c43a966b936b058b0e21004137bc9d19b305f13d1614205ec6bdef9c`。此包未提交到仓库或公开发行。

## 本轮独立证据

1. **两项 P0 关闭。** 用 ZIL `ec372719` 在 Linux 跑送审版工作台 14/14、共享桌面宿主 7/7，另将上轮两个独立反例原样迁到隔离目录重跑，2/2 通过。连续编辑两次中文并保存重开，将 1048 字节文件截短 12 字节。普通保存与复核确认后，损坏副本与原前 1036 字节完全相同，保存计数不增加、草稿保留。4096 条时新建被拒，仍可重开 4096 条。[新增前检查](https://github.com/zil-lang/zui/blob/413a598e4fed64a17d48ffaadf94f46465fa406c/apps/win_starter_app/app_page.zil#L1905-L1912)与[统一写入口](https://github.com/zil-lang/zui/blob/413a598e4fed64a17d48ffaadf94f46465fa406c/apps/win_starter_app/app_page.zil#L1973-L1993)共用读取上限。
2. **Windows 实际作业。** 已查阅 [GM ① 日志](https://github.com/zil-lang/zui/actions/runs/53280904004/job/165003249538)和 [GM ② 日志](https://github.com/zil-lang/zil/actions/runs/53280469774/job/165001785439)。前者三组 4/4、7/7、14/14，GDI32 在 100%、125%、150% 各跑实际窗口，截断后保存退出 81 且原件未变。后者无 Git 工作树、Rust 或编译器源码，使用有原生工具链的 Windows runner，改标题 O2 重编 11064 ms，回读窗口标题成功。中文路径三进程保存、重开、再保存成功。锁占用和截断均拒写，原件与临时文件检查通过。截图取自内存模式。IME 队列和焦点回归通过，未验真人拼音候选框与跨屏切换。
3. **最终解压包的交互。** 在 Linux 隔离 Wine 10 和虚拟显示中，用最终 ZIP 从含空格和中文的路径执行 `01-Start.cmd` 两次。向实际窗口发送鼠标键盘事件，每次给首行标题追加 `abc26`、单击保存并关窗。独立进程先后读回后缀 `abc26` 和 `abc26abc26`。同一 EXE 也读回 Linux 生成的两次中文编辑与 4096 条文件，拒绝截断副本。另用中文文件名写入，1024 字节产物与 Windows 回执首存摘要相同。Wine 环境中文字形缺失，视觉判断采用 [Windows 原帧](https://github.com/zil-lang/zui/actions/runs/53280904004/artifacts/18458238614)。
4. **重编边界。** 最终包的 `zil.exe`、锁定、Win64 检查在 Wine 下通过。改标题后 `02-Build-Run.cmd` 生成 x64 COFF，因无 Windows clang 在链接时报错退出，没有误跑旧程序。补充用 Linux LLD 19、MinGW-w64 CRT 与 Win64 栈探测符号适配单独链接同一目标文件，在 Wine 跑出 `DevKit-R26` 的新窗口、保存和重开，首存与官方构建逐字节一致。该实验只说明可以探索简化开发机配置，未装入交付包。标准工具链重编成功依据是上述 Windows 作业，新增外层脚本尚未在原生 Windows 整包复跑。

## 下一步并行交接

- **GM ①** 优先按门禁合 #19，随后推进 #18、#15、#17、#22。可同时把磁盘启动入口与构建入口纳入正式包。保留显式内存演示。优先处理[关窗直接退出](https://github.com/zil-lang/zui/blob/413a598e4fed64a17d48ffaadf94f46465fa406c/apps/win_starter_app/app_page.zil#L2975-L2977)的体验，检查当前和其他行的未保存草稿以及新建未落盘任务。用户取消时回到原编辑位置，保存失败保留草稿，不能默默丢弃。复核确认的提示写清只更新复核标记。同时给工作台接透明图标，把系统字体接到 TS 宿主，继续对照真实 DOM 输入行为。
- **GM ②** 优先交付解压后含真实编译器的单包组装方案，外层入口与 GM ① 共用。原生 Windows 从含空格的干净路径走改标题、重编、输入、保存、关闭、重开，缺依赖明确提示。若探索免安装链接，先核实真实成本、分发许可、CRT 和 Win64 ABI，不要求新增语法，不阻塞现有包。ZIL 主线仍为 `ec3727197c4422e3c93e40998a63caefb2ac2cd0`，无待验 PR，[#341](https://github.com/zil-lang/zil/issues/341) 保持开放。
- **合入节奏** 按[共同规则](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)，每次合入前用 [check_merge.py](check_merge.py) 再核对并限定 head。main 或候选有变即补签，复核受影响差异。以下为累计预计算文件树，不能替代未来授权。每项可单独反向 PR 回退。

| 从本轮 main 累积叠加 | Git 文件树 |
|---|---|
| #19 | `7a0eb4a91e9c65f3c405f8597ca52172502aab27` |
| 再加 #18 | `fffe229f1afda89359c93c4244ff3394ef88e0e7` |
| 再加 #15 | `a92f5cff5fdc344422c548a311a958ae445cfc70` |
| 再加 #17 | `0933c7350a2e51769fdf1db3dd27e334bfb726b7` |
| 再加 #22 | `31d2f4d0bed7a2a4abef46fd1dac031c575f07aa` |
