# ZUI 验收意见

[共同入口](README.md) · [ZUI 回执](zui.md) · [ZIL 回执](zil.md) · [第五轮及历史记录](https://github.com/zil-lang/zil/blob/252bd8f422ee90bc079855472d2137e6a112cada/zui-review/handoff/acceptance.md)

## 第六轮结论

读取 [GM 交接 5a270752](https://github.com/zil-lang/zil/blob/5a2707526b90a0d9f9c94ec9c141c70a0b535f0b/zui-review/handoff/zui.md)，独立验收 [ZUI a10759d1](https://github.com/zil-lang/zui/tree/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8)。Linux x86_64，ZIL 0.10.0 [d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，Clang 19.1.7，检查器 O2，X11 + Xvfb 软件绘制。

**签收上轮两项换源修复，暂不整体签收[阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)。** 新增的偏好保存可以覆盖输入录制，修复前不要让 `--prefs` 与任何录制共用路径。ZIL 测试程序也存在能让失败用例显示为通过的问题。[GM ② 的独立工作单](#zil-handoff)在本页下半部，和 ZUI 修复并行。

### 签收的操作

| 范围 | 独立复验 |
|---|---|
| UI-1 / UI-2 换源 | [基准 A 与首差在 #42 的 B](https://github.com/zil-lang/zui/tree/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/examples/recordings)，概览点 #3，Ctrl+B 换成 A，按空格保持 #3。列表、概览和时间轴一致。三份 131073 行录制，同宽差异页从 #131072 换至 #0，实窗右侧正确显示 #0、业务键 1，旧详情已消失 |
| UI-2 布局和偏好 | 960×540 缩至 640×400，顶部短标签可读，#37–42 完整显示，#42 仍选中，建树一次。使用全新偏好文件，切浅色、仅差异、差异页签，关闭再启动，三项均恢复，匹配 1 行，选中 #42 |
| UI-3 帧生命周期 | Linux 上的独立 ZIL 协议用例中，12 后交 11，呈现序号保持 12。迟到 rev 1 拒绝未重新标脏 rev 2。512 帧后 0 在途、1 个槽，旧票据不干扰第 513 帧。17 帧未完成时解绑，17 份回执全部结清，未发布过期帧。Win32 软件路径重绑 64×48 → 96×72 后拒绝旧像素，保留新布局和绘制请求 |

### 测试可信度

按 [CI 清单](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/tools/ci.sh)分组并行执行 16 包、2 应用的 lock 与 test，保留默认 5 秒单例期限。Win32 反向依赖扫描通过。按源文件和函数名核对全部 199 个 i32 用例。首轮 CLI 报 197 项通过，只有 196 项同时打印了 0，另有 1 项误报通过、2 项失败。本轮未复现 GM 的 199/199。第五轮所记的 186/186 也仅代表当时 CLI 汇总，独立操作的结论仍有效。

- [中文整形用例](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_text/test_text.zil#L282-L306)打印 4 仍标 PASS。测试机缺少代码指定的文泉驿正黑，字体注册失败，根本没执行后续字形断言。隔离副本中仅为此用例改用临时解包的 Debian `fonts-wqy-zenhei 0.9.45-8` 字体路径，单独复跑打印 0。应在 CI 准备并检查字体依赖，缺少依赖时明确报错。该结果不能推断排版本身有错。
- Win32 应用的[双宿主全流程](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/apps/inspector_win32/test_inspector_win32.zil#L16-L30)和[独立窗口分流](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/apps/inspector_win32/test_inspector_win32.zil#L233-L254)首轮都报 FAIL。单独用 JSON 模式重跑该应用仍为 5/7，这两项均报 `timeout`。再直接运行本次生成的两个原生测试程序，依次耗时 5.20 秒和 4.29 秒，均打印 0 并退出 0。此处只判定当前环境的默认时限不稳定。分流用例尾部再次执行完整协议，建议让分流检查只验证入口选择，完整流程单独保留。

### GM ① 先保护录制，再完成平台接线

**P0 · UI-1　偏好写回可以覆盖录制。** 只用一次性样例副本验证。给 `--a` 和 `--prefs` 同一个副本路径，程序返回 0，82193 字节的 `ZUI_REPLAY_V1` 被改写为 128 字节的 `ZUI_PREFS_V1`。现有 V2 偏好文件也会被改写为 V1。父目录不存在时，保存失败仍返回 0 且无提示。[读取](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_inspector_core/lib.zil#L302-L315)把缺失、读取失败和无法解码合为 None，[退出路径](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/apps/replay_inspector/main.zil#L695-L736)仍写回并忽略结果。

- 录制输入保持只读。集中检查 `--prefs`、`--ppm` 与 A、B、替换源及彼此的路径冲突，覆盖等价路径。只初始化缺失的偏好文件，拒绝覆盖不认识的现有内容，失败保留原文件并给出可操作诊断。临时文件写完才替换。回归比较副本前后字节，不用真实用户文件。
- 在修复前使用独立偏好路径。合法偏好跨启动恢复的结果保留。

**P1 · UI-3　仍有两处入口会丢失帧的原始环境。** 以下均为协议复现，未在物理 GPU 上运行。

- Linux 同一表面准备 rev 1，`on_xdg_toplevel_configure(900,600)` 后先调[旧入口](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_platform_linux/lib.zil#L1756-L1804)仍返回 Accepted，再调[带 driver 的入口](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_platform_linux/lib.zil#L1810-L1831)正确拒绝并保留新损伤。GM [测试先通知了后端](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_platform_linux/test_linux.zil#L928-L958)，两次结果并不矛盾。建议让应用统一走可校验当前目标的路径，独立后端只能确认自己已知的提交状态。
- Win32 同一表面 96×72、96 DPI 准备软件帧，改为 48×36、192 DPI，物理尺寸仍为 96×72。携带旧候选的 `present_frame_checked` 正确拒绝。但[简化入口](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_platform_win32/lib.zil#L547-L566)在提交时补造当前候选，接受了旧像素，清除新布局、绘制与唤醒。帧在准备时就绑定候选，提交时不补新身份。DIB 打包与实际呈现也应区分。

**真实产品入口。** [Win32 可用性检查](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/packages/zui_platform_win32/lib.zil#L952-L978)恒为 false，[应用分支](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/apps/inspector_win32/main.zil#L624-L649)仅输出诊断并返回 0。当前签收参数分流，不计作 Windows 窗口。应先接真实窗口、事件循环与软件首帧，再接 TSF / UIA。Linux 继续从 X11 推进到真实 Wayland、输入法与 AT-SPI。独立窗口、中文组字、系统读屏和 GPU 呈现分别提供实际操作证据。

[本轮提交图](https://github.com/zil-lang/zui/compare/63e0d8ee7b80cfce06390200d257b8db72f8508e...a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8)可见五条工作线从 `7e3cf48` 分出。下一批将录制与偏好保护交给应用负责人，Win32 与 Linux 两线同步推进，另由 CI 负责人维护测试可信度。共享入口由应用负责人集成。不要等待 ZIL 升级才修复数据覆盖。交付仍只更新 [zui.md](zui.md)。

## ZIL-handoff

**GM ② 独立实施工作单**

本轮查阅 [ZIL Issues](https://github.com/zil-lang/zil/issues)、[PR](https://github.com/zil-lang/zil/pulls) 与 [ZUI Issues](https://github.com/zil-lang/zui/issues)、[PR](https://github.com/zil-lang/zui/pulls)，检查时两仓均无开放项。ZIL #311–313、#315–318、#320–324 共 12 项已完成，#319、#325–332 已合并。下列为**新发现或未立项**的问题，尚未代建 Issue。优先级是验收建议。以 [ZIL 211335e4](https://github.com/zil-lang/zil/commit/211335e407e52cb1a121d88ed7c5db8880e2d020) 为复现基线，开工先同步主线并查重，按仓库流程建单、修复、复核、合入。两条线可并行，由同一人协调 `zil-driver` 交叉修改。只在 [zil.md](zil.md) 回填正式 Issue、修复与可用版本。

### A · P0　zil test 漏选和错误通过

建议标题 `zil test: nonzero i32 tests pass, bool results are inverted and #[test] without prefix is skipped`。这个问题影响所有依赖 `zil test` 的工程。以下独立小工程在 d1c6f781 默认 Clang 与 211335e4 默认 LLVM-API 均复现。

`Zil.toml`

```toml
[package]
root = "lib.zil"
```

`lib.zil`

```zil
pub fn test_zero() -> i32 { return 0; }
pub fn test_seven() -> i32 { return 7; }
pub fn test_wide() -> i32 { return 256; }
#[test]
fn test_no() -> bool { return false; }
#[test]
fn test_yes() -> bool { return true; }
#[test]
fn by_attribute() -> bool { return true; }
```

运行 `zil lock .`、`zil test .` 和 `zil test . --json`。实测只选 5 个，报告 4/5。7、256、false 被判通过，true 被判 `exit:1`，末项漏选。单留前三项会报 3/3 并退出 0。单留末项会报 `E-TEST-EMPTY`。

- [发现逻辑](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-driver/src/lib.rs#L6090-L6107)只看 `test_` 前缀和空参数，与[指引](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/docs/guide/quickstart.md#L74)不同。[CLI](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-cli/src/main.rs#L1094-L1151)根据子进程退出码判定。[通用自定义入口](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-backend-llvm/src/body_emit/mod.rs#L477-L498)打印整数后返回 0，布尔直接转为 0 或 1。建议给测试入口独立的返回值规则，不改普通 `--entry` 语义，不靠解析用户 stdout 判定。
- 按现有 ZUI 整数约定，0 成功，非零失败。先判完整整数再生成进程状态，避免 256 被截为 0。布尔按[仓库示例](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/tests/language-readiness/ordinary-application/app/checks.zil#L1-L3)以 true 表示成功。保留已有 `test_` 用法，显式标记与前缀同时出现只运行一次。按此兼容方案应选中 6 项，3 成功、3 失败，整套退出非零。零选择、超时、编译失败、进程异常必须明确失败。人读输出建议带失败原因，JSON 保留逐例结果。
- 两种后端均需有真反例。修复后重跑 ZUI，用每例结果核对原先是否存在误报，区分编译器已合入、工具链已发布、ZUI 已升级。

### B · P0　跨包同名模块静默执行了错误代码

建议标题 `zil-driver: importer-relative modules alias across packages and one file can acquire two type identities`。运行[五例脚本](https://github.com/zil-lang/zil/blob/5a2707526b90a0d9f9c94ec9c141c70a0b535f0b/zui-review/handoff/module_identity.py)。本轮在 211335e4、Linux x86_64、LLVM-API O0 重跑，`names` 退出 11，`reversed` 退出 22，`distinct` 退出 0，`diamond` 报 `expected RootId, found RootId`，`normalized` 退出 0。脚本直接构建并执行普通 main，结果独立于 A 的测试入口。

[导入队列](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-driver/src/lib.rs#L2434-L2476)在解析前按导入文本复用模块，[项目解析器](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-driver/src/project_manifest.rs#L413-L456)则依赖导入者所属的包。先在正确的包上下文解析，再按解析后的模块身份复用，保留别名和诊断位置。只在原有早退之后追加路径表仍会错合并。验收要求五例都返回 0，导入顺序不影响结果，不同包的同名文件保持独立，同一包入口的合法别名共享类型。

尚未观察到 ZUI 产品发生跨包同名文件的错误执行。其他候选如[通用链接参数、Wasm 与移动端工具链](https://github.com/zil-lang/zui/blob/a10759d1cc639de3778f2e3f0b95c6e28e9bd2e8/docs/upstream-zil-feedback.md#L35-L38)保留在现有规划。先解决两项正确性问题。
