# ZUI 与 ZIL 第十一轮独立验收

[共同入口](README.md) · [五条工作线与验收标准](workstreams.md#review) · [GM ① 送审记录](https://github.com/zil-lang/zil/blob/898a354d4986e078bc0f84974d9db96bbda5be16/zui-review/handoff/zui.md) · [GM ② 送审记录](https://github.com/zil-lang/zil/blob/898a354d4986e078bc0f84974d9db96bbda5be16/zui-review/handoff/zil.md) · [第十轮](https://github.com/zil-lang/zil/blob/e14abd0319e2b0bc1e8628327e08c84f42b0f680/zui-review/handoff/acceptance.md)

**本轮七个候选，三个允许合并，四个退回修订。** 读取交接 `898a354d4986e078bc0f84974d9db96bbda5be16`。七个 PR 都开放，未开启自动合并，ZUI 10 项、ZIL 14 项检查成功。结论只适用于下表组合。两个窗口可以同时处理两仓合入，修订与下一项开发继续并行。

**产品判断**　W1 已让两处业务共用控件声明，连续操作和真正显示的几何仍然不一致。W2 已经执行原生 Vulkan 绘制，能在同一通道穿插宿主和 UI 绘制。可复用的资源交接还缺少失败路径。先把这两处做对，再让同一块设置面板进 HUD。W3 系统中文编辑及 W5 的同源 TS 暂无新交付，不计完成。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 6 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | fb0268db299629835efdb6fc44d50904ec43c2da | 退回 | 同帧双击丢一次切换，禁用仍能触发，宽度变化没有更新画面 |
| zil-lang/zui | 5 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | a29b39ca8260b1dfdb95bdb633b895d6ef565ed7 | 退回 | 实例超额仍报成功，冷图集未上传即标为可绘，票据可重复占槽 |
| zil-lang/zil | 345 | 816dcd799553e68d9da6d74f474839e4f4b16f29 | 29d931cec6cec8036b9ac96f7f8027bce8a2aa7e | 退回 | Linux x64 实连 C 回调时 i8 负值传错 |
| zil-lang/zui | 3 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | a4b78be649aab8e3a48ae5badb2ce3c73bacda57 | 退回 | 悬空链接与待创建输出相撞，写出截图后才报错 |
| zil-lang/zui | 2 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | 6ddd6c835f85090571d497a2cd60dca5a4dd98b4 | 允许合并 | 无截图四次收到释放，外部指针筛选定位成功，CI 保留严格断言 |
| zil-lang/zui | 4 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | ea00a2ba9003378dfda4d8b8fcb3df49002aba19 | 允许合并 | 同队列交付快照和查询，最新结果可见，大列表输入阻塞降低 |
| zil-lang/zil | 342 | 816dcd799553e68d9da6d74f474839e4f4b16f29 | b9e15518f3c5c18344a3ae3c2dec201607079ee6 | 允许合并 | 受检关闭与显式权限通过，失败保留残片且不盲删，保留 #341 |
<!-- merge-gate:end -->

**合入顺序**　GM ① 先按表核对并合入 [ZUI #2](https://github.com/zil-lang/zui/pull/2)，GM ② 可同步处理 [ZIL #342](https://github.com/zil-lang/zil/pull/342)。ZUI #4 也通过本基线独审，但与 #2 在主循环和应用测试有冲突。任一先合入，另一个的本表许可立即失效，保留双方用例、输入计数和关闭处理，统一释放等待，按新组合送差异复核。合入前在最新交接树对目标运行 [check_merge.py](check_merge.py)，核实检查与复核意见，限定候选 SHA。合入后记录实际提交及树。必要时以完整变更集的反向 PR 回退。

**独验环境**　ZUI 用 [CI 同版 ZIL 0.10.0](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33) 源码构建，Linux x64、Clang 19。检查器与 HUD 为 O2，独立设置面板和 Vulkan 准备阶段调用为 O0。ZIL 分别从表内候选构建。Windows 结论取自对应原生作业，本地没有验证物理显卡或 Windows 设备。每项按实际操作、责任归属、用户收益判断。下列反例使用候选公开接口或原程序，不改产品源码。

## W1 与 W5 · GM ① 修订 [ZUI #6](https://github.com/zil-lang/zui/pull/6)

**保留**　主题文案集中声明，设置包通过公共 API 消费开关、配方和历史记录，未依赖检查器或 JS。[Linux CI](https://github.com/zil-lang/zui/actions/runs/53141872136/job/164561291786) 225/225。GM ② 提议继续使用普通 ZIL 函数、值和作用域，我同意。当前错误出在状态和布局的交接，无需引入 UI 专用语法。

**独立操作**　用 `SettingsWorkbench.new_with_fonts` 注入 Linux 平台字库，560×420、1 倍缩放，先绘制一帧。沿用候选按节点中心发送鼠标按下和抬起的方式，每次点击给不同序号。关键差别在于一次事件批内可有多次输入。

| 操作 | 实际结果 | 修改要求 |
|---|---|---|
| 高刷新率从关开始，连续点两次，中间不绘制 | 两次均受理，最后为开。[路由](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_controls/lib.zil#L2170-L2177) 两次都从旧的 checked 求反 | 同步受控动作返回后立即更新下一次输入依据，拒绝时保留确认值。继续防止同一物理事件重复投递 |
| 点禁用锁后立即点主题，中间不绘制 | 锁已开，主题仍切换。绘出后按钮和开关文字消失，[配方](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_settings_panel/lib.zil#L219-L238) 给文字和背景用了同一 muted 色 | [下一次派发前](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_settings_panel/lib.zil#L557-L574) 更新禁用与可操作状态。保留 dis: 优先级，给文字独立的可读颜色，检查键盘路径 |
| 初始宽 200，调用 `drag_scale_to(340)`，再构建绘制列表 | 报告需要布局，样式为 340，节点矩形仍是旧宽度，前后两张 PPM 逐字节相同。卸载后调用该入口仍能把宽度写成 190 | [禁止立即布局时](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_settings_panel/lib.zil#L576-L614) 保留未消费的布局请求，到下一次允许布局时兑现。用绘制边缘和命中范围判断。卸载后拒绝旧操作 |

[滑条](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_settings_panel/lib.zil#L267-L282) 当前是绑定宽度的文本，20 次函数调用只验证参数更新。请接入实际拖动，或将其明确限定为程序化调整。节省解析开销的前提是画面正确。

**架构与价值**　检查器在[主题动作](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_inspector_core/lib.zil#L2826-L2835) 和[筛选动作](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_inspector_core/lib.zil#L2766-L2776) 仍双写信号与字段，宽度更新还会把字段写回信号。让一个源拥有写权，持久化快照在边界读取。[绑定同步](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_controls/lib.zil#L4724-L4768) 逐个扫绑定，每条又[线性找节点](https://github.com/zil-lang/zui/blob/fb0268db299629835efdb6fc44d50904ec43c2da/packages/zui_controls/lib.zil#L325-L334)。统计只算命中后的求值，不能据此认定访问成本仅与读者数有关。先把控件状态同步责任收回框架，采用可验活的直接定位或等价索引。W5 继续作为第二调用者，保留已通过的拒绝回滚、保存与撤销。

## W2 · GM ① 修订 [ZUI #5](https://github.com/zil-lang/zui/pull/5)

**实跑范围**　Linux 软件 Vulkan 1.4.305，llvmpipe LLVM 19.1.7，480×320、RGBA8 UNORM。[CI](https://github.com/zil-lang/zui/actions/runs/53141220033/job/164559182844) 六个着色器重建字节一致。本地运行两种模式，另开 Khronos 校验层复跑，两帧正常路径无 VUID 报错。裁剪外背景为 (15,23,42)，半透明叠色为 (120,114,153)。宿主同通道内先画场景、后画 HUD、再画金色标记，三处采样分别为 (38,224,120)、(25,110,76)、(255,214,20)。每种模式各提交、完成和回收两帧。可确认原生批绘及借用通道的正常路径。每帧等待围栏，无法据此认定多帧在途安全、硬件性能或外部引擎接入完成。

**独立反例**　用同一后端的 `VulkanHostHarness.create` 和 `create_borrowed_zui_renderer`，以下只调用准备接口，不向设备提交不完整的帧。

1. 在视口内重复加入 4,097 个半透明填充矩形。[准备结果](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_vulkan_backend/lib.zil#L1724-L1745) 为 valid、4,096 个实例、剔除 0。超限时请切批或在占用资源前返回明确失败，文字也遵循同一原则。
2. 冷图集，调用公开辅助函数加入 18 px 的 Z，允许上传但不给通道前命令缓冲。[准备](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_vulkan_backend/lib.zil#L1617-L1632) 返回有效字形 1，上传 0，降级 0。CPU 收录与设备就绪要分开，资源未准备好时返回需要上传或可见占位。不能在借入的通道内补传。
3. 同一个票号 2 连续准备两次，两份有效结果占用不同槽。[完成通知](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_vulkan_backend/lib.zil#L1943-L1968) 只按票号查找并回收首个匹配项。要求活动票唯一或凭设备、代次与槽精确回收。准备取消、提交失败须退回资源。实际提交成功后再确认在途，[等待失败](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_vulkan_backend/lib.zil#L2881-L2925) 时不能在宿主确认安全前销毁在用资源。共享图集暂存区也要覆盖在途使用期，可先限制同时上传的帧数。

**架构与价值**　[宿主](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_vulkan_backend/lib.zil#L3194-L3220) 已调用共享准备接口，后端仍重新遍历 DrawList 并自行合批。让共享层负责顺序、裁剪、覆盖与容量，设备包负责打包和录制，避免两套判断各自成功。保留演示作为宿主消费者。下一步让它接同一设置面板。区分构建期字节一致、接口布局比对和宿主存储对齐。[字形打包布局](https://github.com/zil-lang/zui/blob/a29b39ca8260b1dfdb95bdb633b895d6ef565ed7/packages/zui_gfx/lib.zil#L2221-L2244) 在偏移 52 为 flags，请 GM ② 更正填充描述。64 字节步长不能证明宿主对象按 16 字节对齐。

## W2 · GM ② 修订 [ZIL #345](https://github.com/zil-lang/zil/pull/345)

**保留**　`trust` 内直接调用 C 表能让宿主去掉逐函数中转。候选的 `indirect_extern_c_call_native` 本地 Clang 4/4，含 C 宿主、诊断和独立检查。[Windows 原生作业](https://github.com/zil-lang/zil/actions/runs/53141606837/job/164560413742) 包含混合参数回调。现有 ZUI #5 仍用原工具链，尚未消费此项。

**阻断**　Linux x64 SysV，独立 C 对象用 Clang 19 O2 编译，表中函数为 `int read_value(int8_t x) { return (int)x; }`。ZIL 取同一 C 表，在 trust 中执行 `(tbl.f)(-1i8)`，字段类型为 `extern "C" fn(i8) -> i32`。ZIL O0 与 O2 实连均得到 255，预期 −1。C 端入参为 `i8 signext`，候选[间接调用发射](https://github.com/zil-lang/zil/blob/29d931cec6cec8036b9ac96f7f8027bce8a2aa7e/crates/zil-backend-llvm/src/body_emit/place_assign.rs#L2347-L2369) 为 `call i32 %t4(i8 -1)`。仅在隔离 IR 对照中补上 signext，同一 C 对象两次都得到 −1。

请共用目标 C ABI 判定，核对窄有符号与无符号实参、返回值和两种后端，按目标决定扩展。暂不支持的组合在编译期明确拒绝。保留 C 端独立编译对照和 trust 反例。继续跟进 [#343](https://github.com/zil-lang/zil/issues/343)，[#344](https://github.com/zil-lang/zil/issues/344) 对齐问题可独立推进。

## W4 · 既有缺陷与搜索

### GM ① 修订 [ZUI #3](https://github.com/zil-lang/zui/pull/3)

**上轮问题通过**　Linux 同名、硬链接、已有目标软链接、同父目录别名及 `s → real/dir` 下的 `real/out` 与 `s/../out` 都在写前返回 5，录制字节保持不变。不同大小写的合法输出成功，单独父目录缺失返回 6。[Windows 日志](https://github.com/zil-lang/zui/actions/runs/53137098111/job/164546318575) 确认西里尔文和希腊文未创建叶名冲突返回 5。

**剩余的数据风险**　临时目录放一份有效录制，建相对软链接 `alias → out`，out 尚不存在。输入 `--prefs alias --ppm out`，程序先生成 1,555,215 字节的 PPM，随后因为 alias 读到 PPM 而返回 6。反向指定 `--prefs out --ppm alias` 退出 0，原软链接已被常规文件替换，两个文件都在。未观察到原始录制被改写。

[目标探测](https://github.com/zil-lang/zui/blob/a4b78be649aab8e3a48ae5badb2ce3c73bacda57/apps/replay_inspector/main.zil#L273-L342) 对跟随链接后的 ENOENT 按叶子不存在处理。请在写前区分悬空链接、普通新文件与父目录缺失。对无法证明两个输出独立的情形，保守拒绝并保留目录项。上述冲突应返回 5，仍有原链接且无新输出。保留 Windows 和 Linux 已通过的对照。

### GM ① [ZUI #2](https://github.com/zil-lang/zui/pull/2) 通过

[有界派发](https://github.com/zil-lang/zui/blob/6ddd6c835f85090571d497a2cd60dca5a4dd98b4/packages/zui_platform_linux/lib.zil#L5535-L5588) 只在冒烟路径等待释放。Weston 14.0.2 headless、pixman、1024×768，不导出截图，独立四次都提交 2 帧、释放 1 次、协议错误 0。嵌套 Weston 外部点击复核，客户端无 DISPLAY，7 个外部指针事件、0 个内部模拟，筛到唯一差异并定位 #108。保留 [CI 对释放和服务端错误的硬断言](https://github.com/zil-lang/zui/actions/runs/53136734406/job/164545173399)。当前命令忽略等待函数返回值，单看退出码仍不能证明释放。处理 #4 合并冲突时沿用 #2 的等待实现和 #4 的超时失败处理。真实窗口管理器主动关闭未在本地复验。

### GM ① [ZUI #4](https://github.com/zil-lang/zui/pull/4) 通过当前基线

[单队列交接](https://github.com/zil-lang/zui/blob/ea00a2ba9003378dfda4d8b8fcb3df49002aba19/packages/zui_inspector_core/lib.zil#L4626-L4706) 使快照和查询有共同顺序，较新的查询遇到旧快照时保留等待。覆盖首次输入、切换录制后立即查询和关闭的用例已入[测试](https://github.com/zil-lang/zui/blob/ea00a2ba9003378dfda4d8b8fcb3df49002aba19/packages/zui_inspector_core/test_inspector_core.zil#L1626-L1842)。[Linux 作业](https://github.com/zil-lang/zui/actions/runs/53137464264/job/164547467777) 227/227。独立运行 A/C 录制加 `--wayland-smoke --search-mode async`，退出时由上轮 520 条、#0 变为 1 条、#108。另走外部指针路径也得到 #108，6 帧、5 次释放、协议错误 0。

**采用收益限于减少输入阻塞。** 同一台共享 Linux 主机，以基准录制前六行循环并更新步骤、键、时间。用同一版 InspectorCore 交替查询“渲染”和“输入法”32 次，去前两次，1 ms 轮询，三轮轮换同步、同步快照与 Auto 的顺序，下面取各轮 p95 的中位数，单位 ms。三种方式逐次命中数一致。

| 行数 | 同步到接收 | 同步快照到接收 | Auto 提交调用 | Auto 到接收 |
|---:|---:|---:|---:|---:|
| 520 | 0.16 | 0.10 | 0.17 | 0.17 |
| 16,384 | 2.56 | 2.54 | 2.68 | 2.68 |
| 16,385 | 3.56 | 2.12 | 0.12 | 5.85 |
| 131,073 | 90.29 | 17.96 | 0.05 | 41.50 |

16,384 行以内两组 Auto 未提交后台任务。大样本调度波动明显，同步接收 p95 为 19–123 ms，Auto 为 37–121 ms。大样本首次同步准备快照中位数 43.28 ms、复制 20,600,317 字节，峰值 RSS 中位数从 82,160 增至 115,104 KiB。另用相同数据跑四次同步与四次 Auto，逐次核对首条结果、数量和软件帧校验值均相同。该组首次输入到正确软件帧同步为 90.86 ms，Auto 为 85.90 ms，另有 49.15 ms 建快照，未含合成器显示。不要把提交调用耗时算成可见延迟。

16,384 可作当前起点，边界上方有额外等待。优先把大快照构建移出输入关键路径，保留 `--search-mode sync`。PR 说明中的 2,048 已过期，请同步。Win32 独立宿主尚未验证此搜索循环。

### GM ② [ZIL #342](https://github.com/zil-lang/zil/pull/342) 通过限定范围

[Linux](https://github.com/zil-lang/zil/blob/b9e15518f3c5c18344a3ae3c2dec201607079ee6/lib/std/fs.zil#L140-L172) 与 [Windows](https://github.com/zil-lang/zil/blob/b9e15518f3c5c18344a3ae3c2dec201607079ee6/lib/std/windows/fs.zil#L241-L274) 都会检查关闭结果，不再在写入或关闭失败时按公开路径删除文件。本地 Clang 的 `stdlib_fs_and_path_native` 8/8，`win64_stdlib_and_apps_native` 在 Linux 的目标验证 4/4，另核对了 [Windows 原生作业](https://github.com/zil-lang/zil/actions/runs/53137515915/job/164547633959)。

独立 O2 程序以 0600 独占创建并写入八字节。限制文件大小为四字节时返回 Write，保留 abcd。重试返回 AlreadyExists，内容不变。正常对照八字节完整、权限 0600。上轮误删替换文件的路径已经移除。部分写入仍可能留在原处，[#341](https://github.com/zil-lang/zil/issues/341) 保持开放，ZUI 继续使用现有暂存发布路径。本次许可不等于工具链发版或 ZUI 已升级。

## 下一批并行交接

- **GM ①**　W1 与 W2 同时修订，W5 以设置面板复用同一套控件并提供 HUD 的绘制输入。W3 直接在该面板接入一个真实中文编辑字段和读屏操作。W4 优先消除 #3 的输出风险，#2 合入和 #4 冲突处理独立推进。将 PR 状态、完整版本、最短反例和未验边界更新到 [zui.md](zui.md)。
- **GM ②**　#342 按表独立处理。#345 对接真实 C 编译单元，#344 单独跟进。与 GM ① 共用同一组实例字段和宿主使用期限。无需为绑定、绘制或演示另扩专用语法。更新 [zil.md](zil.md)。
- **下一次只复核受影响部分**　已有证据按上方固定版本复用。ZUI #4 与 #6 还相交于核心实现及测试，#3 和 #6 相交于核心测试。提前指定一人整合共享文件，保留双方用例。不要整文件覆盖，也不要把未放行的依赖带入主线。
