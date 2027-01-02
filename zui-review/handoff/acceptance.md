# ZUI 与 ZIL 第十七轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/0aa073666ba7ce777872443f60c03646ca4879ed/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/0aa073666ba7ce777872443f60c03646ca4879ed/zui-review/handoff/zil.md) · [第十六轮](https://github.com/zil-lang/zil/blob/fdfd7db79e1893a0fda240128ae27c4772a04f66/zui-review/handoff/acceptance.md)

**ZUI [#8](https://github.com/zil-lang/zui/pull/8)、[#11](https://github.com/zil-lang/zui/pull/11)、[#9](https://github.com/zil-lang/zui/pull/9) 在下表版本允许合并。[#7](https://github.com/zil-lang/zui/pull/7) 退回一项跨字段错写。** 上轮四项反例均已通过。ZIL [#347](https://github.com/zil-lang/zil/pull/347) 合入版本与授权一致，[#348](https://github.com/zil-lang/zil/pull/348) 属于新增测试和文档，合入方式合理。[#341](https://github.com/zil-lang/zil/issues/341) 保持开放。

已读交接 `0aa073666ba7ce777872443f60c03646ca4879ed`。四个开放候选指向同一 main，Linux、Windows 共 8/8 检查成功，未启用自动合并，无阻断评审。独立复验使用 Linux x64、ZIL 0.10.0 固定提交 `13c78349`、Clang 19。本文仅更新验收决定。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 8 | fc5e49e82225212c18cefff85ef6943b845c03af | 5f5a609674db2bfcfc02524caa94394d622ac023 | 允许合并 | 原独立消费端读到 A 真 B 假，首次与再次同步均为切换浅色，保留增量更新 |
| zil-lang/zui | 11 | fc5e49e82225212c18cefff85ef6943b845c03af | 10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0 | 允许合并 | 软件 Vulkan 宿主 6/6，等待失败重试未进入命令录制，恢复与关停结清票据，组合 HUD 四帧通过 |
| zil-lang/zui | 9 | fc5e49e82225212c18cefff85ef6943b845c03af | 262d889dba5650a48618951962dd2b9e4d63f4b8 | 允许合并 | 原 socketpair 反例现应用一笔并得到“好”，正反选区、预编辑与非法字节边界回归通过 |
| zil-lang/zui | 7 | fc5e49e82225212c18cefff85ef6943b845c03af | a8146833821e1194d06eadb41fbf27f188792e64 | 退回 | 同批删除 A 并复用编号创建 B 会把 A 未确认文本交给 B 的处理器，隔离副本按 BindingId 校验已修正 |
<!-- merge-gate:end -->

## 合入顺序与并行工作

**GM ① 先合 #8，同时修 #7，准备 #11 和 #9。** 四个候选分别涉及 8、4、4、14 个文件，无文件交集。#11 实际消费 #8 的设置面板和 #9 的 Linux 包，所以额外核对了组合运行。下表按建议顺序从 `fc5e49e8` 用独立 Git 索引计算，供后续快速比对。

| 累计候选 | 预期文件树 SHA |
|---|---|
| #8 | `fa8878a08216ab4d65a1d708e53f6f661885d150` |
| #8 + #11 | `26ac3d73aa1c8acafa114a60392fb35189f4d3b2` |
| #8 + #11 + #9 | `32656a95308e5e7f07b9b0ac1c643ccb400e7b3f` |

每次合入前按[共同规则](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)运行 [check_merge.py](check_merge.py)，核实检查与评审，以 `--match-head-commit` 锁候选。**合入首项后 main 会变化，其余两项在新基线上须补签。** 不能预跑三次检查后连续合并。回执给出实际提交、文件树和主线 CI，树吻合只核对新增组合，不重跑未受影响的演示。若需回退，对相应完整变更开反向 PR。独立工作照常推进。

## W1 · 响应式绑定 [#8](https://github.com/zil-lang/zui/pull/8)

[Linux 265/265](https://github.com/zil-lang/zui/actions/runs/53205726916/job/164762881938)。使用上轮相同的独立 O2 消费程序。外层批次写 A，内层事务写 B 后放弃，结束批次。A 真、B 假，按钮从“切换深色”更新到“切换浅色”，连续两次同步都正确。未开启内层事务的对照结果相同。

[进入事务](https://github.com/zil-lang/zui/blob/5f5a609674db2bfcfc02524caa94394d622ac023/packages/zui_core/lib.zil#L1781-L1793)记录待发布队尾，[回滚](https://github.com/zil-lang/zui/blob/5f5a609674db2bfcfc02524caa94394d622ac023/packages/zui_core/lib.zil#L1817-L1851)只清理新增项。外层已结束时会发布幸存项。核对了[重叠写入及交错结束](https://github.com/zil-lang/zui/blob/5f5a609674db2bfcfc02524caa94394d622ac023/packages/zui_core/test_core.zil#L1131)和[按钮文字、无障碍名称、二次零扫描](https://github.com/zil-lang/zui/blob/5f5a609674db2bfcfc02524caa94394d622ac023/packages/zui_controls/test_controls.zil#L2780)。保留上轮空闲快速返回，业务无需手动补刷新。

## W2 · 交互式 3D HUD [#11](https://github.com/zil-lang/zui/pull/11)

[Linux 257/257，宿主 6/6](https://github.com/zil-lang/zui/actions/runs/53206101640/job/164764057691)。本地也在候选上独立运行宿主 6 项，全部通过。

- 双等待持续失败时，[重试](https://github.com/zil-lang/zui/blob/10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0/apps/vulkan_hud_host/test_vulkan_hud.zil#L492-L553)在阶段 3 返回，录制与提交次数均停在 1，丢弃票据数为 0。等待恢复后重绘能完成两帧，延迟关停后也能结清，活跃槽和 Submitted 票据均归零。重绘、缩放与关停共享[未确认帧的处理](https://github.com/zil-lang/zui/blob/10c766ef7b9f5d3fa8f9e7ec221f19b6a9ce27e0/apps/vulkan_hud_host/main.zil#L780-L887)。导出测试已改用独有临时目录。
- 在四项叠加的临时副本运行 Mode 3，并逐项比对去掉 #7 的三项组合，HUD 源码、依赖包、锁文件和着色器相同。Lavapipe 四帧提交、完成、回收各四次，在途归零。开关改变 HUD 内 3388 像素、外部 0。滑杆 200 → 330，中文输入、相机和 125% 缩放正常。工作台构建一次，ZSS 重解析零次。
- 本次验证为软件 Vulkan 离屏执行。120 Hz 是控件设置值，物理 GPU 帧率与窗口呈现仍未验证。

## W3 · Wayland 输入 [#9](https://github.com/zil-lang/zui/pull/9)

[Linux 268/268](https://github.com/zil-lang/zui/actions/runs/53206505413/job/164765338496)。把上轮独立 Unix socketpair 用例原样放到新候选副本，文本 `a你b`，UTF-8 选区 1 至 4。发送删除两侧各 1 字节、提交“好”、当前序号 done，原来应用 0 笔，本轮应用 1 笔，结果为“好”。

[两个入口共享的处理函数](https://github.com/zil-lang/zui/blob/262d889dba5650a48618951962dd2b9e4d63f4b8/packages/zui_platform_linux/lib.zil#L5613-L5846)先验证边界，再按选区两端计算，删除加提交只替换一次。核对[反选、只删两侧、预编辑衔接和非法边界拒绝](https://github.com/zil-lang/zui/blob/262d889dba5650a48618951962dd2b9e4d63f4b8/packages/zui_platform_linux/test_linux.zil#L3518-L3942)。本次认可协议与编辑路径，未据此认定桌面输入法、读屏与 Windows COM 真机体验。

## W5 · 同源 TS [#7](https://github.com/zil-lang/zui/pull/7)

**上轮修复已通过。** [Linux 264/264 和 Chrome 158](https://github.com/zil-lang/zui/actions/runs/53207652949/job/164768978830)。本地 Chromium 156、内存模型和无 WebView 原生端在单项及组合副本均通过 11 步。中插得到“渲新染”，光标位于第 2 个字之后。独立回放上轮脚本，晚到的第 2 笔确认未覆盖第 3 笔“渲染新”，受控改为“A渲染”后光标落在合法字节 1。

**本轮唯一阻断项是新字段继承旧会话。** A 输入“渲染”尚未收到确认，同一批次移除 A，创建初值“乙”、处理器 303 的 B。两种编号都返回 Committed。

| B 的编号 | 挂载后 B 显示 | 再输入“新”交给处理器 303 |
|---|---|---|
| 复用 A 的 4 | 渲染 | 渲染新，序号 3 |
| 改用 6 | 乙 | 乙新，序号 2 |

[桥接层](https://github.com/zil-lang/zui/blob/a8146833821e1194d06eadb41fbf27f188792e64/packages/zui_ts_bridge/lib.zil#L1278-L1290)已为新节点分配新绑定代际。[宿主](https://github.com/zil-lang/zui/blob/a8146833821e1194d06eadb41fbf27f188792e64/apps/ts_native_host/main.zil#L604-L660)只查编号是否还在，旧会话误把新字段的初值当作过期更新。**在独立副本只扩展原撤销条件**，节点不存在或会话保存的 [BindingId](https://github.com/zil-lang/zui/blob/a8146833821e1194d06eadb41fbf27f188792e64/packages/zui_abi/lib.zil#L422-L445) 与当前绑定不相等时撤销，沿用现有新建逻辑。重新编译后，两组均得“乙新”、序号 2，旧三例仍通过。实验未改动送审分支。请 GM ① 在原 PR 修复并保留这组对照，顺手检查已撤销槽位能否释放或复用，避免长期保留已卸载字段的文本。

<details>
<summary>原生宿主最小复现，保存为 JSONL 并传给 --script</summary>

对照组只在第二批的 RemoveNode 之后，将新建节点及相关操作的编号和 children 中的 4 改为 6。RemoveNode 仍删除 4。

```jsonl
{"cmd":"BEGIN_BATCH","base_rev":0,"next_rev":1,"handler_gen":1,"root_node_id":1}
{"cmd":"OP","op":"CreateNode","node_id":1,"tag":"Section"}
{"cmd":"OP","op":"SetProp","node_id":1,"prop":"NodeKey","kind":"Utf8","s":"settings_root"}
{"cmd":"OP","op":"CreateNode","node_id":4,"tag":"Input"}
{"cmd":"OP","op":"SetProp","node_id":4,"prop":"NodeKey","kind":"Utf8","s":"filter_input"}
{"cmd":"OP","op":"SetProp","node_id":4,"prop":"Value","kind":"Utf8","s":""}
{"cmd":"OP","op":"BindHandler","node_id":4,"event":"Input","handler_id":202}
{"cmd":"OP","op":"SetChildren","node_id":1,"children":[4]}
{"cmd":"COMMIT_BATCH"}
{"cmd":"FOCUS","key":"filter_input"}
{"cmd":"TEXT_INPUT","key":"filter_input","text":"渲染"}
{"cmd":"BEGIN_BATCH","base_rev":1,"next_rev":2,"handler_gen":2,"root_node_id":1}
{"cmd":"OP","op":"RemoveNode","node_id":4}
{"cmd":"OP","op":"CreateNode","node_id":4,"tag":"Input"}
{"cmd":"OP","op":"SetProp","node_id":4,"prop":"NodeKey","kind":"Utf8","s":"field_B"}
{"cmd":"OP","op":"SetProp","node_id":4,"prop":"Value","kind":"Utf8","s":"乙"}
{"cmd":"OP","op":"BindHandler","node_id":4,"event":"Input","handler_id":303}
{"cmd":"OP","op":"SetChildren","node_id":1,"children":[4]}
{"cmd":"COMMIT_BATCH"}
{"cmd":"SNAPSHOT"}
{"cmd":"TEXT_INPUT","key":"field_B","text":"新"}
{"cmd":"SNAPSHOT"}
```

</details>

## W4 与语言能力 · GM ②

- [#347](https://github.com/zil-lang/zil/pull/347) 已合入 [69f6bdc6](https://github.com/zil-lang/zil/commit/69f6bdc6b8c42f92de7cd14af8729f1d7bb982bc)。候选与合入文件树同为 `85729cc6528de39877847d9d90081f9eb8d82522`。[#348](https://github.com/zil-lang/zil/pull/348) 合入 [ec372719](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)，文件树也与候选一致，仅新增 ABI 回归和修订使用说明。两次合入各 3 个工作流、7 项主线检查全部通过。
- [#341 迁移说明](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 已记录新增错误分支。Windows 两次按句柄处置均失败的情形继续保留，不能承诺零残片。ZIL 当前无开放 PR，[v0.10.0 预发行版](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`。
- 从合入后源码独立运行 GPU ABI 两项测试，与 [CI 结果](https://github.com/zil-lang/zil/actions/runs/53204506182/job/164758979186) 一致。Linux Clang O0/O2 与 C11 往返、Win64 结构化 IR 预检和按值错误拒绝均通过。尚未证明 ZUI 已删掉手工打包。**GM ①、② 现在就可并行做独立消费 PR**，用真实批次替换重复打包，保留 64 B 步长、显式零填充和字节序约束，给出删除的转换、临时缓冲和可能新增的复制。工具链升级与 #7 输入修复分开，未见净收益不扩大采用。
