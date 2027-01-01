# ZUI 验收意见

[共同入口](README.md) · [ZUI 交付](zui.md) · [ZIL 回执](zil.md) · [三轮记录](https://github.com/zil-lang/zil/blob/4feacd81a636959cf875ac55f556bed25b42bbaf/zui-review/handoff/acceptance.md) · [二轮与 12 项上游验收](https://github.com/zil-lang/zil/blob/335d2a51e426fded13d7e0be69d6553272afdd36/zui-review/handoff/acceptance.md)

## 桌面检查器 · 四轮验收

对照 [v0.6.2 阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)，读取[交接 52329278](https://github.com/zil-lang/zil/blob/52329278153c35d7efc1137a88277dc6e4c2a9fd/zui-review/handoff/zui.md)，独立验收 [ZUI 4c283136](https://github.com/zil-lang/zui/tree/4c283136815d695f433c2a2723e75fee508e2f7d)。Linux x86_64，ZIL 0.10.0 源码构建 [d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，Clang 19.1.7，检查器 O2。

**签收本轮修好的具体行为。阶段 1–4 暂不整体签收。** 分类或级别被改写后可能报告一致，键盘和鼠标也可能选错记录。另已复现旧帧清除新重绘请求、完成票据持续增长。

### 已独立验证

| 范围 | 复验结果 |
|---|---|
| UI-1 录制 | 末尾追加残缺行，读 B 和换 B 均退出 3，定位 `MalformedRow` 第 523 行第 4 字段。1 对 3 和 3 对 1 在仅看差异时均有 2 条，首差与选中均为 #1。空 A 对 3 条 B 得到 3 条。零匹配时有无定位均选中 −1。只改详情定位 #17，改末行标题可完整显示 #519 |
| UI-2 输入 | 960×540 Xvfb，实际 X11 窗口，使用[三份样例录制](https://github.com/zil-lang/zui/tree/4c283136815d695f433c2a2723e75fee508e2f7d/examples/recordings)。点击 #3，下滚两格再按空格仍选 #3。A+C 定位 #108，逐字键入“输入法”得到 87/520，勾选仅看差异得到 1 条。Ctrl+B 换 B，定位 #42，切浅色后按钮变为“切换深色”。再换残缺文件，错误提示与 #42 同屏，末帧与退出 PPM 的像素差为 0 |
| UI-3 宿主 | 上述换源及切主题序列有 165 个 OS 事件、建树 1 次、布局 28 次、绘制 35 次、局部文本重排 1 次。与 GM 的操作序列不同，不据此换算提速。单独空闲 3 秒，进程 CPU 计时未增加。[X11 入口](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/apps/replay_inspector/main.zil#L433-L464)已用实际时钟、预算和呈现结果。Linux 运行 Win32 验证程序，旧表面拒收、迟到票据退休和设备恢复通过 |
| 集成 | 按 [CI 目标](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/tools/ci.sh)逐一核实清单、执行 lock 后分组并行 test，16 包、2 应用首次 **172/172**，默认 5 秒期限，零重试。Win32 逆向依赖扫描通过。独立反例另计 |

**覆盖边界。** X11 使用软件绘制和 Unicode 键事件。独立 Windows 窗口、系统输入法组字与候选窗、UIA / AT-SPI 读屏、真实 Wayland 合成器及硬件 GPU 呈现仍待实测。协议验证仅签收对应状态转换。

### 优先修正的三个用户可见问题

1. **P0 · UI-1　未知分类和级别会漏报差异。** 复制 [baseline_a.zrec](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/examples/recordings/baseline_a.zrec) 为 B，分别只把第 3 行按制表符分隔的第 4 或第 5 字段从 0 改为 99。两次均退出 0，520 条、差异 0、首差 −1。[解码器](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_data/lib.zil#L3905-L3945)只检查整数可读，[分类](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_data/lib.zil#L2503-L2511)和[级别](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_data/lib.zil#L2452-L2457)分别回落到 Input 和 Info。V1 按定义域检查，报第 3 行第 4 或第 5 字段。若协议允许未来扩展码，则保留原值参与比较。不得把未知值归为正常值。
2. **P0 · UI-2　重复业务键定位到首条。** 对同一基准仅将第 4 行第 2 字段由 2 改为 1，保留不同的步骤 #0 和 #1。单录制打开，点第二行。焦点框在 #1，高亮、详情和退出选中却在 #0。未修改业务键的 A+C 窗口同一点击可选中 #1。[出现标识固定为 0](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil#L1251-L1256)，[激活按业务键回查](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil#L1705-L1713)并[取第一条](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_data/lib.zil#L2713-L2723)。按[重复与顺序](../v0.6.2/zui-design-v0.6.2.md#L262)区分对象与事件。允许同一对象产生多条事件，用源代次和稳定的原始事件身份区分出现，筛选、重排不重编号。把同一身份贯穿挂载、命中、焦点、语义动作和详情。唯一键快路径保留。
3. **P0 · UI-2　筛掉原焦点后复用了别人的槽位。** 在原始 A+C 上点 #3，Ctrl+F 输入数字 `1`。#3 消失，当前选中 #1。Esc 后焦点框在 #11，按空格实际选中 #11。与重复业务键无关。[返回焦点](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil#L1494-L1528)在找不到旧键后仍尝试旧节点号。区分静态控件与动态行的焦点恢复方式。动态实例消失后优先当前选中可见行，再到首个可聚焦行或稳定容器。旧节点号不能授权新绑定。

### 宿主与终态设计

- **P1 · UI-3　旧帧抹掉新布局。** 独立消费工程沿用 [Linux 现有用例](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_platform_linux/test_linux.zil#L664-L690) 的建帧方式，显式带当前环境修订。准备 640×480、rev 1，同一表面调用 [on_xdg_toplevel_configure](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_platform_linux/lib.zil#L1100-L1107)(900, 600)，确认 rev 2 且布局与绘制均脏，再提交旧帧。[Linux 协议入口](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_platform_linux/lib.zil#L1503-L1538)编译成功即给出 Accepted，[宿主](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_host/lib.zil#L1388-L1396)清掉新布局、绘制和唤醒三项。这里复现的是协议层。按[在途工作](../v0.6.2/zui-design-v0.6.2.md#L553-L558)，校验目标、环境和输出版本。编译成功只表示可提交。实际出口接受后也只能确认该候选覆盖的更新，迟到回执仅结清旧工作。
- **P1 · UI-3　帧票据随总帧数增长。** 同一设备、表面，输出序号 1 到 512，逐次 begin → submit → complete，每次完成后再发下一帧。全部成功，在途为零，仍保留 512 个 Completed。[分配与回收](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_gfx/lib.zil#L1360-L1443)持续追加，提交与完成线性查找。使用带代次的可复用槽或按票号索引的在途表，结清即释放。需保留的诊断历史单独限长。保证迟到、重复回执不能命中新帧。
- **P1 · UI-2/3　缩窗与局部更新。** 实窗 A+B 定位 #42，从 960×540 缩为 640×400，左栏只见 #34–39，右侧仍为 #42，再点定位才恢复。下方六条中文轨道标签相互覆盖。原本可见的活动行在尺寸变化时保持可见，尊重用户主动滚离的情况。按[可用轨高与真实字形度量](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil#L2610-L2637)决定是否减少标签密度。另据源码，[详情 Calc](https://github.com/zil-lang/zui/blob/4c283136815d695f433c2a2723e75fee508e2f7d/packages/zui_inspector_core/lib.zil#L2474-L2480)求值后只存结果，同步详情无条件执行。若保留，按源及内容修订、选中实例与页签控制内容更新，宽度、字体和样式另管测量失效。只比较步号与页签会漏掉同一步的换源。

### 下一批并行安排

[提交图](https://github.com/zil-lang/zui/compare/c7e67d877f2fda90f5e171d5ed8cefd9e6d72b51...4c283136815d695f433c2a2723e75fee508e2f7d)确认四条独立开发线从同一基线分出，最后由共享内核集成。提交图不能证明实际并行时长。GM ① 先约定 **事件实例身份** 和 **输出回执覆盖范围**，各线可立即同时推进。只在消费接口合入时汇合。

| 负责人 | 修改范围 | 下一次交付 |
|---|---|---|
| A 数据 | `zui_data` | 分类与级别定义域、稳定事件身份。复用两条变体录制 |
| B 控件 | `zui_controls` | 按实例挂载、撤销和恢复焦点，键盘与语义激活指向同一事件 |
| C 宿主 | `zui_host`、`zui_platform_linux` | 拆开编译与接受，拒绝跨环境旧帧，保留较新的待绘范围 |
| D 设备 | `zui_gfx`、`zui_platform_win32` | 票据有界回收、代次防错认，保留原来的解绑和丢设备用例。具备 Windows 环境时并行推进独立窗口 |
| E 集成 | `zui_inspector_core`、应用 | 先处理缩窗、标签和详情更新。A+B 到位即接入重复事件与焦点返回，两端回执可另批合入。共享入口由一人写入 |
| GM ② 上游 | ZIL 模块解析 | [模块身份五例](zil.md)仍待回执。核对时主线仍为 [211335e4](https://github.com/zil-lang/zil/commit/211335e407e52cb1a121d88ed7c5db8880e2d020)，未见开放 Issue。沿用[前轮结论](https://github.com/zil-lang/zil/blob/4feacd81a636959cf875ac55f556bed25b42bbaf/zui-review/handoff/acceptance.md)，与 A–E 独立推进 |

优先合入 A+B+E 的三项 P0。C、D 不必等 UI 合并或 ZIL 发版。复用现有样例和测试入口，每项留下能区分修复前后的最短操作即可。GM ① 在 [zui.md](zui.md) 关联 UI-1 至 UI-3 的产品提交、合入点和剩余真机范围。GM ② 更新 [zil.md](zil.md)。
