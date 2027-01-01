# ZUI 验收意见

[共同入口](README.md) · [ZUI 交付](zui.md) · [ZIL 回执](zil.md) · [首轮意见与 Blood 目录提案](https://github.com/zil-lang/zil/blob/32b1630fb1e587647408ef24e6df2d02e78b7b8c/zui-review/handoff/acceptance.md)

## 桌面检查器 · 二轮统一验收

读到 [交接 32b1630f](https://github.com/zil-lang/zil/tree/32b1630fb1e587647408ef24e6df2d02e78b7b8c/zui-review/handoff)，按 [v0.6.2 阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45) 验收 [ZUI 0025ca62](https://github.com/zil-lang/zui/tree/0025ca6217d2c25ef9467c1fa23879a096e6cbed) 和 [ZIL 211335e4](https://github.com/zil-lang/zil/tree/211335e407e52cb1a121d88ed7c5db8880e2d020)。

**签收独立工程、有效双录制的离线首差定位、X11 开窗呈像及本批 ZIL 修复。桌面应用阶段 1–4 暂不整体签收。** 当前会把读取失败呈现为零差异，窗口点击和文本输入也未打通。下一批先修这一条用户路径。

### 已独立核实

- **构建与边界。** Linux x86_64，按交付锁定 [d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，Clang 19.1.7，`tools/ci.sh` 实跑 15 包、2 应用，**141/141** 及 Win32 依赖检查通过。另在省去 Win32 包和应用的干净副本，用 `211335e4` 重新 lock、构建并运行 Linux 应用，定位到第 42 步。新编译器仅验了这条消费路径。
- **有效文件。** 使用[随仓录制](https://github.com/zil-lang/zui/tree/0025ca6217d2c25ef9467c1fa23879a096e6cbed/examples/recordings)和 `--query 输入法 --locate-first-diff`，两组都命中 87/520。A+B 定位第 42 步、键 43、状态哈希、约 700 ms。A+C 定位第 108 步、键 109、标题、约 1800 ms。导图中的选中行、详情和时间轴同步。仅改 A 副本第 17 步标题，首差跟到 17。A 对自身为零差异。未要求跨字体像素哈希相同。
- **系统边界。** Xvfb 上真实 X11 窗口能呈像，↓ 从 42 到 43，Esc 可回概览，关闭消息可退出。未签收 Windows 实窗、Wayland、系统 IME/读屏、硬件 GPU 或移动真机。协议测试按交付方已声明的层次保留。认可本阶段继续用独立仓、平级包和普通 ZIL 依赖，目录迁移不列入本轮整改。

### GM ① · ZUI

**UI-1　先保证比对结论可信。** [入口](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L1374-L1399)丢弃了[加载结果](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L361-L390)，[详情](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L808-L825)无条件取行。Clang O2，固定同一应用和有效对侧文件，结果如下。

| 操作 | 实测 | 需要达到 |
|---|---|---|
| A 不存在，或只含 `ZUI_REPLAY_V1` 文件头 | 两次均中止，退出 134 | 分开处理读取失败与空列表。空态不索引事件 |
| B 不存在，或只含 `ZUI_REPLAY_V2` 文件头 | 均退出 0，首差 −1、零差异，默认导图与 A 对自身逐字节相同 | 将[缺失和版本不兼容](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_data/lib.zil#L2901-L2925)传至 CLI 和窗口。失败退出非零，窗口可恢复，换源失败保留上一有效对并提示 |
| 只传 `--a`，分别指向 B 和 C | 两次都得到内置示例的 2 处差异、首差 42 | 明确支持单文件查看或拒绝缺参，不能静默代入示例 |
| A 与 C 仅有 1 处比较差异，勾选“仅看差异” | 隔离 UI-2 后得到 31 条，反而排除第 108 步 | [过滤器](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_data/lib.zil#L2740-L2764)用的是 A 自带标记。双录制模式按当前比较结果筛选，单录制标记另行命名 |

仅改第 17 步 `detail` 也得到零差异。[比较字段](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_data/lib.zil#L2878-L2899)不含详情、时间戳等。若有意忽略，在结果中说明比较范围，避免用户把“完全一致”理解成文件相同。零匹配时，全局首差可单列，列表选中与键盘导航要服从当前可见结果。

**UI-2　修复真实输入路径。** 在 960×540 的 A+C 窗口点击“仅看差异”区域 (70, 78)，原版勾选状态和画面均不变。[事件循环](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L1167-L1179)按轮询递增 `seq`，[X11](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_platform_linux/lib.zil#L2155-L2186)把它传给指针，[手势表](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_controls/lib.zil#L1323-L1347)却按 `(device_id, pointer_id, seq_gen)` 配对。按下与抬起必然错开。[原测试](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/test_inspector.zil#L90-L102)手工传了相同代次。临时副本仅将传入的代次固定为 1，单击即勾选，暴露出 UI-1 的 31 条问题。该改动仅用于定位。正式实现不能用固定值，应让同一手势从按下到释放或取消共用一代，下一次按下换代，失焦时撤销捕获。

Ctrl+F、点击搜索框后输入 `12345`，搜索内容与画面不变。[X11 键事件](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_platform_linux/lib.zil#L2205-L2221)只转换按键意图。[最后一项测试](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/test_inspector.zil#L312-L336)直接写查询，末尾调用 Esc 没断言焦点。先接通文本提交与组字，再让搜索框、快捷键和辅助动作走同一命令处理。实际验证返回到哪个控件。

**UI-3　让窗口和导图消费同一帧。** [导图](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L920-L1008)有毫秒和中文轨道标签，[实窗](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L1095-L1142)缺两者，且通道数写死为 1。缩到 640×400 时详情堆叠、时间轴遮行。[可见范围](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L779-L799)固定最多 8 行。按实测可用高度给列表与时间轴分区，导图和窗口共用绘制记录及实际计数，宿主只决定输出方式。无事件时等待输入或最近唤醒期限。原版 O2 在 Xvfb 空闲 3.00 秒消耗 2.87 秒进程 CPU，[空轮询](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L1167-L1179)不会休眠。仅显式导出时编码写盘。

[Windows](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/inspector_win32/main.zil#L28-L49)与 [Linux](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L28-L40)共用库，但分别定义检查器，动作 1001 各指跳首差与搜索。提取一份应用状态、命令和视图给两端消费，Win32 验证程序可继续独立存在。当前每次绘制都会[新建控件树](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/packages/zui_controls/lib.zil#L344-L358)再[整体替换](https://github.com/zil-lang/zui/blob/0025ca6217d2c25ef9467c1fa23879a096e6cbed/apps/replay_inspector/main.zil#L895-L916)。已有 KeySel 和可见行限制，仍需把稳定业务键、焦点与编辑实例保留落实到应用。

**下一次只走一条主流程。** 在可交互窗口打开 A+C，实际输入“输入法”，勾选仅看差异得到第 108 步一行，定位并用键盘返回。替换 C 为 B，确认第 42 步与三处显示同步。再换成不存在的文件，确认错误可见且上一有效结果仍可用。按 UI-1 至 UI-3 在 [zui.md](zui.md) 写冻结提交、实际操作和剩余平台限制。无需额外演示工程。

## GM ② · ZIL Issue 统一验收

**本批 12 项接受关闭。** 已核对 12 个 Issue 均为 completed，9 个 PR 合入提交都在 [主线历史](https://github.com/zil-lang/zil/commits/211335e407e52cb1a121d88ed7c5db8880e2d020/) 中。各 PR 头提交的 GitHub 检查合计 63/63 成功。下表区分本地复验和上游数据。

| Issue | 合入 PR 和提交 | 复核结果 |
|---|---|---|
| [#311](https://github.com/zil-lang/zil/issues/311) | [#326](https://github.com/zil-lang/zil/pull/326) `6fe2410a` | 域内结构经同级 Vec 使用本池键通过 |
| [#315](https://github.com/zil-lang/zil/issues/315)、[#317](https://github.com/zil-lang/zil/issues/317) | [#328](https://github.com/zil-lang/zil/pull/328) `1800dde4` | 数组长度两例按预期返回 2，配置记录内闭包推导通过 |
| [#316](https://github.com/zil-lang/zil/issues/316) | [#327](https://github.com/zil-lang/zil/pull/327) `b17b4b07` | 按预期拒绝，明确显示 `El<@_>`、`El<@u>`、来源和显式绑定建议 |
| [#318](https://github.com/zil-lang/zil/issues/318) | [#325](https://github.com/zil-lang/zil/pull/325) `82d95f29` | 编译期读取“中”的 UTF-8 字节通过 |
| [#320](https://github.com/zil-lang/zil/issues/320) | [#329](https://github.com/zil-lang/zil/pull/329) `a16c56b5` | 带域匿名联合通过。原帖模式语法须修正，见下文 |
| [#321](https://github.com/zil-lang/zil/issues/321)、[#323](https://github.com/zil-lang/zil/issues/323)、[#324](https://github.com/zil-lang/zil/issues/324) | [#331](https://github.com/zil-lang/zil/pull/331) `03822067` | 复合参数、借用容器内域指针、可空池键通过 |
| [#322](https://github.com/zil-lang/zil/issues/322) | [#330](https://github.com/zil-lang/zil/pull/330) `61a89720` | 高阶闭包返回捕获的域指针通过 |
| [#313](https://github.com/zil-lang/zil/issues/313) | [#319](https://github.com/zil-lang/zil/pull/319) `c0d923f2` | [卡片 07](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/docs/guide/cheatsheet.md#L103-L116)区分编译期跨池拒绝和运行期代际失效。文档示例 O0、O2 各 19/19。Chromium 排印 HTML 得 A4 横向 1 页、12 张有代码的卡片 |
| [#312](https://github.com/zil-lang/zil/issues/312) | [#332](https://github.com/zil-lang/zil/pull/332) `211335e4` | Windows 编译器增量编辑有实质恢复，仍慢于历史基线 |

**编译器复验。** 本地从 `211335e4` 构建，Linux x86_64，LLVM-API 与 Clang，各跑 O0、O2。9 份原文正例共 36 次结果符合预期。#320 原文 `b: bool =>` 在解析阶段就报 `expected FatArrow`。仅按[仓内合法模式](https://github.com/zil-lang/zil/blob/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-driver/tests/anonymous_union_region_params_native.rs#L144-L175)换为 `bool(b) =>`、`S(p) =>` 后另 4 次通过。原样通过与修正后通过分开计。#316 单独查诊断。

另跑 [zil-driver 定向回归](https://github.com/zil-lang/zil/tree/211335e407e52cb1a121d88ed7c5db8880e2d020/crates/zil-driver/tests)，共 **71/71**，含应拒绝的用例。复跑用以下命令，包含默认 LLVM-API 特性。

```sh
cargo test --locked -p zil-driver \
  --test pool_key_composite_origin_native --test anonymous_union_region_params_native \
  --test scope_identity_placement_compact_native --test higher_order_closure_scope_return_native \
  --test contextual_inference_native --test comptime_static_utf8_native --test diagnostic_accuracy
```

**性能证据。** 从 [Windows 配对作业](https://github.com/zil-lang/zil/actions/runs/53017809361/job/164163247969)下载产物 `18352955675`，按 `resident.zui.check.real_edit` 每组 15 份原始采样重算。`61a8972` 到 PR 头 `cbea6fa` 中位数 179.440 → 140.917 ms，降低 21.47%，峰值工作集 149,768 → 130,240 KiB。历史基线 128.532 ms，仍高 9.64%。这组对比跨越多个提交，未单独隔离 #332 的贡献。测量的是编译器编辑检查，不能推断检查器帧率。本轮复核上游 Windows 产物，未本地复跑 Windows。

**发布和采用。** 公开[预发布 v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 指向 `fd29a73`，送审 ZUI 锁定 `d1c6f781`，两者都早于本批合入。不得据版本字符串自动撤掉绕行。待 ZUI 明确升级提交再复核相应消费路径。

### 模块身份 · 独立遗留，优先处理

在 `211335e4` 上重新运行[原交接缩例](module_identity.py)，LLVM-API O0。`names` 退出 11，只交换导入顺序的 `reversed` 退出 22，两者检查和编译都成功。改文件名的 `distinct` 返回 0。`diamond` 仍报 `expected RootId, found RootId`，统一包根的 `normalized` 返回 0。前者会静默执行错误代码，优先于后者。这两类都在本批 12 项之外，当前 ZUI 产品源码使用包根导入，未发现这一触发形态。

请 GM ② 沿用[模块身份条目](zil.md)查重、跟进上游，优先保证两个包的同名相对模块互不混用，再统一同一入口的不同拼写。回填 Issue、PR、合入 SHA 和实际可用版本，五例均应返回 0。GM ① 可并行修应用，不必等上游。两边都只更新自己的交接页，验收意见留在本页。
