# ZIL 2.0 Refactor — Stage 0 Audit, Mapping & Baseline

- **Audit Base Commit (`main`)**: `c8e7462523464474c841ca425e4062e4efcb9357` (`c8e7462`)
- **Authoritative Spec Commit (`research/formal-verification`, read-only)**: `9ce91a95ee67b9ce1cb2d12e327da2c83a2c46c6`
  - `formal/ownership/v0.14/zil_scope.md`: `sha256 = e3b13fbc03d3466a68d27c0cb2f5655a54b0fc3d82ae385b4b19761d513a2edf`
  - `formal/async/v0.10/zil_async.md`: `sha256 = b0ed00fcc51782c7480e79da99edf987952bfe909f1b468e6b4478ea51f14c9f`
  - `formal/ownership/v0.9/zil-check.md` + `v0.8`/`v0.9` cases, simulation, and Lean models
- **Repository `.zil` Corpus**: 2,239 files (`tests/`: 1,385, `examples/`: 536, `conformance/`: 93, `tools/`: 88, `crates/`: 40, `validation/`: 36, `lib/`: 35, `benches/`: 26)

---

## 1. Baseline Metrics (`main @ c8e7462` & Last Green `main @ db7d5a2`)

### 1.1 Pre-Existing CI Regression on `main @ c8e7462` (from `3a66763`)
Commit `3a66763` (merged directly onto `main`) introduced two regressions verified both locally and on GitHub Actions run `#47628278369`:
1. **`zil-llvm-api` structured IR parser failure**: `crates/zil-backend-llvm/src/body_emit.rs` emitted `ptr nocapture %h` on `@__zil_bytes_grow`, which `zil-llvm-api` (`model.rs`/`preflight.rs`) does not recognize as a parameter attribute (`expected ',', found 'nocapture %h, i64 %cap)'`), failing `workspace` (LLVM-API) tests across `zil-cli` and `zil-driver`.
2. **O2 OOM/zero-leak test failures (3 tests on Clang reference & LLVM-API)**: Removing `nobuiltin` on `@calloc`/`@realloc`/`@free` in `body_emit.rs` allowed LLVM O2 to elide dead allocation pairs, bypassing `LD_PRELOAD` `calloc` OOM hooks in:
   - `owned_dyn_vtable_dispatch_drop_oom_cleanup_and_multi_unit_execution`
   - `l3_task_create_and_owned_oom_cleanup_native`
   - `u6_owned_dyn_by_value_self_zero_leak_and_drop_native`

**Action**: PR `R0` fixes both regressions first so `main` CI (`repository-docs.yml`, `verify-main.yml`, `windows-native.yml`, `research-llvm.yml`) is 100% green before Stage 1 lands.

### 1.2 Test Counts (Local Clang Reference on `c8e7462`)
- `tools/dev-check.py --fast`: **PASS** (`check-conformance.py`: 93 cases, 377/377 checks; `update-indexes.py --check`: 26 rules, 143 diagnostics, 30 normative files; `check-architecture.mjs`: 15 crates, 41 edges).
- Workspace (`--no-default-features`, excluding `zil-llvm-api`): **98 test targets, 585 tests** (`582 passed, 3 failed` — the 3 O2 OOM/zero-leak tests above).
- `zil-llvm-api` (`--no-default-features`): **10 test targets, 52 tests** (`52 passed, 0 failed`).
- **Combined baseline test count**: **637 tests** (`634 passed` + `3 pre-existing failures from 3a66763`).

### 1.3 Performance Baseline vs Rust (`rustc 1.100.0`, Cloud 4-vCPU CI `#46212093682` @ `db7d5a2`)
- **Product Gate O2 Compute Runtime** (`T_Rust / T_ZIL`): `min = 0.927` (`>= 0.90`), `geomean = 1.109` (`>= 0.95`).
- **Experiment G (500-mod 4-layer DAG, O2)**: Cold `155.5 / 152.7ms` vs `rustc 562.2ms` (`0.27–0.28x`), single edit `51.9–76.4ms` vs `449.5–507.1ms`, 10% edit `130.0ms` vs `494.6ms`, Peak RSS `72.4 MiB` vs `231.9 MiB`.
- **Experiment I (5,000-mod DAG, O0)**: Cold `744.9ms` vs `rustc 1,563.5ms` (`0.48x`), warm `156.7ms` vs `732.3ms`, RSS `378.1 MiB` vs `397.6 MiB`.
- **Experiment J (80-mod complex mixed semantics, O2)**: Cold `261.4ms` vs `491.0ms` (`0.53x`), Runtime (25k iters) `72.25ms` vs `30.91ms` (`0.428x`, allocation elision headroom).
- **Experiment K (400-mod 4-crate workspace, O2)**: `zil check` cold `28.8ms` vs `cargo check 166.4ms` (`0.17x`); `zil build` cold `131.3ms` vs `cargo build 365.5ms` (`0.36x`).

---

## 2. Section 5 Legacy Concepts — Complete "Old -> New / Reuse / Delete" Mapping

| Legacy Mechanism | Repo Census (`c8e7462`) | Exact Compiler Definition / Key Sites | Target 2.0 Replacement | Disposition |
|---|---|---|---|---|
| `Desc`, `Ref<R>`, `.destroy()` | `Desc`: 83 files / 420 matches; `Ref<`: 5 files / 13 matches (parser test + docs); `.destroy()`: 2 files / 8 matches (docs) | `zil-ir/src/body/{ty.rs:119, place.rs:72, inst.rs:141, opspec.rs, wire.rs}`; `zil-typeck/src/{ty.rs, items.rs:5476, infer.rs, build.rs, drop_elab.rs}`; `zil-semantics/src/{loans.rs:25, borrow.rs, protocol.rs, transfer.rs}`; `zil-check/src/{structural.rs:28, state_protocol/*, ct_original/*}`; `zil-backend-llvm/src/body_emit.rs`; `zil-interp/src/machine.rs` | `T@p` (`ScopePtr`), `T^` (`Ref`), normal `Drop` | **Delete** `Desc`/`Rvalue::Describe`/`LoanKind::Desc`; **Reuse** projection/loan/drop infrastructure |
| `Managed`, `give`, `give self` | `Managed`: 149 files / 705 matches; `give`: 757 files / 2,782 matches | `zil-syntax/src/{ast.rs:69,693, parser/{mod.rs:339, items.rs:206,401,609, expr.rs:240}}`; `zil-ir/src/body/{ty.rs:117, place.rs:71, inst.rs:278}`; `zil-typeck/src/{ty.rs, items.rs:3502,5395, infer.rs:3825, build.rs, drop_elab.rs, diag.rs:38}`; `zil-semantics`, `zil-check`, `zil-backend-llvm`, `zil-interp` | Owned value `T`, implicit move; consuming receiver `self` | Keep `give` temporarily in Stage 1; **Delete** completely in Stage 3 |
| `resource`, `package`, `manages`, `decompose`, `route` | `resource`: 796 files / 1,214; `package`: 725 files / 1,447; `manages`: 646 files / 1,286; `decompose`: 2 files / 3 (doc/comment); `route`: 28 files / 71 (examples/docs) | `zil-syntax/src/{ast.rs:192,213,244, parser/items.rs:218,324,348}`; `zil-ir/src/body/ty.rs:149-158`; `zil-typeck/src/{items,infer,build,incremental}.rs`; `zil-semantics`, `zil-check`, `zil-backend-llvm`, `zil-interp` | `struct` + `Drop`; mandatory completion via `Linear`; grouped destruction via `struct @S` | **Delete** `Resource`/`Package`/`manages` in Stage 3 |
| `<life`, `'a`, `LIFEIDENT` | `<life`: 476 files / 1,688 matches | `zil-syntax/src/{token.rs:29, lexer.rs:280, ast.rs:84,99,115,146,183, parser/{mod.rs:336, types.rs}}`; `zil-typeck/src/{items.rs:5444,5914, incremental.rs}`; `zil-check/src/{scc.rs, ct_original/*, fidelity/*}` | `<@a>`, `T^a`, `for<@a>` (`ScopeParam`, `Ref{source}`) | **Delete** `TokenKind::Lifetime` & `life` in Stage 1; **Reuse** `Region` IR machinery renamed to scope/source |
| `contract {`, `effects(` | `contract {`: 341 files / 1,043; `effects(`: 163 files / 632 | `zil-syntax/src/{ast.rs:53,293-306, parser/items.rs:560-635}`; `zil-ir/src/body/inst.rs:665-725` (`StateContractClause`); `zil-typeck/src/items.rs:3149-3400`; `zil-check/src/{contracts.rs, state_protocol/*, suspend.rs}` | `with @p{...}`, `with self{...}`, `with sync`; single effect "may suspend" | Parse `with ...` (`Contract`) in Stage 1; implement full checking in Stage 2; **Delete** legacy `contract {`/`effects(` in Stage 3 |
| `with x = expr { ... }` | 0 `.zil` files; 6 Rust files (`zil-syntax`, `zil-typeck`, `zil-check`) + `_zil_design.md` | `zil-syntax/src/{ast.rs:362, parser/stmt.rs:324}`; `zil-typeck/src/{infer.rs:1947,11313, incremental.rs:1292}`; `zil-check/src/{ct_original/statements.rs:271, fidelity/mod.rs:571}` | Plain lexical block `{ let x = expr; ... }` | **Delete in Stage 1** (frees `with` for contracts) |
| `OwnedStore`, `store_at`, `ByteBuffer`/`bytes_*`, `Address<` | `OwnedStore`: 29 files / 137; `store_at`: 207 files / 475; `ByteBuffer`/`bytes_*`: 441 files / 3,283; `Address<`: 8 files / 34 | `zil-ir/src/body/{ty.rs:78-79, inst.rs:234-252}`; `zil-typeck/src/{items.rs:5209, infer.rs:6681}`; `zil-semantics`, `zil-check`, `zil-backend-llvm`, `zil-interp`, `lib/std/*.zil` | `Vec<T>`, `Pool<T>`, `Vec<u8>`, index borrow `v[i]^`/`v[i]~`; `T^`/`T~` or `T^&`/`T~&` | **Migrate stdlib & delete** in Stage 3 |
| `OwnedDyn<dyn Tr>`, `owned_dyn`, `&dyn`/`&mut dyn` | `OwnedDyn`: 75 files / 303; `owned_dyn`: 44 files / 131; `&dyn`/`&mut dyn`: 40 files / 87 | `zil-syntax/src/{ast.rs:140, parser/types.rs:145}`; `zil-ir/src/body/{ty.rs:133-142, place.rs:73, inst.rs:280,823}`; `zil-typeck/src/{items.rs:5243, infer.rs:6164}`; `zil-check/src/{structural.rs:59, fidelity/mod.rs:53}` | `Box<dyn Tr>`; `dyn Tr^`, `dyn Tr~` | Syntax `dyn Tr^`/`dyn Tr~` in Stage 1; **Delete** `OwnedDyn`/`owned_dyn` in Stage 3 |
| String literal `&[u8]` | All `.zil` string usages | `zil-typeck/src/infer.rs:2655`; `zil-ir/src/body/{inst.rs:176, opspec.rs:738}`; `zil-backend-llvm/src/body_emit.rs:2702` | `[u8]^` with static source | Syntax `[u8]^` in Stage 1 (same IR `Ref { Static, Shared, Slice(U8) }`) |
| Reserved traits (`Transfer`/`Share` vs `Send`/`Sync`, `Value`, `SyncDrop`, `StoreElement`) | 149 files / 808 matches | `zil-typeck/src/{items.rs:59,2067,3842, infer.rs:8107}`; `zil-ir/src/body/opspec.rs:2381`; `spec/reserved-module-trait-names.md` | Unify to `Send`, `Share`; add `Linear`, `StableAddr`, `SyncOnly`; delete `Value`, `SyncDrop`, `StoreElement`, `Sync`, `Transfer` | Unify `Send`/`Share` + register new traits in Stage 1; enforce `Linear`/`StableAddr` in Stage 2; delete legacy traits in Stage 3; enforce `SyncOnly` in Stage 4 |
| `task_poll`, `task_yield`, `Registration`, Win32 Fiber / POSIX ucontext Task, `ThreadScope` | `task_poll`: 105 / 216; `task_yield`: 149 / 314; `Registration`: 32 / 92; `ThreadScope`: 15 / 47 | `zil-ir/src/body/{ty.rs:82-84, inst.rs:261-286}`; `zil-typeck/src/{items.rs:5310, infer.rs:6733}`; `zil-semantics/src/protocol.rs`; `zil-check/src/{suspend.rs, contracts.rs, provenance.rs, state_protocol/*}`; `zil-backend-llvm/src/body_emit.rs` (Fibers/ucontext) | Stackless uncolored async: `go`, `select`, `sync`, `with sync`, stdlib primitives | **Replace & delete** in Stage 4 |
| `error_ok`/`error_err`, `E!T` | `error_ok`/`error_err`: 4 files / 10 matches; `E!T` throughout | `zil-syntax/src/parser/types.rs:58`; `zil-typeck/src/infer.rs` | `T!E` (ok-first), implicit injection, `.ok(v)` / `.err(e)` | **Switch & delete** in Stage 1 |
| `syntax use` / `alias! { ... }` | 15 files / 25 matches | `zil-syntax/src/parser/{items.rs:51, expr.rs:511}`; `zil-typeck/src/{items.rs:1466, infer.rs:3032}` | `#name { ... }` (`SyntaxExt`) | **Switch & delete** in Stage 1 |
| `_zil_design.md` §1.2 | `_zil_design.md` | `_zil_design.md` + `spec/` | Rewrite to "值、域与借用"; merge `spec/syntax.md` (S1), `spec/scope.md` (S2), `spec/async.md` (S4); upgrade to `ZIL-LANG-2.0` (S5) | Incremental per-stage updates |

---

## 3. Reusable Analysis Logic Plan

| Existing Module | Reusable Core | Action |
|---|---|---|
| `zil-semantics/src/{loans.rs, state.rs, borrow.rs, paths.rs, transfer.rs, lib.rs}` | `BitSet`, `Carries` (sparse per-field loan tracking), `Liveness`, `LoanTable`, `MovePaths`, `InitState`, `MustFacts`, `compute_return_summaries`, `Kernel` | **Rename & Reuse**: remove `Desc`/`Managed`/`OwnedStore`/`ByteBuffer` special cases; extend with `(scope, type, field_path)` accesses, disjointness facts (`a != b`, `i != j`), flow-sensitive scope identity $\rho$, merge-block lanes, and linear exit accounting |
| `zil-solve` + `zil-check/src/{certificate.rs, scc.rs, structural.rs, fidelity/mod.rs}` | Independent solver/checker split, SCC reverse-topo checking, `VerifiedModule` admission token, `check_fidelity`, `CertificateCache` | **Reuse directly**: extend certificate & fidelity checks for Stage 1–4 nodes; keep zero-trust verification |
| `zil-semantics/src/protocol.rs` & `zil-check/src/state_protocol/` | `AliasEnv`, `RefinementEnv`, `HandleProtocolSlot` lattice utilities | **Extract & Rename** reusable alias/refinement facts for disjointness & `Pool`/linear state; **Delete** legacy `StateContractClause` / `Task` / `Registration` / `OwnedStore` protocol rules |
| `zil-typeck/src/drop_elab.rs` & `zil-ir/src/body/inst.rs` | CFG init fixpoint, partial-move drop flags, `ScopeEnter`/`ScopeExit`/`RegisterDefer` | **Reuse & Extend** for scope cleanup ordering (stage > borrow-dep > reverse init), merge-block rollback, `Linear::abandon`, and `for` auto-`close` |
| `zil-ir/src/body/opspec.rs` & `zil-check/src/suspend.rs` | `EffectSet` bitset + SCC fixed-point effect propagation | **Reuse Framework** for ZIL 2.0 "may suspend" effect inference & `with sync` / `sync { ... }` verification |
| `zil-base` & `zil-typeck/src/diag.rs` | Fail-closed `ResultCategory`, `Diagnostic`, `Limits`, `#![deny(clippy::wildcard_enum_match_arm)]` | **Reuse Directly**; ensure diagnostics describe named node semantics and print surface forms via `zil-syntax` table |
| `zil-typeck/src/incremental.rs`, `zil-ir/src/body/wire.rs`, `zil-driver/src/semantic_cache.rs`, `zil-db` | Export signature hashing, iterative Tarjan SCC dep graph, transactional IR/cert remapping, SHA-256 caches | **Reuse & Evolve** into Stage 2 cross-package effective signatures & compatibility checking; bump `WIRE_VERSION` & `SEMANTIC_CACHE_ABI_VERSION` |
| `zil-check/src/ct_original/` | Legacy AST-level CT verifier | **Retire / Replace** with `zil-interp` + verified Body IR as legacy concepts exit |

---

## 4. Feature-Chain Task Decomposition & Completion Criteria

| ID | Stage | Branch / Feature Chain | Scope & Spec Clauses | Completion & Negative-Test Criteria |
|---|---|---|---|---|
| `R0` | 0.5 | `fix/baseline-ci-llvm-api` | Fix `3a66763` CI breaks: `zil-llvm-api` param attribute (`NoCapture` + `NoAlias` foundation) & `nobuiltin` on `calloc`/`realloc`/`free` in `body_emit.rs` | `dev-check.py --full` + all remote CI (`verify-main`, `windows-native`, `research-llvm`) 100% green |
| `R1A` | 1 | `feat/named-ast-syntax-table` | Single `syntax_table` in `zil-syntax`; named AST nodes (`zil_scope §2.5`, `zil_async §2`); canonical AST printer; delete `with x =`; operator-literal arch guard in `tools/check-architecture.mjs`; parser-based `zil fix` engine (1.5 AST -> 2.0 source) | Round-trip tests pass; arch guard fails on operator literals outside `zil-syntax`; `zil fix` unit-tested on all syntactic categories; zero CI regressions |
| `R1B` | 1 | `feat/zil2-surface-syntax-and-chaining` | Atomic syntax cutover to ZIL 2.0 (`§2`, `§4.4`); full end-to-end semantics + Clang/LLVM-API O0/O2 codegen for `T!E` (ok-first + `.ok`/`.err` + implicit injection), `!`/`?.`/`?[`/`??`/`??=`, raw pointers `T^&`/`T~&`/`.^&`/`.~&`/`unsafe` deref & FFI, `Send`/`Share`/`Linear`/`StableAddr`/`SyncOnly`, `#name { ... }`; run `zil fix` across all 2,239 `.zil` files, Rust tests, docs & examples; delete 1.5 syntax (keep old-spelling migration errors); merge `spec/syntax.md` + update `_zil_design.md` & `supported-language.md` | Pre/post-migration Body IR equivalence verified; parse→print→parse round-trip on full `.zil` corpus; zero legacy syntax remnants; all `§12` chaining & raw-pointer cases (positive dual-backend native + nearest negative); `dev-check --full` & remote CI green |
| `R2A` | 2 | `feat/scope-safety-law-and-summaries` | `zil-check.md` B1–B2: CFG & liveness, normalized place paths, safety law, disjointness (`a != b`, `i != j`, distinct fields), intra-package SCC field-level summaries, `with @p`/`with self` contracts, `StableAddr` sibling field borrows, `swap`/`replace`/`take`, `T^ -> T` auto-copy & `T -> T?` lift | Positive dual-backend native + nearest negatives + forged certificate rejection for every B1–B2 row in `zil-check.md` |
| `R2B` | 2 | `feat/scope-identity-placement-compact` | `zil_scope §3, §5, §6.2, §7, §8.1, §8.3`: flow-sensitive scope identity $\rho$, `x@p`/`try_place`, `struct @S`, compact scopes `: u32/: u16`, `<@s>`, §6.2 elided `@` rules, segmented bump arena + frame slots + compact-offset codegen, `Pool<T>` & `Key<@p>` | Positive dual-backend native + nearest negatives for identity move/rebind, loop-iteration escape, compact alignment/bounds, `Pool` stale key & borrow-during-remove |
| `R2C` | 2 | `feat/scope-merge-linear-threads` | `zil-check.md` B3.1–B3.3 (`zil_scope §5.1, §8.2, §9`): merge blocks `@g { ... }` (staging/commit/rollback/sub-lanes), `Linear` + `?Linear` + `abandon` + `for` `close`, cross-thread `Send`/`Share` & `impl !Send`/`impl !Share` | Positive dual-backend native + nearest negatives for merge escape/rollback, linear leak/normal-vs-failure exit/custom `abandon`, cross-thread `Cell`/`Share`/`Send` |
| `R2D` | 2 | `feat/scope-cross-pkg-tbaa-conformance` | `zil-check.md` B3.4 (`zil_scope §7.3, §11.1, §12`): cross-package effective signatures & compatibility, `_` visibility partition, §11.1 TBAA & sound `noalias` (including audit of v0.14 README's 2 open review items), full §12 & formal v0.9 conformance suite, merge `spec/scope.md` | All §12 & formal cases pass (dual-backend native + negatives + forged cert); `check-conformance.py` & `update-indexes.py` green |
| `R3A` | 3 | `feat/stdlib-and-apps-zil2-migration` | Rewrite `lib/std/` (`Vec<T>`, `Pool<T>`, `Vec<u8>`, `String`, `HashMap`/`HashSet`, `graph`, `io`, `fs`, `net`, `iter`, `env`, `path`, `time`, `windows/*`), all 8 everyday apps, examples & tests to ZIL 2.0 ownership/scope model | All stdlib & 8 everyday apps pass dual-backend O0/O2 native tests |
| `R3B` | 3 | `refactor/retire-legacy-ownership` | Rename/wire reused analysis logic; delete `Desc`, `Managed`, `give`/`Give`, `resource`, `package`, `manages`, `contract {`, `effects(`, `OwnedStore`/`store_*`, `ByteBuffer`/`bytes_*`, `OwnedDyn`/`owned_dyn`, `Transfer`/`Sync`/`Value`/`SyncDrop`/`StoreElement`; rewrite `_zil_design.md` §1.2 | Zero references to retired legacy concepts (proven by automated script); performance vs Rust baseline non-regressing |
| `R4A` | 4 | `feat/stackless-async-host` | `zil_async v0.10 §1–§9, §10.1–§10.2, §10.5, §11–§12`: SCC may-suspend inference & effective sig, direct vs resumable stackless ABI, stable frames, `go`/`go@s`/`select`/`sync`/`with sync`, `SyncOnly`, auto-pinning, task-scope exit wait/cancel/panic, quiescence, `for` auto-`close`, stdlib async primitives; delete legacy `task_poll`/`task_yield`/`Registration`/Fiber/ucontext/`ThreadScope`; merge `spec/async.md` | Async apps + cancel/lost-wakeup/quiescence fault injection pass on Linux & Windows dual backends; zero references to old async |
| `R4B` | 4 | `feat/async-capacity-baremetal` | `zil_async v0.10 §4.5–§4.6, §10.3–§10.4`: `task.try_reserve(f)` / `start(args)`, bounded task groups & capacity return, bare-metal / zero-heap / fallible-capacity verification & RAM reporting, zero host-path overhead (§10.2) | All §12 capacity/reservation/bare-metal cases pass; host-path codegen & perf unchanged |
| `R5` | 5 | `release/zil-lang-2.0-alpha` | Full Rust comparison benchmarks, all everyday apps on Linux & Windows, `validation/product-gates.json` verification, upgrade `_zil_design.md` to `ZIL-LANG-2.0` & docs guides | All `validation/product-gates.json` gates pass; `2.0-alpha` ready |

---

## 5. Open Specification Review Items (Tracked from v0.14 README)

1. **Generic optional-chain flattening vs §5.1 exit-category classification**: When generic `T` is itself instantiated with a fallible type (`U?` or `U!E`), verify how chain flattening interacts with compile-time known failure exit (`Linear::abandon`) vs unknown variant (normal exit). To be verified & reported during `R1B` / `R2C`–`R2D`.
2. **Raw pointer `T~&` coerced from `T~` vs §11.1 `noalias`**: When `T~` auto-coerces to `T~&` and the original `T~` borrow ends while `T~&` remains used, verify soundness of `noalias` emission under LLVM pointer provenance rules. To be verified conservatively (omit `noalias` whenever raw pointer escapes or cannot be proven) & reported during `R2D`.
