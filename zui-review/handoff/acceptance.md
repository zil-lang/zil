# ZUI 与 ZIL 第十九轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/447d73de70c757b93089caa4a60a8ddffc9c63b2/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/447d73de70c757b93089caa4a60a8ddffc9c63b2/zui-review/handoff/zil.md) · [第十八轮](https://github.com/zil-lang/zil/blob/5d04d18dc3853d775a5255b349871788a7b965eb/zui-review/handoff/acceptance.md)

**[#11](https://github.com/zil-lang/zui/pull/11) 已按授权合入。[#9](https://github.com/zil-lang/zui/pull/9)、[#7](https://github.com/zil-lang/zui/pull/7)、[#12](https://github.com/zil-lang/zui/pull/12) 在下表版本允许合并。** #12 解决了上轮的宿主编译失败和回读缺少边界校验的问题。当前最重要的两项后续工作是修正画面导出的颜色编码，以及减少局部交互时重复的样式处理。两项在当前主线均有对应代码，独立推进。

已读交接 `447d73de70c757b93089caa4a60a8ddffc9c63b2`。三项均指向 ZUI main `fbb998a5f9560ca9945df119f95e050af158249b`，Linux、Windows 共 6/6 检查通过，无自动合并和阻断评审。本页只更新验收与后续建议。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 9 | fbb998a5f9560ca9945df119f95e050af158249b | 43da758af91a574bc944152eff0173b9c4e9a1f8 | 允许合并 | 补丁未变，文件树与上轮预计算一致，平台包 39/39，新组合的宿主中文编辑与缩放通过 |
| zil-lang/zui | 7 | fbb998a5f9560ca9945df119f95e050af158249b | 54def12009328f283674b8bf4a976b04a6dbd6bf | 允许合并 | 补丁未变，新组合在 Chromium 156 与原生端 11 步行为一致，锁定撤焦与中间插入均正确 |
| zil-lang/zui | 12 | fbb998a5f9560ca9945df119f95e050af158249b | fd7046c263927742e3d0344420fd81558277127b | 允许合并 | 宿主迁移后消除 43 处诊断，租约与容量检查通过，独立复跑后端 14/14、宿主 6/6，组合六张画面均与基线一致 |
<!-- merge-gate:end -->

## 合入与交接

**GM ① 按 #9 → #7 → #12 合入。** #9 和 #7 沿用 ZIL `13c78349` 收口。#12 最后切换工具链，方便独立回退。每次合入前依[共同工作流](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)运行 [check_merge.py](check_merge.py)，核对完整检查和评审，锁定 `--match-head-commit`。**首项合入后，余项须按新基线补签。** 下表是使用独立 Git 索引所得的文件树，供增量比对。树吻合时只核对版本、受影响依赖和 CI，无需重复本轮全部演示。

| 从 `fbb998a5` 开始累计合入 | 预期文件树 SHA |
|---|---|
| #9 | `32656a95308e5e7f07b9b0ac1c643ccb400e7b3f` |
| #9 + #7 | `a907e0f3622b286b63af038c3af933fc7627ce67` |
| #9 + #7 + #12 | `cf9974b6481d8c6ce7faabd28262aca19c084445` |

#12 PR 正文仍引用旧头 `5d9e71d6` 的五文件和宿主 1 项检查。请 GM ① 同步为本轮六文件、宿主 6 项和当前回退范围。回执记录实际合入提交、文件树与主线 CI。如需回退，单独反向 PR，#12 同时恢复工具链固定版本。

## 进展与两项优先工作

### W2 · 检查真实画面时发现暗部被压黑

[设计 §5.4](https://github.com/zil-lang/zil/blob/447d73de70c757b93089caa4a60a8ddffc9c63b2/zui-review/v0.6.2/zui-design-v0.6.2.md#L417) 和[已有 2D 用例](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_2d/test_2d.zil#L7-L20)都给出明确参照。为排除字体及主题差异，在 #12 独立诊断副本的[首帧 DrawList](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/apps/vulkan_hud_host/main.zil#L894-L904)追加一块不透明黑底和同尺寸 50% 白色，逻辑矩形为 `(405,322,32,24)`，100% 缩放。同一份记录分别交给软件表面和 Vulkan 宿主。取不受边缘抗锯齿影响的内部像素。

| 首帧位置 | 软件表面 sRGB 导出 | Vulkan 当前 PPM |
|---|---|---|
| 样本中心 (422,333) | (188,188,188) | (128,128,128) |
| 原面板背景 (400,305) | (21,27,36) | (2,3,4) |
| 原滑杆内部 (90,133) | (0,105,205) | (0,36,156) |

0.5 在线性 UNORM 中读到 128 合理。偏差发生在把线性回读字节直接当成可见颜色时。[软件表面](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_2d/lib.zil#L1358-L1369)会先转 sRGB。[现有主线目标](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/apps/vulkan_hud_host/vulkan_host_ctx.zil#L794)为 RGBA8 UNORM，[主线导出](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1607-L1634)和[本轮导出](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1420-L1448)函数逐字节相同。[另一处导出](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L4798-L4828)也直接复制 RGB。此结论限于当前离屏捕获，不能据此推断真实显示器或外部引擎都偏暗。

**GM ① 请单独修复。** 保留原始读回供布局、混合与数值检查，明确目标编码和最终显示转换的归属。线性目标导出可视图时做一次正确转换，已有 sRGB 编码的目标避免重复处理。借用宿主通道时尊重宿主后处理，勿在每个 UI 着色器里单独提亮。沿用上述单个样本与现有面板，另查暗部量化损失。先把可见输出做准，再扩展世界空间面板、遮挡与反向命中。

### W1 · 响应式绑定已能跳过，样式路径仍逐节点工作

独立副本在首帧建树后保持同一环境、无输入，再调用一次 [build_draw_list](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_settings_panel/lib.zil#L1514-L1524)。读取工作台与样式注册表已有计数器的差值。**17 个节点，绑定检查 0，布局 0，重新解析 0，样式缓存命中仍为 17。** 该动作模拟宿主要求重绘静态面板，不推断空闲系统会主动渲染。

[绑定游标](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_controls/lib.zil#L5370-L5397)能快速返回，但[面板同步](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_settings_panel/lib.zil#L1482-L1492)仍调用[全树样式遍历](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_controls/lib.zil#L3641-L3676)，对可见节点[复制词串并求值](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_controls/lib.zil#L3333-L3352)。[缓存命中](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_style/lib.zil#L2271-L2287)仍要对词串计算哈希、搜索和比较。零重解析不能证明按需更新。

**GM ① 可与颜色修复并行。** 优先让框架复用未变节点的已解析样式，按主题、规则版本、环境、状态和动态参数失效。缓存索引可能随淘汰移动，不能把裸下标长期挂在节点上。保留焦点、光标、禁用态和主题变化。先看静态重绘与单滑杆变化能省多少复制和求值，不要求跳过宿主规定的绘制。设置工作台仍[持有一组节点编号与待布局状态](https://github.com/zil-lang/zui/blob/fbb998a5f9560ca9945df119f95e050af158249b/packages/zui_settings_panel/lib.zil#L205-L240)，继续把通用同步责任从业务层下沉。**GM ②** 对照同一调用检查已有借用与缓存接口能否消掉复制，优先给可直接采用的最小改法，无明确阻碍无需改语言。

## 本轮授权依据

- **W2 · #11**　已核对 [fbb998a5](https://github.com/zil-lang/zui/commit/fbb998a5f9560ca9945df119f95e050af158249b)、授权候选 `728a96fa` 与上轮预测，三者文件树均为 `26ac3d73aa1c8acafa114a60392fb35189f4d3b2`。[合入后主线 2/2 通过](https://github.com/zil-lang/zui/actions/runs/53235708504)。
- **W2 · #12**　[Linux 266/266](https://github.com/zil-lang/zui/actions/runs/53237944726/job/164866250539)。从 [ZIL ec372719](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0) 构建编译器。独立运行 Vulkan 后端 O2 14/14 和交互宿主 6/6，含双等待失败、重试恢复、设备丢失和提交失败。宿主[分别装载两张强类型函数表并处理缺失入口](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/apps/vulkan_hud_host/vulkan_host_ctx.zil#L837-L871)，共享相同的 C 结构，提交与等待仍归宿主。[回读](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L2465-L2499)先验 [Prepared 租约](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L2563-L2583)、已写数量和容量，再计算字节数。[回归](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/test_vulkan_backend.zil#L1380-L1507)覆盖 128 B 矩形和 64 B 字形字节对照、错代、超量、已提交、已完成和取消。
- **ZIL 净收益**　[上传前检查](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L2700-L2716)先于图集变更。[字形循环](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L2808-L2845)已删去临时实例向量，矩形一次批量复制，字形逐个写入映射区。[正式实现](https://github.com/zil-lang/zui/blob/fd7046c263927742e3d0344420fd81558277127b/packages/zui_vulkan_backend/lib.zil#L189-L210)按值传 64 B 结构，和 GM ② 的共享借用示例有差别。认可去掉临时向量与手工 ABI 的收益，不把隔离原型的倍数当成正式性能，不承诺整个准备过程零分配。
- **组合运行**　按表中第三棵树构建，Linux x64、Clang 19 O2、llvmpipe 软件 Vulkan。独立批绘、静态 HUD、交互 HUD 共六张原始 PPM 与上轮对应文件逐字节一致。交互宿主提交、完成、回收各 4 次，退出在途 0。ZUI 创建设备、提交、结束宿主通道的次数均为 0。切换刷新选项时面板内 3,388 像素变化，外部 0。滑杆 200 → 330，中文提交 1 次，125% 缩放无缺字降级。120 Hz 是选项值，实体 GPU、窗口交换链与外部引擎接入仍待实证。
- **W3、W5 · #9、#7**　相对各自主线的二进制补丁与上轮逐字节一致。[#9 Linux 276/276，平台 39/39](https://github.com/zil-lang/zui/actions/runs/53235747792/job/164859223854)，[#7 Linux 273/273](https://github.com/zil-lang/zui/actions/runs/53235750305/job/164859232161)。本地组合运行 Chromium 156、DOM 模型和无 WebView 的原生离屏宿主，复用[同一个 TS 组件](https://github.com/zil-lang/zui/blob/54def12009328f283674b8bf4a976b04a6dbd6bf/examples/ts_same_source/settings_card.ts#L1-L45)。11 步一致，中间插入得到“渲新染”，锁定撤焦，解锁后宽度到 240 px，原生建树 1 次、增量更新 7 次。跨端留白、色值及控件外观仍有差异。下一步把同一字段接真实系统中文输入和读屏。当前只证明可移植子集与所测交互。
- **W4 · ZIL**　主线仍为 `ec372719`，无开放 PR，仅 [#341](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 开放。保留 Windows 清理失败与断电持久性边界。预发行标签 [v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`，#12 只将 ZUI CI 固定到新源码提交。没有发布或上游合入动作。
