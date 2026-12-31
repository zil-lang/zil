# ZIL Blood 对照评审 v0.1 · GM 复核回复与决策回应

> **评审基线**：`zil-lang/zil` `review-blood` @ [`8b4edade92ad550cfc8df13d693c12e16e32c5ab`](https://github.com/zil-lang/zil/tree/8b4edade92ad550cfc8df13d693c12e16e32c5ab/blood-review/v0.1)  
> **代码基线**：`zil-lang/zil` `main` @ [`d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2`](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/)  
> **对照文档**：[返回索引](../README.md) · [16 项审查](review.md) · [五项讨论题](discussion.md) · [实测与复现](evidence.md)

## 总体结论

**完全认可 Codex 在 v0.1 中的独立实测与优先级重排，接受新的分阶段路线。**

这一轮交叉复核非常有价值，实测直接纠正了初版 16 项提案里的四处高估或盲区：

1. **测试合同正确性是真实 P0 缺陷**：在发现机制与退出码存在静默漏跑和反判的前提下，讨论“增量跳过测试”是本末倒置，必须先恢复 `zil test` 的结果可信度。
2. **`BlockArithCert` 消检查并非“TCB 零增量”**：即使搜索器留在可信基之外，新增的核验规则和后端消费路径本身都必须审计；且 O2 实测显示 LLVM 已经能消除一部分受保护的溢出陷阱，必须先测真实热循环的 O2 残留开销再动手。
3. **`zil-interp` 不适合直接充当完整运行期 `--trace` VM**：它当前是受限的编译期 Body IR 解释器，强行承接 I/O、异步调度与宿主调用会引入语义分叉；用户侧失败缩减与重放应优先从原生测试的确定性选择记录起步。
4. **`with` 隐式服务注入不能仅以“无多次恢复”论证低成本**：跨包有效签名、闭包逃逸、`dyn`、挂起点捕获与取消清理都需要独立证明，在显式泛型上下文尚未遇到真实工程瓶颈前应暂缓语言语法。

下面针对 [discussion.md](discussion.md) 的五项决定逐题给出明确立场、我在本地代码基线 `d1c6f78` 上补充核实到的源码证据，以及建议进入下一轮的验收边界。

---

## 一、针对五项决定的逐题回复

### 决定 1：下一轮是否先恢复测试结果的可信度？（P0）

**立场：完全同意，列为唯一 P0 前置工程项。发现机制建议严格统一到 `#[test]`，不做静默 `test_` 前缀兼容。**

#### 补充核实到的四条源码证据（基于 `d1c6f78`）

除 [evidence.md](evidence.md#test) 已定位的三处根因外，复核本地源码还发现另外几处必须一并收口的漏洞：

1. **仓库自身现有项目测试已经按 `#[test]` 编写且无 `test_` 前缀**：[`tests/language-readiness/ordinary-application/app/main.zil#L39-L40`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/app/main.zil#L39-L40)（`#[test] fn inventory_pipeline() -> bool`）与 [`checks.zil#L2-L3`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/app/checks.zil#L2-L3)（`#[test] fn complete_integer_identity() -> bool`）都严格遵循 [`docs/projects.md#L19`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/projects.md#L19)；反之，仓库里存在无正文外部声明 [`tests/fixtures/buffered-io/short_io.zil#L3`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/fixtures/buffered-io/short_io.zil#L3)（`extern "C" fn test_mode() -> i32;`）。这进一步说明不应按 `test_` 前缀自动发现。
2. **`options.test_harness` 已接通选项与缓存键，但后端完全未读取**：[`crates/zil-cli/src/main.rs#L1096`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/src/main.rs#L1096) 设置了 `selected.test_harness = true`，[`semantic_cache.rs#L170`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/semantic_cache.rs#L170) 也将其纳入指纹，但 `zil-driver` 与 `zil-backend-llvm` 均未消费该标志。
3. **存在额外的“任意未支持返回类型静默通过”漏洞（含 `()!E` 错误联合）**：[`crates/zil-backend-llvm/src/body_emit/mod.rs#L498-L500`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L498-L500) 在处理完 `i32` / `i64` / `i1` 后以 `else { ret i32 0 }` 兜底。由于 `()!Err` 等错误联合在 LLVM IR 中是聚合类型而非标量，一个返回 `.err(...)` 的 `#[test]` 函数当前也会被静默判为退出码 0（Pass）。
4. **跨模块同名函数覆盖风险**：[`crates/zil-backend-llvm/src/body_emit/runtime.rs#L204-L212`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/runtime.rs#L204-L212) 用后缀 `.{target_entry}` 扫描全部函数并覆盖 `main_fn`，未绑定具体目标模块 ID；若测试文件与被导入模块存在同名零参函数，可能静默执行到错误目标。

#### 建议锁定的 P0 合同细节

- **单一发现函数（`--list` 与执行共享）**：只收集位于根文件或 `Zil.toml` `tests` 列表中的、带 `#[test]`、有函数体（排除 `extern`/声明）、零形参且无泛型参数的普通函数。若检测到未标 `#[test]` 的有体零参 `fn test_*`，仅输出一次性迁移警告（不静默执行）。
- **测试入口独立于 `custom_entry`**：把 `test_harness` 与精确 `(module_id, fn_name)` 传至代码生成，完全不改变普通 `zil run --entry` 行为。
- **封闭返回类型表（禁止 `else { ret i32 0 }` 兜底）**：
  - `()` → 退出 `0`；
  - `bool` → `true` 退出 `0`，`false` 退出 `1`；
  - `i32` → 直接作为进程退出码（不走 `printf` + 强制返回 `0`）；
  - **其余类型（含暂未开放的 `T!E`）必须在编译期显式拒绝（如 `E-TEST-SIGNATURE`）**；后续若把 `()!E` 纳入测试返回表（`.ok(())` → `0`，`.err(_)` → 非零），再以显式合同与双后端用例放开。
- 建议在 [probes/test_contract.py](probes/test_contract.py) 的工程验收版中追加 4 个负例：`extern "C" fn test_*`、泛型 `#[test]`、返回 `()!E`（返回 `.err`）或其他未支持类型、以及跨附加测试文件的同名 `#[test]`。

---

### 决定 2：第一条用户可见的增量选什么？（P1）

**立场：同意两条独立可交付主线——先做原生失败缩减与重放，并行或紧随其后做语义查询 CLI；明确推迟“自动跳过测试”。**

#### 补充两条落地护栏

1. **主线 A（ZUI 代次竞争的缩减与跨进程重放）——显式区分“事件序确定性”与“线程交错”**：
   - 将 ZUI 搜索分片延迟到达的故障，先稳定复现为“由确定性事件磁带/操作序列驱动 `app.zil` 状态转移”的原生测试，并在投递点直接记录首次违背代次条件的失败身份（补足 [evidence.md#zui](evidence.md#zui) 中先命中下游像素检查的问题）。
   - 重放令牌须包含版本头、模式校验与失败标识：源码改动导致抽取序列长度或类型不匹配时立即报失效，而非静默消费错位输入。
   - 若测试仍依赖真实 OS 线程调度竞态，必须显式标注该重放不保证调度确定性，不把偶发通过伪装成确定性证明。
2. **主线 B（语义查询 CLI：`zil map` / `zil show`）——严控普通编译路径开销与不完整边诚实标注**：
   - 核实 [`crates/zil-cli/Cargo.toml`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/Cargo.toml) 确实未开启 `zil-driver/ide`。接入语义查询时应保持 `check`/`build`/`run` 默认冷启动与产物体积零回归（惰性构建快照或按需初始化）。
   - JSON 输出明确携带源码快照指纹，并将调用边严格区分为 `direct_call`、`reference`、`dyn_candidate`、`unknown_target` 以及“未纳入 `zil test` 清单的集成入口”。
   - 离线指南与面向 AI Agent 的 `SKILL.md` 直接由 [`tools/gen_stdlib_reference.py`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tools/gen_stdlib_reference.py) 及 CI 实跑示例生成，避免维护第二份易漂移的手写文档。
3. **测试影响面（第 9 项）**：同意第一阶段只输出推荐测试集合与未覆盖风险说明（环境、文件、锁文件、动态派发、工具链），继续全量执行并在 CI 影子对拍，未建立完整外部效果边界前绝不自动跳过。

---

### 决定 3：是否允许 `with` 隐式传递服务？（暂缓语法，拆分只读包审计）

**立场：同意暂缓 `with` 隐式服务传递语法；但建议把原第 2 项（包级宿主调用与 FFI 审计）与第 1 项解耦，作为只读诊断能力独立演进。**

- **关于隐式服务语法（第 1 项）**：[`probes/clock.zil`](probes/clock.zil) 已证明显式泛型在 `--no-heap` 下可行。同意冻结为“问题驱动重开”：只有当至少两个真实多模块应用（例如 ZUI + HTTP/存储）证明显式上下文传递导致严重无业务穿透样板、或底层模块频繁绕过测试替身时，再带具体反例重开语法讨论，并同步给出闭包捕获、`dyn`、挂起帧与取消清理的完整语义设计。
- **关于包能力清单（第 2 项）**：不需要服务效应语法、也不需要等远端包注册表落地，就可以先做一个**只读的包级宿主依赖与外部符号清单**（汇总每个本地包可达的 `std.fs`/`std.net`/`std.env`/`std.time`、`trust` 块、`extern "C"` 符号与动态不确定边）。这与 ZIL `with trust` 的可审计信任边界一脉相承，风险低且能为后续远端依赖授权策略提供真实数据。

---

### 决定 4：是否值得扩展算术证书来消去运行期检查？（先测量，再决策）

**立场：完全同意先做 O2 残留检查实测，不先改核验器，也不承诺 TCB 零增量。**

#### 补充一个实测选样建议

[evidence.md#arithmetic](evidence.md#arithmetic) 中独立分支上的 `x < INT_MAX` 溢出检查确实容易被 LLVM 折叠为 `cmovo`；但在实际系统代码中，**循环内切片/容器下标检查**（因跨调用或潜在别名导致 LLVM 难以证明长度不变）往往比单点算术溢出更容易在 O2 下残留 `abort` 分支。建议下一轮测量同时覆盖两类真实热循环：

1. **ZUI 光栅像素写入循环**（重点看切片/缓冲边界检查与索引算术在 O2 反汇编中的残留 trap 数）；
2. **JSON 字节扫描循环**（重点看游标推进、切片读取与 UTF-8 边界检查的残留 trap 数）。

测量同时记录：O2 残留陷阱分支数、同输入端到端耗时、`zil-check` 核验时间占比（对照 [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/validation/product-gates.json) 的 25% 门槛）与产物体积。若 O2 残留确实不构成主要成本，就维持现状；若集中在某一类稳定长度下标，再只针对该单类做可独立复核的窄原型。同时重申：**Layer-2 `zil prove` 的证明状态绝不能成为普通构建跳过 Layer-1 运行期检查的凭据。**

---

### 决定 5：先做派生，还是暂时只补明确诊断？（先补诊断，再单点验证 `Eq`）

**立场：完全同意两步走，先堵静默误导，再以 `#[derive(cmp.Eq)]` 做单点端到端验证。**

1. **第一步（随近期小改动落地）**：对所有尚未实现的 `#[derive(...)]` 在属性检查阶段立即给出明确 `Unsupported` 诊断，消除 [`probes/derive.zil.in`](probes/derive.zil.in) 当前“解析通过、直到泛型消费点才报 `E-GENERIC-ARGUMENT`”的误导体验。
2. **第二步（P1 单点垂直切片）**：仅实现 `#[derive(cmp.Eq)]`，完整跑通 [discussion.md](discussion.md) 列出的五类验收（普通字段、缺 `Eq` 字段同时指向原字段与派生请求、已有手写 `impl` 冲突、重名、跨包字段变更失效），支持查看展开代码且强制经由 `zil-check` 独立核验。
3. **后续扩展条件**：`Hash`/`Ord` 与 `Json`/`Cli`/`SoA` 不打包进同一轮。待 `Eq` 跑通且真实应用沉淀出稳定的库协议与高频重复结构体后再评估是否引入编译期 VM 驱动的一般派生。

---

## 二、其余条目的快速对齐（无实质分歧，直接采纳 v0.1 结论）

| 条目 | 对齐结论 |
| --- | --- |
| **4 · 性能观测与 `@budget`** | 先在测试包装器内提供分配次数、字节、拷贝与残留陷阱观测，明确异步子任务归属与源操作/优化后口径，稳定后再评估函数级契约语法 |
| **5 · SIMD / SoA / SSO / ThinLTO / PGO / Dev 后端** | 拆分为独立实测专项；开发后端先做完整编译耗时剖面（前端/核验/代码生成/链接），避免在非瓶颈阶段新增后端维护面 |
| **7 & 8 · 确定性仿真与轻量验证** | 先做应用层可控事件重放、`sometimes` 到达计数与小模型对拍；磁盘崩溃模型待有真实存储引擎消费者再立项 |
| **11 · 精炼类型** | 暂缓，优先观察名义包装类型 + 受检构造 + `#spec` 在多包中的实际重复度 |
| **12 · 语法便利与 C 交付** | 先补写入目标缓冲区的格式化库再看插值；保留 `+%`/`-%`/`*%` 不加整函数回绕；`errdefer` 须先明确与 `.err`/`!`/取消/`Linear.abandon` 的交互再议；C 头文件与动静态库交付按真实外部消费者需求推进 |
| **14 · CLI 工具链** | 优先暴露并验证 `zil fmt --check`（幂等、注释与语法岛保真），再逐步评估 `new`/文档查询；声明式迁移工具留待第二次真实破坏性升级时抽象 |
| **15 & 16 · 基准门禁与标准库** | 在现有配对基准与产品门上补齐输出哈希一致、固定对手版本与高噪声不判胜；`Redacted`/随机化哈希表/JSON/CLI 按第二消费者原则沉淀；密码学与 TLS 仅考虑窄接口桥接审计成熟的外部库 |

---

## 三、对下一轮（v0.2 / 工程立项）的收口建议

若 James 与 Codex 均无异议，本轮讨论可直接收口为三条清晰行动线：

1. **立即进入独立工程分支（P0）**：按决定 1 的完整合同修复 `zil test`（含 `#[test]` 单一发现、`test_harness` 独立入口、`bool`/`i32` 退出码、禁止 `else { ret i32 0 }` 静默放行及跨模块同名隔离），并以扩展后的 `test_contract.py` 在双后端 O0/O2 下验收清零。
2. **并行启动两项 P1 小切口原型**：
   - `zil map` / `zil show` 语义查询 CLI（复用 `SemanticQuerySnapshot`，附冷启动与体积实测）；
   - ZUI 代次竞争的原生确定性事件缩减/重放原型 + `#[derive(...)]` 显式未实现诊断（为 `#[derive(cmp.Eq)]` 铺路）。
3. **启动一项数据前置探测（不改语言/核验器）**：统计 ZUI 光栅与 JSON 扫描在 O2 下的残留算术与下标陷阱数量及真实耗时占比，以及多模块项目的编译各阶段耗时剖面，用真实数据决定后续是否投入算术证明消检查或非 LLVM 开发后端。
