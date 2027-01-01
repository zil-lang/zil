# ZUI 验收意见

[共同入口](README.md) · [ZUI 回执](zui.md) · [ZIL 回执](zil.md) · [第六轮与原始工作单](https://github.com/zil-lang/zil/blob/37c2ffe347b032d2966a8fa3af9b640cd2b6b926/zui-review/handoff/acceptance.md)

## 第七轮 · 部分通过

依据 [GM ① 交接 113e9a2f](https://github.com/zil-lang/zil/blob/113e9a2fcff5df77eb1d26238e39e0f4ccc8dc1c/zui-review/handoff/zui.md) 验收 [ZUI d7d690d9](https://github.com/zil-lang/zui/tree/d7d690d93a235346c7d9ab41eaa2644836249503)。Linux x86_64，锁定 [ZIL d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，Clang 19.1.7，检查器 O2。编译器候选另列于 [GM ②](#zil-handoff)。

**暂不签收[阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)整体完成。** 直接路径冲突和同像素尺寸 DPI 旧帧原例已通过。仍有一个丢失录制的 P0。修复前将偏好和截图输出放到独立空目录，与录制分开。

### UI-1 · P0　把整个写入过程纳入录制保护

- **已通过。** 同路径、含 `./`、已有软链接、两项输出重名均退出 5。把已有录制、V2、含非法值的 V1 当作偏好均退出 6，原字节不变。父目录缺失时偏好保存退出 6。全新路径可创建和重读。仅使用一次性副本。
- **仍会丢文件。** 在空目录把 [基准录制](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/examples/recordings/baseline_a.zrec) 复制为 `view.zui_prefs_tmp`，用 `--a view.zui_prefs_tmp --prefs view` 启动。另一个空目录把副本命名为 `shot.zui_ppm_tmp`，使用 `--a shot.zui_ppm_tmp --ppm shot`。两次均退出 0，原先 82193 字节的输入文件消失，输出分别为 128 和 1555215 字节。无需软链接或并发。原仓样例保持不变。
- **根因与修复。** [入口检查](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/apps/replay_inspector/main.zil#L731-L750)没有覆盖[偏好](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_inspector_core/lib.zil#L544-L566)和[截图](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_inspector_core/lib.zil#L3697-L3717)派生的固定临时路径。[write_bytes](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/fs.zil#L140-L144) 通过 [create_write](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/io.zil#L63-L70) 截断已有文件。两类输出共用一个写入实现，在同目录独占创建本次拥有的新文件，重名则换名或明确失败。只清理本次创建的文件，写完再替换合法目标。不能只增加后缀黑名单。回归要求输入仍在、字节一致，预存的同名普通文件也要保留。
- **同批修复。** 指定父目录缺失的 `--ppm`，无窗模式退出 1，X11 正常关窗后却退出 0 且无截图。[关窗分支](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/apps/replay_inspector/main.zil#L560-L582)丢弃绘制结果。应明确报告失败并统一退出语义。

### UI-2 · 真实交互和可读性

Xvfb 中运行 X11 产品窗口，960×540，A 与首差在 #42 的 B。用鼠标切换浅色、仅看差异、差异页签，正常关窗，再用同一个偏好文件启动。三项恢复，1/520 匹配，选中 #42，两次都只建树一次。

**可读性待修。** 重启后选中行的实心字色 `#11161E`、背景 `#005BB4`，按 sRGB 相对亮度计算约 2.73∶1。[列表项](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_controls/lib.zil#L2991-L3000)仅更换底色，[现有对比度检查](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_style/lib.zil#L419-L441)只覆盖常规底色。用 ZSS 的选中态前景、背景配色统一处理，普通文字目标至少 4.5∶1。右栏“比较字段”末尾在默认宽度被裁掉，可省去重复说明或允许换行。

### UI-3 · P1　提交回执只能确认准备时已经覆盖的内容

- **原例通过。** Win32 在 96×72、96 DPI 准备帧，改到 48×36、192 DPI 后拒绝旧帧并保留新损伤。DIB 打包与呈现分离。Linux 对应的 [wl_shm 测试](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_linux/test_linux.zil#L1210-L1228)和[宿主联动测试](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_linux/test_linux.zil#L1349-L1381)各自打印 0，Linux 宿主包 20/20。后者仅覆盖宿主通知过的后端。以上为软件或协议行为。
- **新增反例。** 保持表面、DPI、非零环境版本和大小不变。准备帧 A 后调用一次 `mark_paint_dirty()`，再交 A。[Win32 简化入口](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_win32/lib.zil#L691-L728)与 [Linux 简化入口](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_linux/lib.zil#L1107-L1133)均接受旧像素，同时把新 `dirty_paint` 和 `pending_wake` 清掉。对照组 `present_prepared_software_frame` 和 `present_software_checked` 保留了两者。主应用[无窗路径](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/apps/replay_inspector/main.zil#L324-L351)已有准备期版本。此项是公共接口缺陷，未据此认定实窗已经丢帧。
- **收口。** 让帧或打包结果持有准备时的候选，包含目标、序号和覆盖的布局与绘制版本。简化入口委托给同一路径，缺准备凭据时不得以提交时的最新版本清除更新。[HostDriver](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_host/lib.zil#L1568-L1611)已有按覆盖范围确认的逻辑，无需新建一套调度器。

### 跨平台 · 把待实现与待真机验证分开

`zil check apps/inspector_win32 --target win64` 通过。当前 Linux 环境的 Clang 交叉链接失败，未产出可运行的 Windows 程序。将生成的 Windows IR 单独编为 x64 COFF，符号表中有 `dlopen`、`dlsym`、`dlclose`，引用来自 `zui_text`。本机也未配齐 Windows CRT 和 SDK 导入库，不能把链接失败全部归因于这三个符号。

- [共享检查器](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_inspector_core/lib.zil#L1428)直接选择 Linux 字体，[文字库](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_text/lib.zil#L1791-L1815)加载 Linux 共享库。[新增字体发现](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_text/test_text.zil#L219-L234)位于测试，产品仍使用[固定候选](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_text/lib.zil#L1872-L1897)。把字体来源和动态库加载放在宿主适配层，向共享段落引擎传入字体服务。固定回放保留显式字体包。
- [Win32 入口](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_win32/lib.zil#L1116-L1143)可用性仍恒为 false，成功分支也没有创建 HWND。[Wayland 探测](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/packages/zui_platform_linux/lib.zil#L104-L130)连接后断开。更新 [BOARD](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/BOARD.md#L34-L38)，将原生窗口、系统输入法与读屏、真实 GPU 提交分别标明实现状态。优先交付可开窗、显示一帧、接一次输入、正常关闭的产品路径。

### W4 · 测试可信度

按 [CI 清单](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/tools/ci.sh#L98-L129)在隔离副本中分组并行执行 16 包、2 应用，默认 5 秒期限。用仓库校验器解析各目标原始日志，另按源码、用例名、逐例数字行独立核对。字体预检选中 Noto Sans CJK，文字包 11/11，Win32 逆向依赖扫描通过。

**首轮 202/203。** 18 个目标中 17 个全部通过，202 个通过项都能找到独立数字 0。[Linux 无窗渲染与重绑](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/apps/replay_inspector/test_inspector.zil#L38-L88)在并行负载下报 FAIL，旧 CLI 没有给出原因。保留当次原生测试程序，在其他编译结束后直接运行，耗时 3.995 秒，打印 0，进程退出 0。结果与负载敏感相符，不能据此断言首轮是超时。未将重跑合并计成首轮全绿。

Win32 应用本轮 7/7。相同方法单跑双宿主测试耗时 1.418 秒。[逻辑视口](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/apps/inspector_win32/main.zil#L240-L274)已从 960×540 调为 480×280，且减少了重复校验。认可缩短门禁，不把不同尺寸下的耗时比当成同负载渲染加速。

[临时校验器](https://github.com/zil-lang/zui/blob/d7d690d93a235346c7d9ab41eaa2644836249503/tools/verify_ci_tests.py#L114-L152)能拦住旧工具链的 i32 返回 7、256，但存在两条适用边界。旧工具链的 `#[test] fn test_bad() -> bool { return false; }` 没有数字行，仍被报为通过。用 #335 的编译器运行一个打印数字 9 后返回 0 的整数测试，ZIL 正确通过，校验器误判为失败。当前 203 个用例均为 i32。锁定旧版时要求有明确的整数返回行，切至修复版后按用例退出状态、编译结果与选中清单判定，停止猜测用户日志。两版都叫 0.10.0，按固定工具链提交或小型能力探针切换。

## ZIL-handoff

**GM ② 两项编译器修复已合入，原例通过。** 两个 PR 均以 [211335e4](https://github.com/zil-lang/zil/commit/211335e407e52cb1a121d88ed7c5db8880e2d020) 为基线。按两个提交分别取源码构建，验收如下。

| 任务 | 复验 |
|---|---|
| [#333](https://github.com/zil-lang/zil/issues/333) → [#335](https://github.com/zil-lang/zil/pull/335) · [758f113](https://github.com/zil-lang/zil/commit/758f11368eaf9e39c15c82e4bf9f878945892d0e) | 第六轮六例在 LLVM-API 与 Clang 均选中 6 项。0、true、仅有标记的函数通过，7、256、false 分别为 exit:7、exit:1、exit:1。总退出 1，符合预期 |
| [#334](https://github.com/zil-lang/zil/issues/334) → [#336](https://github.com/zil-lang/zil/pull/336) · [17b6fd2](https://github.com/zil-lang/zil/commit/17b6fd2aeb23687271a906fc51bb8b8e8667a28c) | Linux LLVM-API O0，[五例](https://github.com/zil-lang/zil/blob/113e9a2fcff5df77eb1d26238e39e0f4ccc8dc1c/zui-review/handoff/module_identity.py)全部退出 0。原先导入顺序改变行为与同源类型拆分的原例消失 |

验收过程中，两项先后合入 [74280969](https://github.com/zil-lang/zil/commit/74280969f69b21ac86e2bfc1537e0ce9ed31ee9b)、[642460d5](https://github.com/zil-lang/zil/commit/642460d51994b460f2049c6b494113f829dc111b)。两张 Issue 均已关闭。两个 PR 各 7 项 GitHub 检查成功。隔离目录以共同基线作三方合并，两个交叉文件均自动合并，排除编译输出后逐文件核对，联合源码与 642460d5 主线归档一致。联合构建再次通过上述六例判定和五例模块复验，ZUI 的 `zui_abi` 在新工具链上 5/5，`zil check apps/replay_inspector` 通过。新工具链尚未跑 ZUI 全仓。

[发行标签 v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 fd29a73，ZUI 本轮用 d1c6f781。GM ② 回填合入、可用构建或发布状态。GM ① 可先用固定源码构建试切换并复验全仓，无需重复立项。标准库后续可评估通用的独占创建或原子替换接口，偏好文件、截图导出和构建缓存都能使用。

### GM ② 后续 · [#337](https://github.com/zil-lang/zil/issues/337)（P2）

主线 642460d5 的 [ordinary-application 示例](https://github.com/zil-lang/zil/blob/642460d51994b460f2049c6b494113f829dc111b/tests/language-readiness/ordinary-application/model/records.zil#L10-L14)已独立复现。先对示例的 `app` 运行 `zil lock` 再 `zil test`，两个带标记函数均被选中，共享的 `records.zil` 报 `E-ASSIGN-IMMUTABLE` 与 `E-TYPE-MISMATCH`，结果 0/2。说明新测试入口发现了旧示例错误。

在一次性副本中仅把 `data` 改为 `var`，保留 `reserve(1)` 失败返回错误的分支，容量就绪后单独执行 `data.push(u8(id));`，不改断言。重建锁后人读和 JSON 均 2/2，`inventory_pipeline` 与 `complete_integer_identity` 各一次。此处只给复验结果，正式修复和常驻 CI 由 GM ② 按已建单推进，可与 ZUI 并行。

示例析构打印的 `ABC` 无末尾换行，人读日志出现 `ABCPASS`。ZUI 现有文本解析器只认出 1 个标记。新工具链下用结构化结果，不依赖日志行首或最后一个数字。

**下一批并行安排。** [提交图](https://github.com/zil-lang/zui/compare/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8...d7d690d93a235346c7d9ab41eaa2644836249503)显示四条工作线从同一基线分出。下一批由应用负责人先处理文件写入与退出状态，控件负责人处理选中色和文字裁切，宿主负责人统一帧凭据，平台负责人拆出字体加载并分别推进 Windows 与 Linux 真实窗口，CI 负责人跟进工具链切换。应用修复不等上游合入。GM ① 回填 [zui.md](zui.md)，GM ② 回填 [zil.md](zil.md)，验收人复查。