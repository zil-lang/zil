# ZIL 规范附件权威分类索引（`spec/`）

> 规范版本：**`ZIL-0.10`**（全目录共享唯一规范版本，不设单文件子版本号） · 语言语义总权威：[`_zil_design.md`](../_zil_design.md)

本目录承载与 [`_zil_design.md`](../_zil_design.md) 配套的机器可读附件、三份专题语言规范与编译器阶段合同。所有文件按**权威层次**明确分为三类，避免语言规则与编译器内部实现合同混同。

---

## 权威层次总则

1. **语言语义权威（Language Specification，`1 主 + 3 专题`）**：[`_zil_design.md`](../_zil_design.md) 是 ZIL 语言语义、语法、类型、所有权、Trait、域模型与异步模型的唯一文字权威源；本目录第一类文件为其规范性机器可读附件，第三类三份专题文件（[`traits.md`](traits.md)、[`scope.md`](scope.md)、[`async.md`](async.md)）分别展开对应核心子系统的形式细则与判例。若专题与 `_zil_design.md` 冲突，以 `_zil_design.md` 为准并同步修订。
2. **编译器架构与阶段合同（Compiler Contracts）**：[`docs/architecture/compiler.md`](../docs/architecture/compiler.md)（`ZIL-ARCH` / `ZIL-LOWERING`）、本目录第二类文件与 [`policy/dependencies.json`](../policy/dependencies.json) 定义编译器内部数据契约、中段语义核（含 Wire/见证表示合同）、降低契约与阶段可信边界，不单独创造新的源语言特性。
3. **产品验收与符合性（Validation & Conformance）**：[`validation/product-gates.json`](../validation/product-gates.json) 与 [`conformance/`](../conformance/index.json) 管理量化验收门槛与源码符合性用例，不替代语言规范正文。
4. **说明性与指南文档（Decisions & Guides）**：[`docs/decisions/`](../docs/decisions/README.md) 与 [`docs/guide/`](../docs/guide/quickstart.md) 为非规范性说明与使用文档，不具有覆盖规范的效力。

[`authority-manifest.json`](authority-manifest.json) 是机器可读的唯一权威文件清单（区分 `language_spec`、`compiler_contracts`、`validation_contracts` 三类）；`python3 tools/update-indexes.py` 从该清单确定性生成 [`data/normative-inputs.json`](../data/normative-inputs.json)（含分类哈希与总 `normative_hash`），并强制校验其与 [`interfaces.json`](interfaces.json) 的 `normative_inputs` 及本页索引严格一致。

---

## 一、语言规范机器可读附件（Language Normative Attachments）

归属 `language_spec` 并纳入 `normative_hash`，直接定义源语言文法、属性注册表、权威清单与稳定诊断码。

| 文件 | 权威范围 |
| --- | --- |
| [`authority-manifest.json`](authority-manifest.json) | 唯一机器可读权威文件清单（语言规范 / 编译器合同 / 验证合同三类划分）与规范版本 `ZIL-0.10` 锚点 |
| [`grammar.ebnf`](grammar.ebnf) | `ZIL-0.10` 规范性源语言文法产生式与词法终结符索引 |
| [`attributes.json`](attributes.json) | 内建 `#[...]` 属性注册表、合法目标、消费阶段与重复规则 |
| [`diagnostics.json`](diagnostics.json) | 稳定诊断码注册表与阶段/规范规则 ID 映射 |

---

## 二、编译器阶段与中段架构合同（Compiler Stage Contracts）

归属 `compiler_contracts` 并全部纳入 `normative_hash`，约束编译器内部架构，不改变源语言语义。

| 文件 | 合同范围 |
| --- | --- |
| [`interfaces.json`](interfaces.json) | 编译器阶段间数据接口与可信构造边界注册表 |
| [`semantic-kernel.md`](semantic-kernel.md) | `zil-semantics` 唯一规则内核、`zil-check` 归纳证书核验与内部 Wire/见证运输合同（含 §10） |
| [`source-lowering.md`](source-lowering.md) | 源 AST 到 Body IR（`zil-typeck`）降低与候选 `SourceMap` 合同 |
| [`analysis-inventory-sharing.md`](analysis-inventory-sharing.md) | Analyze / Verify 请求内不可变快照共享与独立核验边界 |

---

## 三、专题语言规范（Topical Language Specifications）

归属 `language_spec` 并全部纳入 `normative_hash`，由 [`_zil_design.md`](../_zil_design.md) 具名引用，共享统一版本 `ZIL-0.10`：

| 文件 | 所属主规范规则 | 主题范围 |
| --- | --- | --- |
| [`traits.md`](traits.md) | `ZIL-TRAIT` / `ZIL-CAPTURE` / `ZIL-CLEANUP` | `#Trait` 匿名静态泛型与不透明返回、统一闭包协议（`Fn^`/`Fn~`/`Fn`、借用转发与 `var` 形参）、`F.Output` 投影、受限跨包 Implied Bounds、三层方法级 `dyn` 兼容、一等域动态指针 `dyn Trait@p`、借入/拥有动态派发（`dyn Trait^`/`~`、`Box<dyn Trait>`）、Trait 方法 Lending 与保留/标准协议 |
| [`scope.md`](scope.md) | `ZIL-ACCESS` / `ZIL-CLEANUP` / `ZIL-ORIGIN` | 所有权、借用、域指针（`T@p` / `struct @S` / 紧凑域 / 标量域安置）、并入块、线性类型、跨包有效签名、§11.1 别名规则与 §13 跨阶段语义组合不变量 |
| [`async.md`](async.md) | `ZIL-ASYNC` / `ZIL-CONCURRENCY` | 非染色无栈异步、挂起推导、双 ABI、稳定帧、任务域、`go`/`select`/`sync`/`with sync`、`for` 自动 `close`、标准库异步原语、运行时与裸机合同以及 §13 词法串行执行器 `serial @w {}` 与不透明返回合同 |

> **说明**：原 0.9 时期分散的 11 份零碎细则文件（`syntax.md`、`error-union-construction.md`、`affine-mutex.md`、`reserved-module-trait-names.md`、`closure-receiver-borrows.md`、`returned-capture-provenance.md`、`shared-dyn-dispatch.md`、`owned-dyn-storage.md`、`dyn-implementation-witnesses.md`、`trait-method-lending.md`、`semantic-scopes.md`）已在 `ZIL-0.10` 全部收编至 [`_zil_design.md`](../_zil_design.md)、上述三份专题规范及 [`semantic-kernel.md`](semantic-kernel.md) §10，零语义/核验不变量丢失。
