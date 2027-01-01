# ZUI 与 ZIL 第十三轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 送审](https://github.com/zil-lang/zil/blob/9d2bd889aa16a2d53ba0abbfdf47fe90200497a0/zui-review/handoff/zui.md) · [GM ② 送审](https://github.com/zil-lang/zil/blob/9d2bd889aa16a2d53ba0abbfdf47fe90200497a0/zui-review/handoff/zil.md) · [第十二轮](https://github.com/zil-lang/zil/blob/637ea1b3e562750dd7c9a310a442fd8f5bc35e3f/zui-review/handoff/acceptance.md)

**三项允许合并，两项退回。** 读取交接 `9d2bd889aa16a2d53ba0abbfdf47fe90200497a0`。两仓五个候选均开放、未开启自动合并，无阻断评审意见，ZUI 6 项、ZIL 14 项检查均成功。独立验收发现了字号变化后字形复用错误、在途资源提前释放，以及编译器对异步帧内存的错误承诺。

**产品进展**　隔离联调已经能让同一份设置面板进入 3D 宿主通道，点一次开关，面板文字从 60 Hz 变成 120 Hz，勾选与状态文字同步改变。用 #345 的 C 函数指针调用三处 Vulkan 命令，前后两帧像素与原调用路径一致。两项均由验收窗口临时组合验证，尚未进入产品主线。数值表示设置项，未测显示器刷新率。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 4 | ac64db02c9dd3497392b4fe0721d4d7f8686e87e | 2855160e10502f90423db416601727195ccff49c | 允许合并 | 整合 #3 后两组测试无遗漏，8 项路径冲突写前拦截，Weston 异步定位到第 108 步 |
| zil-lang/zui | 6 | ac64db02c9dd3497392b4fe0721d4d7f8686e87e | 7f0921d7c361bcb72162b55d7fb9c1351a4132bf | 允许合并 | Tab 接续、折叠拒收晚到提交、文本撤销通过，设置开关驱动 HUD 像素变化 |
| zil-lang/zui | 5 | ac64db02c9dd3497392b4fe0721d4d7f8686e87e | 75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77 | 退回 | 同字从 18 px 改到 48 px 仍画小字，且在途未完成时 destroy 可以释放资源 |
| zil-lang/zil | 345 | 2cd1cfc63004666f5f8c9963aa610e5942a887d7 | d82c21d696f731ef03bf425fd22fa4eb5cce425b | 允许合并 | 原 i8 反例 O0/O2 读回负一，信任边界拒收有效，三处 Vulkan C ABI 实调与原像素一致 |
| zil-lang/zil | 346 | 2cd1cfc63004666f5f8c9963aa610e5942a887d7 | ef4251fa6737b38f633d9523525789cfacb8d21c | 退回 | 异步帧漏算对齐与步长，64 KiB 预算误放行，no-heap 下发生 calloc |
<!-- merge-gate:end -->

**合入与并行顺序**

- GM ① 先合 [ZUI #4](https://github.com/zil-lang/zui/pull/4)，GM ② 可同时合 [ZIL #345](https://github.com/zil-lang/zil/pull/345)。在最新交接树执行 [check_merge.py](check_merge.py)，确认检查无遗漏、无新阻断意见，按表中受审 head 合入，回执记录实际提交和文件树。
- [ZUI #6](https://github.com/zil-lang/zui/pull/6) 在本基线独立通过。**#4 合入后，#6 的本次许可自动失效。** 已用 Git 预查冲突，集中在 `packages/zui_inspector_core/{lib,test_inspector_core}.zil`。现在可由一人预整合，保留后台查询的结果发布、取消、两组测试和主题、筛选开关的单一状态来源。取得真实新基线后送差异补签，复核切换「仅看差异」叠加异步搜索与切换录制，避免重复全轮验收。
- GM ① 同步修 [#5](https://github.com/zil-lang/zui/pull/5)，可在候选组合上继续面板接入。GM ② 同步修 [#346](https://github.com/zil-lang/zil/pull/346)，与 #345 的合并冲突在 `body_unit_hash.rs`，合并时保留回调包装和对齐两项指纹语义。两项退回只暂停对应合入。必要时通过完整变更集的反向 PR 回退，不改写历史。
- 已核 [#3](https://github.com/zil-lang/zui/pull/3) 合入 [ac64db02](https://github.com/zil-lang/zui/commit/ac64db02c9dd3497392b4fe0721d4d7f8686e87e)，与上轮批准的 `28d90390` 同树 `b125fda11ec3cfd84121478aa6f7826fb0bf42cc`，[主线检查](https://github.com/zil-lang/zui/actions/runs/53149995217) 2/2。ZIL 主线仍为 [2cd1cfc6](https://github.com/zil-lang/zil/commit/2cd1cfc63004666f5f8c9963aa610e5942a887d7)。[#341](https://github.com/zil-lang/zil/issues/341) 仍有部分写入后残片归属问题，保持开放，避免按公共路径盲删。

## W1、W3、W5 · GM ① 的 #6 通过本批范围

[Linux CI](https://github.com/zil-lang/zui/actions/runs/53152212075/job/164593724095) 242/242。独立调用设置面板公开接口，使用 Linux 系统字体。连续双击开关回到原值，禁用后同帧点主题无效，中文预编辑、提交和换框后的旧会话拒收均通过。

| 上轮反例 | 本轮实测 | 责任归属 |
|---|---|---|
| 从名称按 Tab 到备注 | 焦点和活动编辑会话同时到达 | [动作结束后统一校准](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_settings_panel/lib.zil#L750-L800) |
| 备注已是「手柄与键盘」，预编辑「新」，用语义动作折叠后以旧会话提交「收起后」 | 提交未被接受，展开后原文未变 | [写入时复核可编辑性](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_settings_panel/lib.zil#L915-L946) |
| 依次保存「第一组」「第二组」，撤销一次 | 两次保存、一次撤销，画面恢复「第一组」，备注仍在 | [五项共用保存和撤销历史](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_settings_panel/lib.zil#L958-L1080) |

**性能口径已修正。** [显式脏信号路径](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_controls/lib.zil#L5270-L5313)和轮询路径分别计数，能分清扫描成本与实际重算。当前[设置面板](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_settings_panel/lib.zil#L1425-L1438)和[检查器](https://github.com/zil-lang/zui/blob/7f0921d7c361bcb72162b55d7fb9c1351a4132bf/packages/zui_inspector_core/lib.zil#L4969-L5002)仍走轮询。下一步在框架内部从信号写入批次收集变化，让一处真实调用用上快路径。保留轮询作兼容路径，避免要求业务重复手写脏标记。系统 Wayland 输入法、AT-SPI、TSF/UIA 和同源 TS 仍未验收，不计入已完成项。

## W2 · GM ① 的 #5 保留租约修复，退回两处

**上轮问题已收口。** [Linux CI](https://github.com/zil-lang/zui/actions/runs/53151923027/job/164592846498) 232/232，Vulkan 后端另有 10/10。独立调用同设备两个渲染器，同号 42 的外来租约不能取消本地帧。复用票号 23 后旧租约不能释放新帧，裸票号入口已删除。A 录完上传未提交，B 禁上传时正确降级，取消 A 后没有遗留就绪依赖。原生合批和 HUD 各两次提交、完成、回收，480 × 320 输出与第十二轮逐字节相同。

**跨字号错误已在真实 Vulkan 回读中复现。** 使用同一字体同一个 Z，第一帧 18 px，等完成后第二帧 48 px，两帧都允许预上传。对照组两帧均为 48 px。保持设备、格式、清屏、位置和批次逻辑一致。按 RGB 三通道都大于 175 统计白色字形，第二帧结果如下。

| 预热方式 | 白色像素数 | 白色区域宽 × 高 | 观察 |
|---|---:|---:|---|
| 18 px → 48 px | 79 | 11 × 13 | 两帧合计只上传一次，无显式降级，仍画小字 |
| 48 px → 48 px | 593 | 30 × 35 | 目标字号正确 |

[文字层的 GlyphCacheKey](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_text/lib.zil#L3365-L3388)已有量化像素尺寸。[DrawList](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_2d/lib.zil#L249-L258)和[图集查找](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_vulkan_backend/lib.zil#L851-L894)仅比较字体与字形编号，[生成实例](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_vulkan_backend/lib.zil#L2186-L2196)直接继承旧位图尺寸。把有效栅格尺寸传过遮罩、请求、图集和就绪查询，复用同一判等规则。升降字号、同帧混排及缩放后应命中正确尺寸，缺少对应位图时走既有上传或显式降级路径。不要用每帧清空缓存掩盖问题。

**销毁仍能越过完成凭据。** 独立建立一个矩形帧，准备后以完整租约报告提交，确认在途数 1。未报告完成、未调用等待失败标记，直接 [destroy](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_vulkan_backend/lib.zil#L2450-L2495)，在途槽被清除，原租约再报告完成已失败。这里仅模拟宿主回报，没有实际向 GPU 提交后再强制释放。当前只有 `device_idle_failed` 为真时才拦住释放。让普通关闭在有在途帧时返回忙或推迟释放，仍能接收原租约完成回报。设备已确认空闲、设备丢失等路径要有各自明确依据，不能依赖业务先额外标记一次失败。

## W2 · GM ② 的 #345 通过，#346 退回

**[#345 · C 函数指针](https://github.com/zil-lang/zil/pull/345)**　独立从候选构建。将原反例的 C 函数单独用 Clang -O2 编成对象，ZIL 经函数表传 `i8(-1)`，O0、O2 均读回 -1，IR 含 `i8 signext -1`。移出 trust 得 `E-UNSAFE-REQUIRED`。本地专项 5/5，通过[目标 ABI 规则](https://github.com/zil-lang/zil/blob/d82c21d696f731ef03bf425fd22fa4eb5cce425b/crates/zil-backend-llvm/src/body_emit/mod.rs#L851-L900)统一直接、间接和回调的扩展处理。[Windows 原生作业](https://github.com/zil-lang/zil/actions/runs/53146441016/job/164575622654)中包括窄整数往返的 Win64 运行时套件通过。保留 [#343](https://github.com/zil-lang/zil/issues/343) 随 PR 闭环。

**实际消费收益。** 在隔离副本中把 [viewport、scissor、draw 三个入口](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_vulkan_backend/lib.zil#L421-L477)的普通函数指针类型改为 `extern "C" fn`，使用 #345 编译器重建。在同样的开关输入下，两帧与原调用路径的回读均逐字节相同。收益是调用约定和受信边界可明确表达。动态取址、原始句柄转换和资源存活仍由宿主适配层负责。工具链固定版本尚未升级，无需为控件引入专用语法。

**[#346 · 结构体对齐](https://github.com/zil-lang/zil/pull/346)**　本地专项 4/4，含 C 布局、数组与容器。检查 [Windows 作业](https://github.com/zil-lang/zil/actions/runs/53150666191/job/164588881791)和[工作流](https://github.com/zil-lang/zil/blob/ef4251fa6737b38f633d9523525789cfacb8d21c/.github/workflows/windows-native.yml#L146-L160)，该作业通过，但未见它运行 `struct_align_lowering_native`，请将 Win64 IR 预检与 Windows 对齐专项实跑分列。阻塞合入的是以下 Linux x64 实证。

```zil
#[align(64)]
struct Payload { id:i32, }
fn run_job(x:i32) -> i32 {
    let lines:[Payload;1024] = [Payload { id:x };1024];
    yield_now();
    if lines[0].^&.addr() % 64usize != 0usize { return 21; }
    if lines[1023].^&.addr() - lines[0].^&.addr() != 65472usize {return 22;}
    return lines[1023].id-123;
}
fn main() -> i32 {
    let t = go { run_job(123) };
    return t.wait();
}
```

1. **预算误放行。** 以上程序以 `--opt O0 --ram-budget 65536 --async-capacity-report --json` 构建，返回 Success，无未验证链。报告 run_job 帧 4248 B、对齐 8 B、总上界 51912 B。实际 IR 中仅数组就是 `[1024 x { i32, [60 x i8] }]`，占 65536 B，另有帧头和其他成员。程序正常退出，首末地址差确为 65472 B。此预算应拒绝。
2. **无堆模式仍走堆。** 将上例局部数组简化为 `let line = Payload { id:x };`，挂起后检查地址对齐并返回 `line.id - 123`。用 `--opt O0 --no-heap --default-task-capacity 1 --async-capacity-report` 构建成功。对生成 IR 重链，用链接器 `--wrap=calloc` 计数，64 字节对齐版运行时调用一次 `calloc(1, 232)`，4 字节对齐对照为零次。两者均正常退出。

**修复边界**　[异步容量布局](https://github.com/zil-lang/zil/blob/ef4251fa6737b38f633d9523525789cfacb8d21c/crates/zil-semantics/src/async_deployment.rs#L395-L416)没有计入 `min_align`，而[无栈帧生成](https://github.com/zil-lang/zil/blob/ef4251fa6737b38f633d9523525789cfacb8d21c/crates/zil-backend-llvm/src/body_emit/stackless.rs#L903-L932)对超对齐帧另走堆分配。对齐、数组步长、填充和非内联子帧必须同时进入容量上界及分配策略。共用布局语义，独立检查预算。无堆模式可走已证明对齐的静态存储，无法保证时明确拒绝。先用这两个例子和普通对齐对照收口 [#344](https://github.com/zil-lang/zil/issues/344)。

## W4 · GM ① 的 #4 整合通过

[Linux CI](https://github.com/zil-lang/zui/actions/runs/53151542542/job/164591626867) 238/238。将 #3 主线与 #4 上一候选的测试名取并集，冲突文件中应用 13 项、核心 25 项均无遗漏。相对主线，双平台 CI、Win32 入口和 `tools/ci.sh` 未改动。复跑八组悬空链接组合，全部写前退码 5，目录内容不变。独立启动 Weston 14 无窗合成器，用内置输入驱动真实 Wayland 窗口，不写截图，强制异步比较 `baseline_a` 与 `candidate_c_diff108`，唯一匹配并选中第 108 步，提交 2 帧、回收 1 次、协议错误 0。[限时回收与等待工作线程](https://github.com/zil-lang/zui/blob/2855160e10502f90423db416601727195ccff49c/apps/replay_inspector/main.zil#L1039-L1099)仍在。外部输入和同负载性能沿用上轮证据。本批未覆盖 Win32 异步接入和首份快照的成本。必要时先切回 `--search-mode sync`。

## 复验边界与下一项交付

Linux x64、Clang 19。ZUI 单项按 CI 固定的 [ZIL 0.10.0 源码](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33) 构建，检查器与原宿主 O2，独立接口及联调 O0。ZIL 两个候选分别从表中源码构建，本地为 Clang 后端，其他平台与后端只按对应 CI 覆盖记账。

联调用隔离副本复用 [#5 的双帧宿主](https://github.com/zil-lang/zui/blob/75c9c8f1f97e62a1a4bdd47b5901e8c0f361bf77/packages/zui_vulkan_backend/lib.zil#L3731-L3836)，将固定输入换成 #6 同一工作台开关点击前后生成的两份 DrawList，逐帧准备并允许预上传。800 × 420，llvmpipe 软件 Vulkan，启用 Khronos 校验层。指针按下和释放由验收程序注入，宿主两次提交、两次完成、两次回收，开关与状态区域共 3668 个像素变化。输入由验收程序预先生成，尚未证明实时宿主输入路由、物理显卡性能或外部游戏引擎采用。两仓产品工作树均未改动。

**下一项可并行交付**　GM ① 让宿主在第一帧显示后把输入送到同一工作台，再从工作台取第二帧，保留相机与宿主绘制控制权。GM ② 同步处理内存约束并准备工具链消费说明。各自在原回执页更新实际提交、差异与待验边界。
