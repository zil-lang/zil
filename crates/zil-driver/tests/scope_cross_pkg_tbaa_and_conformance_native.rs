//! Dual-backend native acceptance and conformance tests for:
//! - Cross-package `with self{...}` / `_` visibility boundaries (`zil_scope.md §7.3–§7.4, §12 L518–L519, L551`)
//! - Effective module signatures and compatibility rules (`§7.4, §12 L520–L521, L528–L529, L531`)
//! - `Drop` `with @p^` full-cleanup contract verification (`§12 L530`)
//! - Result-only scope parameters and scope aliasing (`§6.1–§6.3, §12 L522–L526`)
//! - Struct-path TBAA and conservative `noalias` LLVM codegen (`§11.1`, v0.14 review items #1–#2)
//! - Core formal ownership conformance cases (`§12 L503–L509, L552`)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use zil_base::{FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization,
    ProjectManifest, Stage,
};
use zil_typeck::{
    EffectiveModuleSignature, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
    extract_effective_signature,
};

fn extract_sig_from_source(name: &str, src: &str) -> EffectiveModuleSignature {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), name, src);
    let parsed = zil_syntax::parse(&unit);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse {name}: {:?}",
        parsed.diagnostics
    );
    let inputs = [ModuleInput {
        path: name.to_owned(),
        ast: &parsed.module,
        resolved_imports: None,
    }];
    extract_effective_signature(&inputs, 0, src).unwrap_or_else(|d| panic!("extract {name}: {d:?}"))
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-scope-xpkg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn emit_and_check_structured_ir(label: &str, src: &str) -> String {
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
    let ir = zil_backend_llvm::emit_verified_body(&verified, true)
        .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
    zil_backend_llvm::build_structured_module(
        &ir,
        &zil_base::TargetProfile::host_llvm().triple,
        "test-fp",
    )
    .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    ir
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let _ = emit_and_check_structured_ir(label, src);

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} failed at Parse instead of semantic/verify phase: {:?}",
        report.diagnostics
    );
    if let Some(needle) = expected_needle {
        let joined = report
            .diagnostics
            .iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains(needle),
            "expected diagnostic containing '{needle}' for {label}, got:\n{joined}"
        );
    }
}

// ============================================================================
// 1. Cross-package Zil.toml [dependencies] + receiver field contracts (§12 L518–L519)
// ============================================================================

#[test]
fn cross_package_exported_with_self_contract_allows_sibling_borrow_dual_native() {
    let dir = temp_dir("xpkg_with_self_ok");
    let dep_dir = dir.join("dep");
    let app_dir = dir.join("app");
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::create_dir_all(&app_dir).unwrap();

    std::fs::write(dep_dir.join("Zil.toml"), "[package]\nroot = \"lib.zil\"\n").unwrap();
    std::fs::write(
        dep_dir.join("lib.zil"),
        r#"
pub struct Metrics {
    pub items: i64,
    pub stats: i64,
    hidden: i64,
}

impl Metrics {
    pub fn new(items: i64, stats: i64) -> Metrics {
        return Metrics { items: items, stats: stats, hidden: 5 };
    }

    pub fn bump_stats(self: Self~) with self{stats~, _^} {
        self.stats = self.stats + self.hidden;
    }
}
"#,
    )
    .unwrap();

    std::fs::write(
        app_dir.join("Zil.toml"),
        "[package]\nroot = \"main.zil\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    )
    .unwrap();
    std::fs::write(
        app_dir.join("main.zil"),
        r#"
import dep;

fn main() -> i32 {
    var m: dep.Metrics = dep.Metrics.new(30, 7);
    let r: i64^ = m.items^;
    m.bump_stats();
    return i32(r.* + m.stats);
}
"#,
    )
    .unwrap();

    let manifest = Arc::new(
        ProjectManifest::open(&app_dir.join("Zil.toml"), &Default::default())
            .expect("open project manifest"),
    );
    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!("app_{cfg_label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        };
        let report = session.compile_path(&manifest.entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "cross-package build failed ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .expect("run cross-package binary");
        assert_eq!(status.code(), Some(42), "unexpected exit ({cfg_label})");
    }
}

#[test]
fn cross_package_unannotated_exported_method_rejects_sibling_borrow() {
    let dir = temp_dir("xpkg_with_self_reject");
    let dep_dir = dir.join("dep");
    let app_dir = dir.join("app");
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::create_dir_all(&app_dir).unwrap();

    std::fs::write(dep_dir.join("Zil.toml"), "[package]\nroot = \"lib.zil\"\n").unwrap();
    std::fs::write(
        dep_dir.join("lib.zil"),
        r#"
pub struct Metrics {
    pub items: i64,
    pub stats: i64,
}

impl Metrics {
    pub fn new(items: i64, stats: i64) -> Metrics {
        return Metrics { items: items, stats: stats };
    }

    // Exported without `with self{...}` -> treated as touching whole `self` (§12 L518).
    pub fn bump_stats(self: Self~) {
        self.stats = self.stats + 1;
    }
}
"#,
    )
    .unwrap();

    std::fs::write(
        app_dir.join("Zil.toml"),
        "[package]\nroot = \"main.zil\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    )
    .unwrap();
    std::fs::write(
        app_dir.join("main.zil"),
        r#"
import dep;

fn main() -> i32 {
    var m: dep.Metrics = dep.Metrics.new(30, 7);
    let r: i64^ = m.items^;
    m.bump_stats();
    return i32(r.* + m.stats);
}
"#,
    )
    .unwrap();

    let manifest = Arc::new(
        ProjectManifest::open(&app_dir.join("Zil.toml"), &Default::default())
            .expect("open project manifest"),
    );
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &manifest.entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            project: Some(Arc::clone(&manifest)),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "unannotated pub method across packages must reject sibling field borrow: {:?}",
        report.diagnostics
    );
}

// ============================================================================
// 2. Effective Module Signature & Compatibility Rules (§12 L520–L521, L528–L529, L531)
// ============================================================================

#[test]
fn effective_signature_compat_preserves_body_edits_and_flags_breaking_changes() {
    // §12 L520: private body edit & private non-Cell field edit keep fingerprint identical.
    let v1 = r#"
pub struct Config {
    pub count: i64,
    internal_tag: i32,
}
pub fn bump(c: Config~) -> i64 {
    c.count = c.count + 1;
    return c.count;
}
"#;
    let v2_compat = r#"
pub struct Config {
    pub count: i64,
    renamed_private: i64,
}
pub fn bump(c: Config~) -> i64 {
    c.count = c.count + 2;
    return c.count + c.renamed_private;
}
"#;
    let sig1 = extract_sig_from_source("config", v1);
    let sig2 = extract_sig_from_source("config", v2_compat);
    assert_eq!(
        sig1.fingerprint(),
        sig2.fingerprint(),
        "private body and capability-preserving private field edits must keep effective fingerprint stable (§12 L520)"
    );
    assert!(
        check_effective_sig_compat(&sig1, &sig2).is_empty(),
        "compatible edit must report zero breaks"
    );

    // §12 L521: replacing private `n: i32` with `Cell<i32>` loses `Share`.
    let v3_cell = r#"
pub struct Config {
    pub count: i64,
    internal_tag: Cell<i32>,
}
pub fn bump(c: Config~) -> i64 {
    return c.count;
}
"#;
    let sig3 = extract_sig_from_source("config", v3_cell);
    assert_ne!(sig1.fingerprint(), sig3.fingerprint());
    let breaks3 = check_effective_sig_compat(&sig1, &sig3);
    assert!(
        breaks3.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::LostCapability { item, capability }
            if item == "Config" && *capability == "Share"
        )),
        "expected LostCapability(Share) when private field becomes Cell<i32>, got: {breaks3:?}"
    );

    // §12 L528–L529: private field borrowing a public field changes target or mode (`^` -> `~`).
    let sib_v1 = r#"
pub struct @Slot {
    pub v: i64,
}
pub struct Doc {
    pub a: Slot,
    pub b: Slot,
    view: Slot^a,
}
"#;
    let sib_v2_target = r#"
pub struct @Slot {
    pub v: i64,
}
pub struct Doc {
    pub a: Slot,
    pub b: Slot,
    view: Slot^b,
}
"#;
    let sib_v3_mode = r#"
pub struct @Slot {
    pub v: i64,
}
pub struct Doc {
    pub a: Slot,
    pub b: Slot,
    view: Slot~a,
}
"#;
    let s1 = extract_sig_from_source("doc", sib_v1);
    let s2 = extract_sig_from_source("doc", sib_v2_target);
    let s3 = extract_sig_from_source("doc", sib_v3_mode);
    let b_target = check_effective_sig_compat(&s1, &s2);
    assert!(
        b_target
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::ChangedPrivateBorrowOfPublic { .. })),
        "expected ChangedPrivateBorrowOfPublic for ^a -> ^b (§12 L528), got: {b_target:?}"
    );
    let b_mode = check_effective_sig_compat(&s1, &s3);
    assert!(
        b_mode
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::ChangedPrivateBorrowOfPublic { .. })),
        "expected ChangedPrivateBorrowOfPublic for ^a -> ~a (§12 L529), got: {b_mode:?}"
    );

    // §12 L531: narrowing a callback parameter's `with` upper bound in an exported fn.
    let cb_v1 = r#"
pub fn run<@p>(f: fn() -> () with @p~) {
    f();
}
"#;
    let cb_v2_narrow = r#"
pub fn run<@p>(f: fn() -> () with @p^) {
    f();
}
"#;
    let c1 = extract_sig_from_source("cb", cb_v1);
    let c2 = extract_sig_from_source("cb", cb_v2_narrow);
    let b_cb = check_effective_sig_compat(&c1, &c2);
    assert!(
        b_cb.iter()
            .any(|b| matches!(b, EffectiveSigBreak::NarrowedCallbackUpperBound { .. })),
        "expected NarrowedCallbackUpperBound (§12 L531), got: {b_cb:?}"
    );
}

// ============================================================================
// 3. `Drop` `with @p^` Full-Cleanup Contract Verification (§12 L530)
// ============================================================================

#[test]
fn drop_with_read_only_scope_contract_allows_read_only_field_drop_dual_native() {
    let dir = temp_dir("drop_with_ok");
    let src = r#"
struct @S {
    val: i64,
}

struct Inner<@p> {
    node: S@p,
}

impl<@p> Drop for Inner<@p> {
    fn drop(self: Self~) with @p^ {
        let _x: i64 = self.node.*.val;
    }
}

struct Outer<@p> {
    inner: Inner<@p>,
}

impl<@p> Drop for Outer<@p> {
    fn drop(self: Self~) with @p^ {
        let _y: i64 = self.inner.node.*.val;
    }
}

fn main() -> i32 {
    var res: i64 = 0;
    if true {
        let n: S@ = S { val: 42 }@;
        let _o: Outer<@n> = Outer { inner: Inner { node: n } };
        res = n.*.val;
    }
    return i32(res);
}
"#;
    run_dual_native(&dir, "drop_with_ok", src, 42);
}

#[test]
fn reject_drop_with_read_only_scope_contract_when_field_drop_writes_scope() {
    // §12 L530: `Outer<@p>` declares `fn drop(self~) with @p^`, which governs
    // the entire cleanup of `Outer` including implicit `Drop` of field `inner`.
    // Because `Inner<@p>`'s `Drop` writes through `@p`, this MUST be rejected!
    let dir = temp_dir("drop_with_field_write_reject");
    let src = r#"
struct @S {
    val: i64,
}

struct Inner<@p> {
    node: S@p,
}

impl<@p> Drop for Inner<@p> {
    fn drop(self: Self~) {
        self.node.*.val = 99;
    }
}

struct Outer<@p> {
    inner: Inner<@p>,
}

impl<@p> Drop for Outer<@p> {
    fn drop(self: Self~) with @p^ {
        let _y: i64 = self.inner.node.*.val;
    }
}

fn main() -> i32 {
    if true {
        let n: S@ = S { val: 7 }@;
        let _o: Outer<@n> = Outer { inner: Inner { node: n } };
    }
    return 0;
}
"#;
    expect_safe_reject(&dir, "drop_with_field_write_reject", src, None);
}

// ============================================================================
// 4. Result-Only Scope Params & Scope Aliasing (§12 L522–L526)
// ============================================================================

#[test]
fn result_only_scope_param_and_fresh_child_slot_write_dual_native() {
    let dir = temp_dir("result_only_scope_ok");
    let src = r#"
struct @Node {
    x: i64,
    y: i64,
}

fn child<@r>() -> Node@r {
    return Node { x: 10, y: 20 }@r;
}

fn parent<@r>() -> Node@r {
    let a: Node@r = child();
    let b: Node@r = child();
    a.*.x = 12;
    b.*.y = 30;
    return Node { x: a.*.x, y: b.*.y }@r;
}

fn main() -> i32 {
    let n: Node@ = parent();
    return i32(n.*.x + n.*.y);
}
"#;
    run_dual_native(&dir, "result_only_scope_ok", src, 42);
}

#[test]
fn reject_scope_alias_write_while_borrow_live() {
    // §12 L525: `choose<@p>` returns a handle in `@p`; writing through it while
    // a borrow `r = a.*.x^` into `@p` is still live must be rejected.
    let dir = temp_dir("scope_alias_reject");
    let src = r#"
struct @Node {
    x: i64,
}

fn choose<@p>(a: Node@p, b: Node@p, flag: bool) -> Node@p {
    if flag {
        return a;
    }
    return b;
}

fn main() -> i32 {
    let a: Node@ = Node { x: 10 }@;
    let b: Node@ = Node { x: 20 }@;
    let c: Node@a = choose(a, b, true);
    let r: i64^ = a.*.x^;
    c.*.x = 99;
    return i32(r.*);
}
"#;
    expect_safe_reject(&dir, "scope_alias_reject", src, None);
}

// ============================================================================
// 5. §11.1 Struct-Path TBAA & Conservative `noalias` (incl. v0.14 Review Items #1–#2)
// ============================================================================

#[test]
fn struct_path_tbaa_nested_reborrow_sound_at_o2_and_conservative_noalias_ir() {
    let dir = temp_dir("tbaa_noalias_o2");
    let src = r#"
struct Inner {
    x: i64,
    y: i64,
}

struct Outer {
    a: i64,
    pair: Inner,
}

// Free pure function on `&mut i64` -> eligible for conservative `noalias`.
fn add_disjoint(dst: i64~, src_v: i64~) {
    dst.* = dst.* + src_v.*;
}

// Nested struct reborrow target -> struct-path TBAA must keep `Outer.pair.x`
// aliasing `Inner.x` across O2!
fn set_inner_x(p: Inner~, v: i64) {
    p.*.x = v;
}

// Method with `self~` -> MUST NOT receive `noalias` (§11.1 receiver field summary rule).
struct Counter {
    items: i64,
    stats: i64,
}
impl Counter {
    fn bump_stats(self: Self~) {
        self.stats = self.stats + 1;
    }
}

// Function touching raw pointer -> MUST NOT receive `noalias` (v0.14 review item #2).
fn touch_raw(dst: i64~) -> i64 {
    let raw: i64~& = dst.*.~&;
    trust {
        raw.* = raw.* + 5;
        return raw.*;
    }
}

// Function touching `Cell<i64>` -> MUST NOT receive `noalias` (interior mutability).
fn bump_cell(c: Cell<i64>^) -> i64 {
    let prev: i64 = c.get();
    c.set(prev + 1);
    return c.get();
}

fn main() -> i32 {
    var o: Outer = Outer { a: 2, pair: Inner { x: 10, y: 20 } };
    let before: i64 = o.pair.x;
    set_inner_x(o.pair~, 25);
    let after: i64 = o.pair.x;

    var u: i64 = before;
    var v: i64 = 1;
    add_disjoint(u~, v~);

    var ctr: Counter = Counter { items: 1, stats: 0 };
    ctr.bump_stats();

    var raw_v: i64 = 0;
    let rv: i64 = touch_raw(raw_v~);

    let cell: Cell<i64> = Cell.new(0);
    let cv: i64 = bump_cell(cell^);

    // after (25) + u (11) + ctr.stats (1) + rv (5) + cv (1) - 1 = 42
    return i32(after + u + ctr.stats + rv + cv - 1);
}
"#;
    let ir = emit_and_check_structured_ir("tbaa_noalias_o2", src);

    // Verify §11.1 struct-path TBAA nodes and access tags are emitted.
    assert!(
        ir.contains("!\"ZIL TBAA\"") && ir.contains(", !tbaa !"),
        "expected struct-path TBAA metadata in emitted LLVM IR:\n{ir}"
    );
    // Verify `add_disjoint` gets `ptr noalias` on both `&mut i64` parameters.
    let add_disjoint_line = ir
        .lines()
        .find(|l| l.starts_with("define ") && l.contains("add_disjoint("))
        .expect("find add_disjoint definition");
    assert_eq!(
        add_disjoint_line.matches("ptr noalias").count(),
        2,
        "expected 2 `ptr noalias` params on pure free fn add_disjoint, got: {add_disjoint_line}"
    );
    // Verify `Counter::bump_stats` (`self~` method) does NOT get `noalias`.
    let bump_stats_line = ir
        .lines()
        .find(|l| l.starts_with("define ") && l.contains("bump_stats("))
        .expect("find bump_stats definition");
    assert!(
        !bump_stats_line.contains("noalias"),
        "self~ method must NOT receive `noalias` (§11.1), got: {bump_stats_line}"
    );
    // Verify `touch_raw` (touches `RawPtr`) does NOT get `noalias` (v0.14 review item #2).
    let touch_raw_line = ir
        .lines()
        .find(|l| l.starts_with("define ") && l.contains("touch_raw("))
        .expect("find touch_raw definition");
    assert!(
        !touch_raw_line.contains("noalias"),
        "function using raw pointer must NOT receive `noalias` (v0.14 review item #2), got: {touch_raw_line}"
    );
    // Verify `bump_cell` (interior mutability) does NOT get `noalias`.
    let bump_cell_line = ir
        .lines()
        .find(|l| l.starts_with("define ") && l.contains("bump_cell("))
        .expect("find bump_cell definition");
    assert!(
        !bump_cell_line.contains("noalias"),
        "function using Cell<T> must NOT receive `noalias`, got: {bump_cell_line}"
    );

    // Execute natively across Clang/LLVM-API × O0/O2 (proving O2 struct-path TBAA soundness!).
    run_dual_native(&dir, "tbaa_noalias_o2", src, 42);
}

#[test]
fn generic_optional_chaining_preserves_opaque_type_param_layers_dual_native() {
    // v0.14 README review item #1: generic optional chaining `w?.inner` on
    // `Wrapper<T>?` produces `T?` without collapsing opaque `T`, so when
    // instantiated with `T = i32?`, `Some(Wrapper { inner: None })` stays
    // `Some(None)` distinct from outer `None`.
    let dir = temp_dir("generic_chain_v014");
    let src = r#"
struct Wrapper<T> {
    inner: T,
}

fn peek<T>(w: Wrapper<T>?) -> T? {
    return w?.inner;
}

fn main() -> i32 {
    let some_none: Wrapper<i32?>? = Option.Some(Wrapper { inner: Option.None });
    let outer_none: Wrapper<i32?>? = Option.None;
    let r1: i32?? = peek(some_none);
    let r2: i32?? = peek(outer_none);
    var score: i32 = 0;
    r1 match {
        Option.Some(inner) => {
            inner match {
                Option.None() => { score = score + 20; }
                Option.Some(_) => { score = score + 1; }
            }
        }
        Option.None() => { score = score + 2; }
    };
    r2 match {
        Option.None() => { score = score + 22; }
        Option.Some(_) => { score = score + 3; }
    };
    return score;
}
"#;
    run_dual_native(&dir, "generic_chain_v014", src, 42);
}

// ============================================================================
// 6. Formal v0.9 Ported Conformance Cases (§12 L503–L509, L552)
// ============================================================================

#[test]
fn formal_v09_positive_move_reinit_loop_rounds_and_borrow_extends_scope_dual_native() {
    let dir = temp_dir("formal_v09_pos");
    let src = r#"
struct Pair {
    x: i64,
    y: i64,
}

fn main() -> i32 {
    // Disjoint field alias + re-initialization after move + loop rounds.
    var p: Pair = Pair { x: 1, y: 2 };
    var acc: i64 = 0;
    var i: i64 = 0;
    while i < 4 {
        let rx: i64~ = p.x~;
        let ry: i64~ = p.y~;
        rx.* = rx.* + 2;
        ry.* = ry.* + 3;
        acc = acc + rx.* + ry.*;
        i = i + 1;
    }
    // Move `p` and re-initialize `p` cleanly.
    let moved: Pair = p;
    p = Pair { x: moved.x, y: moved.y };
    // Iteration sums: (3+5)=8, (5+8)=13, (7+11)=18, (9+14)=23 -> acc = 62;
    // p.x = 9, p.y = 14 -> 62 - 9 - 14 + 3 = 42.
    return i32(acc - p.x - p.y + 3);
}
"#;
    run_dual_native(&dir, "formal_v09_pos", src, 42);
}

#[test]
fn formal_v09_negative_safety_laws_all_rejected() {
    let dir = temp_dir("formal_v09_neg");

    // L504: use-after-move of non-Copy struct.
    expect_safe_reject(
        &dir,
        "l504_use_after_move",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self: Self~) {}
}
fn main() -> i32 {
    let a: Token = Token { id: 1 };
    let b: Token = a;
    return i32(a.id + b.id);
}
"#,
        None,
    );

    // L505: write through shared reference `T^`.
    expect_safe_reject(
        &dir,
        "l505_write_through_shared_ref",
        r#"
fn main() -> i32 {
    var x: i64 = 1;
    let r: i64^ = x^;
    r.* = 2;
    return i32(x);
}
"#,
        None,
    );

    // L506: write while shared borrow still live.
    expect_safe_reject(
        &dir,
        "l506_write_while_shared_borrow_live",
        r#"
fn main() -> i32 {
    var x: i64 = 1;
    let r: i64^ = x^;
    x = 2;
    return i32(r.*);
}
"#,
        None,
    );

    // L507: return dangling borrow to local variable.
    expect_safe_reject(
        &dir,
        "l507_return_dangling_local_ref",
        r#"
fn bad() -> i64^ {
    let x: i64 = 10;
    return x^;
}
fn main() -> i32 {
    let r: i64^ = bad();
    return i32(r.*);
}
"#,
        None,
    );

    // L552: scope pointer escaping closed lexical scope.
    expect_safe_reject(
        &dir,
        "l552_scope_ptr_escapes_closed_scope",
        r#"
struct Node { val: i64, }
fn main() -> i32 {
    var escaped: Node@? = Option.None;
    blk: {
        let n = Node { val: 7 }@blk;
        escaped = Option.Some(n);
    }
    escaped match {
        Option.Some(h) => { return i32(h.*.val); }
        Option.None() => { return 0; }
    };
}
"#,
        None,
    );
}

// ============================================================================
// 7. Exclusive-slice if-conversion, non-escaping Vec realloc, and nonlazybind
// ============================================================================

#[test]
fn exclusive_slice_if_convert_emits_branchless_select_and_executes_dual_native() {
    let dir = temp_dir("excl_slice_if_convert");
    let src = r#"
fn uppercase_ascii(items: [u8]~) {
    var i: i64 = 0;
    while i < items.len() {
        let b = items[i];
        if b >= u8(97) && b <= u8(122) {
            items[i] = b -% u8(32);
        }
        i = i + 1;
    }
}

fn clamp_i64(items: [i64]~, lo: i64, hi: i64) {
    var i: usize = 0;
    while i < usize(items.len()) {
        let v = items[i];
        if v < lo {
            items[i] = lo;
        }
        let v2 = items[i];
        if v2 > hi {
            items[i] = hi;
        }
        i = i + 1;
    }
}

pub fn main() -> i32 {
    var bytes: Vec<u8> = Vec.new();
    bytes.push(u8(97));  // 'a' -> 'A' (65)
    bytes.push(u8(66));  // 'B' -> 'B' (66)
    bytes.push(u8(122)); // 'z' -> 'Z' (90)
    bytes.push(u8(48));  // '0' -> '0' (48)
    uppercase_ascii(bytes.as_mut_slice());
    if bytes[0] != u8(65) || bytes[1] != u8(66) || bytes[2] != u8(90) || bytes[3] != u8(48) {
        return 1;
    }

    var nums: Vec<i64> = Vec.new();
    nums.push(-5);
    nums.push(10);
    nums.push(42);
    clamp_i64(nums.as_mut_slice(), 0, 20);
    if nums[0] != 0 || nums[1] != 10 || nums[2] != 20 {
        return 2;
    }
    return 0;
}
"#;
    let ir = emit_and_check_structured_ir("excl_slice_if_convert", src);
    let upper_body = ir
        .split("define internal void @__zil_fn_uppercase_ascii")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("uppercase_ascii function present in IR");
    assert!(
        upper_body.contains("select i1 "),
        "expected exclusive-slice if-conversion to emit branchless `select i1` in uppercase_ascii:\n{upper_body}"
    );
    let clamp_body = ir
        .split("define internal void @__zil_fn_clamp_i64")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("clamp_i64 function present in IR");
    assert!(
        clamp_body.contains("select i1 "),
        "expected exclusive-slice if-conversion to emit branchless `select i1` in clamp_i64:\n{clamp_body}"
    );
    run_dual_native(&dir, "excl_slice_if_convert", src, 0);
}

#[test]
fn exclusive_slice_if_convert_guards_non_dominated_bounds_traps_and_unsafe_dual_native() {
    let dir = temp_dir("excl_slice_if_convert_guards");
    let src = r#"
fn guarded_oob(items: [u8]~, flag: bool, idx: i64) {
    // `items[idx]` is NOT dominated by a prior bounds check; must NOT speculate.
    if flag {
        items[idx] = u8(1);
    }
}

fn guarded_div(items: [i64]~, denom: i64) {
    var i: i64 = 0;
    while i < items.len() {
        let v = items[i];
        // `items[i]` IS dominated, but `/` can trap on denom == 0; must NOT speculate.
        if denom != 0 {
            items[i] = v / denom;
        }
        i = i + 1;
    }
}

fn unsafe_disables_if_convert(items: [u8]~) {
    var i: i64 = 0;
    while i < items.len() {
        let b = items[i];
        trust {}
        if b >= u8(97) {
            items[i] = b - u8(32);
        }
        i = i + 1;
    }
}

pub fn main() -> i32 {
    var bytes: Vec<u8> = Vec.new();
    bytes.push(u8(97));
    bytes.push(u8(65));
    guarded_oob(bytes.as_mut_slice(), false, 9999);
    if bytes[0] != u8(97) || bytes[1] != u8(65) {
        return 1;
    }

    var nums: Vec<i64> = Vec.new();
    nums.push(10);
    nums.push(20);
    guarded_div(nums.as_mut_slice(), 0);
    if nums[0] != 10 || nums[1] != 20 {
        return 2;
    }
    guarded_div(nums.as_mut_slice(), 5);
    if nums[0] != 2 || nums[1] != 4 {
        return 3;
    }

    unsafe_disables_if_convert(bytes.as_mut_slice());
    if bytes[0] != u8(65) || bytes[1] != u8(65) {
        return 4;
    }
    return 0;
}
"#;
    let ir = emit_and_check_structured_ir("excl_slice_if_convert_guards", src);
    for fn_name in [
        "@__zil_fn_guarded_oob",
        "@__zil_fn_guarded_div",
        "@__zil_fn_unsafe_disables_if_convert",
    ] {
        let body = ir
            .split(fn_name)
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_else(|| panic!("{fn_name} missing in IR"));
        assert!(
            !body.contains("select i1 "),
            "safety guard must prevent if-conversion in {fn_name}, got:\n{body}"
        );
    }
    run_dual_native(&dir, "excl_slice_if_convert_guards", src, 0);
}

#[test]
fn non_escaping_vec_realloc_and_linux_nonlazybind_pass_structured_ir_and_native() {
    let dir = temp_dir("vec_non_escaping_and_nonlazybind");
    let src = r#"
extern "C" fn abs(x: i32) -> i32;

pub fn main() -> i32 {
    var v: Vec<u8> = Vec.new();
    if !v.reserve(16) {
        return 1;
    }
    var i: i64 = 0;
    while i < 40 {
        v.push(u8(i));
        i = i + 1;
    }
    if v.len() != 40 || v[39] != u8(39) {
        return 2;
    }
    var a: i32 = 0;
    trust { a = abs(-7); }
    if a != 7 {
        return 3;
    }
    return 0;
}
"#;
    let ir = emit_and_check_structured_ir("vec_non_escaping_and_nonlazybind", src);
    assert!(
        ir.contains("@__zil_vec_try_realloc("),
        "expected non-escaping @__zil_vec_try_realloc helper in IR"
    );
    assert!(
        ir.contains("@__zil_vec_realloc_or_abort("),
        "expected non-escaping @__zil_vec_realloc_or_abort helper in IR"
    );
    if !cfg!(windows) {
        assert!(
            ir.contains("declare i32 @abs(i32) nonlazybind"),
            "expected nonlazybind on Linux foreign declaration in IR"
        );
    }
    run_dual_native(&dir, "vec_non_escaping_and_nonlazybind", src, 0);
}
