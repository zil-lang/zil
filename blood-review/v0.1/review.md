# Blood 的哪些能力值得 ZIL 升级

[返回索引](../README.md) · [实测与复现](evidence.md) · [待讨论的决定](discussion.md)

**建议顺序为测试正确性 → 反例重放和语义查询 → 由应用决定的语言扩展。** 原提案把接口、实现、工具和性能预期合并成 16 项。以下保留编号，按可解决的实际问题拆开。缺少同名语法不直接算作能力缺口。只有[复现页](evidence.md)列出的实验属于本轮实测，其他事实由固定版本的源码或文档支持。优先级均为审查意见。

## 一、保留哪些设计

| 维度 | 对照结论 | 证据范围 |
|---|---|---|
| 域与所有权 | Blood 的 `std.mem.Arena` 已能成组释放并限制切片逃逸。ZIL 的优势是把域身份、同域图、跨域边、紧凑表示、并入及池键来源交给显式规则与独立核验。保留这一模型 | [Blood Arena](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/mem.blood#L1-L14) · [逃逸规则](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/features/ownership-spec.md#L111-L114) · [ZIL 域规范](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md) · [Lean 边界](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/validation/lean/Domain.lean#L13-L37) |
| 独立核验与程序证明 | Blood 也有 BIR 证书核验、所有权检查及发射准入。其项目披露了所有权检查的已知局限。ZIL 的独特组合是常驻验证、可选程序证明、域演算机械化三个层次。保持证明依赖与普通构建隔离 | [Blood 核验器](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/prove/README.md#L5-L33) · [项目披露](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/.github/SECURITY.md#L26-L30) · [ZIL 分层](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/supported-language.md#L65-L69) |
| 并发与清理 | ZIL 无色挂起、稳定帧、词法串行、任务域、取消静止与 `Linear` 清理契合 UI 和有限资源系统。Blood 的 `PoolTasks` 使用 OS 工作线程，VM 可用虚拟时间纤程，原生确定性分叉内联。两者各有取舍，不能从栈预留量推算吞吐或实际内存 | [ZIL 异步](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/async.md) · [ZIL 清理](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L419-L435) · [Blood 并发](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/concurrency.md#L1-L20) |
| 数值、错误与工具 | 已有受检运算、逐运算回绕、错误联合、`defer`、显式导入、语义快照、缓存、LSP、结构化诊断和迁移工具。保留显式依赖与失败语义。把语义查询、测试和性能统计开放给用户有实质价值 | [语言设计](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L103-L129) · [工具支持](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/supported-language.md#L51-L57) · [编辑器](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/editors.md) |

## 二、16 项审查

### A. 先让测试结果可信

#### 9 · 用例筛选、影响面和结果复用｜先修合同，再做筛选，推迟自动跳过

[实测](evidence.md#test) 显示发现和退出码都能造成错误的通过结果。先修 `#[test]`、`bool` 和 `i32`，再做 `--list`、名称过滤、上一轮失败重跑。Blood 的[选择与重放](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/drive/test_run/replay.blood#L1-L18)还要识别宿主效果、环境、清单、工具链、工作目录和不可复用集合。ZIL [语义缓存](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/semantic_cache.rs)能回答编译输入是否变化，无法单独回答文件、时钟或调度是否变化。符号可达也不等于运行覆盖。先报告推荐集合并与全量对照，不据此自动免跑。

#### 6 · 生成、缩减、重放、调试｜最值得移植的用户能力

Blood [测试指南](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/testing.md#L11-L48)和[实测](evidence.md#blood)显示，失败选择序列可以缩减并重放。ZIL [`qc`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/src/qc.rs) 调度外部工具，[Roam](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tools/roam-rs/src/campaign.rs#L186-L207) 已能保留失败属性并缩减编译器用例。[`zil-interp`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-interp/src/lib.rs#L1-L14) 接受已核 Body IR，执行受限编译期计算。把它当完整运行期调试 VM 会引入 I/O、任务和宿主差异。先在原生测试记录选择、失败身份和输入版本，缩减后仍须同一断言失败。调试轨迹另议，默认避免输出全部局部变量。

#### 7 · 确定性仿真与掉电测试｜先做可控事件，再决定是否接管调度器

ZIL [集成程序](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/main.zil#L295-L324)已有旧代次响应注入与取消，[应用入口](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/app.zil#L1338-L1360)有明确校验点。[临时移除代次检查](evidence.md#zui)后，现有集成场景已经能报错，但首先定位到的是下游绘制和绑定检查。先记录输入、代次、分片投递、取消与关闭顺序，验证旧结果无法改写当前列表和资源最终结清。这类应用重放不能覆盖全部线程交错。Blood 的[网络模拟](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/sim/net.blood#L2498)和[掉电扫描](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/sim/fs.blood#L2630-L2683)另建网络及持久化模型，并区分文件内容与目录项同步。仅替换时钟无法得到这些保证。等真实存储应用需要崩溃恢复时再定义磁盘模型。

#### 8 · 轻量验证｜复用已有证明，补运行历史与实现对拍

ZIL 已有 [`BoundedOnly` 和证明状态](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-prove/src/ledger.rs#L95-L130)、[空前提分类](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-prove/src/ledger.rs#L278-L294)、[协议检查](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-prove/src/protocol.rs#L1580-L1618)及 [ZUI、异步协议的变异测试](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/tests/first_class_formal_benchmarks.rs#L1-L13)。逻辑前提可满足和测试真的走过某个分支是两件事。Blood [`pkg/verify`](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/pkg/verify/README.md#L1-L49) 的增量是普通项目可调用的到达计数、有限状态探索、模型与被测实现交叉验证、历史线性化和差分缩减。建议先试 `sometimes` 与小模型与真实实现比对，区分抽样通过、穷尽、预算耗尽、未触发和反例。暂不重建证明内核。

### B. 用已有接口降低开发成本

#### 13 · 语义 CLI 和离线指南｜建议近期试做

Blood [`map/show/guide`](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/skills/blood/SKILL.md) 能直接服务终端和代理。ZIL [查询快照](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/semantic_query.rs#L249-L409) 已有文档符号、工作区符号、定义及新鲜度信息。[CLI 依赖](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/Cargo.toml)没有默认打开 [driver 的 ide 特性](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/Cargo.toml)，接入要控制普通路径的体积和启动成本。先支持按路径列签名、按符号查定义和引用，JSON 带版本与完整性。区分引用、直接调用、动态候选和未知目标。指南和使用说明可由[现有索引工具](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tools/gen_stdlib_reference.py)及可执行示例生成，不再维护一套手写规范。代理成功率需实测。

#### 10 · 派生与元编程｜真实缺口，先让一个派生正确

ZIL [设计已规定生成阶段](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L440-L478)，[属性表已登记 derive](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/attributes.json#L44-L56)。[实测](evidence.md#arithmetic)可解析的 `#[derive(cmp.Eq)]` 未满足真实泛型约束。先让未实现的派生有明确诊断，再对简单记录生成 `Eq`，检查字段能力、重名、已有实现冲突、可见性、跨包失效和源码定位，生成结果重走类型与独立核验。`Hash` 要与相等性一致，`Ord` 要定义全序。Blood [用 BIR VM 展开](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/compiler-workflow.md#L54) 的机制可参考，[HTTP 路由派生](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/pkg/http/app/derive_api.blood)、JSON、CLI、SQL 和 SoA 各依赖实际库与数据合同，不宜绑成一次交付。

#### 14 · 格式化、迁移和项目命令｜按实际使用频率拆分

ZIL 有[保守格式化器](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-syntax/src/format.rs#L1-L23)、[0.9 迁移](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-syntax/src/fix.rs#L93-L156)和[修复重验](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/refactor.rs#L1996-L2020)。先做 `fmt --check` 的幂等、语法岛和注释保真，再考虑 `new` 和文档查询。第二次真实破坏性升级时再抽取 [Blood 式迁移](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/rewrite/migration.blood)，要求预演、幂等、无权限扩大。死代码检查需识别导出和回调根，缓存清理要避开活动文件。工具链分发、更新、基准各有独立成本。

### C. 语言扩展需证明额外收益

#### 1 · 静态服务注入｜能力有增量，语法暂缓

[时钟样例](probes/clock.zil)和[现有 CSV 策略](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/everyday-apps/csv-processor/agg.zil#L1-L33)表明显式泛型已能替换实现。Blood [`needs/provide/layer`](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/effects.md#L5-L47) 的价值是跨多层传递、缺失服务诊断、包装顺序与析构。其存储函数、并行回调和 trait 也有约束。ZIL [`with`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L315-L324) 约束域访问和调用条件。若兼做服务传递，须处理跨包有效签名、闭包逃逸、`dyn`、挂起捕获、取消清理与单态化膨胀。无多次恢复只能排除一类冲突。先在两个真实模块比较显式上下文与隐式传播，不能先验承诺零开销。

#### 2 · 包权限｜有增量，先做依赖和外部调用清单

[ZIL 项目](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/projects.md#L1-L17)已有本地路径隔离和锁指纹，[清单解析](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/project_manifest.rs#L472-L550)没有远端解析或宿主授权图。`with trust` 不负责包级最小权限。Blood [下载包默认权限与传递 Grant](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/packages.md#L27-L33)有价值，但本地包缺省策略不同，调用方传入的服务另算。[允许原生 FFI 的代码拥有进程权限](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/.github/SECURITY.md#L29)。建议先可视化直接与传递宿主调用、外部符号和不确定边，再决定远端依赖启用前必须拒绝哪些行为。编译期授权不能替代进程隔离。

#### 11 · 精炼类型｜缺少自动构造规则，先验证重复程度

[Blood 的 where](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/skills/blood/references/language.md#L176-L186) 区分字面量或路径证明、构造失败和 `check` 返回空值。ZIL 可用私有字段的名义类型、受检构造、`Option` 与 `#spec` 表达同样的业务约束。`:>` 只检查目标数值转换。若多个包频繁重复区间校验，再试有限整数区间，先规定算术后何时忘记范围、外部输入如何验证、泛型和 ABI 如何处理。任意谓词及自动消除检查均需独立论证。

#### 12 · 语法便利与 C 交付｜逐件判断

| 提案 | 现有替代与建议 |
|---|---|
| 插值 | [ZUI 里已有手写拼接](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/app.zil#L79-L119)。先提供写入目标缓冲区的格式化库，明确分配失败、求值次序和脱敏。高频样板仍在时再加语法 |
| `errdefer` | 现有 `defer` 与 `Linear.abandon` 可覆盖部分清理。先区分显式 `.err`、`!` 传播、捕获恢复、取消、构造失败和陷阱。Blood [仅失败清理](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/effects.md#L94-L106) 不能直接确定 ZIL 的取消语义 |
| 整函数回绕 | 保留 `+%`、`-%`、`*%`。同一函数常混用索引、长度与回绕计算，函数级默认会影响后续加入的普通运算 |
| 状态循环、`for … else` | [现有块与带值 break](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L299-L307) 已能写无递归循环。[ForExpr 文法](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/grammar.ebnf#L86-L94) 未含 `else`。新增形式主要减少样板，优先级低 |
| 尾部字段标签 | ZIL 已有上下文记录与字段默认值。函数实参向最后一个配置参数隐式收集需另定重名、展开与求值顺序，先在 ZUI 作者接口比较 |
| C 头文件、动态库、静态库 | 现有 C 调用、布局和回调支持不等于成套发布。Blood [构建选项](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/drive/cli_parse.blood#L93-L97)可参考。有外部消费者时优先验证生成头文件、双库共链、符号隔离、所有权和错误约定 |

### D. 性能结论需要同一工作负载

#### 3 · 编译期消除运行检查｜先测剩余开销，再决定证明范围

Blood [BIR 核验](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/prove/README.md#L5-L51)涵盖边界、溢出、除法和移位。ZIL [目标枚举](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-ir/src/body/cert.rs#L137-L165) 比实际的[按需合成范围](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-solve/src/lib.rs#L1104-L1164)宽，现有用途集中在分离，[核验器](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-check/src/certificate.rs#L109-L148)独立检查。可选 `no_trap` 能验证一部分运算，[后端仍生成受检路径](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/place_assign.rs#L1723-L1773)，而 LLVM 已能消掉一部分。[实测对照](evidence.md#arithmetic)说明只数前端 IR 会高估收益。

若在真实 O2 热循环仍有可观成本，先只试一类稳定长度下标。证明须绑定具体指令、支配条件、位宽符号、长度来源和写入失效。无证明保留检查，错误声称须拒绝，双后端验证相同陷阱行为。独立复核可以让搜索器留在可信基之外，新增核验规则和后端消费仍需审计。不能承诺可信基零增量。

#### 4 · 资源预算与 profile｜值得先实现观察能力

ZIL 已有 [`--no-heap`、异步 RAM 上界](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/async.md)、工作配额和编译报告。`--profile native|managed` 是执行配置。[Blood 预算](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/perf.md#L9-L50)提供函数级分配、缓冲区拷贝与步数限制，预算本身会阻止内联。先在测试包装器内测分配次数、字节、拷贝和剩余陷阱，区分源操作与优化后执行，明确子任务归属。稳定可重复后再讨论语言契约。

#### 5 · SIMD、SoA、SSO 与后端｜分别决策

| 分项 | 对 ZIL 的判断 |
|---|---|
| [显式 SIMD](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/simd.blood) 和对齐 | 自动向量化与可编程向量语义不同。优先对解析与像素处理比较标量、自动和显式路径。对齐已在 [ZIL 属性表](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/attributes.json#L31-L44) 登记，不能据此承诺所有布局生效。保留标量回退 |
| [SoA](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/soa.blood#L1-L13) | Blood 生成受限伴生列容器。ZIL 可以手写多列，先验证各列同长、部分构造回滚和借用分离，再谈派生 |
| [短字符串](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/skills/blood/SKILL.md) | ZIL [String 与借用 Str](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/string.zil#L1-L12) 已分开。先测短字符串比例、分配和移动字节。23 字节是特定布局选择，不能直接套给 Wasm32 或长寿命域对象 |
| ThinLTO、PGO | [ZIL 分区与增量 O2](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/build.md#L76-L96)已有跨函数优化机会。独立评估发布构建的训练输入、代码尺寸、链接时间和缓存失效 |
| [开发后端](https://github.com/anomalyco/blood/tree/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/dev_x64)、热重载、Wasm | 在真实编辑流程中先分解前端、核验、生成、链接时间。若大头在前端，新增后端无从改善。热重载另需状态迁移与旧任务收尾，Wasm 另核宿主和体积。没有测到对 ZIL 的通用倍数优势 |

#### 15 · 性能门与拷贝回归｜近期可借鉴方法

[产品门](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/validation/product-gates.json)已经要求同任务、资源与错误合同，并检查中位数、尾部、内存和非零执行。[Windows 配对工具](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tools/ci/run_windows_paired_perf.py#L1-L15)已有交错采样。补齐可复用的输出对照、固定对手版本和噪声过大时不判胜。Blood [bbench](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/apps/bbench/README.md#L5-L20) 默认多命令核对输出，但允许关闭，绑核和负载限制也是选项。其 [clone 名单](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/tools/std-silent-clone-ratchet.tsv)适配其所有权规则。ZIL 应跟踪实际复制字节与分配，而非照移名单。附件里的第三方速度和体积倍数不作为决策依据。

### E. 标准库和生态

#### 16 · 安全默认值与第一方库｜按消费者分拆

[现有库](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std)提供容器、文本、I/O、网络和 UI，[日常应用](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/everyday-apps)已有 JSON、CSV、HTTP 与 CLI 代码。示例离可发布库尚需明确错误、资源上限、兼容与测试。优先找到第二个消费者再提取 JSON 或 CLI。HTTP、正则、压缩、SQL 和 GPU 各有独立维护成本。ZUI 平台路线保留在 [ZUI 评审](https://github.com/zil-lang/zil/tree/review-zui/zui-review)。

- 先考虑默认隐藏敏感输出、显式访问和不可信键的随机化容器接口。[ZIL 哈希回调](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/pod_hash_map.zil#L13-L22)可供复用。对照 Blood [Redacted](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/crypto/redacted.blood)、[SecureMap](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/std/map/secure.blood)，脱敏和内存擦除要分别说明保证。`SingleFlight` 需定义取消时等待者的行为，`CachePadded` 需按目标验证对齐，均可先做库组件。
- 密码和 TLS 的生产实现只考虑审计成熟的外部库与窄接口，显式选择、明确适用版本。[Blood 自己也要求选择后端](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/README.md#L225-L232)。不从语言热度推导安全成熟度。

## 三、可推翻本轮建议的事实

若两个独立应用显示显式传参无法表达必要的权限传播，重开服务语义讨论。若真实 O2 热路径的残余检查占主要成本，优先做一类可复核消除。若现有工具已能可靠回答某项查询或稳定重放同一失败，直接复用。每次调整附上基线、输入、反例或测量，不以功能数量排名。
