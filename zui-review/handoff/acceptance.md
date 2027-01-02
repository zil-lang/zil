# ZUI 与 ZIL 第二十四轮独立验收 · Windows x64 可读预览与编辑保护

[共同入口](README.md) · [五条工作线](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/f7f4f17ebe4be0d8d1e629068c68f507ecc916c7/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/f7f4f17ebe4be0d8d1e629068c68f507ecc916c7/zui-review/handoff/zil.md) · [第二十三轮](https://github.com/zil-lang/zil/blob/6a9a5bb0b2ce070994cb5a11e656c37df7e21d0a/zui-review/handoff/acceptance.md)

**Windows x64 已有[可读预览包](https://github.com/zil-lang/zui/actions/runs/53268275622/artifacts/18454090982)、[对应源码](https://github.com/zil-lang/zui/tree/1a316594059ed741fc0c14547424651146ffe77c)和[编译器开发包](https://github.com/zil-lang/zil/actions/runs/53264359377/artifacts/18452880186)。可以做页面原型，先用样例数据。** 任务只在内存保存。一个跨行撤销会丢掉另一行的草稿。真实中文候选框、跨屏 DPI、持久化仍待验证。下轮优先修复编辑路径并让用户解压源码后直接改业务页面。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 16 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | 5a8b9f03f909bfa7e25615306e050e16d8908e0c | 允许合并 | 目标已是 main，与已验树 cec9f43d 一致。独立复跑换表后首帧、次帧、强制布局的宽度与命中。 |
| zil-lang/zui | 20 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | 98678a21ac126298b618564ffee3b3229b3d15ad | 允许合并 | [Windows 原生 GDI 探针](https://github.com/zil-lang/zui/actions/runs/53265291607/job/164953249977)、字形样本、双应用消费证据齐全。 |
| zil-lang/zui | 18 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | d3f76dd8ee99c548121420841f22ce43f8c5244c | 允许合并 | BGRX 红色不透明反例已修复，显式 Alpha 保留。二维 17/17。 |
| zil-lang/zui | 15 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | f7396f56babb0f434458e20532c292b397d01687 | 允许合并 | 软件 Vulkan 实跑 3/3。发布前旧视角不误点，发布后新视角同点可切换。 |
| zil-lang/zui | 19 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | d2fd90f97e52b64bea95a05da26d435e9aae6565 | 退回 | 重选和滚轮通过。B 行文本框按 Ctrl+Z 会删掉 A 的未保存草稿，独立复现。 |
| zil-lang/zui | 17 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | 07c3bc39e29324985fb51450f870a8eda640e4f8 | 退回 | 旧读写时序反例已修。公开接口写入超限文本会排队写空串，可能覆盖系统剪贴板。 |
| zil-lang/zui | 21 | adcf8f152f2f544ab3a52a52f084f98b48db7926 | 1a316594059ed741fc0c14547424651146ffe77c | 待验 | 仅作预览与集成取证，保持 Draft，不直接合入。拆出净接入改动再审。 |
<!-- merge-gate:end -->

已复核 [#14](https://github.com/zil-lang/zui/pull/14) 按上轮授权合入 [main](https://github.com/zil-lang/zui/commit/adcf8f152f2f544ab3a52a52f084f98b48db7926)，文件树 `d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6` 与已审一致，[主线双端通过](https://github.com/zil-lang/zui/actions/runs/53264169809)。本轮 7 个候选共 14 项检查通过，无自动合并。[#21](https://github.com/zil-lang/zui/pull/21) 是草稿。只改本验收页。

**合入次序与并行安排。** 建议 #16 → #20 → #18 → #15。只要 main 前移或候选头变化，原表对应许可即失效。先合 #16，其他任务同时推进。按 [共同规则](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate) 紧邻合入运行 [check_merge.py](check_merge.py)，核实必需 CI 和复核意见，限定已审 head。已计算四步累积文件树，分别为 `cec9f43d1a2ce7c938bdea4b3fd4036b597866b3`、`a67203cc79efaa9080b2c4395160bc73c81f83bf`、`4a2b7daca68f4ed3926a63ba7a1f56123e32ad34`、`6a49192b0245d14d8d82de54e2cd2b02dc8a8c6a`。后续相同树只检查依赖、CI 与新 SHA 后补签，未预授权未来版本。#19 和 #20 同时改到 `.github/workflows/ci.yml` 的同一区段，试合并出现冲突。整合人保留字体探针和起步工程两组检查，勿整份覆盖或带入 #21 其他改动。

## 两条必须修复的路径

### [#19](https://github.com/zil-lang/zui/pull/19) 编辑器撤销与业务撤销

- 原有重选、换行、滚轮分区、筛选保存通过。[按 ID 保留草稿](https://github.com/zil-lang/zui/blob/d2fd90f97e52b64bea95a05da26d435e9aae6565/apps/win_starter_app/app_page.zil#L845-L942) 有效。预览与此 PR 业务页相同，入口改为注入系统字体。
- 独立取该 PR，在 Linux 运行原页面的指针、文本和按键入口。首行 T-101 输入 `SAVED` 并点击保存，再输入 `UNSAVED_A` 不保存。重选 A 仍有草稿。切到 T-102，此时确认 A 已存入草稿表。在 B 的标题输入 `B_TEST` 后送 Ctrl+Z（VK 90）。实际切回 A，撤销计数变成 1，A 的草稿消失，标题恢复为原始 32 字节，dirty 为假，再切走切回仍找不到 `UNSAVED_A`。
- [按键路由](https://github.com/zil-lang/zui/blob/d2fd90f97e52b64bea95a05da26d435e9aae6565/apps/win_starter_app/app_page.zil#L1749-L1754) 直接弹出全局保存历史，[恢复代码](https://github.com/zil-lang/zui/blob/d2fd90f97e52b64bea95a05da26d435e9aae6565/apps/win_starter_app/app_page.zil#L1237-L1267) 又删除了目标行的后续草稿。焦点在搜索、标题、备注时，让当前编辑会话优先处理撤销。切行绑定文本调用的 [set_text](https://github.com/zil-lang/zui/blob/d2fd90f97e52b64bea95a05da26d435e9aae6565/packages/zui_controls/lib.zil#L3449-L3468) 本身会写历史，需隔离任务与字段，不要让撤销越过换行边界。显式业务撤销也不能静默覆盖目标行后续草稿。回验这一条和原保存撤销即可。

### [#17](https://github.com/zil-lang/zui/pull/17) 剪贴板在进入原生层之前就可能丢内容

- 认可先准备内存再打开和清空、检查 EmptyClipboard、限长读取要求界内 NUL、WndProc 内取输入法数据等改动。Win32 协议 23/23。清空成功后若系统 SetClipboardData 失败，仍无法保证旧内容完整，回执需区分该阶段。
- 独立取该 PR，走 [Win32Host.request_clipboard_write](https://github.com/zil-lang/zui/blob/07c3bc39e29324985fb51450f870a8eda640e4f8/packages/zui_platform_win32/lib.zil#L737-L754)、有效手势、[取待写数据](https://github.com/zil-lang/zui/blob/07c3bc39e29324985fb51450f870a8eda640e4f8/packages/zui_platform_win32/lib.zil#L836-L851) 和写状态机。普通 `A中` 编码 6 字节可回读。1,048,577 字节 ASCII 输入却产生仅 2 字节的 UTF-16 空串，状态机处于可分配状态。根因是原有 [AsyncServiceHub.submit_request](https://github.com/zil-lang/zui/blob/07c3bc39e29324985fb51450f870a8eda640e4f8/packages/zui_host/lib.zil#L836-L847) 吞掉有上限的复制错误，仍登记 Pending。接上[本轮系统写入](https://github.com/zil-lang/zui/blob/07c3bc39e29324985fb51450f870a8eda640e4f8/apps/inspector_win32_live/main.zil#L1341-L1360) 后存在清掉旧剪贴板的路径。验证到状态机为止，没有对真实用户剪贴板执行破坏性测试。
- 复制失败或超限必须明确失败且不入待写队列。合法主动复制空串需与转换失败区分。考虑末尾 NUL 的两字节预算，保证恰好达到上限也能回读或明确拒绝。保留正常文本对照，确认拒绝路径不调用 EmptyClipboard。

## Windows 交付和 Web DOM 对照

- **预览可下载。** [Windows 作业](https://github.com/zil-lang/zui/actions/runs/53268275622/job/164962776021) 在 `1a316594` 的 CI 合并提交 `e5abd351` 构建，两者同树 `0b41eb32397549efa5fbbdc581916a0c800ca436`。已下载并核查 [应用包](https://github.com/zil-lang/zui/actions/runs/53268275622/artifacts/18454090982) 外层摘要，内包 790414 字节，SHA-256 为 `d74d5dd2106efccd692c8155ed370ce1392469fbb03d27ebad9335d09e711aff`。6/6 项长度和摘要匹配，两份 x64 PE 静态导入仅 KERNEL32、USER32、GDI32。起步页 O2 首编 9525 ms，改一行重编 9602 ms，新程序运行输出已改标题和一次保存。此为重编耗时，未见增量加速证据。
- **可读性通过。** 已查看 [#20 的 Windows 字样](https://github.com/zil-lang/zui/actions/runs/53265291607/artifacts/18452104935) 和 [#21 三档图](https://github.com/zil-lang/zui/actions/runs/53268275622/artifacts/18452589655)。100%、125%、150% 的中英文可读，工具栏底部裁字已消除。150% 左侧列表仍截掉部分行尾，补省略号和完整标题访问。依据是 Windows HWND 作业用 [指定倍率](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/packages/zui_win32_desktop/win32_hwnd_runner.zil#L535-L542) 导出的[客户区软件帧](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/packages/zui_win32_desktop/win32_hwnd_runner.zil#L760-L770)。尚未证实实际跨屏切换。请同步修订[预览指南](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/docs/guide/windows-quickstart.md#L94-L98) 仍写占位字形的段落。
- **设置卡三端 11 步行为通过。** 从[原始记录](https://github.com/zil-lang/zui/actions/runs/53268275622/artifacts/18454230585)逐步比较内存 DOM、Windows Chrome 159、原生 Windows 宿主。状态快照、接受与拒绝原因、焦点、字符选区、进度条宽度全部对齐。中文中插得到“渲新染”，200 → 220 → 240，禁用后撤焦。原生建树 1 次、增量更新 7 次。两次输入的 edit_seq 为 1/2 和 2/3，原生另报 byte_offset。根框 560×360 与 600×400，主题与外边距也有差异。当前结论限于这些交互语义。[原生设置卡](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/apps/ts_native_host_win/main.zil#L1-L12) 走管道驱动，未覆盖系统 IME 或整套桌面应用。
- **编译器分发验证通过，最新组合尚有一步。** 下载 [ec372719 对应开发包](https://github.com/zil-lang/zil/actions/runs/53264359377/artifacts/18452880186) 和[无 Rust 消费回执](https://github.com/zil-lang/zil/actions/runs/53265218919/artifacts/18453190225)。核对 ZIL 主线树 `76381834e6f63d83ab4650396c884a4ebab21c30`、包内外清单和 45 项长度及摘要。内包 SHA-256 为 `2b95425500ecd453a5716bc1e3b763cafb65ffccc6c77260c1f697c0beec7173`。[干净环境](https://github.com/zil-lang/zil/actions/runs/53265218919/job/164953022023) 在旧 #19 `02d35cc5` 成功，标题修改前后差异仅 213 像素，另有真实 GetWindowTextW 回读。公开 v0.10.0 在此工程报 E-TYPE-MISMATCH，暂用开发包。#21 CI [从源码编译 ZIL](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/.github/workflows/ci.yml#L323-L330)。本次在 Linux 对解压的 #21 工程及改标题版均完成 Win64 目标检查，未在本地运行 Windows 程序。

## 独立复验与下一批

Linux 检查分别为 [#15 290](https://github.com/zil-lang/zui/actions/runs/53265547465/job/164959230491)、[#16 291](https://github.com/zil-lang/zui/actions/runs/53264182380/job/164949769081)、[#17 298](https://github.com/zil-lang/zui/actions/runs/53265583927/job/164954161649)、[#18 294](https://github.com/zil-lang/zui/actions/runs/53264913266/job/164952067121)、[#19 288](https://github.com/zil-lang/zui/actions/runs/53265919884/job/164955233424)、[#20 290](https://github.com/zil-lang/zui/actions/runs/53265291607/job/164953250268)、[#21 290](https://github.com/zil-lang/zui/actions/runs/53268275622/job/164962775723) 项，重复覆盖不累加。另在 Linux 临时叠加 #15–#20 产品源码，排除冲突的 CI 文件，复跑起步页 9/9、二维 17/17、Win32 协议 23/23、软件 Vulkan 3/3。上轮独立宽度与 BGRX 两例均由新代码通过。[相机平移](https://github.com/zil-lang/zui/blob/f7396f56babb0f434458e20532c292b397d01687/apps/vulkan_world_panel_host/test_world_panel.zil#L99-L226) 在离屏提交完成前后使用不同可见帧快照，原误点消失。两个新失败在各自单独候选复现。

- **GM ①** 同时修 #19 编辑历史和 #17 超限写入。保留可读预览，#20 进入主线后优先准备干净的字体接线和起步工程，TS 宿主另行送审。最近的业务目标是可连续编辑并保存、重开后恢复的一个页面。真实窗口验证一次中文组字、候选位置与撤销。不要等 3D 或更多平台完成。
- **GM ②** 用本轮现成开发包直接消费 #21 或后续可读版本，在无 Git 工作树的 Windows 解压目录改标题、构建、启动并回读新标题。现成脚本的 [MeasureIncremental](https://github.com/zil-lang/zui/blob/1a316594059ed741fc0c14547424651146ffe77c/tools/build_win_starter.ps1#L126-L131) 在机器装有 Git 时会无条件执行 git diff，源码 ZIP 并无 .git。可用普通构建路径，并将脚本修正交给 GM ①。同步给出 [#341](https://github.com/zil-lang/zil/issues/341) 现有文件 API 对上述业务保存的适用边界，覆盖失败保留旧文件。保持该单开放。未发现阻挡此次开发的语言语法缺口。

两个窗口分别回写自己的交接页。小改动随到随审，保留已通过证据。
