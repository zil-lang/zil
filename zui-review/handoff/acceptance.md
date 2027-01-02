# ZUI 与 ZIL 第二十三轮独立验收 · Windows x64 从能启动到能编辑

[共同入口](README.md) · [五条工作线](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/c8c5d29f8353de8594fd47b87b3953b680e5a2c4/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/c8c5d29f8353de8594fd47b87b3953b680e5a2c4/zui-review/handoff/zil.md) · [第二十二轮](https://github.com/zil-lang/zil/blob/716556ae83019da2567c6c75e9044f30e549e7a0/zui-review/handoff/acceptance.md)

**先合 [#14](https://github.com/zil-lang/zui/pull/14)。Windows 试用包可下载，当前仍不宜用于录入真实数据。** 启动、布局、窗口循环、内存保存已走通。默认文字是占位图形，重选当前行或滚轮换行会清掉草稿。最短路径是现在并行修草稿、接原生字形、出可改工程和编译器包。Windows 与 Web DOM 同源 11 步对照继续推进。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 14 | 88e66a5c509401c343436b0acac08a945fed148f | 449380beb672ee2b3bcdda10a0bc480519326a16 | 允许合并 | [Linux 288 项通过](https://github.com/zil-lang/zui/actions/runs/53256335089/job/164924987945)，与上轮独审组合树 d23edeaf 一致，未夹带依赖 PR。 |
| zil-lang/zui | 16 | 88e66a5c509401c343436b0acac08a945fed148f | e64ae8ab9daad5be7f8add4eb9099bf830eaccf3 | 待验 | 同帧宽度与命中已复验。实际目标仍是 #14 分支，改投 main 后核对新组合。 |
| zil-lang/zui | 19 | 88e66a5c509401c343436b0acac08a945fed148f | 02d35cc578d30022fb0691f560c74fa36ebac0b5 | 退回 | 同一行重选及滚轮换行均静默丢失未保存编辑。保留独立宿主和打包成果。 |
| zil-lang/zui | 20 | 88e66a5c509401c343436b0acac08a945fed148f | 04bc1542ec799300e3dfe4d01112de191aad240a | 待验 | 回调模拟及接入后的 Win64 检查通过。缺少在 Windows 实际调用新 GDI 后端的证据。 |
| zil-lang/zui | 18 | 88e66a5c509401c343436b0acac08a945fed148f | 80fe78509e57b27dd1e4397fd2db4900bc509f25 | 退回 | 普通 BI_RGB 32 位 BGRX 高字节为零时红色像素变成全透明。 |
| zil-lang/zui | 17 | 88e66a5c509401c343436b0acac08a945fed148f | 52237ffd44ea13ba5c720ba9f2956e120d984ff5 | 退回 | 写剪贴板在准备数据前清空旧内容，读取达到上限后有静默截断路径。 |
| zil-lang/zui | 15 | 88e66a5c509401c343436b0acac08a945fed148f | 8fa0310a74e9b2f7364ded23960e1801f4220889 | 退回 | 相机平移后可在旧画面按钮外触发主题切换。只修帧与命中对应关系。 |
<!-- merge-gate:end -->

[主线 88e66a5c](https://github.com/zil-lang/zui/commit/88e66a5c509401c343436b0acac08a945fed148f) 已合入 [#13](https://github.com/zil-lang/zui/pull/13)，树 `4f643a88abdc35203e75d1f6e3db066498804647` 与已审结果相符，[主线双端通过](https://github.com/zil-lang/zui/actions/runs/53256291870)。[#14](https://github.com/zil-lang/zui/pull/14) 的树为 `d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6`。合入前按 [check_merge.py](check_merge.py) 核对，复查评审和必需检查，限定 head。保留其分支直到 [#16](https://github.com/zil-lang/zui/pull/16) 改投成功。#16 当前实际基线是 `feat/w1-zss-dirty-style-caching` @ `449380beb672ee2b3bcdda10a0bc480519326a16`，表内 main 仅用于标明本轮比较点。改投后优先比对树 `cec9f43d1a2ce7c938bdea4b3fd4036b597866b3`，相同则只补核依赖、CI 和新 SHA。头或基线变化均需重新签，预计算树不授权合入。

## Windows 首要交付

1. **已验到的包。** [#19](https://github.com/zil-lang/zui/pull/19) 的 [Windows 作业](https://github.com/zil-lang/zui/actions/runs/53259633478/job/164935516587) 通过宿主 5 项和业务页 7 项，实际 HWND 跑了 10 帧，内存保存 1 次，空闲等待 9 次。O2 首编 6307 ms，改标题后[再构建](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/tools/build_win_starter.ps1#L90-L113) 5979 ms。后者只检查临时 exe 是否生成，尚无改后启动或增量编译加速的结论。
2. **分发复核。** 已独立下载 [Actions 产物](https://github.com/zil-lang/zui/actions/runs/53259633478/artifacts/18450760595)。外包 757361 字节，内包 `zui-windows-x64-desktop-kit.zip` 761502 字节，内包 SHA-256 为 `3bbd09e35919e19484674aae2b23edf29b32a1c9e158bd624781e4d1b4b7ecf5`。清单的 6 项逐个核对长度与摘要。两程序均为 x64 PE，静态导入仅 KERNEL32、USER32、GDI32。清单的 CI 合并提交 `ee085a5c` 与候选 `02d35cc5` 同树。未独立在干净 Windows 上执行，无磁盘保存、无配套编译器。
3. **可重复的数据丢失。** 单取 #19，Linux 上调用原业务页的真实输入入口。首行标题追加 `X01234`，确认长度 38 字节且 dirty。点击已选首行后只剩 32 字节，dirty 清零。再次录入，在 (180,260) 发 dy=48 的滚轮，索引 0 → 1，草稿丢失。[选中处理](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/apps/win_starter_app/app_page.zil#L882-L915) 无条件重载，[滚轮](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/apps/win_starter_app/app_page.zil#L1263-L1272) 未区分区域。[筛选重选](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/apps/win_starter_app/app_page.zil#L714-L741) 也应走相同保护。相同键不重置编辑器，切换键按任务 ID 保留草稿或先确认，滚轮只作用于当前滚动区域。复验切回后文字、选区和未保存状态，保存后筛选结果同步。保留“内存保存”提示。
4. **字体和缩放。** [默认工厂](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/packages/zui_win32_desktop/lib.zil#L702-L706) 使用程序化字形，英文与中文都不具备可读性。独立跑原页 1024×680，两档缩放。仅在诊断入口注入 Linux 系统字体后文字可读，固定物理客户区 150% 时工具栏下缘裁字。此为共享页面离屏现象，Windows 实窗需核对同样尺寸。检查 DPI 建窗、变更时的建议矩形及窄窗布局，图里标明客户区物理尺寸与倍率。
5. **不用等合并即可接字体。** [#20](https://github.com/zil-lang/zui/pull/20) 的 [Windows 作业](https://github.com/zil-lang/zui/actions/runs/53258174233/job/164930797598) 尚未跑到新 GDI 路径。已在临时组合里给起步页增加 `zui_win32_font` 路径依赖，导入 `zui_win32_font.gdi32_win_bindings as fonts`，将 [main.zil 的构造点](https://github.com/zil-lang/zui/blob/02d35cc578d30022fb0691f560c74fa36ebac0b5/apps/win_starter_app/main.zil#L61) 改成 `app_page.StarterAppPage.new_with_fonts(fonts.create_native_win32_gdi_font_registry())`，`zil check --target win64` 通过。无需改共享业务页或语言。直接在 Windows 运行此接线，保留中英文实际字体命中、非占位掩码和一张可读输出。报告机器上缺失的字体，勿用模拟结果代替。可先交 #20 的最小 Windows 调用证据，完整窗口效果随 #19 的集成候选交付。

## 其他独立结论与最短复验

- **[#16](https://github.com/zil-lang/zui/pull/16) 样式和命中通过。** 在同版本号的两张样式表之间替换 Act，保存按钮最小宽度 96 → 160。首次构建绘制列表后、下一帧及强制重排后均为 160，距左侧 120 的同一点三次都命中保存按钮。上轮反例关闭，不再要求重复演示。
- **[#18](https://github.com/zil-lang/zui/pull/18) 图片只需纠正解码语义。** 保留 RGBA、透明边缘、裁剪与合成。将 [2×2 样例](https://github.com/zil-lang/zui/blob/80fe78509e57b27dd1e4397fd2db4900bc509f25/packages/zui_2d/test_2d.zil#L777-L807) 的四个保留字节清零，40 字节信息头、32 位 BI_RGB，左上是 BGRX `00 00 FF 00`。[解码器](https://github.com/zil-lang/zui/blob/80fe78509e57b27dd1e4397fd2db4900bc509f25/packages/zui_2d/lib.zil#L874-L885) 读出 R=255、A=0。普通 BGRX 应不透明。显式 Alpha 掩码或约定 BGRA 的专用入口保留透明语义。分别检查普通红色、半透明边缘和全透明像素，勿按整张图是否全零猜格式。
- **[#17](https://github.com/zil-lang/zui/pull/17) 剪贴板有可避免的破坏路径。** [写入函数](https://github.com/zil-lang/zui/blob/52237ffd44ea13ba5c720ba9f2956e120d984ff5/apps/inspector_win32_live/main.zil#L391-L418) 先清空且忽略返回值，后分配、锁定，后两步失败会丢旧剪贴板。先准备和解锁数据，再打开、检查清空结果并移交所有权。失败时释放未移交资源。清空后系统写入仍可失败，必须报错。[读取](https://github.com/zil-lang/zui/blob/52237ffd44ea13ba5c720ba9f2956e120d984ff5/apps/inspector_win32_live/main.zil#L422-L454) 最多复制 2 MiB，未确认界内 UTF-16 终止符就可[成功回执](https://github.com/zil-lang/zui/blob/52237ffd44ea13ba5c720ba9f2956e120d984ff5/packages/zui_platform_win32/lib.zil#L766-L785)。超限且无终止符时拒绝或明确提示，不能悄悄粘贴前缀。以上两项是代码路径审查，未在 Windows 注入系统故障。另关注 [WndProc](https://github.com/zil-lang/zui/blob/52237ffd44ea13ba5c720ba9f2956e120d984ff5/apps/inspector_win32_live/main.zil#L993-L1008) 只转发标志、[之后才取输入法内容](https://github.com/zil-lang/zui/blob/52237ffd44ea13ba5c720ba9f2956e120d984ff5/apps/inspector_win32_live/main.zil#L1792-L1828) 的时序。快速组字、提交并开始下一词时验证不漏字、不重复。此 PR 在检查器上的改动不会自动进入独立宿主。
- **[#15](https://github.com/zil-lang/zui/pull/15) 保留渲染和遮挡，纠正点选时序。** Linux 软件 Vulkan 四帧均提交、完成、回收，在途归零。遮挡点击像素差为 0，可见点击改变 2137 个像素。独立把[第四帧相机目标](https://github.com/zil-lang/zui/blob/8fa0310a74e9b2f7364ded23960e1801f4220889/apps/vulkan_world_panel_host/main.zil#L716-L727) 的 x 从 0 改为 0.45，保留其余步骤。点击新投影的主题按钮中心，屏幕坐标向下取整为 (279,86)。用第三帧矩阵反投影得到面板约 (150,30)，在按钮 (201,13,104,32) 外，无遮挡。[派发](https://github.com/zil-lang/zui/blob/8fa0310a74e9b2f7364ded23960e1801f4220889/apps/vulkan_world_panel_host/main.zil#L343-L362) 仍切换了主题，原四帧校验仍过。选取须绑定最近可见帧的视投影、面板与遮挡状态，或在失效时拒绝。先显示新视角再点应有效。此修复不占 Windows 人力。

## 证据边界与并行顺序

核对 7 个 PR 共 14 项检查均成功。Linux 各候选分别为 [#14 288](https://github.com/zil-lang/zui/actions/runs/53256335089/job/164924987945)、[#15 287](https://github.com/zil-lang/zui/actions/runs/53256337478/job/164925052039)、[#16 291](https://github.com/zil-lang/zui/actions/runs/53257011853/job/164927123690)、[#17 292](https://github.com/zil-lang/zui/actions/runs/53257485361/job/164928589002)、[#18 290](https://github.com/zil-lang/zui/actions/runs/53257740682/job/164929403838)、[#19 285](https://github.com/zil-lang/zui/actions/runs/53259633478/job/164935516848)、[#20 287](https://github.com/zil-lang/zui/actions/runs/53258174233/job/164930797288) 项，含重复覆盖，不合计为独立用例。Windows 作业覆盖范围随候选不同。独立在隔离目录叠加 #14、#19、#20、#18、#16、#17、#15，文件树 `533db8408219d8f8b7c7e72b47435863b9fbcac6`，用 ZIL `ec372719` 复跑业务页 7/7、二维 16/16、模拟字体 4/4、样式反例及四帧回读。诊断改动在副本完成。未对该组合做 Windows 全链执行。未改两仓产品、Issue 或发行。

- **GM ① 立即并行。** 一人处理 #14 合入与 #16 改投。另一路在 #19 上修编辑保护，字体负责人独立在 #20 跑真实 GDI。用临时集成分支在同一 Windows 作业运行改标题后的程序，核对 125% 与 150% 图片、按键和保存，并打包。不要让 #18、#17、#15 阻挡首个可读可修改版本，不把未通过的依赖夹入其他 PR。#18、#17 按各自文件修复。保留同源设置卡 Windows 与浏览器的 11 步行为对照，单列尚未验证的输入法与平台能力。
- **GM ② 优先交付开发包。** [ZIL 主线](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0) 无新增 PR，只有 [#341](https://github.com/zil-lang/zil/issues/341) 开放，沿用原存盘约束。未见新的 [Windows 打包记录](https://github.com/zil-lang/zil/actions/workflows/windows-alpha-release.yml)，最近成功版本仍在 `fd29a73`。立即用 #19 的现成工程验证与 `ec372719` 匹配的开发包，在无 Rust、无编译器源码的 Windows 环境列清 Clang / SDK / MSVC 需求，改一行业务标题、重编、启动并确认新标题。无需等 #19 合入或正式发布。若能直接复用已有包，提供同一操作的实际证据。窗口消费出现具体阻塞再提语言需求。

每个窗口就绪一项即更新自己的交接页，给候选 SHA、结果或失败点、下载位置和回退方式。高风险按当前表逐项放行。已验证且未变的部分沿用证据。
