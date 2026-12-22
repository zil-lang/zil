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

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code_prefix: &str) {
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
        report
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with(expected_code_prefix)),
        "expected `{name}` diagnostic starting with `{expected_code_prefix}`, got {:?}",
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
import std.iter

struct Transform<F: Fn^(i32) -> _> {
    f: F;
}

fn apply_transform<F>(t: Transform<F>^, x: i32) -> F.Output {
    return (t.f)(x)
}

fn triple_to_i64(x: i32) -> i64 => i64(x) * 3

fn main() -> i32 {
    // 1. Custom struct using `-> _` + `F.Output` + Implied Bounds on `apply_transform`.
    let t1 = Transform { f: x => x * 2 + 1 }
    let r1 = apply_transform(t1^, 10) // 21

    // 2. Named function item satisfying `Fn^(i32) -> _` with i64 output.
    let t2 = Transform { f: triple_to_i64 }
    let r2 = apply_transform(t2^, 7) // 21i64

    // 3. Refreshed `std.iter.Map<I, F>` with untyped closure and type-changing pipeline.
    let data = [1i32, 2i32, 3i32, 4i32]
    let filtered = iter.filter(iter.slice_iter(data[..]^), x => x.* % 2 == 0)
    let mapped = iter.map(filtered, x => i64(x) * 10)
    var sum: i64 = 0
    for v in mapped {
        sum += v
    }
    // filtered = [2, 4] => mapped = [20, 40] => sum = 60.

    // 4. Named function passed directly to `iter.map`.
    let mapped2 = iter.map(iter.slice_iter(data[..]^), triple_to_i64)
    var sum2: i64 = 0
    for v in mapped2 {
        sum2 += v
    }
    // (1+2+3+4)*3 = 30.

    if r1 == 21 && r2 == 21i64 && sum == 60i64 && sum2 == 30i64 {
        return 0
    }
    return 1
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
    return x => x + 1
}
fn main() -> i32 { return 0 }
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: conflicting multiple callable bounds on one type param rejected.
    check_rejected(
        &dir,
        "conflicting_callable_bounds",
        r#"
fn bad<F: Fn^(i32) -> i32 + Fn^(i64) -> i64>(f: F) -> i32 {
    return f(1)
}
fn main() -> i32 { return 0 }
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
import std.cmp

pub struct SortedBox<T: cmp.Ord> {
    pub item: T;
}

impl<T> SortedBox<T> {
    pub fn is_less_than(self: Self^, other: SortedBox<T>^) -> bool {
        return cmp.is_less(self.item.cmp(other.item^))
    }
}
"#,
    );
    let entry = write_source(
        &dir,
        "src/main.zil",
        r#"
import std.cmp
import std.iter
import ordered

trait CheckEqual {
    fn same_as(self: Self^, other: Self^) -> bool;
}

// Trait impl inherits `T: cmp.Ord` (and supertrait `cmp.Eq`) from `ordered.SortedBox<T>`.
impl<T> CheckEqual for ordered.SortedBox<T> {
    fn same_as(self: Self^, other: Self^) -> bool {
        return self.item.eq(other.item^)
    }
}

// Parameter-position implied bound across modules (no `T: cmp.Ord` repeated!).
fn boxes_ordered<T>(a: ordered.SortedBox<T>^, b: ordered.SortedBox<T>^) -> bool {
    return cmp.is_less(a.item.cmp(b.item^)) && !a.item.eq(b.item^)
}

// Return-position implied bound across modules (no `T: cmp.Ord` repeated!).
fn make_checked_box<T>(x: T) -> ordered.SortedBox<T> {
    if !x.eq(x^) {
        return ordered.SortedBox::<T> { item: x }
    }
    return ordered.SortedBox::<T> { item: x }
}

// Swapped type parameter order in `iter.Map<B, A>` verifies positional substitution.
fn sum_swapped<A, B>(var m: iter.Map<B, A>) -> i64 where A: Fn~(B.Item) -> i64 {
    var total: i64 = 0
    for v in m {
        total += v
    }
    return total
}

// Bounded cyclic nominal ADT header must terminate cleanly without infinite expansion.
trait SelfRef<X> {
    fn ping(self: Self^) -> i32;
}
struct Loop<T: SelfRef<Loop<T>>> {
    v: i32;
}
fn read_loop<T>(l: Loop<T>^) -> i32 {
    return l.v
}

fn main() -> i32 {
    let a = make_checked_box(10i32)
    let b = make_checked_box(20i32)
    let c = make_checked_box(10i32)
    if !boxes_ordered(a^, b^) { return 1 }
    if !a.is_less_than(b^) { return 2 }
    if !a.same_as(c^) { return 3 }
    if a.same_as(b^) { return 4 }

    let arr = [2i32, 3i32, 4i32]
    let m = iter.map(iter.slice_iter(arr[..]^), x => i64(x) * 5)
    if sum_swapped(m) != 45i64 { return 5 }

    return 0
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
import std.cmp

struct SortedBox<T: cmp.Ord> { pub item: T }
fn check_box<T>(b: SortedBox<T>^) -> bool { return b.item.eq(b.item^) }
struct NoOrd { x: i32 }

fn main() -> i32 {
    let s = SortedBox { item: NoOrd { x: 1 } }
    let _ = check_box(s^)
    return 0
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
    return x.score()
}
fn main() -> i32 { return 0 }
"#,
        "E-",
    );

    // Negative 3: Private-field inference is strictly forbidden (`spec/traits.md §4`).
    check_rejected(
        &neg_dir,
        "forbid_private_field_infer",
        r#"
import std.cmp

struct SortedBox<T: cmp.Ord> { pub item: T }
struct Wrapper<T> { inner: SortedBox<T> }

fn bad<T>(w: Wrapper<T>^) -> bool {
    return w.inner.item.eq(w.inner.item^)
}
fn main() -> i32 { return 0 }
"#,
        "E-",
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
    pub dummy: i32;
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    if a.eq(b) { return 0 }
    return a.cmp(b)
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
    pub dummy: i32;
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    let _ = s
    let _ = b
    return a.other()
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
    pub dummy: i32;
}
pub fn first<T>(s: SortedSet<T>^) -> i32 {
    return s.dummy
}
pub fn compare_all<T>(s: SortedSet<T>^, a: T^, b: T^) -> i32 {
    let _ = s
    let _ = a
    let _ = b
    return 0
}
"#;

    let m1 = parse_ok(src_v1);
    let m2 = parse_ok(src_v2_changed);
    let m3 = parse_ok(src_v3_weakened);

    let sig1 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m1,
        }],
        0,
        src_v1,
    )
    .expect("extract sig1");
    let sig2 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m2,
        }],
        0,
        src_v2_changed,
    )
    .expect("extract sig2");
    let sig3 = extract_effective_signature(
        &[ModuleInput {
            path: "pkg".to_string(),
            ast: &m3,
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
        return Self.tag() + self.sound()
    }
}

struct Dog { energy: i32 }
struct Cat { energy: i32 }

impl Animal for Dog {
    fn tag() -> i32 { return 100 }
    fn sound(self: Self^) -> i32 with sync { return self.energy + 1 }
    fn feed(self: Self~, delta: i32) -> i32 {
        self.energy += delta
        return self.energy
    }
    fn clone_self(self: Self^) -> Self { return Dog { energy: self.energy } }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy) }
}

impl Animal for Cat {
    fn tag() -> i32 { return 200 }
    fn sound(self: Self^) -> i32 with sync { return self.energy + 2 }
    fn feed(self: Self~, delta: i32) -> i32 {
        self.energy += delta * 2
        return self.energy
    }
    fn clone_self(self: Self^) -> Self { return Cat { energy: self.energy } }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy + 10) }
}

// Static generic can call ALL methods including `clone_self` and generic `visit`.
fn static_use<T: Animal>(a: T^) -> i32 {
    let copy = a.clone_self()
    let visited = copy.visit(x => x * 2)
    return visited + a.tagged_sound()
}

// Shared `Box<dyn Animal>^` calls `with sync` slot 0 inside `sync {}` and default slot 2.
fn dyn_shared(a: Box<dyn Animal>^) -> i32 {
    let s = sync { a.sound() }
    return s + a.tagged_sound()
}

// Exclusive `Box<dyn Animal>~` calls both `self^` and `self~` dispatchable slots.
fn dyn_exclusive(a: Box<dyn Animal>~, delta: i32) -> i32 {
    let fed = a.feed(delta)
    return fed + a.tagged_sound()
}

fn main() -> i32 {
    let dog = Dog { energy: 10 }

    // Static generic exercises non-dyn methods (`clone_self`, `visit`) + default `tagged_sound`.
    let st = static_use(dog^) // 20 + (100 + 11) = 131
    if st != 131 { return 1 }

    var bdog = box_new::<dyn Animal>(Dog { energy: 10 }) match {
        .ok(b) => b,
        .err(_) => { return 10 }
    }
    var bcat = box_new::<dyn Animal>(Cat { energy: 5 }) match {
        .ok(b) => b,
        .err(_) => { return 11 }
    }

    // Shared `Box<dyn Animal>^` heterogeneous dispatch.
    let d1 = dyn_shared(bdog^) // 11 + 111 = 122
    let d2 = dyn_shared(bcat^) // 7 + 207 = 214
    if d1 != 122 || d2 != 214 { return 2 }

    // Exclusive `Box<dyn Animal>~` dispatch.
    let e1 = dyn_exclusive(bdog~, 4) // energy=14 => 14 + (100 + 15) = 129
    let e2 = dyn_exclusive(bcat~, 3) // energy=11 => 11 + (200 + 13) = 224
    if e1 != 129 || e2 != 224 { return 3 }

    // Direct `Box<dyn Animal>` dispatch + clean Drop.
    let boxed_res = box_new::<dyn Animal>(Dog { energy: 20 })
    boxed_res match {
        .ok(b_in) => {
            var b = b_in
            let v1 = sync { b.sound() } // 21
            let v2 = b.feed(5) // 25
            let v3 = b.tagged_sound() // 126
            if v1 != 21 || v2 != 25 || v3 != 126 { return 4 }
        },
        .err(_) => { return 5 }
    }

    return 0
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
struct Dog { energy: i32 }
impl Animal for Dog {
    fn tag() -> i32 { return 1 }
    fn sound(self: Self^) -> i32 with sync { return self.energy }
    fn feed(self: Self~, delta: i32) -> i32 { self.energy += delta; return self.energy }
    fn clone_self(self: Self^) -> Self { return Dog { energy: self.energy } }
    fn visit<F: Fn^(i32) -> i32>(self: Self^, cb: F) -> i32 { return cb(self.energy) }
}
"#;

    // Negative 1: Calling `clone_self` (returns `Self`) on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_clone",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ let _ = a.clone_self(); return 0 }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: Calling generic `visit` on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_generic",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.visit(x => x) }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 3: Calling static `tag` on `dyn Animal^` rejected.
    check_rejected(
        &neg,
        "dyn_call_static",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.tag() }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-GENERIC-ARGUMENT",
    );

    // Negative 4: Tier-3 receiver check — `dyn Animal^` cannot call `self~` method `feed`.
    check_rejected(
        &neg,
        "dyn_shared_calls_mut",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal^) -> i32 {{ return a.feed(1) }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-",
    );

    // Negative 5: Compact slot `sync_only` check — `feed` (non-`with sync`) rejected inside `sync {}`.
    check_rejected(
        &neg,
        "dyn_non_sync_in_sync_block",
        &format!(
            "{shared_trait}\nfn bad(a: dyn Animal~) -> i32 {{ return sync {{ a.feed(1) }} }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-",
    );

    // Negative 6: No implicit opening `dyn Animal^` -> `#Animal^`.
    check_rejected(
        &neg,
        "no_dyn_to_static_open",
        &format!(
            "{shared_trait}\nfn render(x: #Animal^) -> i32 {{ return x.sound() }}\nfn bad(a: dyn Animal^) -> i32 {{ return render(a) }}\nfn main() -> i32 {{ return 0 }}\n"
        ),
        "E-",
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
    let _ = x
    return 0
}
fn main() -> i32 { return 0 }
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
    let _ = x
    return 0
}
fn main() -> i32 { return 0 }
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
import std.cmp
import std.iter
import std.pod_hash_map
import std.pod_hash_set

struct Key {
    pub hi: i32;
    pub lo: i32;
}

impl cmp.Eq for Key {
    fn eq(self: Self^, other: Self^) -> bool {
        return self.hi == other.hi && self.lo == other.lo
    }
}

impl cmp.Ord for Key {
    fn cmp(self: Self^, other: Self^) -> cmp.Ordering {
        if self.hi < other.hi { return cmp.Ordering.Less() }
        if self.hi > other.hi { return cmp.Ordering.Greater() }
        if self.lo < other.lo { return cmp.Ordering.Less() }
        if self.lo > other.lo { return cmp.Ordering.Greater() }
        return cmp.Ordering.Equal()
    }
}

impl cmp.Hash for Key {
    fn hash(self: Self^) -> i64 {
        return i64(self.hi) * 31 + i64(self.lo)
    }
}

fn main() -> i32 {
    // 1. Primitive `Eq`, `Ord`, `Hash` checks.
    let a = 10i32
    let b = 20i32
    if !a.eq(10i32^) || a.eq(b^) { return 1 }
    if !cmp.is_less(a.cmp(b^)) { return 2 }
    if !cmp.is_greater(b.cmp(a^)) { return 3 }
    if !cmp.is_equal(a.cmp(10i32^)) { return 4 }

    let u1 = 123456789u64
    let u2 = 123456789u64
    if !u1.eq(u2^) || u1.hash() != u2.hash() { return 5 }

    // 2. `std.iter.sort_unstable` using `std.cmp.Ord` on primitives and custom `Key`.
    var nums = [40i32, 10i32, 30i32, 20i32]
    iter.sort_unstable(nums[..]~)
    if nums[0] != 10 || nums[1] != 20 || nums[2] != 30 || nums[3] != 40 { return 6 }

    var keys = [
        Key { hi: 2, lo: 1 },
        Key { hi: 1, lo: 5 },
        Key { hi: 1, lo: 2 },
    ]
    iter.sort_unstable(keys[..]~)
    if keys[0].hi != 1 || keys[0].lo != 2 { return 7 }
    if keys[1].hi != 1 || keys[1].lo != 5 { return 8 }
    if keys[2].hi != 2 || keys[2].lo != 1 { return 9 }

    // 3. Protocol-driven `PodHashMap` (zero callback arguments!).
    var map = pod_hash_map.with_capacity::<Key, i64>(2) match {
        .ok(m) => m,
        .err(_) => { return 10 }
    }
    let k1 = Key { hi: 1, lo: 2 }
    let k2 = Key { hi: 3, lo: 4 }
    let k3 = Key { hi: 5, lo: 6 }
    let _ = pod_hash_map.insert_growing_eq(map~, k1, 100i64) match { .ok(v) => v, .err(_) => { return 11 } }
    let _ = pod_hash_map.insert_growing_eq(map~, k2, 200i64) match { .ok(v) => v, .err(_) => { return 12 } }
    let _ = pod_hash_map.insert_growing_eq(map~, k3, 300i64) match { .ok(v) => v, .err(_) => { return 13 } }
    if pod_hash_map.len(map^) != 3 { return 14 }
    let got2 = pod_hash_map.get_eq(map^, k2) match {
        Option.Some(v) => v,
        Option.None() => { return 15 }
    }
    if got2 != 200i64 { return 16 }
    let rem = pod_hash_map.remove_eq(map~, k1) match {
        .ok(Option.Some(v)) => v,
        _ => { return 17 }
    }
    if rem != 100i64 || pod_hash_map.len(map^) != 2 { return 18 }

    // 4. Protocol-driven `PodHashSet` (zero callback arguments!).
    var set = pod_hash_set.with_capacity::<i64>(2) match {
        .ok(s) => s,
        .err(_) => { return 19 }
    }
    let ins1 = pod_hash_set.insert_growing_eq(set~, 42i64) match { .ok(v) => v, .err(_) => { return 20 } }
    let ins2 = pod_hash_set.insert_growing_eq(set~, 42i64) match { .ok(v) => v, .err(_) => { return 21 } }
    let ins3 = pod_hash_set.insert_growing_eq(set~, 99i64) match { .ok(v) => v, .err(_) => { return 22 } }
    let ins4 = pod_hash_set.insert_growing_eq(set~, 7i64) match { .ok(v) => v, .err(_) => { return 23 } }
    if !ins1 || ins2 || !ins3 || !ins4 { return 24 }
    if !pod_hash_set.contains_eq(set^, 42i64) || !pod_hash_set.contains_eq(set^, 99i64) { return 25 }
    if pod_hash_set.contains_eq(set^, 123i64) { return 26 }
    let rm_ok = pod_hash_set.remove_eq(set~, 99i64) match { .ok(v) => v, .err(_) => { return 27 } }
    if !rm_ok || pod_hash_set.contains_eq(set^, 99i64) { return 28 }

    return 0
}
"#,
    );
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
}
