//! End-to-end dual-backend native execution and SafeReject tests for ZIL 0.10:
//! - Callable return wildcard `-> _` and `F.Output` associated projection (`spec/traits.md §3`)
//! - Restricted cross-package Implied Bounds, EffectiveAdtSig / EffectiveFnSig pre-expansion,
//!   fingerprint/compatibility checks, and suspend_summary integration (`spec/traits.md §4`)
//! - Three-tier method-level `dyn` compatibility without `?Sized` (`spec/traits.md §5`)
//! - Standard library `std.cmp.{Ordering, Eq, Ord, Hash}`, refreshed `std.iter`,
//!   and protocol-driven `std.pod_hash_map` / `std.pod_hash_set` (`spec/traits.md §8.2`)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil-010-b1b-{name}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }

    let mut expected_code = None;
    for (label, backend, opt) in configs {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let code = out.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "exit code mismatch on {label}");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend ran")
}

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code: &str) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected `{name}` to be SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().any(|d| d.code == expected_code),
        "expected `{name}` diagnostic `{expected_code}`, got {:?}",
        report.diagnostics
    );
}

#[test]
fn callable_wildcard_and_f_output_projection_native() {
    let dir = temp_dir("callable-wildcard");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
import std.iter;

struct Transform<F: Fn^(i32) -> _> {
    f: F,
}

fn apply_transform<F>(t: Transform<F>^, x: i32) -> F.Output {
    return (t.f)(x);
}

fn triple_to_i64(x: i32) -> i64 => i64(x) * 3;

fn main() -> i32 {
    // 1. Custom struct using `-> _` + `F.Output` + Implied Bounds on `apply_transform`.
    let t1 = Transform { f: x => x * 2 + 1 };
    let r1 = apply_transform(t1^, 10); // 21

    // 2. Named function item satisfying `Fn^(i32) -> _` with i64 output.
    let t2 = Transform { f: triple_to_i64 };
    let r2 = apply_transform(t2^, 7); // 21i64

    // 3. Refreshed `std.iter.Map<I, F>` with untyped closure and type-changing pipeline.
    let data = [1i32, 2i32, 3i32, 4i32];
    let filtered = iter.filter(iter.slice_iter(data[..]^), x => x.* % 2 == 0);
    let mapped = iter.map(filtered, x => i64(x) * 10);
    var sum: i64 = 0;
    for v in mapped {
        sum += v;
    }
    // filtered = [2, 4] => mapped = [20, 40] => sum = 60.

    // 4. Named function passed directly to `iter.map`.
    let mapped2 = iter.map(iter.slice_iter(data[..]^), triple_to_i64);
    var sum2: i64 = 0;
    for v in mapped2 {
        sum2 += v;
    }
    // (1+2+3+4)*3 = 30.

    if r1 == 21 && r2 == 21i64 && sum == 60i64 && sum2 == 30i64 {
        return 0;
    }
    return 1;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Negative 1: wildcard `-> _` rejected in opaque return type (`spec/traits.md §3`).
    check_rejected(
        &dir,
        "wildcard_opaque_return",
        r#"
fn bad() -> #Fn^(i32) -> _ {
    return x => x + 1;
}
fn main() -> i32 { return 0; }
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: conflicting multiple callable bounds on one type param rejected.
    check_rejected(
        &dir,
        "conflicting_callable_bounds",
        r#"
fn bad<F: Fn^(i32) -> i32 + Fn^(i64) -> i64>(f: F) -> i32 {
    return f(1);
}
fn main() -> i32 { return 0; }
"#,
        "E-GENERIC-ARGUMENT",
    );
}

#[test]
fn cross_package_implied_bounds_and_negatives_native() {
    let dir = temp_dir("implied-bounds");
    write_source(
        &dir,
        "Zil.toml",
        r#"
[package]
root = "src/main.zil"
"#,
    );
    write_source(
        &dir,
        "src/ordered.zil",
        r#"
import std.cmp;

pub struct SortedBox<T: cmp.Ord> {
    pub item: T,
}

impl<T> SortedBox<T> {
    pub fn is_less_than(self: Self^, other: SortedBox<T>^) -> bool {
        return cmp.is_less(self.item.cmp(other.item^));
    }
}
"#,
    );
    let entry = write_source(
        &dir,
        "src/main.zil",
        r#"
import std.cmp;
import std.iter;
import ordered;

trait CheckEqual {
    fn same_as(self: Self^, other: Self^) -> bool;
}

// Trait impl inherits `T: cmp.Ord` (and supertrait `cmp.Eq`) from `ordered.SortedBox<T>`.
impl<T> CheckEqual for ordered.SortedBox<T> {
    fn same_as(self: Self^, other: Self^) -> bool {
        return self.item.eq(other.item^);
    }
}

// Parameter-position implied bound across modules (no `T: cmp.Ord` repeated!).
fn boxes_ordered<T>(a: ordered.SortedBox<T>^, b: ordered.SortedBox<T>^) -> bool {
    return cmp.is_less(a.item.cmp(b.item^)) && !a.item.eq(b.item^);
}

// Return-position implied bound across modules (no `T: cmp.Ord` repeated!).
fn make_checked_box<T>(x: T) -> ordered.SortedBox<T> {
    if !x.eq(x^) {
        return ordered.SortedBox.<T> { item: x };
    }
    return ordered.SortedBox.<T> { item: x };
}

// Swapped type parameter order in `iter.Map<B, A>` verifies positional substitution.
fn sum_swapped<A, B>(var m: iter.Map<B, A>) -> i64 where A: Fn~(B.Item) -> i64 {
    var total: i64 = 0;
    for v in m {
        total += v;
    }
    return total;
}

// Bounded cyclic nominal ADT header must terminate cleanly without infinite expansion.
trait SelfRef<X> {
    fn ping(self: Self^) -> i32;
}
struct Loop<T: SelfRef<Loop<T>>> {
    v: i32,
}
fn read_loop<T>(l: Loop<T>^) -> i32 {
    return l.v;
}

fn main() -> i32 {
    let a = make_checked_box(10i32);
    let b = make_checked_box(20i32);
    let c = make_checked_box(10i32);
    if !boxes_ordered(a^, b^) { return 1; }
    if !a.is_less_than(b^) { return 2; }
    if !a.same_as(c^) { return 3; }
    if a.same_as(b^) { return 4; }

    let arr = [2i32, 3i32, 4i32];
    let m = iter.map(iter.slice_iter(arr[..]^), x => i64(x) * 5);
    if sum_swapped(m) != 45i64 { return 5; }

    return 0;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Negative 1: Constructing/calling with a type that does NOT satisfy `Ord` is rejected.
    let neg_dir = temp_dir("implied-bounds-neg");
    check_rejected(
        &neg_dir,
        "missing_ord",
        r#"
import std.cmp;

struct SortedBox<T: cmp.Ord> { pub item: T, }
fn check_box<T>(b: SortedBox<T>^) -> bool { return b.item.eq(b.item^); }
struct NoOrd { x: i32, }

fn main() -> i32 {
    let s = SortedBox { item: NoOrd { x: 1 } };
    let _ = check_box(s^);
    return 0;
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: Body-based inference is strictly forbidden (`spec/traits.md §4`).
    check_rejected(
        &neg_dir,
        "forbid_body_infer",
        r#"
trait Score { fn score(self: Self^) -> i32; }
fn bad<T>(x: T^) -> i32 {
    return x.score();
}
fn main() -> i32 { return 0; }
"#,
        "E-UNKNOWN-FIELD",
    );

    // Negative 3: Private-field inference is strictly forbidden (`spec/traits.md §4`).
    check_rejected(
        &neg_dir,
        "forbid_private_field_infer",
        r#"
import std.cmp;

struct SortedBox<T: cmp.Ord> { pub item: T, }
struct Wrapper<T> { inner: SortedBox<T>, }

fn bad<T>(w: Wrapper<T>^) -> bool {
    return w.inner.item.eq(w.inner.item^);
}
fn main() -> i32 { return 0; }
"#,
        "E-UNKNOWN-FIELD",
    );
}

#[test]
fn effective_sig_and_suspend_summary_implied_bounds() {
    use zil_syntax::parse;
    use zil_typeck::{
        EffectiveSigBreak, EffectiveSuspendCondition, ModuleInput, check_effective_sig_compat,
        extract_effective_signature,
    };

    let parse_ok = |src: &str| {
        let unit =
            zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "pkg.zil", src);
        let parsed = parse(&unit);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse errors: {:?}",
            parsed.diagnostics
        );
        parsed.module
    };

    let src_v1 = r#"
pub trait Eq {
    fn eq(self: Self^, other: Self^) -> bool;
}
pub trait Ord: Eq {
    fn cmp(self: Self^, other: Self^) -> i32;
}
pub trait Other {
    fn other(self: Self^) -> i32;
}
pub struct SortedSet<T: Ord> {
    pub dummy: i32,
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy;
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    if a.eq(b) { return 0; }
    return a.cmp(b);
}
"#;
    let src_v2_changed = r#"
pub trait Eq {
    fn eq(self: Self^, other: Self^) -> bool;
}
pub trait Ord: Eq {
    fn cmp(self: Self^, other: Self^) -> i32;
}
pub trait Other {
    fn other(self: Self^) -> i32;
}
pub struct SortedSet<T: Other> {
    pub dummy: i32,
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy;
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    let _ = s;
    let _ = b;
    return a.other();
}
"#;
    let src_v3_weakened = r#"
pub trait Eq {
    fn eq(self: Self^, other: Self^) -> bool;
}
pub trait Ord: Eq {
    fn cmp(self: Self^, other: Self^) -> i32;
}
pub trait Other {
    fn other(self: Self^) -> i32;
}
pub struct SortedSet<T> {
    pub dummy: i32,
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy;
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    let _ = s;
    let _ = a;
    let _ = b;
    return 0;
}
"#;

    let m1 = parse_ok(src_v1);
    let m2 = parse_ok(src_v2_changed);
    let m3 = parse_ok(src_v3_weakened);

    let sig1 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m1,
            resolved_imports: None,
        }],
        0,
        src_v1,
    )
    .expect("extract sig1");
    let sig2 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m2,
            resolved_imports: None,
        }],
        0,
        src_v2_changed,
    )
    .expect("extract sig2");
    let sig3 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m3,
            resolved_imports: None,
        }],
        0,
        src_v3_weakened,
    )
    .expect("extract sig3");

    // 1. Pre-expanded implied bounds include BOTH `Ord` and supertrait `Eq`.
    let adt1 = &sig1.adts["SortedSet"];
    assert_eq!(adt1.generic_bounds.len(), 1);
    assert!(
        adt1.generic_bounds[0]
            .traits
            .iter()
            .any(|t| t.ends_with("Ord")),
        "expected Ord in EffectiveAdtSig.generic_bounds: {:?}",
        adt1.generic_bounds
    );
    assert!(
        adt1.generic_bounds[0]
            .traits
            .iter()
            .any(|t| t.ends_with("Eq")),
        "expected supertrait Eq in EffectiveAdtSig.generic_bounds: {:?}",
        adt1.generic_bounds
    );

    let fn_first = &sig1.functions["first"];
    assert_eq!(fn_first.generic_bounds.len(), 1);
    assert!(
        fn_first.generic_bounds[0]
            .traits
            .iter()
            .any(|t| t.ends_with("Ord")),
        "expected implied Ord in EffectiveFnSig.generic_bounds: {:?}",
        fn_first.generic_bounds
    );
    assert!(
        fn_first.generic_bounds[0]
            .traits
            .iter()
            .any(|t| t.ends_with("Eq")),
        "expected implied supertrait Eq in EffectiveFnSig.generic_bounds: {:?}",
        fn_first.generic_bounds
    );

    // 2. Suspend summary tracks trait method calls made via implied bounds (`Ord.cmp` & `Eq.eq`).
    let fn_cmp = &sig1.functions["compare_all"];
    assert!(
        fn_cmp.suspend_conditions.iter().any(|c| matches!(
            c,
            EffectiveSuspendCondition::TraitMethod { type_param: 0, method, .. } if method == "cmp"
        )),
        "expected conditional suspend on implied Ord.cmp, got {:?}",
        fn_cmp.suspend_conditions
    );

    // 3. Changing or weakening ADT bounds updates fingerprint and triggers SemVer break.
    assert_ne!(sig1.fingerprint(), sig2.fingerprint());
    assert_ne!(sig1.fingerprint(), sig3.fingerprint());
    let breaks_12 = check_effective_sig_compat(&sig1, &sig2);
    assert!(
        breaks_12
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == "SortedSet")),
        "expected SortedSet SignatureMismatch for v1->v2, got {:?}",
        breaks_12
    );
    let breaks_13 = check_effective_sig_compat(&sig1, &sig3);
    assert!(
        breaks_13
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == "SortedSet")),
        "expected SortedSet SignatureMismatch for v1->v3 (weakened ADT bound breaks implied-bound consumers), got {:?}",
        breaks_13
    );
}

#[test]
fn three_tier_method_level_dyn_compatibility_native() {
    let dir = temp_dir("method-level-dyn");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
trait Animal {
    fn tag() -> i32;
    fn sound(self: Self^) -> i32 with sync;
    fn feed(self: Self~, delta: i32) -> i32;
    fn clone_self(self: Self^) -> Self;
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32;
    fn tagged_sound(self: Self^) -> i32 {
        return Self.tag() + self.sound();
    }
}

struct Dog { energy: i32, }
struct Cat { energy: i32, }

impl Animal for Dog {
    fn tag() -> i32 { return 100; }
    fn sound(self: Self^) -> i32 with sync { return self.energy + 1; }
    fn feed(self: Self~, delta: i32) -> i32 {
        self.energy += delta;
        return self.energy;
    }
    fn clone_self(self: Self^) -> Self { return Dog { energy: self.energy }; }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy); }
}

impl Animal for Cat {
    fn tag() -> i32 { return 200; }
    fn sound(self: Self^) -> i32 with sync { return self.energy + 2; }
    fn feed(self: Self~, delta: i32) -> i32 {
        self.energy += delta * 2;
        return self.energy;
    }
    fn clone_self(self: Self^) -> Self { return Cat { energy: self.energy }; }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy + 10); }
}

// Static generic can call ALL methods including `clone_self` and generic `visit`.
fn static_use<T: Animal>(a: T^) -> i32 {
    let copy = a.clone_self();
    let visited = copy.visit(x => x * 2);
    return visited + a.tagged_sound();
}

// Shared `Box<dyn Animal>^` calls `with sync` slot 0 inside `sync {}` and default slot 2.
fn dyn_shared(a: Box<dyn Animal>^) -> i32 {
    let s = sync { a.sound() };
    return s + a.tagged_sound();
}

// Exclusive `Box<dyn Animal>~` calls both `self^` and `self~` dispatchable slots.
fn dyn_exclusive(a: Box<dyn Animal>~, delta: i32) -> i32 {
    let fed = a.feed(delta);
    return fed + a.tagged_sound();
}

fn main() -> i32 {
    let dog = Dog { energy: 10 };

    // Static generic exercises non-dyn methods (`clone_self`, `visit`) + default `tagged_sound`.
    let st = static_use(dog^); // 20 + (100 + 11) = 131
    if st != 131 { return 1; }

    var bdog = box_new.<dyn Animal>(Dog { energy: 10 }) match {
        .ok(b) => b,
        .err(_) => { return 10; }
    };
    var bcat = box_new.<dyn Animal>(Cat { energy: 5 }) match {
        .ok(b) => b,
        .err(_) => { return 11; }
    };

    // Shared `Box<dyn Animal>^` heterogeneous dispatch.
    let d1 = dyn_shared(bdog^); // 11 + 111 = 122
    let d2 = dyn_shared(bcat^); // 7 + 207 = 214
    if d1 != 122 || d2 != 214 { return 2; }

    // Exclusive `Box<dyn Animal>~` dispatch.
    let e1 = dyn_exclusive(bdog~, 4); // energy=14 => 14 + (100 + 15) = 129
    let e2 = dyn_exclusive(bcat~, 3); // energy=11 => 11 + (200 + 13) = 224
    if e1 != 129 || e2 != 224 { return 3; }

    // Direct `Box<dyn Animal>` dispatch + clean Drop.
    let boxed_res = box_new.<dyn Animal>(Dog { energy: 20 });
    boxed_res match {
        .ok(b_in) => {
            var b = b_in;
            let v1 = sync { b.sound() }; // 21
            let v2 = b.feed(5); // 25
            let v3 = b.tagged_sound(); // 126
            if v1 != 21 || v2 != 25 || v3 != 126 { return 4; }
        },
        .err(_) => { return 5; }
    };

    return 0;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    let neg = temp_dir("method-level-dyn-neg");
    let shared_trait = r#"
trait Animal {
    fn tag() -> i32;
    fn sound(self: Self^) -> i32 with sync;
    fn feed(self: Self~, delta: i32) -> i32;
    fn clone_self(self: Self^) -> Self;
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32;
}
struct Dog { energy: i32, }
impl Animal for Dog {
    fn tag() -> i32 { return 1; }
    fn sound(self: Self^) -> i32 with sync { return self.energy; }
    fn feed(self: Self~, delta: i32) -> i32 { self.energy += delta; return self.energy; }
    fn clone_self(self: Self^) -> Self { return Dog { energy: self.energy }; }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy); }
}
"#;

    // Negative 1: Calling `clone_self` (returns `Self`) on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_clone",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ let _ = a.clone_self(); return 0; }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: Calling generic `visit` on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_generic",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.visit(x => x); }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 3: Calling static `tag` on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_static",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.tag(); }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 4: Tier-3 receiver check — `dyn Animal^` cannot call `self~` method `feed`.
    check_rejected(
        &neg,
        "dyn_shared_calls_mut",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.feed(1); }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-TYPE-MISMATCH",
    );

    // Negative 5: Compact slot `sync_only` check — `feed` (non-`with sync`) rejected inside `sync {}`.
    check_rejected(
        &neg,
        "dyn_non_sync_in_sync_block",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal~) -> i32 {{ return sync {{ a.feed(1) }}; }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-SAFETY-SOLVE",
    );

    // Negative 6: No implicit opening `dyn Animal^` -> `#Animal^`.
    check_rejected(
        &neg,
        "no_dyn_to_static_open",
        &format!(
            "{shared_trait}\nfn render(x: #Animal^) -> i32 {{ return x.sound(); }}\nfn bad(a: dyn Animal^) -> i32 {{ return render(a); }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 7: Tier-1 pure-static trait (`Add`, 0 dyn-dispatchable slots) rejected as `dyn Add^`.
    check_rejected(
        &neg,
        "pure_static_dyn_add",
        r#"
trait Add {
    fn add(self: Self, other: Self) -> Self;
}
fn bad(x: dyn Add^) -> i32 {
    let _ = x;
    return 0;
}
fn main() -> i32 { return 0; }
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 8: Tier-1 unbound associated type rejected as `dyn Boxed^`.
    check_rejected(
        &neg,
        "unbound_assoc_dyn",
        r#"
trait Boxed {
    type Item;
    fn get(self: Self^) -> Self.Item;
}
fn bad(x: dyn Boxed^) -> i32 {
    let _ = x;
    return 0;
}
fn main() -> i32 { return 0; }
"#,
        "E-GENERIC-ARGUMENT",
    );
}

#[test]
fn std_cmp_iter_and_pod_hash_protocol_native() {
    let dir = temp_dir("std-cmp-protocols");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
import std.cmp;
import std.iter;
import std.pod_hash_map;
import std.pod_hash_set;

struct Key {
    pub hi: i32,
    pub lo: i32,
}

impl cmp.Eq for Key {
    fn eq(self: Self^, other: Self^) -> bool {
        return self.hi == other.hi && self.lo == other.lo;
    }
}

impl cmp.Ord for Key {
    fn cmp(self: Self^, other: Self^) -> cmp.Ordering {
        if self.hi < other.hi { return cmp.Ordering.Less(); }
        if self.hi > other.hi { return cmp.Ordering.Greater(); }
        if self.lo < other.lo { return cmp.Ordering.Less(); }
        if self.lo > other.lo { return cmp.Ordering.Greater(); }
        return cmp.Ordering.Equal();
    }
}

impl cmp.Hash for Key {
    fn hash(self: Self^) -> i64 {
        return i64(self.hi) * 31 + i64(self.lo);
    }
}

fn main() -> i32 {
    // 1. Primitive `Eq`, `Ord`, `Hash` checks.
    let a = 10i32;
    let b = 20i32;
    if !a.eq(10i32^) || a.eq(b^) { return 1; }
    if !cmp.is_less(a.cmp(b^)) { return 2; }
    if !cmp.is_greater(b.cmp(a^)) { return 3; }
    if !cmp.is_equal(a.cmp(10i32^)) { return 4; }

    let u1 = 123456789u64;
    let u2 = 123456789u64;
    if !u1.eq(u2^) || u1.hash() != u2.hash() { return 5; }

    // 2. `std.iter.sort_unstable` using `std.cmp.Ord` on primitives and custom `Key`.
    var nums = [40i32, 10i32, 30i32, 20i32];
    iter.sort_unstable(nums[..]~);
    if nums[0] != 10 || nums[1] != 20 || nums[2] != 30 || nums[3] != 40 { return 6; }

    var keys = [
        Key { hi: 2, lo: 1 },
        Key { hi: 1, lo: 5 },
        Key { hi: 1, lo: 2 },
    ];
    iter.sort_unstable(keys[..]~);
    if keys[0].hi != 1 || keys[0].lo != 2 { return 7; }
    if keys[1].hi != 1 || keys[1].lo != 5 { return 8; }
    if keys[2].hi != 2 || keys[2].lo != 1 { return 9; }

    // 3. Protocol-driven `PodHashMap` (zero callback arguments!).
    var map = pod_hash_map.with_capacity.<Key, i64>(2) match {
        .ok(m) => m,
        .err(_) => { return 10; }
    };
    let k1 = Key { hi: 1, lo: 2 };
    let k2 = Key { hi: 3, lo: 4 };
    let k3 = Key { hi: 5, lo: 6 };
    let _ = pod_hash_map.insert_growing_eq(map~, k1, 100i64) match { .ok(v) => v, .err(_) => { return 11; } };
    let _ = pod_hash_map.insert_growing_eq(map~, k2, 200i64) match { .ok(v) => v, .err(_) => { return 12; } };
    let _ = pod_hash_map.insert_growing_eq(map~, k3, 300i64) match { .ok(v) => v, .err(_) => { return 13; } };
    if pod_hash_map.len(map^) != 3 { return 14; }
    let got2 = pod_hash_map.get_eq(map^, k2) match {
        Option.Some(v) => v,
        Option.None() => { return 15; }
    };
    if got2 != 200i64 { return 16; }
    let rem = pod_hash_map.remove_eq(map~, k1) match {
        .ok(Option.Some(v)) => v,
        _ => { return 17; }
    };
    if rem != 100i64 || pod_hash_map.len(map^) != 2 { return 18; }

    // 4. Protocol-driven `PodHashSet` (zero callback arguments!).
    var set = pod_hash_set.with_capacity.<i64>(2) match {
        .ok(s) => s,
        .err(_) => { return 19; }
    };
    let ins1 = pod_hash_set.insert_growing_eq(set~, 42i64) match { .ok(v) => v, .err(_) => { return 20; } };
    let ins2 = pod_hash_set.insert_growing_eq(set~, 42i64) match { .ok(v) => v, .err(_) => { return 21; } };
    let ins3 = pod_hash_set.insert_growing_eq(set~, 99i64) match { .ok(v) => v, .err(_) => { return 22; } };
    let ins4 = pod_hash_set.insert_growing_eq(set~, 7i64) match { .ok(v) => v, .err(_) => { return 23; } };
    if !ins1 || ins2 || !ins3 || !ins4 { return 24; }
    if !pod_hash_set.contains_eq(set^, 42i64) || !pod_hash_set.contains_eq(set^, 99i64) { return 25; }
    if pod_hash_set.contains_eq(set^, 123i64) { return 26; }
    let rm_ok = pod_hash_set.remove_eq(set~, 99i64) match { .ok(v) => v, .err(_) => { return 27; } };
    if !rm_ok || pod_hash_set.contains_eq(set^, 99i64) { return 28; }

    return 0;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
}

#[test]
fn callable_bounds_adt_impl_conflict_and_supertrait_limit_regressions() {
    use std::fmt::Write as _;

    let dir = temp_dir("callable-bounds-closed-loop");

    // 1. Direct ADT construction with non-callable argument MUST fail closed even if `t.f` is never called.
    check_rejected(
        &dir,
        "adt_ctor_non_callable",
        r#"
struct Transform<F: Fn^(i32) -> _> {
    f: F,
}

fn main() -> i32 {
    let _t = Transform { f: 42i32 };
    return 0;
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 2. Conflicting implied callable bounds on the same type parameter MUST be rejected
    //    symmetrically regardless of parameter order (`A<F>, B<F>` AND `B<F>, A<F>`).
    let conflict_decls = r#"
struct A<F: Fn^(i32) -> i32> { f: F, }
struct B<F: Fn^(i32) -> i64> { f: F, }
"#;
    check_rejected(
        &dir,
        "implied_callable_conflict_ab",
        &format!(
            "{conflict_decls}\nfn test<F>(a: A<F>^, b: B<F>^) {{ let _ = a; let _ = b; }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );
    check_rejected(
        &dir,
        "implied_callable_conflict_ba",
        &format!(
            "{conflict_decls}\nfn test<F>(b: B<F>^, a: A<F>^) {{ let _ = a; let _ = b; }}\nfn main() -> i32 {{ return 0; }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // 3. Trait impl callable bound enforcement (`impl<F: Fn^(i32) -> i32> Runner for Wrap<F>`):
    //    non-callable and wrong-signature callables MUST NOT match the impl.
    let impl_base = r#"
trait Runner {
    fn run_it(self: Self^) -> i32;
}
struct Wrap<F> {
    f: F,
}
impl<F: Fn^(i32) -> i32> Runner for Wrap<F> {
    fn run_it(self: Self^) -> i32 {
        return (self.f)(10);
    }
}
fn call_runner<R: Runner>(r: R^) -> i32 {
    return r.run_it();
}
"#;
    check_rejected(
        &dir,
        "trait_impl_non_callable",
        &format!(
            "{impl_base}\nfn main() -> i32 {{ let w = Wrap {{ f: 42i32 }}; return call_runner(w^); }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );
    check_rejected(
        &dir,
        "trait_impl_wrong_callable_ret",
        &format!(
            "{impl_base}\nfn main() -> i32 {{ let w = Wrap {{ f: (x: i32) -> i64 => i64(x) }}; return call_runner(w^); }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Positive control for trait impl callable bound.
    let pos_impl = write_source(
        &dir,
        "trait_impl_callable_ok.zil",
        &format!(
            "{impl_base}\nfn main() -> i32 {{ let w = Wrap {{ f: (x: i32) -> i32 => x + 32 }}; if call_runner(w^) == 42 {{ return 0; }} return 1; }}\n"
        ),
    );
    assert_eq!(build_and_run_dual(&dir, &pos_impl), 0);

    // 4. Supertrait expansion exceeding `MAX_IMPLIED_BOUNDS_PER_PARAM` (64) MUST fail closed
    //    with `E-GENERIC-ARGUMENT` instead of silently truncating the exported signature.
    let mut chain = String::from("pub trait T0 { fn ping0(self: Self^) -> i32; }\n");
    for i in 1..=66 {
        let prev = i - 1;
        let _ = writeln!(
            chain,
            "pub trait T{i}: T{prev} {{ fn ping{i}(self: Self^) -> i32; }}"
        );
    }
    chain.push_str(
        r#"
pub struct TooDeep<X: T66> {
    pub tag: i32,
}
fn main() -> i32 { return 0; }
"#,
    );
    check_rejected(
        &dir,
        "supertrait_limit_overflow",
        &chain,
        "E-GENERIC-ARGUMENT",
    );
}

#[test]
fn generic_host_method_f_output_projection_native() {
    let dir = temp_dir("generic-host-f-output");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
struct Host<T> {
    value: T,
}

impl<T> Host<T> {
    fn apply<F: Fn^(i32) -> _>(self: Self^, f: F) -> F.Output {
        let _ = self;
        return f(21);
    }

    fn apply_val<F: Fn^(T) -> _>(self: Self^, f: F) -> F.Output where T: Copy {
        return f(self.value);
    }

    fn apply_where<F>(self: Self^, f: F) -> F.Output where F: Fn^(i32) -> _ {
        let _ = self;
        return f(10);
    }
}

struct InlineHost<T> {
    value: T,

    fn map_it<F: Fn^(i32) -> _>(self: Self^, f: F) -> F.Output {
        let _ = self;
        return f(15);
    }

    fn map_where<F>(self: Self^, f: F) -> F.Output where F: Fn^(i32) -> _ {
        let _ = self;
        return f(8);
    }
}

fn main() -> i32 {
    // Host<i64> with F.Output = i32 and bool (distinct from host T = i64!).
    let h = Host { value: 100i64 };
    let r1: i32 = h.apply(x => x * 2); // 42
    let r2: bool = h.apply(x => x > 10); // true
    let r3: i32 = h.apply_val(v => i32(v - 58i64)); // 42
    let r4: bool = h.apply_where(x => x == 10); // true

    // Inline generic struct method on InlineHost<bool> returning i32 and i64.
    let ih = InlineHost { value: true };
    let r5: i32 = ih.map_it(x => x + 27); // 42
    let r6: i64 = ih.map_where(x => i64(x) * 5i64); // 40i64

    if r1 == 42 && r2 && r3 == 42 && r4 && r5 == 42 && r6 == 40i64 {
        return 0;
    }
    return 1;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
}

#[test]
fn multi_module_dyn_default_method_fidelity_native() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{FnId, FnRole};

    let dir = temp_dir("multi-mod-dyn-default-fidelity");
    let mod_a_src = r#"
pub trait Op {
    fn read(self: Self^) -> i32 {
        return 100;
    }
}

pub struct Item {
    pub v: i32,
}

impl Op for Item {
    fn read(self: Self^) -> i32 {
        return self.v + 1;
    }
}
"#;
    let mod_b_src = r#"
pub trait Op {
    fn read(self: Self^) -> i32 {
        return 100;
    }
}

pub struct Item {
    pub v: i32,
}

impl Op for Item {}
"#;
    let main_src = r#"
import mod_a;
import mod_b;

fn call_a(x: Box<dyn mod_a.Op>^) -> i32 {
    return x.read();
}

fn call_b(x: Box<dyn mod_b.Op>^) -> i32 {
    return x.read();
}

fn main() -> i32 {
    let ba = box_new.<dyn mod_a.Op>(mod_a.Item { v: 41 }) match {
        .ok(b) => b,
        .err(_) => { return 10; },
    };
    let bb = box_new.<dyn mod_b.Op>(mod_b.Item { v: 7 }) match {
        .ok(b) => b,
        .err(_) => { return 11; },
    };
    if call_a(ba^) == 42 && call_b(bb^) == 100 {
        return 0;
    }
    return 1;
}
"#;

    write_source(&dir, "mod_a.zil", mod_a_src);
    write_source(&dir, "mod_b.zil", mod_b_src);
    let main_path = write_source(&dir, "main.zil", main_src);

    // 1. Honest dual-backend native execution passes (mod_a overrides read => 42, mod_b inherits default => 100).
    assert_eq!(build_and_run_dual(&dir, &main_path), 0);

    // 2. Direct `zil_check::check_fidelity_with_modules` verification + raw-wire tamper attacks.
    let su_a = SourceUnit::new(FileId(0), ModuleId(0), "mod_a", mod_a_src);
    let su_b = SourceUnit::new(FileId(1), ModuleId(1), "mod_b", mod_b_src);
    let su_m = SourceUnit::new(FileId(2), ModuleId(2), "main", main_src);
    let pa = zil_syntax::parse(&su_a);
    let pb = zil_syntax::parse(&su_b);
    let pm = zil_syntax::parse(&su_m);
    assert!(pa.diagnostics.is_empty() && pb.diagnostics.is_empty() && pm.diagnostics.is_empty());

    let inputs = [
        zil_typeck::ModuleInput {
            path: "mod_a".to_string(),
            ast: &pa.module,
            resolved_imports: None,
        },
        zil_typeck::ModuleInput {
            path: "mod_b".to_string(),
            ast: &pb.module,
            resolved_imports: None,
        },
        zil_typeck::ModuleInput {
            path: "main".to_string(),
            ast: &pm.module,
            resolved_imports: None,
        },
    ];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("lower multi-module dyn default program");
    let named_asts = [
        ("mod_a", &pa.module),
        ("mod_b", &pb.module),
        ("main", &pm.module),
    ];
    zil_check::check_fidelity_with_modules(&lowered.module, &lowered.source_map, &named_asts)
        .expect("honest module-qualified dyn default fidelity must pass");

    // Locate `mod_a.Op` for `mod_a.Item`'s `DynSlotImpl` function and `mod_b.Op` for `mod_b.Item`'s.
    let find_slot_fn = |trait_name: &str| -> FnId {
        lowered
            .module
            .functions
            .iter()
            .enumerate()
            .find_map(|(idx, f)| match f.sig.role {
                FnRole::DynSlotImpl {
                    dyn_id, slot: 0, ..
                } if lowered.module.tys.dyn_def(dyn_id).name == trait_name => {
                    Some(FnId(idx as u32))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected DynSlotImpl for {trait_name}"))
    };
    let fn_a = find_slot_fn("mod_a.Op");
    let fn_b = find_slot_fn("mod_b.Op");

    // Extract AST span of `mod_a.Op`'s default `fn read` method (overridden by `mod_a.Item`!).
    let mod_a_default_span = pa
        .module
        .items
        .iter()
        .find_map(|it| match &it.kind {
            zil_syntax::ast::ItemKind::Trait(t) if t.name == "Op" => {
                t.members.iter().find_map(|mem| match &mem.kind {
                    zil_syntax::ast::ItemKind::Function(m) if m.name == "read" => Some(mem.span),
                    _ => None,
                })
            }
            _ => None,
        })
        .expect("mod_a.Op default read span");

    // Tamper A: Forge `mod_a.Item`'s `DynSlotImpl` SourceMap so it claims to originate from
    // `mod_a.Op`'s default `fn read` body. Because `mod_a.Item` explicitly overrides `read`,
    // `mod_b.Item`'s default-inheritance fact MUST NOT leak to `mod_a.Item`!
    let mut sm_tamper_a = lowered.source_map.clone();
    let fm_a = sm_tamper_a
        .functions
        .iter_mut()
        .find(|f| f.function == fn_a)
        .expect("fn_a source map");
    fm_a.declaration.0 = mod_a_default_span.start as u32;
    for (_, sp) in &mut fm_a.spans {
        *sp = mod_a_default_span;
    }
    let err_a = zil_check::check_fidelity_with_modules(&lowered.module, &sm_tamper_a, &named_asts)
        .expect_err("forging overridden mod_a.Item DynSlotImpl to mod_a.Op default body must fail");
    assert_eq!(err_a.function, fn_a);

    // Tamper B: Forge `mod_a.Item`'s `DynSlotImpl` SourceMap to copy `mod_b.Item`'s inherited
    // default-method spans from `mod_b.Op`. Must be rejected by module-qualified identity check!
    let mut sm_tamper_b = lowered.source_map.clone();
    let (fm_b_decl, fm_b_span) = {
        let fb = sm_tamper_b
            .functions
            .iter()
            .find(|f| f.function == fn_b)
            .expect("fn_b source map");
        (fb.declaration, fb.spans[0].1)
    };
    let fm_a_b = sm_tamper_b
        .functions
        .iter_mut()
        .find(|f| f.function == fn_a)
        .expect("fn_a source map");
    fm_a_b.declaration = fm_b_decl;
    for (_, sp) in &mut fm_a_b.spans {
        *sp = fm_b_span;
    }
    let err_b = zil_check::check_fidelity_with_modules(&lowered.module, &sm_tamper_b, &named_asts)
        .expect_err("cross-module mod_b.Op default body masquerading as mod_a.Item must fail");
    assert_eq!(err_b.function, fn_a);

    // Tamper C: Legacy bare `check_fidelity` without module paths must fail closed on ambiguity.
    let bare_asts = [&pa.module, &pb.module, &pm.module];
    assert!(
        zil_check::check_fidelity(&lowered.module, &lowered.source_map, &bare_asts).is_err(),
        "bare check_fidelity must fail closed on ambiguous trait `Op`"
    );
}

#[test]
fn cross_package_implied_bounds_on_disk_semantic_cache_invalidation() {
    use std::sync::Arc;
    use zil_driver::ProjectManifest;

    let dir = temp_dir("xpkg-implied-bounds-cache");
    let dep_dir = dir.join("dep");
    let app_dir = dir.join("app");
    let sem_cache = dir.join("sem-cache");
    std::fs::create_dir_all(&dep_dir).expect("create dep_dir");
    std::fs::create_dir_all(&app_dir).expect("create app_dir");

    write_source(&dep_dir, "Zil.toml", "[package]\nroot = \"lib.zil\"\n");
    write_source(
        &app_dir,
        "Zil.toml",
        "[package]\nroot = \"main.zil\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    );

    let dep_v1 = r#"
import std.cmp;

pub struct SortedBox<T: cmp.Ord> {
    pub item: T,
}
"#;
    let dep_v2_weakened = r#"
pub struct SortedBox<T> {
    pub item: T,
}
"#;
    let app_src = r#"
import std.cmp;
import dep;

fn is_smaller<T>(a: dep.SortedBox<T>^, b: dep.SortedBox<T>^) -> bool {
    return cmp.is_less(a.item.cmp(b.item^)) && !a.item.eq(b.item^);
}

fn main() -> i32 {
    let a = dep.SortedBox { item: 10i32 };
    let b = dep.SortedBox { item: 20i32 };
    if is_smaller(a^, b^) {
        return 0;
    }
    return 1;
}
"#;

    let dep_lib = write_source(&dep_dir, "lib.zil", dep_v1);
    let main_path = write_source(&app_dir, "main.zil", app_src);

    let open_manifest = || {
        Arc::new(
            ProjectManifest::open(&app_dir.join("Zil.toml"), &Default::default())
                .expect("open app manifest"),
        )
    };
    let make_opts = |with_cache: bool| CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: with_cache.then(|| sem_cache.clone()),
        project: Some(open_manifest()),
        ..CompileOptions::default()
    };

    // 1. Cold two-package build populates `.zsem` on disk and succeeds via cross-package implied bounds.
    let cold_v1 = zil_driver::compile_path(&main_path, &make_opts(true));
    assert_eq!(
        cold_v1.status,
        ResultCategory::Success,
        "two-package v1 cold build must succeed: {:?}",
        cold_v1.diagnostics
    );
    assert!(!cold_v1.cache_hit, "cold build must not report cache hit");
    assert_eq!(cold_v1.verification_runs, 1);
    let has_zsem = std::fs::read_dir(&sem_cache)
        .expect("read sem_cache")
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("zsem"));
    assert!(has_zsem, "cold two-package build must write .zsem cache");

    // 2. Warm fresh-process build hits on-disk semantic cache cleanly.
    let warm_v1 = zil_driver::compile_path(&main_path, &make_opts(true));
    assert_eq!(warm_v1.status, ResultCategory::Success);
    assert!(
        warm_v1.cache_hit
            && warm_v1.reused_typeck_fns == warm_v1.total_typeck_fns
            && warm_v1.reused_typeck_fns > 0,
        "warm two-package rebuild must hit on-disk semantic cache (cache_hit={}, reused={}/{})",
        warm_v1.cache_hit,
        warm_v1.reused_typeck_fns,
        warm_v1.total_typeck_fns
    );

    // 3. Upstream weakens `SortedBox<T: cmp.Ord>` -> `SortedBox<T>`:
    //    downstream cached rebuild MUST invalidate `.zsem` and SafeReject identically to fresh cold build!
    std::fs::write(&dep_lib, dep_v2_weakened).expect("write dep v2");
    let v2_cached = zil_driver::compile_path(&main_path, &make_opts(true));
    let v2_fresh = zil_driver::compile_path(&main_path, &make_opts(false));
    assert_eq!(
        v2_cached.status,
        ResultCategory::SafeReject,
        "cached downstream rebuild MUST reject after upstream ADT removes `T: cmp.Ord`: {:?}",
        v2_cached.diagnostics
    );
    assert_eq!(v2_cached.status, v2_fresh.status);
    assert!(
        !v2_cached.cache_hit,
        "invalidated rebuild must not hit stale cache"
    );

    // 4. Restore upstream `SortedBox<T: cmp.Ord>`: cached rebuild MUST succeed again and hit `.zsem`.
    std::fs::write(&dep_lib, dep_v1).expect("restore dep v1");
    let restore_cached = zil_driver::compile_path(&main_path, &make_opts(true));
    let restore_fresh = zil_driver::compile_path(&main_path, &make_opts(false));
    assert_eq!(
        restore_cached.status,
        ResultCategory::Success,
        "restored two-package v1 must succeed: {:?}",
        restore_cached.diagnostics
    );
    assert_eq!(restore_cached.status, restore_fresh.status);
    assert!(
        restore_cached.cache_hit && restore_cached.reused_typeck_fns > 0,
        "restoring dep v1 should hit cached `.zsem` entry (cache_hit={}, reused={}/{})",
        restore_cached.cache_hit,
        restore_cached.reused_typeck_fns,
        restore_cached.total_typeck_fns
    );
}

#[test]
fn method_where_bounds_on_host_generics_preserved_native() {
    let dir = temp_dir("method-where-host-generics");

    // Negative 1: inherent method `where T: Fn^(i32) -> i32` on host generic `T` MUST NOT be
    // clobbered by impl-level bound propagation (calling `Host { value: 42i32 }.tag()` rejected).
    check_rejected(
        &dir,
        "inherent_method_where_callable_rejected",
        r#"
struct Host<T> {
    value: T,
}

impl<T> Host<T> {
    fn tag(self: Self^) -> i32 where T: Fn^(i32) -> i32 {
        let _ = self;
        return 0;
    }
}

fn main() -> i32 {
    let h = Host { value: 42i32 };
    return h.tag();
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: host ADT implied bound (`T: Copy`) + method-level `where T: Marker` must merge
    // so the method retains BOTH bounds and rejects a `Copy` type that lacks `Marker`.
    check_rejected(
        &dir,
        "inherent_method_where_trait_merged_rejected",
        r#"
trait Marker {
    fn mark(self: Self^) -> i32;
}

struct Boxed<T: Copy> {
    value: T,
}

impl<T> Boxed<T> {
    fn marked(self: Self^) -> i32 where T: Marker {
        return self.value.mark();
    }
}

fn main() -> i32 {
    let b = Boxed { value: 1i32 };
    return b.marked();
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 3: trait impl method `where T: Fn^(i32) -> i32` on host generic `T` must also
    // survive trait-impl implied-bound propagation.
    check_rejected(
        &dir,
        "trait_impl_method_where_callable_rejected",
        r#"
trait Runner {
    fn call_extra(self: Self^) -> i32;
}

struct Holder<T> {
    value: T,
}

impl<T> Runner for Holder<T> {
    fn call_extra(self: Self^) -> i32 where T: Fn^(i32) -> i32 {
        return (self.value)(1);
    }
}

fn main() -> i32 {
    let h = Holder { value: 9i32 };
    return h.call_extra();
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Positive control: callers satisfying BOTH host implied bounds and method-level `where` bounds
    // compile and execute cleanly on both native backends (O0/O2).
    let pos = write_source(
        &dir,
        "method_where_host_ok.zil",
        r#"
trait Marker {
    fn mark(self: Self^) -> i32;
}

struct Good {
    v: i32,
}

impl Marker for Good {
    fn mark(self: Self^) -> i32 {
        return self.v + 10;
    }
}

struct Host<T> {
    value: T,
}

impl<T> Host<T> {
    fn tag(self: Self^) -> i32 where T: Fn^(i32) -> i32 {
        return (self.value)(41);
    }
}

struct Boxed<T: Copy> {
    value: T,
}

impl<T> Boxed<T> {
    fn marked(self: Self^) -> i32 where T: Marker {
        let copy_val = self.value;
        return copy_val.mark();
    }
}

fn inc(x: i32) -> i32 => x + 1;

fn main() -> i32 {
    let h = Host { value: inc };
    let b = Boxed { value: Good { v: 32 } };
    if h.tag() == 42 && b.marked() == 42 {
        return 0;
    }
    return 1;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &pos), 0);
}

#[test]
fn generic_instantiation_dyn_default_method_fidelity_native() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{FnId, FnRole, TyKind};

    let dir = temp_dir("generic-inst-dyn-default-fidelity");
    let src = r#"
pub trait Op {
    fn read(self: Self^) -> i32 {
        return 100;
    }
}

pub struct Item<T> {
    pub value: T,
}

impl Op for Item<bool> {}

impl Op for Item<i32> {
    fn read(self: Self^) -> i32 {
        return self.value + 1;
    }
}

impl Op for Item<i64> {
    fn read(self: Self^) -> i32 {
        return i32(self.value) + 200;
    }
}

fn call_op(x: Box<dyn Op>^) -> i32 {
    return x.read();
}

fn main() -> i32 {
    let b_bool = box_new.<dyn Op>(Item.<bool> { value: true }) match {
        .ok(b) => b,
        .err(_) => { return 10; },
    };
    let b_i32 = box_new.<dyn Op>(Item.<i32> { value: 41 }) match {
        .ok(b) => b,
        .err(_) => { return 11; },
    };
    let b_i64 = box_new.<dyn Op>(Item.<i64> { value: 7i64 }) match {
        .ok(b) => b,
        .err(_) => { return 12; },
    };
    if call_op(b_bool^) == 100 && call_op(b_i32^) == 42 && call_op(b_i64^) == 207 {
        return 0;
    }
    return 1;
}
"#;
    let main_path = write_source(&dir, "main.zil", src);

    // 1. Honest dual-backend native execution passes: `Item<bool>` inherits default `read` (100)
    //    even though `Item<i32>` and `Item<i64>` override `read` (42, 207).
    assert_eq!(build_and_run_dual(&dir, &main_path), 0);

    // 2. Direct `zil_check::check_fidelity_with_modules` verification + tamper attacks.
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let inputs = [zil_typeck::ModuleInput {
        path: "main".to_string(),
        ast: &parsed.module,
        resolved_imports: None,
    }];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("lower generic inst dyn default program");
    let named_asts = [("main", &parsed.module)];
    zil_check::check_fidelity_with_modules(&lowered.module, &lowered.source_map, &named_asts)
        .expect("honest generic-instantiation dyn default fidelity must pass");

    let find_slot_fn_by_arg = |want_kind: fn(&TyKind) -> bool| -> FnId {
        lowered
            .module
            .functions
            .iter()
            .enumerate()
            .find_map(|(idx, f)| match f.sig.role {
                FnRole::DynSlotImpl {
                    concrete_ty,
                    slot: 0,
                    ..
                } => {
                    let Some(TyKind::Adt { args, .. }) = lowered.module.tys.get(concrete_ty) else {
                        return None;
                    };
                    let arg0 = *lowered.module.tys.args(*args).tys.first()?;
                    let kind = lowered.module.tys.get(arg0)?;
                    want_kind(kind).then_some(FnId(idx as u32))
                }
                _ => None,
            })
            .expect("expected matching DynSlotImpl")
    };
    let fn_bool = find_slot_fn_by_arg(|k| matches!(k, TyKind::Bool));
    let fn_i32 = find_slot_fn_by_arg(|k| matches!(k, TyKind::Int(zil_ir::body::IntTy::I32)));
    let fn_i64 = find_slot_fn_by_arg(|k| matches!(k, TyKind::Int(zil_ir::body::IntTy::I64)));

    // Tamper A: Forge `Item<i32>`'s `DynSlotImpl` to point at `Item<bool>`'s inherited default
    // `Op.read` body. MUST be rejected because `impl Op for Item<i32>` explicitly overrides `read`.
    let mut sm_a = lowered.source_map.clone();
    let (bool_decl, bool_span) = {
        let fb = sm_a
            .functions
            .iter()
            .find(|f| f.function == fn_bool)
            .expect("fn_bool source map");
        (fb.declaration, fb.spans[0].1)
    };
    let fi32_a = sm_a
        .functions
        .iter_mut()
        .find(|f| f.function == fn_i32)
        .expect("fn_i32 source map");
    fi32_a.declaration = bool_decl;
    for (_, sp) in &mut fi32_a.spans {
        *sp = bool_span;
    }
    let err_a = zil_check::check_fidelity_with_modules(&lowered.module, &sm_a, &named_asts)
        .expect_err("forging overridden Item<i32> to default Op.read body must fail");
    assert_eq!(err_a.function, fn_i32);

    // Tamper B: Forge `Item<i32>`'s `DynSlotImpl` to point at `Item<i64>`'s explicit override.
    // MUST be rejected because generic type arguments do not match (`i64 != i32`).
    let mut sm_b = lowered.source_map.clone();
    let (i64_decl, i64_span) = {
        let f64 = sm_b
            .functions
            .iter()
            .find(|f| f.function == fn_i64)
            .expect("fn_i64 source map");
        (f64.declaration, f64.spans[0].1)
    };
    let fi32_b = sm_b
        .functions
        .iter_mut()
        .find(|f| f.function == fn_i32)
        .expect("fn_i32 source map");
    fi32_b.declaration = i64_decl;
    for (_, sp) in &mut fi32_b.spans {
        *sp = i64_span;
    }
    let err_b = zil_check::check_fidelity_with_modules(&lowered.module, &sm_b, &named_asts)
        .expect_err("forging Item<i32> to Item<i64>'s explicit method body must fail");
    assert_eq!(err_b.function, fn_i32);
}

#[test]
fn effective_sig_public_method_callable_bound_changes_fingerprint() {
    use zil_syntax::parse;
    use zil_typeck::{
        EffectiveSigBreak, ModuleInput, check_effective_sig_compat, extract_effective_signature,
    };

    let extract = |src: &str| {
        let unit =
            zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "pkg.zil", src);
        let parsed = parse(&unit);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse errors: {:?}",
            parsed.diagnostics
        );
        extract_effective_signature(
            &[ModuleInput {
                path: "pkg".to_string(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective signature")
    };

    let src_v1 = r#"
pub struct Host<T> {
    pub value: T,

    pub fn inline_apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(1);
    }
}

impl<T> Host<T> {
    pub fn apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(2);
    }
}
"#;
    let src_v2_impl_bound_tightened = r#"
pub struct Host<T> {
    pub value: T,

    pub fn inline_apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(1);
    }
}

impl<T> Host<T> {
    pub fn apply<F: Fn^(i32) -> i32>(self: Self^, f: F) -> i32 {
        let _ = self;
        return f(2);
    }
}
"#;
    let src_v3_inline_bound_tightened = r#"
pub struct Host<T> {
    pub value: T,

    pub fn inline_apply<F: Fn^(i32) -> i32>(self: Self^, f: F) -> i32 {
        let _ = self;
        return f(1);
    }
}

impl<T> Host<T> {
    pub fn apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(2);
    }
}
"#;
    let src_v4_private_body_only = r#"
pub struct Host<T> {
    pub value: T,

    pub fn inline_apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(10) + 1;
    }
}

impl<T> Host<T> {
    pub fn apply<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32 {
        let _ = self;
        return f(20) + 2;
    }
}
"#;

    let sig1 = extract(src_v1);
    let sig2 = extract(src_v2_impl_bound_tightened);
    let sig3 = extract(src_v3_inline_bound_tightened);
    let sig4 = extract(src_v4_private_body_only);

    // Both public inherent impl methods and public inline struct methods MUST appear in `functions`
    // under deterministic host-type keys (`Host<T0>::apply`, `Host<T0>::inline_apply`).
    assert!(
        sig1.functions.contains_key("Host<T0>::apply"),
        "expected public inherent method `Host<T0>::apply` in EffectiveModuleSignature.functions: {:?}",
        sig1.functions.keys().collect::<Vec<_>>()
    );
    assert!(
        sig1.functions.contains_key("Host<T0>::inline_apply"),
        "expected public inline method `Host<T0>::inline_apply` in EffectiveModuleSignature.functions: {:?}",
        sig1.functions.keys().collect::<Vec<_>>()
    );

    // Tightening callable bound on `Host<T0>::apply` (`Fn~` -> `Fn^`) MUST change effective
    // fingerprint and report `SignatureMismatch` on `Host<T0>::apply`.
    assert_ne!(sig1.fingerprint(), sig2.fingerprint());
    let breaks_12 = check_effective_sig_compat(&sig1, &sig2);
    assert!(
        breaks_12
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == "Host<T0>::apply")),
        "expected SignatureMismatch on Host<T0>::apply, got {breaks_12:?}"
    );
    // Reverse direction (`Fn^` -> `Fn~`, relaxing caller requirement) still changes fingerprint
    // while remaining SemVer-compatible.
    assert!(
        check_effective_sig_compat(&sig2, &sig1).is_empty(),
        "relaxing Host<T0>::apply from Fn^ to Fn~ should remain SemVer-compatible"
    );

    // Tightening callable bound on `Host<T0>::inline_apply` (`Fn~` -> `Fn^`) MUST change effective
    // fingerprint and report `SignatureMismatch` on `Host<T0>::inline_apply`.
    assert_ne!(sig1.fingerprint(), sig3.fingerprint());
    let breaks_13 = check_effective_sig_compat(&sig1, &sig3);
    assert!(
        breaks_13
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == "Host<T0>::inline_apply")),
        "expected SignatureMismatch on Host<T0>::inline_apply, got {breaks_13:?}"
    );

    // Private body-only edits preserve the effective fingerprint with zero compat breaks.
    assert_eq!(sig1.fingerprint(), sig4.fingerprint());
    assert!(
        check_effective_sig_compat(&sig1, &sig4).is_empty(),
        "private method body edits must not produce compat breaks"
    );

    // Declaration-order independence for specialized impls (`Host<i32>` vs `Host<bool>`):
    // swapping declaration order must keep keys and fingerprint identical with zero compat breaks,
    // and adding a new specialization must not rename or remove existing keys.
    let spec_only_i32 = r#"
pub struct Host<T> {
    pub value: T,
}
impl Host<i32> {
    pub fn get(self: Self^) -> i32 { return self.value; }
}
"#;
    let spec_order_a = r#"
pub struct Host<T> {
    pub value: T,
}
impl Host<i32> {
    pub fn get(self: Self^) -> i32 { return self.value; }
}
impl Host<bool> {
    pub fn get(self: Self^) -> bool { return self.value; }
}
"#;
    let spec_order_b = r#"
pub struct Host<T> {
    pub value: T,
}
impl Host<bool> {
    pub fn get(self: Self^) -> bool { return self.value; }
}
impl Host<i32> {
    pub fn get(self: Self^) -> i32 { return self.value; }
}
"#;
    let sig_only_i32 = extract(spec_only_i32);
    let sig_a = extract(spec_order_a);
    let sig_b = extract(spec_order_b);
    assert!(
        sig_a.functions.contains_key("Host<I32>::get"),
        "expected Host<I32>::get in {:?}",
        sig_a.functions.keys().collect::<Vec<_>>()
    );
    assert!(
        sig_a.functions.contains_key("Host<bool>::get"),
        "expected Host<bool>::get in {:?}",
        sig_a.functions.keys().collect::<Vec<_>>()
    );
    assert_eq!(sig_a.fingerprint(), sig_b.fingerprint());
    assert!(
        check_effective_sig_compat(&sig_a, &sig_b).is_empty(),
        "reordering Host<i32>/Host<bool> impls must produce zero compat breaks"
    );
    assert!(
        check_effective_sig_compat(&sig_only_i32, &sig_a).is_empty(),
        "adding Host<bool>::get must not rename or remove Host<i32>::get"
    );
}

#[test]
fn trait_decl_and_impl_bound_contract_unified_native() {
    let dir = temp_dir("trait-impl-bound-contract");

    // 1. Trait declaration governs callers even when a concrete impl omits the bound on `F`:
    //    `node.visit(42i32)` MUST be rejected by `Visitor::visit`'s `F: Fn^(i32) -> i32` contract.
    check_rejected(
        &dir,
        "trait_decl_governs_omitted_impl_bound",
        r#"
trait Visitor {
    fn visit<F: Fn^(i32) -> i32>(self: Self^, f: F) -> i32;
}

struct Node {
    v: i32,
}

impl Visitor for Node {
    fn visit<F>(self: Self^, f: F) -> i32 {
        let _ = self;
        let _ = f;
        return 0;
    }
}

fn main() -> i32 {
    let node = Node { v: 1 };
    return node.visit(42i32);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 2. Trait impl method MUST NOT add stricter `where` bound on impl type parameter `T` than
    //    the impl header guarantees — rejected at impl definition across generic dispatch and `dyn`.
    check_rejected(
        &dir,
        "trait_impl_stricter_where_on_generic_dispatch",
        r#"
trait Runner {
    fn call_extra(self: Self^) -> i32;
}

struct Holder<T> {
    value: T,
}

impl<T> Runner for Holder<T> {
    fn call_extra(self: Self^) -> i32 where T: Fn^(i32) -> i32 {
        return (self.value)(1);
    }
}

fn run_generic<R: Runner>(r: R^) -> i32 {
    return r.call_extra();
}

fn main() -> i32 {
    let h = Holder { value: 9i32 };
    return run_generic(h^);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    check_rejected(
        &dir,
        "trait_impl_stricter_where_on_dyn_construction",
        r#"
trait Runner {
    fn call_extra(self: Self^) -> i32;
}

struct Holder<T> {
    value: T,
}

impl<T> Runner for Holder<T> {
    fn call_extra(self: Self^) -> i32 where T: Fn^(i32) -> i32 {
        return (self.value)(1);
    }
}

fn main() -> i32 {
    box_new.<dyn Runner>(Holder { value: 9i32 }) match {
        .ok(b) => { return b.call_extra(); },
        .err(_) => { return 1; },
    };
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 3. Trait impl method MUST NOT add stricter bound on a method-level type parameter than
    //    the trait method declaration (`Fn~` in trait, tightened to `Fn^` in impl).
    check_rejected(
        &dir,
        "trait_impl_stricter_method_param_bound",
        r#"
trait Mapper {
    fn map_val<F: Fn~(i32) -> i32>(self: Self^, var f: F) -> i32;
}

struct S {
    v: i32,
}

impl Mapper for S {
    fn map_val<F: Fn^(i32) -> i32>(self: Self^, var f: F) -> i32 {
        return f(self.v);
    }
}

fn main() -> i32 { return 0; }
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 4. Positive control: (a) impl omitting bound on `F` works when caller satisfies trait's `F: Fn^`,
    //    and (b) placing `T: Fn^(i32) -> i32` on the `impl` header works uniformly for direct,
    //    generic, and `Box<dyn Runner>` dispatch.
    let pos = write_source(
        &dir,
        "trait_impl_contract_ok.zil",
        r#"
trait Visitor {
    fn visit<F: Fn^(i32) -> i32>(self: Self^, f: F) -> i32;
}

struct Node {
    v: i32,
}

impl Visitor for Node {
    fn visit<F>(self: Self^, f: F) -> i32 {
        let _ = f;
        return self.v;
    }
}

trait Runner {
    fn call_extra(self: Self^) -> i32;
}

struct Holder<T> {
    value: T,
}

impl<T: Fn^(i32) -> i32> Runner for Holder<T> {
    fn call_extra(self: Self^) -> i32 {
        return (self.value)(41);
    }
}

fn run_generic<R: Runner>(r: R^) -> i32 {
    return r.call_extra();
}

fn inc(x: i32) -> i32 => x + 1;

fn main() -> i32 {
    let node = Node { v: 10 };
    if node.visit(x => x + 1) != 10 { return 1; }

    let h = Holder { value: inc };
    if h.call_extra() != 42 { return 2; }
    if run_generic(h^) != 42 { return 3; }

    let bd = box_new.<dyn Runner>(Holder { value: inc }) match {
        .ok(b) => b,
        .err(_) => { return 4; },
    };
    if bd.call_extra() != 42 { return 5; }
    return 0;
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &pos), 0);
}

#[test]
fn dyn_fidelity_distinguishes_array_length_and_parameterized_trait_args_native() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{FnId, FnRole, IntTy, TyKind};

    let dir = temp_dir("dyn-fidelity-array-len-and-trait-args");

    // Part A: `Item<[i32; 2]>` inherits default `read` (100), while `Item<[i32; 3]>` overrides `read`.
    let arr_src = r#"
pub trait Op {
    fn read(self: Self^) -> i32 {
        return 100;
    }
}

pub struct Item<T> {
    pub value: T,
}

impl Op for Item<[i32; 2]> {}

impl Op for Item<[i32; 3]> {
    fn read(self: Self^) -> i32 {
        return self.value[0] + self.value[1] + self.value[2];
    }
}

fn call_op(x: Box<dyn Op>^) -> i32 {
    return x.read();
}

fn main() -> i32 {
    let b2 = box_new.<dyn Op>(Item.<[i32; 2]> { value: [1i32, 2i32] }) match {
        .ok(b) => b,
        .err(_) => { return 10; },
    };
    let b3 = box_new.<dyn Op>(Item.<[i32; 3]> { value: [10i32, 12i32, 20i32] }) match {
        .ok(b) => b,
        .err(_) => { return 11; },
    };
    if call_op(b2^) == 100 && call_op(b3^) == 42 {
        return 0;
    }
    return 1;
}
"#;
    let arr_path = write_source(&dir, "arr_main.zil", arr_src);
    assert_eq!(build_and_run_dual(&dir, &arr_path), 0);

    // Raw-wire tamper for Part A: forging `Item<[i32; 3]>` to point at `Item<[i32; 2]>`'s
    // inherited default `Op.read` MUST be rejected.
    let su_arr = SourceUnit::new(FileId(0), ModuleId(0), "arr_main", arr_src);
    let p_arr = zil_syntax::parse(&su_arr);
    assert!(p_arr.diagnostics.is_empty(), "{:?}", p_arr.diagnostics);
    let l_arr = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "arr_main".to_string(),
            ast: &p_arr.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower array-len dyn program");
    let named_arr = [("arr_main", &p_arr.module)];
    zil_check::check_fidelity_with_modules(&l_arr.module, &l_arr.source_map, &named_arr)
        .expect("honest array-length dyn fidelity must pass");

    let find_arr_fn = |want_len: u32| -> FnId {
        l_arr
            .module
            .functions
            .iter()
            .enumerate()
            .find_map(|(idx, f)| match f.sig.role {
                FnRole::DynSlotImpl {
                    concrete_ty,
                    slot: 0,
                    ..
                } => {
                    let Some(TyKind::Adt { args, .. }) = l_arr.module.tys.get(concrete_ty) else {
                        return None;
                    };
                    let arg0 = *l_arr.module.tys.args(*args).tys.first()?;
                    matches!(
                        l_arr.module.tys.get(arg0),
                        Some(TyKind::Array { length, .. }) if *length == want_len
                    )
                    .then_some(FnId(idx as u32))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected DynSlotImpl for array length {want_len}"))
    };
    let fn_len2 = find_arr_fn(2);
    let fn_len3 = find_arr_fn(3);
    let mut sm_arr = l_arr.source_map.clone();
    let (decl2, span2) = {
        let f2 = sm_arr
            .functions
            .iter()
            .find(|f| f.function == fn_len2)
            .expect("fn_len2 map");
        (f2.declaration, f2.spans[0].1)
    };
    let f3 = sm_arr
        .functions
        .iter_mut()
        .find(|f| f.function == fn_len3)
        .expect("fn_len3 map");
    f3.declaration = decl2;
    for (_, sp) in &mut f3.spans {
        *sp = span2;
    }
    let err_arr = zil_check::check_fidelity_with_modules(&l_arr.module, &sm_arr, &named_arr)
        .expect_err("forging Item<[i32; 3]> to Item<[i32; 2]> default body must fail");
    assert_eq!(err_arr.function, fn_len3);

    // Part B: `impl Op<bool> for Item {}` inherits default `read` (100), while `impl Op<i32> for Item`
    // overrides `read` (42).
    let tr_src = r#"
pub trait Op<T> {
    fn read(self: Self^) -> i32 {
        return 100;
    }
}

pub struct Item {
    pub v: i32,
}

impl Op<bool> for Item {}

impl Op<i32> for Item {
    fn read(self: Self^) -> i32 {
        return self.v + 1;
    }
}

fn call_bool(x: Box<dyn Op<bool>>^) -> i32 {
    return x.read();
}

fn call_i32(x: Box<dyn Op<i32>>^) -> i32 {
    return x.read();
}

fn main() -> i32 {
    let bb = box_new.<dyn Op<bool>>(Item { v: 7 }) match {
        .ok(b) => b,
        .err(_) => { return 10; },
    };
    let bi = box_new.<dyn Op<i32>>(Item { v: 41 }) match {
        .ok(b) => b,
        .err(_) => { return 11; },
    };
    if call_bool(bb^) == 100 && call_i32(bi^) == 42 {
        return 0;
    }
    return 1;
}
"#;
    let tr_path = write_source(&dir, "tr_main.zil", tr_src);
    assert_eq!(build_and_run_dual(&dir, &tr_path), 0);

    // Raw-wire tamper for Part B: forging `Op<i32> for Item` to point at `Op<bool> for Item`'s
    // inherited default `Op.read` MUST be rejected.
    let su_tr = SourceUnit::new(FileId(0), ModuleId(0), "tr_main", tr_src);
    let p_tr = zil_syntax::parse(&su_tr);
    assert!(p_tr.diagnostics.is_empty(), "{:?}", p_tr.diagnostics);
    let l_tr = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "tr_main".to_string(),
            ast: &p_tr.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower parameterized-trait dyn program");
    let named_tr = [("tr_main", &p_tr.module)];
    zil_check::check_fidelity_with_modules(&l_tr.module, &l_tr.source_map, &named_tr)
        .expect("honest parameterized-trait dyn fidelity must pass");

    let find_tr_fn = |want_arg: fn(&TyKind) -> bool| -> FnId {
        l_tr.module
            .functions
            .iter()
            .enumerate()
            .find_map(|(idx, f)| match f.sig.role {
                FnRole::DynSlotImpl {
                    dyn_id, slot: 0, ..
                } => {
                    let arg0 = *l_tr.module.tys.dyn_def(dyn_id).trait_args.first()?;
                    let kind = l_tr.module.tys.get(arg0)?;
                    want_arg(kind).then_some(FnId(idx as u32))
                }
                _ => None,
            })
            .expect("expected parameterized trait DynSlotImpl")
    };
    let fn_op_bool = find_tr_fn(|k| matches!(k, TyKind::Bool));
    let fn_op_i32 = find_tr_fn(|k| matches!(k, TyKind::Int(IntTy::I32)));
    let mut sm_tr = l_tr.source_map.clone();
    let (decl_b, span_b) = {
        let fb = sm_tr
            .functions
            .iter()
            .find(|f| f.function == fn_op_bool)
            .expect("fn_op_bool map");
        (fb.declaration, fb.spans[0].1)
    };
    let fi = sm_tr
        .functions
        .iter_mut()
        .find(|f| f.function == fn_op_i32)
        .expect("fn_op_i32 map");
    fi.declaration = decl_b;
    for (_, sp) in &mut fi.spans {
        *sp = span_b;
    }
    let err_tr = zil_check::check_fidelity_with_modules(&l_tr.module, &sm_tr, &named_tr)
        .expect_err("forging Op<i32> for Item to Op<bool> default body must fail");
    assert_eq!(err_tr.function, fn_op_i32);
}

#[test]
fn generic_trait_default_callable_method_and_version_isolation_native() {
    use zil_ir::body::{WIRE_VERSION, WireError, decode_module, encode_module};

    let dir = temp_dir("generic-trait-default-callable-and-versions");

    // 1. Parameterized trait default method whose method generic has a callable bound mentioning
    //    the trait type parameter (`Mapper<A>::apply<F: Fn^(A) -> i32>`): inheriting the default
    //    body for `impl Mapper<i32> for Node {}` MUST substitute `mg.callable` (`A -> i32`) and
    //    pass both contract checking and dual-backend native execution.
    let ok_src = r#"
trait Mapper<A> {
    fn apply<F: Fn^(A) -> i32>(self: Self^, value: A, f: F) -> i32 {
        let _ = self;
        return f(value);
    }
}

struct Node {
    bias: i32,
}

impl Mapper<i32> for Node {}

fn main() -> i32 {
    let n = Node { bias: 1 };
    let r = n.apply(41i32, x => x + 1);
    if r == 42 {
        return 0;
    }
    return 1;
}
"#;
    let ok_path = write_source(&dir, "mapper_default_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 0);

    // Negative control: calling `n.apply(41i32, 99i32)` on the inherited default method MUST still
    // reject non-callable `F` with `E-GENERIC-ARGUMENT`.
    check_rejected(
        &dir,
        "mapper_default_non_callable_rejected",
        r#"
trait Mapper<A> {
    fn apply<F: Fn^(A) -> i32>(self: Self^, value: A, f: F) -> i32 {
        let _ = self;
        return f(value);
    }
}

struct Node {
    bias: i32,
}

impl Mapper<i32> for Node {}

fn main() -> i32 {
    let n = Node { bias: 1 };
    return n.apply(41i32, 99i32);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 2. Wire version isolation: `WIRE_VERSION == 11` and stale prior payloads are rejected cleanly.
    assert_eq!(WIRE_VERSION, 11);
    let su = zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "ok", ok_src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty());
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "ok".to_string(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower mapper default program");
    let mut bytes = encode_module(&lowered.module);
    decode_module(&bytes).expect("v11 wire module must decode cleanly");
    // Rewrite version word (bytes 4..8) to old WIRE_VERSION = 10.
    bytes[4..8].copy_from_slice(&10u32.to_le_bytes());
    assert_eq!(
        decode_module(&bytes).err(),
        Some(WireError::UnsupportedVersion(10)),
        "v10 wire payload must be rejected by WIRE_VERSION=11 decoder"
    );

    // 3. Cross-version on-disk semantic cache isolation: verify on-disk `.zbase` records
    //    `SEMANTIC_CACHE_ABI_VERSION == 28` and `WIRE_VERSION == 11`, and tampering a cached
    //    `.zsem` payload's wire version back to v10 forces a clean miss+rebuild.
    let sem_cache = dir.join("sem-cache");
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..CompileOptions::default()
    };
    let cold = zil_driver::compile_path(&ok_path, &opts);
    assert_eq!(cold.status, ResultCategory::Success);
    assert!(!cold.cache_hit);

    let warm = zil_driver::compile_path(&ok_path, &opts);
    assert_eq!(warm.status, ResultCategory::Success);
    assert!(warm.cache_hit);

    // Verify `.zbase` header encodes ABI 28 + WIRE_VERSION 11, and rewrite every `.zsem` header
    // wire version (bytes 4..8) to stale v10; next build MUST miss cache and rebuild cleanly.
    let mut rewrote = 0usize;
    let mut checked_zbase = 0usize;
    for entry in std::fs::read_dir(&sem_cache)
        .expect("read sem_cache")
        .flatten()
    {
        let p = entry.path();
        match p.extension().and_then(|s| s.to_str()) {
            Some("zsem") => {
                let mut raw = std::fs::read(&p).expect("read zsem");
                assert!(raw.len() >= 8);
                assert_eq!(&raw[4..8], &11u32.to_le_bytes());
                raw[4..8].copy_from_slice(&10u32.to_le_bytes());
                std::fs::write(&p, raw).expect("write stale v10 zsem");
                rewrote += 1;
            }
            Some("zbase") => {
                let raw = std::fs::read(&p).expect("read zbase");
                assert!(raw.len() >= 12);
                assert_eq!(&raw[0..4], b"ZBAS");
                assert_eq!(&raw[4..8], &28u32.to_le_bytes());
                assert_eq!(&raw[8..12], &11u32.to_le_bytes());
                checked_zbase += 1;
            }
            _ => {}
        }
    }
    assert!(rewrote > 0, "expected at least one .zsem snapshot on disk");
    assert!(
        checked_zbase > 0,
        "expected at least one .zbase baseline on disk"
    );
    let after_stale = zil_driver::compile_path(&ok_path, &opts);
    assert_eq!(after_stale.status, ResultCategory::Success);
    assert!(
        !after_stale.cache_hit,
        "stale v10 `.zsem` snapshot must never produce a cache hit under WIRE_VERSION=11 / ABI=28"
    );
}
