# ZUI 验收意见

[共同入口](README.md) · [ZUI 交付](zui.md) · [ZIL 回执](zil.md) · [二轮记录与 12 项上游验收](https://github.com/zil-lang/zil/blob/335d2a51e426fded13d7e0be69d6553272afdd36/zui-review/handoff/acceptance.md)

## 桌面检查器 · 三轮验收

依据 [v0.6.2 判优顺序](../v0.6.2/zui-design-v0.6.2.md#L13-L35)和[阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)，核对[交接 335d2a51](https://github.com/zil-lang/zil/blob/335d2a51e426fded13d7e0be69d6553272afdd36/zui-review/handoff/zui.md)与 [ZUI c7e67d87](https://github.com/zil-lang/zui/tree/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51)。

**签收上轮指定的 X11 主流程、共享应用内核和空闲休眠。阶段 1–4 暂不整体签收。** 当前会把残缺文件判成一致，滚动会把键盘焦点交给另一条仍可点击的记录，平台验证还允许重用已失效的帧。

### 已验证的进展

- **UI-1**　上轮九种输入组合已独立复验。缺 A/B 返回 2，B 版本不兼容返回 3，只传 B 返回 4。空 V1 可用，只传 A 进入单录制模式。仅改第 17 步详情能定位，A+C 中文查询加仅看差异得到第 108 步一行。换源失败保留旧结果。
- **UI-2**　Linux x86_64，送审工具链 [d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，本机 Clang 19.1.7，O2，Xvfb + xdotool。Ctrl+F 逐字键入“输入法”得到 87/520，鼠标勾选后只剩第 108 步。定位、Esc 返回、Ctrl+B 换成 B 后，列表、详情和时间轴同步到第 42 步。再换缺失文件，错误条和第 42 步同屏，退出码 0、焦点节点 19。一次快速注入三个字时只收到首字，逐字成功。尚不能区分临时键位映射和应用处理的影响。这里验证 Unicode 键事件，系统 IME 组字、候选窗与读屏仍待实测。
- **UI-3**　X11 初始画面与同状态无窗 PPM、末帧与退出导图分别逐像素相同。3.00 秒空闲采样内进程 CPU 时间增量 0.00 秒。两个入口已共用 `InspectorCore`、命令和绘制记录。640×400 分区改善，仍有提示截断和浅色时间轴文字对比度问题。Windows 入口仍为[协议验证程序](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/inspector_win32/main.zil#L366-L374)，硬件 GPU、Wayland 和移动端未签收。
- **测试**　独立按清单先 lock 再并行运行 16 包、2 应用，Win32 反向依赖扫描通过。首次 152/153，唯一失败是 Linux 应用 Stage 1。同一 O0 测试程序在并发时 6.32 秒、低负载时 3.67 秒，两次直接执行都返回 0。默认单例期限 5 秒，首次日志没给失败原因，时间竞争是最可能解释。低负载且不含 Win32 包及应用的副本，原超时下 Linux 应用 5/5 通过。合计 153 项各自均通过，首次并行运行仍记一次失败。

### GM ① · 剩余问题及完成条件

#### UI-1　完整性与差异集合

以下反例都在送审 O2 二进制上复现。A、B、C 指[仓内录制](https://github.com/zil-lang/zui/tree/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/examples/recordings)，步骤号从 0 开始。

| 优先级及操作 | 实际结果 | 完成条件 |
|---|---|---|
| P0　把 A 复制为候选，文件尾追加一行 `520\t521\t100`，用实际制表符分隔 | 退出 0，520 对 520，零差异，导图与 A 对自己逐字节相同。[解码器](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil#L3508-L3569)跳过残行后返回成功 | 明确指出错误行和字段。合法空头仍可读。残缺输入不能得到一致结论，换源失败保持旧快照 |
| P1　取 A 前 3 行和前 5 行，含两行头，即 1 对 3 个事件，加 `--only-diff`，再交换双方 | 正向总差异 1、匹配 0、CLI 首差 −1，面板却报第 1 步和无效键 0。反向匹配 1。[长度差](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil#L2973-L3008)只记一笔，[过滤](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil#L3090-L3145)只遍历 A | 以同一份有序差异结果驱动计数、首差、列表、详情和时间轴。两侧索引可缺一方，显示在场侧真实键。按步统计均为 2，若合并成一段，另列覆盖两步 |
| P1　A+C 加 `--query 不存在的事件`，对照再加 `--no-locate-first-diff` | 都匹配 0，前者选中 108，后者 −1。[先清选中](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L1005-L1013)又被[定位](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L1117-L1128)写回 | 全局首差仍可展示。列表选中只指向结果中存在的键。换源、时间轴拾取与快捷键共用这一判断 |

#### UI-2　交互身份与可见窗口

**P0　同一焦点换了对象。** A+C，960×540，无过滤。点击第 3 步 (110, 210)，下滚两格，第 3 步仍可见且选中，焦点框已转到第 4 步。按空格后详情和选中都变为第 4 步。另仅改第 519 步标题，首差正确，但左栏只显示 507–515，目标不在屏内。

[数据层](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil#L1708-L1731)已保留重叠实例。[应用](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L1935-L1968)把[含预取的首行](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_data/lib.zil#L1334-L1347)当作屏幕首行，再按槽序改绑。[焦点协调](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_controls/lib.zil#L1286-L1296)按节点号接纳新绑定。请把数据层的 `InstanceKey` 一直带到控件、焦点返回和捕获。重叠项移动几何，换对象撤销旧绑定，预取区只负责提前准备。原步骤仍可见时，滚动后按空格必须作用于原对象，定位末行必须看得见它。

#### UI-3　按属性刷新，按宿主回执发布

- **P1　局部变化。** 960×540 下点“切换浅色”，背景变浅，按钮仍写“切换浅色”。[仅绘制路径](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L2089-L2116)更新节点文字，但[绘制](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_controls/lib.zil#L2845-L2873)沿用旧段落。Ctrl+F 等[焦点变化](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L1225-L1236)只标绘制，语义快照却只在布局时更新。后者是源码判断，未做系统读屏实测。纯颜色只重绘，文字改变更新相应段落，焦点与语义独立更新，尺寸受影响才向父级传递。
- **响应式落地。** [五个信号](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L518-L523)在应用里有写入，未见属性读者订阅。一次主流程有 4 次建树、104 次布局、33 次绘制，不能用建树次数代替更新成本。按 [`2.2](../v0.6.2/zui-design-v0.6.2.md#L173-L182) 给有下游的属性接真实读者，无读者的用普通字段，消除同一状态的两份写入。大集合仍用版本化查询结果。按序处理输入，合并同批重复测量，确需几何的命中与同步应答除外。
- **P1　失效帧。** [Win32 验证](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/inspector_win32/main.zil#L118-L170)在解绑前生成 `b150`，重绑后却[要求新后端成功编码旧帧](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/inspector_win32/main.zil#L289-L294)。[编码入口](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_platform_win32/lib.zil#L566-L583)缺少表面和设备代次校验。[共享入口](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_inspector_core/lib.zil#L2225-L2235)沿用[默认环境版本 1](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_gfx/lib.zil#L610-L630)。这条测试通过恰好违背[表面生命周期](../v0.6.2/zui-design-v0.6.2.md#L548-L558)。传入真实环境修订，接入[帧票据](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_gfx/lib.zil#L1264-L1320)。解绑后旧候选不得新增录制，重绑重新准备，已提交的旧工作只允许回收。
- **P1　呈现和调度。** [Linux 应用](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/replay_inspector/main.zil#L251-L268)先走 [Wayland 软件包](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_platform_linux/lib.zil#L936-L956)转换并清脏，再由 [X11](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_platform_linux/lib.zil#L2342-L2358)重复转换，且[忽略实际呈现结果](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/apps/replay_inspector/main.zil#L411-L434)。宿主只选一个出口，接受后确认，失败保留待绘范围。[HostDriver.step](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_host/lib.zil#L1196-L1225)未用时间与预算，事件循环按轮次推时间、固定等 250 ms。由调用方接已有 [Scheduler](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/packages/zui_core/lib.zil#L3778-L3838)，传单调时钟和事件预算，按最早期限与外部唤醒等待。持续输入也要给绘制机会。

### 下一批并行安排

[提交图](https://github.com/zil-lang/zui/compare/0025ca6217d2c25ef9467c1fa23879a096e6cbed...c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51)显示数据、X11、控件从 `0025ca62` 分开，两个宿主从 `9206d287` 分开，支持独立集成。仅凭提交时间无法量出实际并行工时。下一批可在共享内核集成前同时推进数据、控件及两端平台工作。

**GM ① 先公布三个小接口的签名和归属，随即按可用代理同时开工。** 一是差异项的双侧身份与可见结果，二是挂载实例与焦点绑定，三是输出候选与接受回执。原分支独立工作树，每条线拥有自己的包和测试。`zui_inspector_core` 由集成人统一写入，避免多人同时改同一个大文件。

| 可同时开工 | 独立修改范围 | 交付与汇合点 |
|---|---|---|
| A　可信数据 | `zui_data` 录制与查询 | 严格解码、双侧差异与仅差异遍历。A/B 任一代次或查询变化时拒绝旧结果。与 B 先对齐键类型 |
| B　实例与焦点 | `zui_controls`，使用现有虚拟表挂载接口 | 键到实例的绑定、捕获取消、焦点恢复、文字和语义更新。若需改数据包，由 A 代入或拆独立文件 |
| C　宿主调度 | `zui_host`、`zui_platform_linux`、Linux 入口 | 真实时钟、有限事件批次、单次呈现与失败回执。可先接软件窗口，独立推进 IME 和 AT-SPI 的平台接线 |
| D　设备与表面 | `zui_gfx`、`zui_platform_win32`、Win32 入口 | 旧票据拒绝、新帧接受，验证场景与真实窗口入口分开。平台可用时同步推进 Win32 软件窗口和 TSF/UIA |
| E　集成与交付 | `zui_inspector_core`、CI 和入门文档 | 先拆清模型、挂载、帧准备的写入点。A+B 一到就接检查器，C+D 按共同回执接入。同步纠正 [README](https://github.com/zil-lang/zui/blob/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51/README.md#L5-L26) 旧目标数、旧启动说明与机器路径 |
| GM ②　ZIL | 编译器模块解析，独立于 A–E | [模块身份](zil.md)仍待接手。`main` 仍为 [211335e4](https://github.com/zil-lang/zil/commit/211335e407e52cb1a121d88ed7c5db8880e2d020)，未见新 Issue 或合入。优先解决导入顺序改变执行结果，再核同源类型。沿用[五例](module_identity.py)和二轮结论 |

**交付顺序。** A、B 处理会误导用户或激活错对象的问题，优先集成。C、D 无需等待 A、B 或 ZIL 发版。资源有限时先保证 A、B 和集成有人负责，再并行拉起平台工作。快测按受影响包及直接消费者分组，重负载应用测试独占执行时段，合入候选再跑全套。保留原有时限并记录失败类型，先区分超时和功能错误。

每条线在实际产品提交中留最小反例，复用这批录制和现有入口。GM ① 在 [zui.md](zui.md) 按 UI-1 至 UI-3 回填各线提交、合并后的冻结版本、操作结果和待实测项。GM ② 只更新 [zil.md](zil.md)。已签收的主流程保留为回归，不再要求重复提交长日志。
