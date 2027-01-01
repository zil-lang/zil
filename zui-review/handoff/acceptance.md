# ZUI 验收意见

[共同入口](README.md) · [ZUI 回执](zui.md) · [ZIL 回执](zil.md) · [第八轮验收与未完工作](https://github.com/zil-lang/zil/blob/36af7a815d5e1b9dccbdca05e0b5494f9ac4878b/zui-review/handoff/acceptance.md)

## 上游增量复核与语言目标评估 · 2027-01-01

已读 [交接 a4d1c9f0](https://github.com/zil-lang/zil/tree/a4d1c9f0baf5f76134363b78a7c4bbf37361f167/zui-review/handoff)。本次只增验 [ZIL 816dcd79](https://github.com/zil-lang/zil/commit/816dcd799553e68d9da6d74f474839e4f4b16f29)，独立 [ZUI a0ca7e9e](https://github.com/zil-lang/zui/commit/a0ca7e9e2cc91866dec884df9361757c6ad6c949) 未换版。**GM ② 的 [#339](https://github.com/zil-lang/zil/issues/339) / [#340](https://github.com/zil-lang/zil/pull/340) 独占新建能力通过，尚不能直接替换 ZUI 写入器。GM ① 的第八轮仍为部分通过。** [两处帧提交 P1](https://github.com/zil-lang/zil/blob/36af7a815d5e1b9dccbdca05e0b5494f9ac4878b/zui-review/handoff/acceptance.md)与两个原生窗口继续并行，不等新工具链。

### 1　ZUI 验证到哪一层

按 [四项目标](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/docs/decisions/design-goals.md#L5-L16) 与 [产品门](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/validation/product-gates.json) 判断，应用成立，独立语言相对 Rust 的整体净收益还未证实。

| 目标 | 具备的证据 | 还缺什么 |
|---|---|---|
| 内存与并发安全 | 真实多包借用、泛型、撤销、FFI。对 [#311](https://github.com/zil-lang/zil/issues/311) 同池键、[#317](https://github.com/zil-lang/zil/issues/317) 泛型记录闭包、[#318](https://github.com/zil-lang/zil/issues/318) 静态 UTF-8 编译期读取，原例在 d1c6f781 分别被拒，在 816dcd79 用 Clang 原生运行均退出 0 | 这些是合法用法恢复。[独立工程](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_core/lib.zil#L110-L130)仍以运行期检查拒绝过期句柄。关键安全改动要同时保留相邻非法用法的拒绝证据 |
| 运行效率与内存 | [旧虚拟列表对照](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/benches/rust-parity/zui-vlist/README.md#L62-L80)中，ZIL serial 与 Rust 常驻工作线程校验和相同，进程时间中位数 27.52 / 32.43 ms | 仅限该负载。产品门按同等工作计 Rust 时间 / ZIL 时间，逐例 ≥0.90、几何均值 ≥0.95，还要核对峰值内存、尾延迟和失败路径 |
| 表达与维护成本 | [实际控件构建](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L3114-L3140)已可用。仍有 [#317 旁路](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_core/lib.zil#L983-L989) 和 [运行期样式缓存](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_style/lib.zil#L2080-L2088) | 先区分动态需求和历史绕行。只把能减少样板、状态或清理义务的方案收回主路径。按预先冻结的改动任务比较，不能用行数代替维护成本 |
| 编译效率 | [#312 配对记录](https://github.com/zil-lang/zil/issues/312#issuecomment-8262756071)报告 Windows 常驻编辑 179.440 → 140.917 ms，仍比历史 128.532 ms 高 9.64% | [输入](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/tools/ci/run_windows_paired_perf.py#L435-L447)是旧集成示例。实际独立工程要另看冷检查、调试构建、私有编辑与独立 Verify 开销，不能把常驻对比当成冷启动对 Rust 的结论 |

**最有价值的下一步是把真实搜索接到后台。** [G9.11](https://github.com/zil-lang/zil/blob/fda6e1a54c44d675cef73cac576314a7c7f03ec4/goal.md#L34)仍引用旧组件和分支。旧 [Win32 示例](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/examples/mainline/zui-integrated/win32_host.zil#L547-L559)使用 `serial @w`。本轮检查的独立工程 18 个生产源文件未见 `serial @`、`Pool<`、`@self.` 或 `std.task`。[输入走同步过滤](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L2205-L2249)，[测试手动交回两张票据](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/test_inspector.zil#L183-L199)。建议在实际产品里验证连续输入、取消、切换录制、关窗后迟到的结果。只让后台持有必要数据，UI 所有者串行发布。能靠类型阻止的错误用类型约束，过期结果仍按版本拒收。保留宿主驱动，不为统计语法覆盖强行重写。

### 2　GM ② 的独占创建与 GM ① 的接入边界

- 独立构建 816dcd79，Linux 文件与路径 5/5，包括 Clang 与 LLVM-API 各 O0/O2、每组 8 轮 8 进程同名竞争。Win64 目标相关 4/4，本机未跑 Windows 原生。[软链接专项](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/crates/zil-driver/tests/stdlib_fs_and_path_native.rs#L598-L616)有 Unix 条件。两个应用分别通过 Linux 与 Win64 检查。Linux Clang O0 跑两份 520 步录制，唯一差异 #42，偏好与 PPM 写出成功。仍用应用原有写入器，没有把上轮 213 项结果迁到新编译器。
- **兼容性。** 对[旧版 io.Error](https://github.com/zil-lang/zil/blob/642460d51994b460f2049c6b494113f829dc111b/lib/std/io.zil#L11-L14) 的九个变体逐一匹配且无通配分支，同一源码在 642460d5 通过，816dcd79 报 `E-MATCH-NONEXHAUSTIVE`，缺 `AlreadyExists`。GM ② 发版前明确这项源码变化与迁移方法。若要求旧代码兼容，再考虑独立创建错误类型。
- **独占创建只决定谁能创建。** 在临时目录对单个子进程设文件大小上限 4 字节并忽略 SIGXFSZ，调用 [write_bytes_new](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/lib/std/fs.zil#L145-L150) 写 8 字节。返回 `Write`，留下前 4 字节，再试为 `AlreadyExists`。这是[写入允许部分进度](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/lib/std/io.zil#L170-L207)的实际后果，超出 #339 的独占承诺。正常写在 umask 022 下为 0644。当前 [File 析构](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/lib/std/io.zil#L12-L15)忽略关闭结果。
- **接入建议。** GM ① 不要把便捷写直接代入[失败不得遗留文件的回调](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/packages/zui_inspector_core/lib.zil#L639-L657)。保留 [Linux 0600、关闭检查和失败清理](https://github.com/zil-lang/zui/blob/a0ca7e9e2cc91866dec884df9361757c6ad6c949/apps/replay_inspector/main.zil#L26-L90)，仅清理本次已独占创建的临时文件，成功后再替换。GM ② 可评估可检查关闭结果的通用能力或等价的完整写入接口。在等价性确认前保留现有有效路径。无需为此整体撤销 #340。

### 3　集成机制建议 · 未修改仓库设置

[工作流](https://github.com/zil-lang/zil/blob/fda6e1a54c44d675cef73cac576314a7c7f03ec4/workflow.md#L34-L37)与[独审规则](https://github.com/zil-lang/zil/blob/fda6e1a54c44d675cef73cac576314a7c7f03ec4/coordination/verification.md#L3-L7)已要求合入前复核精确候选、作者与独审者分离。抽查 ZIL 最近 12 个已合入 PR（#325–332、#335、#336、#338、#340）。候选头可见检查均于合入前成功，作者与合并者都是同一 GitHub 账号，正式 Review 均为 0。最后四个从最后一项检查完成到合并分别为 34、29、30、25 秒。有 7 个 PR 头与最终主线的 Git 文件树不同，可能包含并行合入的改动。这个差别本身不说明 CI 漏测，须核对实际受测的合并结果。仅凭 GitHub 记录无法确认其他窗口有无独审。两个仓的 main 查询均返回 `protected=false`。ZUI 当前未见 PR，第八轮按分支合并后提交主线。

1. **同步施工，分级合入。** 文档、测试和局部修复仍走短 PR 与适用复核。安全、语义、ABI、公共 API、持久化和覆盖验证本身的改动先出候选，保留独立复核窗口。审核并行于 CI，其他工作继续。严重程度决定先做什么，变更风险决定合入证据。
2. **按精确版本交接。** GM ② 在自己的页面标明候选 PR、基线、头 SHA、兼容影响与复现，GM ① 给出实际调用结果，验收页记录通过或退回及对应 SHA。候选变化需复审差异，基线前移需核对最终组合。建议用受保护主分支、必需检查与不同身份审批落实。共用账号时，独立窗口记录仅供追溯，不能充当平台强制审批。
3. **分开记录合入、发布和下游采用。** 上游条件完整可用 `Fixes`，仍依赖消费验证的工作用 `Refs`，或拆出消费侧跟踪项。关闭 Issue 不关闭父能力。PR 检查和合入后[按路径追加的检查](https://github.com/zil-lang/zil/blob/816dcd799553e68d9da6d74f474839e4f4b16f29/.github/workflows/research-llvm.yml#L1-L17)分别报告。以 #340 为例，PR 7/7 成功，主线提交的 [research-llvm](https://github.com/zil-lang/zil/actions/runs/53122753457) 在本轮核对时仍在运行。
4. **合入后仍可退回。** 本轮在隔离副本反向应用 [#340](https://github.com/zil-lang/zil/pull/340) 对应的单父提交 816dcd79，逐文件比对恢复到 13c78349。未修改主线。若严重回归需撤回，先核依赖和回退后会恢复的旧问题，再从最新主线发反向提交 PR、重开原单、以失败用例重做。若原问题已解决且新增的是另一项需求，保留修复并另行跟进。

本轮只更新验收意见。GM ① 继续第八轮未完项，GM ② 优先明确文件 API 兼容与失败语义。公共流程建议由项目维护方决定是否启用。
