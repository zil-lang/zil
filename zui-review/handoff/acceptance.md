# ZUI 与 ZIL 第十五轮独立验收

[共同入口](README.md) · [五条工作线与判据](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/8a09c63b28591cce898ba72687d8890c18c475a1/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/8a09c63b28591cce898ba72687d8890c18c475a1/zui-review/handoff/zil.md) · [第十四轮](https://github.com/zil-lang/zil/blob/34fb5d51cc6682f5f4485bcaf564ebdd274c4ef6/zui-review/handoff/acceptance.md)

**本轮可合入 ZUI #5。其余五项各有一处以上需要修订，继续并行。** 检查器高 DPI 文字已恢复。优先消除 #9 的跨字段误写、#347 的残片与权限回归，以及 #10 在设备等待失败时误回收的风险。#8 保留自动同步，去掉隐藏遍历。#7 保留原生端，把真实浏览器消费和目前的对象模型验证分开。

已读交接 `8a09c63b28591cce898ba72687d8890c18c475a1`。两个仓库共 6 个开放候选，17 项检查成功，无自动合并和阻断评审。#10 的实际目标是 #5 分支，表中列出其真实父版本，不能据此合入 main。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 5 | e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2 | e444580d815e3d031f7c63619eb198a5852cb1cb | 允许合并 | 同录制四档缩放文字及刻度恢复，Linux 257 项、Vulkan 13 项、宿主 1 项通过 |
| zil-lang/zui | 7 | e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2 | e1754091dbf1f5006469de0e44a65d3c7b5833fd | 退回 | Web 走内存模型和静态 HTML，步进宽度没有应用到网页，CI 宣称的 DOM 等价未成立 |
| zil-lang/zui | 8 | e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2 | b95800ca9caf7a9fd3330664bb7bb91c7cece1fd | 退回 | 空闲同步先全量统计绑定，计数为零仍随表长增长，合入 #5 后需保留两侧测试 |
| zil-lang/zui | 9 | e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2 | 7e89acd74b8f85707010e449bc7c877bc6ae2190 | 退回 | 已复现旧输入写入新字段，同会话 done 序号错位处理也违反协议 |
| zil-lang/zui | 10 | e444580d815e3d031f7c63619eb198a5852cb1cb | 44c0ad58726186429314ea7686f8f0bc64126291 | 退回 | 叠在 #5 上，四帧交互通过，但双重等待失败仍通知完成，部分失败分支遗留票据 |
| zil-lang/zil | 347 | 16cb3d34f3dded39d36bec8e43eaccccf497ee74 | 00bcce5e69539112b2479453c28f5627dc7832dd | 退回 | 父目录仅写和搜索时回归，匿名暂存不可用时原残片重现，发布后关闭错误仍需明确契约 |
<!-- merge-gate:end -->

- GM ① 在最新交接运行 [check_merge.py](check_merge.py)，核齐应有检查及意见，用 `--match-head-commit` 锁定 #5，合入回执附主线提交、文件树与检查。保留 #10 工作分支，避免丢失叠层。基线或候选变更后只补验受影响的增量。需要回退时对完整变更集开反向 PR。
- 核对上轮 [ZUI #6](https://github.com/zil-lang/zui/pull/6) 已合至 [e8804e04](https://github.com/zil-lang/zui/commit/e8804e04b7b868ddcee1ee16b603ab9dd7ca63e2)，与获准 `eef93eeb` 同树 `c2855cab`，主线 2/2。[ZIL #346](https://github.com/zil-lang/zil/pull/346) 已合至 [16cb3d34](https://github.com/zil-lang/zil/commit/16cb3d34f3dded39d36bec8e43eaccccf497ee74)，与获准 `1ffd9aa8` 同树 `3a856173`，主线 8/8，[#344](https://github.com/zil-lang/zil/issues/344) 已关闭。

## W2、W3 · GM ① 的 [#5](https://github.com/zil-lang/zui/pull/5) 通过

从 [CI 对应编译器 13c78349](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33) 构建，Linux x64、Clang 19。沿用上轮 800×480 逻辑视口、Linux 字体、`baseline_a.zrec` 与 `candidate_c_diff108.zrec`，直接读 `InspectorCore.render_frame_bundle` 的软件输出，增加 150% 对照。目检搜索、按钮、列表、详情、中文轨道和时间刻度，四档均可读。

| 缩放 | 实际尺寸 | 顶部 110 逻辑像素内亮点 | 底部 125 逻辑像素内亮点 |
|---|---|---:|---:|
| 100% | 800×480 | 3287 | 1790 |
| 125% | 1000×600 | 5407 | 2795 |
| 150% | 1200×720 | 7695 | 3858 |
| 200% | 1600×960 | 15116 | 6943 |

三通道均大于 160，顶部 125% 和 200% 在上轮候选均为 0。数值只用来复现本机回归。[控件](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/packages/zui_controls/lib.zil#L3817-L3869)、[检查器](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/packages/zui_inspector_core/lib.zil#L5786-L5789)、[设置面板](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/packages/zui_settings_panel/lib.zil#L1506-L1517)已共享确定目标后的字形准备，[字形收集](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/packages/zui_2d/lib.zil#L482-L534)与绘制按相同有效字号和变换查找。保留精确键与延迟销毁。[Linux 日志](https://github.com/zil-lang/zui/actions/runs/53166768480/job/164639478111)核到 257/257、13/13、1/1，含实际 Lavapipe 测试。[超时调整](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/.github/workflows/ci.yml#L96-L110)只针对两个软件 Vulkan 测试入口，未删断言。

**测试隔离跟进。** [两帧测试](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/apps/vulkan_hud_host/test_vulkan_hud.zil#L8-L17)预删固定临时文件，[四帧测试](https://github.com/zil-lang/zui/blob/44c0ad58726186429314ea7686f8f0bc64126291/apps/vulkan_hud_host/test_vulkan_hud.zil#L55-L68)又增加四个。两次并发本地运行可能互相删除结果。GM ① 在 #10 一并改用每次运行独占的临时目录，只清理本次产物。产品默认入口不主动导出这批文件。

## W2 · GM ① 的 [#10](https://github.com/zil-lang/zui/pull/10) 保留交互成果，修复失败路径

**实际运行。** 独立从候选构建正式宿主，开启 Vulkan 校验层，以 `--interactive-hud` 在 llvmpipe LLVM 19.1.7 上离屏读回 4 帧。点击后设置 60→120 Hz，面板内 3388 像素变化，外部 0。再拖动宽度 200→330，提交“极速画质”，拖动相机，最后切到 125%。前景金标四帧保留，缺字降级 0，提交、完成、回收各 4，关停在途 0。是宿主脚本注入和软件 Vulkan，未覆盖系统输入法、持续窗口交换链或物理 GPU 性能。

**阻断来自代码审查。** [宿主等待](https://github.com/zil-lang/zui/blob/44c0ad58726186429314ea7686f8f0bc64126291/apps/vulkan_hud_host/vulkan_host_ctx.zil#L1294-L1313)在栅栏等待失败后忽略 `wait_device_idle()` 结果，仍然调用 `on_host_fence_completed`。如果两次都失败，这会把未确认完成的槽回收、图集提升为已提交。[关停](https://github.com/zil-lang/zui/blob/44c0ad58726186429314ea7686f8f0bc64126291/apps/vulkan_hud_host/main.zil#L837-L844)也忽略等待结果。对照 [#5 已有处理](https://github.com/zil-lang/zui/blob/e444580d815e3d031f7c63619eb198a5852cb1cb/packages/zui_vulkan_backend/lib.zil#L3411-L3427)，只有栅栏成功或设备确认空闲才能正常完成。无法确认时保留在途归属，设备确已丢失走专门的清理路径。此次没有向真实设备提交无效工作。

[建票到提交](https://github.com/zil-lang/zui/blob/44c0ad58726186429314ea7686f8f0bc64126291/apps/vulkan_hud_host/main.zil#L757-L814)还需区分未提交、已提交未确认、完成。建票后开始录制或准备失败直接返回，实际队列提交失败也没有对应的上层票据收尾。用可控返回值走一次提交失败和双等待失败即可，前者不能耗尽槽位，后者不能计成功。#5 合入后把 #10 独有改动（当前为 `7a757c2` 与后续修复）放到实际新 main 上，核对四文件差异后重送。

## W1 · GM ① 的 [#8](https://github.com/zil-lang/zui/pull/8) 保留自动收集，修正全量扫描

[CI 255/255](https://github.com/zil-lang/zui/actions/runs/53164941137/job/164633730601)。同图多游标、日志压缩后全量恢复，以及设置面板合并重复的提交、撤销、重做同步有直接价值。问题出在 [同步入口](https://github.com/zil-lang/zui/blob/b95800ca9caf7a9fd3330664bb7bb91c7cece1fd/packages/zui_controls/lib.zil#L5298-L5327)先调用 [active_binding_count](https://github.com/zil-lang/zui/blob/b95800ca9caf7a9fd3330664bb7bb91c7cece1fd/packages/zui_controls/lib.zil#L314-L323) 遍历所有绑定，然后才判断空闲。计数只统计后面的求值，漏掉前面的全表读取。

独立用公开接口构造同一树，每按钮绑定一个不同布尔信号，初次同步后不再写。Linux x64、Clang 19、O2，每档连续调用 2 万次，取三轮单次均值的中位数，报告均为 `bindings_scanned=0`。8、256、2048 个绑定分别约 **14、173、1779 ns/次**。这里只测空闲同步，不外推应用帧率。

在注册、撤销与解绑时维护有效数量，或让完整统计只在显式诊断时计算。[未命中查桶](https://github.com/zil-lang/zui/blob/b95800ca9caf7a9fd3330664bb7bb91c7cece1fd/packages/zui_controls/lib.zil#L4492-L4517)会扫所有桶，[逐项去重](https://github.com/zil-lang/zui/blob/b95800ca9caf7a9fd3330664bb7bb91c7cece1fd/packages/zui_core/lib.zil#L1170-L1178)在 K 个不同信号时可达 O(K²)。对同图两个互不相关的树，未订阅信号应廉价跳过，按槽位与代次去重。保留游标和自动同步，复验空闲、无关写和单处写即可。Git 试合发现 #5 与 #8 在 `zui_inspector_core/test_inspector_core.zil`、`zui_settings_panel/test_settings_panel.zil` 有内容冲突，两侧新增用例都保留。

## W3 · GM ① 的 [#9](https://github.com/zil-lang/zui/pull/9) 先保证中文只写入原字段

[CI 256/256](https://github.com/zil-lang/zui/actions/runs/53164948150/job/164633752618)。在[候选自带 socketpair 例](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/test_linux.zil#L2231-L2258)的独立副本中仅替换交互尾段，原包不变。A 收到 `enter → commit_string("甲") → done(1)`，先解码排队。禁用并提交 A，启用、同步有独立 SessionId 和 BindingId、内容为“乙”的 B。调用 `pump_text_input_session(B)`，实得应用 1 次、B 变成 **“乙甲”**。探针只在两个条件同时成立时退出 87，本机得到 87。

- [排队项](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/lib.zil#L5591-L5603)没有原会话和绑定，[消费](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/lib.zil#L7458-L7470)直接采用新字段的会话。按原视图、启用代次、编辑会话和绑定验活，焦点撤销时处理已排队和未完成两类事件。切换后重放上述次序，B 应仍为“乙”。
- **协议序号不能代替会话身份。** 对仍属于同一活动会话的编辑，[协议 v3 的 done 规则](https://github.com/wayland-mirror/wayland-protocols/blob/1.36/unstable/text-input/text-input-unstable-v3.xml#L422-L433)要求序号不同时照常应用编辑，暂缓更新对应协议对象状态并等待匹配序号。[当前判断](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/lib.zil#L6630-L6665)会丢弃整个批次，[原测试](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/test_linux.zil#L2478-L2504)恰把丢输入当成通过。两类场景分开修。
- [周边文字](https://github.com/zil-lang/zui/blob/7e89acd74b8f85707010e449bc7c877bc6ae2190/packages/zui_platform_linux/lib.zil#L7414-L7440)按 [4000 字节上限](https://github.com/wayland-mirror/wayland-protocols/blob/1.36/unstable/text-input/text-input-unstable-v3.xml#L141-L154) 围绕选择区按 UTF-8 边界截取并换算偏移，密码继续脱敏。套接字往返、D-Bus 探测与 TSF/UIA 辅助函数分层记录。真实系统组字、读屏和 COM 派发仍待验，可与本次修订并行。

## W5 · GM ① 的 [#7](https://github.com/zil-lang/zui/pull/7) 同源原生端有成果，Web 端缺真实消费

[CI 253/253](https://github.com/zil-lang/zui/actions/runs/53164687907/job/164632927899)，本机 Node 24.22.3 直接跑同一个 `settings_card.ts` 和原生宿主，九步脚本通过。中文“渲染”、锁定拒绝、原生宽度 200→240、三张 PPM 及拒绝不支持属性后版本不变均有证据。原生路径是进程外 Node 与无 WebView 的软件渲染。

[WebDomTarget](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/tools/ts_dual_target/dom_target.mjs#L98-L142)在 Map 存对象，[交互](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/tools/ts_dual_target/dom_target.mjs#L334-L376)直接调 handler，最终序列化 HTML。未挂载浏览器 DOM。[宽度写入](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/tools/ts_dual_target/dom_target.mjs#L180-L188)后未被渲染，生成的 HTML 只有“240px”文案，CSS 没有对应宽度。[断言](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/tools/ts_dual_target/verify_dual_target.mjs#L250-L260)只读原生布局，却报告两端完全一致。

保留现有模型快测，改正 README 与 CI 结论。可先拆成准确标注的原生和模型增量独立送审。完成 W5 时把同一组件挂到真实网页，用浏览器输入检查一次事件、焦点、锁定、中文值与实际布局宽度。原生端[每次提交重建控件树](https://github.com/zil-lang/zui/blob/e1754091dbf1f5006469de0e44a65d3c7b5833fd/apps/ts_native_host/main.zil#L550-L564)，同时确认无关更新不丢光标或焦点。

## W4 · GM ② 的 [#347](https://github.com/zil-lang/zil/pull/347) 保留匿名暂存，暂缓关闭 [#341](https://github.com/zil-lang/zil/issues/341)

从候选独立构建，Linux 原生文件专项 8/8，核到 [Windows 原生专项](https://github.com/zil-lang/zil/actions/runs/53163630155/job/164629595869) 7/7。以下使用候选测试内同一 8 字节写入程序，模式 0600。正常路径和权限例直接运行，另两项用链接包装模拟操作系统返回，未改标准库。

| 场景 | 观察到的结果 | 修订范围 |
|---|---|---|
| 支持匿名暂存，文件大小上限 4 B | 返回写失败，无残片，解除限制后重试成功 | 保留按句柄清理和独占发布 |
| Linux 父目录权限 0300，允许创建与搜索、不可列目录 | 上轮获准版成功，本候选未创建文件 | [打开父目录](https://github.com/zil-lang/zil/blob/00bcce5e69539112b2479453c28f5627dc7832dd/lib/std/fs.zil#L336-L353)新增不必要的读权限。改用只需搜索权限的目录句柄，例如 Linux O_PATH 组合，并保留原先可写场景 |
| 模拟匿名创建返回 EOPNOTSUPP，再限制 4 B | [回退](https://github.com/zil-lang/zil/blob/00bcce5e69539112b2479453c28f5627dc7832dd/lib/std/fs.zil#L380-L396)留下“1234”，重试 AlreadyExists | 回执已披露这一边界。严格暂存 API 不应静默公开半成品。无法保证时在创建目标前返回明确错误，兼容路径单独说明 |
| 模拟实际关闭后返回 EIO | [先链接后关闭](https://github.com/zil-lang/zil/blob/00bcce5e69539112b2479453c28f5627dc7832dd/lib/std/fs.zil#L269-L286)导致报错时目标已存在，读到 8 字节，重试 AlreadyExists | 区分发布前失败与已发布但关闭报错，避免引导调用者盲重试或按名字删除。未覆盖完整契约时改用 Refs，保留 Issue |

Windows 按句柄处置的方向保留。[两次处置均失败](https://github.com/zil-lang/zil/blob/00bcce5e69539112b2479453c28f5627dc7832dd/lib/std/windows/fs.zil#L67-L78)时无法承诺零残片。文档写清错误可见性和发布边界。禁止恢复按共享路径盲删的做法。

## 下一轮只补验差异

GM ① 优先合 #5。#9 会话、#8 绑定、#7 双端与 #10 宿主可以同时修订。GM ② 独立处理 #347，另与 GM ① 对照 GPU 批次字段偏移、字节步长、显式填充与 C 函数指针，验证能删掉哪些手工打包和转型再决定升版。不能只凭 16 字节对齐推定整个 ABI 等价。

上轮 64 B 报告差异已独立复现。对获准 #346 同一编译器，简版和带首末地址检查版的总上界分别为 113496 B、113560 B，帧大小 65728 B、65792 B。差异来自输入样本，关闭这项核对。源码合入、发行包和下游采用仍分别记录。
