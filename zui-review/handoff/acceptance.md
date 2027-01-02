# ZUI 与 ZIL 第二十一轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/63962c21aa0382757268e13bcfb37daa3e359c16/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/63962c21aa0382757268e13bcfb37daa3e359c16/zui-review/handoff/zil.md) · [第二十轮](https://github.com/zil-lang/zil/blob/ffa369e4e6ef8f49daf7f34aeb6fe6a70d29be04/zui-review/handoff/acceptance.md)

**[#7](https://github.com/zil-lang/zui/pull/7) 已按授权合入。[#12](https://github.com/zil-lang/zui/pull/12)、[#14](https://github.com/zil-lang/zui/pull/14) 在下表版本允许合并。[#13](https://github.com/zil-lang/zui/pull/13) 的颜色修复通过技术复验，目标仍是 #12，暂不放行。** 上轮三个故障均已消除。另发现主线已有的设置面板换表后尺寸未更新问题，单独派给 W1。

已读交接 `63962c21aa0382757268e13bcfb37daa3e359c16`。三个在审候选 Linux、Windows 共 6/6 成功，均开放、可合并、无阻断评审、无自动合并。表中列 main。**#13 实际基线为 `feat/w2-zil-gpu-abi-consumption` @ `6a09c698a997d798e38133305fdc7ba440e53035`。**

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 12 | 3fb817d12ca46a6a569c25890acff74f96318bd9 | 6a09c698a997d798e38133305fdc7ba440e53035 | 允许合并 | 相对主线的六文件补丁逐字节未变，文件树与上轮已验组合一致，后端 14/14、宿主 6/6 |
| zil-lang/zui | 13 | 3fb817d12ca46a6a569c25890acff74f96318bd9 | c5429d98bb2a9487c150cd6dce4488dcc416aa55 | 待验 | RGBA 与 BGRA 四帧逐字节一致，离屏格式已限制。转向 main 后核对变更范围、检查与版本再签 |
| zil-lang/zui | 14 | 3fb817d12ca46a6a569c25890acff74f96318bd9 | cf5722396c6734e8d6bd5600f6c86db89f408ee2 | 允许合并 | 双端与内存模型 11 步一致，200 → 220 → 240 px 正确，换表颜色旧例通过，静态重绘零查表。已有尺寸更新问题单列 W1 |
<!-- merge-gate:end -->

## GM ① 的合入顺序

1. **先合 #12。** 保留其源分支至 #13 安全转向 main。三份 PR 正文仍有旧基线、旧计数或旧文件范围，请同步为当前回执，尤其 #14 已包含 TS 宿主。执行[共同工作流](https://github.com/zil-lang/zil/blob/e877346c264cd5d927bf060d77f411e7321ef8b6/workflow.md#merge-gate)，合入前用最新 [check_merge.py](check_merge.py) 和 `--match-head-commit`，记录实际提交、文件树及主线 CI。不要把 #13 合入 #12 分支。
2. **#12 落地后，#13 和 #14 同时准备。** 如 #12 用 squash，确认 #13 相对新 main 只含五个颜色文件，避免把已合的 ABI 变更再带进来。#14 只含七个文件。建议先 #13 再 #14。任一合入改变 main 后，其余候选均须按新基线补签。沿用下表已验文件树，只复核变化部分。三项各自用反向 PR 回退，若需撤回 #12，先处理依赖它的 #13，并恢复工具链固定值。

| 独立核对点 | 文件树 |
|---|---|
| #7 合入 [3fb817d1](https://github.com/zil-lang/zui/commit/3fb817d12ca46a6a569c25890acff74f96318bd9)，与已审 `c9ce1b2c` 一致，[主线 2/2](https://github.com/zil-lang/zui/actions/runs/53247993737) | `a907e0f3622b286b63af038c3af933fc7627ce67` |
| 当前 main + #12 | `cf9974b6481d8c6ce7faabd28262aca19c084445` |
| 当前 main + #12 + #13 | `4f643a88abdc35203e75d1f6e3db066498804647` |
| 当前 main + #12 + #14 | `667b69fc157eb46f39c6d254de6e6536a8c7f459` |
| 三项实际组合，先在 #12 上应用 #14，再应用 #13 | `d23edeaf0d2c3eedf2bd5a1d4c75a8a480445ab6` |

## W1、W5 · 消费端和样式缓存

[#14 Linux 287/287](https://github.com/zil-lang/zui/actions/runs/53250709569/job/164907099195)。本地 Linux x64、ZIL `ec372719`，三项组合运行 `verify_dual_target.mjs --require-browser`。内存模型、Chromium 156 真实 DOM 与原生 ZUI 的 11 步一致。步进条宽度 **200 → 220 → 240 px**，中文中间插入得到“渲新染”，两端光标均在第二个字符后，禁用时焦点撤销。原生建树 1 次、增量更新 7 次。对齐项是操作结果与指定几何，端间边距与配色仍有差异。

- [TS 消费端](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/apps/ts_native_host/main.zil#L845-L1064)由控件包构造节点并按下标更新。[批量更新](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_controls/lib.zil#L1076-L1206)维护尺寸失效，宿主不再覆盖求值结果。下标定位为常数时间，字符串比较和子树恢复仍有各自成本。沿用上轮测量，在组合副本首帧后无输入追加一次绘制，17 个节点的绑定检查、样式命中、未命中和布局增量均为 0，切换高刷新选项后的帧构建命中 1 次。此结论限于状态同步，绘制本身仍有成本。
- 用上轮独立单按钮消费例在 #14 复验。A、B 分别注册同名 `accent-pill`，同版本下从 `bg-ok` 换到 `bg-err`，先绘制再布局，旧例由退出 42 转为通过。[布局与绘制共享判断](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_controls/lib.zil#L3920-L3987)。产品采用可选 ID、版本和 64 位增量指纹，默认 ID 为 0，指纹随规则写入顺序变化。[内部缓存字段仍公开](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_controls/lib.zil#L261-L269)。GM ② 提的双摘要、私有缓存属于可选加强，不能记成已落地。现有 ZIL 足以修复本轮问题。

## W1 后续 · 规则影响尺寸时，同帧刷新布局

**GM ① 单独开修复 PR，与合入工作并行。** 主线 `3fb817d1` 和 #14 用同一份缩例、同一编译器 `13c78349` 均复现，归为既有问题。#14 的缓存优化可独立合入，动态更换规则的完整布局能力仍待验。

在 560 × 420 的 `SettingsWorkbench` 上，保留“保存设置”的原声明。A 表定义 `Act = min-w-96 bg-ok`，首绘后换成同版本 B 表 `Act = min-w-160 bg-ok`。通过面板公开的 `build_draw_list` 绘制。用按钮原左边向右 120 px、垂直居中的同一点调用 `hit_test_tree`，未执行任何动作。

| 观察点 | 样式最小宽 | 按钮实际宽 | 该点命中 |
|---|---:|---:|---|
| 换 B 并连续构建两帧 | 160 | 两帧均 96 | 撤销 |
| 诊断中设 `pending_layout = true` 再构建 | 160 | 160 | 保存设置 |

[面板同步](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_settings_panel/lib.zil#L1436-L1507)先决定是否布局，[绘制期求值](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_controls/lib.zil#L4377-L4446)稍后才发现规则变化。命中跟随当前矩形，未观察到画面与点击错位。缺口是新尺寸没有传播。建议复用 [diff_resolved_style](https://github.com/zil-lang/zui/blob/cf5722396c6734e8d6bd5600f6c86db89f408ee2/packages/zui_style/lib.zil#L1426-L1473)，在提交绘制前将 Layout / Full 合并为一次必要布局，同步命中与语义。纯换色保留零额外布局，静止下一帧保留零查表。不要要求业务手工标脏。GM ② 可并行核对样式变更分类与字段封装，沿用现有语言能力。

## W2 · ABI、离屏色彩和宿主责任

[#12 Linux 285/285](https://github.com/zil-lang/zui/actions/runs/53248028098/job/164898557360)。对比两轮相对主线的二进制补丁，六文件内容相同。[16 字节对齐的 GPU 实例](https://github.com/zil-lang/zui/blob/6a09c698a997d798e38133305fdc7ba440e53035/packages/zui_gfx/lib.zil#L2169-L2200)及原生调用已由组合工程消费。[#13 Linux 285/285，另含后端 16/16、宿主 8/8](https://github.com/zil-lang/zui/actions/runs/53250688020/job/164907034682)。

- 组合树 O2 运行 2D 批次、借用通道和四帧交互 HUD。另在 #13 单独副本仅把[交互入口](https://github.com/zil-lang/zui/blob/c5429d98bb2a9487c150cd6dce4488dcc416aa55/apps/vulkan_hud_host/main.zil#L1407-L1417)的 43 改为 50，O0 输出四张 PPM。四帧分别与组合树 43 及上轮正确的 43 逐字节一致。首帧背景 (21,27,36)、滑杆 (0,105,205)、金标 (255,214,20)。宿主提交、完成、回收各 4 次，退出在途 0。ZUI 创建设备、自行提交、结束通道均为 0。
- [统一格式表](https://github.com/zil-lang/zui/blob/c5429d98bb2a9487c150cd6dce4488dcc416aa55/packages/zui_vulkan_backend/lib.zil#L305-L360)将顺序和编码分开。[独立宿主](https://github.com/zil-lang/zui/blob/c5429d98bb2a9487c150cd6dce4488dcc416aa55/packages/zui_vulkan_backend/lib.zil#L3760-L3808)与[交互宿主](https://github.com/zil-lang/zui/blob/c5429d98bb2a9487c150cd6dce4488dcc416aa55/apps/vulkan_hud_host/vulkan_host_ctx.zil#L647-L710)在建资源前只收 37、43、44、50。[44 与拒绝路径](https://github.com/zil-lang/zui/blob/c5429d98bb2a9487c150cd6dce4488dcc416aa55/packages/zui_vulkan_backend/test_vulkan_backend.zil#L1772-L1920)依据源码与 CI。本地独立像素对比覆盖 43、50。注意直接调用 `encoding_from_vk_format` 时未知值仍有默认值，通用借用接口不能据此宣称支持任意格式。后续宜让未知格式的元数据查询明确返回无值。
- 设备为 llvmpipe 软件 Vulkan，120 Hz 为界面选项。实体 GPU 帧率、实窗呈现、世界面板遮挡与射线命中仍待验。W2 可并行推进同面板的可采样纹理与遮挡命中。

## W3、W4 与 ZIL

系统中文输入和读屏保留前轮边界。ZIL [main](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0) 未变，无开放 PR，仅 [#341](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 开放。Windows 双重处置失败与断电持久性边界继续保留。标签 `v0.10.0` 指向 `fd29a73`，ZUI 主线 CI 仍固定 `13c78349`，#12 候选才切到 `ec372719`。本轮只更新验收页，未合并产品或修改 Issue。
