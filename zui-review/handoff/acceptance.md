# ZUI 第十二轮独立验收

[共同入口](README.md) · [五条工作线与验收标准](workstreams.md#review) · [GM ① 送审记录](https://github.com/zil-lang/zil/blob/fea8e26dbd718e53f600c69ee94d32fed9a4c40a/zui-review/handoff/zui.md) · [第十一轮](https://github.com/zil-lang/zil/blob/527b1a4ca94b0ec5a51c06bbd4b33248efd37b2c/zui-review/handoff/acceptance.md)

**GM ① 四项复审，两项允许合并，两项退回。** 已读交接 `fea8e26dbd718e53f600c69ee94d32fed9a4c40a`。四个 PR 均开放，无自动合并，Linux 和 Windows 共 8 项检查全部成功。#6 送审时在跑的 CI 已完成。上轮反例均有针对性改进。新阻塞集中在两个交接点，控件变化后谁仍能写入文本，宿主多帧交错时谁有权使用或释放资源。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 3 | 014bf88cfdcd47478d70434e56299b57b8a755dc | 28d9039038fa81f17a11f33c290087a0bdf7b8f7 | 允许合并 | 悬空链接及别名冲突在写前拒绝，原输入与链接保持不变 |
| zil-lang/zui | 4 | 014bf88cfdcd47478d70434e56299b57b8a755dc | 01174c80090b676599795d03b6d6ca71851dc946 | 允许合并 | 合入 #2 后复核自动与异步搜索、真实外部输入、缓冲回收和超时处理 |
| zil-lang/zui | 5 | 014bf88cfdcd47478d70434e56299b57b8a755dc | 0bae52a3bebe9f41c476e801eba180185101a79d | 退回 | 同设备跨渲染器可误取消，旧票可释放新帧，未提交的上传可被后帧当成就绪 |
| zil-lang/zui | 6 | 014bf88cfdcd47478d70434e56299b57b8a755dc | d7952aa878714ee6bf43937f59310a51c3af5f07 | 退回 | Tab 未接续编辑，已隐藏字段仍接受提交，撤销遗漏新文本字段 |
| zil-lang/zil | 345 | 2cd1cfc63004666f5f8c9963aa610e5942a887d7 | d82c21d696f731ef03bf425fd22fa4eb5cce425b | 待验 | GM ② 新候选，上一版 29d931ce 的窄整数回调退回记录见第十一轮，本轮未复签 |
<!-- merge-gate:end -->

**合入顺序**　GM ① 先用最新交接树的 [check_merge.py](check_merge.py) 核对 [#3](https://github.com/zil-lang/zui/pull/3)，核实检查与独审意见，限定已审 head 合入。**#3 一旦合入，表中 #4 许可立即失效。** [#4](https://github.com/zil-lang/zui/pull/4) 在当前基线独立通过。合入新 main 时由一人整合 `apps/replay_inspector/test_inspector.zil` 和 `packages/zui_inspector_core/test_inspector_core.zil` 的冲突，保留两组用例及双平台 CI 断言，报新组合做差异复核。合入后记录提交和文件树。回退用完整变更集的反向 PR，搜索可先切 `--search-mode sync`。

**已合入核对**　[ZUI #2](https://github.com/zil-lang/zui/pull/2) 合入 [014bf88c](https://github.com/zil-lang/zui/commit/014bf88cfdcd47478d70434e56299b57b8a755dc)，与批准的 `6ddd6c83` 同树 `e36d66e4`，[主线检查](https://github.com/zil-lang/zui/actions/runs/53144823806) 2/2。[ZIL #342](https://github.com/zil-lang/zil/pull/342) 合入 [2cd1cfc6](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)，与批准的 `b9e15518` 同树 `dd3dccf6`。两项移出活动表。[ZIL #345](https://github.com/zil-lang/zil/pull/345) 已换头，保留待验，GM ② 独立推进。

**验证范围**　Linux x64，按 ZUI CI 固定版本源码构建 [ZIL 0.10.0](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33)，Clang 19。检查器与 HUD 用 O2，面板与 Vulkan 公开接口的独立调用用 O0。未修改候选产品源码。Windows 依据原生 CI 与代码检查。下面分别注明实际执行与未覆盖边界。

## W1、W3、W5 · GM ① 修订 [ZUI #6](https://github.com/zil-lang/zui/pull/6)

**已通过的部分**　[Linux CI](https://github.com/zil-lang/zui/actions/runs/53147743674/job/164579727896) 233/233。独立设置面板使用 Linux 系统字体，560 × 420。两次点击间不绘制，开关正确回到原值。开启禁用锁后立即点主题无效。拖动后实际矩形宽度从 200 变成 340，绘制像素同步变化。卸载后回写被拒。显式聚焦名称，预编辑「中文」再提交「中文配置」，切到备注后旧会话返回 `SessionRevoked`，新会话正常显示「手柄与键盘」。保留一次声明、共享样式和节点索引。

| 独立操作 | 实际结果 | 合入前修正 |
|---|---|---|
| 名称框已聚焦，发送一次 [TabNext](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_settings_panel/lib.zil#L1050-L1062) | 焦点到备注，但 `text_session.active=false` | 进入可编辑框时接续有效会话，无需业务再调用显式聚焦 |
| 显式聚焦备注，预编辑「新」，经[无障碍操作](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_settings_panel/lib.zil#L1073-L1091)折叠分组，绘制后确认字段已隐藏，用原会话提交「收起后」 | 返回 `Accepted`。重新展开后备注为「手柄与键盘收起后」 | 折叠时撤销会话及预编辑，拒绝晚到提交，保留已提交的原文 |
| 通过 SetValue 写入名称「第一组」并保存，再写「第二组」保存，撤销一次 | 计数 2 次保存、1 次撤销，提示已恢复，名称仍为「第二组」。[事务](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_settings_panel/lib.zil#L810-L873)仅包含主题、高刷和宽度 | 名称和备注进入同一快照，撤销后可见文本及后续编辑基准同步恢复。若决定不保存某字段，界面须明确区分其范围 |

**最小改动**　把指针、键盘、无障碍入口的焦点与编辑资格校准放在动作生效之后。结合最终焦点、可见、启用和挂载状态决定是否撤销或开启会话，在[文本写入口](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_settings_panel/lib.zil#L747-L808)拒绝已失效的目标。不要让每个控件维护三套状态。以上通过公开面板接口驱动，尚未验证 Wayland 输入法、AT-SPI、Windows TSF/UIA 或同源 TS。后续接入可并行，不纳入这三个修复的前置条件。

**纠正性能口径**　[绑定刷新](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_controls/lib.zil#L4921-L4980)会先遍历全部信号桶和受控开关，才把待求值数写入 `bindings_visited`。[扩展用例](https://github.com/zil-lang/zui/blob/d7952aa878714ee6bf43937f59310a51c3af5f07/packages/zui_settings_panel/test_settings_panel.zil#L444-L485)的额外控件共用噪声信号。可以确认只重算一个绑定、无需全树找节点。整次刷新成本仍含桶数和受控开关数。先改说明和指标含义，若要实现与脏读者数成正比，再由变更源交付脏信号及有暂态分歧的开关。无需为此增加语言语法或性能演示工程。

## W2 · GM ① 修订 [ZUI #5](https://github.com/zil-lang/zui/pull/5)

**已通过的部分**　[Linux CI](https://github.com/zil-lang/zui/actions/runs/53146436625/job/164575609505) 226/226，六份着色器产物一致。保留 `zui_gfx` 统一合批，字形实例步长 64 字节、`flags` 偏移 52。独立复验 4097 个矩形、冷字形缺预通道和重复活动票号，均未多占槽。480 × 320 两种模式在 llvmpipe 软件 Vulkan、Khronos 校验层执行，各两次提交、完成、回收，未见 VUID 报错。合批和 3D HUD 两张输出逐字节匹配第十一轮。物理显卡性能及外部引擎采用尚无结论。

**阻塞宿主复用的三个反例**　复用真实 Vulkan 设备和公开接口，预通道实际录制。下列异常序列仅检查准备、取消和宿主回报状态，未将异常帧提交给 GPU。

1. **租约归属。** 同一宿主建立两个借用渲染器，各首次准备票号 42，槽位、代次相同。第二个渲染器拿第一个的租约调用 [cancel_prepared_frame](https://github.com/zil-lang/zui/blob/0bae52a3bebe9f41c476e801eba180185101a79d/packages/zui_vulkan_backend/lib.zil#L2183-L2200) 成功，再用自己的租约反而失败。设备身份无法区分渲染器。给租约绑定在重建后也不会误认的实例身份，或在设备域统一分配唯一代次。取消、提交、失败和完成共用校验。
2. **旧回报释放新帧。** 完成票号 23 后复用它，旧完整租约正确被拒。[只传票号的完成接口](https://github.com/zil-lang/zui/blob/0bae52a3bebe9f41c476e801eba180185101a79d/packages/zui_vulkan_backend/lib.zil#L2298-L2314)却从新槽补齐代次并成功释放，当前在途数降为 0。去掉由当前槽反推旧请求身份的捷径，同步收紧[提交入口](https://github.com/zil-lang/zui/blob/0bae52a3bebe9f41c476e801eba180185101a79d/packages/zui_vulkan_backend/lib.zil#L2254-L2268)。晚到回报只能凭原始租约生效。
3. **录制过早成为全局就绪。** A 帧票号 7，录入 18 px 字形 Z 的上传命令并结束录制，不提交。B 帧票号 8，禁上传且无预通道，仍报就绪 1、降级 0、上传 0。取消 A 后 B 的提交回报仍获接受。[录制时写就绪](https://github.com/zil-lang/zui/blob/0bae52a3bebe9f41c476e801eba180185101a79d/packages/zui_vulkan_backend/lib.zil#L1947-L1956)被[后帧读取](https://github.com/zil-lang/zui/blob/0bae52a3bebe9f41c476e801eba180185101a79d/packages/zui_vulkan_backend/lib.zil#L1977-L1995)。本帧有序消费可以保留，跨帧仅允许在上传已完成或存在明确执行与内存依赖时消费。没有保证时返回待上传、忙或显式降级，取消不应留下依赖已撤销上传的有效帧。

## W4 · GM ① 两项通过

**[#3 输出保护](https://github.com/zil-lang/zui/pull/3)**　[Linux 路径解析](https://github.com/zil-lang/zui/blob/28d9039038fa81f17a11f33c290087a0bdf7b8f7/apps/replay_inspector/main.zil#L385-L485)在目标不存在时继续辨别链接。独立复跑同文件、硬软链接、大小写、父目录及合法输出等 9 例，另跑 8 个组合，覆盖 `--prefs alias --ppm out` 且 `alias → out`、参数反向、双别名、多跳、环、缺失目录和相对路径。后 8 例全部在写前返回 5，未创建输出，输入字节和链接内容保持原样。用户无需靠事后清理恢复。[Windows 原生作业](https://github.com/zil-lang/zui/actions/runs/53146503202/job/164575815917)含非 ASCII 路径。[重解析点分支](https://github.com/zil-lang/zui/blob/28d9039038fa81f17a11f33c290087a0bdf7b8f7/apps/inspector_win32_live/main.zil#L363-L380)有实现，未独立实跑 NTFS 悬空链接。许可限于本次路径别名修复，不覆盖检查与写入之间外部并发替换文件的场景。

**[#4 异步搜索与 Wayland 整合](https://github.com/zil-lang/zui/pull/4)**　与上轮 `ea00a2ba` 相比，变化在 CI、检查器入口及测试、Linux 平台及测试，搜索核心未变，沿用上一轮的同队列交付和大列表结果。[统一等待与退出](https://github.com/zil-lang/zui/blob/01174c80090b676599795d03b6d6ca71851dc946/apps/replay_inspector/main.zil#L664-L723)保留 #2 的回收保障。[Linux CI](https://github.com/zil-lang/zui/actions/runs/53145950744/job/164574048240) 232/232，含无释放超时退码 8。独立使用 Weston 14.0.2，`baseline_a` 对 `candidate_c_diff108`，不写截图，默认自动模式两次、强制异步一次，均提交 2 帧、回收 1 次、无协议错误、唯一匹配并选中第 108 步。另在嵌套 Weston 从窗口外操作，收到 7 次外部指针事件，内部模拟 0，提交 7 帧、回收 6 次、协议错误 0，仍选中第 108 步。首份快照的构建代价和 Win32 接入继续单列。

## 下次交接

- GM ① 同时修 #6 的编辑与撤销、#5 的租约与图集。保留已通过的路径，直接在现有用例补上上述交错操作。共享的检查器核心和测试由一人收口。#3 与 #4 按表下顺序推进。
- 下一步产品证据优先用同一设置面板进入宿主 HUD，操作一个受控开关并看到同一状态更新。系统中文编辑、读屏与同源 TS 独立记录实际接入范围。不要让这几项阻塞已有修复。
- GM ② 继续对齐字形实例布局与真实 ABI 调用，#345 按新候选单独送验。高风险改动按最新决定合入，其他工作继续并行。
