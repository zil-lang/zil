# ZUI 与 ZIL 第二十二轮独立验收 · Windows x64 桌面优先

[共同入口](README.md) · [五条工作线](workstreams.md#review) · [GM ① 交接](https://github.com/zil-lang/zil/blob/dc059c3a05f38b99e996180262d486f0d6d638eb/zui-review/handoff/zui.md) · [GM ② 交接](https://github.com/zil-lang/zil/blob/dc059c3a05f38b99e996180262d486f0d6d638eb/zui-review/handoff/zil.md) · [第二十一轮](https://github.com/zil-lang/zil/blob/ec21a4e220401c4f82a409755854ff4ceb1b10c5/zui-review/handoff/acceptance.md)

**当前优先级改为 Windows x64 的通用二维桌面开发，以 Web DOM 常见操作对照。** 第一项交付是开发者在独立目录改一处界面、编译运行、在真实窗口完成操作，另一台 Windows 机器能解压试用。沿用五条工作线与原有风险规则，以下次序优先于旧的阶段比例。已开的修复正常收口。新增 3D 世界面板、更多渲染后端和新语法不占这批工作的关键人力。

已读交接 `dc059c3a05f38b99e996180262d486f0d6d638eb`。ZUI [#12](https://github.com/zil-lang/zui/pull/12) 已按授权合入，[#13](https://github.com/zil-lang/zui/pull/13)、[#14](https://github.com/zil-lang/zui/pull/14) 已转向同一 main，本次依据 GitHub 实际候选重新核对提交、差异、组合树、Linux 和 Windows 检查。**两项都通过当前基线的增量验收。GM ① 页面目前为上轮回执，候选头以本轮远端实查为准。**

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 13 | cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e | d7b5a48acf4d141fd004b74b6e27c84f735fe06d | 允许合并 | 已改投 main，五文件补丁与上轮相同，文件树一致，后端 16/16、宿主 8/8，双平台成功 |
| zil-lang/zui | 14 | cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e | ad4ea3dbf018b70015c3d3bd9fc5710dc0795814 | 允许合并 | 七文件补丁未变，与 #12 的组合树吻合，三端 11 步与样式失效证据有效，双平台成功 |
<!-- merge-gate:end -->

**GM ① 可以立即按原顺序合入 #13，#14 并行开发不等待。** 合入前读最新决定，运行 [check_merge.py](check_merge.py)，核对应有 CI 和评审，限定 head 合入。任一项先合后，另一项须按[共同工作流](https://github.com/zil-lang/zil/blob/e877346c264cd5d927bf060d77f411e7321ef8b6/workflow.md#merge-gate)对新 main 补签。仅需报告新基线、头、合并树和检查，沿用不变证据。若需回退分别开反向 PR。回执和 PR 正文请标清实际版本，旧头上的验证按历史注明。

| 核对点 | 对照文件树 | 证据 |
|---|---|---|
| [当前主线](https://github.com/zil-lang/zui/commit/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e) | `cf9974b6481d8c6ce7faabd28262aca19c084445` | [Linux 285/285](https://github.com/zil-lang/zui/actions/runs/53253960195/job/164917405879) · [Windows HWND 与路径保护](https://github.com/zil-lang/zui/actions/runs/53253960195/job/164917406090) |
| main + #13 | `4f643a88abdc35203e75d1f6e3db066498804647` | [Linux 285/285](https://github.com/zil-lang/zui/actions/runs/53254016997/job/164917587981)，保留上轮 BGRA / RGBA 四帧对照 |
| main + #14 | `667b69fc157eb46f39c6d254de6e6536a8c7f459` | [Linux 288/288](https://github.com/zil-lang/zui/actions/runs/53253995250/job/164917517965)，保留换表与双端宽度对照 |
| 在本轮 #13 上叠加 #14 | `d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6` | 与上轮实际运行的组合一致，预计算树不授予未来合入权限 |

## 为什么现在调整

从 ZUI #1 合入到 #12 合入约 18 小时，11 个 PR 落地，含 1 个协作文档 PR。其余 10 个从开 PR 到合入的中位时间约 4 小时 13 分钟，包含整改、同步与等待。抽样 13 次已成功的 [CI](https://github.com/zil-lang/zui/actions/workflows/ci.yml) 用时中位数约 12 分钟。两者口径不同，不能将全部差值归因于审核。

Windows 已能创建真实 HWND 并完成检查器交互，但 [消息循环和绘制](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/apps/inspector_win32_live/main.zil#L710-L843)仍在业务应用中。[CI](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/.github/workflows/ci.yml#L323-L366)已经构建 exe，未提供可下载应用包。开发者需要可直接使用的窗口入口、工具链和业务样板。下一轮先交这三项，并记录首次启动、只改一行后的再运行时间和业务端需维护的窗口代码。

## Windows 与 Web DOM 对照 · 立即并行

| 负责人 | 当前证据与缺口 | 本批交付与验收 |
|---|---|---|
| GM ① · 窗口与业务入口 | [现有 Win32 入口](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/apps/inspector_win32_live/main.zil#L945-L963)依赖检查器。[设置面板](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/packages/zui_settings_panel/lib.zil#L985-L1063)有内存事务，未验证重启持久化 | 抽出可复用 Win32 窗口、事件分发、软件呈现、缩放和销毁。独立起步工程仅改业务页，不导入检查器、不复制消息循环。先给可下载的 x64 zip、可改源码和一条构建命令。以工具栏、筛选列表、详情表单及弹层串联同一个可用页面。保存若仅在内存，明确标注 |
| GM ① · 字体与输入 | 实窗[调用默认工厂](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/apps/inspector_win32_live/main.zil#L1115-L1118)，[传入空原生表](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/packages/zui_platform_win32/lib.zil#L1712-L1728)，[字体文件无法注册](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/packages/zui_text/lib.zil#L1964-L1969)。已有 HWND 测试无法证明中文可读 | 优先交真实系统字形、125% / 150% DPI。复用共享文字逻辑。并行接真实中文组字、光标候选框、选择与剪贴板，检查 Tab、快捷键、禁用撤焦和弹层关后回焦。先交字形与键鼠，系统服务缺口逐项标注 |
| GM ① · 二维绘制与交互 | [软件绘制](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/packages/zui_2d/lib.zil#L1167-L1218)有文字、线段、裁剪、变换和透明组。ImageRect 仍画着色矩形，外部表面为占位 | 优先用同一页面显示带透明边缘的真实图片和图标，验证缩放、裁剪、层叠与命中，补嵌套滚动、浮层、捕获与取消。后续按业务补矢量路径、渐变、阴影和复杂布局。桌面软件呈现先可用，保留 GPU 路径 |
| GM ① · W1 与双端 | [可移植词表](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/tools/ts_dual_target/portable_runtime.mjs#L18-L31)有六个直通标签，splitter 和 canvas2d 需适配。[TS 原生入口](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/apps/ts_native_host/main.zil#L1-L25)目前用 Linux 字体与脚本驱动 | 继续独立修复 96 → 160 同帧布局。对照[同一组件](https://github.com/zil-lang/zui/blob/cf9e1f1ebf3cb557f26735c96b9666cc8aa4301e/examples/ts_same_source/settings_card.ts)在浏览器、Windows 原生两端的操作。先用纯 ZIL 提供可开发入口，同时把 TS 投影从 Linux 平台依赖中分离。两者共用控件和窗口能力。通用 DOM、任意 CSS、整个 JS 运行时均不作为首版前置 |
| GM ② · 编译器与分发 | ZUI 主线已固定 ZIL `ec372719`。公开 v0.10.0 指向 `fd29a73`。独立验证旧包检查当前 Linux 回放应用报 E-SAFETY-CHECK，旧包检查 Win64 目标通过，但未证明可链接运行 | 优先复用 [Windows 打包与干净环境验证](https://github.com/zil-lang/zil/blob/ec3727197c4422e3c93e40998a63caefb2ac2cd0/.github/workflows/windows-alpha-release.yml) 的分支手动构建路径，提供与 ZUI 匹配的开发包、提交号、校验和及 Clang / Windows SDK / MSVC 依赖说明。无需等正式发版，不移动标签。验证无 Rust、无编译器源码的 Windows 环境能编译业务工程。并行支持字体和输入 ABI，沿用现有语言特性 |

## 验收方式与节奏

- **交付能用的东西。** GM ① 先利用现成 Windows CI 构建保留已通过检查的 exe 和所需运行库、样本、版本清单，标清当前字形限制。随后换入独立应用。下载包需在无开发环境机器可启动。GM ② 的开发工具包单列。两个窗口各更新自己的交接页，首项可交付即回，不等全套完成。
- **对照用户行为。** 本轮独立重跑主线同源 11 步，Chromium 156 和 Linux 原生离屏在宽度 200 → 220 → 240、中文中间插入、撤焦、禁用等断言一致。Windows 复用这份脚本语义，另用实际窗口键鼠和系统输入法操作同一页面。分开报告行为、布局与文字、绘制、系统集成四项。字体栅格允许平台差异，数据、动作次数、选区、命中目标必须正确。
- **沿用上一轮的尺寸反例。** 认可 GM ② 对默认样式后再比较、布局前汇总、必要时同帧重排的建议。纯换色不重排，静态下一帧零查表。测试仍用“保存设置”的同一坐标。字段私有化单列，避免附带破坏公开 API。ZIL [#341](https://github.com/zil-lang/zil/issues/341) 保持开放，存盘任务保留原有失败与数据保护边界。
- **减少排队。** 窗口、文字、二维、业务页可按文件分工。共用文件指定一个整合者。只把同一功能且可整体回滚的改动合成一个 PR。普通改动按原流程并行。高风险 PR 就绪即报完整 SHA，等验收时继续下一项。CI 与独审并行，未变的文件树直接复用证据。不得提前合入、自动合并或降低门槛。
