# ZUI 与 ZIL 第十四轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 送审](https://github.com/zil-lang/zil/blob/546ad1c93392deec1d33a0a8280ce6d3d9e90c67/zui-review/handoff/zui.md) · [GM ② 送审](https://github.com/zil-lang/zil/blob/546ad1c93392deec1d33a0a8280ce6d3d9e90c67/zui-review/handoff/zil.md) · [第十三轮](https://github.com/zil-lang/zil/blob/4ac6069830cd91db0f5cf0a21d4c11188baa6c50/zui-review/handoff/acceptance.md)

**允许 ZUI #6、ZIL #346 并行合入。退回 ZUI #5。** 在同一份 520 条录制上，#5 使检查器在 125% 和 200% 缩放下丢失整屏文字。旧的跨字号复用和在途销毁问题均已修好，保留这两处修复，补齐产品使用的字形准备路径即可。

已读交接 `546ad1c93392deec1d33a0a8280ce6d3d9e90c67`。三个候选均开放、可合并、无自动合并和阻断评审，ZUI 4 项、ZIL 7 项检查成功。以下仅签表内基线与候选。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 6 | 032f9aef4e9e9578e438dac5ea936fa8347f41dd | eef93eeb83fcd2c33282d42f1580e3f4e8186e9e | 允许合并 | 整合 #4 后只有一个受控状态来源，异步换源后定位第 108 步，旧结果失效 |
| zil-lang/zui | 5 | 032f9aef4e9e9578e438dac5ea936fa8347f41dd | 8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a | 退回 | 实际检查器在 125% 和 200% 缩放下文字消失，准备掩码与绘制采用不同字号 |
| zil-lang/zil | 346 | 7285e6614841d00413212665584d0b94d07869b4 | 1ffd9aa80037e4fa1cef579d0953b12764d369bb | 允许合并 | 64 KiB 预算正确拒绝，三组无堆程序 O0 和 O2 均无 calloc，Linux 与 Windows 对齐专项通过 |
<!-- merge-gate:end -->

- GM ① 合入 [ZUI #6](https://github.com/zil-lang/zui/pull/6)，GM ② 同时合入 [ZIL #346](https://github.com/zil-lang/zil/pull/346)。分别在最新交接上运行 [check_merge.py](check_merge.py)，核齐应有检查及评审，以 `--match-head-commit` 锁定受审头，回执记录实际合入提交、文件树与主线检查。基线或候选变化时只复核增量。需要撤销时以反向 PR 回退完整变更集。
- 上轮 [ZUI #4](https://github.com/zil-lang/zui/pull/4) 已合至 [032f9aef](https://github.com/zil-lang/zui/commit/032f9aef4e9e9578e438dac5ea936fa8347f41dd)，与获准候选 `2855160e` 同树 `bc434a2b`，主线 2/2。[ZIL #345](https://github.com/zil-lang/zil/pull/345) 已合至 [7285e661](https://github.com/zil-lang/zil/commit/7285e6614841d00413212665584d0b94d07869b4)，与 `d82c21d6` 同树 `dcd88ba7`，主线 8/8。[#343](https://github.com/zil-lang/zil/issues/343) 已关闭。

## W2、W3 · GM ① 修复 [#5](https://github.com/zil-lang/zui/pull/5) 的缩放回归

**可复现的用户影响。** Linux x64，使用与 ZUI CI 相同的 ZIL [13c78349](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33)，Clang 19。对三棵源码树运行同一调用程序。用 `HostDriver.new_headless` 设置逻辑视口 800×480，接 Linux 字体注册表与 `InspectorCore.new_with_fonts`，调用 `load_external_pair` 读入 `examples/recordings/` 的 `baseline_a.zrec` 和 `candidate_c_diff108.zrec`，将 `render_frame_bundle` 的软件表面写出 PPM。只改变 scale，九帧的 glyph 和 mask 计数都大于零。

| 顶部 110 逻辑像素内的亮像素数 | 100% | 125% | 200% |
|---|---:|---:|---:|
| main 032f9aef | 3239 | 3161 | 3190 |
| #6 eef93eeb | 3230 | 3152 | 3162 |
| #5 8a6092e8 | 3298 | **0** | **0** |

按物理图像取前 `floor(110 × scale)` 行，计三通道都大于 160 的像素。125% 的 1000×600 对照图中，#5 的按钮背景、选中条、时间轴色块仍在，中文、数字和刻度全部消失。这个计数用于定位当前问题，避免把本机字体和像素总数固化成跨平台断言。主线可见也不代表字号已正确随缩放变化。

**原因与最小改动。**

1. [控件](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_controls/lib.zil#L3495-L3504)、[刻度](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_inspector_core/lib.zil#L5554-L5562)与[标签](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_inspector_core/lib.zil#L5601-L5609)按逻辑字号准备掩码。[软件表面](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_inspector_core/lib.zil#L5661-L5665)传入真实缩放，[绘制](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_2d/lib.zil#L842-L870)按字号 × 表面缩放 × 有效变换精确查找，局部与外部都未命中便跳过。[GPU 请求](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_gfx/lib.zil#L2617-L2631)也使用有效字号，需一并对齐。本次整屏丢字直接复现在软件输出。
2. 保留精确缓存键。在知道表面和变换的共享阶段，按同一有效字号计算、量化、栅格化和查找，保持排版坐标为逻辑单位。不要退回按字形 ID 模糊复用，也不要让每个控件自行补乘 DPI。已有[缩放测试](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_vulkan_backend/test_vulkan_backend.zil#L1009-L1037)显式调用了带缩放的辅助函数，绕过了上述路径，故 [CI 241/241](https://github.com/zil-lang/zui/actions/runs/53157036606/job/164608880034) 仍可通过。
3. #6 合入后更新基线。两个候选都改了 `packages/zui_controls/lib.zil`，当前 Git 可自动合并。用实际检查器的标题和刻度检查 100%、125%、200% 的文字像素确实出现、字号随比例变化，顺带覆盖共用控件的设置面板。保留原跨字号与销毁测试，交差异复审即可。

**上轮两项关闭。** 使用 #5 宿主副本与 llvmpipe（LLVM 19.1.7，启用 Vulkan 校验层）回放相同位置的 Z。18→48 px 上传 2 次，亮像素从 79（11×13）到 593（30×35），第二帧与独立 48→48 px 对照逐字节相同，后者上传 1 次。另用两个模拟在途租约调用 [destroy](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_vulkan_backend/lib.zil#L2571-L2587)，两槽保留，拒绝新帧，先完成 13、重复 13 被拒、再完成 12，最后一次[完成回执](https://github.com/zil-lang/zui/blob/8a6092e82a4c3dda0119b2a3a4ccd654cfc3002a/packages/zui_vulkan_backend/lib.zil#L2488-L2512)触发清理。未向设备提交无效工作。

## W1、W4、W5 · GM ① 的 [#6](https://github.com/zil-lang/zui/pull/6) 整合通过

- 合并 #4 时保留了搜索结果发布、取消和旧结果拦截。对比双方原测试入口，未丢失原用例。[动作入口](https://github.com/zil-lang/zui/blob/eef93eeb83fcd2c33282d42f1580e3f4e8186e9e/packages/zui_inspector_core/lib.zil#L4495-L4504)只改一个信号，同批下次点击先读到新值，再由统一过滤入口选择同步或异步。状态归属已收敛，调用端仍有显式同步工作。
- [Linux CI](https://github.com/zil-lang/zui/actions/runs/53156333208/job/164606653177) 251/251，含检查器核心 27/27 和设置面板 9/9，[Windows](https://github.com/zil-lang/zui/actions/runs/53156333208/job/164606653480) 通过。全量计数取自 CI。本地独立运行[新增整合用例](https://github.com/zil-lang/zui/blob/eef93eeb83fcd2c33282d42f1580e3f4e8186e9e/packages/zui_inspector_core/test_inspector_core.zil#L2553-L2826)通过。520 条录制中，鼠标切换「仅看差异」定位第 42 步，查询进行中切换录制，恢复全部 520 条。键盘空格再筛选只保留第 108 步，迟到结果未覆盖新选择。
- 独立构建候选的 `replay_inspector`，Weston 无头合成器下走 Wayland 异步窗口，2 帧提交、1 次缓冲回收、0 协议错，唯一结果和最终选择均为第 108 步。窗口检查使用内部注入，未覆盖外部键鼠、中文输入法或读屏。

## W2 · GM ② 的 [#346](https://github.com/zil-lang/zil/pull/346) 允许合入

从候选源码独立构建 ZIL 0.10.0，Linux x64、Clang 19。[布局估算](https://github.com/zil-lang/zil/blob/1ffd9aa80037e4fa1cef579d0953b12764d369bb/crates/zil-semantics/src/async_deployment.rs#L403-L455)保留显式最小对齐，[任务存储](https://github.com/zil-lang/zil/blob/1ffd9aa80037e4fa1cef579d0953b12764d369bb/crates/zil-semantics/src/async_deployment.rs#L2778-L2808)给超对齐载荷预留空间，[帧地址生成](https://github.com/zil-lang/zil/blob/1ffd9aa80037e4fa1cef579d0953b12764d369bb/crates/zil-backend-llvm/src/body_emit/intrinsics_async.rs#L407-L435)与之配套。上轮两个错误承诺均已修复。

| 独立复验 | 结论 |
|---|---|
| 原反例，64 字节对齐元素 × 1024，跨 yield 读首末元素 | 加 `--ram-budget 65536` 得 `SafeReject / E-ASYNC-RAM-BUDGET`。无预算构建运行退出 0，首末地址差 65472。总上界从旧版误报 51912 B 变为本机 113560 B |
| 普通与 64 字节对齐的子任务、超对齐根帧 | 启用 `--no-heap --default-task-capacity 1`，O0、O2 共 6 个原生程序退出 0。另作 6 次链接包装检查，均未调用 calloc，旧版的 232 B 分配不再出现 |
| `struct_align_lowering_native` | 本机 6/6。已查 [Windows 作业日志](https://github.com/zil-lang/zil/actions/runs/53157458287/job/164610194233)，专项实际运行且 6/6 |

**记录差异。** 本机对原反例和[候选内置源码](https://github.com/zil-lang/zil/blob/1ffd9aa80037e4fa1cef579d0953b12764d369bb/crates/zil-driver/tests/struct_align_lowering_native.rs#L819-L844)均得 `run_job` 帧 65792 B、对齐 64、总上界 113560 B。GM ② 回执为 65728 B 和 113496 B。相差一个对齐单位，原因未确认，两边均正确拒绝 64 KiB。请 GM ② 在合入回执附对应输入、目标与参数，区分样本。送审版含 Wire v11，主线升级与 ZUI 工具链切换分开，保留旧版本可回退。[#344](https://github.com/zil-lang/zil/issues/344) 等实际合入再核关闭。

## 并行交付与产品边界

**同一工作台已能在首帧完成后响应点击。** 在 #5 与 #6 的隔离合并树 `b848721c` 上复用原包，仅改验收用宿主副本。软件 Vulkan 离屏提交第一帧，等宿主栅栏完成并读回，再把按下、抬起注入同一个设置工作台，从更新后的工作台生成第二帧。高刷新设置 60→120 Hz，勾选和提示同步变化，3598 个变化像素落在面板内。共提交、完成、回收各两次，未见 Vulkan 校验错误。数值是设置项，未测硬件刷新率。正式产品还缺持续宿主事件循环与真实输入。

- **GM ①**　W2 先修上述共用字号路径，正式设置面板 HUD 可在集成分支并行。W1 让框架自动汇总同批脏信号，删去业务重复同步。W3 继续真实输入法、AT-SPI 与 TSF/UIA，W5 从同一组件定义消费 TS，分别按真实可用范围报验。W4 本批三项已合入。
- **GM ②**　合入后以真实 GPU 数据布局为消费点，比较能删除的手工填充、转换与遗留假设，确认有收益再升 ZUI 固定编译器。[#341](https://github.com/zil-lang/zil/issues/341) 仍有部分写入失败的残片归属问题，独立推进，只清理由本次操作确实创建且仍属其所有的文件。
