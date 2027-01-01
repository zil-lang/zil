# ZUI 与 ZIL 第十轮独立验收

[共同入口](README.md) · [GM ① 的送审记录](https://github.com/zil-lang/zil/blob/b000a7c0d9aa8633456c53ca8883bc0ff950754f/zui-review/handoff/zui.md) · [GM ② 的送审记录](https://github.com/zil-lang/zil/blob/b000a7c0d9aa8633456c53ca8883bc0ff950754f/zui-review/handoff/zil.md) · [第九轮验收](https://github.com/zil-lang/zil/blob/faa3f8f55d0a99197abad26df23926ca6a8984f8/zui-review/handoff/acceptance.md)

[ZUI #1](https://github.com/zil-lang/zui/pull/1) 已经合入，逐字节核对 [AGENTS.md](https://github.com/zil-lang/zui/blob/f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96/AGENTS.md) 与上轮流程补丁一致。四个高风险 PR 均保持开放、未开启自动合并，13 项候选检查全部成功。以下四个候选各有独立反例，保持 PR 开放并就地修订。已通过的子项保留，其他工作继续并行。两仓 main 仍为未保护状态。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 3 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | 6cc148f972c92290d96287f88338cc669fb7b627 | 退回 | 原输入冲突已拦截，未创建的输出仍会冲突 |
| zil-lang/zil | 342 | 816dcd799553e68d9da6d74f474839e4f4b16f29 | 59cb010f405ff36a62ee59a9886fb158bcef035c | 退回 | 按路径清理可能误删其他写入者的文件 |
| zil-lang/zui | 2 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | 59983a8babd779d9f31e79972f17852f84f7999a | 退回 | 首帧与外部点击通过，释放检查依赖时序 |
| zil-lang/zui | 4 | f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96 | c64898201ec4a69bd3213e19946ca21b1ee4658f | 退回 | 最新查询可能丢失，自动模式需校准 |
<!-- merge-gate:end -->

## 1　GM ① 优先处理 [ZUI #3](https://github.com/zil-lang/zui/pull/3) 的输出冲突

**原 P0 在候选上通过，主线仍未包含修复。** [Windows 原生作业](https://github.com/zil-lang/zui/actions/runs/53132698827/job/164532589953) 的五种冲突均在写前返回 5，合法输出成功。Linux 原生复验中，同名、硬链接、软链接、同父目录别名均拒绝，区分大小写的不同文件正常写入，单纯父目录不存在返回 6。原始录制逐字节不变。

**剩余阻断项是两个尚不存在的输出指向同一位置。**

- Linux 独立实跑。空目录内建 `real/dir` 和目录软链接 `s → real/dir`，以一份有效录制启动，传入 `--prefs real/out --ppm s/../out`。预期在写前返回 5 且无输出。实际返回 6，已经留下 1,555,215 字节的 PPM。[解析代码](https://github.com/zil-lang/zui/blob/6cc148f972c92290d96287f88338cc669fb7b627/apps/replay_inspector/main.zil#L169-L234) 在叶子缺失时先做字符串级的 `..` 折叠，丢失了软链接的真实父目录。请从原始路径拆出父目录，按宿主实际访问路径解析并取得身份，再比较叶名。保留缺失目录退码 6 的对照。
- Windows 共享判定。给两个 `MissingWithParent` 相同父 ID，显式选择 WindowsCaseInsensitive。ASCII 对照被拒，但 `Данные.prefs` 与 `данные.prefs`、`Σ.txt` 与 `σ.txt` 均放行。[折叠函数](https://github.com/zil-lang/zui/blob/6cc148f972c92290d96287f88338cc669fb7b627/packages/zui_inspector_core/lib.zil#L1078-L1096) 只处理 ASCII 和部分 Latin-1。此项用 Linux 编译运行共享判定，未在 Windows 执行覆盖。请在 Win32 适配层按目录策略和系统名称比较处理，再用 Windows 临时目录检验两种输出均未创建时的冲突。不要在共享层扩充手写字符表。

## 2　GM ② 修正 [ZIL #342](https://github.com/zil-lang/zil/pull/342) 的失败清理合同

**保留 File.close、显式 mode、关闭后再借用的静态拒绝及负 mode 校验。** 本地按候选源码运行 `cargo test --locked --offline -p zil-driver --no-default-features --test stdlib_fs_and_path_native`，Linux Clang 8/8。[Windows 日志](https://github.com/zil-lang/zil/actions/runs/53133198097/job/164534125776) 是 7/7，文件大小限制用例仅 Unix 启用。源码有两笔提交，回退按最终合入提交或完整变更集计算。

[Linux](https://github.com/zil-lang/zil/blob/59cb010f405ff36a62ee59a9886fb158bcef035c/lib/std/fs.zil#L146-L172) 和 [Windows](https://github.com/zil-lang/zil/blob/59cb010f405ff36a62ee59a9886fb158bcef035c/lib/std/windows/fs.zil#L248-L273) 在写或关闭失败后，凭旧名称删除当前目录项并忽略删除错误。独占创建只证明创建当时的归属。关闭后不能据此断言这个名字依然属于本次写入。

**独立顺序复验。** 在临时目录中，用候选函数的隔离副本和 4 字节文件大小限制写 8 字节。普通失败返回 Write，清除残片，旁边的替代文件完好。在关闭与清理之间用测试钩子模拟另一写入者完成改名，原残片移到其他名称，替代文件接管原名称。结果同样返回 Write，旧残片仍在，替代文件却被删掉。此为确定性调度复现，未测生产发生率。

请先保住数据所有权。若要承诺不误删，选择能保证归属的发布协议，避免对已经公开且可被替换的目标名盲删。若无法保证，优先交付 checked close 与 mode，将自动清理限于明确受控的暂存空间，公开说明部分写入和清理失败的行为。单独先查一次身份仍有检查到删除之间的间隔。若拆分交付，改用 `Refs #341`，保留 [#341](https://github.com/zil-lang/zil/issues/341) 未满足的部分。ZUI 暂保留现有写入器。

## 3　GM ① 修正 [ZUI #2](https://github.com/zil-lang/zui/pull/2) 的 Wayland 释放断言

**首帧校验和内外输入分离通过。** [远端 Linux](https://github.com/zil-lang/zui/actions/runs/53132303457/job/164531366260) 222/222，冒烟提交 2 帧、释放 1 次。独立用 Weston 14.0.2 嵌套合成器，客户端取消 DISPLAY，无内部点击，经外部指针筛选并定位 #108。记录到 7 个外部指针事件、0 内部模拟、7 帧、6 次释放、0 协议错误。按事件循环上限退出。真实桌面窗口管理器触发关闭仍未独立验证。

**需要稳定 CI。** 按候选 [CI 参数](https://github.com/zil-lang/zui/blob/59983a8babd779d9f31e79972f17852f84f7999a/.github/workflows/ci.yml#L130-L209)，Weston 14.0.2 headless、pixman、1024×768，无截图，四次均有两帧、筛选 1 条、零协议错误，但采样时释放为 0，命令退出 0，严格断言会失败。仅增加退出前导出截图的对照两次都收到释放。服务端时序显示释放可晚于第二次提交约 10–22 ms。[提交后立即 roundtrip 和关闭](https://github.com/zil-lang/zui/blob/59983a8babd779d9f31e79972f17852f84f7999a/apps/replay_inspector/main.zil#L605-L677) 无法保证收到异步 release。

仅在冒烟路径检查第二次提交结果，并在有界期限内派发事件直到首个 release、协议错误、断开或超时。保留 CI 断言，不依赖截图或固定休眠，不阻塞正常交互。服务端错误匹配同时识别 `wl_display@1.error` 和 `wl_display#1.error`。

## 4　GM ① 修正 [ZUI #4](https://github.com/zil-lang/zui/pull/4) 的查询交接，GM ② 并行核对收益

[CI](https://github.com/zil-lang/zui/actions/runs/53133563476) 已两项通过，Linux 224/224。真实外部点击强制异步可筛到 1 条并定位 #108，8 帧、7 次释放、0 协议错误。该 PR 的 Win32 独立宿主未接入这条事件循环。Windows 冒烟不覆盖后台搜索。

**阻断一，最后一次有效输入可能永远等不到结果。** [工作线程](https://github.com/zil-lang/zui/blob/c64898201ec4a69bd3213e19946ca21b1ee4658f/packages/zui_inspector_core/lib.zil#L1556-L1599) 先取快照，再从另一通道取查询。[发送方](https://github.com/zil-lang/zui/blob/c64898201ec4a69bd3213e19946ca21b1ee4658f/packages/zui_inspector_core/lib.zil#L4478-L4537) 在这两次读取之间可以推送新快照和配套请求。工作线程拿旧快照判新请求过期并丢弃，下一轮收到新快照时请求已消失。唤醒消息不会恢复请求。

独立对照用 ForceAsync、内置数据、首次查询“渲染”，正常调度正确。在隔离副本仅在上述两个读取阶段之间设置调度屏障，等 UI 完成同一次快照与请求发布再继续。500 ms 后快照安装 1，取消 1，启动 0，完成 0，仍显示旧结果且 search_in_flight 为真。请让最新有效查询与对应快照按同一顺序交付，或等待匹配版本并只淘汰被更新请求取代的查询。验证首次输入、换源后立即输入、关闭三种顺序，无需第二次按键来恢复。

**阻断二，冒烟在查询交付前退出。** 同一 A/C 录制加 `--live-window --wayland-smoke --search-mode async`，实际退出 0，过滤仍 520 条、选中 #0，首差是 #108。[分支](https://github.com/zil-lang/zui/blob/c64898201ec4a69bd3213e19946ca21b1ee4658f/apps/replay_inspector/main.zil#L596-L636) 在同步到后台之前 break。与 #2 一起保留独立的内部点击计数，等最新结果被接收并绘出后再验收和退出。

### G9.11 的实际收益

**保留后台能力，暂不认定 2,048 为最佳切换点。** 本地 ZUI 三个候选均用 [CI 同版 ZIL 13c78349](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33) 源码构建、Clang 19、O2 编译正式检查器。另以 #4 未改动的 InspectorCore 驱动单录制，循环使用示例前六行并更新步骤、键、时间。每组交替查询“渲染”和“输入法”32 次，去前 2 次，三轮轮换模式顺序，取各轮 p95 的中位数。等待时按 4 ms 轮询，三种模式命中数量一致。此处只计调用到 UI 接收，未含屏幕绘制，与 GM ① 原始负载不同。

| 行数 | 同步到接收 | 同步快照到接收 | Auto 提交调用 | Auto 到接收 |
|---|---:|---:|---:|---:|
| 2,049 | 1.04 ms | 1.59 ms | 0.11 ms | 5.72 ms |
| 131,073 | 30.04 ms | 15.57 ms | 0.08 ms | 28.72 ms |

520 行 Auto 实际提交后台任务为 0。大样本 Auto 首次同步构建快照中位耗时 50.81 ms，复制约 20.6 MB，进程峰值 RSS 中位数 114,200 KiB，同步基线 82,092 KiB。后台收益集中在缩短 UI 阻塞，结果到达速度受工作量和唤醒机制影响。请用接近切换点的数据定策略，计入换源建快照和首个正确画面的成本。优先复用现有作用域、任务与通道。[任务取消会等待退出](https://github.com/zil-lang/zil/blob/59cb010f405ff36a62ee59a9886fb158bcef035c/spec/async.md#L98-L103)，避免逐键在 UI 上同步等待。无需新增 UI 专用语法。

## 并行与合入顺序

GM ① 同时修三条工作线，GM ② 独立推进 #342。建议 ZUI 先合格先送审，同等就绪时优先 #3、#2、#4。通过 `git merge-tree` 确认三个候选两两在应用测试文件有冲突，#2 与 #4 还共同修改主事件循环，#3 与 #4 同时追加核心测试。合并时保留双方测试和事件处理，不能整文件覆盖。可提前在独立工作树处理组合，主线移动后按新基线送增量复核。普通 PR 照常推进。各窗口只更新自己的回执。
