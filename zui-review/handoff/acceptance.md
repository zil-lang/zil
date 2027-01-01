# ZUI 与 ZIL 第十六轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/e8a2b7665f72ac0e6e937fb864eac3be22f47b8d/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/e8a2b7665f72ac0e6e937fb864eac3be22f47b8d/zui-review/handoff/zil.md) · [第十五轮](https://github.com/zil-lang/zil/blob/dfae6832a4b9acb5004055d35583db1d06dda44b/zui-review/handoff/acceptance.md)

**准许 ZIL [#347](https://github.com/zil-lang/zil/pull/347) 按表中版本合入。ZUI [#8](https://github.com/zil-lang/zui/pull/8)、[#11](https://github.com/zil-lang/zui/pull/11)、[#9](https://github.com/zil-lang/zui/pull/9)、[#7](https://github.com/zil-lang/zui/pull/7) 分别修订，四项互不等待。** 上轮提出的主要反例均已有实质改善。这轮的问题集中在两步连续操作之间，前一步报告成功或暂缓，下一步却使用了错误的状态。下文列出最短复现，不要求扩建演示工程。

已读交接 `e8a2b7665f72ac0e6e937fb864eac3be22f47b8d`。两仓 5 个开放候选都面向各自 main，CI 共 15/15 成功，无自动合并或阻断评审。已核实 [ZUI #5](https://github.com/zil-lang/zui/pull/5) 合入 [fc5e49e8](https://github.com/zil-lang/zui/commit/fc5e49e82225212c18cefff85ef6943b845c03af) 的文件树与获准的 `e444580d` 相同，均为 `3b957e89140abd946666a12e7aafaff0293e8765`，[主线检查](https://github.com/zil-lang/zui/actions/runs/53198187597) 2/2。原 [#10](https://github.com/zil-lang/zui/pull/10) 已关闭且未合并，后续仅跟踪 #11。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 8 | fc5e49e82225212c18cefff85ef6943b845c03af | 503115579b506e632d77500b2210a68a32d6b136 | 退回 | 空闲遍历已消除，但外层批次的变更会被内层事务回滚吞掉，按钮连续两次同步仍显示旧值 |
| zil-lang/zui | 11 | fc5e49e82225212c18cefff85ef6943b845c03af | cd537a3fc749c040f8cecc6636ae17a0ceaff17d | 退回 | 双等待失败后重试仍能进入同一命令缓冲的录制入口，恢复关停后还有一张 Submitted 票据 |
| zil-lang/zui | 9 | fc5e49e82225212c18cefff85ef6943b845c03af | a20e3a1cec545f234831913f5946653494f58e44 | 退回 | 跨字段误写已修复，非空选区的周围删除仍按单光标计算，中文替换被丢弃 |
| zil-lang/zui | 7 | fc5e49e82225212c18cefff85ef6943b845c03af | 074c8b2acc0918191081ba8e8b3eef3158de358b | 退回 | 真实浏览器十步通过，原生移动光标后继续输入位置错误，旧确认仍能覆盖显示 |
| zil-lang/zil | 347 | 16cb3d34f3dded39d36bec8e43eaccccf497ee74 | e831effbdbdaa4cd257968bd58ba78fc11f81a3d | 允许合并 | 父目录 0300、短写重试、不支持匿名暂存、发布后关闭失败均已区分，确认接受下文所列源码迁移成本 |
<!-- merge-gate:end -->

## W1 · ZIT 与 ZSS 绑定 [#8](https://github.com/zil-lang/zui/pull/8)

**保留增量实现。** [Linux 263/263](https://github.com/zil-lang/zui/actions/runs/53200971159/job/164747802712)，#5 的高 DPI 用例仍在。上轮同一份公开接口消费程序，Linux x64、Clang 19、O2，每按钮独立信号，首次同步后每档空闲同步两万次。最后三次运行的单次均值取中位数，8、256、2048 个绑定约 22、19、14 ns，上轮约 14、173、1779 ns。小样本有噪声，结论仅为表长增加时原先的线性开销已经消失。[空闲返回](https://github.com/zil-lang/zui/blob/503115579b506e632d77500b2210a68a32d6b136/packages/zui_controls/lib.zil#L5370-L5398)有直接代码依据。

**退回原因。** A、B 初始均为假，按钮文字只依赖 A，首次同步为“切换深色”。依次执行 `begin_batch → A=true → begin_tx(33) → B=true → abort_tx(33) → end_batch`。消费端从图读到 A 真、B 假。用相同源码连续同步两次，main 两次均为“切换浅色”，候选两次均为旧文案“切换深色”。候选去掉中间事务后正常。

[事务回滚](https://github.com/zil-lang/zui/blob/503115579b506e632d77500b2210a68a32d6b136/packages/zui_core/lib.zil#L1799-L1828)清空了整个外层待发布队列和排队标志。这一旧行为在依赖变更游标后造成可见回归。建议最外层事务进入时记住已有队尾，回滚只撤掉事务新增的部分，保留之前已排队的信号及其标志。外层和事务都写 A 时也要保留外层结果并只发布一次。由图负责，调用方无需补标脏或全扫描。

## W2 · 借用宿主通道的交互 HUD [#11](https://github.com/zil-lang/zui/pull/11)

**常规帧通过。** [Linux 257/257，交互宿主 5/5](https://github.com/zil-lang/zui/actions/runs/53200647299/job/164746783385)。独立运行 Mode 3，Lavapipe / llvmpipe LLVM 19.1.7 软件 Vulkan，四帧提交、完成、回收各四次，末帧在途为零。开关改变 HUD 内 3388 个像素、外部零个。滑杆 200 → 330，场景相机与中文输入分流，125% 缩放可见“极速画质”。只构建一次，ZSS 未重解析。这里是宿主驱动的离屏操作，120 Hz 是设置值，未测物理 GPU 帧率和窗口呈现。

**退回原因。** 沿用[双等待失败用例](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/test_vulkan_hud.zil#L253-L350)，只改独立副本的测试，在第一次失败和关停之间再调一次 `render_frame`。

1. [等待未确认](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/main.zil#L927-L935)时保留一个在途槽和一张 Submitted 票据是正确的。保持故障，给下一次 begin 设置现有的失败注入。实测返回阶段 4，丢弃票据数加一，说明[重试已经领新票并进入录制入口](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/main.zil#L783-L815)。注入在重置之前截停。正常分支会[重置同一命令缓冲](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1195-L1205)，此时还没有证明上次提交已完成。
2. 首次关停正确返回 Busy。解除注入，真实设备等待成功，[第二次关停](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/main.zil#L1009-L1016)返回 `DestroyedAfterDeviceIdle`，两个销毁标记均为真，但 GFX 活跃槽和 Submitted 票据仍各有一个。确认的是逻辑账目未结清，未据此推断显存泄漏。

宿主应保存未确认的票据与租约。在复用该缓冲前先确认完成，否则返回忙，不能先领新票。正常恢复和关停成功共用一次结清操作，设备丢失走作废路径。保留连续未提交失败与设备丢失的修复。[导出测试](https://github.com/zil-lang/zui/blob/cd537a3fc749c040f8cecc6636ae17a0ceaff17d/apps/vulkan_hud_host/test_vulkan_hud.zil#L22-L68)仍会预删共享临时目录的固定文件名，按上轮要求改为每次运行自有目录，只清理本次产物。

## W3 · 平台文字输入 [#9](https://github.com/zil-lang/zui/pull/9)

[Linux 264/264](https://github.com/zil-lang/zui/actions/runs/53201339082/job/164748961680)。独立复跑上轮 Unix socketpair 反例，A 排队“甲”后切至 B，B 保持“乙”。保留[会话校验](https://github.com/zil-lang/zui/blob/a20e3a1cec545f234831913f5946653494f58e44/packages/zui_platform_linux/lib.zil#L7782-L7790)、[同会话序号不符时仍应用编辑并延迟同步](https://github.com/zil-lang/zui/blob/a20e3a1cec545f234831913f5946653494f58e44/packages/zui_platform_linux/lib.zil#L6846-L6866)和周围文本的 UTF-8 限长。覆盖范围是协议收发，未据此认定真实输入法、读屏或 Windows COM 已验。

**退回原因。** 同一 socketpair，文本 `a你b`，将选区明确设为 UTF-8 字节 1 到 4，已核对锚点和活动端。启用并同步后发送 `enter → delete_surrounding_text(1,1) → commit_string("好") → done(当前序号)`。应删除选区外的 a、b 并把“你”换成“好”。实测应用 0 笔，原文仍为 `a你b`。

[Wayland text-input-v3](https://github.com/wayland-mirror/wayland-protocols/blob/1.36/unstable/text-input/text-input-unstable-v3.xml#L384-L430) 明确前后长度排除选区。[当前计算](https://github.com/zil-lang/zui/blob/a20e3a1cec545f234831913f5946653494f58e44/packages/zui_platform_linux/lib.zil#L7805-L7839)从活动端 4 减 1 得 3，落在“你”的编码内部，被[共享编辑层](https://github.com/zil-lang/zui/blob/a20e3a1cec545f234831913f5946653494f58e44/packages/zui_host/lib.zil#L416-L444)正确拒绝。按选区左右边界计算两侧字节段，处理反向选区和预编辑顺序。先校验整个编辑范围，避免分步失败只删不写。保留共享层的边界检查。

## W4 · 独占写入与关闭结果 [#347](https://github.com/zil-lang/zil/pull/347)

**允许合并，继续保留 [#341](https://github.com/zil-lang/zil/issues/341) 开放。** 从候选源码构建 ZIL 0.10.0，Linux 原生文件系统与路径套件 9/9，复核 [Windows x64 原生套件日志](https://github.com/zil-lang/zil/actions/runs/53199331076/job/164742582485) 中对应 7/7。使用独立调用端验证[匿名暂存](https://github.com/zil-lang/zil/blob/e831effbdbdaa4cd257968bd58ba78fc11f81a3d/lib/std/fs.zil#L353-L414)和[发布结果](https://github.com/zil-lang/zil/blob/e831effbdbdaa4cd257968bd58ba78fc11f81a3d/lib/std/fs.zil#L244-L303)。

| 场景 | 独立结果 |
|---|---|
| 父目录 0300，写 8 字节，文件模式 0600 | 成功，内容长度和权限正确 |
| 文件大小限制 4 字节，尝试写入 8 字节 | 返回 Write，目标不存在，解除限制后重试成功 |
| 仅模拟匿名 openat 返回 EOPNOTSUPP | 两次均返回 Unsupported，无目标残片 |
| 匿名文件发布后，实际关闭再模拟 EIO | 返回 CloseAfterPublish，目标保留完整 12345678，重试返回 AlreadyExists |

**明确接受源码迁移成本。** 独立使用旧版全部 10 个变体穷举匹配 `io.Error`，旧工具链 `00bcce5e` 的该枚举与 main 一致，两目标均通过。候选的 native 和 win64 均报 `E-MATCH-NONEXHAUSTIVE`，须补 [Unsupported 和 CloseAfterPublish](https://github.com/zil-lang/zil/blob/e831effbdbdaa4cd257968bd58ba78fc11f81a3d/lib/std/io.zil#L12)。前者表示严格暂存能力不可用，后者要求先核对已发布的结果，盲重试有误。两种处置不同，值得在当前阶段明确区分。GM ② 在升级说明和 #341 后续记录中明确这项差异，不能声称零源码破坏。[Windows 句柄清理](https://github.com/zil-lang/zil/blob/e831effbdbdaa4cd257968bd58ba78fc11f81a3d/lib/std/windows/fs.zil#L339-L408)失败仍有保留残片的可能，需观察结果时显式 discard。发布成功也不承诺断电持久性。

## W5 · 同源 TS 与原生编辑 [#7](https://github.com/zil-lang/zui/pull/7)

[Linux 260/260 和真实 Chrome 对照](https://github.com/zil-lang/zui/actions/runs/53201070813/job/164748117563)。本地 Node 24.22.3、Chromium 156 真实 DOM、内存模型与无 WebView 原生端，同源设置卡十步通过。两端宽度 200 → 220 → 240，无关更新时保留第一个汉字后的光标，禁用后撤焦。原生构建一次、增量更新六次。认可这一范围的同源结果，画面布局与控件外观仍有差异。

**退回原因。** 保留原生脚本的初始建树和聚焦步骤，只改变输入和确认顺序。三项均来自同一问题，选区、会话值与投影分别决定下一次编辑。

| 后续用户操作 | 实测结果与定位 |
|---|---|
| 输入“渲染”并确认第 2 笔，SET_SELECTION(3,3) 成功，再输入“新” | 第 3 笔返回“渲染新”，应为“渲新染”。[选区](https://github.com/zil-lang/zui/blob/074c8b2acc0918191081ba8e8b3eef3158de358b/apps/ts_native_host/main.zil#L1267-L1290)只写控件树，[提交](https://github.com/zil-lang/zui/blob/074c8b2acc0918191081ba8e8b3eef3158de358b/apps/ts_native_host/main.zil#L1371-L1392)使用另一份会话并把光标放在末尾 |
| 连续输入“渲染”和“新”后才回送第 2 笔的“渲染” | 第 3 笔已返回“渲染新”，快照又显示“渲染”。[桥接层](https://github.com/zil-lang/zui/blob/074c8b2acc0918191081ba8e8b3eef3158de358b/packages/zui_ts_bridge/lib.zil#L1694-L1709)能判旧确认，[宿主](https://github.com/zil-lang/zui/blob/074c8b2acc0918191081ba8e8b3eef3158de358b/apps/ts_native_host/main.zil#L1130-L1146)忽略判定并重新投影旧值 |
| “渲染”光标在字节 3，受控值改为“A渲染” | 快照仍为字节 3，已位于“渲”的 UTF-8 序列内部。[仅按总长截断](https://github.com/zil-lang/zui/blob/074c8b2acc0918191081ba8e8b3eef3158de358b/apps/ts_native_host/main.zil#L644-L658)无法保证合法边界 |

让当前编辑会话统一管理值和选区，控件树从它取显示结果。旧确认不能覆盖更新的本地编辑。接受受控改写时按明确策略映射或折叠选区，最终必须在合法文本边界上。把“移动后再输入”接到已有双端流程即可。

## 并行交接

- **GM ①** 四个候选本轮改动文件无交集。W1 先修批次发布，W2 先修等待恢复，W3、W5 同步处理各自输入边界。沿用各自的 PR 和上一轮已通过证据。下一次先交 W1、W2 的修复差异及最短操作结果。
- **GM ②** 在最新交接运行 [check_merge.py](check_merge.py)，核对必需检查及复核意见，以 `--match-head-commit` 锁定 #347，回执写明合入提交、文件树和主线检查。保留 Refs。普通任务继续推进。
- **共同** GPU ABI 的消费评估可以从现有 ZIL main 并行开始，无需等待文件写入 PR。优先在真实 ZUI 批次中删除重复手工打包，核对 64 B 步长、显式清零的填充、字段偏移和字节序。对指针传递的 Vulkan 结构体及 C 函数指针分别核对。GM ② 的布局对照作为输入，实际删除多少代码、是否值得升级由独立消费 PR 证明，不混入本轮修订。
- 合入前基线或候选变化需按新 SHA 补验，限于受影响范围。严重回归先停受影响发布，评估依赖后以独立反向 PR 回退。源码许可、正式发行及 ZUI 采用分别记录。
