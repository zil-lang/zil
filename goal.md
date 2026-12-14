# ZIL 语言功能全景与 Alpha 路线图（Goal）

> 更新：2026-12-13 · **ZIL 2.0 重构专项已启动**（基于权威快照 `research/formal-verification@9ce91a95ee67`：`zil_scope.md v0.14` + `zil_async.md v0.10` + `v0.9/zil-check.md`）；历史 `G1`–`G10`（ZIL-LANG-1.5 Alpha）记录保留于下方供基线对照。
>
> 规范权威：[`research/formal-verification@9ce91a95ee67`](https://github.com/zil-lang/zil/tree/9ce91a95ee67b9ce1cb2d12e327da2c83a2c46c6)（只读） · [`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> 协作规则：[工作流规则](workflow.md) · [阶段 0 盘点与基线明细](records/zil2-refactor-stage0-audit.md) · [源码与恢复参考](README.md) · [分支与备份规则](AGENTS.md)

---

## ZIL 2.0 重构总看板（阶段 0–5）

状态图例：`✅ 已合入 main`｜`🔄 进行中`｜`⏳ 待开工`｜`🔴 阻断/待规范澄清`。

| 任务 | 阶段 | 功能链分支 | 核心范围与对应条款 | 当前态 | PR / SHA / 证据 |
| --- | --- | --- | --- | --- | --- |
| **Stage 0 盘点与基线** | 0 | `goal`（不改 `main`） | 第 5 节全量映射（2,239 `.zil` + 15 crate）、测试数（637 = 634 pass + 3 `3a66763` 既发回归）、云端 Rust 性能基线（`#46212093682`）、功能链拆解 | ✅ 已完成 | [stage0-audit](records/zil2-refactor-stage0-audit.md) |
| **R0 主线 CI 止血** | 0.5 | `fix/baseline-ci-llvm-api` | 修复 `main@c8e7462` 上 `3a66763` 引入的双回归：`zil-llvm-api` 参数属性（移除无效 `nocapture`）与 `calloc`/`realloc`/`free` `nobuiltin`（恢复 3 项 O2 OOM/零泄漏测试） | ✅ 已合入 `main` | [PR #194](https://github.com/zil-lang/zil/pull/194) (`fb16a7d`)，5/5 CI 全绿 |
| **R1A 具名节点与单一对照表** | 1 | `feat/named-ast-syntax-table` | `zil-syntax` 单一写法↔节点表、规范 §2.5/异步 §2 具名 AST 节点、表驱动 AST 打印器、删 `with x =`、`check-architecture.mjs` 禁止下游运算符字面量匹配、`zil fix` 解析器迁移引擎 | ✅ 已合入 `main` | [PR #195](https://github.com/zil-lang/zil/pull/195) (`58b5023`)，4/4 CI 全绿（[`#49141240701`](https://github.com/zil-lang/zil/actions/runs/49141240701)、[`#49141240702`](https://github.com/zil-lang/zil/actions/runs/49141240702)、[`#49141240734`](https://github.com/zil-lang/zil/actions/runs/49141240734)） |
| **R1B 符号终态、链式与裸指针、全仓迁移** | 1 | `feat/zil2-surface-syntax-and-chaining` | 切至 2.0 终态语法（`give` 暂留）；`T!E`（成功在前）+ `.ok`/`.err`；`!`/`?.`/`?[`/`??`/`??=` 与 `T^&`/`T~&`/`.^&`/`.~&`/`unsafe` 解引用与 FFI 全链双后端原生；保留 trait 统一为 `Send`/`Share` + 新增 `Linear`/`StableAddr`/`SyncOnly`；`#name { ... }`；`zil fix` 迁移全仓 `.zil`/测试/文档/示例；旧拼写报错提示；合入 `spec/syntax.md` | ✅ 已合入 `main` | [PR #196](https://github.com/zil-lang/zil/pull/196) (`98882ac`)，5/5 CI 全绿（Linux [`#49151737007`](https://github.com/zil-lang/zil/actions/runs/49151737007)、Windows [`#49151737021`](https://github.com/zil-lang/zil/actions/runs/49151737021)、Win Bringup [`#49151737020`](https://github.com/zil-lang/zil/actions/runs/49151737020)、Docs [`#49151736990`](https://github.com/zil-lang/zil/actions/runs/49151736990)）；迁移前后 `modules`/`generic-option-result`/`json-processor`（17,430 行）LLVM IR 逐位一致；全仓 2,231 `.zil` 零旧语法残留；1,800+ `.zil` 往返解析一致 |
| **R2A 安全律、路径与字段摘要** | 2 | `feat/scope-safety-law-and-summaries` | `zil-check.md` B1–B2：CFG/存活区间、规范路径、安全律、不相交证明（`a != b`/`i != j`/字段）、包内 SCC 字段摘要、`with @p`/`with self` 合同、`StableAddr` 兄弟借用、`swap`/`replace`/`take` | ✅ 已合入 `main` | [PR #197](https://github.com/zil-lang/zil/pull/197) (`b83f839`)，5/5 CI 全绿（Linux [`#49156710910`](https://github.com/zil-lang/zil/actions/runs/49156710910)、Windows [`#49156710903`](https://github.com/zil-lang/zil/actions/runs/49156710903)、Win Bringup [`#49156710888`](https://github.com/zil-lang/zil/actions/runs/49156710888)、Docs [`#49156710876`](https://github.com/zil-lang/zil/actions/runs/49156710876)）；新增 9 项双后端原生/解释器/负例 + 4 项伪造 IR/证书拒绝测试 |
| **R2B 域身份、安置、紧凑域与 Pool** | 2 | `feat/scope-identity-placement-compact` | `zil_scope §3, §5, §6.2, §7, §8.1, §8.3`：流敏感域身份 $\rho$、`x@p`/`try_place`、`struct @S`、紧凑域 `: u32/: u16`、`<@s>`、§6.2 省略 `@`、分段 bump/帧内槽/紧凑偏移双后端代码生成、`Pool<T>`/`Key<@p>` | ✅ 已合入 `main` | [PR #198](https://github.com/zil-lang/zil/pull/198) (`6a428be`)，5/5 CI 全绿（Linux LLVM-API [`#49170559666`](https://github.com/zil-lang/zil/actions/runs/49170559666)、Linux Clang [`#49170559725`](https://github.com/zil-lang/zil/actions/runs/49170559725)、Win Bringup [`#49170559754`](https://github.com/zil-lang/zil/actions/runs/49170559754)、Docs [`#49170559726`](https://github.com/zil-lang/zil/actions/runs/49170559726)）；新增 8 项双后端原生正例 + 10 项安全负例 + 2 项伪造 IR/证书拒绝测试 |
| **R2C 并入块、线性类型与跨线程** | 2 | `feat/scope-merge-linear-threads` | `zil-check.md` B3.1–B3.3（`§5.1, §8.2, §9`）：`@g { ... }` 暂存/交出/撤销/嵌套与紧凑域、`Linear`/`?Linear`/`abandon`/`for` `close`、`Cell<T>`、跨线程 `Send`/`Share` 与 `impl !Send`/`impl !Share` | ✅ 已合入 `main` | [PR #199](https://github.com/zil-lang/zil/pull/199) (`66984fc`)，5/5 CI 全绿（Linux LLVM-API [`#49179230603`](https://github.com/zil-lang/zil/actions/runs/49179230603)、Linux Clang [`#49179230831`](https://github.com/zil-lang/zil/actions/runs/49179230831)、Win Bringup [`#49179230664`](https://github.com/zil-lang/zil/actions/runs/49179230664)、Docs [`#49179230610`](https://github.com/zil-lang/zil/actions/runs/49179230610)）；新增 7 项双后端原生正例 + 13 项安全负例 + 3 项伪造 IR 拒绝测试 |
| **R2D 跨包有效签名、TBAA/noalias 与全量判例** | 2 | `feat/scope-cross-pkg-tbaa-conformance` | `zil-check.md` B3.4（`§7.3, §11.1, §12`）：跨包有效签名与兼容、`_` 可见性分区、`Drop` `with @p^` 全清理、§11.1 结构路径 TBAA 与保守 `noalias`（含 v0.14 两项待复核项结论）、移植 §12 与 formal v0.9 判例、合入 `spec/scope.md` 与 `docs/guide/scope-ownership-guide.md` | ✅ 已合入 `main` | [PR #200](https://github.com/zil-lang/zil/pull/200) (`e9131d9`)，5/5 CI 全绿（Linux LLVM-API [`#49185049855`](https://github.com/zil-lang/zil/actions/runs/49185049855)、Win Bringup [`#49185049889`](https://github.com/zil-lang/zil/actions/runs/49185049889)、Research LLVM [`#49185049836`](https://github.com/zil-lang/zil/actions/runs/49185049836)、Docs [`#49185050001`](https://github.com/zil-lang/zil/actions/runs/49185050001)）；新增 11 项跨包/有效签名/TBAA/判例测试 + 2 项伪造 IR 拒绝测试 + 1 项 `noalias+!tbaa` preflight 回归测试 |
| **R2E 超大单文件机械拆分与 Research LLVM 路径缩窄** | 2.5 | `refactor/split-large-compiler-files` | 纯机械按职责拆分 `infer.rs`、`items.rs`、`body_emit.rs`、`build.rs` 为子模块目录（单文件目标 ≤2,611 行，零语义变更）；缩窄 `.github/workflows/research-llvm.yml` `pull_request.paths`（`crates/zil-backend-llvm/**` 保留于 `push: main` 与每日 `schedule`） | ✅ 已合入 `main` | [PR #201](https://github.com/zil-lang/zil/pull/201) (`add70db`)，5/5 CI 全绿（Linux LLVM-API [`#49187293123`](https://github.com/zil-lang/zil/actions/runs/49187293123)、Win Bringup [`#49187293125`](https://github.com/zil-lang/zil/actions/runs/49187293125)、Research LLVM [`#49187293115`](https://github.com/zil-lang/zil/actions/runs/49187293115)、Docs [`#49187293249`](https://github.com/zil-lang/zil/actions/runs/49187293249)） |
| **R3A-1a 标准库纯数据结构迁移** | 3 | `feat/stdlib-data-structures-zil2` | `lib/std/` 纯数据结构模块（`collections`/`string`/`utf8`/`iter`/`graph`/`*map`/`*set`/`store`/`text_edit`/`ui_*` 等）及对应测试迁移（与 `Vec<T>` 拥有值能力对齐） | ⏳ 待开工 | — |
| **R3A-1b 标准库系统 I/O 与 Windows 模块迁移** | 3 | `feat/stdlib-sys-io-windows-zil2` | `lib/std/` `io`/`buffered_io`/`fs`/`net`/`env`/`path`/`time` 与 `lib/std/windows/*` 及对应测试迁移 | ⏳ 待开工 | — |
| **R3A-2 日常应用、示例与测试迁移** | 3 | `feat/apps-and-examples-zil2` | 8 类日常应用（可分两组并行）、示例与测试迁移至新所有权/域模型 | ⏳ 待开工 | — |
| **R3B 旧概念退出与复用逻辑改名接入** | 3 | `refactor/retire-legacy-ownership` | 改名接入可复用分析逻辑；删除第 5 节旧机制（除异步）及 `give`/`Give`；重写 `_zil_design.md` §1.2；附零引用脚本证明；验证相对 Rust 基线性能不退化 | ⏳ 待开工 | — |
| **R4A-1 无栈异步：挂起推导、有效签名、双 ABI 与稳定帧** | 4 | `feat/async-abi-and-frames` | `zil_async v0.10`：SCC 可能挂起推导、有效签名扩展、直接 ABI / 可恢复无栈 ABI 与稳定帧代码生成 | 🔄 进行中 | — |
| **R4A-2 无栈异步：`go`/`select`/`sync`/`SyncOnly`、固定与取消静止** | 4 | `feat/async-structured-concurrency` | `go`/`go@s`/`select`/`sync`/`with sync`、`SyncOnly`、自动固定、任务域退出等待、取消传播与静止核验 | ⏳ 待开工 | — |
| **R4A-3 无栈异步：`for` 自动 `close`、标准库异步原语、删除旧异步与 `spec/async.md`** | 4 | `feat/async-stdlib-retire-legacy` | `for` 自动 `close`、标准库异步原语、删除 `task_poll`/`task_yield`/`Registration`/Fiber/ucontext/`ThreadScope`、合入 `spec/async.md` | ⏳ 待开工 | — |
| **R4B 容量、预留、裸机与零堆** | 4 | `feat/async-capacity-baremetal` | `zil_async §4.5–§4.6, §10.3–§10.4`：`task.try_reserve`/`start`、有界任务组容量归还、裸机/零堆/容量耗尽核验与 RAM 报告，零宿主路径成本（§10.2） | ⏳ 待开工 | — |
| **R5 产品门与 `0.1.0` / `ZIL-LANG-0.1` 统一发版** | 5 | `release/zil-lang-0.1.0` | Rust 对照基准、8 类日常应用 Linux & Windows 双后端、`validation/product-gates.json` 全过；一次性将 Workspace/发行版本切换为 **`0.1.0`**（预发布 `v0.1.0-alpha.1`），`RULE_VERSION`/`_zil_design.md`/`spec/`/`docs/` 与 `.wire` 夹具统一切换为 **`ZIL-LANG-0.1`**（原 `v1.0.0-alpha.2`/`ZIL-LANG-1.5` 注明为旧原型阶段归档版本；作废原 `2.0-alpha`/`ZIL-LANG-2.0` 计划） | ⏳ 待开工 | — |

**双泳道并行排期与防冲突约束**：
- **Wave 1**：泳道 A 串行完成 `R2D`（✅）→ `R2E`（🔄，不与任何编译器 PR 并行）；泳道 B 启动 `R3A-1a`（仅改 `lib/std/` 纯数据结构模块及对应测试，不改编译器 crate）。
- **Wave 2**（`R2E` 合入后）：泳道 A 启动 `R4A-1`（优先合入共享 IR 变更）；泳道 B 并行推进 `R3A-1b` 与 `R3A-2`。
- **Wave 3**：泳道 A 推进 `R4A-2`；泳道 B 在 `R3A` 全部合入后推进 `R3B`（只删旧所有权/资源/存储，不碰旧异步）。
- **Wave 4**：泳道 A 推进 `R4A-3` → `R4B`；泳道 B 并行准备 `R5` 基准、文档与 `0.1.0`/`ZIL-LANG-0.1` 切换清单，最后单写合入 `R5`。
- **单写约束**：`zil-ir`、`wire.rs`、`SEMANTIC_CACHE_ABI_VERSION` 与根 `Cargo.toml` 同一时刻仅由单泳道修改并优先合入；R2D–R4B 期间暂不改动当前版本号与 `.wire` 夹具。

**共存期限登记**：Stage 2（域模型核心）与 Stage 3（旧概念退出）之间的短暂共存期限仅限于 `R2A`–`R3B` 窗口，必须在 `R3B` 合入 `main` 时完全清零（零兼容层残留）。

**v0.14 待复核项核对记录（已全部完成并落地测试）**：
1. **泛型下的链式展平 vs §5.1 出口类别判定**（已于 R1B & R2D 验证）：`infer_optional_chain` 仅展平静态可见的 `Option`/`ErrorUnion` 层，绝不剥离泛型类型参数 `TyData::Param`（`generic_optional_chaining_preserves_opaque_type_param_layers_dual_native` 实测 `Wrapper<T>? -> T?` 实例化 `T = i32?` 时保持 `i32??` 不展平），参数多态性与 §5.1 失败出口判定严格健全。
2. **裸指针 `T~&` 自 `T~` 自动转换后与 §11.1 `noalias` 相容性**（已于 R2D 落地保守规则与 IR/O2 双后端验证）：`eligible_noalias_params` 仅对自由纯函数上的非切片 `T~` 参数发射 LLVM `noalias`，凡涉及 `self~` 方法（字段摘要可能并存同结构体兄弟借用）、`Cell`/`Atomic`/`Mutex` 等内部可变类型，或函数签名/局部/体中出现任何 `RawPtr`/`ScopePtr`/`AddrOf`/`PtrCast`/外部或间接调用者一律不发射 `noalias`（且 `RawPtr` 解引用一律省略 `!tbaa`）。

---

## 0. 历史执行摘要与已完成合入总表（ZIL-LANG-1.5 Alpha 基线）

- **最新统一双平台 Pre-release（Linux x86_64 & Windows x64 同提交签发）**：[**`v1.0.0-alpha.2`**](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)（严格绑定同一提交 `main@4b1bbf8` / `4b1bbf892f1f35824d2bea60343e6803ecb959d6`，树哈希 `c0ed0789def464dafcb64f7c8d5e77fa49383191`，`--prerelease --latest=false`，共 10 份无冲突平台后缀资产）：
  - **同提交 Linux 12+8 全门冻结验收**（[`alpha-acceptance.yml` #45795233795](https://github.com/zil-lang/zil/actions/runs/45795233795)，6m18s 全绿）：Native API State/Store `16/128/56` ✅、Fixed Projects `21/21`（`152/152 required` / `196 historical`，`44 archival`）✅、Roam `42/42` ✅、Roam `24/24` ✅、**Everyday Apps `8/8`（16 项双后端测试）** ✅、**Basic-Language Capabilities `12/12`（双后端测试）** ✅。
  - **同提交 Linux 打包 + 空环境独立验证 + 门禁发布**（[`alpha-release.yml` #45796281055](https://github.com/zil-lang/zil/actions/runs/45796281055)，打包 3m04s + 空环境验证 39s + 发布 15s 全绿）：上传 `zil-v1.0.0-alpha.2-linux-x86_64.tar.gz`（`27,823,871` 字节，`sha256: 2f1ed601...`）及 `*-linux-x86_64.{txt,json}` 共 4 份资产；无源码/无 Rust `ubuntu-24.04` 空环境独立验证通过 ✅。
  - **同提交 Windows x64 12+8 验收 + 打包 + 空环境独立验证 + 门禁发布**（[`windows-alpha-release.yml` #45796281265](https://github.com/zil-lang/zil/actions/runs/45796281265)，验收打包 7m45s + 空环境验证 16s + 发布 18s 全绿）：在真机 `windows-latest` 上通过 **12/12 基础能力 + 8/8 日常应用（16/16 双后端测试，含 4 个核心日常应用 Win32 `HeapAlloc` 抽样分配失败注入清理）**，上传 `zil-v1.0.0-alpha.2-windows-x86_64.zip`（`29,128,332` 字节，`sha256: 995de2b5...`）及 `*-windows-x86_64.{txt,json}`、`windows-*-receipt.json` 共 6 份资产；无源码/无 Rust/无 `ZIL_LLVM_LIB_DIR` 干净 Windows 环境独立验证通过 ✅（明确声明无需 Rust/Cargo，最终原生 PE 链接需系统 C 链接器 `clang.exe` + Windows SDK/MSVC UCRT 导入库）。
  - **历史首个 Linux Pre-release**：[`v1.0.0-alpha.1`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.1)（保留于 `main@719ea01` 不可变，未混挂不同提交资产）。
- **当前主线 HEAD**：`main@db7d5a2`。继 `ZIL-LANG-1.5` 四层文档体系终态重构（D1–D4，PR #186–#189）闭环后，**`G10.5` 编译与运行性能专项（P1–P11，PR #175–#185、#190–#193）已全部合入主线并经云端 4-vCPU 实测归档正式闭环**：
  - **P8 导出签名依赖图与跨编辑模块级增量 `typeck` + 证书重映射复用**（[PR #190](https://github.com/zil-lang/zil/pull/190) `3889272`）：新增与字节偏移无关的模块导出签名指纹 `export_sig_fp`、全局 trait/impl/extern 一致性指纹 `global_coherence_fp` 与传递导入接口指纹 `dep_iface_fp`；事务性 `FnRemapper` 将未变模块的 Body IR、`FunctionSourceMap` 及候选 `FunctionCertificate` 直接重映射到当前 `Module`（免疫增删函数导致的 `FnId`/`TyTable` 偏移），配合 `zil_solve::solve_module_with_prebuilt_and_cache` 与 SHA-256 校验的 `ZBAS` 磁盘增量基线，让一次性 CLI（`--semantic-cache`）与常驻会话（`--resident`）共同跳过未变模块的 `infer_fn`/`Mono::lower_fn`/`drop_elab`/`solve_function`，同时始终强制新鲜 `verify_ct_original_definitions` + `check_fidelity` + `check_module`（`verification_runs == 1`），篡改 `.zsem`/`.zbase` 时全范围清除并回退源码重建。
  - **P9 直接 Body-IR CGU 缓存键、延迟脏单元发射与线程复用 `WorkerSession`**（[PR #191](https://github.com/zil-lang/zil/pull/191) `9fb7deb`）：引入 `PreparedBodyUnits` 与规范结构化 Body-IR 切片指纹（`body_unit_hash.rs`，`OBJECT_CACHE_CODEGEN_ABI = 2`，`zil-obj-cache-v5-body`），在发射任何 LLVM IR 前即并行探测对象缓存——命中 CGU 零 IR 发射、零模型解析、零 LLVM 调用；仅脏 CGU 延迟发射 IR 并通过线程独占 `zil_llvm_api::WorkerSession`（复用 `LLVMTargetMachine`/`TargetData`/`PassBuilderOptions`，每 CGU 保持独立 `LLVMContext`/`LLVMModule` 隔离与确定性释放）编译；同步将 `native/builder.rs` 切换为 `HashMap` + 索引式基本块表并消除冗余 `LLVMPositionBuilderAtEnd` FFI 调用。
  - **P10 真实四层工程依赖图基准（Experiment G）与架构文档同步**（[PR #192](https://github.com/zil-lang/zil/pull/192) `9cc66cc`）：在 `tools/bench_scale_and_disk.py` 新增语义等价的 4 层工程 DAG（`Core → Domain → Services → Features → Main`），接入 `perf-scale-benchmark.yml` 并同步 `docs/architecture/compiler.md` 与 `data/normative-inputs.json`。
  - **P11 增量健全性收尾、$O(V+E)$ Tarjan 依赖图、超大规模限额与严格基准闭环**（[PR #193](https://github.com/zil-lang/zil/pull/193) `db7d5a2`）：
    - **编译正确性与线性扩展（P11.5 + P11.3）**：`module_export_signature_fp` 纳入全部 `const`（含私有 `const`，防公共数组长度/常量表达式漏失效）；新增模块内函数/私有辅助函数到导出函数与 trait/impl 方法的传递 `task_yield`/`suspend` 可达性固定点（无 suspend 模块走 $O(1)$ 快路径，私有 helper 新增 `task_yield()` 精准触发上游 `defer` 拒绝）；`compute_module_dep_records` 由每模块 BFS $O(V(V+E))$ 升级为栈安全迭代 Tarjan 强连通分量缩点 DAG 记忆化（$O(V+E)$）；`zil-driver` 全路径对齐 `options.limits.max_functions` 与 `options.limits.max_analysis_steps`（解除 5,000 模块下旧 4,096/1M 硬编码瓶颈）；升级 `SEMANTIC_CACHE_ABI_VERSION = 3` 并补齐 5 项单元/端到端回归测试与 `docs/architecture/compiler.md` / `data/normative-inputs.json`。
    - **基准方法修正与全维度扩展（P11.1–P11.4、P11.6）**：修复 Experiment G 全部 4 项审计缺陷（全模式同盐、7/7 场景精确 64-bit stdout 校验和 + 零缓存新鲜构建比对、全项目跨层 `dom+svc+feat` 真实 10% 批量编辑、4 模式统一回基线、诚实 `--resident` `startup+cold` + `/proc/<pid>/status` `VmHWM` 峰值 RSS + 独立 `oc_res` 磁盘统计 + 二进制体积）；新增 **Experiment H**（LLM 1%/10%/30%/50% 跨层聚簇/分散编辑 + 100 轮连续编辑稳定性）、**Experiment I**（200 层深链、200 模块/2,979 边高密度图、5,000 模块 ~10,000 函数超大规模 DAG）、**Experiment J**（泛型+Trait+闭包+拥有 `ByteBuffer`/`Store`+枚举+`const`+`defer` 复杂混合语义 + O2/O0 运行时与体积抽查）与 **Experiment K**（真实 4-Crate Cargo Workspace `cargo check`/`cargo build` vs `zil check`/`zil build`）。
  - **P11 终态云端 4-vCPU 实测归档**（[`#46212093682`](https://github.com/zil-lang/zil/actions/runs/46212093682)，Artifact `15290109210`，7m01s 全绿，`samples=3` 中位数，对比 `rustc 1.100.0`，全部 `verification_runs == 1` 与精确 64-bit stdout 一致）：
    - **Experiment G（500 模块 4 层 DAG，修正后 7/7 64-bit 一致 `1352920`）**：
      - O0：冷编 `77.1 / 78.8 / 74.4ms`（`res startup+cold=78.3ms`）vs `rustc 182.0ms`（**2.3–2.4× 更快**）；温编 `32.7 / 22.0 / 12.2ms` vs `100.5ms`（**3.1–8.2×**）；单改 `36.8–55.6ms` vs `106.0–131.6ms`（**2.1–3.6×**）；跨层真 10%（50 模块）`74.3 / 56.5ms` vs `130.3ms`（**1.75–2.31×**）；峰值内存 **`66.6` (`sem`) / `78.0` (`res`) vs `220.4 MiB`（−65%〜−70%）**；体积 `165 KB` vs `4.78 MB`（**29× 更小**）；磁盘 `3.68 MiB` (`sem`) / `0.64 MiB` (`res_obj`) vs `6.16 MiB`。
      - O2：冷编 `155.5 / 158.9 / 152.7ms`（`res startup+cold=156.7ms`）vs `rustc 562.2ms`（**3.5–3.7×**）；温编 `34.0 / 21.4 / 12.9ms` vs `105.0ms`（**3.1–8.1×**）；单改 `51.9–76.4ms` vs `449.5–507.1ms`（**6.5–9.8×**）；跨层真 10%（50 模块）`148.6 / 130.0ms` vs `494.6ms`（**3.3–3.8×**）；峰值内存 **`72.4` (`sem`) / `82.8` (`res`) vs `231.9 MiB`（−64%〜−69%）**；体积 `124 KB` vs `4.79 MB`（**38.6× 更小**）。
    - **Experiment H（500 模块 LLM 跨层多点编辑 + 100 轮连续编辑，O0）**：1%/10%/30%/50%（5/50/150/250 模块）聚簇与分散全胜 `rustc`（`sem 56.2–80.3ms` / `res 42.5–68.2ms` vs `rustc 115.3–148.8ms`，**1.82×–2.76× 更快**）；100 轮连续跨层编辑零漂移（r1 `59.6ms` → r50 `61.5ms` → r100 `62.6ms`，中位 `60.9ms` / p95 `63.2ms`，终态磁盘 `12.6 MiB`，终态增量与零缓存校验和 `11785558` 完全一致）。
    - **Experiment I（超大规模与极限拓扑，O0）**：200 层深链冷编 `35.8ms` vs `87.3ms`（`0.41×`）、叶私/公改 `27.9–28.5ms` vs `66.8–69.7ms`（`0.41×`）；200 模块 2,979 边高密度图冷编 `96.7ms` vs `214.4ms`（`0.45×`）、hub 私改 `60.6ms` vs `102.3ms`（`0.59×`）；**5,000 模块（~10,000 函数）超大规模 DAG** 冷编 **`744.9ms` (`sem`) / `727.1ms` (`res`) vs `rustc 1,563.5ms`（2.10–2.15×）**、温编 `197.0 / 156.7ms` vs `732.3ms`（**3.7–4.7×**）、单改 `381 / 332ms` vs `807ms`（**2.1–2.4×**）、1% 跨层 50 模块 `507.3ms` vs `1,017.7ms`（**2.0×**）、峰值内存 `378.1 MiB` (`sem`) vs `397.6 MiB` (`rustc`)、磁盘 `26.8 MiB` vs `64.8 MiB`（**−59%**）。
    - **Experiment J（80 模块复杂混合语义，O0 & O2）**：O2 冷编 `261.4 / 253.4ms` vs `491.0ms`（`0.52×–0.53×`）、叶/Trait/10% 改 `73.3–129.3ms` vs `334.5–341.8ms`（**2.6–4.6×**）、内存 `80.6 MiB` vs `246.1 MiB`（**−67%**）、体积 `130 KB` vs `4.62 MB`（**35.4× 更小**）；如实记录短生命周期 200 万次 `ByteBuffer`/`Store` 堆分配微基准 O2 运行时 `72.2ms` vs `30.9ms`（`0.428×`，Rust 借 LLVM 堆转栈消除未逃逸 `Vec`，后续可为 `bytes_new`/`store_new` 补充 `allockind`/`allocsize` 属性；主产品门 O2 计算基准仍保持 `geo = 1.109`）。
    - **Experiment K（真实 4-Crate Cargo Workspace 400 模块，O0 & O2）**：`cargo check` vs `zil check`（O2）冷编 `166.4ms` vs `28.8 / 24.2ms`（**5.8–6.9×**）、编辑 `57.6–94.1ms` vs `25.2–27.0 / 13.3–15.3ms`（**2.3–7.1×**）、温编无改动 `cargo 14.3ms`（纯 mtime 跳过）vs `zil_sem 17.3ms`（含新鲜 `zil-check`）vs **`zil_res 8.4ms`（`0.59×`，带完整安全核验仍快于 Cargo mtime 跳过）**；`cargo build` vs `zil build`（O2）冷编 `365.5ms` vs `131.3 / 125.9ms`（**2.8–2.9×**）、编辑 `182.7–268.5ms` vs `57.3–68.0 / 44.8–53.3ms`（**3.2–6.0×**），磁盘 `1.99 MiB` vs `1.83 MiB`。
- **`ZIL-LANG-1.5` 四层文档体系终态重构（D1 → D4，PR #186–#189，已闭环）**：
  - **D1 规范升级至 `ZIL-LANG-1.5`、文法修正、权威索引与规范术语**（[PR #186](https://github.com/zil-lang/zil/pull/186) `9923bdd`）：将规范版本一致升级为 `ZIL-LANG-1.5`（含 `crates/zil-base` `RULE_VERSION`、锁文件与历史 v31 指纹锚点）、修正 `spec/grammar.ebnf` 孤立 `ScopedThreadExpr` 并补齐词法终结符表、新增 `spec/README.md` 对 49 份附件做四级权威分类，并在 `_zil_design.md` 补齐 RFC 2119 规范术语与 5 类诊断结果定义。
  - **D2 四层解耦、附录 A 形式语义、编译器架构合同与 `ZIL-*` 锚点迁移**（[PR #187](https://github.com/zil-lang/zil/pull/187) `d60c41d`）：将 `_zil_design.md` 重排为 Go/Zig 风格的 `ZIL-LANG-1.5` 语言规范与参考（含附录 A 形式语义模型 `ZIL-ORIGIN`、24 条语言 `ZIL-*` 规则锚点）；新建 `docs/architecture/compiler.md` 承载 `ZIL-ARCH` / `ZIL-LOWERING` 与可替换编译/缓存/LLVM 实现合同；新建 `docs/decisions/design-goals.md` 承接设计目标与公平对比基线；将性能计量与证据等级整合入 `validation/README.md`；更新 `update-indexes.py` / `check-conformance.py` / `check-plan.py` 跨双文件扫描全部 26 条 `ZIL-*` 锚点，并将 `spec/` 与 `docs/` 中旧 `_zil_design.md §x.x` 引用全部迁移至稳定 `ZIL-*` 锚点。
  - **D3 程序员向语言导览、自动抽取标准库参考与零漂移 CI 门**（[PR #188](https://github.com/zil-lang/zil/pull/188) `1dfcc2e`）：新增 `docs/guide/language-tour.md` 与 `tools/check_doc_examples.py`（11/11 个完整可运行 ZIL 示例在 O0 与 O2 下经真实 `zil` + 独立 `zil-check` + LLVM 23 编译执行全通）；新增 `tools/gen_stdlib_reference.py`（`--check` 已接入 `.github/workflows/repository-docs.yml`），从 `lib/std/`（28 核心模块 + 7 Windows 模块）确定性抽取全部 72 个公开类型、6 个公开 Trait、337 个公开函数/方法生成 `docs/guide/stdlib-reference.md`，并更新 `README.md` 与 `docs/README.md` 导航。
  - **D4 验收收尾闭环**（[PR #189](https://github.com/zil-lang/zil/pull/189) `1f42e7d`）：精准补回 1.4 → 1.5 迁移中的 6 条规范语义（`main` 错误退出码 `1`、`Fn→FnMut→FnOnce` 无回退静态确定、`Drop` 允许合同效应、`defer` 无 `defer move`/隐藏分配/暂不嵌套、CT 浮点 `u32`/`u64` 原始位/quiet NaN/负零/防 poison 转换、裸 `Ref` 不承诺持久化管理路线）；新建唯一机器可读权威清单 `spec/authority-manifest.json`（覆盖全部 30 份权威文件并强校验与 `spec/interfaces.json`、`spec/README.md` 及 `check-plan.py --print-hashes` 字节级一致）；将 `tools/check_doc_examples.py`（O0/O2）接入现有 `verify-main.yml` `workspace` 作业并放行 `!docs/guide/language-tour.md`。
- **`G10.5` 一代编译与运行性能突破专项（P1–P7.1，PR #175–#185，已合入）**：`G10.4` 已于 `main@14c7bee` 正式关闭转入日常维护；在重构后的最新主线上完整推进 `G10.5` P1–P7.1，零削弱 `zil-check` / 溢出与越界检查，同语义全面达到并超越 `validation/product-gates.json` 全部运行时、编译、大项目并发编辑、对象缓存并发/完整性、泛型单态化、可信本地前端语义/常驻缓存与磁盘占用指标：
  - **P1 后端代码生成与运行时优化**（[PR #175](https://github.com/zil-lang/zil/pull/175) `19e07ee`）：单单元可执行可达性 DCE + `define internal` 释放单点闭包内联与 SROA、非 `Task` 程序消除 `Terminator::Return` 死 TLS `@__zil_task_cancel_trap` 写回、`ByteBufferPush` 慢路径外提 `noinline` `@__zil_bytes_grow`；O2 运行时效率（`T_Rust / T_ZIL`，vs `rustc 1.100.0`）从基线 `min 0.804 / geo 0.942`（未达标）跃升至 **`min 0.927 / geo 1.109`**（达成并超过 `min >= 0.90`、`geo >= 0.95` 门）。
  - **P2 前端语义/求解/验证加速**（[PR #176](https://github.com/zil-lang/zil/pull/176) `f55c7ae`）：`BitSet` 128-bit 内联零分配 + `trailing_zeros()` 迭代、`Carries` `non_empty` 位图 + 稀疏 `fields`、`Liveness` 预计算 Gen/Kill 位向量、`prune`/冲突检查 O(1) 快速路径、`MovePaths` O(1) 根表缓存、`compute_return_summaries` 反向依赖脏集、`zil-solve` RPO 工作表 + 原地 `join_with_changed`、`zil-check` `verify_fn_provenance` 精确前扫早退；`json-processor` `zil-solve` 从 `256.0ms -> 20.4ms`（**12.55×**）、`zil-check` 从 `76.2ms -> 24.0ms`（**3.18×**，前端占比 `23.1% <= 25%` 门）、8 个日常应用 `check` 整体提速 **2.18×–4.08×**。
  - **P3 多单元 DCE 与 SHA-256 原子对象缓存**（[PR #177](https://github.com/zil-lang/zil/pull/177) `0ecb4e6`）：多单元可执行可达性 DCE 与均衡划分、消除 `LlvmApi` 多单元重复 IR 发射、落地按单元内容寻址的原子 `--object-cache DIR`（始终在新鲜 `zil-check` 之后复用，`verification_runs == 1`）；8 个日常应用 `O2 (4cu)` 冷编降至 `389–607ms`（**2.3×–4.25×**），叠加 `--object-cache` 温编降至 **`136–180ms`（6.7×–12.5×）**。
  - **P4 / P4.1 / P4.2 / P4.3 对象缓存全闭环、稳定 CGU 分桶、精确淘汰遥测与云端可复现基准**（[PR #178](https://github.com/zil-lang/zil/pull/178)–[PR #181](https://github.com/zil-lang/zil/pull/181) `4857f27`）：按名稳定函数符号 + 完整 256-bit SHA-256 字符串静态符号；固定 CGU 桶空间 `requested_units.max(1)`（彻底脱离 `fn_count`、`mod_count` 与不可达死函数，跨 `fn_count=requested_units` 阈值稳定）；私有 RAII `.stage-<pid>-<seq>` 硬链接快照 + 先 `.meta` 后 `.o` 原子发布；`zil-obj-cache-v4` 键绑定显式 `OBJECT_CACHE_CODEGEN_ABI = 1` + `LLVM_VERSION` + `pipeline_identity` + SHA-256/魔数自愈；`CodegenSummary` 透传精确 `cache_evicted_entries/bytes/ns` + 单趟扫描与 `.budget` 标记（常规温编 0ms 扫描）；默认软预算调优为 `32 MiB`（`--object-cache-max-mb N`）；仓内 [`tools/bench_scale_and_disk.py`](https://github.com/zil-lang/zil/blob/main/tools/bench_scale_and_disk.py) 与手动工作流 [`.github/workflows/perf-scale-benchmark.yml`](https://github.com/zil-lang/zil/blob/main/.github/workflows/perf-scale-benchmark.yml)（云端归档运行 [`#45940154725`](https://github.com/zil-lang/zil/actions/runs/45940154725)）。
  - **P5 并行前端/求解/校验/IR 生成与自动启用 LLVM 23 `ld.lld` 与泛型单态化基准**（[PR #182](https://github.com/zil-lang/zil/pull/182) `469263c`）：修复 `ZIL_CLANG` 环境变量透传并自动检测同级 `ld.lld`（`--ld-path=.../ld.lld`，保多调用 `argv[0]`，无则回退系统链接器）；并行 BFS 模块读取/解析、并行 `zil_solve::solve_module` / `zil_check::check_module` / `check_contracts` / `check_fidelity`（确定性顺序与预算回放，`verification_runs == 1`）、并行 CGU IR 生成（位级一致缓存键）；`CodegenSummary` 透传 `emit_ns`/`link_ns`；新增 Experiment E 泛型+ADT+Trait 单态化 ZIL vs Rust 基准（云端归档运行 [`#45945729646`](https://github.com/zil-lang/zil/actions/runs/45945729646)）。
  - **P6 规范泛型单态化符号、Trait Impl/泛型 CGU 分片与 SHA-256 链接指纹跳过**（[PR #183](https://github.com/zil-lang/zil/pull/183) `a2b42c3`）：以目标类型限定 `impl Trait for Concrete` 方法名、以规范类型参数+64-bit SHA-256 替换易碎序号单态化命名、将单态化函数按完整符号稳定哈希分片至多 CGU（彻底消除 P5 80 模块泛型 O2 单点私改 `1.12×` 热点，压至 **`0.52×`**），并新增 SHA-256 校验的链接输入指纹跳过快路径（`.link.<out_hash>.meta` 单文件滚动，产出被删/篡改自动重链，`link_skipped`）。
  - **P7 & P7.1 可信本地前端语义缓存、逐函数 Certificate 缓存、常驻编译会话与缓存身份硬化**（[PR #184](https://github.com/zil-lang/zil/pull/184) `8eda7de` + [PR #185](https://github.com/zil-lang/zil/pull/185) `673ae63`）：`ZSEM`/SHA-256 语义候选（`blob_slice` 零拷贝，支持 32 MiB）+ 零新 crate 依赖 `CertificateCache`/`solve_module_with_cache` + 两级可信本地候选缓存（始终新鲜执行 `verify_ct_original_definitions` + `check_fidelity` + `check_module`，`verification_runs == 1`，篡改/无效证书自愈；明确界定为同 `--object-cache`/`rustc -C incremental` 相同的可信本地缓存）+ `CompilationSession::ephemeral()` + `--resident-capacity 16384`；P7.1 补齐 `ParseCacheKey`、`SEMANTIC_CACHE_ABI_VERSION`（`zil-sem-cache-v2`）、`compute_link_key` 工具链二进制元数据指纹（`zil-link-v2`）、不截断完整类型结构单态化哈希与非 ADT Trait Impl 规范命名（云端归档运行 [`#45952241523`](https://github.com/zil-lang/zil/actions/runs/45952241523)，Artifact `15177183886`）。
  - **前期 `G10.4` Windows x64 底座与二审闭环**（[PR #163](https://github.com/zil-lang/zil/pull/163)–[PR #174](https://github.com/zil-lang/zil/pull/174) `14c7bee`）：W1–W5 + Unicode `*W`/`GetCommandLineW()` + Winsock 1:1 生命周期 + 4 核心应用 Win32 `HeapAlloc` 抽样 OOM 注入 + 同提交双平台 `v1.0.0-alpha.2` 发布 + 公开 `SHA256SUMS-<platform>.txt` 下载校验门 + MSVC CRT `wmain` 差分测试。
- **下一阶段主线重点**：**`G10.5`（P1–P11）正式关闭并转入日常维护**；后续聚焦 **`G9.4–G9.6` ZUI**、**Post-Alpha 语言特性（`G1.4`/`G2.3`/`G4.5` 等）**、**生态/包与 IDE 工具链（LSP/格式化/构建）** 及 `G10.6` 终态产品门与 `v1.0.0-alpha.3` 双平台发版。

### 本轮已完成并合入 `main` 的全部 PR（按合入顺序）

| 序号 | 事项 | 关联编号 | PR / 提交 | 结果 |
| --- | --- | --- | --- | --- |
| 1 | Alpha 合同 12+8 对齐（`validation/language-alpha-profile.json`） | `G10.7` | [PR #138](https://github.com/zil-lang/zil/pull/138) (`27b5da5`) | ✅ 已合入 `main` |
| 2 | 留证瘦身（清 20 份过程 JSON）+ 分层缓存 CI + `tools/dev-check.py` | `G10.1` | [PR #140](https://github.com/zil-lang/zil/pull/140) (`edf80be`) | ✅ 已合入 `main`（CI `documentation` 11s / `workspace` ~3–4m） |
| 3 | G6.3-B `Replace` 状态协议联合语义（`zil-semantics::protocol` 单一权威） | `G6.3-B` | [PR #139](https://github.com/zil-lang/zil/pull/139) (`6d4708d`) | ✅ 已合入 `main` |
| 4 | `zil-check` 终态模块化 + 合同测试拆分为并行二进制 | `G6.2` / `G10.1` | [PR #142](https://github.com/zil-lang/zil/pull/142) (`c52cfdb`) | ✅ 已合入 `main` |
| 5 | `std.env` CLI 参数（`arg_count`/`arg`/`args`）+ `std.string` 高频辅助（`split`/`lines`/`trim*`/`starts_with`/`ends_with`/`contains`/`replace_all`） | `G9.1` / `G9.3b` | [PR #143](https://github.com/zil-lang/zil/pull/143) (`1c03a10`) | ✅ 已合入 `main` |
| 6 | `std.fs` 目录/元数据/重命名（`metadata`/`is_dir`/`is_file`/`file_size`/`mkdir*`/`remove_dir`/`rename`/`read_dir`）+ `std.path` | `G9.3b` | [PR #144](https://github.com/zil-lang/zil/pull/144) (`fd5cc7d`) | ✅ 已合入 `main` |
| 7 | G6.3-C `Store` 状态协议联合语义（Push/Pop 成败恢复 + 非修改借用） | `G6.3-C` | [PR #145](https://github.com/zil-lang/zil/pull/145) (`bf2dbda`) | ✅ 已合入 `main` |
| 8 | `std.net` POSIX TCP Socket（`TcpListener`/`TcpStream`）+ 固有 `impl` `result(create)` 与 `&mut Managed -> &mut Desc` 修复 | `G9.3b` | [PR #146](https://github.com/zil-lang/zil/pull/146) (`58eabc8`) | ✅ 已合入 `main` |
| 9 | 8 类日常应用 1–4（文本统计与文件搜索、CSV、JSON、CLI Todo）+ 抽样分配失败注入清理与配对安全反例 | `G10.7` | [PR #148](https://github.com/zil-lang/zil/pull/148) (`51f9b33`) | ✅ 已合入 `main` |
| 10 | G5.3 `dyn Trait<'a>` 生命周期参数方法返回 region 替换 + `DynImpl` 独立区域健全性闭环 | `G5.3` | [PR #147](https://github.com/zil-lang/zil/pull/147) (`c4719c7`) | ✅ 已合入 `main` |
| 11 | 8 类日常应用 5–7（HTTP 小服务与客户端、文件批处理、图依赖分析器）+ 配对安全反例 | `G10.7` | [PR #149](https://github.com/zil-lang/zil/pull/149) (`76db951`) | ✅ 已合入 `main` |
| 12 | G6.3-D `Task` / `Registration` 条件创建、`Valid` 只读语义、`TaskStart` 完整定义与 `TaskValid` 代码生成修复 | `G6.3-D` | [PR #150](https://github.com/zil-lang/zil/pull/150) (`3d5c309`) | ✅ 已合入 `main` |
| 13 | G6.3-E `Cancel` 边状态协议联合语义与嵌套可挂起调用确定性取消展开 | `G6.3-E` | [PR #151](https://github.com/zil-lang/zil/pull/151) (`04225ae`) | ✅ 已合入 `main` |
| 14 | 8 类日常应用 8（异步任务调度器 `async-task-scheduler`）+ 40 轮取消压力与配对安全反例 | `G10.7` | [PR #152](https://github.com/zil-lang/zil/pull/152) (`7236b35`) | ✅ 已合入 `main` |
| 15 | 同步 `docs/guide/supported-language.md` 反映全部已合入 Alpha 能力与 8 类日常应用 | `G10.1` | [PR #153](https://github.com/zil-lang/zil/pull/153) (`1f67627`) | ✅ 已合入 `main` |
| 16 | 修复 `alpha-acceptance.yml` 浅克隆按需拉取 Fixed Projects 历史提交 | `G10.7` | [PR #154](https://github.com/zil-lang/zil/pull/154) (`2100daa`) | ✅ 已合入 `main` |
| 17 | 修复 JSON UTF-16 代理对解码与控制字符转义、补强 CSV RFC 4180 与 HTTP/1.1 11 项协议边界 | `G10.7` | [PR #155](https://github.com/zil-lang/zil/pull/155) (`953507d`) | ✅ 已合入 `main` |
| 18 | 修复 `zil-semantics` 泛型 lending trait 方法与外层具名引用参数语义，新增多输入借入/泛型 lending 全量双后端与 Raw/Wire 套件 | `G3.4` | [PR #156](https://github.com/zil-lang/zil/pull/156) (`b6385be`) | ✅ 已合入 `main` |
| 19 | 新增 Linux x86_64 确定性发布打包、`alpha-release.yml` 无源码/无 Rust 空环境验证与 `supported-language.md` 三分类核对表 | `G10.0` / `G10.7` | [PR #157](https://github.com/zil-lang/zil/pull/157) (`bc4fd51`) | ✅ 已合入 `main` |
| 20 | 升级 `alpha-acceptance.yml` 与 `alpha_acceptance_summary.py` 强制 fail-closed 核验 12/12 能力族 + 8/8 日常应用 + 诚实 Fixed Projects 分母 | `G10.7` | [PR #158](https://github.com/zil-lang/zil/pull/158) (`c48fae4`) | ✅ 已合入 `main` |
| 21 | 修复发布归档 `libLLVM.so.23.1` ELF SONAME + `libLLVM-23.so` 软链与 `Zil.toml` 项目目录验证 | `G10.0` | [PR #159](https://github.com/zil-lang/zil/pull/159) (`c63b3df`) | ✅ 已合入 `main` |
| 22 | 发布打包自动为 8 个日常样例生成 `Zil.lock`，空环境验证覆盖 `zil lock` + `zil build` 全链路 | `G10.0` | [PR #160](https://github.com/zil-lang/zil/pull/160) (`99058c1`) | ✅ 已合入 `main` |
| 23 | 统一版本号为 `1.0.0-alpha.1`、标记 `--prerelease --latest=false`、增加同提交 `alpha-acceptance.yml` 强制门禁 | `G10.0` / `G10.7` | [PR #161](https://github.com/zil-lang/zil/pull/161) (`b71938f`) | ✅ 已合入 `main` |
| 24 | 为无 checkout 发布作业补齐 `gh release create --repo`，自动签发 [`v1.0.0-alpha.1`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.1) | `G10.0` | [PR #162](https://github.com/zil-lang/zil/pull/162) (`719ea01`) | ✅ 已合入 `main` + 正式 Pre-release 上线（[#45754945988](https://github.com/zil-lang/zil/actions/runs/45754945988) & [#45755676030](https://github.com/zil-lang/zil/actions/runs/45755676030)） |
| 25 | **Win64 W1**：全链路接通 `TargetProfile`/`WindowsLinkOptions`、MSVC COFF/PE 构建链接、W3 未实现并发显式 `Unsupported` 与真实 `windows-latest` 原生 CI | `G10.4`（W1） | [PR #163](https://github.com/zil-lang/zil/pull/163) (`fa0a904`) | ✅ 已合入 `main` + 真实 `windows-latest` 全绿（[#45756737871](https://github.com/zil-lang/zil/actions/runs/45756737871)） |
| 26 | **Win64 W2**：多单元 COFF 链接去重（零 `LNK2005`）、MSVC x64 ABI 全矩阵（16 参 shadow space/NaN/POD/10 参 `CCallback`/64 KiB `__chkstk`）、同步 `Registration`、5 序原子与 Win32 `HeapAlloc` OOM 零泄漏清理 | `G10.4`（W2） | [PR #164](https://github.com/zil-lang/zil/pull/164) (`894ce85`) | ✅ 已合入 `main` + 真实 `windows-latest` 全绿（[#45765507517](https://github.com/zil-lang/zil/actions/runs/45765507517)） |
| 27 | **Win64 W3**：Win32 `SRWLOCK` `Mutex<T>`、UCRT `_beginthreadex` `ThreadScope`、Win32 Fiber `Task`（`FIBER_FLAG_FLOAT_SWITCH`/`PendingExit`/嵌套取消/40 轮压力/跨线程迁移）与真实 Win32 后台线程 `AsyncRegistration` | `G10.4`（W3） | [PR #165](https://github.com/zil-lang/zil/pull/165) (`0297b56`) | ✅ 已合入 `main` + 真实 `windows-latest` 全绿（[#45769026928](https://github.com/zil-lang/zil/actions/runs/45769026928)） |
| 28 | **Win64 W4**：7 个 Windows 标准库模块（Win32/UCRT/Winsock2 `lib/std/windows/`）、`-lws2_32`、按目标内嵌信任根与全部 8 类日常应用 Windows 原生执行 | `G10.4`（W4） | [PR #166](https://github.com/zil-lang/zil/pull/166) (`1574f69`) | ✅ 已合入 `main` |
| 29 | **Win64 W5**：官方 LLVM 23.1.4 `LLVM-C.dll`/`LLVM-C.lib` 双后端（`Clang` + `LlvmApi` × O0/O2）、`windows-native.yml` 双后端门禁、`run_alpha_profile_suites.py --platform windows`、`zil-v*-windows-x86_64.zip` 确定性打包与 `windows-alpha-release.yml` 干净环境验收（含 `path.zil` UNC 与 `stdlib_fs_and_path_native` 修复） | `G10.4`（W5） | [PR #167](https://github.com/zil-lang/zil/pull/167) (`7f7c9e9`) | ✅ 已合入 `main` + 真实 `windows-latest` 双后端全绿（[#45777819709](https://github.com/zil-lang/zil/actions/runs/45777819709)） |
| 30 | 修复 `l2_borrowed_dyn_provider_native` 在 Windows 32 位完整退出码（`400_000`）断言，闭环端到端 **12/12 + 8/8 双后端 + 干净环境** Windows Alpha 验收 | `G10.4`（W5） | [PR #168](https://github.com/zil-lang/zil/pull/168) (`278c9c2`) | ✅ 已合入 `main` + 端到端发行与空环境验收全绿（[#45780581400](https://github.com/zil-lang/zil/actions/runs/45780581400)） |
| 31 | **Win64 审核 P0 #1**：`lib/std/windows/{io,fs,env}.zil` 全量切换 Unicode `*W`/`_wsopen_s`/`GetCommandLineW()`（UTF-8 ↔ UTF-16LE，零额外 DLL）+ 真机中/日/Emoji 往返测试 | `G10.4`（P0 #1） | [PR #169](https://github.com/zil-lang/zil/pull/169) (`0056d6b`) | ✅ 已合入 `main` + 真机 `windows-latest` 全绿（[#45788581623](https://github.com/zil-lang/zil/actions/runs/45788581623)） |
| 32 | **Win64 审核 P0 #2 + P1**：`lib/std/windows/net.zil` 栈上 `WsaDataBuf` + 1:1 `WSAStartup`/`WSACleanup`（真机 C 探针证 `WSANOTINITIALISED`）+ Windows 4 核心日常应用抽样分配失败注入（16/16 对齐）+ 文档诚实说明 C 链接器前置 | `G10.4`（P0 #2 / P1） | [PR #170](https://github.com/zil-lang/zil/pull/170) (`a1355c9`) | ✅ 已合入 `main` + 真机 `windows-latest` 全绿（[#45789707791](https://github.com/zil-lang/zil/actions/runs/45789707791)） |
| 33 | **Win64 审核 P0 #3**：版本升级 `1.0.0-alpha.2`、`alpha-release.yml` 与 `windows-alpha-release.yml` 同提交无冲突双平台门禁发布 | `G10.0` / `G10.4` | [PR #171](https://github.com/zil-lang/zil/pull/171) (`0a68f58`) | ✅ 已合入 `main` |
| 34 | 同步 `tools/roam-rs/Cargo.lock` 工作区 crate 版本至 `1.0.0-alpha.2`（`--locked` 兼容） | `G10.0` | [PR #172](https://github.com/zil-lang/zil/pull/172) (`b68ef26`) | ✅ 已合入 `main` |
| 35 | 将 `NativeBackend::Clang` 的 `-x none` 收敛至 `if is_windows` 链接路径，保持 Linux `roam` `clang_proxy` 零退化并签发 [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2) | `G10.0` / `G10.4` | [PR #173](https://github.com/zil-lang/zil/pull/173) (`4b1bbf8`) | ✅ 已合入 `main` + 三路同提交全绿（[#45795233795](https://github.com/zil-lang/zil/actions/runs/45795233795) / [#45796281055](https://github.com/zil-lang/zil/actions/runs/45796281055) / [#45796281265](https://github.com/zil-lang/zil/actions/runs/45796281265)） |
| 36 | **二审 P1 闭环**：公开 `SHA256SUMS-<platform>.txt` 文件名对齐（LF 换行）+ 强制空目录公开资产下载校验门 + 抽样 OOM 表述修正 + 真机 MSVC CRT `wmain` 命令行差分测试 | `G10.0` / `G10.4` | [PR #174](https://github.com/zil-lang/zil/pull/174) (`14c7bee`) | ✅ 已合入 `main` + 真机 `windows-latest` 全绿（[#45801705557](https://github.com/zil-lang/zil/actions/runs/45801705557)） |
| 37 | **G10.5 P1 后端与运行时突破**：单单元可达性 DCE + `define internal` 内联/SROA + 非 `Task` 消除死 TLS 写回 + `ByteBufferPush` `noinline` 慢路径 | `G10.5`（P1） | [PR #175](https://github.com/zil-lang/zil/pull/175) (`19e07ee`) | ✅ 已合入 `main` + 5/5 CI（含 `windows-x64-bringup`）全绿（运行时几何均值 `0.942 -> 1.109`） |
| 38 | **G10.5 P2 前端语义/求解/验证加速**：128-bit 内联 `BitSet` + 稀疏 `Carries` + Gen/Kill `Liveness` + RPO 求解 + `MovePaths` 根表 + `compute_return_summaries` 脏集 + `verify_fn_provenance` 前扫早退 | `G10.5`（P2） | [PR #176](https://github.com/zil-lang/zil/pull/176) (`f55c7ae`) | ✅ 已合入 `main` + 3/3 CI 全绿（`zil-solve` **12.55×**、`zil-check` **3.18×**、8 应用 `check` **2.18×–4.08×**） |
| 39 | **G10.5 P3 多单元 DCE 与对象缓存**：多单元可达性 DCE + 均衡划分 + 消除 `LlvmApi` 重复 IR 发射 + 原子 SHA-256 `--object-cache`（新鲜 `zil-check`） | `G10.5`（P3） | [PR #177](https://github.com/zil-lang/zil/pull/177) (`0ecb4e6`) | ✅ 已合入 `main` + 5/5 CI（含 `windows-x64-bringup`）全绿（8 应用 `O2-4cu` **2.3×–4.25×**、温编缓存 **6.7×–12.5×**） |
| 40 | **G10.5 P4 大项目多点编辑与有界磁盘治理**：按名稳定符号 + SHA-256 字符串静态 + 模块 CGU 分组 + 按需跨单元声明 + 零拷贝直链 + 默认 256 MiB 有界 LRU `--object-cache-max-mb` | `G10.5`（P4） | [PR #178](https://github.com/zil-lang/zil/pull/178) (`e12475d`) | ✅ 已合入 `main` + 5/5 CI（含 `windows-x64-bringup`）全绿 |
| 41 | **G10.5 P4.1 缓存并发安全、完整性自愈、模块级稳定哈希与可复现基准**：每构建 `.stage-<pid>-<seq>` 硬链接快照 + `v3` 工具链键与 `.meta` SHA-256 校验自愈 + `FNV-1a+fmix64` 模块稳定分桶 + 最佳努力软预算明晰 + 仓内 `tools/bench_scale_and_disk.py`（含 1000 模块 O2 与 4 进程并发共享缓存压测） | `G10.5`（P4.1） | [PR #179](https://github.com/zil-lang/zil/pull/179) (`619522b`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup` 4 进程并发与篡改自愈）全绿 |
| 42 | **G10.5 P4.2 收口**：消除 `mod_count < actual_units` CGU 回退崖 + 显式 `OBJECT_CACHE_CODEGEN_ABI = 1` (`v4`) + 先 `.meta` 后 `.o` 原子发布与 4 进程冷发布最终一致性测试 + 完整 256-bit SHA-256 静态符号 + 基准 5 次配对采样/CPU 对齐并行度/千模块百轮磁盘实验 | `G10.5`（P4.2） | [PR #180](https://github.com/zil-lang/zil/pull/180) (`53fa1fb`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup` 9/9 对象缓存测试）全绿 |
| 43 | **G10.5 P4.3 最终关闭**：固定 CGU 桶空间 `requested_units.max(1)`（彻底脱离 `fn_count`/死函数）+ `CodegenSummary` 精确淘汰遥测 + 单趟淘汰与 0ms 温编扫描 + `32 MiB` 默认软预算 + 手动云端基准归档工作流 `perf-scale-benchmark.yml` | `G10.5`（P4.3） | [PR #181](https://github.com/zil-lang/zil/pull/181) (`4857f27`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup` 10/10 对象缓存测试）全绿 + 云端基准归档 [`#45940154725`](https://github.com/zil-lang/zil/actions/runs/45940154725) |
| 44 | **G10.5 P5 并行前端/校验/IR 生成与自动 `ld.lld`**：修复 `ZIL_CLANG` 透传并自动启用同级 `ld.lld` + 并行 BFS 文件读/解析 + 并行 `solve_module`/`check_module`/`check_contracts`/`check_fidelity` + 并行 CGU IR 生成 + `emit_ns`/`link_ns` 遥测 + Experiment E 泛型单态化基准 | `G10.5`（P5） | [PR #182](https://github.com/zil-lang/zil/pull/182) (`469263c`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup` 11/11 对象缓存测试）全绿 + 云端基准归档 [`#45945729646`](https://github.com/zil-lang/zil/actions/runs/45945729646) |
| 45 | **G10.5 P6 泛型单态化 CGU 分片与链接跳过快路径**：目标类型限定 trait impl 方法名 + 规范类型参数/SHA-256 单态化符号 + 泛型单态化多 CGU 稳定分片 + SHA-256 链接指纹跳过（`.link.<out_hash>.meta` 自愈） | `G10.5`（P6） | [PR #183](https://github.com/zil-lang/zil/pull/183) (`a2b42c3`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup` 12/12 对象缓存测试）全绿 |
| 46 | **G10.5 P7 前端语义候选缓存、逐函数 Certificate 缓存与大项目 `--resident`**：`ZSEM`/SHA-256 语义候选与 `blob_slice` 零拷贝 + 零新依赖 `CertificateCache`/`solve_module_with_cache` + 两级可信本地缓存（始终新鲜 `verify_ct` + `check_fidelity` + `check_module`，`verification_runs == 1`）+ `CompilationSession::ephemeral()` + `--resident-capacity 16384` + Experiment F | `G10.5`（P7） | [PR #184](https://github.com/zil-lang/zil/pull/184) (`8eda7de`) | ✅ 已合入 `main` + 全 CI（含真机 `windows-x64-bringup`）全绿 + 云端基准归档 [`#45952241523`](https://github.com/zil-lang/zil/actions/runs/45952241523)（Artifact `15177183886`） |
| 47 | **G10.5 P7.1 验收收口与缓存身份硬化**：`ParseCacheKey` 绑定 `FileId`/`ModuleId`/全部解析 `Limits` + `SEMANTIC_CACHE_ABI_VERSION`/`CARGO_PKG_VERSION`/`WIRE_VERSION` 隔离与明确可信本地边界 + `compute_link_key` 工具链二进制元数据指纹（`zil-link-v2`）+ 不截断完整类型结构单态化哈希（深度上限 1024）+ 非 ADT Trait Impl 规范类型命名 | `G10.5`（P7.1） | [PR #185](https://github.com/zil-lang/zil/pull/185) (`673ae63`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup`）全绿 |
| 48 | **文档重构 D1**：升级规范至 `ZIL-LANG-1.5`（含 `RULE_VERSION`、锁文件与 v31 历史指纹锚点）+ 修正 `spec/grammar.ebnf`（移除孤立 `ScopedThreadExpr`、补齐词法终结符表）+ 新增 `spec/README.md` 四级权威索引 + RFC 2119 规范术语与 5 类诊断定义 | `G10.1`（D1） | [PR #186](https://github.com/zil-lang/zil/pull/186) (`9923bdd`) | ✅ 已合入 `main` + 4/4 CI（含真机 `windows-x64-bringup`）全绿 |
| 49 | **文档重构 D2**：四层解耦（`_zil_design.md` 语言规范+附录 A 形式语义 / `docs/architecture/compiler.md` 编译器架构与缓存合同 / `docs/decisions/design-goals.md` 设计目标 / `validation/README.md` 计量与证据等级）+ 全仓 `ZIL-*` 26 条规则锚点跨文件扫描与旧 `§x.x` 引用迁移 | `G10.1`（D2） | [PR #187](https://github.com/zil-lang/zil/pull/187) (`d60c41d`) | ✅ 已合入 `main` + 3/3 CI 全绿（`check-conformance` 377/377、`check-plan --self-test` 8/8） |
| 50 | **文档重构 D3**：新增 `docs/guide/language-tour.md` + `tools/check_doc_examples.py`（11/11 可运行示例 O0/O2 全通）+ `tools/gen_stdlib_reference.py` 自动抽取 28+7 模块生成 `docs/guide/stdlib-reference.md` 并接入 `repository-docs.yml` 零漂移 CI 门 | `G10.1`（D3） | [PR #188](https://github.com/zil-lang/zil/pull/188) (`1dfcc2e`) | ✅ 已合入 `main` + 3/3 CI 全绿 |
| 51 | **文档重构 D4 验收收尾**：补回 6 条 1.4 → 1.5 规范语义 + 新增唯一机器可读权威清单 `spec/authority-manifest.json`（30 文件，零漂移校验）+ `verify-main.yml` 接入 `check_doc_examples.py`（O0/O2） | `G10.1`（D4） | [PR #189](https://github.com/zil-lang/zil/pull/189) (`1f42e7d`) | ✅ 已合入 `main` + 3/3 CI（含实时文档示例 O0/O2 编译运行）全绿 |
| 52 | **G10.5 P8 导出签名增量 `typeck` 与证书重映射复用**：无偏移导出签名/全局一致性/传递导入依赖图 + 事务性 `FnRemapper`（Body IR/`FunctionSourceMap`/`FunctionCertificate` 重映射，免疫 `FnId`/`TyTable` 偏移）+ `solve_module_with_prebuilt_and_cache` + `ZBAS` 磁盘基线（ABI v2）+ 篡改双清回退 | `G10.5`（P8） | [PR #190](https://github.com/zil-lang/zil/pull/190) (`3889272`) | ✅ 已合入 `main` + 4/4 CI（含真机 `windows-x64-bringup`）全绿 |
| 53 | **G10.5 P9 直接 Body-IR CGU 缓存键与 `WorkerSession`**：`PreparedBodyUnits` + 规范结构化 Body-IR 切片指纹（`OBJECT_CACHE_CODEGEN_ABI = 2`，`zil-obj-cache-v5-body`）+ 并行探测与延迟脏单元 IR 发射 + 线程复用 `WorkerSession`（`LLVMTargetMachine`/`TargetData`/`PassBuilderOptions`）+ `builder.rs` `HashMap`/索引块优化 | `G10.5`（P9） | [PR #191](https://github.com/zil-lang/zil/pull/191) (`9fb7deb`) | ✅ 已合入 `main` + 5/5 CI（含真机 `windows-x64-bringup`）全绿 |
| 54 | **G10.5 P10 真实四层 DAG 基准与架构文档同步**：`bench_scale_and_disk.py` 新增 Experiment G（500 模块 4 层工程 DAG × 7 场景 + `os.wait4` 峰值 RSS + 退出码等价验证）并接入 `perf-scale-benchmark.yml` + 更新 `docs/architecture/compiler.md` 与 `data/normative-inputs.json` | `G10.5`（P10） | [PR #192](https://github.com/zil-lang/zil/pull/192) (`9cc66cc`) | ✅ 已合入 `main` + 3/3 CI 全绿 + 云端 4-vCPU 归档 [`#46171196611`](https://github.com/zil-lang/zil/actions/runs/46171196611)（Artifact `15273642829`） |
| 55 | **G10.5 P11 终态收尾（正式关闭 G10.5）**：私有 `const` 与模块内私有辅助函数传递 `task_yield` 失效修复 + 迭代 Tarjan SCC $O(V+E)$ 缩点 DAG 记忆化 + 5,000 模块 `max_functions`/`max_analysis_steps` 全路径透传 + `SEMANTIC_CACHE_ABI_VERSION = 3` + 修正 Experiment G 全部 4 项审计缺陷并新增 Experiments H/I/J/K（LLM 1%–50%/100 轮、5,000 模块/深链/高密度图、复杂混合语义+运行时抽查、真实 4-Crate Cargo Workspace） | `G10.5`（P11） | [PR #193](https://github.com/zil-lang/zil/pull/193) (`db7d5a2`) | ✅ 已合入 `main` + 4/4 CI（含真机 `windows-x64-bringup`）全绿 + 云端 4-vCPU 归档 [`#46212093682`](https://github.com/zil-lang/zil/actions/runs/46212093682)（Artifact `15290109210`） |

---

## 1. 语言功能全景总览（统一 `G1`–`G10` 索引）

状态图例：`✅ 已闭环`｜`🟡 待冻结签发`｜`🟠 部分实现（Post-Alpha）`｜`⚪ 未开始（非 Alpha 阻断）`。

| 域 | 语言功能域 | 对应发布门（`language-release-gates.json`） | 当前态 | 核心已支持能力（一句话） | 剩余项（Alpha vs Post-Alpha） |
| --- | --- | --- | --- | --- | --- |
| [G1](#g1--基础类型聚合与模式匹配) | 基础类型、聚合与模式匹配 | `values-and-patterns` | ✅ 已闭环 | 10 整数 + `f32/f64`、`Record`/`Package`/`Enum`/`Option`/`ErrorUnion`/`T \| U`、引用模式与条件部分 Drop，经 8 类日常应用联验 | Alpha 无缺口；浮点字面量模式与 `match` 表达式属 Post-Alpha |
| [G2](#g2--泛型与-trait-api) | 泛型与 Trait API | `generic-libraries` | ✅ 已闭环（Alpha） | 固有 `impl`（含 `result(create)`）、泛型/Supertrait/关联类型/默认方法、整数 `const` 泛型、blanket `where`、拥有/借用迭代与泛型 `Queue<T>` | Alpha 无缺口；`for<'a>`、非可调用/多约束 `impl Trait` 返回与开放泛型方法槽属 Post-Alpha |
| [G3](#g3--借用拥有与生命周期组合) | 借用、拥有与生命周期组合 | `ownership-composition`（数据模型） | ✅ 已闭环（Alpha） | 逐字段借用、嵌套 `Package`、512 槽共享地址数组、`Fn`/`FnMut`/`FnOnce` 捕获，以及 **G3.4 多输入共享/独占/多生命周期借入返回、借入 `Option`/`Enum`/`ErrorUnion` 与泛型 trait/`Store<T>` lending**（PR #156） | Alpha 无缺口；高阶生命周期 `for<'a>` 属 Post-Alpha |
| [G4](#g4--编译期计算与元编程) | 编译期计算与元编程 | `project-workflow`（编译期部分） | ✅ 已闭环（Alpha） | 泛型 `Type` 返回、CT 反射与全序号身份、真实 Definition 上下文、`MetaBlock` + `yield` | Alpha 无缺口；`#if`/`#for` 与运行期/ambient `Type` 属 Post-Alpha |
| [G5](#g5--动态抽象与异构派发) | 动态抽象与异构派发 | `dynamic-abstraction` | ✅ 已闭环（Alpha） | 借入 `dyn Trait<'a>`（PR #147 闭环生命周期返回 region 替换与 `DynImpl` 健全性）、参数化 `dyn Trait<T>`、`OwnedDyn<dyn Trait, Context<'a>>` 与 `Store<OwnedDyn>`（HTTP Router & 异步调度器 Sink 实测） | Alpha 无缺口；`dyn` 常量泛型实参与开放泛型方法槽属 Post-Alpha |
| [G6](#g6--状态协议与效应合同) | 状态协议与效应合同 | `ownership-composition`（协议核心） | ✅ 已闭环（Alpha） | 64 态用户协议（G6.1）、投影失效上界/历史撤销 `H`/嵌套资源别名（G6.2 `27/27`）、**G6.3 全套 4/4**（`Replace` PR #139、`Store` PR #145、`Task/Registration` PR #150、`Cancel` PR #151）共享 `zil-semantics` 单一事实源 | Alpha 无缺口；超 4 层嵌套路径与超 64 态协议域属 Post-Alpha |
| [G7](#g7--外部接口c-abi-与已登记回调) | 外部接口、C ABI 与已登记回调 | `foreign-lifecycle` | ✅ 已闭环（Alpha） | 完整 POD C-ABI/`CCallback`/`errno`、五态 CAS `c_register`/`c_register_async`、`RISKS.json` 14 项、与 G6.3-D/E 协议及取消边完整联合 | Alpha 无缺口；非 Linux ABI 见 `G10.4` |
| [G8](#g8--异步任务与多线程并发) | 异步任务与多线程并发 | `async-ownership` + `threads-and-synchronization` | ✅ 已闭环（Alpha） | `ucontext_t` 协程、嵌套可挂起调用确定性取消展开（PR #151）、`TaskStart`/`TaskValid`（PR #150）、Roam `24/24`、`pthread` `ThreadScope`/`Mutex<T>`/5 序原子与强 CAS，经 HTTP/批处理/异步调度器三应用联验 | Alpha 无缺口；跨线程任务迁移与跨模块非标量 `pub Suspend` 属 Post-Alpha |
| [G9](#g9--标准库资源图与-zui) | 标准库、资源图与 ZUI | `standard-library` + `resource-graphs` | ✅ 已闭环（Alpha 标准库） | 28 个内嵌信任根模块（UTF-8/`std.string` 高频辅助/数值/POD&Owning 哈希集合/`iter`/`graph`/`io`/`buffered_io`/`std.fs` 全套目录元数据/`std.path`/`std.env.args`/`std.net` POSIX TCP/`time`）+ `G9.2` 软件 UI 核心 | Alpha 标准库 4/4 已闭环；`G9.4–G9.6` ZUI（窗口/GPU/IME）不阻断 Alpha |
| [G10](#g10--工程工作流原生交付与发布验收) | 工程工作流、原生交付与发布验收 | `project-workflow` + `native-delivery` + `release-acceptance` | ✅ **双平台统一签发（`v1.0.0-alpha.2`）** | **同提交 `main@4b1bbf8` 统一双平台 Pre-release [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)**（10 份无冲突资产，三路工作流全绿：[`#45795233795`](https://github.com/zil-lang/zil/actions/runs/45795233795) / [`#45796281055`](https://github.com/zil-lang/zil/actions/runs/45796281055) / [`#45796281265`](https://github.com/zil-lang/zil/actions/runs/45796281265)），含 Linux & Windows 双后端 12/12 + 8/8（16/16 含 OOM 注入）、Win64 Unicode `*W`/Winsock 1:1 生命周期与双平台空环境独立验证 | `G10.5` 编译与运行性能专项、`G9.4–G9.6` ZUI 与 `G10.6` 终态产品门独立推进 |

---

## 2. 分功能域明细（`G1`–`G10`：已完成 vs 待完成）

### G1 · 基础类型、聚合与模式匹配

- **发布门**：`values-and-patterns` · **规范**：`ZIL-SYNTAX`、`ZIL-MODES`、`ZIL-PACKAGE`、`ZIL-CLEANUP` · **总态**：✅ 已闭环

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G1.1 | 标量、整数/浮点与显式转换 | ✅ 已闭环 | Alpha 必选 | 10 种整数（`u8..usize`/`i8..isize`）+ `f32/f64`、`bool`/`char`/`unit`、checked/wrapping 转换、无符号数组/切片越界检查 | 无（保持双后端 O0/O2 回归） |
| G1.2 | 聚合、错误处理与匿名联合 | ✅ 已闭环 | Alpha 必选 | `Record`/`Package`/`Tuple`/`Array`/`Slice`/`Enum`/`Option`/`ErrorUnion`（`?` 传播）、匿名联合 `T \| U`（拥有载荷 Drop、规范排序与重复/非穷尽/双消费拒绝） | 无（`owned-sum-consumer` 全 32 组合闭环） |
| G1.3 | 拥有字段替换与借用/Drop 协同 | ✅ 已闭环 | Alpha 必选 | 整值/字段 `Replace` 责任转交、loan/pin 与 `old` 释放、失败清理闭环，且随 PR #139 闭环状态协议与历史隔离 | 无 |
| G1.4 | 模式匹配、引用模式与条件部分移动 | ✅ 已闭环（Alpha） | Alpha 必选 / Post-Alpha | 命名/位置解构、记录模式简写/省略、`match` 守卫保留拥有 scrutinee、`a..=b`、嵌套引用模式 `&pat`/`&mut pat`/`&&pat` 与 `drop_elab` 补齐，经 8 类日常应用联验 | **Post-Alpha**：更深多层地址/资源包嵌套模式、`match` 表达式/或模式/带标签 `break` |

### G2 · 泛型与 Trait API

- **发布门**：`generic-libraries` · **规范**：`ZIL-TRAIT`、`ZIL-MODULE`、`ZIL-RECEIVER` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G2.1 | 泛型参数、固有 `impl` 与整数 `const` 泛型 | ✅ 已闭环 | Alpha 必选 | 类型/生命周期/`<#N: usize>`、固有 `impl`（含 PR #146 补齐 `result(create)`/`result(give)` 与 `&mut Managed -> &mut Desc`）、具体类型/枚举静态关联函数、跨模块 nominal 身份 | 无 |
| G2.2 | Trait、Supertrait、关联项与默认方法 | ✅ 已闭环（Alpha） | Alpha 必选 | 默认方法体、Supertrait 蕴含与循环拒绝、`T: Iter<Item = U>` 关联类型/常量绑定与跨 trait 消歧、泛型接收者方法，经 8 类日常应用双后端原生联验 | 无 |
| G2.3 | 关联投影与 `Self`/类型依赖常量表达式 | 🟠 部分实现 | Post-Alpha | 有限 `Self` 依赖常量已合入 | 一般关联投影、任意类型/`Self` 依赖常量求值与约束方程 |
| G2.4 | 泛型 Trait 方法、Blanket Impl 与广义 Lending | ✅ 已闭环（Alpha） | Alpha 必选 / Post-Alpha | Trait 泛型方法、blanket impl `where` 校验、未用定义期义务诊断、`Store<Item>` 普通拥有 lending、泛型 `Queue<T: StoreElement>` 与容器迭代组合闭环 | **Post-Alpha**：更广 supertrait 泛型实参、一般 blanket 约束方程与开放泛型方法槽 |

### G3 · 借用、拥有与生命周期组合

- **发布门**：`ownership-composition`（数据模型） · **规范**：`ZIL-ORIGIN`、`ZIL-ACCESS`、`ZIL-CAPTURE`、`ZIL-PACKAGE` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G3.1 | 逐字段借用与嵌套拥有资源包 | ✅ 已闭环 | Alpha 必选 | `Struct`/`Package`/`Tuple` 逐字段借用（`Carries::set_field`）、字段覆写释放旧 loan、多共享/独占借入叶、嵌套 qualified 子 `Package`、`move_out` 后补回 | 无 |
| G3.2 | 固定共享地址数组与快照 | ✅ 已闭环 | Alpha 必选 | 非零 `[&'a T; N]`（含 512 槽）、常量/动态整数索引、普通 helper 传参返回、字段快照逐槽初始化核验 | 空数组与独占数组复制（Post-Alpha） |
| G3.3 | 闭包捕获与路径敏感补齐 | ✅ 已闭环 | Alpha 必选 | 真实捕获 `Fn`/`FnMut`/`FnOnce`、外层上下文、路径敏感 `FnMut` 捕获与 `match`/`let`/`break` 补齐、逐 role 独立核验 | 无 |
| G3.4 | 多输入借用返回与泛型 Lending | ✅ 已闭环（[PR #156](https://github.com/zil-lang/zil/pull/156)） | **Alpha 必选** | `zil-semantics` 共享语义（`borrow.rs`/`transfer.rs`）闭环多输入共享/独占/多生命周期返回（`select_shared`/`select_mut`/`pick_first`/`Pair<'a,'b>`）、借入 `Option`/`Enum`/`ErrorUnion`、泛型 trait `impl<life a>` `&self -> &[u8]` lending 与泛型 `Store<T>` lending；双后端 + 11 安全反例 + Raw/Wire 独立 `zil-check` 全绿 | 高阶生命周期 `for<'a>`（Post-Alpha） |
| G3.5 | 拥有/借入捕获与责任综合矩阵 | ✅ 已闭环 | Alpha 必选 | 闭合 `FnMut` 捕获与 `OwnedDyn` 释放矩阵，并随 G6.3 全套与 8 类日常应用（含 OOM 注入清理）双后端原生联验 | 无 |

### G4 · 编译期计算与元编程

- **发布门**：`project-workflow`（编译期部分） · **规范**：`ZIL-COMPTIME`、`ZIL-MODULE` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G4.1–G4.3 | CT 泛型 `Type`、全序号身份与 Definition 上下文 | ✅ 已闭环 | Alpha 必选 | 普通泛型 `Type` 返回、混合 const/life/type 全序号身份与原源重实体化、真实 Definition 上下文与物理字节计费 | 无 |
| G4.4 | `MetaBlock` + `yield` 与完整实例上下文 | ✅ 已闭环（Alpha） | Alpha 必选 / Post-Alpha | `MetaBlock` + `yield`（经 verified `zil-interp` 执行、拒绝非法拥有载荷 `E-RESOURCE-TYPE`） | **Post-Alpha**：一般成员/生成作用域、重定位与 `#if`/`#for` 元语句 |
| G4.5 | 高级 CT 值导出与 Rich Callable | 🟠 部分实现 | Post-Alpha | 基础纯值 CT 反射已可用 | rich callable、ambient `Type` 导出、更一般可序列化值与拥有载荷组合 |

### G5 · 动态抽象与异构派发

- **发布门**：`dynamic-abstraction` · **规范**：`ZIL-TRAIT`、`ZIL-ROUTE`、`ZIL-BYTE-STORAGE` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G5.1–G5.2 | 借入 `dyn Trait`、静态 vtable 与对象安全 | ✅ 已闭环 | Alpha 必选 | `&dyn Trait` / `&mut dyn Trait`、参数化 `dyn Trait<T>` / `Assoc = T`、object-safety 校验、`FnRole::DynSlotImpl` 授权核验、共享/独占接收者 | 有限泛型 method slot（Post-Alpha） |
| **G5.3** | **显式拥有擦除存储 `OwnedDyn` 与生命周期区域替换** | ✅ 已闭环（[PR #147](https://github.com/zil-lang/zil/pull/147)） | **Alpha 必选** | `OwnedDyn<dyn Trait, Context<'a>>`、共同借入 `Store<OwnedDyn<..., Context<'a>>>`、按值 `self: Self` 堆箱零泄漏释放；PR #147 完整闭环 `dyn Trait<'a>` trait 生命周期参数方法返回 region 替换（`static-callback-getter-cycle-control.zil` 双后端通过）并修补 `DynSlot` 借用解包、`EXTERNAL` 调用借用与 `check_dyn_impl_region_contract` Raw/Wire 独立核验；在 HTTP Router 与异步调度器 Sink 中端到端实测 | **Post-Alpha**：未选 owner 错误联合捕获与非接收者 provider |

### G6 · 状态协议与效应合同

- **发布门**：`ownership-composition`（协议核心） · **规范**：`ZIL-CONTRACT`、`ZIL-ORIGIN`、`ZIL-CLEANUP` · **总态**：✅ 已闭环（Alpha）

> **架构红线已守住**：全链路 `Typeck -> Body IR -> Analyze -> Verify -> Lower -> Native` 共享 [`zil-semantics`](https://github.com/zil-lang/zil/tree/main/crates/zil-semantics) 单一事实源，未为 `zil-check` 另造语义系统；G6.2 `27/27` 零退化。

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G6.1 | 有限状态协议基础（内建 + 64 态用户协议） | ✅ 已闭环 | Alpha 必选 | `requires(state/apart)`、`provides(state/retired/on_pending/on_ready/on_ok/on_err)`、跨 `match` 分支精化、未标注调用方前置核验、Raw/Wire 独立证明 | 超 64 态或泛型参数化状态域（Post-Alpha） |
| G6.2 | 投影失效上界、历史撤销 `H` 与嵌套资源别名 | ✅ 已闭环 | Alpha 必选 | `effects(invalidates(...))`、`effects(rollback(...))`、完整类型图 `mut_cap` 扫描、`Managed`/`Desc` 自动描述与嵌套资源跨参数关联（**27/27 闭环**；PR #142 完成 `zil-check` 终态模块化） | 超 4 层嵌套字段路径、跨模块导出上界扩展（Post-Alpha） |
| **G6.3-B** | **联合语义 1：`Replace`** | ✅ 已闭环（[PR #139](https://github.com/zil-lang/zil/pull/139)） | **Alpha 必选** | `zil-semantics::protocol` 单一模型、`Replace` 溯源分离、旧新值不共用历史 `H`、旧态与责任转入 `old`、新值清旧 `retired`；Source/Raw/Wire + 双后端原生全绿 | 无 |
| **G6.3-C** | **联合语义 2：`Store`** | ✅ 已闭环（[PR #145](https://github.com/zil-lang/zil/pull/145)） | **Alpha 必选** | `StoreProtocolSummary` 共享摘要；`StorePush`/`StorePop` 区分 `.ok`/`.err` 失败恢复（含中间修改失效）与空容器 fail-closed；`StoreBorrow` 借用不等于实际修改并经 `store_borrow_parents` 写回同步；双后端原生 + 7 Source 反例 + 3 Raw/Wire 控制全绿 | 无 |
| **G6.3-D** | **联合语义 3：`Task` / `Registration`** | ✅ 已闭环（[PR #150](https://github.com/zil-lang/zil/pull/150)） | **Alpha 必选** | `TaskCreate` 条件成功与 `.ok` 上下文捕获隔离；`TaskValid`/`AsyncRegistrationValid`/`RegistrationValid` 严格只读且 `Valid == false` 永不证明 `Closed`（区隔 `null_uninstalled_async_reg` 与 `TaskFinishDestroy`）；完整定义并实现 `IntrinsicOp::TaskStart`（IR/Semantics/Verify/LLVM）；修复 `TaskValid` 在 `Desc`/`Managed` 上的潜伏代码生成缺陷 | 无 |
| **G6.3-E** | **联合语义 4：`Cancel`** | ✅ 已闭环（[PR #151](https://github.com/zil-lang/zil/pull/151)） | **Alpha 必选** | `HandleProtocolSlot::on_cancel_possible_mutation` 共享规则；`zil-typeck` 为所有可挂起 `Call`/`TraitCall`/`ClosureCall` 绑定真实取消展开边；`zil-check` `build_cancel_state` 既不沿用调用前状态也不套用正常返回后置，保守保留副作用、回滚、失效与 `Operand::Move` 所有权转移，同时保持纯只读 `effects(invalidates())` 精确性 | 无 |

### G7 · 外部接口、C ABI 与已登记回调

- **发布门**：`foreign-lifecycle` · **规范**：`ZIL-ASYNC`、Design §12.4、`RISKS.json` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G7.1 | 同步 `Registration`、C ABI 与 `CCallback` | ✅ 已闭环 | Alpha 必选 | 10 整数 + `f32/f64` C-ABI、递归 POD Record、`CCallback`（Wire 49）、`c_null()`（Wire 48）、`ForeignHandle ==/!=`、glibc `errno`、同步稳定闭包登记与显式强关闭 | 非 Linux ABI 见 `G10.4` |
| G7.2–G7.3 | `AsyncRegistration` 五态门控与晚通知 Drain | ✅ 已闭环（Alpha） | Alpha 必选 / Post-Alpha | 五态 CAS 门控（`OpenIdle`..`Closed`）、`driver_lock`、`RISKS.json` 14 项 1-to-1 绑定、8 份 C-host 与 `raw-holder.zil` pthread 实测，并随 PR #150/#151 闭环 `Valid`/状态协议/取消边联合 | **Post-Alpha**：一般跨线程借入捕获环境（`Address<Closure>`/`&mut`） |
| G7.4 | `Registration` 与异步任务取消/失败组合 | ✅ 已闭环 | **Alpha 必选** | 随 PR #150/#151 完整闭环 `Task`/`AsyncRegistration` 条件创建、失败与取消边状态协议联合 | 无 |

### G8 · 异步任务与多线程并发

- **发布门**：`async-ownership` + `threads-and-synchronization` · **规范**：`ZIL-ASYNC`、`spec/affine-mutex.md` · **总态**：✅ 已闭环（Alpha）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G8.1–G8.2 | 结构化 `ThreadScope`、协程栈与静态拥有 `Task` | ✅ 已闭环 | Alpha 必选 | `pthread_create`/`pthread_join`、`ucontext_t` 协程、4 KiB `PROT_NONE` 保护页、`std.task.*`、`task_await`、Roam `24/24` + `24+9` | 无 |
| G8.3 & G8.5 | `Mutex<T>` / `Guard`、有序原子与 `Transfer`/`Share` | ✅ 已闭环（Alpha） | Alpha 必选 / Post-Alpha | `pthread_mutex_t` `Mutex<T>`/affine `Guard`、`MemoryOrder` 5 序与 `Sync*Ordered`（Wire 43–47）、强 CAS、保留 `Transfer`/`Share`、`thread_scope` 裸 `c_handle` 与 `Mutex<Resource>` FFI Drop 拒绝，并经 HTTP 服务/文件批处理并发实测 | **Post-Alpha**：用户泛型自动派生 `Transfer`/`Share` |
| G8.4 & G8.6 | `PendingExit` 取消回滚、任务协议与调度组合 | ✅ 已闭环（Alpha） | **Alpha 必选** | `PendingExit` 单次 Drop、`EnumPartialDrop`、`task_create`/`task_create_owned` OOM 清理、逐路径 CFG `resume(transfer)` 证明、嵌套可挂起调用取消展开（PR #151），并通过第 8 个日常应用 `async-task-scheduler` 双后端原生及 40 轮取消压力验收（PR #152） | **Post-Alpha**：一般借入 frame port、`FnOnce` 挂起根精细区分、跨模块 `pub Suspend` 非标量 ABI |

### G9 · 标准库、资源图与 ZUI

- **发布门**：`standard-library` + `resource-graphs` · **规范**：`spec/pod-hash-collections.md`、`spec/owning-hash-collections.md`、`spec/numeric-text-and-buffered-io.md`、`spec/checked-resource-graph.md` · **总态**：✅ 已闭环（Alpha 标准库）

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G9.1 | 基础文本、数值格式与资源图 | ✅ 已闭环 | **Alpha 必选** | `std.utf8`、`std.string`（PR #143 补齐 `starts_with`/`ends_with`/`contains`/`trim_start`/`trim_end`/`trim`/`split`/`lines`/`replace_all`）、`std.text_edit`、`std.int`、`std.float`、`std.graph`，经文本搜索/CSV/JSON/图依赖分析器实测 | 完整 Unicode 排版（Post-Alpha） |
| G9.3a | 容器、哈希集合与迭代器 | ✅ 已闭环 | Alpha 必选 | `std.store`、`std.collections`、`std.iter`、`pod_hash_*`/`i64_hash_*`/`string_map`、`owning_map`/`owning_hash_map`/`owning_hash_set`，经 8 类日常应用与 OOM 注入联验 | 高阶集合算法与跨过程 `apart` 精度（Post-Alpha） |
| **G9.3b** | **系统 I/O、路径、CLI 参数与网络基础库** | ✅ 已闭环（PR #143/#144/#146） | **Alpha 必选** | ① `std.env`（`arg_count`/`arg`/`args` + `@main(argc, argv)` 桥接，PR #143）；② `std.fs`（`Metadata`/`metadata`/`is_dir`/`is_file`/`file_size`/`mkdir`/`mkdir_all`/`remove_dir`/`rename`/`read_dir`）+ `std.path`（`join`/`file_name`/`parent`/`extension`/`normalize`，PR #144）；③ `std.net` POSIX TCP Socket（`Ipv4Addr`/`TcpListener`/`TcpStream` + 1100 轮 fd 回收压测，PR #146）；④ `std.io`/`std.buffered_io`/`std.time` | TLS/UDP/非阻塞异步网络（Post-Alpha） |
| G9.2 | ZUI 软件核心库 | ✅ 已合入 | 非 Alpha 阻断 | 整数布局、RGBA 软件合成、IME preedit 提交/取消与失败保留普通库 | 见 `G9.4–G9.6` |
| G9.4–G9.6 | ZUI 窗口、GPU 渲染与应用层 | 🟠 部分实现 / ⚪ 未开始 | **非 Alpha 阻断** | `G9.4` 已有初步窗口实验 | `G9.4` 真实 OS 窗口/事件循环/OS IME；`G9.5` GPU 首帧与字体塑形；`G9.6` 实体/组件与确定性关闭合流 |

### G10 · 工程工作流、原生交付与发布验收

- **发布门**：`project-workflow` + `native-delivery` + `release-acceptance` · **规范**：`docs/guide/build.md`、`validation/language-alpha-profile.json`、`validation/product-gates.json` · **总态**：✅ Linux x86_64 & Windows x64 同提交双平台 Pre-release [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2) 已正式签发

| ID | 子功能 | 状态 | 里程碑 | 已完成（当前可用能力） | 待完成（剩余差距与边界） |
| --- | --- | --- | --- | --- | --- |
| G10.0 & G10.2–G10.3 | Linux x86_64 双后端、发布打包与空环境验证 | ✅ 已发布（[`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)） | Linux Alpha 必选 | Clang + LLVM 23.1.4 C API × O0/O2、1/4/8 并行链接、Fixed Projects `21/21`（`152/152 required` / `196 historical`, `44 archival`）、State/Store `16/128/56`、Roam `42/42` + `24/24`、同提交门禁自动发布 [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)（[`#45795233795`](https://github.com/zil-lang/zil/actions/runs/45795233795) & [`#45796281055`](https://github.com/zil-lang/zil/actions/runs/45796281055) 全绿，4 份 Linux 平台后缀资产） | 无（保持 Linux Alpha 回归零退化） |
| G10.1 | 项目工作流、分层 CI 与留证治理 | ✅ 已闭环 | Alpha 必选 | `zil check/build/run/test/lock`、常驻模式；清理 20 份过程 JSON、CI 提速至 `documentation` ~11s / `workspace` ~3–4m、新增 `tools/dev-check.py`、`docs/guide/supported-language.md` 12 项能力三分类核对表与 fail-closed `alpha-acceptance.yml` | 无 |
| G10.7 | 12+8 全门冻结验收与双平台 Alpha 签发 | ✅ 已签发（`v1.0.0-alpha.2`） | 双平台 Alpha 必选 | `validation/language-alpha-profile.json` 12+8 合同对齐；8 类日常应用双平台 16/16（含 OOM 注入）全通过；`main@4b1bbf8` 同提交三路工作流（[`#45795233795`](https://github.com/zil-lang/zil/actions/runs/45795233795) / [`#45796281055`](https://github.com/zil-lang/zil/actions/runs/45796281055) / [`#45796281265`](https://github.com/zil-lang/zil/actions/runs/45796281265)）全绿并签发 10 份无冲突资产 | 无 |
| **G10.4** | **Windows x64 原生支持（W1–W5 + 审核闭环）** | ✅ **已正式发布（[`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)）** | **P0 平台里程碑（已达成）** | **W1–W5 + 审核 3×P0 / 1×P1 已全部合入 `main@4b1bbf8` 并同提交发布**（PR #163–#173）：COFF/PE + 多单元去重 + MSVC x64 ABI/64 KiB `__chkstk`/Win32 `HeapAlloc` OOM + Win32 `SRWLOCK`/`_beginthreadex`/Fiber `Task`/`AsyncRegistration` + 7 个 Windows 标准库模块（全量 Unicode `*W`/`_wsopen_s`/`GetCommandLineW()` UTF-8 ↔ UTF-16LE + 严格 1:1 `WSAStartup`/`WSACleanup` 引用计数归零）+ 官方 LLVM 23.1.4 `LLVM-C.dll` 双后端 + 真机 [`windows-alpha-release.yml` #45796281265](https://github.com/zil-lang/zil/actions/runs/45796281265)（**12/12 + 8/8 含 OOM 注入 16/16** + 确定性 `zil-v1.0.0-alpha.2-windows-x86_64.zip` + 无源码/无 Rust 干净环境独立验证 + 6 份资产发布全绿） | 保持 Windows x64 双后端 CI 持续门禁（诚实前置：无需 Rust/Cargo，最终 PE 链接需系统 `clang.exe` + Windows SDK/MSVC UCRT 导入库） |
| G10.5 | 编译与运行性能突破专项（含磁盘占用与大项目并发编辑正式指标） | ✅ **P1–P4 达标合入**（Stage 2 演进项留作后续） | Post-Alpha 专项 | **PR #175–#178 (`main@e12475d`) 全面达成运行时、编译耗时、大项目多点并发编辑与磁盘占用指标**（对标 `rustc 1.100.0 -C incremental`，零削弱 `zil-check`）：O2 运行时效率几何均值 **`1.109`**（`min 0.927 >= 0.90`、`geo 1.109 >= 0.95`）；`zil-check` 前端占比 `23.1% <= 25%`；100/500/1000 模块 O0 & O2 共 45/45 场景全面快于 Rust（千模块冷编 `0.48×`、新增私有函数 `0.49×` 失效率 `1.6%`、公开接口改动 `0.45×` 失效率 `1.6%`、10%/30% 聚集并发私改 `0.48×/0.54×`、峰值 RSS 低 `1.7×–2.5×`）；**磁盘占用正式指标**：千模块首次构建总产物 `0.88 MB` vs Rust `20.67 MB`（小 **23.5×**），默认 256 MiB 有界 LRU `--object-cache-max-mb` 百轮超限淘汰零命中率损失且零编译退化 | 后续演进：Stage 2（去除 `body_structured.rs` 文本桥接直接降级）与前端 AST/类型检查跨轮增量缓存 |
| G10.6 | 终态产品门（`product-gates.json`） | ⚪ 未开始 | 终态发布 | `validation/product-gates.json` 合同已固定 | 零 safe UB、Rust 相对性能/编译门、可重复净突破、B0 与 ZUI 终态冻结独立复验 |

#### G10.4 明细：Windows x64 原生支持分阶段路线图（W1–W5 + 审核闭环，P0 ✅ 全部完成并发布）

> **诚实声明口径**：已完成 **W1–W5 及独立审核全部 P0/P1 整改**，并在 `main@4b1bbf8` 同提交跑通 Linux 与 Windows 12/12 基础能力 + 8/8 日常应用（Windows 16/16 含 OOM 注入）`Clang` + `LLVM-C.dll` 双后端验收、双平台无源码/无 Rust 干净环境独立验证并正式签发 [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2)（[`#45796281265`](https://github.com/zil-lang/zil/actions/runs/45796281265)）。前置依赖口径明确：无需 Rust/Cargo，最终原生 PE 链接需要系统 C 链接器（`clang.exe` + Windows SDK / MSVC UCRT 导入库）。

| 阶段 | 范围与核心交付 | 验收门槛（必须跑在真实 `windows-latest`） | 当前态 |
| --- | --- | --- | --- |
| **W1** | 目标管线与构建打通：`TargetProfile`/`WindowsLinkOptions` 全链路接入 `BodyBuildOptions`/`body_emit`/`body_build`；`x86_64-pc-windows-msvc` COFF/PE 发射与链接；剔除 Linux POSIX 声明；原生 `windows-latest` CI | `zil.exe` 原生构建 + `win64_pipeline_native`（O0/O2 执行、`OwnedDyn`、C 观察器 `Drop`、`ByteBuffer`/`Store`、`ErrorUnion`、`_errno`/UCRT `printf`、`SafeReject` 预代码生成拦截）+ `zil check/build/run/lock/test` 全绿 | ✅ **已合入**（[PR #163](https://github.com/zil-lang/zil/pull/163) / [#45756737871](https://github.com/zil-lang/zil/actions/runs/45756737871)） |
| **W2** | Windows x64 MSVC ABI 与核心运行时：多单元 COFF 去重（零 `LNK2005`）、4 寄存器 + 32 字节 shadow space、16 参栈溢出、聚合体按值/隐藏指针传返、`CCallback`、大栈帧 64 KiB `__chkstk` 探测、同步 `Registration`、5 序原子与 Win32 `HeapAlloc` OOM 零泄漏清理 | `win64_abi_and_runtime_native`（9 项真实 C 宿主机跨语言 ABI/OOM/多单元 COFF 矩阵）+ `SafeReject` 配对负例全绿 | ✅ **已合入**（[PR #164](https://github.com/zil-lang/zil/pull/164) / [#45765507517](https://github.com/zil-lang/zil/actions/runs/45765507517)） |
| **W3** | Windows 并发与异步运行时：Win32 Fiber（`ConvertThreadToFiber`/`CreateFiberEx(..., FIBER_FLAG_FLOAT_SWITCH=1)`/`SwitchToFiber`/`DeleteFiber`）承载 `Task`；UCRT `_beginthreadex` + `WaitForSingleObject`/`CloseHandle` `ThreadScope`；Win32 `SRWLOCK` `Mutex<T>` 与仿射 `Guard`；`AsyncRegistration` 五态 CAS 与晚通知排空 | `win64_concurrency_and_async_native`（20,000 次 `SRWLOCK` 争用、`Task` 跨线程迁移、`f64` 浮点保持、`PendingExit` 单次 Drop、嵌套子任务取消、40 轮压力与真实 Win32 后台线程 `AsyncRegistration`）全绿 | ✅ **已合入**（[PR #165](https://github.com/zil-lang/zil/pull/165) / [#45769026928](https://github.com/zil-lang/zil/actions/runs/45769026928)） |
| **W4 + P0 #1/#2** | 标准库平台抽象层与系统边界加固：保持 `std.io`/`std.fs`/`std.path`/`std.env`/`std.time`/`std.net`/`std.float` 公共 API 不变，Windows 全量采用 UTF-8 ↔ UTF-16LE + `_wsopen_s`/`*W`/`GetCommandLineW()`（零额外 DLL）、盘符/UNC 路径、栈上 416 字节 `WsaDataBuf` + 严格 1:1 `WSAStartup`/`WSACleanup` 生命周期与 `-lws2_32` | 真机 Unicode（中/日/Emoji 代理对）路径/环境/目录/参数往返 + 禁止 `*A`/窄字符符号断言 + 真机 C 探针证 `WSACleanup` 后 `WSANOTINITIALISED` 引用计数归零 + 8 类日常应用含 4 核心 OOM 注入 16/16 全绿 | ✅ **已闭环**（[PR #166](https://github.com/zil-lang/zil/pull/166) / [PR #167](https://github.com/zil-lang/zil/pull/167) / [PR #169](https://github.com/zil-lang/zil/pull/169) / [PR #170](https://github.com/zil-lang/zil/pull/170)） |
| **W5 + P0 #3** | Windows x64 双后端与同提交双平台正式发行闭环：官方 LLVM 23.1.4 `LLVM-C.dll`/`LLVM-C.lib` 双后端、12/12 + 8/8（16/16 含 OOM 注入）全门验收、确定性 `zil-v1.0.0-alpha.2-windows-x86_64.zip` 打包、无源码/无 Rust 干净环境独立安装验证与同提交 `v1.0.0-alpha.2` 双平台门禁发布 | `package-windows-x86_64`（7m45s，12/12 + 8/8 16/16 双后端全通过，`sha256: 995de2b5...`）+ `verify-clean-env-windows`（16s 空环境全通过）+ `publish-windows-release-assets`（18s 6 份无冲突资产发布）三作业全绿 | ✅ **已发布**（[PR #167](https://github.com/zil-lang/zil/pull/167)–[PR #173](https://github.com/zil-lang/zil/pull/173) / [`v1.0.0-alpha.2`](https://github.com/zil-lang/zil/releases/tag/v1.0.0-alpha.2) / [`#45796281265`](https://github.com/zil-lang/zil/actions/runs/45796281265)） |

#### G10.7 明细：8 类真实日常程序综合验收矩阵（`8/8` 已合入 `main`）

| # | 应用（Gate ID） | 源码目录与测试 | 覆盖功能域 | 当前态 |
| --- | --- | --- | --- | --- |
| 1 | **文本统计与文件搜索** (`text-stats-and-file-search`) | `examples/everyday-apps/text-stats-and-file-search` (`everyday_apps_core_native.rs`) | G1、G9、G10 | ✅ 已合入（[PR #148](https://github.com/zil-lang/zil/pull/148)） |
| 2 | **CSV 处理工具** (`csv-processor`) | `examples/everyday-apps/csv-processor` (`everyday_apps_core_native.rs`) | G1、G2、G9 | ✅ 已合入（[PR #148](https://github.com/zil-lang/zil/pull/148)） |
| 3 | **JSON 解析与序列化器** (`json-processor`) | `examples/everyday-apps/json-processor` (`everyday_apps_core_native.rs`) | G1、G3、G9、G10 | ✅ 已合入（[PR #148](https://github.com/zil-lang/zil/pull/148)） |
| 4 | **CLI Todo 应用** (`cli-todo-app`) | `examples/everyday-apps/cli-todo-app` (`everyday_apps_core_native.rs`) | G6（`Replace`/`Store`）、G9、G10 | ✅ 已合入（[PR #148](https://github.com/zil-lang/zil/pull/148)） |
| 5 | **HTTP 小服务与客户端** (`http-mini-service-and-client`) | `examples/everyday-apps/http-mini-service-and-client` (`everyday_apps_systems_native.rs`) | G7、G8、G9（TCP）、G5 | ✅ 已合入（[PR #149](https://github.com/zil-lang/zil/pull/149)） |
| 6 | **文件批处理工具** (`file-batch-processor`) | `examples/everyday-apps/file-batch-processor` (`everyday_apps_systems_native.rs`) | G9（目录/路径/重命名）、G8、G3 | ✅ 已合入（[PR #149](https://github.com/zil-lang/zil/pull/149)） |
| 7 | **图依赖分析器** (`graph-dependency-analyzer`) | `examples/everyday-apps/graph-dependency-analyzer` (`everyday_apps_systems_native.rs`) | G9（`std.graph`）、G2 | ✅ 已合入（[PR #149](https://github.com/zil-lang/zil/pull/149)） |
| 8 | **异步任务调度器** (`async-task-scheduler`) | `examples/everyday-apps/async-task-scheduler` (`everyday_app_async_scheduler_native.rs`) | G8、G7、G6（`Task`/`Cancel`）、G5 | ✅ 已合入（[PR #152](https://github.com/zil-lang/zil/pull/152)） |

---

## 3. 看板治理与验收红线

1. **单一真相与防退化**：子项通过不自动关闭父能力；安全边界缺陷永远 P0 阻断；所有改动保持 G6.2 `27/27`、Fixed Projects `21/21`、State/Store `16/128/56`、Roam `42/42 + 24/24` 零退化。
2. **活证据优先**：日常 PR 以 Git SHA + 可执行测试 + 绿灯 CI 证明正确性，不向 `validation/` 追加过程 JSON 留证；静态验收收据仅在冻结发布候选或里程碑签发时生成一份。
3. **反虚高计量与独立 Verify**：全仓 `tests/**/*.zil` `zil check --json` `status == "Success"` 计数不是通过率；`zil-check` 必须独立核验 Source 与 Raw/Wire 有效证书并拒绝伪造证书。
4. **原地维护**：PR 合入或状态变化时仅原地更新对应单元格，不在 `goal.md` 堆积流水账。
