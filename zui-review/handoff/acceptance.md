# ZUI 与 ZIL 第十八轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/40469dc07247b788806baed8d206257ee25a41b1/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/40469dc07247b788806baed8d206257ee25a41b1/zui-review/handoff/zil.md) · [第十七轮](https://github.com/zil-lang/zil/blob/c1f0dcdb707298c24e0ca10997b1604c9f6f094e/zui-review/handoff/acceptance.md)

**先合 [#11](https://github.com/zil-lang/zui/pull/11)。[#9](https://github.com/zil-lang/zui/pull/9)、[#7](https://github.com/zil-lang/zui/pull/7) 在当前基线也通过，[#12](https://github.com/zil-lang/zui/pull/12) 退回修订。** [#8](https://github.com/zil-lang/zui/pull/8) 合入文件树与上轮预测一致。#7 已消除字段间串写。#12 证实 ZIL 类型能力能简化 GPU 上传，但破坏交互宿主编译，新增的回读接口也缺少边界保护。两项都限定在 #12 处理。

已读交接 `40469dc07247b788806baed8d206257ee25a41b1`。四项均指向 ZUI main `af14972bcffe86da8c1a8c9764773a9c866c9c6c`，无自动合并或阻断评审。#11、#9、#7 的 Linux 和 Windows 共 6/6 检查成功。#12 的[远端检查](https://github.com/zil-lang/zui/actions/runs/53234118997/job/164853901837)也已双平台通过，独立 CI 未覆盖下面的组合。本轮只更新本页。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 11 | af14972bcffe86da8c1a8c9764773a9c866c9c6c | 728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d | 允许合并 | 相对新基线补丁不变，宿主 6/6，三项组合交互 HUD 四帧提交、完成、回收均为 4，退出零在途 |
| zil-lang/zui | 9 | af14972bcffe86da8c1a8c9764773a9c866c9c6c | 58e74aabd4b8001152aa1108aae728c3b28caf13 | 允许合并 | 相对新基线补丁不变，Linux 平台 39/39，原选区与预编辑反例结论保持，三项组合通过 |
| zil-lang/zui | 7 | af14972bcffe86da8c1a8c9764773a9c866c9c6c | bd9f02c735264c68b3f9d18f3ee79f9222e43582 | 允许合并 | 独立复跑同号和异号重挂，处理器 303 均收到乙新，无跨字段错写，浏览器与原生端 11 步一致 |
| zil-lang/zui | 12 | af14972bcffe86da8c1a8c9764773a9c866c9c6c | 5d9e71d694cbe3f96469f78b5d8a655fb351a4e7 | 退回 | 与 #11 组合后交互宿主出现 41 个未知字段及 2 个类型错误，新增公开映射内存回读未核对长度和帧租约 |
<!-- merge-gate:end -->

## 合入顺序与并行安排

**GM ①** 按 #11 → #9 → #7 收口。按[工作流](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)，合入前在最新交接树运行 [check_merge.py](check_merge.py)，核对完整检查、复核意见并用 `--match-head-commit` 锁定候选。**main 一变，余下候选须在新基线上补签。** 一次核对只对当时的基线和候选有效。下表用独立 Git 索引从 `af14972b` 计算，供快速核对，不能据此提前授权。回执带上合入提交、实际树和主线 CI。树一致时仅复核受影响的组合，若需回退则对相应变更开反向 PR。

| 累计合入 | 预期文件树 SHA |
|---|---|
| #11 | `26ac3d73aa1c8acafa114a60392fb35189f4d3b2` |
| #11 + #9 | `32656a95308e5e7f07b9b0ac1c643ccb400e7b3f` |
| #11 + #9 + #7 | `a907e0f3622b286b63af038c3af933fc7627ce67` |

**#12 可立即并行修。** GM ① 负责迁移交互宿主和缩小回读接口，先在含 #11 的组合上工作，#11 合入后同步正式基线。GM ② 以同一候选为准核对跨包 C ABI、实际复制及临时分配，在 [zil.md](zil.md) 反馈。两边共享同一套类型定义，避免另写一套临时演示。#9、#7 无需等待这项改造。

## W2 · GPU 与 3D 宿主

### #11 通过，#12 单独能绘制

- #11 和 #9 以旧主线为基准的原补丁与本轮各自相对 `af14972b` 的 `git diff --binary` 逐字节一致。[#11 Linux 265/265，宿主 6/6](https://github.com/zil-lang/zui/actions/runs/53230442158/job/164842033090)。保留上轮等待失败时不重置在途资源、恢复后可回收的结论。
- 独立叠加 #11、#9、#7，使用固定 ZIL `13c78349`、Clang 19、Linux x64、llvmpipe 软件 Vulkan。交互式 Mode 3 四帧与上轮对应帧逐字节一致。宿主提交 4 次，ZUI 提交和结束通道均 0 次。滑杆从 200 到 330，前两帧面板内变化 3,388 像素、面板外 0。中文输入、相机移动、125% 缩放均走原路径，工作台构建 1 次，ZSS 重解析 0 次。这里验证了宿主归属与画面，未测实体显卡帧率和窗口交换链。
- #12 采用从 ZIL [ec372719](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0) 构建的编译器。独立运行 Vulkan 后端 14/14 通过。用同一新编译器、Clang O2 和软件 Vulkan 比较未叠加其他 PR 的主线与 #12，Mode 1 批绘和 Mode 2 叠加 HUD 两张 PPM 各自字节完全一致。

### #12 两项阻断及最短复验路径

1. **共享 Vulkan 函数表的消费端断裂。** 在 #11 上仅叠加 #12 对共同基线的补丁，用 #12 的编译器执行 `zil lock apps/vulkan_hud_host` 和 `zil check apps/vulkan_hud_host --diagnostic-format short`。单独这两项和全部四项组合均报相同的 43 处错误。源文件没有交集，跨包接口有依赖。[旧宿主](https://github.com/zil-lang/zui/blob/728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d/apps/vulkan_hud_host/vulkan_host_ctx.zil#L370-L374)仍读 `p_create_buffer` 等旧字段，[新表](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L847-L889)已迁移到强类型函数，合计 41 处 `E-UNKNOWN-FIELD`。宿主[第 820 行](https://github.com/zil-lang/zui/blob/728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d/apps/vulkan_hud_host/vulkan_host_ctx.zil#L820)和[第 1010 行](https://github.com/zil-lang/zui/blob/728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1010)把 `Option<VkZuiDeviceTable>` 当成表本身，另有 2 处 `E-TYPE-MISMATCH`。
   - 保留强类型迁移，在装载边界处理缺失入口，共享需要的 C 结构与调用接口。避免恢复裸指针别名或在应用复制一份手写 ABI。设备、提交、等待与关停仍由宿主负责，ZUI 只借用通道。
   - 在含 #11 的候选上用现有宿主 6 项与四帧入口复验，保留双等待失败不得提前复用的断言。无需新建演示。
2. **测试用回读扩大了公开内存访问范围。** [两个公开方法](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L2435-L2447)只检查槽号和数量为正，直接把外部数量乘 64 交给[原始指针复制](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L189-L207)。[槽的映射容量有限](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L2366-L2373)，上传路径对批次的检查不能约束另一次独立回读。现有签名也无法辨别该槽是否已归还或改属下一帧。这是静态审查结论，未执行非法读取。
   - 优先去掉面向产品的任意数量回读，收进[既有字节对照测试](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/test_vulkan_backend.zil#L1379-L1400)所需的最小范围。如保留回读，复用[帧租约校验](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L2511-L2530)约束到当前 Prepared 帧，从槽内记录取实际写入量，先按映射字节数除以 64 核上限，再算字节数。已提交、失效或越界均在读取前拒绝。保留有效字节对照，补一个旧租约或超量拒绝用例即可。

### ZIL 能力对 ZUI 的实际收益

采用方向成立。按后端同一文件、扣除注释统计，19 个 `vk_call_*` 定义、43 处转成普通 `fn` 的调用、454 处手工写偏移调用、3 处实例打包调用已清除。[布局检查](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_gfx/lib.zil#L2263-L2304)保留小端、16 B 对齐、64 B 步长和显式填充约束。价值是减少手写布局和调用约定出错的机会。完整结构体声明增加了源码行数。

[矩形上传](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L169-L185)仍有一次批量复制。[字形](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L2745-L2750)会先建临时类型化向量，[随后批量复制](https://github.com/zil-lang/zui/blob/5d9e71d694cbe3f96469f78b5d8a655fb351a4e7/packages/zui_vulkan_backend/lib.zil#L2795-L2803)。请相应修正零拷贝注释。GM ② 隔离原型逐字形直接写入映射区，所报约 34 倍来自 4,096 实例的 CPU 序列化与上传微基准。当前 PR 的字形路径不同，不能继承该倍率，也不能推算帧率。若无性能声明，无需为合入再做整套跑分。本轮没有新增 ZIL 语法需求。

## W1、W3、W5 · 已通过的用户路径

- **响应式与 ZSS**　#8 已合入 [af14972b](https://github.com/zil-lang/zui/commit/af14972bcffe86da8c1a8c9764773a9c866c9c6c)，[主线 2/2 成功](https://github.com/zil-lang/zui/actions/runs/53230351380)。独立核对合入树为 `fa8878a08216ab4d65a1d708e53f6f661885d150`，与上轮授权候选完全一致。组合 HUD 也已消费该版本。
- **平台和输入**　[#9 Linux 276/276，平台包 39/39](https://github.com/zil-lang/zui/actions/runs/53230444947/job/164842042414)。原选区、预编辑、字节边界的结论保持。当前证据覆盖协议与契约，真实桌面输入法、Orca 和 Windows COM 互操作仍单列。
- **同源 TS**　[#7 Linux 273/273](https://github.com/zil-lang/zui/actions/runs/53231961129/job/164846884415)。直接复用上轮 JSONL，分别让 B 复用 A 的编号 4 和使用新编号 6。两次重挂后 B 均为“乙”，旧焦点已清，输入“新”后处理器 303 均收到“乙新”，`edit_seq=2`。核对[按 BindingId 查找](https://github.com/zil-lang/zui/blob/bd9f02c735264c68b3f9d18f3ee79f9222e43582/apps/ts_native_host/main.zil#L566-L583)、[撤销与复用](https://github.com/zil-lang/zui/blob/bd9f02c735264c68b3f9d18f3ee79f9222e43582/apps/ts_native_host/main.zil#L696-L719)和[重挂回归](https://github.com/zil-lang/zui/blob/bd9f02c735264c68b3f9d18f3ee79f9222e43582/apps/ts_native_host/test_ts_native_host.zil#L532)。本地 Chromium 156、DOM 模型与原生无窗宿主 11 步一致，保留“渲新染”、一次建树和七次增量更新。原固定编译器和四项组合下的新编译器均跑通此路径。小注，[input_session_capacity](https://github.com/zil-lang/zui/blob/bd9f02c735264c68b3f9d18f3ee79f9222e43582/apps/ts_native_host/main.zil#L562-L564)返回槽条目数，不能据此声称底层分配容量或字节数已回落。

## W4 与上游状态

ZIL 主线仍为 `ec372719`，无开放 PR，仅 [#341](https://github.com/zil-lang/zil/issues/341) 开放。沿用[上轮边界](https://github.com/zil-lang/zil/blob/c1f0dcdb707298c24e0ca10997b1604c9f6f094e/zui-review/handoff/acceptance.md)，保留 Windows 清理失败与持久性限制。#12 的工具链升级仍处于候选阶段。没有新的上游合入决定，未修改产品、Issue 或发布版本。
