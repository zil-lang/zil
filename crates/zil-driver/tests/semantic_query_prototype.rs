use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, DiagnosticOutcome, ExecutionProfile,
    InputError, InputFileState, InputSource, InputView, OverlayEntry, OverlayInputView,
    SemanticQueryOptions, SemanticQueryOutcome, SemanticQueryStats, SemanticQueryStatus,
    SymbolKind, normalize_input_path,
};

fn offset_of(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("needle `{needle}` not found in:\n{text}"))
}

fn offset_of_nth(text: &str, needle: &str, nth: usize) -> usize {
    let mut from = 0usize;
    for i in 0..=nth {
        let pos = text[from..]
            .find(needle)
            .unwrap_or_else(|| panic!("occurrence #{i} of `{needle}` not found in:\n{text}"));
        let abs = from + pos;
        if i == nth {
            return abs;
        }
        from = abs + needle.len();
    }
    unreachable!()
}

fn span_text(text: &str, span: zil_base::Span) -> &str {
    &text[span.start..span.end]
}

#[test]
fn e7_definition_and_hover_across_modules_vars_fns_types_fields_methods_imports() {
    let root = PathBuf::from("/virtual/e7_full");
    let main_path = root.join("main.zil");
    let model_path = root.join("model.zil");
    let other_path = root.join("other.zil");

    let model_src = r#"pub struct Point {
    pub x: i32,
    pub y: i32,

    pub fn sum(self^) -> i32 {
        return self.x + self.y;
    }
}

pub struct Pair<A, B> {
    pub first: A,
    pub second: B,
}

pub enum Color {
    Red,
    Blue,
}

pub fn identity<T>(v: T) -> T {
    return v;
}

pub fn compute(p: Point) -> i32 {
    return p.sum();
}
"#;

    let other_src = r#"pub struct Point {
    pub x: bool,
}

pub fn compute(p: Point) -> bool {
    return p.x;
}
"#;

    let main_src = r#"import model;
import other;

pub fn main() -> i32 {
    let pt: model.Point = model.Point { x: 10, y: 32 };
    let op: other.Point = other.Point { x: true };
    let _flag = other.compute(op);
    let pair = model.Pair { first: pt.x, second: true };
    let echoed = model.identity(pair.first);
    let c = model.Color.Red;
    let bonus = c match {
        model.Color.Red => pt.sum(),
        model.Color.Blue => 0,
    };
    return model.compute(pt) + echoed + bonus;
}
"#;

    let view = OverlayInputView::memory_only(
        1,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (model_path.clone(), OverlayEntry::text(model_src, Some(1))),
            (other_path.clone(), OverlayEntry::text(other_src, Some(1))),
        ],
    );

    let mut session = CompilationSession::new();
    let opts = SemanticQueryOptions::fast(CompileOptions::default());
    let snap = match session.semantic_query_snapshot(&main_path, &view, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => {
            assert!(!reused);
            snapshot
        }
        other => panic!("expected Ready snapshot, got {other:?}"),
    };
    assert_eq!(
        snap.status,
        SemanticQueryStatus::TypedUnverified,
        "diagnostics: {:?}",
        snap.diagnostics
    );

    let main_fid = snap.file_id_for_path(&main_path).expect("main file id");
    let model_fid = snap.file_id_for_path(&model_path).expect("model file id");
    let other_fid = snap.file_id_for_path(&other_path).expect("other file id");

    // 1. Import definition -> jumps to target module file.
    let imp_off = offset_of(main_src, "import model;") + "import ".len();
    let imp_def = snap
        .definition_at(main_fid, imp_off)
        .expect("import model definition");
    assert_eq!(imp_def.symbol.kind, SymbolKind::Module);
    assert_eq!(imp_def.target.file, model_fid);

    // 2. Cross-module same-name types (`model.Point` vs `other.Point`) have distinct SymbolIds & targets.
    let mp_off = offset_of(main_src, "model.Point") + "model.".len();
    let op_off = offset_of(main_src, "other.Point") + "other.".len();
    let mp_def = snap
        .definition_at(main_fid, mp_off)
        .expect("model.Point def");
    let op_def = snap
        .definition_at(main_fid, op_off)
        .expect("other.Point def");
    assert_eq!(mp_def.target.file, model_fid);
    assert_eq!(op_def.target.file, other_fid);
    assert_ne!(mp_def.symbol, op_def.symbol);
    assert_eq!(mp_def.symbol.module_path, "model");
    assert_eq!(op_def.symbol.module_path, "other");
    assert_eq!(span_text(model_src, mp_def.target.selection_span), "Point");

    // 3. Cross-module same-name functions (`model.compute` vs `other.compute`) have distinct SymbolIds.
    let mc_off = offset_of(main_src, "model.compute") + "model.".len();
    let oc_off = offset_of(main_src, "other.compute") + "other.".len();
    let mc_def = snap
        .definition_at(main_fid, mc_off)
        .expect("model.compute def");
    let oc_def = snap
        .definition_at(main_fid, oc_off)
        .expect("other.compute def");
    assert_eq!(mc_def.target.file, model_fid);
    assert_eq!(oc_def.target.file, other_fid);
    assert_ne!(mc_def.symbol, oc_def.symbol);
    assert_eq!(mc_def.symbol.kind, SymbolKind::Function);

    // 4. Local variable vs field disambiguation on `pt.x`.
    let ptx_base = offset_of(main_src, "pt.x");
    let pt_def = snap
        .definition_at(main_fid, ptx_base)
        .expect("pt local def");
    assert_eq!(pt_def.symbol.kind, SymbolKind::Local);
    assert_eq!(pt_def.target.file, main_fid);
    assert_eq!(span_text(main_src, pt_def.target.selection_span), "pt");
    let pt_hover = snap.hover_at(main_fid, ptx_base).expect("pt hover");
    assert_eq!(pt_hover.ty, "Point");

    let x_field_def = snap
        .definition_at(main_fid, ptx_base + "pt.".len())
        .expect("pt.x field def");
    assert_eq!(x_field_def.symbol.kind, SymbolKind::Field);
    assert_eq!(x_field_def.target.file, model_fid);
    assert_eq!(span_text(model_src, x_field_def.target.selection_span), "x");
    let x_ty = snap
        .type_at(main_fid, ptx_base + "pt.".len())
        .expect("pt.x type");
    assert_eq!(x_ty.ty, "i32");

    // 5. Method call `pt.sum()` -> jumps to `Point::sum` in `model.zil` with signature.
    let sum_off = offset_of(main_src, "pt.sum()") + "pt.".len();
    let sum_def = snap.definition_at(main_fid, sum_off).expect("pt.sum def");
    assert_eq!(sum_def.symbol.kind, SymbolKind::Method);
    assert_eq!(sum_def.target.file, model_fid);
    assert_eq!(span_text(model_src, sum_def.target.selection_span), "sum");
    let sum_hover = snap.hover_at(main_fid, sum_off).expect("pt.sum hover");
    assert!(
        sum_hover.label.contains("fn sum(") && sum_hover.label.contains("-> i32"),
        "unexpected method hover: {sum_hover:?}"
    );

    // 6. Generic function call `model.identity(pair.first)` -> concrete instantiation `T = i32`.
    let id_off = offset_of(main_src, "model.identity") + "model.".len();
    let id_def = snap.definition_at(main_fid, id_off).expect("identity def");
    assert_eq!(id_def.target.file, model_fid);
    let inst = id_def
        .instantiation
        .as_ref()
        .expect("expected generic instantiation on identity<i32>");
    assert_eq!(inst.param_names, vec!["T".to_owned()]);
    assert_eq!(inst.type_args, vec!["i32".to_owned()]);
    let id_hover = snap.hover_at(main_fid, id_off).expect("identity hover");
    assert!(
        id_hover.label.contains("fn identity<i32>(v: i32) -> i32"),
        "unexpected generic hover: {id_hover:?}"
    );

    // 7. Generic struct literal `model.Pair { first: ... }` -> field def & generic args `<A = i32, B = bool>`.
    let pair_off = offset_of(main_src, "model.Pair") + "model.".len();
    let pair_def = snap.definition_at(main_fid, pair_off).expect("Pair def");
    assert_eq!(pair_def.target.file, model_fid);
    let pair_inst = pair_def
        .instantiation
        .as_ref()
        .expect("expected Pair<i32, bool> instantiation");
    assert_eq!(pair_inst.param_names, vec!["A".to_owned(), "B".to_owned()]);
    assert_eq!(
        pair_inst.type_args,
        vec!["i32".to_owned(), "bool".to_owned()]
    );
    let first_field_off = offset_of(main_src, "first: pt.x");
    let first_field_def = snap
        .definition_at(main_fid, first_field_off)
        .expect("Pair.first literal field def");
    assert_eq!(first_field_def.symbol.kind, SymbolKind::Field);
    assert_eq!(first_field_def.target.file, model_fid);
    assert_eq!(
        span_text(model_src, first_field_def.target.selection_span),
        "first"
    );

    // 8. Enum variant `model.Color.Red` -> jumps to `Color::Red` in `model.zil`.
    let red_off = offset_of(main_src, "model.Color.Red") + "model.Color.".len();
    let red_def = snap
        .definition_at(main_fid, red_off)
        .expect("Color.Red def");
    assert_eq!(red_def.symbol.kind, SymbolKind::EnumVariant);
    assert_eq!(red_def.target.file, model_fid);
    assert_eq!(span_text(model_src, red_def.target.selection_span), "Red");
}

#[test]
fn e7_lexical_shadowing_and_closure_capture_distinguish_symbols_and_types() {
    let main_path = PathBuf::from("/virtual/e7_shadow/main.zil");
    let main_src = r#"pub fn shadow(x: i32) -> bool {
    let a = x + 1;
    let f = (n: i32) => n + a;
    let _r = f(x);
    {
        let x = true;
        return x;
    }
}

pub fn main() -> i32 {
    if shadow(5) { return 1; } else { return 0; }
}
"#;
    let view = OverlayInputView::memory_only(
        1,
        [(main_path.clone(), OverlayEntry::text(main_src, Some(1)))],
    );
    let mut session = CompilationSession::new();
    let snap = match session.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(
        snap.diagnostics.is_empty(),
        "diagnostics: {:?}",
        snap.diagnostics
    );
    let fid = snap.file_id_for_path(&main_path).expect("main fid");

    // Outer `x` in `x + 1` -> parameter `x: i32`.
    let outer_x_off = offset_of(main_src, "x + 1");
    let outer_def = snap.definition_at(fid, outer_x_off).expect("outer x def");
    let outer_ty = snap.type_at(fid, outer_x_off).expect("outer x ty");
    assert_eq!(outer_def.symbol.kind, SymbolKind::Param);
    assert_eq!(outer_ty.ty, "i32");

    // Shadowed inner `x` in `return x;` -> inner `let x = true` (`bool`), distinct SymbolId & span!
    let inner_x_off = offset_of(main_src, "return x;") + "return ".len();
    let inner_def = snap.definition_at(fid, inner_x_off).expect("inner x def");
    let inner_ty = snap.type_at(fid, inner_x_off).expect("inner x ty");
    assert_eq!(inner_def.symbol.kind, SymbolKind::Local);
    assert_eq!(inner_ty.ty, "bool");
    assert_ne!(outer_def.symbol, inner_def.symbol);
    assert_ne!(
        outer_def.target.selection_span,
        inner_def.target.selection_span
    );

    // Closure capture `a` in `n + a` -> jumps to outer `let a = x + 1`.
    let cap_a_off = offset_of(main_src, "n + a") + "n + ".len();
    let cap_def = snap.definition_at(fid, cap_a_off).expect("captured a def");
    let let_a_off = offset_of_nth(main_src, "let a", 0) + "let ".len();
    assert_eq!(cap_def.symbol.kind, SymbolKind::Local);
    assert_eq!(cap_def.target.selection_span.start, let_a_off);
    assert_eq!(snap.type_at(fid, cap_a_off).expect("a ty").ty, "i32");
}

#[test]
fn e7_partial_errors_preserve_navigation_and_strictly_separate_verified_status() {
    let main_path = PathBuf::from("/virtual/e7_partial/main.zil");

    // Case 1: local type error inside `broken`, while `healthy` and valid parts of `broken` still resolve.
    let partial_src = r#"pub struct Boxed {
    pub val: i32,
}

pub fn healthy(b: Boxed) -> i32 {
    return b.val;
}

pub fn broken() -> i32 {
    let b = Boxed { val: 7 };
    let bad: i32 = true;
    return b.val;
}

pub fn main() -> i32 {
    return broken();
}
"#;
    let v_partial = OverlayInputView::memory_only(
        1,
        [(main_path.clone(), OverlayEntry::text(partial_src, Some(1)))],
    );
    let mut session = CompilationSession::new();
    let snap_partial = match session.semantic_query_snapshot(
        &main_path,
        &v_partial,
        &SemanticQueryOptions::verified(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready PartialWithErrors, got {other:?}"),
    };
    assert_eq!(snap_partial.status, SemanticQueryStatus::PartialWithErrors);
    assert!(!snap_partial.is_verified());
    assert!(!snap_partial.diagnostics.is_empty());

    let fid = snap_partial.file_id_for_path(&main_path).expect("fid");
    // Navigation still works inside `broken()` AFTER the type error line!
    let broken_bval_off = offset_of_nth(partial_src, "b.val", 1) + "b.".len();
    let field_def = snap_partial
        .definition_at(fid, broken_bval_off)
        .expect("b.val field def inside errored function");
    assert_eq!(field_def.symbol.kind, SymbolKind::Field);
    assert_eq!(
        span_text(partial_src, field_def.target.selection_span),
        "val"
    );
    assert_eq!(
        snap_partial
            .type_at(fid, broken_bval_off)
            .expect("b.val ty")
            .ty,
        "i32"
    );

    // Case 2: type-clean program with a safety borrow conflict -> TypedUnverified (NEVER Verified!).
    let unsafe_src = r#"pub fn main() -> i32 {
    var x = 10;
    let p = x^;
    x = 11;
    return p.*;
}
"#;
    let v_unsafe = OverlayInputView::memory_only(
        2,
        [(main_path.clone(), OverlayEntry::text(unsafe_src, Some(2)))],
    );
    let snap_unsafe = match session.semantic_query_snapshot(
        &main_path,
        &v_unsafe,
        &SemanticQueryOptions::verified(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready TypedUnverified, got {other:?}"),
    };
    assert_eq!(snap_unsafe.status, SemanticQueryStatus::TypedUnverified);
    assert!(!snap_unsafe.is_verified());
    assert!(!snap_unsafe.diagnostics.is_empty());
    let p_off = offset_of(unsafe_src, "p.*");
    assert_eq!(snap_unsafe.type_at(fid, p_off).expect("p hover").ty, "i32^");

    // Case 3: clean safe program -> Verified when `verify = true`, TypedUnverified when `verify = false`.
    let clean_src = r#"pub fn main() -> i32 {
    let x = 42;
    return x;
}
"#;
    let v_clean = OverlayInputView::memory_only(
        3,
        [(main_path.clone(), OverlayEntry::text(clean_src, Some(3)))],
    );
    let snap_fast = match session.semantic_query_snapshot(
        &main_path,
        &v_clean,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready TypedUnverified, got {other:?}"),
    };
    assert_eq!(snap_fast.status, SemanticQueryStatus::TypedUnverified);
    assert!(!snap_fast.is_verified());

    let snap_verified = match session.semantic_query_snapshot(
        &main_path,
        &v_clean,
        &SemanticQueryOptions::verified(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready Verified, got {other:?}"),
    };
    assert_eq!(snap_verified.status, SemanticQueryStatus::Verified);
    assert!(snap_verified.is_verified());
    assert!(snap_verified.diagnostics.is_empty());
}

struct ToggleFaultView<'a> {
    inner: &'a dyn InputView,
    fault_path: PathBuf,
    enabled: &'a AtomicBool,
}

impl InputView for ToggleFaultView<'_> {
    fn revision(&self) -> u64 {
        self.inner.revision()
    }
    fn file_state(&self, path: &Path) -> InputFileState {
        self.inner.file_state(path)
    }
    fn is_dir(&self, path: &Path) -> bool {
        self.inner.is_dir(path)
    }
    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        if self.enabled.load(Ordering::SeqCst) && normalize_input_path(path) == self.fault_path {
            return Err(InputError::Io("injected read failure".to_owned()));
        }
        self.inner.read_file(path, max_bytes)
    }
}

#[test]
fn e7_incremental_reuse_invalidation_cancellation_and_io_fault_isolation() {
    let root = PathBuf::from("/virtual/e7_lifecycle");
    let main_path = root.join("main.zil");
    let dep_path = root.join("dep.zil");

    let main_src = "import dep;\npub fn main() -> i32 { let v = dep.val(); return 0; }\n";
    let dep_v1 = "pub fn val() -> i32 { return 1; }\n";
    let dep_v2 = "pub fn val() -> bool { return true; }\n";

    let view1 = OverlayInputView::memory_only(
        10,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_v1, Some(1))),
        ],
    );
    let mut session = CompilationSession::new();
    let opts = SemanticQueryOptions::fast(CompileOptions::default());

    // 1. Initial build -> reused == false.
    let (s1, r1) = match session.semantic_query_snapshot(&main_path, &view1, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(!r1);
    assert_eq!(s1.revision, 10);

    // 2. Identical snapshot -> reused == true AND exact Arc pointer reuse!
    let (s2, r2) = match session.semantic_query_snapshot(&main_path, &view1, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(r2);
    assert!(Arc::ptr_eq(&s1, &s2));

    // 3. Unrelated workspace revision bump (same observed files) -> reused == true with updated revision.
    let view1_rev11 = OverlayInputView::memory_only(
        11,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_v1, Some(1))),
        ],
    );
    let (s3, r3) = match session.semantic_query_snapshot(&main_path, &view1_rev11, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(r3);
    assert_eq!(s3.revision, 11);
    assert!(!s1.is_valid_for(s3.revision, s3.snapshot_fingerprint));

    // 4. Editing observed dependency invalidates cache (`reused == false`) & updates inferred type!
    let view2 = OverlayInputView::memory_only(
        12,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_v2, Some(2))),
        ],
    );
    let (s4, r4) = match session.semantic_query_snapshot(&main_path, &view2, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(!r4);
    assert_eq!(s4.revision, 12);
    let fid = s4.file_id_for_path(&main_path).expect("main fid");
    let v_off = offset_of(main_src, "let v") + "let ".len();
    assert_eq!(s1.type_at(fid, v_off).expect("v1 ty").ty, "i32");
    assert_eq!(s4.type_at(fid, v_off).expect("v2 ty").ty, "bool");

    // 5. Cancellation returns Cancelled cleanly without polluting cache.
    let token = CancellationToken::new();
    token.cancel();
    let cancel_opts = SemanticQueryOptions::fast(CompileOptions {
        cancellation: token,
        ..CompileOptions::default()
    });
    assert!(matches!(
        session.semantic_query_snapshot(&main_path, &view2, &cancel_opts),
        SemanticQueryOutcome::Cancelled
    ));

    // 6. Transient I/O fault returns NonCommittable InternalError and leaves prior cache intact.
    let fault_on = AtomicBool::new(true);
    let fault_view = ToggleFaultView {
        inner: &view2,
        fault_path: normalize_input_path(&dep_path),
        enabled: &fault_on,
    };
    match session.semantic_query_snapshot(&main_path, &fault_view, &opts) {
        SemanticQueryOutcome::NonCommittable { outcome, .. } => {
            assert_eq!(outcome, DiagnosticOutcome::InternalError);
        }
        other => panic!("expected NonCommittable on I/O fault, got {other:?}"),
    }
    fault_on.store(false, Ordering::SeqCst);
    let (s5, r5) = match session.semantic_query_snapshot(&main_path, &fault_view, &opts) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected cache recovery after I/O fault, got {other:?}"),
    };
    assert!(r5);
    assert!(Arc::ptr_eq(&s4, &s5));
}

struct InterruptOnNthRead<'a> {
    inner: &'a dyn InputView,
    token: CancellationToken,
    reads: AtomicUsize,
    cancel_at: usize,
}

impl InputView for InterruptOnNthRead<'_> {
    fn revision(&self) -> u64 {
        self.inner.revision()
    }
    fn file_state(&self, p: &Path) -> InputFileState {
        self.inner.file_state(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn read_file(&self, p: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        let out = self.inner.read_file(p, max_bytes);
        if self.reads.fetch_add(1, Ordering::SeqCst) + 1 == self.cancel_at {
            self.token.cancel();
        }
        out
    }
}

#[test]
fn e7_1_config_identity_warm_matches_cold() {
    let main_path = PathBuf::from("/virtual/e7_1/main.zil");
    let src = "pub fn val() -> i32 { 42 }\npub fn main() -> i32 { val() }\n";
    let view =
        OverlayInputView::memory_only(1, [(main_path.clone(), OverlayEntry::text(src, Some(1)))]);

    let mut warm = CompilationSession::new();
    let native_ok = match warm.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::verified(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected verified Native snapshot, got {other:?}"),
    };
    assert!(native_ok.is_verified());

    // 1. Native -> Managed must miss Native cache and match cold Managed (`TypedUnverified`, not `Verified`).
    let managed = || {
        SemanticQueryOptions::verified(CompileOptions {
            profile: ExecutionProfile::Managed,
            ..CompileOptions::default()
        })
    };
    let (warm_managed, reused_managed) =
        match warm.semantic_query_snapshot(&main_path, &view, &managed()) {
            SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
            other => panic!("expected Ready Managed snapshot, got {other:?}"),
        };
    let (cold_managed, _) =
        match CompilationSession::new().semantic_query_snapshot(&main_path, &view, &managed()) {
            SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
            other => panic!("expected Ready cold Managed snapshot, got {other:?}"),
        };
    assert!(!reused_managed);
    assert_eq!(warm_managed.status, cold_managed.status);
    assert!(!warm_managed.is_verified());

    // 2. Lowering `max_functions = 1` must miss default cache and match cold `ResourceLimit`.
    let limited = || {
        let mut o = SemanticQueryOptions::verified(CompileOptions::default());
        o.compile.limits.max_functions = 1;
        o
    };
    assert!(matches!(
        warm.semantic_query_snapshot(&main_path, &view, &limited()),
        SemanticQueryOutcome::NonCommittable {
            outcome: DiagnosticOutcome::ResourceLimit,
            ..
        }
    ));
    assert!(matches!(
        CompilationSession::new().semantic_query_snapshot(&main_path, &view, &limited()),
        SemanticQueryOutcome::NonCommittable {
            outcome: DiagnosticOutcome::ResourceLimit,
            ..
        }
    ));
}

#[test]
fn e7_2_cancel_on_cache_or_final_read_and_resource_limits() {
    let main_path = PathBuf::from("/virtual/e7_2/main.zil");
    let src = "pub fn main() -> i32 { 1 }\n";
    let view =
        OverlayInputView::memory_only(1, [(main_path.clone(), OverlayEntry::text(src, Some(1)))]);

    // 1. Cancel triggered during warm-cache re-read MUST return Cancelled.
    let mut s_warm = CompilationSession::new();
    let _ = s_warm.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    );
    let opts = SemanticQueryOptions::fast(CompileOptions::default());
    let iv_warm = InterruptOnNthRead {
        inner: &view,
        token: opts.compile.cancellation.clone(),
        reads: AtomicUsize::new(0),
        cancel_at: 1,
    };
    assert!(matches!(
        s_warm.semantic_query_snapshot(&main_path, &iv_warm, &opts),
        SemanticQueryOutcome::Cancelled
    ));
    assert!(iv_warm.token.is_cancelled());

    // 2. Cancel triggered during cold-build final consistency read MUST return Cancelled
    //    AND MUST NOT populate cache.
    let probe = InterruptOnNthRead {
        inner: &view,
        token: CancellationToken::new(),
        reads: AtomicUsize::new(0),
        cancel_at: usize::MAX,
    };
    assert!(matches!(
        CompilationSession::new().semantic_query_snapshot(
            &main_path,
            &probe,
            &SemanticQueryOptions::fast(CompileOptions::default()),
        ),
        SemanticQueryOutcome::Ready { .. }
    ));
    let final_read_idx = probe.reads.load(Ordering::SeqCst);
    assert!(final_read_idx >= 2);

    let mut s_cold = CompilationSession::new();
    let opts_final = SemanticQueryOptions::fast(CompileOptions::default());
    let iv_final = InterruptOnNthRead {
        inner: &view,
        token: opts_final.compile.cancellation.clone(),
        reads: AtomicUsize::new(0),
        cancel_at: final_read_idx,
    };
    assert!(matches!(
        s_cold.semantic_query_snapshot(&main_path, &iv_final, &opts_final),
        SemanticQueryOutcome::Cancelled
    ));
    assert!(iv_final.token.is_cancelled());
    // Follow-up non-cancelled query must NOT see a cached entry from the cancelled build.
    match s_cold.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { reused, .. } => assert!(!reused),
        other => panic!("expected fresh Ready after cancelled build, got {other:?}"),
    }

    // 3. `max_tokens = 1` MUST classify as NonCommittable(ResourceLimit), never PartialWithErrors.
    let mut tok_opts = SemanticQueryOptions::fast(CompileOptions::default());
    tok_opts.compile.limits.max_tokens = 1;
    assert!(matches!(
        CompilationSession::new().semantic_query_snapshot(&main_path, &view, &tok_opts),
        SemanticQueryOutcome::NonCommittable {
            outcome: DiagnosticOutcome::ResourceLimit,
            ..
        }
    ));
}

#[test]
fn e7_3_parser_token_spans_with_comments_chaining_and_solo_decl() {
    let root = PathBuf::from("/virtual/e7_3");
    let main_path = root.join("main.zil");
    let dep_path = root.join("model.zil");

    // 1. Comment inside function declaration (`pub fn /* read */ read()`)
    //    and comment inside call (`model.read /* read */ ()`).
    let dep_src = "pub fn /* read */ read() -> i32 { 1 }\n";
    let main_src = "import model;\nfn main() -> i32 { model.read /* read */ () }\n";
    let view = OverlayInputView::memory_only(
        1,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_src, Some(1))),
        ],
    );
    let mut session = CompilationSession::new();
    let snap = match session.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready, got {other:?}"),
    };
    let main_fid = snap.file_id_for_path(&main_path).unwrap();
    let dep_fid = snap.file_id_for_path(&dep_path).unwrap();
    let call_off = offset_of(main_src, "model.read") + "model.".len();
    let decl_off = offset_of(dep_src, "read()");
    let def = snap.definition_at(main_fid, call_off).expect("call def");
    assert_eq!(def.origin_span.start, call_off);
    assert_eq!(def.origin_span.end, call_off + 4);
    assert_eq!(def.target.file, dep_fid);
    assert_eq!(def.target.selection_span.start, decl_off);
    assert_eq!(def.target.selection_span.end, decl_off + 4);

    // 2. Chained call (`make().get()`): both `make` and `get` resolve with exact spans.
    let chain_path = root.join("chain.zil");
    let chain_src = "pub struct S { pub x: i32, pub fn get(self^) -> i32 { self.x } }\nfn make() -> S { S { x: 2 } }\nfn main() -> i32 { make().get() }\n";
    let chain_view = OverlayInputView::memory_only(
        2,
        [(chain_path.clone(), OverlayEntry::text(chain_src, Some(1)))],
    );
    let chain_snap = match session.semantic_query_snapshot(
        &chain_path,
        &chain_view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready chain snap, got {other:?}"),
    };
    let cfid = chain_snap.file_id_for_path(&chain_path).unwrap();
    for name in ["make", "get"] {
        let at = chain_src.rfind(name).unwrap();
        let d = chain_snap.definition_at(cfid, at).expect("chain def");
        assert_eq!(
            (d.origin_span.start, d.origin_span.end),
            (at, at + name.len())
        );
        assert_eq!(d.target.selection_span.start, chain_src.find(name).unwrap());
    }

    // 3. Solo declaration file with zero references still resolves definition_at & hover_at.
    let solo_path = root.join("solo.zil");
    let solo_src = "pub fn main() -> i32 { 1 }\n";
    let solo_view = OverlayInputView::memory_only(
        3,
        [(solo_path.clone(), OverlayEntry::text(solo_src, Some(1)))],
    );
    let solo_snap = match session.semantic_query_snapshot(
        &solo_path,
        &solo_view,
        &SemanticQueryOptions::fast(CompileOptions::default()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        other => panic!("expected Ready solo snap, got {other:?}"),
    };
    let sfid = solo_snap.file_id_for_path(&solo_path).unwrap();
    let main_at = offset_of(solo_src, "main");
    assert!(solo_snap.definition_at(sfid, main_at).is_some());
    assert!(solo_snap.hover_at(sfid, main_at).is_some());
}

#[test]
fn e7_4_diagnose_shares_frontend_semantic_work_with_query() {
    let root = PathBuf::from("/virtual/e7_4");
    let main_path = root.join("main.zil");
    let dep_path = root.join("model.zil");
    let dep_src = "pub fn read() -> i32 { 7 }\n";
    let main_src = "import model;\npub fn main() -> i32 { model.read() }\n";
    let view = OverlayInputView::memory_only(
        1,
        [
            (main_path.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep_path.clone(), OverlayEntry::text(dep_src, Some(1))),
        ],
    );

    let mut session = CompilationSession::new();
    let compile_opts = CompileOptions::default();
    let diag = session.diagnose(&main_path, &view, &compile_opts);
    assert_eq!(diag.outcome, DiagnosticOutcome::Success);

    // Same-version `Opt::fast` query hits seeded cache with ZERO parse/typeck/index/verify!
    let (fast_snap, fast_reused) = match session.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::fast(compile_opts.clone()),
    ) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready fast snap after diagnose, got {other:?}"),
    };
    assert!(fast_reused);
    assert_eq!(fast_snap.status, SemanticQueryStatus::TypedUnverified);
    assert_eq!(
        session.last_semantic_query_stats(),
        SemanticQueryStats {
            parse_runs: 0,
            typeck_runs: 0,
            index_builds: 0,
            cache_hits: 1,
            verify_runs: 0,
        }
    );

    // Same-version `Opt::verified` query ALSO hits seeded verified cache!
    let (ver_snap, ver_reused) = match session.semantic_query_snapshot(
        &main_path,
        &view,
        &SemanticQueryOptions::verified(compile_opts),
    ) {
        SemanticQueryOutcome::Ready { snapshot, reused } => (snapshot, reused),
        other => panic!("expected Ready verified snap after diagnose, got {other:?}"),
    };
    assert!(ver_reused);
    assert!(ver_snap.is_verified());
    assert_eq!(
        session.last_semantic_query_stats(),
        SemanticQueryStats {
            parse_runs: 0,
            typeck_runs: 0,
            index_builds: 0,
            cache_hits: 1,
            verify_runs: 0,
        }
    );
    let main_fid = ver_snap.file_id_for_path(&main_path).unwrap();
    let dep_fid = ver_snap.file_id_for_path(&dep_path).unwrap();
    let def = ver_snap
        .definition_at(main_fid, offset_of(main_src, "read"))
        .expect("definition from diagnose-seeded snapshot");
    assert_eq!(def.target.file, dep_fid);
}

#[test]
fn e7_5_observable_stats_and_zero_ordinary_compile_overhead() {
    let mut session = CompilationSession::new();
    let src_unit = zil_base::SourceUnit::new(
        zil_base::FileId(0),
        zil_base::ModuleId(0),
        "ordinary.zil".to_owned(),
        "pub fn main() -> i32 { 42 }\n".to_owned(),
    );
    let compile_report =
        session.compile_source_with_observer(&src_unit, &CompileOptions::default(), &mut |_| {});
    assert_eq!(compile_report.status, zil_base::ResultCategory::Success);
    assert_eq!(
        session.semantic_query_totals(),
        SemanticQueryStats::default()
    );

    let root = PathBuf::from("/virtual/e7_5");
    let main_path = root.join("main.zil");
    let dep_path = root.join("model.zil");
    let view = OverlayInputView::memory_only(
        1,
        [
            (
                main_path.clone(),
                OverlayEntry::text(
                    "import model;\npub fn main() -> i32 { model.read() }\n",
                    Some(1),
                ),
            ),
            (
                dep_path.clone(),
                OverlayEntry::text("pub fn read() -> i32 { 1 }\n", Some(1)),
            ),
        ],
    );

    // Cold fast query: 2 parses, 1 typeck, 1 index build, 0 cache hits, 0 verify runs.
    assert!(matches!(
        session.semantic_query_snapshot(
            &main_path,
            &view,
            &SemanticQueryOptions::fast(CompileOptions::default()),
        ),
        SemanticQueryOutcome::Ready { reused: false, .. }
    ));
    assert_eq!(
        session.last_semantic_query_stats(),
        SemanticQueryStats {
            parse_runs: 2,
            typeck_runs: 1,
            index_builds: 1,
            cache_hits: 0,
            verify_runs: 0,
        }
    );

    // Warm fast query: 0 parses, 0 typeck, 0 index builds, 1 cache hit, 0 verify runs.
    assert!(matches!(
        session.semantic_query_snapshot(
            &main_path,
            &view,
            &SemanticQueryOptions::fast(CompileOptions::default()),
        ),
        SemanticQueryOutcome::Ready { reused: true, .. }
    ));
    assert_eq!(
        session.last_semantic_query_stats(),
        SemanticQueryStats {
            parse_runs: 0,
            typeck_runs: 0,
            index_builds: 0,
            cache_hits: 1,
            verify_runs: 0,
        }
    );

    // Cold verified query on same session: 0 parses (parse_cache hit!), 1 typeck, 1 index build, 1 verify!
    assert!(matches!(
        session.semantic_query_snapshot(
            &main_path,
            &view,
            &SemanticQueryOptions::verified(CompileOptions::default()),
        ),
        SemanticQueryOutcome::Ready { reused: false, .. }
    ));
    assert_eq!(
        session.last_semantic_query_stats(),
        SemanticQueryStats {
            parse_runs: 0,
            typeck_runs: 1,
            index_builds: 1,
            cache_hits: 0,
            verify_runs: 1,
        }
    );
}

#[test]
fn incremental_edit_many_fns_reuses_fragments_and_zero_hover_inference() {
    let root = PathBuf::from("/virtual/e76_102/main.zil");
    let dep = PathBuf::from("/virtual/e76_102/model.zil");
    let helpers = PathBuf::from("/virtual/e76_102/helpers.zil");

    let main_src =
        "import model; import helpers; pub fn main() -> i32 { model.read() + helpers.zero() }";
    let mut helpers_src = String::from("pub fn zero() -> i32 { 0 }\n");
    for i in 0..99 {
        helpers_src.push_str(&format!("pub fn helper{i}() -> i32 {{ {i} }}\n"));
    }

    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();

    for rev in 1..=4usize {
        let dep_src = format!(
            "{}pub fn read() -> i32 {{ let value: i32 = {}; value }}",
            "\n".repeat(rev),
            rev
        );
        let view = OverlayInputView::memory_only(
            rev as u64,
            [
                (root.clone(), OverlayEntry::text(main_src, Some(1))),
                (
                    dep.clone(),
                    OverlayEntry::text(dep_src.as_str(), Some(rev as i32)),
                ),
                (
                    helpers.clone(),
                    OverlayEntry::text(helpers_src.as_str(), Some(1)),
                ),
            ],
        );

        let diag = session.diagnose(&root, &view, &opts);
        assert_eq!(diag.outcome, DiagnosticOutcome::Success);
        assert_eq!(diag.report.verification_runs, 1);
        let diag_fe = session.last_frontend_stats();
        if rev == 1 {
            assert_eq!(diag.report.total_typeck_fns, 102);
            assert_eq!(diag.report.reused_typeck_fns, 0);
            assert_eq!(diag_fe.fn_infer_runs, 102);
            assert_eq!(diag_fe.index_builds, 1);
            assert_eq!(diag_fe.index_reused_fns, 0);
            assert_eq!(diag_fe.index_rebuilt_fns, 102);
        } else {
            assert_eq!(diag.report.total_typeck_fns, 102);
            assert_eq!(diag.report.reused_typeck_fns, 101);
            assert_eq!(
                diag_fe.fn_infer_runs, 1,
                "rev {rev}: incremental diagnose must infer only the 1 dirty function"
            );
            assert_eq!(diag_fe.tolerant_fn_infer_runs, 0);
            assert_eq!(diag_fe.index_builds, 1);
            assert_eq!(
                diag_fe.index_reused_fns, 101,
                "rev {rev}: 101 unchanged function fragments must be reused without rebuilding"
            );
            assert_eq!(diag_fe.index_rebuilt_fns, 1);
        }

        // First Hover after edit: MUST hit session cache with ZERO extra inference/index/verify.
        let out = session.semantic_query_snapshot(
            &root,
            &view,
            &SemanticQueryOptions::fast(opts.clone()),
        );
        let SemanticQueryOutcome::Ready { snapshot, reused } = out else {
            panic!("rev {rev}: expected Ready on first hover, got {out:?}");
        };
        assert!(
            reused,
            "rev {rev}: first hover must reuse diagnose snapshot"
        );
        assert_eq!(
            session.last_semantic_query_stats(),
            SemanticQueryStats {
                parse_runs: 0,
                typeck_runs: 0,
                index_builds: 0,
                cache_hits: 1,
                verify_runs: 0,
            }
        );
        let hover_fe = session.last_frontend_stats();
        assert_eq!(hover_fe.fn_infer_runs, 0);
        assert_eq!(hover_fe.tolerant_fn_infer_runs, 0);
        assert_eq!(hover_fe.index_builds, 0);
        assert_eq!(hover_fe.verify_runs, 0);

        // Verify navigation targets reflect exact shifted span in model.zil AND hover in dep.
        let main_fid = snapshot.file_id_for_path(&root).unwrap();
        let dep_fid = snapshot.file_id_for_path(&dep).unwrap();
        let def = snapshot
            .definition_at(main_fid, main_src.find("read").unwrap())
            .expect("main -> model.read definition");
        assert_eq!(def.target.file, dep_fid);
        assert_eq!(
            def.target.selection_span.start,
            dep_src.find("read").unwrap()
        );
        let hov = snapshot
            .hover_at(dep_fid, dep_src.rfind("value").unwrap())
            .expect("hover on local value in edited model.zil");
        assert_eq!(hov.ty, "i32");

        // Repeat Hover: still zero work.
        assert!(matches!(
            session.semantic_query_snapshot(
                &root,
                &view,
                &SemanticQueryOptions::fast(opts.clone()),
            ),
            SemanticQueryOutcome::Ready { reused: true, .. }
        ));
        assert_eq!(session.last_semantic_query_stats().typeck_runs, 0);
        assert_eq!(session.last_semantic_query_stats().cache_hits, 1);
    }
}

#[test]
fn identical_text_version_bump_partial_fragment_reuse_and_parse_sharing() {
    let root = PathBuf::from("/virtual/e76_ver/main.zil");
    let dep = PathBuf::from("/virtual/e76_ver/model.zil");
    let helpers = PathBuf::from("/virtual/e76_ver/helpers.zil");

    let main_src =
        "import model; import helpers; pub fn main() -> i32 { model.read() + helpers.zero() }";
    let helpers_src = "pub fn zero() -> i32 { 0 } pub fn extra() -> i32 { 1 }";
    let dep_ok = "pub fn read() -> i32 { 7 }";

    // 1. Stage::Parse followed by Stage::Verify on the same entry file parses ONCE (zero plain parse).
    let mut parse_session = CompilationSession::new();
    let v_parse = OverlayInputView::memory_only(
        1,
        [
            (root.clone(), OverlayEntry::text(main_src, Some(1))),
            (dep.clone(), OverlayEntry::text(dep_ok, Some(1))),
            (helpers.clone(), OverlayEntry::text(helpers_src, Some(1))),
        ],
    );
    let parse_opts = CompileOptions {
        stop_after: zil_driver::Stage::Parse,
        ..CompileOptions::default()
    };
    let p_rep = parse_session.diagnose(&root, &v_parse, &parse_opts);
    assert_eq!(p_rep.outcome, DiagnosticOutcome::Success);
    assert_eq!(parse_session.last_frontend_stats().parse_plain_runs, 0);
    assert_eq!(parse_session.last_frontend_stats().parse_name_span_runs, 1);
    let v_rep = parse_session.diagnose(&root, &v_parse, &CompileOptions::default());
    assert_eq!(v_rep.outcome, DiagnosticOutcome::Success);
    assert_eq!(parse_session.last_frontend_stats().parse_plain_runs, 0);
    // Only the 2 imported modules needed parsing; main.zil hit parse_cache!
    assert_eq!(parse_session.last_frontend_stats().parse_name_span_runs, 2);

    // 2. Identical text with incremented editor versions: ZERO re-parse/re-typecheck/re-index.
    let mut session = CompilationSession::new();
    let opts = CompileOptions::default();
    for ver in 1..=3u64 {
        let view = OverlayInputView::memory_only(
            ver,
            [
                (root.clone(), OverlayEntry::text(main_src, Some(1))),
                (dep.clone(), OverlayEntry::text(dep_ok, Some(ver as i32))),
                (helpers.clone(), OverlayEntry::text(helpers_src, Some(1))),
            ],
        );
        let d = session.diagnose(&root, &view, &opts);
        assert_eq!(d.outcome, DiagnosticOutcome::Success);
        let SemanticQueryOutcome::Ready { snapshot, reused } = session.semantic_query_snapshot(
            &root,
            &view,
            &SemanticQueryOptions::fast(opts.clone()),
        ) else {
            panic!("expected Ready on version {ver}");
        };
        assert!(reused, "identical text version {ver} must reuse index");
        assert_eq!(snapshot.revision, ver);
        let dep_fid = snapshot.file_id_for_path(&dep).unwrap();
        assert_eq!(snapshot.source(dep_fid).unwrap().version, Some(ver as i32));
        assert_eq!(session.last_semantic_query_stats().parse_runs, 0);
        assert_eq!(session.last_semantic_query_stats().typeck_runs, 0);
        assert_eq!(session.last_semantic_query_stats().index_builds, 0);
        assert_eq!(session.last_semantic_query_stats().cache_hits, 1);
    }

    // 3. Valid -> local type error -> recovered valid:
    //    - partial step only infers the 1 edited function (reusing 3/4 fragments).
    //    - verified query on partial step reuses cached PartialWithErrors (0 extra inference).
    //    - recovered valid step hits diagnose-seeded snapshot (0 extra inference on fast & verified).
    let mut p_session = CompilationSession::new();
    for (idx, body) in ["1", "true", "2"].iter().enumerate() {
        let dep_src = format!("pub fn read() -> i32 {{ {body} }}");
        let view = OverlayInputView::memory_only(
            (idx + 1) as u64,
            [
                (root.clone(), OverlayEntry::text(main_src, Some(1))),
                (
                    dep.clone(),
                    OverlayEntry::text(dep_src.as_str(), Some((idx + 1) as i32)),
                ),
                (helpers.clone(), OverlayEntry::text(helpers_src, Some(1))),
            ],
        );
        let _ = p_session.diagnose(&root, &view, &opts);
        let diag_fe = p_session.last_frontend_stats();
        let SemanticQueryOutcome::Ready { snapshot, reused } = p_session.semantic_query_snapshot(
            &root,
            &view,
            &SemanticQueryOptions::fast(opts.clone()),
        ) else {
            panic!("step {idx}: expected Ready");
        };
        let fe = p_session.last_frontend_stats();
        if idx == 1 {
            assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
            assert!(
                reused,
                "partial error step must reuse diagnose-seeded PartialWithErrors snapshot"
            );
            assert_eq!(
                diag_fe.tolerant_fn_infer_runs, 1,
                "diagnose partial error must only tolerant-infer the 1 changed function"
            );
            assert_eq!(diag_fe.index_reused_fns, 3);
            assert_eq!(diag_fe.index_rebuilt_fns, 1);
            assert_eq!(fe.tolerant_fn_infer_runs, 0);
            assert_eq!(fe.index_builds, 0);
        } else {
            assert_eq!(snapshot.status, SemanticQueryStatus::TypedUnverified);
            assert!(
                reused,
                "valid step {idx} must reuse diagnose-seeded snapshot"
            );
            assert_eq!(fe.tolerant_fn_infer_runs, 0);
            assert_eq!(fe.index_builds, 0);
        }
        let SemanticQueryOutcome::Ready {
            snapshot: strict,
            reused: strict_reused,
        } = p_session.semantic_query_snapshot(
            &root,
            &view,
            &SemanticQueryOptions::verified(opts.clone()),
        )
        else {
            panic!("step {idx}: expected strict Ready");
        };
        assert_eq!(strict.is_verified(), idx != 1);
        assert!(
            strict_reused,
            "step {idx}: verified query should reuse cached snapshot"
        );
    }
}

#[test]
fn generic_instance_budget_matches_across_diagnose_verified_and_fast() {
    let root = PathBuf::from("/virtual/e77_budget/main.zil");
    let src_ok = "pub fn main() -> i32 { 42 }";
    let src_generic = "pub fn id<T>(x: T) -> T { x } pub fn main() -> i32 { id(42) }";

    let mut opts = CompileOptions::default();
    opts.limits.max_functions = 1;

    // 1. Seed a valid cached snapshot first under `max_functions = 1`, then switch to
    //    `src_generic` (which instantiates `main` + `id<i32>` = 2 > 1).
    let mut session = CompilationSession::new();
    let v_ok =
        OverlayInputView::memory_only(1, [(root.clone(), OverlayEntry::text(src_ok, Some(1)))]);
    assert_eq!(
        session.diagnose(&root, &v_ok, &opts).outcome,
        DiagnosticOutcome::Success
    );
    assert!(matches!(
        session.semantic_query_snapshot(&root, &v_ok, &SemanticQueryOptions::fast(opts.clone())),
        SemanticQueryOutcome::Ready { reused: true, .. }
    ));

    let v_gen = OverlayInputView::memory_only(
        2,
        [(root.clone(), OverlayEntry::text(src_generic, Some(2)))],
    );
    let diag = session.diagnose(&root, &v_gen, &opts);
    assert_eq!(diag.outcome, DiagnosticOutcome::ResourceLimit);

    let post_fast =
        session.semantic_query_snapshot(&root, &v_gen, &SemanticQueryOptions::fast(opts.clone()));
    assert!(
        matches!(
            post_fast,
            SemanticQueryOutcome::NonCommittable {
                outcome: DiagnosticOutcome::ResourceLimit,
                ..
            }
        ),
        "same-session fast query after ResourceLimit must stay NonCommittable, got {post_fast:?}"
    );
    assert_eq!(session.last_semantic_query_stats().verify_runs, 0);

    // 2. Cold verified and cold fast must both return NonCommittable(ResourceLimit).
    for verify in [true, false] {
        let mut cold = CompilationSession::new();
        let qopts = if verify {
            SemanticQueryOptions::verified(opts.clone())
        } else {
            SemanticQueryOptions::fast(opts.clone())
        };
        let out = cold.semantic_query_snapshot(&root, &v_gen, &qopts);
        assert!(
            matches!(
                out,
                SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::ResourceLimit,
                    ..
                }
            ),
            "cold verify={verify} must enforce generic instance budget, got {out:?}"
        );
        if !verify {
            assert_eq!(cold.last_semantic_query_stats().verify_runs, 0);
        }
    }
}

#[test]
fn cross_version_signature_edits_preserve_baseline_semantic_index() {
    let root = PathBuf::from("/virtual/cross_ver/main.zil");
    let dep = PathBuf::from("/virtual/cross_ver/model.zil");
    let helpers = PathBuf::from("/virtual/cross_ver/helpers.zil");

    let main_src = "import model; import helpers; pub fn main() -> i32 { let value = model.read(); return helpers.zero(); }";
    let dep_i32_v1 = "pub fn read() -> i32 { 1 }";
    let dep_bool_ok = "pub fn read() -> bool { true }";
    let dep_bool_err = "pub fn read() -> bool { 1 }";
    let dep_i32_v3 = "pub fn read() -> i32 { 2 }";
    let mut helpers_base = String::from("pub fn zero() -> i32 { 0 }\n");
    for i in 0..99 {
        helpers_base.push_str(&format!("pub fn helper{i}() -> i32 {{ {i} }}\n"));
    }
    let helpers_v3 = helpers_base.replacen("{ 0 }", "{ 2 }", 1);

    let make_view = |rev: u64, d: &str, h: &str| {
        OverlayInputView::memory_only(
            rev,
            [
                (root.clone(), OverlayEntry::text(main_src, Some(1))),
                (dep.clone(), OverlayEntry::text(d, Some(rev as i32))),
                (helpers.clone(), OverlayEntry::text(h, Some(rev as i32))),
            ],
        )
    };

    // Cover all four cross-version interleavings:
    // (early, same dep), (partial, same dep), (early, revert dep + edit other), (partial, revert dep + edit other).
    for (middle_err, do_middle_diag, edit_other) in [
        (false, false, false),
        (true, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        let mut session = CompilationSession::new();
        let opts = CompileOptions::default();

        let v1 = make_view(1, dep_i32_v1, &helpers_base);
        let d1 = session.diagnose(&root, &v1, &opts);
        assert_eq!(d1.outcome, DiagnosticOutcome::Success);

        let v2 = make_view(
            2,
            if middle_err {
                dep_bool_err
            } else {
                dep_bool_ok
            },
            &helpers_base,
        );
        if do_middle_diag {
            let d2 = session.diagnose(&root, &v2, &opts);
            assert_eq!(
                d2.outcome,
                if middle_err {
                    DiagnosticOutcome::SemanticReject
                } else {
                    DiagnosticOutcome::Success
                }
            );
        }
        // Populate semantic_query_cache with v2 (`value: bool`).
        let q2 =
            session.semantic_query_snapshot(&root, &v2, &SemanticQueryOptions::fast(opts.clone()));
        let SemanticQueryOutcome::Ready { snapshot: s2, .. } = q2 else {
            panic!("v2 query failed: {q2:?}");
        };
        let h2 = s2
            .hover_at(
                s2.file_id_for_path(&root).unwrap(),
                main_src.find("value").unwrap(),
            )
            .expect("v2 hover");
        assert_eq!(h2.ty, "bool");

        // v3: incremental diagnose against v1 baseline reuses 101/102 roots (including `main`),
        // and MUST reuse v1's baseline semantic index (never v2's query-cache index!).
        let v3 = if edit_other {
            make_view(3, dep_i32_v1, &helpers_v3)
        } else {
            make_view(3, dep_i32_v3, &helpers_base)
        };
        let d3 = session.diagnose(&root, &v3, &opts);
        assert_eq!(d3.outcome, DiagnosticOutcome::Success);
        assert_eq!(d3.report.total_typeck_fns, 102);
        assert_eq!(d3.report.reused_typeck_fns, 101);
        let fe3 = session.last_frontend_stats();
        assert_eq!(fe3.fn_infer_runs, 1);
        assert_eq!(fe3.tolerant_fn_infer_runs, 0);
        assert_eq!(fe3.index_builds, 1);
        assert_eq!(fe3.index_reused_fns, 101);
        assert_eq!(fe3.index_rebuilt_fns, 1);

        // Both fast and verified queries on v3 MUST hit cache with zero extra inference and report `i32`.
        let q3_fast =
            session.semantic_query_snapshot(&root, &v3, &SemanticQueryOptions::fast(opts.clone()));
        let SemanticQueryOutcome::Ready {
            snapshot: s3_fast,
            reused: fast_hit,
        } = q3_fast
        else {
            panic!("v3 fast failed: {q3_fast:?}");
        };
        assert!(fast_hit);
        assert_eq!(session.last_frontend_stats().tolerant_fn_infer_runs, 0);
        assert_eq!(session.last_frontend_stats().fn_infer_runs, 0);
        let h3_fast = s3_fast
            .hover_at(
                s3_fast.file_id_for_path(&root).unwrap(),
                main_src.find("value").unwrap(),
            )
            .expect("v3 fast hover");
        assert_eq!(h3_fast.ty, "i32");

        let q3_ver = session.semantic_query_snapshot(
            &root,
            &v3,
            &SemanticQueryOptions::verified(opts.clone()),
        );
        let SemanticQueryOutcome::Ready {
            snapshot: s3_ver,
            reused: ver_hit,
        } = q3_ver
        else {
            panic!("v3 verified failed: {q3_ver:?}");
        };
        assert!(ver_hit);
        assert!(s3_ver.is_verified());
        let h3_ver = s3_ver
            .hover_at(
                s3_ver.file_id_for_path(&root).unwrap(),
                main_src.find("value").unwrap(),
            )
            .expect("v3 verified hover");
        assert_eq!(h3_ver.ty, "i32");
    }
}

#[test]
fn reused_fragments_enforce_exact_reachable_instance_budget() {
    let root = PathBuf::from("/virtual/budget_reused/main.zil");

    // Case 1: Large N (exceeding any small fixed threshold) with direct generic calls in reused `base()`.
    let build_direct = |n: usize, add: usize| -> String {
        let mut t = "pub fn id<T>(x: T) -> T { x }\n".to_owned();
        for i in 0..(n + 2) {
            t += &format!("pub struct S{i} {{ pub value: i32, }}\n");
        }
        t += "pub fn base() -> i32 {\n";
        for i in 0..n {
            t += &format!("let _x{i} = id(S{i} {{ value: 1 }});\n");
        }
        t += "return 1; }\npub fn main() -> i32 {\n";
        for i in n..(n + add) {
            t += &format!("let _x{i} = id(S{i} {{ value: 2 }});\n");
        }
        t += "return base(); }\n";
        t
    };

    for n in [75usize, 80] {
        let mut opts = CompileOptions::default();
        opts.limits.max_functions = n + 2;
        let before = OverlayInputView::memory_only(
            1,
            [(
                root.clone(),
                OverlayEntry::text(build_direct(n, 0), Some(1)),
            )],
        );
        let after = OverlayInputView::memory_only(
            2,
            [(
                root.clone(),
                OverlayEntry::text(build_direct(n, 1), Some(2)),
            )],
        );

        let mut session = CompilationSession::new();
        let d_before = session.diagnose(&root, &before, &opts);
        assert_eq!(d_before.outcome, DiagnosticOutcome::Success);

        // Warm fast query BEFORE diagnose reuses `base()`'s fragment and MUST still detect ResourceLimit.
        let warm_fast = session.semantic_query_snapshot(
            &root,
            &after,
            &SemanticQueryOptions::fast(opts.clone()),
        );
        assert!(
            matches!(
                warm_fast,
                SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::ResourceLimit,
                    ..
                }
            ),
            "n={n}: warm fast query before diagnose must enforce reachable budget, got {warm_fast:?}"
        );
        assert_eq!(session.last_semantic_query_stats().verify_runs, 0);

        // Repeat warm fast query must NOT have cached a bogus Ready result.
        let repeat_fast = session.semantic_query_snapshot(
            &root,
            &after,
            &SemanticQueryOptions::fast(opts.clone()),
        );
        assert!(matches!(
            repeat_fast,
            SemanticQueryOutcome::NonCommittable {
                outcome: DiagnosticOutcome::ResourceLimit,
                ..
            }
        ));
    }

    // Case 2: Transitive generic chain `base() -> wrap<T>() -> leaf<T>()` where BOTH
    // `base` and `wrap` are reused fragments, plus `main()` adding one more instantiation.
    let build_chain = |n: usize, add: usize| -> String {
        let mut t =
            "pub fn leaf<T>(x: T) -> T { x }\npub fn wrap<T>(x: T) -> T { leaf(x) }\n".to_owned();
        for i in 0..(n + 2) {
            t += &format!("pub struct C{i} {{ pub v: i32, }}\n");
        }
        t += "pub fn base() -> i32 {\n";
        for i in 0..n {
            t += &format!("let _x{i} = wrap(C{i} {{ v: 1 }});\n");
        }
        t += "return 1; }\npub fn main() -> i32 {\n";
        for i in n..(n + add) {
            t += &format!("let _x{i} = wrap(C{i} {{ v: 2 }});\n");
        }
        t += "return base(); }\n";
        t
    };

    // Total instances for `n=40, add=0`: 2 roots (`base`, `main`) + 40 `wrap<C_i>` + 40 `leaf<C_i>` = 82.
    let mut chain_opts = CompileOptions::default();
    chain_opts.limits.max_functions = 82;
    let chain_before = OverlayInputView::memory_only(
        1,
        [(
            root.clone(),
            OverlayEntry::text(build_chain(40, 0), Some(1)),
        )],
    );
    let chain_after = OverlayInputView::memory_only(
        2,
        [(
            root.clone(),
            OverlayEntry::text(build_chain(40, 1), Some(2)),
        )],
    );
    let mut chain_session = CompilationSession::new();
    assert_eq!(
        chain_session
            .diagnose(&root, &chain_before, &chain_opts)
            .outcome,
        DiagnosticOutcome::Success
    );
    let chain_fast = chain_session.semantic_query_snapshot(
        &root,
        &chain_after,
        &SemanticQueryOptions::fast(chain_opts.clone()),
    );
    assert!(
        matches!(
            chain_fast,
            SemanticQueryOutcome::NonCommittable {
                outcome: DiagnosticOutcome::ResourceLimit,
                ..
            }
        ),
        "transitive generic chain across reused fragments must enforce exact budget, got {chain_fast:?}"
    );
    assert_eq!(chain_session.last_semantic_query_stats().verify_runs, 0);
}

#[test]
fn scoped_domain_instance_budget_matches_mono_across_alias_compact_and_forwarding() {
    let root = PathBuf::from("/virtual/domain_budget/main.zil");
    let make_pair = |aliased: bool, compact: bool, indirect: bool| -> String {
        let mut src = r#"struct Node { val: i64, }
struct @Left { v: i64, }
struct @Right { v: i64, }
fn read<@a, @b>(x: Node@a, y: Node@b) -> i64 { x.val + y.val }
pub fn main() -> i32 {
    var left = Left { v: 0 };
    var right = Right { v: 0 };
    let x = Node { val: 4 }@left;
    let y = Node { val: 5 }@right;
    let a = read(x, y);
    let b = read(x, y);
    return (a + b) :> i32;
}"#
        .to_string();
        if aliased {
            src = src.replace("let b = read(x, y)", "let b = read(x, x)");
        }
        if compact {
            src = src.replace("struct @Right {", "struct @Right: u32 {");
        }
        if indirect {
            src = src
                .replace(
                    "fn read<",
                    "fn inner<@p, @q>(x: Node@p, y: Node@q) -> i64 { x.val + y.val }\nfn read<",
                )
                .replace(
                    "Node@b) -> i64 { x.val + y.val }",
                    "Node@b) -> i64 { inner(x, y) }",
                );
        }
        src
    };

    let scenarios = [
        (
            "distinct",
            make_pair(false, false, false),
            make_pair(false, false, false).replace("val: 4", "val: 1"),
            2usize,
        ),
        (
            "alias",
            make_pair(false, false, false),
            make_pair(true, false, false),
            3usize,
        ),
        (
            "compact_u32",
            make_pair(false, false, false),
            make_pair(false, true, false),
            3usize,
        ),
        (
            "forward_alias",
            make_pair(false, false, true),
            make_pair(true, false, true),
            5usize,
        ),
    ];

    for (label, before_src, after_src, expected_min_ok) in scenarios {
        let v0 = OverlayInputView::memory_only(
            1,
            [(root.clone(), OverlayEntry::text(before_src, Some(1)))],
        );
        let v1 = OverlayInputView::memory_only(
            2,
            [(root.clone(), OverlayEntry::text(after_src, Some(2)))],
        );
        for limit in [expected_min_ok - 1, expected_min_ok] {
            let mut opts = CompileOptions::default();
            opts.limits.max_functions = limit;
            let mut warm = CompilationSession::new();
            let _ = warm.diagnose(&root, &v0, &opts);
            let ref_diag = CompilationSession::new().diagnose(&root, &v1, &opts);
            let expect_limit = limit < expected_min_ok;
            assert_eq!(
                ref_diag.outcome,
                if expect_limit {
                    DiagnosticOutcome::ResourceLimit
                } else {
                    DiagnosticOutcome::Success
                },
                "{label} limit={limit}: unexpected reference diagnose outcome"
            );

            let cold_fast = CompilationSession::new().semantic_query_snapshot(
                &root,
                &v1,
                &SemanticQueryOptions::fast(opts.clone()),
            );
            let early_fast =
                warm.semantic_query_snapshot(&root, &v1, &SemanticQueryOptions::fast(opts.clone()));
            let repeat_fast =
                warm.semantic_query_snapshot(&root, &v1, &SemanticQueryOptions::fast(opts.clone()));
            let verified = CompilationSession::new().semantic_query_snapshot(
                &root,
                &v1,
                &SemanticQueryOptions::verified(opts.clone()),
            );
            assert_eq!(warm.last_semantic_query_stats().verify_runs, 0);

            if expect_limit {
                for (tag, out) in [
                    ("cold_fast", cold_fast),
                    ("early_fast", early_fast),
                    ("repeat_fast", repeat_fast),
                    ("verified", verified),
                ] {
                    assert!(
                        matches!(
                            out,
                            SemanticQueryOutcome::NonCommittable {
                                outcome: DiagnosticOutcome::ResourceLimit,
                                ..
                            }
                        ),
                        "{label} limit={limit} {tag}: expected ResourceLimit, got {out:?}"
                    );
                }
            } else {
                for (tag, out) in [
                    ("cold_fast", cold_fast),
                    ("early_fast", early_fast),
                    ("repeat_fast", repeat_fast),
                ] {
                    assert!(
                        matches!(
                            out,
                            SemanticQueryOutcome::Ready { ref snapshot, .. }
                                if snapshot.status == SemanticQueryStatus::TypedUnverified
                        ),
                        "{label} limit={limit} {tag}: expected TypedUnverified, got {out:?}"
                    );
                }
                assert!(
                    matches!(
                        verified,
                        SemanticQueryOutcome::Ready { snapshot, .. }
                            if snapshot.status == SemanticQueryStatus::Verified
                    ),
                    "{label} limit={limit} verified: expected Verified"
                );
            }
        }
    }

    // Scaled budget boundary (126 padding roots + read default + main + aliased read = 129).
    let padding: String = (0..126)
        .map(|i| format!("fn pad{i}() -> i32 {{ {i} }}\n"))
        .collect();
    let scaled_src = padding + &make_pair(true, false, false);
    let v_scaled =
        OverlayInputView::memory_only(1, [(root.clone(), OverlayEntry::text(scaled_src, Some(1)))]);
    for (limit, expect_limit) in [(128usize, true), (129usize, false)] {
        let mut opts = CompileOptions::default();
        opts.limits.max_functions = limit;
        let cold_fast = CompilationSession::new().semantic_query_snapshot(
            &root,
            &v_scaled,
            &SemanticQueryOptions::fast(opts.clone()),
        );
        let cold_verified = CompilationSession::new().semantic_query_snapshot(
            &root,
            &v_scaled,
            &SemanticQueryOptions::verified(opts),
        );
        if expect_limit {
            assert!(matches!(
                cold_fast,
                SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::ResourceLimit,
                    ..
                }
            ));
            assert!(matches!(
                cold_verified,
                SemanticQueryOutcome::NonCommittable {
                    outcome: DiagnosticOutcome::ResourceLimit,
                    ..
                }
            ));
        } else {
            assert!(matches!(
                cold_fast,
                SemanticQueryOutcome::Ready { snapshot, .. }
                    if snapshot.status == SemanticQueryStatus::TypedUnverified
            ));
            assert!(matches!(
                cold_verified,
                SemanticQueryOutcome::Ready { snapshot, .. }
                    if snapshot.status == SemanticQueryStatus::Verified
            ));
        }
    }
}

#[test]
fn length_changing_edit_before_with_contract_preserves_fragment_reuse_and_partial_seeding() {
    let root = PathBuf::from("/virtual/e10_with_contract/main.zil");
    let make_src = |lit: &str| {
        format!(
            r#"
pub fn helper_a() -> i32 {{ 10 }}
pub fn edited() -> i64 {{
    let badge_w: i64 = {lit};
    return badge_w;
}}
pub fn trailing_sync() -> bool with sync {{ true }}
pub fn main() -> i32 {{
    let _ = edited();
    if trailing_sync() {{ return helper_a(); }}
    return 0;
}}
"#
        )
    };
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: zil_driver::Stage::Verify,
        ..CompileOptions::default()
    };

    // 1. Warm clean build (3-byte literal `156`).
    let v1 = OverlayInputView::memory_only(
        1,
        [(root.clone(), OverlayEntry::text(make_src("156"), Some(1)))],
    );
    let r1 = session.diagnose(&root, &v1, &opts);
    assert_eq!(r1.outcome, DiagnosticOutcome::Success);

    // 2. Length-changing type error (`true` = 4 bytes) BEFORE `with sync` function:
    //    `compute_program_sigs_fp` must ignore `Contract` spans, diagnose must skip full
    //    fallback and seed `PartialWithErrors` reusing 3/4 fragments, and subsequent
    //    hover query must hit the seeded cache with zero rebuilds.
    let err_src = make_src("true");
    let v2 = OverlayInputView::memory_only(
        2,
        [(root.clone(), OverlayEntry::text(err_src.as_str(), Some(2)))],
    );
    let r2 = session.diagnose(&root, &v2, &opts);
    assert_eq!(r2.outcome, DiagnosticOutcome::SemanticReject);
    assert_eq!(r2.report.full_fallback_rebuilds, 0);
    let diag_fe = session.last_frontend_stats();
    assert_eq!(diag_fe.index_builds, 1);
    assert_eq!(
        diag_fe.index_reused_fns, 3,
        "length-changing edit before `with sync` must still reuse all 3 unchanged fragments"
    );
    assert_eq!(diag_fe.index_rebuilt_fns, 1);
    assert_eq!(diag_fe.tolerant_fn_infer_runs, 1);

    let SemanticQueryOutcome::Ready { snapshot, reused } =
        session.semantic_query_snapshot(&root, &v2, &SemanticQueryOptions::fast(opts.clone()))
    else {
        panic!("expected Ready partial snapshot");
    };
    assert_eq!(snapshot.status, SemanticQueryStatus::PartialWithErrors);
    assert!(
        reused,
        "post-error query must reuse diagnose-seeded snapshot"
    );
    let query_fe = session.last_frontend_stats();
    assert_eq!(query_fe.index_builds, 0);
    assert_eq!(query_fe.tolerant_fn_infer_runs, 0);
    let badge_pos = err_src.find("return badge_w;").unwrap() + "return ".len() + 2;
    let hover = snapshot
        .hover_at(zil_base::FileId(0), badge_pos)
        .expect("hover on badge_w after local type error");
    assert!(
        hover.ty.contains("i64"),
        "unexpected hover ty: {}",
        hover.ty
    );
}

#[test]
fn diagnose_with_snapshot_hook_publishes_typed_unverified_before_verify_and_isolates_ordinary_compile()
 {
    let dir = std::env::temp_dir().join(format!("zil-e10-hook-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.canonicalize().unwrap().join("main.zil");
    let src = "pub fn helper(v: i64) -> i64 { return v + 1; }\npub fn main() -> i32 { let x = helper(41); return i32(x); }\n";
    std::fs::write(&root, src).unwrap();

    let opts = CompileOptions {
        stop_after: zil_driver::Stage::Verify,
        ..CompileOptions::default()
    };

    // 1. Ordinary CLI compile_path must never build any semantic index.
    let mut cli_session = CompilationSession::new();
    let cli_rep = cli_session.compile_path(&root, &opts);
    assert_eq!(cli_rep.status, zil_base::ResultCategory::Success);
    assert_eq!(cli_rep.verification_runs, 1);
    assert_eq!(
        cli_session.semantic_query_totals(),
        zil_driver::SemanticQueryStats::default()
    );
    assert_eq!(cli_session.session_frontend_totals().index_builds, 0);

    // 2. Cold and Fast-Path A `diagnose_with_snapshot_hook` must both fire
    //    `TypedUnverified` BEFORE `Phase::Analyze` (Solve/Verify) completes.
    let mut session = CompilationSession::new();
    for rev in [1u64, 2u64] {
        let v = OverlayInputView::memory_only(
            rev,
            [(root.clone(), OverlayEntry::text(src, Some(rev as i32)))],
        );
        let mut published = Vec::new();
        let mut events_at_publish = Vec::new();
        let seen_phases = std::cell::RefCell::new(Vec::new());
        let rep = session.diagnose_with_snapshot_hook(
            &root,
            &v,
            &opts,
            &mut |ev| {
                seen_phases.borrow_mut().push(ev.phase);
            },
            &mut |snap| {
                events_at_publish.push(seen_phases.borrow().clone());
                published.push(snap);
            },
        );
        assert_eq!(rep.outcome, DiagnosticOutcome::Success);
        assert_eq!(rep.report.verification_runs, 1);
        assert_eq!(
            published.len(),
            1,
            "rev {rev} clean diagnose should publish early snapshot exactly once"
        );
        assert_eq!(
            published[0].status,
            SemanticQueryStatus::TypedUnverified,
            "early snapshot must be strictly TypedUnverified, never Verified"
        );
        assert_eq!(published[0].revision, rev);
        assert!(
            !events_at_publish[0].contains(&zil_base::Phase::Analyze),
            "rev {rev} early snapshot must publish BEFORE Phase::Analyze completes; saw {:?}",
            events_at_publish[0]
        );
    }

    // 3. Cancelled and ResourceLimit runs must NOT publish any snapshot.
    let v1 = OverlayInputView::memory_only(1, [(root.clone(), OverlayEntry::text(src, Some(1)))]);
    let mut cancel_opts = opts.clone();
    cancel_opts.cancellation = CancellationToken::new();
    cancel_opts.cancellation.cancel();
    let mut cancelled_publishes = 0usize;
    let r_cancel =
        session.diagnose_with_snapshot_hook(&root, &v1, &cancel_opts, &mut |_| {}, &mut |_| {
            cancelled_publishes += 1
        });
    assert_eq!(r_cancel.outcome, DiagnosticOutcome::Cancelled);
    assert_eq!(cancelled_publishes, 0);

    let mut limit_opts = opts.clone();
    limit_opts.limits.max_functions = 1;
    let mut limit_publishes = 0usize;
    let r_limit =
        session.diagnose_with_snapshot_hook(&root, &v1, &limit_opts, &mut |_| {}, &mut |_| {
            limit_publishes += 1
        });
    assert_eq!(r_limit.outcome, DiagnosticOutcome::ResourceLimit);
    assert_eq!(limit_publishes, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_metadata_and_mmap_writes_never_serve_stale_semantic_snapshot() {
    use zil_driver::{
        MemoizedInputView, OverlayEntry, OverlayInputView, SemanticQueryOptions,
        SemanticQueryOutcome, SnapshotFreshness,
    };

    let dir = std::env::temp_dir().join(format!("zil-e10-mmap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let dir = dir.canonicalize().expect("canonicalize temp dir");
    let root = dir.join("main.zil");
    let dep = dir.join("dep.zil");
    let main_src = "import dep;\npub fn main() -> i32 { let _v = dep.read(); return 0; }\n";
    let dep_v1 = "// a\npub fn read() -> i32 { 1 }\n// b\n";
    let dep_v2 = "// a\n// b\npub fn read() -> u32 { 1 }\n";
    assert_eq!(dep_v1.len(), dep_v2.len());
    std::fs::write(&root, main_src).expect("write main.zil");
    std::fs::write(&dep, dep_v1).expect("write dep.zil");

    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: zil_driver::Stage::Verify,
        ..CompileOptions::default()
    };
    let q_opts = SemanticQueryOptions::fast(opts.clone());
    let base_view = OverlayInputView::with_disk_fallback(
        1,
        [(root.clone(), OverlayEntry::text(main_src, Some(1)))],
    );
    let rep = session.diagnose(&root, &base_view, &opts);
    assert_eq!(rep.outcome, DiagnosticOutcome::Success);

    let call_off = main_src.find("read").expect("read call") + 1;

    // 1. Equal-length in-place rewrite: use the EXACT same `base_view` before and after.
    let SemanticQueryOutcome::Ready {
        snapshot: snap1, ..
    } = session.semantic_query_snapshot(&root, &base_view, &q_opts)
    else {
        panic!("expected initial Ready snapshot");
    };
    let root_id = snap1.file_id_for_path(&root).expect("root FileId");
    let h1 = snap1.hover_at(root_id, call_off).expect("initial hover");
    assert!(h1.ty.contains("i32"), "unexpected initial hover: {:?}", h1);

    // Control before mutation: must report Fresh with zero drifted disk paths.
    let memo_before_write = MemoizedInputView::new(&base_view);
    assert_eq!(
        snap1.check_freshness(&memo_before_write, None),
        SnapshotFreshness::Fresh,
        "unchanged project must report SnapshotFreshness::Fresh"
    );
    assert!(
        snap1.drifted_disk_paths(&memo_before_write).is_empty(),
        "unchanged project must have no drifted disk paths"
    );

    std::fs::write(&dep, dep_v2).expect("same-length rewrite dep.zil");
    let memo_after_write = MemoizedInputView::new(&base_view);
    assert_eq!(
        snap1.check_freshness(&memo_after_write, None),
        SnapshotFreshness::Drifted,
        "equal-length disk rewrite must report SnapshotFreshness::Drifted"
    );
    let drifted_write = snap1.drifted_disk_paths(&memo_after_write);
    assert_eq!(
        drifted_write,
        vec![(dep.clone(), true)],
        "drifted_disk_paths must identify only dep.zil after rewrite"
    );
    let SemanticQueryOutcome::Ready {
        snapshot: snap2,
        reused: reused2,
    } = session.semantic_query_snapshot(&root, &base_view, &q_opts)
    else {
        panic!("expected refreshed Ready snapshot after equal-length rewrite");
    };
    assert!(
        !reused2,
        "same-length disk edit must not reuse stale snapshot"
    );
    let root_id2 = snap2.file_id_for_path(&root).expect("root FileId");
    let h2 = snap2.hover_at(root_id2, call_off).expect("rewritten hover");
    assert!(
        h2.ty.contains("u32"),
        "unexpected rewritten hover: {:?}",
        h2
    );

    // 2. On Unix with python3, hold a MAP_SHARED mmap open ACROSS snapshot warm-up (waiting
    //    past any racy-timestamp guard), verify Fresh before mutation, then write dep_v2 through
    //    that SAME mapping + msync + close (leaving all POSIX stat fields identical on Linux),
    //    and verify check_freshness/drifted_disk_paths/semantic_query_snapshot all detect drift.
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::MetadataExt;
        use std::process::{Command, Stdio};

        let py_ok = Command::new("python3")
            .arg("-c")
            .arg("import mmap, sys")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if py_ok {
            let script = r#"
import mmap, sys
path, v1, v2 = sys.argv[1], sys.argv[2].encode('utf-8'), sys.argv[3].encode('utf-8')
with open(path, 'r+b') as f:
    with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_WRITE) as mm:
        mm[:] = v1
        print('ready', flush=True)
        if sys.stdin.readline().strip() == 'save':
            mm[:] = v2
            mm.flush()
"#;
            let mut child = Command::new("python3")
                .args(["-u", "-c", script, dep.to_str().unwrap(), dep_v1, dep_v2])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("spawn python3 held-mmap helper");

            let mut stdout = BufReader::new(child.stdout.take().expect("child stdout"));
            let mut ready = String::new();
            stdout.read_line(&mut ready).expect("read ready line");
            assert_eq!(ready.trim(), "ready", "mmap helper did not report ready");

            // Wait past any sub-100ms racy-mtime guard before warming the snapshot.
            std::thread::sleep(std::time::Duration::from_millis(110));

            let meta_stamp = |p: &std::path::Path| {
                let m = std::fs::metadata(p).expect("stat dep.zil");
                (
                    m.dev(),
                    m.ino(),
                    m.mode(),
                    m.size(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            };
            let stamp_before = meta_stamp(&dep);

            let SemanticQueryOutcome::Ready {
                snapshot: snap_v1, ..
            } = session.semantic_query_snapshot(&root, &base_view, &q_opts)
            else {
                panic!("expected v1 Ready snapshot");
            };
            let rid1 = snap_v1.file_id_for_path(&root).expect("root FileId");
            let hv1 = snap_v1.hover_at(rid1, call_off).expect("v1 hover");
            assert!(hv1.ty.contains("i32"), "unexpected v1 hover: {:?}", hv1);
            let def_v1 = snap_v1
                .definition_at(rid1, call_off)
                .expect("v1 definition");

            // Control before mmap write: identical base_view must be Fresh with zero drifted paths.
            let memo_before_mmap = MemoizedInputView::new(&base_view);
            assert_eq!(
                snap_v1.check_freshness(&memo_before_mmap, None),
                SnapshotFreshness::Fresh,
                "snapshot must be Fresh before held MAP_SHARED mmap write"
            );
            assert!(
                snap_v1.drifted_disk_paths(&memo_before_mmap).is_empty(),
                "no drifted disk paths expected before held MAP_SHARED mmap write"
            );

            // Mutate through the ALREADY-OPEN MAP_SHARED mapping, flush, and close.
            {
                let mut stdin = child.stdin.take().expect("child stdin");
                stdin.write_all(b"save\n").expect("signal mmap save");
            }
            let status = child.wait().expect("wait python3 mmap helper");
            assert!(status.success(), "python3 mmap helper must exit 0");
            assert_eq!(
                std::fs::read_to_string(&dep).expect("read mutated dep.zil"),
                dep_v2
            );

            let stamp_after = meta_stamp(&dep);
            #[cfg(target_os = "linux")]
            assert_eq!(
                stamp_before, stamp_after,
                "expected Linux held MAP_SHARED mmap write to leave all POSIX stat fields unchanged"
            );
            #[cfg(not(target_os = "linux"))]
            let _ = (stamp_before, stamp_after);

            let memo_after_mmap = MemoizedInputView::new(&base_view);
            assert_eq!(
                snap_v1.check_freshness(&memo_after_mmap, None),
                SnapshotFreshness::Drifted,
                "held MAP_SHARED mmap write must report SnapshotFreshness::Drifted even with unchanged stat"
            );
            assert_eq!(
                snap_v1.drifted_disk_paths(&memo_after_mmap),
                vec![(dep.clone(), true)],
                "drifted_disk_paths must identify only dep.zil after held MAP_SHARED mmap write"
            );
            let SemanticQueryOutcome::Ready {
                snapshot: snap_v2,
                reused: reused_v2,
            } = session.semantic_query_snapshot(&root, &base_view, &q_opts)
            else {
                panic!("expected refreshed Ready snapshot after held mmap write");
            };
            assert!(
                !reused_v2,
                "held MAP_SHARED mmap edit must not reuse stale snapshot"
            );
            let rid2 = snap_v2.file_id_for_path(&root).expect("root FileId");
            let hv2 = snap_v2.hover_at(rid2, call_off).expect("v2 hover");
            assert!(hv2.ty.contains("u32"), "unexpected v2 hover: {:?}", hv2);
            let def_v2 = snap_v2
                .definition_at(rid2, call_off)
                .expect("v2 definition");
            assert_ne!(
                def_v1.target.selection_span.start, def_v2.target.selection_span.start,
                "definition span must advance to new line after held MAP_SHARED mmap write"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}
