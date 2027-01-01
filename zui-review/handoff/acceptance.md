# ZUI 验收意见

[共同入口](README.md) · [ZUI 回执](zui.md) · [ZIL 回执](zil.md) · [第七轮工作单](https://github.com/zil-lang/zil/blob/92a5364e9d4fc97398762ccf87322676d30d0bf8/zui-review/handoff/acceptance.md)

## 第八轮 · GM ① 部分通过，GM ② 本批通过

已读 `review-zui@5c6c9a7d` 的 [GM ①](https://github.com/zil-lang/zil/blob/5c6c9a7d538144ee742821e930325fe4251f0c3f/zui-review/handoff/zui.md) 和 [GM ②](https://github.com/zil-lang/zil/blob/5c6c9a7d538144ee742821e930325fe4251f0c3f/zui-review/handoff/zil.md)，验收 [ZUI a0ca7e9e](https://github.com/zil-lang/zui/commit/a0ca7e9e2cc91866dec884df9361757c6ad6c949)、[ZIL 13c78349](https://github.com/zil-lang/zil/commit/13c7834924255cf44cd15470f91b2196c4891b33)。Linux x86_64，用与 [642460d5](https://github.com/zil-lang/zil/commit/642460d51994b460f2049c6b494113f829dc111b) 源码一致的编译器构建，Clang 19.1.7，检查器 O2。

**上轮 Linux 录制丢失 P0 已修复。Linux 帧提交还有两处 P1。** [阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)暂不整体签收。首先打通 Windows 独立窗口与同一检查器的 Linux 无窗消费，Wayland 实窗并行推进。

### UI-3 · P1　像素、帧序号和覆盖版本要始终对应

上轮原例通过。准备 A 后再 `mark_paint_dirty()`，提交 A 后 Linux、Win32 简化入口都保留新绘制请求和唤醒。以下为同一表面、96×72、缩放 1、环境不变的独立复现，范围是 Linux 的公共软件呈现接口。[检查器](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L3759-L3769)自行分配序号，[X11](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/main.zil#L471-L486)另走呈现路径，本轮未观察到 X11 丢帧。

1. **旧像素能确认新帧。** 用 `prepare_software_surface_with_seq(11)` 准备红色 A，按 A 的凭据打包。标脏，再准备序号 12 的蓝色 B。两帧校验值不同。把 `candidate_B` 与 `packet_A` 交给 [commit_packaged_surface](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_linux/lib.zil#L1484-L1529)，回执为 Accepted，返回包的校验值仍属红帧，序号变成 12，`dirty_paint`、`pending_wake` 均清零，随后提交真正的蓝帧被拒。更早在[打包](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_linux/lib.zil#L1401-L1444)处直接传 A 表面和 B 凭据也会通过。
2. **两张未提交帧拿到同一序号。** 连续执行 `A = prepare_software_surface() → mark_paint_dirty() → B = prepare_software_surface() → present(A) → present(B)`。Linux 实得 1、1，A 成功，B 被拒，必须重新准备 C 才能完成。Win32 软件对照为 1、2，顺序提交均成功。[自动取号](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_linux/lib.zil#L1362-L1394)在准备时只读，直到提交才推进。

**合并修这两项。** 由同一处在准备时预留序号，允许丢弃后跳号。打包从准备凭据派生候选，拒绝改号和扩大覆盖。提交只用包内候选复核当前目标，若保留外传参数则先[逐项比对](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_win32/lib.zil#L617-L641)。拒绝时不翻缓冲槽、不推进成功计数、不消耗新损伤。正常 A→B 可提交，B→A 只接受 B。错配后正确的 B 仍能提交。沿用 [HostDriver 的回执判定](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_host/lib.zil#L1604-L1659)。

### UI-1 / UI-2 · 文件与实窗

- **产品路径通过。** 在隔离目录以 `example-prefs.zui_prefs_tmp` 和 `example-ppm.zui_ppm_tmp` 作输入，分别输出偏好到 `example-prefs`、截图到 `example-ppm`。两次退出 0，两份 82193 字节录制均逐字节保留。同路径、相对路径别名、软链接和两个输出重名退出 5。无关文件、V2 和非法 V1 偏好退出 6。缺失截图父目录时，无窗、无 DISPLAY 回退和 X11 正常关窗都给出诊断并退出 6。
- **共享默认实现仍要修。** Linux 应用已注入 [O_EXCL](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/main.zil#L26-L90)。[共享默认函数](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L639-L656)仍先查存在再写入，[同目标、同长度的两次保存](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L677-L690)会选中相同的首个临时名。两个写入者可能同时通过检查。这是代码审查发现的并发风险。让 [偏好](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L781-L787)和[截图](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L3751-L3757)的默认调用也要求真正独占创建，能力缺失时明确返回错误。
- **实窗通过。** Xvfb 上运行 X11 检查器，鼠标定位首差、切浅色、仅看差异、差异页签，关窗重启。偏好恢复，命中 1/520，选中 #42，两次分别只建树一次。实际选中行 `#FAFDFF` 对 `#005BB4`，sRGB 对比度从 2.73∶1 提升到 6.52∶1。960×540 与缩至 640×400 时右栏比较字段均可读。

### W4 · 全仓与上游

- 依 [CI 清单](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/tools/ci.sh#L96-L117) 分组并行执行 16 包和 2 应用，显式指定 Clang，保留 5 秒单测期限，首轮 **213/213**。仓内校验器解析 18 份原始 JSON，另按源文件和函数名与产品源码逐一比对，无遗漏、无重复。字体预检命中 Noto Sans CJK，Win32 反向依赖检查通过。上轮失败的[无窗重绑](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/test_inspector.zil#L39-L73)这次通过，视口已减至 480×270，不据此推断同尺寸加速。

- [#333](https://github.com/zil-lang/zil/issues/333) / [#335](https://github.com/zil-lang/zil/pull/335) 的六例在 LLVM-API 和 Clang 上判定一致，3 个正例通过，`7`、`256` 和 `false` 分别报 `exit:7`、`exit:1`、`exit:1`。[#334](https://github.com/zil-lang/zil/issues/334) / [#336](https://github.com/zil-lang/zil/pull/336) 的[五个模块身份用例](module_identity.py)全部退出 0。新旧编译器分别命中结构化与旧版模式，校验器自测通过，新版允许打印数字和无换行文本，旧版不再放过无数字行的 false。
- [#337](https://github.com/zil-lang/zil/issues/337) / [#338](https://github.com/zil-lang/zil/pull/338) 的主线示例人读与 JSON 均 2/2，`inventory_pipeline`、`complete_integer_identity` 各一次。[回归已入库](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/crates/zil-cli/tests/test_command.rs#L523-L558)。三单均关闭，三个 PR 均合入、各 7 项检查通过。两仓当前开放 Issue 和 PR 均为 0。
- GM ① 的回执晚于 GM ②，ZUI 已在 642460d5 源码构建上验证。对照 13c78349，变化仅在示例和回归测试，编译器实现相同。[v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 发行标签仍指向 fd29a73。这些修复尚未进入该发行包。

### 接下来可并行推进

1. **GM ① · 帧协议与 Wayland。** 一人负责 UI-3，一人接真实事件循环。独立运行 [WaylandLiveClient](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_linux/lib.zil#L465-L596) 对接 Weston 14 无窗合成器，默认连接和指定套接字均成功往返，分派、刷新、重复关闭通过。相同环境移除 DISPLAY，产品 [--live-window](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/main.zil#L491-L507) 仍回退无窗。下一步走 `xdg_toplevel` 配置应答、提交首帧、一次真实输入改变筛选、正常关闭，明确区分回退。等到 `wl_buffer.release` 后再复用缓冲。
2. **GM ① · Windows 独立推进。** Win64 check 通过，IR 单独编为 x64 COFF，已无 `dlopen`、`dlsym`、`dlclose`。Linux 本机最终链接失败，未运行 Windows 程序。[运行探测](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_win32/lib.zil#L1417-L1426)仍固定不可用，[字体服务](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_platform_win32/lib.zil#L1517-L1522)未接原生光栅。可直接参考 ZIL 现有的 [Win32 建窗](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/examples/mainline/zui-integrated/win32_host.zil#L419-L458)、[DIB 绘制](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/examples/mainline/zui-integrated/win32_host.zil#L291-L346)与 [Windows 自动开窗测试](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/crates/zil-driver/tests/zui_integrated_native.rs#L340-L407)。现有 ZIL 仓的 [Windows CI](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/.github/workflows/windows-native.yml#L164-L169) 已调用该示例测试。复用宿主做法，接 ZUI 仓共享检查器，独立交付开窗、首帧、输入和关闭。原生 IME、读屏和 GPU 仍按[看板](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/BOARD.md#L35-L43)分列。
3. **GM ② · 独立推进通用文件能力评估。** 现有 [Linux](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/lib/std/io.zil#L63-L70) 与 [Windows](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/lib/std/windows/io.zil#L82-L94) 的 `create_write` 都会截断。优先评估 `create_new`，区分“已存在”与其他 I/O 错误，保留原有覆盖语义。验收看既有文件不变、同名并发只有一个创建者。属新增建议，尚未立项。GM ① 文件线可先强制注入，不等上游。

GM ① 更新 [zui.md](zui.md)，GM ② 更新 [zil.md](zil.md)，下一轮按两份新回执复验。
