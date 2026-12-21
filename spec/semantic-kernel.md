# 语义内核与证书核验架构合同

本合同定义编译器中段的终态职责。它取代“Analyze 与 Verify 各自重建同一安全事实”的旧约束（见 `docs/architecture/compiler.md` `ZIL-ARCH`）。语言规则仍以 `_zil_design.md` 正文与具名附件为准；本合同只规定这些规则在编译器中的唯一承载位置和核验方式。

## 1. 原则

1. **规则唯一。** 每个操作的结构、类型约束、状态转移、安全前提和资源效果只有一份权威定义。
2. **职责解耦。** Analyze 负责求解与诊断；Verify 负责核验候选证明并授予安全准入。
3. **独立性的含义。** Verify 不信任 Analyze 的结论，只依据原始 IR、规范语义和可核查证据确认安全。Verify 不要求用第二套算法重新推导相同事实。
4. **授权唯一。** 只有 Verify 可以构造 `VerifiedModule`。缓存命中、反序列化、指纹相同或 Analyze 的成功结果，都不能单独构成授权。
5. **共享不等于免检。** 共享规则消除漂移，但不消除规则自身的错误。语义内核必须由不调用内核的独立测试约束（§8）。

## 2. 层次与依赖

| crate | 职责 | 禁止 |
|---|---|---|
| `zil-ir` | `body` 模块：类型与名义定义、规范 Place、合并后的指令集、OpSpec、证书与 SourceMap schema、Wire 编解码 | 求解、诊断策略、授权 |
| `zil-semantics` | 状态域、≤ 与合流、转移规则（多后继、分支条件）、安全前提、边语义、出口义务、调用合同和区域约束的合法性 | 不动点调度、诊断流程、`VerifiedModule` |
| `zil-typeck` | 名字解析、类型推导、泛型实例、类型约束；降为 body IR；产出规范 SourceMap | 安全判定 |
| `zil-solve` | 状态不动点、区域求解、来源推断、证书生成、完整诊断 | 构造授权 |
| `zil-check` | IR 结构校验、证书检查、Source→IR 保真核验、CT 原定义核验、唯一授权 | 信任候选结论 |
| Lower / Backend | 只消费已授权的 body IR 与 OpSpec | 自带准入白名单 |

`zil-check` 的 `fidelity` 与 `ct_original` 模块可以依赖 `zil-syntax`，以便对照原始源码独立核验；其他模块不得依赖它。

## 3. Body IR

- **类型。** 类型驻留在表中，用 `TyId` 引用。名义类型通过 `AdtId` 指向唯一的 `AdtDef`：类别为 Struct / Enum（含可选域归属 `struct @S` 与紧凑域配置），含变体和字段声明（每个字段带类型与所有权标记）。`Ref{unique, source}`（`T^` / `T~`）、`ScopePtr`（`T@p`）、`RawPtr{write}`（`T^&` / `T~&`）、`ErrorUnion`（`T!E`）、`Tuple`、`Array`、`Slice`、`Closure`、`Dyn`（`dyn Trait^` / `dyn Trait~` / `Box<dyn Trait>`）、`Task` 等都是类型构造子。域是一等参数。
- **字段身份。** `FieldRef = {adt, variant, field, args}`，表示一个字段声明。名字只用于诊断。
- **位置身份。** `Place = Root + [Field(FieldRef) | Variant(VariantRef) | ErrorArm(bool) | Index(Operand) | ConstIndex(u32) | Deref]`，其中 `Root ∈ {Local, Capture(u32), Param(u32), Static}`。不同实例上的同一 FieldRef 是不同的 Place。
- **操作集合。** 按语义族合并为：Place 访问（读、拷贝、取走、写入、借用、域安置、标签、丢弃、预留/提交/放弃替换）、值构造（聚合、变体、错误联合、闭包）、标量运算与转换、调用（`Callee = Direct | Indirect | Closure(mode) | DynSlot | Foreign`）、内建协议 `Intrinsic{id}`（`Vec`、`Pool`、`Box<dyn Trait>`、`Mutex`、无栈异步原语、`Sync`），以及作用域与存储标记。旧 IR 中 Local/Address 成对、逐容器、逐类型的变体不再保留。

## 4. OpSpec

OpSpec 是 `InstructionKind` 上的一组穷尽静态方法，不在运行时构造对象：

| 部分 | 内容 |
|---|---|
| operands | 每个操作数的角色：Consume、Copy、Borrow{mut}、PlaceBase、Index、Callee、Arg(n)、Receiver |
| places | 指令作用的规范 Place 及其投影路径 |
| constraints | 只依赖声明与类型的结构约束：字段存在、字段类型允许该访问模式、结果类型规则 |
| effects | 静态效果，即该指令“尝试”做的操作：Read、Write、Init、Move、Borrow、PlaceInScope、Drop、ChangeVariant、Relocate、ReplaceInstance、EndLifetime、Create、Call、Protocol、Scope、Storage（对应 `_zil_design.md` `ZIL-ORIGIN` / `ZIL-ACCESS`） |

**覆盖规则。** OpSpec 与 `zil-semantics` 的转移函数对全部指令穷尽匹配，在模块级 `deny(clippy::wildcard_enum_match_arm)`。每条与安全相关的指令必须给出转移规则或明确的拒绝规则。只关心部分效果的检查器可以按效果类别显式忽略其余操作。

效果只描述尝试，不证明安全。安全由 §5 的转移与前提决定。

## 5. 语义内核

- **状态域。** 每个规范 Place 的初始化/移出状态；活动借用与域来源（来源、投影、模式、依赖）；拥有值与线性类型（`Linear`）清理义务；协议与挂起状态；域约束变量。基数分 One/Many，强更新只作用于 One（`docs/architecture/compiler.md` `ZIL-ARCH` / `_zil_design.md` `ZIL-ORIGIN`）。
- **转移。** `transition(op, state, ctx) → Result<Successors, Violation>`。后继可以多于一个，并可带分支条件，例如容量满、错误分支、Pending/Ready。
- **边语义。** 正常、错误、取消、挂起、隐式清理和循环出口都是显式边，各自带边上的效果。
- **出口义务。** 每个函数出口必须结算全部所有权、线性类型、借用与任务域静止义务。
- **调用。** 用 callee 有效签名摘要实例化调用合同；摘要本身是证书的一部分。
- **域约束。** 内核给出约束的生成规则和约束成立的判定，不负责搜索区域解。
- **检查陷阱归属。** 带检查的算术、移位、转换和 `Index` 投影的越界检查都由操作本身承担，机器降级必须在操作处生成检查；内核与核验器不依赖生产者额外插入的 `Assert`。
- **tag 分支收窄。** 对 tag 局部（读自某 Place 的 `Discriminant`/`ErrorArm`）做 `Switch` 时，每个 arm 边确立对应 variant；otherwise 边上，若 arm 已覆盖全部 variant 则该边不可行，若只剩一个 variant 则确立该 variant。穷尽 match 因此可以把 otherwise 指向 `Unreachable`，由语义证明其不可达。
- **drop flag。** Body 可声明 `(flag, place)`：flag 是非参数的 `Bool` 局部，place 是不含 `Deref`/`Index` 的局部内联 Place，每个 flag 至多声明一次。声明本身不授予任何事实。执行 `flag = true`（或 `false`）时，若 place 的整棵子树确定已初始化（或确定未初始化），确立 must 事实"flag 等于 place 已初始化"；合流取交集。对 `flag` 做 `Switch` 时，取值固定为 0 的边上 place 子树置为未初始化，固定为 1 的边上置为已初始化。证书以 `FlagClaim` 陈述，必须与声明一致。这是 `_zil_design.md`（`ZIL-CLEANUP`）条件关闭中的 flag 形式。
- **键控事实失效（共用规则）。** 以局部为键的事实（tag、flag）在该局部被写入、移出、存储起止或被创建可写 loan 时失效；被借用 Place 发生相交写入时同样失效。flag 事实对 place 内部的任何写入也失效，因为那会改变初始化状态。

### 5.1 借用（loan）模型

- **loan 身份。** 每个 `Ref`（`x^` / `x~`）借用点产生一个 loan，记录 Place、种类（Shared / Exclusive）、是否锚定本帧存储（路径上没有 Deref），以及被借存储能否再保存引用。另设伪 loan `EXTERNAL`，代表本帧以外的存储。loan 表与局部活跃性只由 IR 推出，求解器和核验器各自独立构建，结果相同。证书只能用创建位置引用 loan，不能改写 loan 的 Place 或种类。
- **携带关系（may 事实）。** 记录每个局部可能让哪些 loan 保持存活；合流取并集，`⊑` 为逐局部的子集关系。参数和捕获只要类型可能含引用，就携带 `EXTERNAL`。
- **存活判定。** 先取活跃局部，再闭包加入“被已保留局部的 loan 所借的局部”，得到保留集。loan 存活，当且仅当保留集中有局部携带它。每条指令之后、每条边上都按此修剪。
- **冲突判定。** 只比较同一 root 上相交的 Place。跨 root 的别名一律经由引用所携带的 loan 体现，而每次创建 loan 都要与全部存活 loan 核对。读、共享借用只与 Exclusive 冲突；读 tag 还与 Exclusive loan 冲突；移动、写、释放、独占借用、存储开始或结束与任何 loan 冲突。
- **流动。** 写入值所携带的 loan 流向被写存储：
  - 写整个局部是强更新，写局部的部分是弱更新。
  - 经引用写入时，流向该引用可写 loan 的锚定局部；若可达 `EXTERNAL`，不得写入锚定本帧的 loan。
  - 调用时，实参 loan 流入其可写、可存引用的锚定存储。任一实参只要可达 `EXTERNAL` 且类型可存引用，就不得同时传入锚定本帧的 loan，除非经已核验的域合同提供精确摘要。
- **事实失效。** 创建可写 loan 时，被借 Place 上的 variant/tag 事实立即失效；loan 存活期间，冲突规则阻止重新建立这些事实。
- **出口。** 返回值的 loan 闭包中不得含锚定本帧的 loan。

## 6. 证书与健全性义务

证书由 Analyze 生成，经 Wire 传输时一律视为不可信。内容包括：若干块的入口不变量（默认取汇合点与循环头，也可以给出任意块）、区域解、函数摘要与调用合同实例化、来源声明，以及取消与协议所需的额外证据。

Verify 必须逐项核验：

1. 入口不变量覆盖初始状态。
2. 每条指令的转移都满足安全前提。
3. 对所有边 e，均有 \(F_e(I_{src}) \sqsubseteq I_{dst}\)，包括隐式清理、错误、取消、挂起和循环出口边。
4. 所有出口义务都已结算。
5. 不可达只能由语义推出，不接受断言。
6. 调用效果符合摘要；递归 SCC 按归纳合同核验。
7. 区域解满足全部约束。

证书缺项、出现 Unknown 或任一核验失败，结果都是 SafeReject。证书的字节数、解码与核验成本全部计入预算。

## 7. Source→IR 保真

IR 安全与 Source→IR 保真是两个独立合同：

- typeck 是规范 SourceMap 的唯一生产者。SourceMap 只是候选证据。
- `zil-check::fidelity` 用原始 AST 和声明事实（例如源码中的字段名经声明解析得到的 FieldRef）重新解析关键关系，再与 IR 中的 Place 和操作比对。关键关系包括字段选择、求值顺序和资源操作。
- solve 不重建原始语义。

## 8. 内核的独立约束

以下测试资产不得调用 `zil-semantics`、`zil-solve` 或 `zil-check` 的实现：

1. 独立手写的语言语义反例。
2. IR 恶意变异（手写，或按 IR 结构枚举）。
3. 合法程序的等价变换，裁决必须不变。
4. 原生执行对照：Rust oracle 加清理观察。

## 9. 迁移

- 新管线由 `zil-typeck`、`zil-solve`、`zil-check` 和 body IR 构成。旧 `zil-types`、`zil-analyze`、`zil-verify` 冻结为参考，并作为基线收据的来源，不再修改。
- 新管线在冻结基线上不回退之后，整体删除旧 crate。两者之间不建桥接层，也不做零分歧差分。
- 同一语义族只由一套生产实现承担。规范、policy、接口声明随代码在同一交付中更新。

---

## 10. 内部 Wire、运输表示与动态/语义作用域核验合同

本节收编编译器中段关于原始语义作用域、动态派发实现见证、拥有动态存储、仿射互斥锁、保留 Trait 前缀及 `ZIL-0.10` 有效签名的内部运输与独立核验合同。所有运输记录一律视为**不可信操作数**，字段存在或往返编码成功绝不授予来源、能力或安全权限。

### 10.1 原始语义作用域、Core→Typed 完整求值与 Wire50 / CT10 边界

- **原始构造发生与联合推导**：省略混排实参的普通名义构造保留 `RecordConstructor` 真实声明 ID、原 Construct site 与完整有序字段，从全部字段联合推导 Type/Const/Life 并证明全部要求（拒绝欠定 phantom 或矛盾）。构造生命周期发生使用独立保留路径 `Construct.occurrence_path + [u32::MAX - 1, 0, mixed_ordinal]`（`mixed_ordinal` 为原声明混排中 Life 形参序号）；仅当全部相关字段的原 outer $\sigma$ 同为同一原 rigid Input 时保留该 Input，否则建立本次构造的独立 region 并证明有向来源关系。
- **原始定义、实例与刚性代表（Rigid）**：
  - `FunctionWithBody` 保留完整原义务体（`CoreBlock<SemanticTypeRecipe>`）与全部原分支/未使用定义；`External` 对应真实外部声明，`Declaration` 仅对应抽象 Trait 成员。`site_nodes` 将原 SiteId 唯一绑定至原体节点；`names` 仅记录真实声明绑定与遮蔽关系。
  - 原 Call 混排实参保留显式 recipe 或 `Infer`，在 caller 原定义域求解并验证目标全部要求（不得用目标待证 `where` 自证或以单个具体实例猜解）；Typed 发布前所有 `CoreInferred` 必须完全物化。
  - 每个 Type/Const 特化保留真实 rigid 代表程序；原始生命周期在代表中保持独立（显式 `LifeEqual` 方可证明相等，`Outlives` 或调用方偶然同图像不构成定义前提）。精确类相等与 callable 角色适配是不同判断。
  - `SemanticEnvironmentFormal.source` 与 `kind` 在真实词法 parent/creator 定义域解释；`SemanticEnvironmentInstance.actuals` 在创建站点求值并封闭为 child 幽灵实参。仅经内层闭包转发的自由名使用 `SemanticImplicitLifetime.occurrence_path = [42, nested_constructor_node, environment_formal]`。
  - `StorageBase::Receiver` 仅属于已独立核验的非消费直接 `Fn^`/`Fn~` 闭包环境头（空路径 + Invocation binder；规范顺序：parameters、captures、Receiver、result；不带语义类行）。普通 Trait `Self` 仍为 `Parameter(0)`。
- **Core→Typed 求值与 `BorrowedStorage` 规范形式**：`SemanticTypeValue::Core` 与 `SemanticActual::CoreRecipe` 保存未求值完整 recipe；Typed 实际 SSA、local、签名、捕获与容器元素必须保留规范完整 Type。含非零持久域（含 phantom 类）的聚合以 `BorrowedStorage<T>` 表示；根借用 `T^`/`T~` 与域指针 `T@p` 保留原指针节点并以外部域描述外层发生，不得无故剥除已有 nominal `BorrowedStorage`（即使 N0）或对根指针加双层包装。逻辑类域与物理借入叶分别核验。
- **Wire50 / CT10 与冻结上下文（`ZILCTP2`）**：
  - Runtime schema/Wire 与 Typed 身份域为 50，CT artifact 与依赖身份域为 10；不支持的可执行消费者明确拒绝，旧版本与未知版本拒绝。`FunctionWithBody.protocol_contracts` 与 foreign 原声明头均从变换前源声明独立产生并进入内容身份，不从实际 Typed 表反补。
  - 选定 CT 程序分离完整冻结背景 `S` 与可执行图 `E`（独立 `ZILCTP2` 标记）：`CtProgram.frozen_context` 仅运输未信任绑定请求，验证必须另外接收不可变 `CoreProgram` 视图 `S` 与预期绑定。`E` 仅允许携带与 `S` 结构全等的只读副本且不得遮蔽 `S`；VM 仅以 `E` 分发表解析函数。所有不可信输入在分配、克隆、哈希与缓存前须预付完整节点、字节、深度与工作额度。

### 10.2 动态宣言与实现见证保真

- **完整类型值 `(ty, life, classes)` 与外层 alpha 双射**：`life` 为独立重建的 `StorageLifeShape`（含外层借用/域指针叶、嵌套保留域、有序名义发生与 phantom 类）；`classes` 将每个局部类唯一映射至当前 Context Fixed 域（方法实参可用 Invocation 域；根接收者、Trait 应用与持久见证不可用 Invocation 类）。比较根借用或域指针的完整外层域允许建立覆盖全部物理槽、保留路径与名义参数序号的双向 alpha 双射，但不得重命名内层 Type、内在类或合并不同内在来源。
- **Bound 深度、Supertrait 环与实现见证**：Bound depth 仅计非零量词 frame（`ForAll.lifetimes` / `Signature.bound_lifetimes > 0`），不跳过空 frame 串入外部 Invocation。`SelfType` 禁止出现在 impl 自身 Self 模式中。实现见证以 `(complete receiver type value, complete trait application)` 为键，精确代入 impl Self 与 Trait 模式并清偿全部 Trait 参数约束、impl `where`、直接 Super 义务与关联约束；拒绝声明级 Super 环（含增长环 `A<T>: A<List<T>>`）、活动投影查询环、缺失/冲突/多余不可达见证节点。
- **关联定义、显式等式与特化目标链接**：关联类型保留完整类型值；关联常量保留精确载体与原始未定型字面量文本直至代入后求值。显式关联绑定（`T: A<Item = i32>`）同时核验 Trait 义务与完整类型/常量值等式（即使方法体未提及该关联成员）。每个 impl/default 定义保存精确特化目标列表；Core 函数引用经签名表重定位，Typed 引用指向精确 `FunctionId`，禁止改标同 ABI 函数伪造链接。
- **最小 Raw/Wire 篡改核验集**：独立核验测试须固定真实头部/SSA 与原声明并逐项破坏声明见证（省略外层借用域、互换同型参数发生、篡改 phantom/retained 形状、漏/重类映射、错用根 Self 或跨模块 Trait 解析投影、以 impl 实参代 Trait 默认体、篡改未使用常量载体/位、删/重/增不可达见证节点、择一冲突菱形路径、提前合并不同 Base 应用、构造增长 Super 环或投影环、改槽 ABI 而不改原签名、改标同 ABI 函数），全部必须 `SafeReject`。

### 10.3 `Box<dyn Trait>` 与返回闭包环境的 Wire48 合同

- **`Box<dyn Trait>`（Wire48）**：
  - `Type::BoxDyn { interface }`（Type tag 40，双指针 `{payload, table}`，仿射非 `Copy`）；
  - `InstructionKind::MakeDynOwned { interface, vtable, source, route: Heap }`（Typed opcode 148，返回 `Box<dyn Trait>!DynCreateError`）；
  - `InstructionKind::BorrowDynOwned { local, mutable }`（Typed opcode 149，产出 `dyn Trait^`/`~` 并保留完整父 loan）；
  - `InstructionKind::DropDynOwned { local }`（Typed opcode 150，清存活标志 → 调表尾 `void(ptr)` 具体清理胶水 → 同 `Heap` 路由释放）；
  - `DynVtable.owned_storage`（`None=0`、`Some(Heap)=1`，附于 Wire48/fingerprint48 `cleanup` 之后）；
  - `DynInterface.owning_cleanup: Option<DynCleanupContract>` 为独立整拥有者同步清理上界（`None` 为 Unknown 拒绝），外部保留访问经 `Result.RetainedPort(i)` 映射至实际 `Self` 叶。
- **返回闭包捕获来源（Wire48）**：`CallableReturnContract.capture_sources: Option<Vec<StorageSourceBinding>>`（`None` 为 Unknown 拒绝，`Some([])` 须独立重建证明无外部借用叶）。每个 `StorageSourceBinding` 将捕获中精确 `StoragePosition` 映射至规范非空形参来源集；`ContractProjection::Capture(u32)` 仅作嵌套环境合同代入元数据，非物理地址、GEP 或权限。

### 10.4 仿射 `Mutex<T>` / `MutexGuard` 内部表示（Wire46）

- `Type::Mutex { payload }`（Type tag 38）与 `Type::MutexGuard { payload, retained_life }`（Type tag 39）；
- Typed 指令 opcode 141–145：`MutexCreate`（141）、`MutexLock`（142）、`MutexValue`（143）、`MutexUnlock`（144）、`DropMutexGuard`（145）；
- `zil-solve` 与 `zil-check` 独立重建实际输入清理、锁不变量、单次解锁义务、子借用 loan、头存留依赖、acquire/release 同步与跨线程 `Send` 资格；未知来源关系拒绝，不降级为空集。

### 10.5 模块重写后的保留 Trait 名称核验

- 模块名称重写生成真实 `$module<decimal>_` 前缀时，名义声明与约束检查（含内联约束、`where` 子句、伪造前缀与未使用定义）仅识别该真实前缀还原原始名称以执行内建保留 Trait（`Copy`、`Drop`、`Send`、`Share`、`Linear`、`StableAddr`、`SyncOnly`、`Fn*`）排他检查，绝不缩短名义等价身份、接受别名或误拒普通相近名（如 `User_Send`）。每次扫描计入当前请求预算。

### 10.6 `ZIL-0.10` 有效签名与串行域核验扩展

- **预展开 Implied Bounds（`EffectiveAdtSig` / `EffectiveFnSig`）**：公开名义类型的声明级泛型约束在构建 `EffectiveAdtSig` 时按有界无环展开并记忆化；公开函数与 `impl` 生成 `EffectiveFnSig` 时直接吸收签名中名义类型头与 Supertrait 约束并纳入导出指纹，增量编译按指纹变化精确触发上游/下游失效。
- **串行域全交权点借用核验与条件域固定**：`EffectiveFnSig` 除显式域参数在挂起/交权时的固定位图外，须携带泛型形参、闭包捕获、容器、不透明返回与 `dyn` 槽的条件域借用依赖；`zil-solve` 与 `zil-check` 在所有域交权边界 $p$（挂起、任务完成交付、取消清理、执行器退出）独立核验 $\forall b \in \mathrm{LiveLoans}(p),\ \mathrm{Dependencies}(b) \cap \mathrm{ReleasedDomains}(p) = \varnothing$。
- **不透明返回 `Close` 与 `dyn Trait@p` 合同**：不透明迭代器返回在有效签名中导出 `close: None | Sync | MaySuspend` 及对应域/借用/消费条件；`dyn Trait@p` 虚表须保留方法域权限、借用来源与挂起合同，析构表与虚表职责严格分离。

