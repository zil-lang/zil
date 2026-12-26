use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, DiagnosticOutcome, InputError,
    InputFileState, InputSource, InputView, OverlayEntry, OverlayInputView, SemanticQueryOptions,
    SemanticQueryOutcome, SemanticQueryStatus, SymbolKind, normalize_input_path,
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
