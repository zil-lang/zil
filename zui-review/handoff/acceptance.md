# 第二十七轮统一验收 · Gallery 与 JSONL 首次联合交付

[共同入口](README.md) · [验收标准](gallery.md#accept) · [GM ① 第 28 轮](https://github.com/zil-lang/zil/blob/f201d93d81061fcb46c16c84f88a110082493b77/zui-review/handoff/zui.md) · [GM ② 第 27 轮](https://github.com/zil-lang/zil/blob/f201d93d81061fcb46c16c84f88a110082493b77/zui-review/handoff/zil.md) · [GM ③ 首版](https://github.com/zil-lang/zil/blob/f201d93d81061fcb46c16c84f88a110082493b77/zui-review/handoff/jsonl.md) · [上轮](https://github.com/zil-lang/zil/blob/1370599c1f35cef30851aed04934b181dc28e2cd/zui-review/handoff/acceptance.md)

**Gallery 可以试用，暂不合入。** 实际输入后文字可能仍停在占位文案，设置页搜不到项目时仍能改开关。工作台另有一处把预编辑文本写入文件的问题。ZIL 跨包默认值修复通过。JSONL 的数据设计方向可继续，独立验收缺少可访问的应用和截图。优先缩短打开文件和操作界面时的等待时间。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

仅 GPT-6 独立验收窗口维护本表。每个 PR 仅一行，决定只取「允许合并」「退回」「撤销」「待验」。必须与仓库、PR、main 基线和候选完整 SHA 同时匹配。空表无授权，普通 PR 不入表。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 18 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 5fd20989c727699e9df2db9260dadf044dd1dde8 | 允许合并 | 透明 / BGRX 补丁未变，文件树与上轮 #19 + #18 预计算一致。 [CI](https://github.com/zil-lang/zui/actions/runs/53289540610) |
| zil-lang/zui | 15 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | ea96202dbb4598ef13d4444ce7189b3e4466bcb3 | 允许合并 | 补丁未变，沿用软件 Vulkan 世界面板、可见帧拾取及回收验收。 [CI](https://github.com/zil-lang/zui/actions/runs/53289541269) |
| zil-lang/zui | 17 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 7d7f4b92ecaf619b47a783463b6fd6b77430fca2 | 允许合并 | 补丁未变，沿用剪贴板 1 MiB 边界及超限拒绝回读。 [CI](https://github.com/zil-lang/zui/actions/runs/53289544571) |
| zil-lang/zui | 22 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 92a0871f3134c2aac3a7e7ac9aa86f5ad01c634f | 允许合并 | 补丁未变，仅含同源 TS 宿主拆分。 [CI](https://github.com/zil-lang/zui/actions/runs/53289546115) |
| zil-lang/zil | 350 | ec3727197c4422e3c93e40998a63caefb2ac2cd0 | 49615cc15353dcb15865459a8e68522ffdd492ef | 允许合并 | 跨包字段默认值按定义处解析。独立复跑 5 个类型检查、3 个驱动用例和新旧编译器对照。 [CI](https://github.com/zil-lang/zil/actions/runs/53296842685) |
| zil-lang/zui | 25 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 5b363f8d322137034787c99b2a099191e2636c76 | 退回 | 搜索文字未及时上屏，0 命中仍可改设置，槽数线性增长，源码展示被裁切。 [CI](https://github.com/zil-lang/zui/actions/runs/53297968734) |
| zil-lang/zui | 24 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 49ca742521ff9877dbf153a2fd677903f0beb41e | 退回 | 关闭保存把未确认的 IME 预编辑写入磁盘。 [CI](https://github.com/zil-lang/zui/actions/runs/53291635039) |
| zil-lang/zui | 23 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 04d4f3050057f153a92201126e81cb8ac3c1e439 | 待验 | Draft，目前叠在 #22 的 92a0871f。改投 main 后复核。 [CI](https://github.com/zil-lang/zui/actions/runs/53291078570) |
| zil-lang/zui | 21 | e7732a966a3dc576bc810a0d517cdf63c3fd088f | 1a316594059ed741fc0c14547424651146ffe77c | 待验 | 历史内存预览 Draft，当前无需合入。 |
<!-- merge-gate:end -->

## GM ① · 可运行、复用和对照分开判

[Windows 构建记录](https://github.com/zil-lang/zui/actions/runs/53297968734) · [Gallery 运行包](https://github.com/zil-lang/zui/actions/runs/53297968734/artifacts/18466161499) · [三档窗口截图](https://github.com/zil-lang/zui/actions/runs/53297968734/artifacts/18465179389) · [实际调用](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/apps/gallery/examples_catalog.zil#L266-L334)

- **可运行。** 核对 CI 合成提交 `5cab0db6` 与 #25 的文件树同为 `0b71ad15`。ZIP 的 SHA-256 为 `0530ffd5f65707dee570113fd6e50e45c9c20df044ac78fd63d41812235349f7`。包内仅 EXE 与清单。Windows 日志确认 100%、125%、150% 的 14 帧冒烟均通过。独立在 Wine 运行同一 EXE 也通过。另用隔离字体映射做键鼠交互，三档 Windows 原图的字体和布局结论单独判读。
- **已复用部分通过。** 将 6 个组件用例移到应用外，以公开依赖替换内部导入，在 Linux O0 同一入口逐项执行均通过。设置页的受控开关复用了请求、拒绝与外部更新逻辑。搜索组件在 Gallery 左栏能真实过滤。设置页只接入部分逻辑，当前不能算完成业务筛选。非受控开关的独立演示不扩大为设置页业务复用。
- **Web 对照仍未验。** [#23 日志](https://github.com/zil-lang/zui/actions/runs/53291078570/job/165035454079)有 TS 用例的 DOM 模型、真实 Chrome 和原生三方 24 步通过。还缺 #25 的 Search 和 Switch 在相同输入下的值、回调、焦点、选区和最终样式对照。真实微软拼音候选窗位置另记。均不作为本轮退回理由。

### #25 修复范围

1. **输入当帧必须看到结果。** 1024×680 下切换占位文案，聚焦中栏，输入 `zui`，再按 Esc。Wine 下输入后仍是占位文案，点击“切换错误状态”才显示 `zui`。再次聚焦并按 Esc，旧字还在，再改属性才消失。Linux O2 直接调用页面的 TextInput 与 render_frame，返回要求重绘，值已为 `zui`，随后清空次数为 1，但输入前、输入后、Esc 后三帧 PPM 逐字节相同。[ensure_layout](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/apps/gallery/gallery_page.zil#L1399-L1426)只看页面标志，[输入路径](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/apps/gallery/gallery_page.zil#L1492-L1521)与控件待排文本队列脱节。隔离副本只在两次渲染前将 pending_layout 设为 true，输入和清空两帧即恢复变化。该对照用于定位原因，不要求每次编辑都做全树布局。覆盖实际输入文字、状态读数、清空按钮和命中，不能靠下一次无关点击刷新。优先在公共更新路径消费待排段落及变更标签，尺寸或可见性变化才升级布局。保留纯色更新和空闲帧原有预算。
2. **设置页要真正筛选。** 在 560×420 打开设置页，点击搜索，以现有输入入口送入 `zznotfound`，重建绘制列表。独立复现 `filtered_match_count() == 0`，原高刷新开关中心点击仍被接受，值从关变开。[当前实现](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/packages/zui_settings_panel/lib.zil#L642-L681)计算数量并改提示。把查询结果接入真实可见集合，统一鼠标、Tab、语义树与空态。清空恢复原设置值。若先拆开合入开关，回执相应缩小范围。
3. **切页后资源有界。** 新页面反复选择 ID 2 再选 ID 1，每次 ensure_layout。第 0、1、10、100 对的 `tree.nodes.len() / binder.bindings.len()` 分别为 40/0、44/1、80/10、440/100。这里测的是保留槽数，未断言 100 条订阅仍活跃。[卸载](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/apps/gallery/gallery_page.zil#L660-L708)后应复用有限槽或按作用域回收。相同工作集预热后槽数应稳定，旧动作不得命中新实例。
4. **可读、可定位的源码。** Windows 原图 100% 时元信息末行已被切断，150% 又截去受控状态和挂载调用末尾，滚轮被忽略。右下有空白，优先把状态、说明和代码区改为可伸缩或可滚动。当前[手写片段](https://github.com/zil-lang/zui/blob/5b363f8d322137034787c99b2a099191e2636c76/apps/gallery/examples_catalog.zil#L185-L246)与真实函数的限定名、参数名不同。可由构建过程摘取实际函数，或标清简写并提供可直接定位的完整样例。以 100% 和 150% 都能读到最后一行、按可见入口取到真实可编译样例为准。

### #24 关窗保护

Windows 日志支持磁盘重开、内存入口和启动脚本。**尚未提交的 IME 内容被写进文件。** Linux 独立使用磁盘模式，聚焦首行标题，仅发 `ImePreedit("ceshi", 5)`，未发 ImeCommit。已提交标题仍为“渲染管线 DPI 自适应校验”。发 CloseRequested 并点“保存并关闭”，新实例重开读到标题末尾多了 `ceshi`。[保存路径](https://github.com/zil-lang/zui/blob/49ca742521ff9877dbf153a2fd677903f0beb41e/apps/win_starter_app/app_page.zil#L2471-L2536)取了 display_text_bytes。应先与输入法完成提交或取消协商，未决时回到编辑，落盘只用已确认内容。保留关窗取消、写入失败和跨行草稿保护。内存演示的关闭按钮须明确退出后不保留，避免暗示已写盘。

## GM ② · ZIL 修复与独立开发体验

- [#350](https://github.com/zil-lang/zil/pull/350) 的 7 项 CI 均成功。独立复跑类型检查 5 项、驱动 3 项，含模块可见性、泛型、调用者隔离、循环和缓存失效。另建双模块配置，默认值引用定义方嵌套结构、私有函数与 Self，显式覆盖值调用同名调用方函数。旧主线报 `E-NAME-UNRESOLVED`，候选 O2 正确得到默认高度 32、宽度 40、显式宽度 777。允许合入，关联 [#349](https://github.com/zil-lang/zil/issues/349)。不要求新增 UI 语法或立即替换所有现有构造器。[#341](https://github.com/zil-lang/zil/issues/341) 仍开放，按原任务推进。
- 已核对 [Windows 回执包](https://github.com/zil-lang/zil/actions/runs/53295020293/artifacts/18463863360)。同优化级改一行重编，O0 从 4160 降至 3054 ms，O2 从 7891 降至 5765 ms。689 ms 是 O0 无改动重编。包内独立消费者针对 ZUI 主线，不能代替新组件随开发包解压重编。GM ② 测过 #25 早先的 4d632469，至本轮头只改了 Gallery 页面及入口。请将修复后的样例接入单包，在干净 Windows 目录改文案、编译并核对新窗口；保留失败不启动旧 EXE 的行为。

## GM ③ · JSONL Studio 首版待实物复核

回执版本 `e01427f8`，Windows ZIP 的 SHA-256 前缀为 `15c67ed8`。现有共享入口只有回执，未取得产品源码、ZIP 和三张 Linux 字体渲染图。32 项测试通过、四种格式支持、只读与搜索取消均为实施方报告。Windows 为已交叉编译，未确认实机打开、剪贴板和 IME。先按现有边界继续开发，暂不认定为可直接交付的 Windows 产品。

**下轮优先提供可以核对的入口。** 用已有获授权的受控产物库交付同版本包、校验、仅含合成数据的真实截图与测量记录，在 jsonl.md 只留允许共享的稳定标识。没有合规入口就写明缺口，保留本地包，不公开产品或个人会话。最有价值的两张图为大文件首屏与中文检索后选中一条记录、右侧展开原文。用一个合成文件从打开、搜词、筛角色、定位、复制到另一应用，再换文件验证旧结果不回流，保留源字节不变检查。

### 100 MiB 为什么需要优化

1. **实施方数据。** Linux O2，104,857,707 B、190,311 行。偏移表加角色、工具、异常预判 574.49 ms，约 174 MiB/s、3.02 μs/行。叠加 103.90 ms 首屏软件渲染，串行共 678.39 ms，索引占约 85%。16 字节一行的表本体约 2.90 MiB。首次建表是否冷盘未知。全量分类可在后台完成，首屏等全量工作结束则偏慢。工具里已有 1.61 ms 的角色过滤，应保留收益。
2. **独立量级对照。** 同字节数、行数、36 长行、5 异常行，另造内容。Linux x86-64、AMD EPYC 9V74 共享环境、ZIL ec372719 O2 单线程，预留 20 万个 16 字节槽，核对行数、连续性和行首偏移和。10 次中首轮预热，后 9 次取中位数。内存扫 LF 写行表 46.93 ms，256 KiB pread 热缓存只读 26.98 ms，分块读并写行表 110.85 ms（100.64–314.27，保留长尾）。三项独立计时，不能相加。无角色解析、格式识别、错误校验和 UI。不同机器、样本与缓存，不能据此推算产品提速倍数或将差额全归于分类。现有产品报告已用外部块读，不能把 574 ms 归咎于 std.io 的 64 字节缓冲。
3. **优先处理每次交互。** 回执的 5 次跨段跳转平均 82.15 ms、最慢 83.61 ms，单次约占 5 个 60 Hz 帧预算。不能换算成连续滚动帧率。英文、中文全文搜索分别 53.76、39.65 ms（约 1.82、2.46 GiB/s）。吞吐可用，但 100 MiB 同步搜索本身会占主线程约 2.4–3.2 个帧预算，尚未绘制。

### 并行推进与复验

| 负责人 | 最短交付路径 | 下轮只需证明的关键效果 |
|---|---|---|
| GM ③ · 打开与检索 | 先读足首屏，给超长首行有界预览。按块发布已完成的偏移和进度，复用已读块增量分类，优先解析可见行。未完成显示“已扫描”，不把部分命中当最终总数。取消 128 MiB 以下强制同步的分界，按实际耗时切片或后台处理 | 同一 100 MiB 文件分报打开到首屏可滚动、行表完成、分类完成、首个命中可见。首屏目标先争取 ≤200 ms。扫描中可搜可滚，旧文件或旧查询的结果不得写回 |
| GM ① + GM ③ · 滚动与唤醒 | GM ① 并行交 JL-04 可合并唤醒与销毁后失效、JL-03 分栏和视口。GM ③ 先区分可见行准备、排版、光栅、呈现耗时，复用不变段落和静态面板，按实测选主要成本优化 | 无新键鼠事件也能显示后台结果。分别报连续小步滚动与远跳。连续滚动先争取 p95 ≤33 ms，再向 16.7 ms 靠近。首屏与滚动数字均为优化目标，不是跨机器硬门禁 |
| GM ① · 公共控件与宿主 | #24 和 #25 分开修。JL-01 文件选择、剪贴板与 JL-04 同步推进。JL-02 等宽字体保留，不能替代当前裁切修复 | 一组真实输入前后帧，一条 0 结果点击反例，固定集合重访后槽数稳定。关窗只持久化已确认的值 |
| GM ② · 通用能力 | JL-05 核查现有读取接口后补通用块读与 64 位定位读，兼顾短读、末尾和并发位置。JL-06 自包含链接独立评估 | 先用同一文件替换一个平台读适配，校验行号、原文和吞吐，记录能删去的产品端代码。勿等新工具链才优化首屏 |

**合入顺序。** ZIL #350 可与 ZUI 并进。ZUI 先 #18，随后 #15、#17、#22。四份补丁与上轮逐字节相同，按此顺序在当前基线重算的累计文件树与[上轮表](https://github.com/zil-lang/zil/blob/1370599c1f35cef30851aed04934b181dc28e2cd/zui-review/handoff/acceptance.md)一致。每项仍可独立反向 PR 回退。每次合入前按[共同规则](README.md)重新执行 [check_merge.py](check_merge.py) 并限定已审头。基线或头变化须补签，累计树不预授权。退回项只补相关路径，其他实现并行。
