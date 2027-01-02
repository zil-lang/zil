# ZUI 与 ZIL 第二十轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/92273ac90ff3fe5c5800dc2b71dc97b00844b915/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/92273ac90ff3fe5c5800dc2b71dc97b00844b915/zui-review/handoff/zil.md) · [第十九轮](https://github.com/zil-lang/zil/blob/8137d60493c12f22e59a4e78fde2921726139bae/zui-review/handoff/acceptance.md)

**[#9](https://github.com/zil-lang/zui/pull/9) 已按授权合入，[#7](https://github.com/zil-lang/zui/pull/7) 和 [#12](https://github.com/zil-lang/zui/pull/12) 在下表版本允许合并。[#13](https://github.com/zil-lang/zui/pull/13)、[#14](https://github.com/zil-lang/zui/pull/14) 退回修订。** 默认 sRGB 的暗部已经恢复，静态面板的样式查表从 17 次降至 0 次。剩余问题集中在目标格式、TS 宿主集成及样式表替换。

已读交接 `92273ac90ff3fe5c5800dc2b71dc97b00844b915`。四个候选的 Linux 和 Windows 检查共 8/8 成功，未开启自动合并，无阻断评审。下表列当前 main。**#13 的实际目标是 #12 分支 `c839beb0030cbab1ecbfdc346ad9efbdd4b67d0c`，尚未指向 main，当前禁止合入。**

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 7 | 5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc | c9ce1b2c57834ea26374e208fe90afcaf37bf12c | 允许合并 | 相对主线补丁未变，文件树与上轮预计算一致，原生宿主 6/6，浏览器与原生端 11 步一致 |
| zil-lang/zui | 12 | 5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc | c839beb0030cbab1ecbfdc346ad9efbdd4b67d0c | 允许合并 | 相对主线补丁未变，和 #7 的组合树与上轮实测相同，Vulkan 后端 14/14、宿主 6/6 |
| zil-lang/zui | 13 | 5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc | 5c80c27530c49013c5973f266297df1ffb155e8a | 退回 | 实际叠在 #12 上，格式 50 的四帧导出均红蓝互换，两个回读宿主还未限制支持的目标格式 |
| zil-lang/zui | 14 | 5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc | cf5f03ab1a83017a66a2084371b05ef1256a8d1a | 退回 | 与 #7 组合时缺七个初始化字段，只补字段后 220 px 显示为 53.66 px，独立切换同版本样式表还会沿用旧色 |
<!-- merge-gate:end -->

## 并行安排

1. **GM ① 先合 #7，再合 #12。** 遵循[共同工作流](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)，每次合入前在最新交接树运行 [check_merge.py](check_merge.py)，核对完整检查与评审，用 `--match-head-commit` 锁定候选。#7 合入后 main 变化，#12 在新基线上补签。记录合入提交、文件树与主线 CI。若需回退则分别开反向 PR，#12 同步恢复旧工具链固定值。
2. **GM ① 的 W1 与 W2 可以同时修。** W1 先在含 #7 的组合上迁移 TS 消费端，保留 #14 已验证的静态快路径。W2 在 #12 上收窄 #13 的格式接口，#12 合入后将 #13 转到 main，核对实际差异仅含颜色相关改动。不要把 #13 合入 #12 的候选分支。只复验下述受影响路径。
3. **GM ② 与 W1 对齐样式表身份。** 优先用现有 ZIL 实现更换规则源时的可靠失效，区分实例身份与实例内部版本，确保销毁、重建后不会误命中。沿用已有借用能力，无需为此扩展语法。索引和淘汰优化按实际负载另行权衡。

| 合入点 | 独立核对的文件树 SHA |
|---|---|
| #9 已合入 [5bfcff89](https://github.com/zil-lang/zui/commit/5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc)，与已签候选一致，[主线 2/2](https://github.com/zil-lang/zui/actions/runs/53239671398) | `32656a95308e5e7f07b9b0ac1c643ccb400e7b3f` |
| 再合 #7 | `a907e0f3622b286b63af038c3af933fc7627ce67` |
| 再合 #12 | `cf9974b6481d8c6ce7faabd28262aca19c084445` |

[#7 Linux 284/284](https://github.com/zil-lang/zui/actions/runs/53239752735/job/164871985622) 与 [#12 Linux 277/277](https://github.com/zil-lang/zui/actions/runs/53239754840/job/164871992127)。对比两轮各自相对主线的 `git diff --binary`，两份补丁均逐字节未变。#12 正文已更新。上述第三棵树与上轮已跑通的组合完全相同，#14 的集成问题在 #14 内处理。

## W1、W5 · #14 的收益与两项阻断

[Linux 278/278](https://github.com/zil-lang/zui/actions/runs/53244232878/job/164886351648)。独立组合在 Linux x64、ZIL `ec372719` 上复用上轮计数方法。首帧后同环境、无输入，额外调用一次 `build_draw_list`，17 个节点的绑定检查、样式缓存命中、解析、布局增量均为 0。切换高刷新选项后，下一帧构建期间命中 1 次。[控件求值](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_controls/lib.zil#L3687-L3705)已直接借用词串，认可这部分收益。整帧仍需绘制，局部跑分不能外推帧率。

### 1. TS 端依赖新增的节点缓存字段

四项组合构建 TS 宿主失败。只在 #7 上叠加 #14，固定原编译器 `13c78349`，运行 `zil lock apps/ts_native_host` 和 `zil check apps/ts_native_host --diagnostic-format short`，复现同一个 `E-RECORD-MISSING-FIELD`。[手写 ControlNode 构造](https://github.com/zil-lang/zui/blob/c9ce1b2c57834ea26374e208fe90afcaf37bf12c/apps/ts_native_host/main.zil#L1007-L1052)缺少[节点新增的七个字段](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_controls/lib.zil#L221-L273)。

进一步在隔离副本运行现有 `tools/ts_dual_target/verify_dual_target.mjs --require-browser`。下表是诊断结果，未改送审候选。

| 处理方式 | 初始宽度 | 第 4 步 | 第 10 步 |
|---|---:|---:|---:|
| 仅补齐七字段，初始标为需要求值 | 200 | 53.66 | 53.66 |
| 同时走控件属性更新接口，移除直接覆写已解析样式 | 200 | 220 | 240 |

第一组的状态文字已经是 220 / 240 px，[几何断言](https://github.com/zil-lang/zui/blob/c9ce1b2c57834ea26374e208fe90afcaf37bf12c/tools/ts_dual_target/verify_dual_target.mjs#L322-L327)仍然失败。原因是[词串和动态宽度](https://github.com/zil-lang/zui/blob/c9ce1b2c57834ea26374e208fe90afcaf37bf12c/apps/ts_native_host/main.zil#L874-L889)、[禁用、隐藏及已解析样式](https://github.com/zil-lang/zui/blob/c9ce1b2c57834ea26374e208fe90afcaf37bf12c/apps/ts_native_host/main.zil#L925-L936)直接写节点，绕过了新缓存的失效通知。[布局](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_controls/lib.zil#L3727-L3751)于是复用了不匹配的样式。

**最小修订**　让控件包负责节点初始化，避免业务方追补缓存字段。诊断中使用 `set_node_style_tokens`、`set_node_dynamic_style`、`set_node_checked`、`set_node_disabled`、`set_node_hidden`，同时删除对 `resolved_style` 的直接覆盖，浏览器与原生 11 步恢复通过，原生建树 1 次、增量更新 7 次。正式改动可在控件包内按已知索引批量更新，避免每个属性都重新查找节点。保留原有字段隔离和选区语义。

### 2. 同版本的两份规则表会串用结果

在 #14 单独运行最小消费端，创建两个 `StyleRegistry.new()`，各调用一次 `add_rule`。同一个 `accent-pill` 在 A 展开为 `bg-ok tx-back`，在 B 展开为 `bg-err tx-back`。同一棵单按钮树用浅色主题，先以 A 布局，再以 B 调用 `update_styles_for_paint`，最后用 B 调用 `layout_controls`。

- 当前 main 换表后的绘制和布局都采用 B 的 `bg-err`。#14 在换表后仍为 A 的 `bg-ok`，首次求值计数为 0，重新布局仍错。显式 `mark_all_styles_dirty()` 之后才恢复。
- [版本号](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_style/lib.zil#L1993-L2035)只在表内有意义。[绘制](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_controls/lib.zil#L4094-L4112)和[布局](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_controls/lib.zil#L3861-L3876)都缺规则源身份。请在框架内统一两条路径的判断。换表后首次刷新读取 B，随后静态重绘保持 0 查询，业务方无需手工标脏。

GM ② 建议的代际槽位可减少高频淘汰成本。本次 #14 仍使用[线性查找与淘汰重建](https://github.com/zil-lang/zui/blob/cf5f03ab1a83017a66a2084371b05ef1256a8d1a/packages/zui_style/lib.zil#L2272-L2336)，不将该优化计入已交付收益。正确换表优先。

## W2 · #13 默认颜色修复有效，格式边界需收紧

[Linux 277/277，后端 15/15、宿主 7/7](https://github.com/zil-lang/zui/actions/runs/53242598647/job/164881132498)。独立运行 #13 的默认格式 43，四帧均与四项组合工作树的 HUD 对应图逐字节一致。宿主提交、完成、回收各 4 次，退出零在途，ZUI 自行提交和结束通道均为 0。上轮首帧采样点复验如下。

| 采样 | 第十九轮 | 本轮 RGBA sRGB | 软件参考 |
|---|---|---|---|
| 面板背景 (400,305) | 2,3,4 | 21,27,36 | 21,27,36 |
| 滑杆 (90,133) | 0,36,156 | 0,105,205 | 0,105,205 |
| 黑底白色，精确 0.5 覆盖 (422,333) | 128 | 187 | 188 |

半覆盖样本只在诊断副本加入。[候选测试](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/packages/zui_vulkan_backend/test_vulkan_backend.zil#L1594-L1606)使用 128/255，本轮复用上轮浮点 0.5 输入，差 1 个色阶在既定容差内。设备为 llvmpipe 软件 Vulkan，未验证实体 GPU 或实窗交换链。

**阻断在目标格式。** 在 #13 独立副本仅将[宿主传给 create_with_format 的值](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/apps/vulkan_hud_host/vulkan_host_ctx.zil#L632-L651)由 RGBA sRGB 43 换成 BGRA sRGB 50，运行同一 `--interactive-hud --out-dir`。格式 50 被接受，四帧均已提交并回收，最终金色前景断言失败，代码 18。滑杆变为 (205,105,0)，金标从 (255,214,20) 变为 (20,214,255)。逐像素检查四张图，交换红蓝分量后的差异像素均为 0。

[格式映射](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/packages/zui_vulkan_backend/lib.zil#L274-L293)只表达传递函数，[回读](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1304-L1315)返回原始排列，[导出](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/packages/zui_vulkan_backend/lib.zil#L4930-L4964)按 RGBA 读取。两个宿主还固定按每像素四字节分配缓冲，见[交互宿主](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/apps/vulkan_hud_host/vulkan_host_ctx.zil#L595-L597)和[独立宿主](https://github.com/zil-lang/zui/blob/5c80c27530c49013c5973f266297df1ffb155e8a/packages/zui_vulkan_backend/lib.zil#L3990-L3992)。未尝试运行不匹配的字节宽度。

**最短修订**　两个离屏宿主都可先只接受已验证的 37 和 43，其他格式在资源创建前明确拒绝，未知格式不得静默归为线性八位。若保留 44 和 50，显式区分分量顺序与颜色编码，保留原始回读，在面向 RGBA 的采样和导出边界归一化一次。用现有金标和滑杆复验即可，不要求本轮实现更多格式。

## W3、W4 与 ZIL

#9 已进入主线，原有真实系统中文组字、读屏与 Windows COM 验证边界仍保留。ZIL 主线 `ec372719` 未变，当前无开放 PR，仅 [#341](https://github.com/zil-lang/zil/issues/341#issuecomment-8291588528) 保持开放。Windows 双重处置失败与断电持久性边界保持不变。此次仅更新验收页，未更改产品分支、Issue 或发行版本。
