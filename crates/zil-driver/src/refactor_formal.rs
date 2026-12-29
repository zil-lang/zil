//! Unified compiler-backed formal semantic binding, reference discovery, and
//! pre/post-rename binding equivalence verification (P0-1).
//!
//! Architecture invariants:
//! - Single syntax authority: parses every inline formal item/statement and
//!   companion `.zilp` sidecar directly via [`zil_syntax::formal`] spanned
//!   parsers (`parse_formal_meta_item_spanned`, `parse_formal_stmt_spanned`,
//!   `parse_zilp_source_spanned`) — zero flat-token scanning or text heuristics.
//! - Single program scope & type authority: queries [`zil_typeck::semantic_index::SemanticIndex`]
//!   for exact THIR lexical scopes (`visible_locals_at`), function parameters
//!   (`fn_param_bindings`), return types (`fn_result_adt_keys`), module items,
//!   file imports, and ADT fields/variants/methods.
//! - Exact `zil-prove` name-resolution precedence (`crates/zil-prove/src/expr.rs`):
//!   1. Innermost lexical formal binder (`forall` / `exists` / lambda).
//!   2. Clause/item extra bindings outside `old(...)` (`after` args/ret,
//!      `ghost let`/`ghost var`, postcondition `result`, protocol/cancel flags
//!      `cancelled`/`inactive`/`rejected`, formal item header params).
//!   3. Program scope (parameters, THIR lexical locals, `#inv` fields & `self`).
//!   4. Extra bindings fallback inside `old(...)`.
//!   5. Module items, imported module aliases, declared formal items, and
//!      `zil-prove` built-in receivers/methods (`Seq.empty`, `.seq()`, `.view()`,
//!      `.len()`, `.is_prefix_of(_)`).
//!   6. Fail-closed `Unresolved` (never silently ignored on rename).
//! - Zero SMT or Lean invocation during ordinary rename: verifies full 1-to-1
//!   pre-rename vs post-rename binding equivalence across every edited AND
//!   unedited formal occurrence, plus strict post-rename formal syntax checks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use zil_base::{FileId, SourceUnit, Span};
use zil_syntax::ast::{
    self, Block, Expr, ExprKind, FormalItem, FormalStmt, Function, FunctionBody, Item, ItemKind,
    MetaItem, MetaStatement, Module, Stmt, StmtKind, TypeKind, TypeRef,
};
use zil_syntax::formal::{
    SpannedAfterClause, SpannedFormalClause, SpannedFormalDecl, SpannedFormalExpr,
    SpannedFormalStmtNode, SpannedGhostStmt, SpannedIdent, SpannedProofStep, SpannedTypeText,
    meta_item_to_formal_item, parse_formal_item, parse_formal_meta_item_spanned,
    parse_formal_stmt_spanned, parse_zilp_source, parse_zilp_source_spanned,
};
use zil_typeck::semantic_index::{
    ResolvedSymbolTarget, SemanticIndex, SymbolId, SymbolKind, VisibleLocalBinding,
};

use crate::input_view::{InputView, SourceIdentity, SourceOrigin, normalize_input_path};
use crate::refactor::{RenamePlan, RenameRejectReason, VerifiedTextEdit};
use crate::semantic_query::SemanticQuerySnapshot;

/// One semantic occurrence of a ZIL program symbol inside an inline formal
/// construct or companion `.zilp` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormalOccurrence {
    pub path: PathBuf,
    pub file: FileId,
    pub span: Span,
    pub is_sidecar: bool,
}

// ============================================================================
// External-Linkage & Entry-Point Rename Guard
// ============================================================================

fn is_external_linkage_attr(attr: &ast::Attribute) -> bool {
    matches!(
        attr.path.last().map(String::as_str),
        Some("no_mangle" | "export_name" | "link_name" | "entry" | "start")
    )
}

fn item_has_external_linkage_at(items: &[Item], name: &str, sel: Span) -> Option<&'static str> {
    for item in items {
        if !(item.span.start <= sel.start && sel.end <= item.span.end) {
            continue;
        }
        match &item.kind {
            ItemKind::Extern { .. } => {
                return Some("extern FFI symbol name is part of the external C ABI");
            }
            ItemKind::Function(f) if f.name == name => {
                if item.attributes.iter().any(is_external_linkage_attr) {
                    return Some(
                        "symbol has an external-linkage or entry-point attribute and cannot be renamed",
                    );
                }
            }
            ItemKind::Aggregate(a) => {
                if a.name == name && item.attributes.iter().any(is_external_linkage_attr) {
                    return Some("symbol has an external-linkage attribute and cannot be renamed");
                }
                if let Some(why) = item_has_external_linkage_at(&a.methods, name, sel) {
                    return Some(why);
                }
            }
            ItemKind::Enum(e) if e.name == name => {
                if item.attributes.iter().any(is_external_linkage_attr) {
                    return Some("symbol has an external-linkage attribute and cannot be renamed");
                }
            }
            ItemKind::Trait(t) => {
                if t.name == name && item.attributes.iter().any(is_external_linkage_attr) {
                    return Some("symbol has an external-linkage attribute and cannot be renamed");
                }
                if let Some(why) = item_has_external_linkage_at(&t.members, name, sel) {
                    return Some(why);
                }
            }
            ItemKind::Impl(imp) => {
                if let Some(why) = item_has_external_linkage_at(&imp.members, name, sel) {
                    return Some(why);
                }
            }
            ItemKind::Const(c) if c.name == name => {
                if item.attributes.iter().any(is_external_linkage_attr) {
                    return Some("symbol has an external-linkage attribute and cannot be renamed");
                }
            }
            ItemKind::TypeAlias(ta)
                if ta.name == name && item.attributes.iter().any(is_external_linkage_attr) =>
            {
                return Some("symbol has an external-linkage attribute and cannot be renamed");
            }
            _ => {}
        }
    }
    None
}

/// Checks whether renaming `target` would break the program entry point (`fn main`
/// in the entry module) or an external-linkage ABI symbol (`extern`, `#[no_mangle]`,
/// `#[export_name]`, `#[link_name]`, `#[entry]`, `#[start]`).
pub(crate) fn reject_non_renameable_linkage(
    snapshot: &SemanticQuerySnapshot,
    target: &ResolvedSymbolTarget,
) -> Option<&'static str> {
    let mut parsed_cache: BTreeMap<FileId, Module> = BTreeMap::new();
    for sym_id in &target.group_symbols {
        let Some(rec) = snapshot.index().symbol_info(sym_id) else {
            continue;
        };
        let Some(decl_src) = snapshot.source(rec.location.file) else {
            continue;
        };
        if rec.id.kind == SymbolKind::Function
            && rec.name == "main"
            && decl_src.logical_path.is_empty()
        {
            return Some("default program entry point `main` cannot be renamed");
        }
        if !matches!(
            rec.id.kind,
            SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::Const
                | SymbolKind::TypeAlias
                | SymbolKind::ForeignFunction
        ) {
            continue;
        }
        let ast_mod = parsed_cache.entry(decl_src.file_id).or_insert_with(|| {
            let unit = SourceUnit::new(
                decl_src.file_id,
                decl_src.module_id,
                decl_src.display_path.clone(),
                decl_src.text.as_ref().to_owned(),
            );
            zil_syntax::parse(&unit).module
        });
        if let Some(why) =
            item_has_external_linkage_at(&ast_mod.items, &rec.name, rec.location.selection_span)
        {
            return Some(why);
        }
    }
    None
}

// ============================================================================
// Single Exhaustive AST Walker for Inline Formal Statements
// ============================================================================

fn collect_formal_stmts_in_block<'a>(block: &'a Block, out: &mut Vec<&'a FormalStmt>) {
    for stmt in &block.statements {
        collect_formal_stmts_in_stmt(stmt, out);
    }
    if let Some(tail) = &block.tail {
        collect_formal_stmts_in_expr(tail, out);
    }
}

fn collect_formal_stmts_in_condition<'a>(cond: &'a ast::Condition, out: &mut Vec<&'a FormalStmt>) {
    match cond {
        ast::Condition::Expression(e) => collect_formal_stmts_in_expr(e, out),
        ast::Condition::Let { value, .. } => collect_formal_stmts_in_expr(value, out),
    }
}

fn collect_formal_stmts_in_stmt<'a>(stmt: &'a Stmt, out: &mut Vec<&'a FormalStmt>) {
    match &stmt.kind {
        StmtKind::Empty => {}
        StmtKind::Binding { value, .. } => collect_formal_stmts_in_expr(value, out),
        StmtKind::Discard(e) => collect_formal_stmts_in_expr(e, out),
        StmtKind::Defer(b) => collect_formal_stmts_in_block(b, out),
        StmtKind::Assign { target, value, .. }
        | StmtKind::CoalesceAssign { target, value }
        | StmtKind::XorAssign { target, value } => {
            collect_formal_stmts_in_expr(target, out);
            collect_formal_stmts_in_expr(value, out);
        }
        StmtKind::Expression { expr, .. } => collect_formal_stmts_in_expr(expr, out),
        StmtKind::Meta(meta) => match meta {
            MetaStatement::Formal(fs) => out.push(fs),
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => {
                collect_formal_stmts_in_expr(condition, out);
                collect_formal_stmts_in_block(then_body, out);
                if let Some(eb) = else_body {
                    collect_formal_stmts_in_block(eb, out);
                }
            }
            MetaStatement::For { iterable, body, .. } => {
                collect_formal_stmts_in_expr(iterable, out);
                collect_formal_stmts_in_block(body, out);
            }
            MetaStatement::Emit(e) => collect_formal_stmts_in_expr(e, out),
        },
    }
}

fn collect_formal_stmts_in_expr<'a>(expr: &'a Expr, out: &mut Vec<&'a FormalStmt>) {
    match &expr.kind {
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Continue(_)
        | ExprKind::Quote { .. }
        | ExprKind::SyntaxExt { .. } => {}
        ExprKind::Group(e)
        | ExprKind::Ascribed { value: e, .. }
        | ExprKind::Not { expr: e }
        | ExprKind::Neg { expr: e }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Deref { expr: e }
        | ExprKind::Place { expr: e, .. }
        | ExprKind::AddrOf { expr: e, .. }
        | ExprKind::Propagate { expr: e }
        | ExprKind::Member { object: e, .. }
        | ExprKind::TypeApply { callee: e, .. }
        | ExprKind::NumericCast { expr: e, .. }
        | ExprKind::Closure { body: e, .. }
        | ExprKind::MetaEval(e)
        | ExprKind::MetaSplice(e) => collect_formal_stmts_in_expr(e, out),
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
            for x in xs {
                collect_formal_stmts_in_expr(x, out);
            }
        }
        ExprKind::ArrayRepeat { value, length } => {
            collect_formal_stmts_in_expr(value, out);
            collect_formal_stmts_in_expr(length, out);
        }
        ExprKind::OptionalChain {
            expr: base,
            postfix,
        } => {
            collect_formal_stmts_in_expr(base, out);
            for step in postfix {
                match step {
                    ast::ChainStep::Index { index, .. } => collect_formal_stmts_in_expr(index, out),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_formal_stmts_in_expr(s, out);
                        }
                        if let Some(e) = end {
                            collect_formal_stmts_in_expr(e, out);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_formal_stmts_in_expr(&a.value, out);
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
        }
        ExprKind::Coalesce {
            expr: a,
            else_expr: b,
        }
        | ExprKind::Xor { left: a, right: b }
        | ExprKind::Binary {
            left: a, right: b, ..
        }
        | ExprKind::Pipeline {
            input: a,
            target: b,
        }
        | ExprKind::Index {
            object: a,
            index: b,
        } => {
            collect_formal_stmts_in_expr(a, out);
            collect_formal_stmts_in_expr(b, out);
        }
        ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_formal_stmts_in_expr(object, out);
            if let Some(s) = start {
                collect_formal_stmts_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_formal_stmts_in_expr(e, out);
            }
        }
        ExprKind::Call { callee, arguments } => {
            collect_formal_stmts_in_expr(callee, out);
            for a in arguments {
                collect_formal_stmts_in_expr(&a.value, out);
            }
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_formal_stmts_in_expr(t, out);
            }
            if let Some(b) = base {
                collect_formal_stmts_in_expr(b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_formal_stmts_in_expr(v, out);
                }
            }
        }
        ExprKind::Match { value, arms } => {
            collect_formal_stmts_in_expr(value, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_formal_stmts_in_expr(g, out);
                }
                collect_formal_stmts_in_expr(&arm.body, out);
            }
        }
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_formal_stmts_in_condition(condition, out);
            collect_formal_stmts_in_block(then_body, out);
            if let Some(eb) = else_body {
                collect_formal_stmts_in_expr(eb, out);
            }
        }
        ExprKind::While {
            condition, body, ..
        } => {
            collect_formal_stmts_in_condition(condition, out);
            collect_formal_stmts_in_block(body, out);
        }
        ExprKind::For { iterable, body, .. } => {
            collect_formal_stmts_in_expr(iterable, out);
            collect_formal_stmts_in_block(body, out);
        }
        ExprKind::Loop { body, .. }
        | ExprKind::Unsafe(body)
        | ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock { block: body, .. } => collect_formal_stmts_in_block(body, out),
        ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(e) => collect_formal_stmts_in_expr(e, out),
            ast::GoBody::Block(b) => collect_formal_stmts_in_block(b, out),
        },
        ExprKind::Select { arms } => {
            for arm in arms {
                collect_formal_stmts_in_expr(&arm.candidate, out);
                collect_formal_stmts_in_expr(&arm.handler, out);
            }
        }
        ExprKind::Return(opt) | ExprKind::Break { value: opt, .. } => {
            if let Some(e) = opt {
                collect_formal_stmts_in_expr(e, out);
            }
        }
    }
}

fn collect_formal_stmts_in_fn<'a>(f: &'a Function, out: &mut Vec<&'a FormalStmt>) {
    match &f.body {
        FunctionBody::Block(b) => collect_formal_stmts_in_block(b, out),
        FunctionBody::Expression(e) => collect_formal_stmts_in_expr(e, out),
        FunctionBody::Declaration => {}
    }
}

fn collect_formal_spans_in_items(items: &[Item], out: &mut Vec<Span>) {
    for item in items {
        match &item.kind {
            ItemKind::Meta(meta) => match meta {
                MetaItem::Formal(fi) => out.push(fi.span),
                MetaItem::Spec { span, .. } | MetaItem::Proof { span, .. } => out.push(*span),
                _ => {}
            },
            ItemKind::Function(f) => {
                let mut stmts = Vec::new();
                collect_formal_stmts_in_fn(f, &mut stmts);
                out.extend(stmts.into_iter().map(|fs| fs.span));
            }
            ItemKind::Aggregate(a) => collect_formal_spans_in_items(&a.methods, out),
            ItemKind::Trait(t) => collect_formal_spans_in_items(&t.members, out),
            ItemKind::Impl(imp) => collect_formal_spans_in_items(&imp.members, out),
            _ => {}
        }
    }
}

/// Returns every inline formal item/statement span per normalized `.zil` path so
/// `verify_rename_plan` separates runtime AST edits from formal-contract edits.
pub(crate) fn collect_inline_formal_spans(
    snapshot: &SemanticQuerySnapshot,
) -> BTreeMap<PathBuf, Vec<Span>> {
    let mut out: BTreeMap<PathBuf, Vec<Span>> = BTreeMap::new();
    for src in snapshot.sources.values() {
        if src.origin == SourceOrigin::EmbeddedStd {
            continue;
        }
        let unit = SourceUnit::new(
            src.file_id,
            src.module_id,
            src.display_path.clone(),
            src.text.as_ref().to_owned(),
        );
        let parsed = zil_syntax::parse(&unit);
        if !parsed.module.has_formal_or_ghost {
            continue;
        }
        let mut spans = Vec::new();
        collect_formal_spans_in_items(&parsed.module.items, &mut spans);
        if !spans.is_empty() {
            out.insert(normalize_input_path(&src.path), spans);
        }
    }
    out
}

// ============================================================================
// Unified Formal Semantic Binding Model
// ============================================================================

/// Semantic binding resolved for an identifier inside a formal construct.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FormalBinding {
    /// Canonicalized ZIL program symbol from [`SemanticIndex`].
    ProgramSymbol(SymbolId),
    /// Implicit postcondition `result` bound to its owning formal declaration.
    ImplicitResult { owner: String },
    /// Implicit `self` in `#inv` or method `#spec`.
    ImplicitSelf { owner: String },
    /// Implicit protocol/cancellation flag (`cancelled`, `inactive`, `rejected`).
    ImplicitProtocolFlag(&'static str),
    /// Formal-local binder (`quant`, `lambda`, `ghost_let`, `ghost_var`,
    /// `after_arg`, `after_ret`, `header_param`, `have_fact`, `generic_param`).
    FormalLocal {
        decl_key: String,
        kind: &'static str,
        index: usize,
    },
    /// Module-level formal declaration (`#model`, `#lemma`, `#law`, `#protocol`,
    /// `#axiom`, `#ghost struct`, or `#ghost struct` field).
    FormalItem {
        module_path: String,
        kind: &'static str,
        name: String,
    },
    /// Built-in formal operation or primitive intercepted by `zil-prove`.
    Builtin(&'static str),
    /// Ambiguous semantic target (e.g. multiple bare callable candidates,
    /// arity mismatch, or cross-namespace conflict) — never guessed on rename.
    Ambiguous { name: String, reason: String },
    /// Unresolved identifier or member access — never silently ignored on rename.
    Unresolved(String),
}

/// Lightweight value-type descriptor propagated across formal expressions to
/// resolve `.field`, `.method(...)`, and `[index]` chains cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ValueTypeInfo {
    adt_key: Option<String>,
    elem_adt_key: Option<String>,
    module_path: Option<String>,
    ghost_struct: Option<(String, String)>,
    is_seq_namespace: bool,
    /// True when the expression denotes a type namespace (`MyEnum`, `MyStruct`)
    /// rather than a runtime value of that type (`e: MyEnum`, `s: MyStruct`).
    is_type_namespace: bool,
}

impl ValueTypeInfo {
    fn from_adt(adt_key: Option<String>, elem_adt_key: Option<String>) -> Self {
        Self {
            adt_key,
            elem_adt_key,
            module_path: None,
            ghost_struct: None,
            is_seq_namespace: false,
            is_type_namespace: false,
        }
    }

    fn type_namespace(adt_key: Option<String>) -> Self {
        Self {
            adt_key,
            elem_adt_key: None,
            module_path: None,
            ghost_struct: None,
            is_seq_namespace: false,
            is_type_namespace: true,
        }
    }

    fn module(mod_path: String) -> Self {
        Self {
            adt_key: None,
            elem_adt_key: None,
            module_path: Some(mod_path),
            ghost_struct: None,
            is_seq_namespace: false,
            is_type_namespace: false,
        }
    }

    fn ghost_struct(mod_path: String, name: String) -> Self {
        Self {
            adt_key: None,
            elem_adt_key: None,
            module_path: None,
            ghost_struct: Some((mod_path, name)),
            is_seq_namespace: false,
            is_type_namespace: false,
        }
    }

    fn seq_namespace() -> Self {
        Self {
            adt_key: None,
            elem_adt_key: None,
            module_path: None,
            ghost_struct: None,
            is_seq_namespace: true,
            is_type_namespace: false,
        }
    }
}

/// Counts top-level parameter types in a formatted function type string
/// (`"fn(T1, T2) -> Ret"`), handling nested parentheses/brackets/angles.
fn fn_param_count_from_ty_str(ty: &str) -> Option<usize> {
    let trimmed = ty.trim();
    let rest = trimmed.strip_prefix("fn(")?;
    let mut depth = 0usize;
    let mut close_idx = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' | '[' | '<' | '{' => depth += 1,
            ')' if depth == 0 => {
                close_idx = Some(idx);
                break;
            }
            ')' | ']' | '>' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let inner = rest[..close_idx?].trim();
    if inner.is_empty() {
        return Some(0);
    }
    let mut count = 1usize;
    let mut nested = 0usize;
    for ch in inner.chars() {
        match ch {
            '(' | '[' | '<' | '{' => nested += 1,
            ')' | ']' | '>' | '}' => nested = nested.saturating_sub(1),
            ',' if nested == 0 => count += 1,
            _ => {}
        }
    }
    Some(count)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeclTargetKind {
    /// `#spec target`: must resolve to a callable function or method.
    Callable,
    /// `#inv target`: must resolve to a struct or enum type ADT.
    TypeAdt,
    /// `#proof target`: callable function/method or formal declaration.
    CallableOrFormal,
}

/// One resolved identifier occurrence in a formal file/construct.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BoundFormalSite {
    file: FileId,
    span: Span,
    name: String,
    binding: FormalBinding,
}

#[derive(Clone, Debug, Default)]
struct ModuleFormalCatalog {
    /// Bare formal item name -> `(kind, ghost_fields_if_ghost_struct)`.
    items: BTreeMap<String, (&'static str, BTreeMap<String, String>)>,
}

#[derive(Clone, Debug, Default)]
struct FileFormalBindings {
    path: PathBuf,
    is_sidecar: bool,
    /// Structural container tags (e.g. `"inline:spec"`, `"stmt:assert"`, `"sidecar:spec"`)
    /// so post-rename verification detects grammar shifts.
    containers: Vec<&'static str>,
    sites: Vec<BoundFormalSite>,
}

#[derive(Clone, Debug, Default)]
struct SnapshotFormalBindings {
    files: BTreeMap<PathBuf, FileFormalBindings>,
}

#[derive(Clone, Debug)]
struct EnclosingContainer {
    adt_key: Option<String>,
    trait_sym: Option<SymbolId>,
    container_span: Span,
}

struct FormalBinder<'a> {
    index: &'a SemanticIndex,
    user_files: &'a BTreeSet<FileId>,
    current_module: String,
    module_file: FileId,
    source_text: &'a str,
    formal_catalog: &'a ModuleFormalCatalog,
    decl_key: String,
    owner_label: String,
    next_local_idx: usize,
    /// Innermost lexical formal value binders (`forall`, `exists`, `lambda`).
    value_binders: Vec<(String, FormalBinding, ValueTypeInfo)>,
    /// Innermost lexical formal generic type binders (`#model<T>`, `#lemma<T>`).
    type_binders: Vec<(String, FormalBinding)>,
    /// Clause/item extra value bindings (`result`, `after` args/ret, `ghost let`/`var`,
    /// header params, `have` facts, protocol flags).
    extra_vars: Vec<(String, FormalBinding, ValueTypeInfo)>,
    /// Program value scope (function params, THIR visible locals, `#inv` fields & `self`).
    program_vars: BTreeMap<String, (FormalBinding, ValueTypeInfo)>,
    in_old: bool,
    sites: &'a mut Vec<BoundFormalSite>,
}

impl<'a> FormalBinder<'a> {
    fn record(&mut self, ident: &SpannedIdent, binding: FormalBinding) {
        if ident.span.start == ident.span.end {
            return;
        }
        // Only record spans whose source slice matches the parsed identifier text.
        if self
            .source_text
            .get(ident.span.start..ident.span.end)
            .is_none_or(|slice| slice != ident.name)
        {
            return;
        }
        self.sites.push(BoundFormalSite {
            file: ident.span.file,
            span: ident.span,
            name: ident.name.clone(),
            binding,
        });
    }

    fn canon_sym(&self, sym: &SymbolId) -> SymbolId {
        self.index.canonical_symbol(sym)
    }

    fn fresh_local(&mut self, kind: &'static str) -> FormalBinding {
        let idx = self.next_local_idx;
        self.next_local_idx += 1;
        FormalBinding::FormalLocal {
            decl_key: self.decl_key.clone(),
            kind,
            index: idx,
        }
    }

    fn is_type_symbol_kind(kind: SymbolKind) -> bool {
        matches!(
            kind,
            SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait | SymbolKind::TypeAlias
        )
    }

    fn is_free_callable_kind(kind: SymbolKind) -> bool {
        matches!(kind, SymbolKind::Function | SymbolKind::ForeignFunction)
    }

    fn is_formal_callable_kind(kind: &str) -> bool {
        matches!(kind, "model" | "lemma" | "law" | "axiom")
    }

    fn resolve_type_text(&mut self, ty: &SpannedTypeText) -> ValueTypeInfo {
        let mut i = 0usize;
        while i < ty.idents.len() {
            let seg = &ty.idents[i];
            if is_formal_primitive_type(&seg.name) {
                self.record(seg, FormalBinding::Builtin("type"));
                i += 1;
                continue;
            }
            if seg.name == "Self" {
                self.record(
                    seg,
                    FormalBinding::ImplicitSelf {
                        owner: self.owner_label.clone(),
                    },
                );
                i += 1;
                continue;
            }
            // Only generic type parameters belong in type position (never value binders).
            if let Some((_, b)) = self.type_binders.iter().rev().find(|(n, _)| n == &seg.name) {
                let b_cloned = b.clone();
                self.record(seg, b_cloned);
                i += 1;
                continue;
            }
            // Check for module-qualified type path `alias.Type` when adjacent via `.`.
            if i + 1 < ty.idents.len()
                && self
                    .source_text
                    .get(seg.span.end..ty.idents[i + 1].span.start)
                    .is_some_and(|gap| gap.trim() == ".")
                && let Some((imp_binding, target_mod)) = self.lookup_import_alias(&seg.name)
            {
                let next_seg = &ty.idents[i + 1];
                self.record(seg, imp_binding);
                if let Some((sym, _, _)) = self.index.module_item_info(&target_mod, &next_seg.name)
                {
                    if Self::is_type_symbol_kind(sym.kind) {
                        self.record(next_seg, FormalBinding::ProgramSymbol(self.canon_sym(&sym)));
                    } else {
                        self.record(
                            next_seg,
                            FormalBinding::Ambiguous {
                                name: next_seg.name.clone(),
                                reason: format!(
                                    "non-type item `{}` referenced in formal type position",
                                    next_seg.name
                                ),
                            },
                        );
                    }
                } else {
                    self.record(next_seg, FormalBinding::Unresolved(next_seg.name.clone()));
                }
                i += 2;
                continue;
            }
            if let Some((sym, _, _)) = self.index.module_item_info(&self.current_module, &seg.name)
            {
                if Self::is_type_symbol_kind(sym.kind) {
                    self.record(seg, FormalBinding::ProgramSymbol(self.canon_sym(&sym)));
                } else if let Some((kind, _)) = self.formal_catalog.items.get(&seg.name)
                    && matches!(*kind, "ghost_struct" | "protocol")
                {
                    self.record(
                        seg,
                        FormalBinding::FormalItem {
                            module_path: self.current_module.clone(),
                            kind,
                            name: seg.name.clone(),
                        },
                    );
                } else {
                    self.record(
                        seg,
                        FormalBinding::Ambiguous {
                            name: seg.name.clone(),
                            reason: format!(
                                "non-type item `{}` referenced in formal type position",
                                seg.name
                            ),
                        },
                    );
                }
            } else if let Some((kind, _)) = self.formal_catalog.items.get(&seg.name)
                && matches!(*kind, "ghost_struct" | "protocol")
            {
                self.record(
                    seg,
                    FormalBinding::FormalItem {
                        module_path: self.current_module.clone(),
                        kind,
                        name: seg.name.clone(),
                    },
                );
            } else if let Some((imp_binding, _)) = self.lookup_import_alias(&seg.name) {
                self.record(seg, imp_binding);
            } else {
                self.record(seg, FormalBinding::Unresolved(seg.name.clone()));
            }
            i += 1;
        }

        if let Some(adt_key) =
            self.index
                .resolve_adt_key(&self.current_module, self.module_file, &ty.text)
        {
            return ValueTypeInfo::from_adt(Some(adt_key), None);
        }
        let trimmed = ty.text.trim();
        if let Some(("ghost_struct", _)) = self.formal_catalog.items.get(trimmed) {
            return ValueTypeInfo::ghost_struct(self.current_module.clone(), trimmed.to_owned());
        }
        if let Some(inner) = extract_seq_element_type(trimmed)
            && let Some(elem_key) =
                self.index
                    .resolve_adt_key(&self.current_module, self.module_file, inner)
        {
            return ValueTypeInfo::from_adt(None, Some(elem_key));
        }
        ValueTypeInfo::default()
    }

    fn lookup_import_alias(&self, name: &str) -> Option<(FormalBinding, String)> {
        for imp in self.index.file_imports(self.module_file) {
            if imp.alias == name {
                let binding = match imp.symbol {
                    Some(sym) => FormalBinding::ProgramSymbol(self.canon_sym(&sym)),
                    None => FormalBinding::FormalItem {
                        module_path: imp.target_module_path.clone(),
                        kind: "module",
                        name: imp.alias,
                    },
                };
                return Some((binding, imp.target_module_path));
            }
        }
        None
    }

    /// Resolves a bare identifier in VALUE / NAMESPACE-ANCHOR position following
    /// `zil-prove/src/expr.rs:829-894` precedence.
    ///
    /// Strictly distinguishes value/lexical bindings from call targets and type
    /// parameters: never binds a free function symbol in non-call value position,
    /// and never binds a generic type parameter as a value.
    fn resolve_value_ident(&self, name: &str) -> (FormalBinding, ValueTypeInfo) {
        // 1. Innermost lexical formal value binder (`forall` / `exists` / `lambda`).
        if let Some((_, b, ty)) = self.value_binders.iter().rev().find(|(n, _, _)| n == name) {
            return (b.clone(), ty.clone());
        }
        // 2. Clause/item extra bindings outside `old(...)`.
        if !self.in_old
            && let Some((_, b, ty)) = self.extra_vars.iter().rev().find(|(n, _, _)| n == name)
        {
            return (b.clone(), ty.clone());
        }
        // 3. Program value scope (params / THIR lexical locals / `#inv` fields & `self`).
        if let Some((b, ty)) = self.program_vars.get(name) {
            return (b.clone(), ty.clone());
        }
        // 4. Fallback to extra bindings inside `old(...)` — NEVER resolve the implicit
        //    return value `result` inside `old(...)` (Appendix §3.3).
        if let Some((_, b, ty)) = self
            .extra_vars
            .iter()
            .rev()
            .find(|(n, b, _)| n == name && !matches!(b, FormalBinding::ImplicitResult { .. }))
        {
            return (b.clone(), ty.clone());
        }
        // 5. Module-level constants, type/module namespace anchors, formal items, and `Seq`.
        if let Some((sym, adt_key, elem_adt_key)) =
            self.index.module_item_info(&self.current_module, name)
        {
            if sym.kind == SymbolKind::Const {
                return (
                    FormalBinding::ProgramSymbol(self.canon_sym(&sym)),
                    ValueTypeInfo::from_adt(adt_key, elem_adt_key),
                );
            }
            if Self::is_type_symbol_kind(sym.kind) {
                let resolved_adt = match sym.kind {
                    SymbolKind::Struct | SymbolKind::Enum => {
                        Some(format!("{}::{name}", sym.module_path))
                    }
                    _ => adt_key,
                };
                return (
                    FormalBinding::ProgramSymbol(self.canon_sym(&sym)),
                    ValueTypeInfo::type_namespace(resolved_adt),
                );
            }
            if Self::is_free_callable_kind(sym.kind) {
                // `zil-prove/src/expr.rs:829-894` never resolves a bare non-call
                // `FormalExpr::Ident` to a free function. Fail closed instead of guessing.
                return (
                    FormalBinding::Ambiguous {
                        name: name.to_owned(),
                        reason: format!(
                            "function `{name}` appears in non-call value position in formal expression"
                        ),
                    },
                    ValueTypeInfo::default(),
                );
            }
        }
        if let Some((imp_binding, target_mod)) = self.lookup_import_alias(name) {
            return (imp_binding, ValueTypeInfo::module(target_mod));
        }
        if let Some((kind, _)) = self.formal_catalog.items.get(name) {
            let ty = if *kind == "ghost_struct" {
                ValueTypeInfo::ghost_struct(self.current_module.clone(), name.to_owned())
            } else {
                ValueTypeInfo::default()
            };
            return (
                FormalBinding::FormalItem {
                    module_path: self.current_module.clone(),
                    kind,
                    name: name.to_owned(),
                },
                ty,
            );
        }
        if name == "Seq" {
            return (
                FormalBinding::Builtin("Seq"),
                ValueTypeInfo::seq_namespace(),
            );
        }
        // 6. Fail-closed unresolved.
        (
            FormalBinding::Unresolved(name.to_owned()),
            ValueTypeInfo::default(),
        )
    }

    /// Resolves the callee of a bare formal call `callee(arg0, ...)` matching
    /// `zil-prove/src/expr.rs:1203-1252` & `try_inline_pure_free_fn` (`1416-1458`).
    ///
    /// Call targets resolve strictly in the callable namespace (built-in `empty()`,
    /// formal callables `#model`/`#lemma`/`#law`/`#axiom`, and unique user-program
    /// free functions with matching arity). Lexical parameters, locals, quantifier
    /// variables, and `#inv` fields NEVER shadow or satisfy a call target.
    fn resolve_call_callee(&self, name: &str, arity: usize) -> (FormalBinding, ValueTypeInfo) {
        // 1. Exact `zil-prove/src/expr.rs:1204-1206` built-in 0-arg interception.
        if name == "empty" && arity == 0 {
            return (
                FormalBinding::Builtin("call:empty"),
                ValueTypeInfo::default(),
            );
        }

        // 2. Formal callables declared in this module (`#model`/`#lemma`/`#law`/`#axiom`).
        let formal_callable = self
            .formal_catalog
            .items
            .get(name)
            .filter(|(kind, _)| Self::is_formal_callable_kind(kind))
            .map(|(kind, _)| *kind);

        // 3. All user-file program callables whose bare/trailing name equals `name`,
        //    mirroring `zil-prove/src/expr.rs:1423-1436` (`try_inline_pure_free_fn`
        //    matches `f.name == callee || last_segment(f.name) == callee` across the
        //    compiled module and rejects when `candidates.len() != 1`).
        let mut program_callables: Vec<(SymbolId, SymbolKind, Option<usize>)> = Vec::new();
        for (id, rec) in self.index.all_top_symbols() {
            if !self.user_files.contains(&rec.location.file) {
                continue;
            }
            if !matches!(
                id.kind,
                SymbolKind::Function | SymbolKind::ForeignFunction | SymbolKind::Method
            ) {
                continue;
            }
            if rec.name != name {
                continue;
            }
            let canon = self.canon_sym(id);
            if !program_callables.iter().any(|(c, _, _)| c == &canon) {
                let param_count = fn_param_count_from_ty_str(&rec.ty);
                program_callables.push((canon, id.kind, param_count));
            }
        }

        if formal_callable.is_some() && !program_callables.is_empty() {
            return (
                FormalBinding::Ambiguous {
                    name: name.to_owned(),
                    reason: format!(
                        "formal call `{name}` matches both a formal declaration and a program callable"
                    ),
                },
                ValueTypeInfo::default(),
            );
        }

        if let Some(kind) = formal_callable {
            return (
                FormalBinding::FormalItem {
                    module_path: self.current_module.clone(),
                    kind,
                    name: name.to_owned(),
                },
                ValueTypeInfo::default(),
            );
        }

        if program_callables.len() > 1 {
            return (
                FormalBinding::Ambiguous {
                    name: name.to_owned(),
                    reason: format!(
                        "bare formal call `{name}` matches {} distinct functions/methods across the project",
                        program_callables.len()
                    ),
                },
                ValueTypeInfo::default(),
            );
        }

        if let Some((sym, kind, param_count)) = program_callables.into_iter().next() {
            if !Self::is_free_callable_kind(kind) {
                return (
                    FormalBinding::Ambiguous {
                        name: name.to_owned(),
                        reason: format!(
                            "bare formal call `{name}` resolved only to a method without receiver"
                        ),
                    },
                    ValueTypeInfo::default(),
                );
            }
            if let Some(expected) = param_count
                && expected != arity
            {
                return (
                    FormalBinding::Ambiguous {
                        name: name.to_owned(),
                        reason: format!(
                            "formal call `{name}` passes {arity} argument(s), but `{name}` takes {expected}"
                        ),
                    },
                    ValueTypeInfo::default(),
                );
            }
            let (ret_adt, ret_elem) = self.index.fn_result_adt_keys(&sym);
            return (
                FormalBinding::ProgramSymbol(sym),
                ValueTypeInfo::from_adt(ret_adt, ret_elem),
            );
        }

        // 4. Exact `zil-prove/src/expr.rs:1216-1220`: 0-arg `extra` fallback ONLY.
        if arity == 0
            && let Some((_, b, ty)) = self.extra_vars.iter().rev().find(|(n, _, _)| n == name)
        {
            return (b.clone(), ty.clone());
        }

        // 5. Never bind a call callee to a lexical/program value variable; if one
        //    shares the name, mark explicitly ambiguous so rename fails closed.
        if self.value_binders.iter().any(|(n, _, _)| n == name)
            || self.program_vars.contains_key(name)
            || self.extra_vars.iter().any(|(n, _, _)| n == name)
        {
            return (
                FormalBinding::Ambiguous {
                    name: name.to_owned(),
                    reason: format!(
                        "formal call target `{name}` names a non-callable variable/binding rather than a free function"
                    ),
                },
                ValueTypeInfo::default(),
            );
        }

        (
            FormalBinding::Unresolved(name.to_owned()),
            ValueTypeInfo::default(),
        )
    }

    /// Resolves a lemma/law/axiom identifier in `#proof` `rw`/`apply` steps.
    fn resolve_lemma_ident(&self, name: &str) -> FormalBinding {
        if let Some((kind, _)) = self.formal_catalog.items.get(name)
            && Self::is_formal_callable_kind(kind)
        {
            return FormalBinding::FormalItem {
                module_path: self.current_module.clone(),
                kind,
                name: name.to_owned(),
            };
        }
        FormalBinding::Unresolved(name.to_owned())
    }

    /// Resolves a protocol name in `satisfies target: Protocol(...)`.
    fn resolve_protocol_ident(&self, name: &str) -> FormalBinding {
        if let Some((kind, _)) = self.formal_catalog.items.get(name)
            && *kind == "protocol"
        {
            return FormalBinding::FormalItem {
                module_path: self.current_module.clone(),
                kind,
                name: name.to_owned(),
            };
        }
        if let Some(adt_key) =
            self.index
                .resolve_adt_key(&self.current_module, self.module_file, name)
            && let Some(adt_sym) = self.index.adt_symbol(&adt_key)
        {
            return FormalBinding::ProgramSymbol(self.canon_sym(&adt_sym));
        }
        FormalBinding::Unresolved(name.to_owned())
    }

    fn walk_expr(&mut self, expr: &SpannedFormalExpr) -> ValueTypeInfo {
        match expr {
            SpannedFormalExpr::Bool(_, _)
            | SpannedFormalExpr::Int(_, _)
            | SpannedFormalExpr::Str(_, _)
            | SpannedFormalExpr::EmptySeq(_) => ValueTypeInfo::default(),
            SpannedFormalExpr::Ident(id) => {
                let (binding, ty) = self.resolve_value_ident(&id.name);
                self.record(id, binding);
                ty
            }
            SpannedFormalExpr::ListLit(xs) => {
                let mut elem_adt = None;
                for x in xs {
                    let xty = self.walk_expr(x);
                    if elem_adt.is_none() {
                        elem_adt = xty.adt_key;
                    }
                }
                ValueTypeInfo::from_adt(None, elem_adt)
            }
            SpannedFormalExpr::Unary { expr: inner, .. } => self.walk_expr(inner),
            SpannedFormalExpr::Cast { expr: inner, ty } => {
                self.walk_expr(inner);
                self.resolve_type_text(ty)
            }
            SpannedFormalExpr::Deref(inner) => self.walk_expr(inner),
            SpannedFormalExpr::Binary { lhs, rhs, .. } => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
                ValueTypeInfo::default()
            }
            SpannedFormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                self.walk_expr(cond);
                let t_ty = self.walk_expr(then_br);
                let e_ty = self.walk_expr(else_br);
                if t_ty.adt_key.is_some() || t_ty.elem_adt_key.is_some() {
                    t_ty
                } else {
                    e_ty
                }
            }
            SpannedFormalExpr::Old(inner) => {
                let prev = self.in_old;
                self.in_old = true;
                let ty = self.walk_expr(inner);
                self.in_old = prev;
                ty
            }
            SpannedFormalExpr::Final(inner) => self.walk_expr(inner),
            SpannedFormalExpr::Contribution(inner) => {
                self.walk_expr(inner);
                ValueTypeInfo::default()
            }
            SpannedFormalExpr::Index { base, index } => {
                let base_ty = self.walk_expr(base);
                self.walk_expr(index);
                ValueTypeInfo::from_adt(base_ty.elem_adt_key, None)
            }
            SpannedFormalExpr::Slice { base, start, end } => {
                let base_ty = self.walk_expr(base);
                if let Some(s) = start {
                    self.walk_expr(s);
                }
                if let Some(e) = end {
                    self.walk_expr(e);
                }
                ValueTypeInfo::from_adt(None, base_ty.elem_adt_key)
            }
            SpannedFormalExpr::Call { callee, args } => {
                let (binding, ret_ty) = self.resolve_call_callee(&callee.name, args.len());
                self.record(callee, binding);
                for a in args {
                    self.walk_expr(a);
                }
                ret_ty
            }
            SpannedFormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => {
                // Exact `zil-prove/src/expr.rs:1164-1169`: `Seq.empty()` intercepts
                // BEFORE evaluating `Seq` against locals/params.
                if method.name == "empty"
                    && args.is_empty()
                    && let SpannedFormalExpr::Ident(recv_id) = receiver.as_ref()
                    && recv_id.name == "Seq"
                {
                    self.record(recv_id, FormalBinding::Builtin("Seq"));
                    self.record(method, FormalBinding::Builtin("Seq.empty"));
                    return ValueTypeInfo::default();
                }
                let recv_ty = self.walk_expr(receiver);
                for a in args {
                    self.walk_expr(a);
                }
                // Exact `zil-prove/src/expr.rs:1170-1188` built-in method interception:
                // fires BEFORE `try_inline_pure_method`.
                if args.is_empty() && matches!(method.name.as_str(), "seq" | "view" | "len") {
                    let tag = match method.name.as_str() {
                        "seq" => "method:seq",
                        "view" => "method:view",
                        _ => "method:len",
                    };
                    self.record(method, FormalBinding::Builtin(tag));
                    return ValueTypeInfo::from_adt(None, recv_ty.elem_adt_key);
                }
                if args.len() == 1 && method.name == "is_prefix_of" {
                    self.record(method, FormalBinding::Builtin("method:is_prefix_of"));
                    return ValueTypeInfo::default();
                }
                if let Some(target_mod) = &recv_ty.module_path {
                    if let Some((sym, adt_key, elem_adt_key)) =
                        self.index.module_item_info(target_mod, &method.name)
                    {
                        if Self::is_free_callable_kind(sym.kind) {
                            let expected = self
                                .index
                                .symbol_info(&sym)
                                .and_then(|r| fn_param_count_from_ty_str(&r.ty));
                            if let Some(exp) = expected
                                && exp != args.len()
                            {
                                self.record(
                                    method,
                                    FormalBinding::Ambiguous {
                                        name: method.name.clone(),
                                        reason: format!(
                                            "module call `{}.{}` expects {exp} arg(s), got {}",
                                            target_mod,
                                            method.name,
                                            args.len()
                                        ),
                                    },
                                );
                                return ValueTypeInfo::default();
                            }
                            self.record(method, FormalBinding::ProgramSymbol(self.canon_sym(&sym)));
                            return ValueTypeInfo::from_adt(adt_key, elem_adt_key);
                        }
                        self.record(
                            method,
                            FormalBinding::Ambiguous {
                                name: method.name.clone(),
                                reason: format!(
                                    "non-callable item `{}.{}` invoked as function in formal expression",
                                    target_mod, method.name
                                ),
                            },
                        );
                        return ValueTypeInfo::default();
                    }
                    self.record(method, FormalBinding::Unresolved(method.name.clone()));
                    return ValueTypeInfo::default();
                }
                if let Some(adt_key) = &recv_ty.adt_key {
                    let methods = self.index.adt_methods(adt_key);
                    let matching: Vec<_> =
                        methods.iter().filter(|m| m.name == method.name).collect();
                    if let Some(first) = matching.first() {
                        let first_canon = self.canon_sym(&first.symbol);
                        if !matching
                            .iter()
                            .all(|m| self.canon_sym(&m.symbol) == first_canon)
                        {
                            self.record(
                                method,
                                FormalBinding::Ambiguous {
                                    name: method.name.clone(),
                                    reason: format!(
                                        "ambiguous method `{}` on `{adt_key}` in formal expression",
                                        method.name
                                    ),
                                },
                            );
                            return ValueTypeInfo::default();
                        }
                        let expected_params = if recv_ty.is_type_namespace {
                            args.len()
                        } else {
                            args.len() + 1
                        };
                        if let Some(actual_params) = fn_param_count_from_ty_str(&first.ty)
                            && actual_params != expected_params
                        {
                            self.record(
                                method,
                                FormalBinding::Ambiguous {
                                    name: method.name.clone(),
                                    reason: format!(
                                        "method `{}` on `{adt_key}` arity mismatch (expected {actual_params} total params, got {expected_params})",
                                        method.name
                                    ),
                                },
                            );
                            return ValueTypeInfo::default();
                        }
                        self.record(method, FormalBinding::ProgramSymbol(first_canon));
                        return ValueTypeInfo::from_adt(
                            first.adt_key.clone(),
                            first.elem_adt_key.clone(),
                        );
                    }
                    if recv_ty.is_type_namespace {
                        let variants = self.index.adt_variants(adt_key);
                        if let Some(v) = variants.iter().find(|v| v.name == method.name) {
                            self.record(
                                method,
                                FormalBinding::ProgramSymbol(self.canon_sym(&v.symbol)),
                            );
                            return ValueTypeInfo::from_adt(Some(adt_key.clone()), None);
                        }
                    }
                }
                self.record(method, FormalBinding::Unresolved(method.name.clone()));
                ValueTypeInfo::default()
            }
            SpannedFormalExpr::Field { base, name: field } => {
                let base_ty = self.walk_expr(base);
                if let Some(target_mod) = &base_ty.module_path {
                    if let Some((sym, adt_key, elem_adt_key)) =
                        self.index.module_item_info(target_mod, &field.name)
                    {
                        if sym.kind == SymbolKind::Const {
                            self.record(field, FormalBinding::ProgramSymbol(self.canon_sym(&sym)));
                            return ValueTypeInfo::from_adt(adt_key, elem_adt_key);
                        }
                        if Self::is_type_symbol_kind(sym.kind) {
                            let resolved_adt = match sym.kind {
                                SymbolKind::Struct | SymbolKind::Enum => {
                                    Some(format!("{}::{}", sym.module_path, field.name))
                                }
                                _ => adt_key,
                            };
                            self.record(field, FormalBinding::ProgramSymbol(self.canon_sym(&sym)));
                            return ValueTypeInfo::type_namespace(resolved_adt);
                        }
                        self.record(
                            field,
                            FormalBinding::Ambiguous {
                                name: field.name.clone(),
                                reason: format!(
                                    "non-value item `{}.{}` accessed without call in formal expression",
                                    target_mod, field.name
                                ),
                            },
                        );
                        return ValueTypeInfo::default();
                    }
                    self.record(field, FormalBinding::Unresolved(field.name.clone()));
                    return ValueTypeInfo::default();
                }
                if let Some(adt_key) = &base_ty.adt_key {
                    if base_ty.is_type_namespace {
                        if let Some(v) = self
                            .index
                            .adt_variants(adt_key)
                            .into_iter()
                            .find(|v| v.name == field.name)
                        {
                            self.record(
                                field,
                                FormalBinding::ProgramSymbol(self.canon_sym(&v.symbol)),
                            );
                            return ValueTypeInfo::from_adt(Some(adt_key.clone()), None);
                        }
                    } else if let Some(f) = self
                        .index
                        .adt_fields(adt_key)
                        .into_iter()
                        .find(|f| f.name == field.name)
                    {
                        self.record(
                            field,
                            FormalBinding::ProgramSymbol(self.canon_sym(&f.symbol)),
                        );
                        return ValueTypeInfo::from_adt(f.adt_key, f.elem_adt_key);
                    }
                }
                if let Some((gs_mod, gs_name)) = &base_ty.ghost_struct
                    && let Some((_, fields)) = self.formal_catalog.items.get(gs_name)
                    && let Some(fty) = fields.get(&field.name)
                {
                    self.record(
                        field,
                        FormalBinding::FormalItem {
                            module_path: gs_mod.clone(),
                            kind: "ghost_field",
                            name: format!("{gs_name}.{}", field.name),
                        },
                    );
                    let f_adt = self.index.resolve_adt_key(gs_mod, self.module_file, fty);
                    return ValueTypeInfo::from_adt(f_adt, None);
                }
                self.record(field, FormalBinding::Unresolved(field.name.clone()));
                ValueTypeInfo::default()
            }
            SpannedFormalExpr::Quant { var, ty, body, .. } => {
                let vty = self.resolve_type_text(ty);
                let b = self.fresh_local("quant");
                self.record(var, b.clone());
                self.value_binders.push((var.name.clone(), b, vty));
                self.walk_expr(body);
                self.value_binders.pop();
                ValueTypeInfo::default()
            }
            SpannedFormalExpr::Lambda { params, body } => {
                let saved = self.value_binders.len();
                for p in params {
                    let b = self.fresh_local("lambda");
                    self.record(p, b.clone());
                    self.value_binders
                        .push((p.name.clone(), b, ValueTypeInfo::default()));
                }
                let ty = self.walk_expr(body);
                self.value_binders.truncate(saved);
                ty
            }
        }
    }

    fn walk_ghost_stmt(&mut self, stmt: &SpannedGhostStmt) {
        match stmt {
            SpannedGhostStmt::Assign { target, value }
            | SpannedGhostStmt::OrAssign { target, value }
            | SpannedGhostStmt::AddAssign { target, value } => {
                let (b, _) = self.resolve_value_ident(&target.name);
                self.record(target, b);
                self.walk_expr(value);
            }
            SpannedGhostStmt::Assert(e) | SpannedGhostStmt::Consume(e) => {
                self.walk_expr(e);
            }
            SpannedGhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                self.walk_expr(cond);
                for s in then_stmts {
                    self.walk_ghost_stmt(s);
                }
                for s in else_stmts {
                    self.walk_ghost_stmt(s);
                }
            }
        }
    }

    fn walk_proof_steps(&mut self, steps: &[SpannedProofStep]) {
        for step in steps {
            match step {
                SpannedProofStep::Refl | SpannedProofStep::Smt => {}
                SpannedProofStep::Induct { var, base, step } => {
                    let (b, _) = self.resolve_value_ident(&var.name);
                    self.record(var, b);
                    self.walk_proof_steps(base);
                    self.walk_proof_steps(step);
                }
                SpannedProofStep::Cases { expr, branches } => {
                    self.walk_expr(expr);
                    for (_, sub) in branches {
                        self.walk_proof_steps(sub);
                    }
                }
                SpannedProofStep::Rw { lemma, .. } => {
                    let b = self.resolve_lemma_ident(&lemma.name);
                    self.record(lemma, b);
                }
                SpannedProofStep::Apply { lemma, args } => {
                    let b = self.resolve_lemma_ident(&lemma.name);
                    self.record(lemma, b);
                    for a in args {
                        self.walk_expr(a);
                    }
                }
                SpannedProofStep::UseIh { args } => {
                    for a in args {
                        self.walk_expr(a);
                    }
                }
                SpannedProofStep::Have { name, prop, by } => {
                    self.walk_expr(prop);
                    self.walk_proof_steps(by);
                    let b = self.fresh_local("have_fact");
                    self.record(name, b.clone());
                    self.extra_vars
                        .push((name.name.clone(), b, ValueTypeInfo::default()));
                }
                SpannedProofStep::Calc(exprs) => {
                    for e in exprs {
                        self.walk_expr(e);
                    }
                }
                SpannedProofStep::Consume(e) | SpannedProofStep::Assert(e) => {
                    self.walk_expr(e);
                }
            }
        }
    }

    fn walk_after_clause(&mut self, after: &SpannedAfterClause, proto_adt: Option<&str>) {
        if let Some(adt_key) = proto_adt {
            let methods = self.index.adt_methods(adt_key);
            let matching: Vec<_> = methods
                .iter()
                .filter(|m| m.name == after.callee.name)
                .collect();
            if let Some(first) = matching.first() {
                let canon = self.canon_sym(&first.symbol);
                if matching.iter().all(|m| self.canon_sym(&m.symbol) == canon) {
                    self.record(&after.callee, FormalBinding::ProgramSymbol(canon));
                } else {
                    self.record(
                        &after.callee,
                        FormalBinding::Ambiguous {
                            name: after.callee.name.clone(),
                            reason: format!(
                                "ambiguous `after` method `{}` on `{adt_key}`",
                                after.callee.name
                            ),
                        },
                    );
                }
            } else if let Some((sym, _, _)) = self
                .index
                .module_item_info(&self.current_module, &after.callee.name)
                && Self::is_free_callable_kind(sym.kind)
            {
                self.record(
                    &after.callee,
                    FormalBinding::ProgramSymbol(self.canon_sym(&sym)),
                );
            } else {
                self.record(
                    &after.callee,
                    FormalBinding::Unresolved(after.callee.name.clone()),
                );
            }
        } else if let Some((sym, _, _)) = self
            .index
            .module_item_info(&self.current_module, &after.callee.name)
            && Self::is_free_callable_kind(sym.kind)
        {
            self.record(
                &after.callee,
                FormalBinding::ProgramSymbol(self.canon_sym(&sym)),
            );
        } else {
            // Standalone protocol clause naming a method of an unspecified consumer
            // or a method on a struct in the module: check unique ADT method fallback
            // before recording unresolved.
            let mut method_matches: Vec<SymbolId> = Vec::new();
            for (id, rec) in self.index.all_top_symbols() {
                if id.module_path == self.current_module
                    && id.kind == SymbolKind::Method
                    && rec.name == after.callee.name
                {
                    let c = self.canon_sym(id);
                    if !method_matches.contains(&c) {
                        method_matches.push(c);
                    }
                }
            }
            if method_matches.len() == 1 {
                self.record(
                    &after.callee,
                    FormalBinding::ProgramSymbol(method_matches[0].clone()),
                );
            } else if method_matches.len() > 1 {
                self.record(
                    &after.callee,
                    FormalBinding::Ambiguous {
                        name: after.callee.name.clone(),
                        reason: format!(
                            "standalone `after` clause `{}` matches {} distinct methods",
                            after.callee.name,
                            method_matches.len()
                        ),
                    },
                );
            } else {
                self.record(
                    &after.callee,
                    FormalBinding::Unresolved(after.callee.name.clone()),
                );
            }
        }

        let saved = self.extra_vars.len();
        for arg in &after.args {
            let b = self.fresh_local("after_arg");
            self.record(arg, b.clone());
            self.extra_vars
                .push((arg.name.clone(), b, ValueTypeInfo::default()));
        }
        if let Some(ret) = &after.ret {
            let b = self.fresh_local("after_ret");
            self.record(ret, b.clone());
            self.extra_vars
                .push((ret.name.clone(), b, ValueTypeInfo::default()));
        }
        for st in &after.stmts {
            self.walk_ghost_stmt(st);
        }
        self.extra_vars.truncate(saved);
    }

    fn walk_clause(
        &mut self,
        clause: &SpannedFormalClause,
        fn_ret_ty: &ValueTypeInfo,
        proto_adt: Option<&str>,
    ) {
        match clause {
            SpannedFormalClause::Requires(e)
            | SpannedFormalClause::Invariant(e)
            | SpannedFormalClause::Decreases(e)
            | SpannedFormalClause::Stable(e)
            | SpannedFormalClause::Modifies(e) => {
                self.walk_expr(e);
            }
            SpannedFormalClause::Terminates => {}
            SpannedFormalClause::Ensures(e) => {
                let saved = self.extra_vars.len();
                self.extra_vars.push((
                    "result".to_owned(),
                    FormalBinding::ImplicitResult {
                        owner: self.owner_label.clone(),
                    },
                    fn_ret_ty.clone(),
                ));
                self.walk_expr(e);
                self.extra_vars.truncate(saved);
            }
            SpannedFormalClause::EnsuresCancel(e) => {
                let saved = self.extra_vars.len();
                self.extra_vars.push((
                    "result".to_owned(),
                    FormalBinding::ImplicitResult {
                        owner: self.owner_label.clone(),
                    },
                    fn_ret_ty.clone(),
                ));
                for flag in ["cancelled", "inactive", "rejected"] {
                    self.extra_vars.push((
                        flag.to_owned(),
                        FormalBinding::ImplicitProtocolFlag(flag),
                        ValueTypeInfo::default(),
                    ));
                }
                self.walk_expr(e);
                self.extra_vars.truncate(saved);
            }
            SpannedFormalClause::GhostLet { name, value } => {
                let vty = self.walk_expr(value);
                let b = self.fresh_local("ghost_let");
                self.record(name, b.clone());
                self.extra_vars.push((name.name.clone(), b, vty));
            }
            SpannedFormalClause::GhostVar { name, value } => {
                let vty = self.walk_expr(value);
                let b = self.fresh_local("ghost_var");
                self.record(name, b.clone());
                self.extra_vars.push((name.name.clone(), b, vty));
            }
            SpannedFormalClause::After(after) => {
                self.walk_after_clause(after, proto_adt);
            }
            SpannedFormalClause::Satisfies {
                target,
                protocol,
                args,
            } => {
                let saved = self.extra_vars.len();
                self.extra_vars.push((
                    "result".to_owned(),
                    FormalBinding::ImplicitResult {
                        owner: self.owner_label.clone(),
                    },
                    fn_ret_ty.clone(),
                ));
                let (tb, _) = self.resolve_value_ident(&target.name);
                self.record(target, tb);
                let pb = self.resolve_protocol_ident(&protocol.name);
                self.record(protocol, pb);
                for (arg_name, _, expr) in args {
                    if let Some(an) = arg_name {
                        self.record(
                            an,
                            FormalBinding::FormalItem {
                                module_path: self.current_module.clone(),
                                kind: "protocol_arg",
                                name: format!("{}.{}", protocol.name, an.name),
                            },
                        );
                    }
                    self.walk_expr(expr);
                }
                self.extra_vars.truncate(saved);
            }
            SpannedFormalClause::ProofBlock(steps) => {
                self.walk_proof_steps(steps);
            }
            SpannedFormalClause::NoTrap
            | SpannedFormalClause::NoAlloc
            | SpannedFormalClause::NoOom
            | SpannedFormalClause::Reason(_) => {}
        }
    }
}

fn is_formal_primitive_type(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "str"
            | "char"
            | "Int"
            | "Nat"
            | "Bool"
            | "Seq"
            | "Set"
            | "Map"
            | "Vec"
            | "Option"
            | "Result"
            | "Pool"
            | "Cell"
            | "Mutex"
    )
}

fn extract_seq_element_type(ty: &str) -> Option<&str> {
    let s = ty.trim();
    if let Some(rest) = s
        .strip_prefix("Vec<")
        .or_else(|| s.strip_prefix("Seq<"))
        .and_then(|r| r.strip_suffix('>'))
    {
        return Some(rest.trim());
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return Some(inner.split(';').next().unwrap_or(inner).trim());
    }
    None
}

fn type_ref_text(ty: &TypeRef) -> String {
    match &ty.kind {
        TypeKind::Named { path, .. } => path.join("."),
        TypeKind::Ref { ty: inner, .. }
        | TypeKind::ScopePtr { ty: inner, .. }
        | TypeKind::RawPtr { ty: inner, .. }
        | TypeKind::Group(inner) => type_ref_text(inner),
        _ => String::new(),
    }
}

fn symbol_matches_decl_target(sym_kind: SymbolKind, target_kind: DeclTargetKind) -> bool {
    match target_kind {
        DeclTargetKind::Callable => {
            matches!(
                sym_kind,
                SymbolKind::Function | SymbolKind::Method | SymbolKind::ForeignFunction
            )
        }
        DeclTargetKind::TypeAdt => matches!(sym_kind, SymbolKind::Struct | SymbolKind::Enum),
        DeclTargetKind::CallableOrFormal => matches!(
            sym_kind,
            SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::ForeignFunction
                | SymbolKind::Struct
                | SymbolKind::Enum
        ),
    }
}

/// Resolves the target path of `#spec target`, `#inv target`, or `#proof target`,
/// recording every path segment and returning the resolved target symbol (if it
/// points to a ZIL program item) and optional owning ADT key.
fn resolve_decl_target(
    binder: &mut FormalBinder<'_>,
    target: &[SpannedIdent],
    enclosing: Option<&EnclosingContainer>,
    target_kind: DeclTargetKind,
) -> (Option<SymbolId>, Option<String>) {
    if target.is_empty() {
        return (None, None);
    }

    // Single-segment target inside an enclosing `struct`/`trait`/`impl`.
    if target.len() == 1
        && target_kind != DeclTargetKind::TypeAdt
        && let Some(enc) = enclosing
    {
        let seg = &target[0];
        if let Some(adt_key) = &enc.adt_key {
            let methods = binder.index.adt_methods(adt_key);
            if let Some(m) = methods.iter().find(|m| {
                m.name == seg.name
                    && binder.index.symbol_info(&m.symbol).is_some_and(|rec| {
                        rec.location.file == enc.container_span.file
                            && enc.container_span.start <= rec.location.full_span.start
                            && rec.location.full_span.end <= enc.container_span.end
                    })
            }) {
                let sym = binder.canon_sym(&m.symbol);
                binder.record(seg, FormalBinding::ProgramSymbol(sym));
                return (Some(m.symbol.clone()), Some(adt_key.clone()));
            }
            if let Some(m) = methods.iter().find(|m| m.name == seg.name) {
                let sym = binder.canon_sym(&m.symbol);
                binder.record(seg, FormalBinding::ProgramSymbol(sym));
                return (Some(m.symbol.clone()), Some(adt_key.clone()));
            }
        }
        if let Some(trait_sym) = &enc.trait_sym
            && let Some((id, _)) = binder.index.all_top_symbols().iter().find(|(id, rec)| {
                id.module_path == trait_sym.module_path
                    && id.kind == SymbolKind::Method
                    && rec.name == seg.name
                    && rec.location.file == enc.container_span.file
                    && enc.container_span.start <= rec.location.full_span.start
                    && rec.location.full_span.end <= enc.container_span.end
            })
        {
            let sym = binder.canon_sym(id);
            binder.record(seg, FormalBinding::ProgramSymbol(sym));
            return (Some(id.clone()), None);
        }
    }

    // Single-segment target in module scope (or `.zilp` sidecar).
    if target.len() == 1 {
        let seg = &target[0];
        if let Some((sym, adt_key, _)) = binder
            .index
            .module_item_info(&binder.current_module, &seg.name)
        {
            if symbol_matches_decl_target(sym.kind, target_kind) {
                let canon = binder.canon_sym(&sym);
                binder.record(seg, FormalBinding::ProgramSymbol(canon));
                let resolved_adt = match sym.kind {
                    SymbolKind::Struct | SymbolKind::Enum => {
                        Some(format!("{}::{}", sym.module_path, seg.name))
                    }
                    _ => adt_key,
                };
                return (Some(sym), resolved_adt);
            }
            binder.record(
                seg,
                FormalBinding::Ambiguous {
                    name: seg.name.clone(),
                    reason: format!(
                        "formal declaration target `{}` has incompatible symbol kind {:?}",
                        seg.name, sym.kind
                    ),
                },
            );
            return (None, None);
        }
        if target_kind == DeclTargetKind::CallableOrFormal
            && let Some((kind, _)) = binder.formal_catalog.items.get(&seg.name)
        {
            binder.record(
                seg,
                FormalBinding::FormalItem {
                    module_path: binder.current_module.clone(),
                    kind,
                    name: seg.name.clone(),
                },
            );
            return (None, None);
        }
        binder.record(seg, FormalBinding::Unresolved(seg.name.clone()));
        return (None, None);
    }

    // Two-segment target: `[Type, method]` or `[alias, item]`.
    if target.len() == 2 {
        let a = &target[0];
        let b = &target[1];
        let local_adt_key = format!("{}::{}", binder.current_module, a.name);
        if target_kind != DeclTargetKind::TypeAdt
            && let Some(adt_sym) = binder.index.adt_symbol(&local_adt_key)
        {
            binder.record(a, FormalBinding::ProgramSymbol(binder.canon_sym(&adt_sym)));
            let methods = binder.index.adt_methods(&local_adt_key);
            let matching: Vec<_> = methods.iter().filter(|m| m.name == b.name).collect();
            if let Some(first) = matching.first() {
                let canon = binder.canon_sym(&first.symbol);
                if matching
                    .iter()
                    .all(|m| binder.canon_sym(&m.symbol) == canon)
                {
                    binder.record(b, FormalBinding::ProgramSymbol(canon));
                    return (Some(first.symbol.clone()), Some(local_adt_key));
                }
                binder.record(
                    b,
                    FormalBinding::Ambiguous {
                        name: b.name.clone(),
                        reason: format!("ambiguous target method `{}.{}`", a.name, b.name),
                    },
                );
                return (None, Some(local_adt_key));
            }
            binder.record(b, FormalBinding::Unresolved(b.name.clone()));
            return (None, Some(local_adt_key));
        }
        if target_kind != DeclTargetKind::TypeAdt
            && let Some((trait_sym, _, _)) = binder
                .index
                .module_item_info(&binder.current_module, &a.name)
            && trait_sym.kind == SymbolKind::Trait
        {
            binder.record(
                a,
                FormalBinding::ProgramSymbol(binder.canon_sym(&trait_sym)),
            );
            let expected_qname = format!("{}::{}", a.name, b.name);
            if let Some((id, _)) = binder.index.all_top_symbols().iter().find(|(id, _)| {
                id.module_path == binder.current_module
                    && id.kind == SymbolKind::Method
                    && id.qualified_name == expected_qname
            }) {
                binder.record(b, FormalBinding::ProgramSymbol(binder.canon_sym(id)));
                return (Some(id.clone()), None);
            }
            binder.record(b, FormalBinding::Unresolved(b.name.clone()));
            return (None, None);
        }
        if let Some((imp_binding, target_mod)) = binder.lookup_import_alias(&a.name) {
            binder.record(a, imp_binding);
            if let Some((sym, adt_key, _)) = binder.index.module_item_info(&target_mod, &b.name) {
                if symbol_matches_decl_target(sym.kind, target_kind) {
                    binder.record(b, FormalBinding::ProgramSymbol(binder.canon_sym(&sym)));
                    let resolved_adt = match sym.kind {
                        SymbolKind::Struct | SymbolKind::Enum => {
                            Some(format!("{}::{}", sym.module_path, b.name))
                        }
                        _ => adt_key,
                    };
                    return (Some(sym), resolved_adt);
                }
                binder.record(
                    b,
                    FormalBinding::Ambiguous {
                        name: b.name.clone(),
                        reason: format!(
                            "formal declaration target `{}.{}` has incompatible symbol kind {:?}",
                            a.name, b.name, sym.kind
                        ),
                    },
                );
                return (None, None);
            }
            binder.record(b, FormalBinding::Unresolved(b.name.clone()));
            return (None, None);
        }
        binder.record(a, FormalBinding::Unresolved(a.name.clone()));
        binder.record(b, FormalBinding::Unresolved(b.name.clone()));
        return (None, None);
    }

    // 3+ segments: `[import_alias, Type, method]` or nested module path.
    let first = &target[0];
    if let Some((imp_binding, mut mod_path)) = binder.lookup_import_alias(&first.name) {
        binder.record(first, imp_binding);
        let rest = &target[1..];
        if rest.len() == 2 && target_kind != DeclTargetKind::TypeAdt {
            let adt_seg = &rest[0];
            let meth_seg = &rest[1];
            let adt_key = format!("{mod_path}::{}", adt_seg.name);
            if let Some(adt_sym) = binder.index.adt_symbol(&adt_key) {
                binder.record(
                    adt_seg,
                    FormalBinding::ProgramSymbol(binder.canon_sym(&adt_sym)),
                );
                let methods = binder.index.adt_methods(&adt_key);
                let matching: Vec<_> = methods.iter().filter(|m| m.name == meth_seg.name).collect();
                if let Some(first_m) = matching.first() {
                    let canon = binder.canon_sym(&first_m.symbol);
                    if matching
                        .iter()
                        .all(|m| binder.canon_sym(&m.symbol) == canon)
                    {
                        binder.record(meth_seg, FormalBinding::ProgramSymbol(canon));
                        return (Some(first_m.symbol.clone()), Some(adt_key));
                    }
                    binder.record(
                        meth_seg,
                        FormalBinding::Ambiguous {
                            name: meth_seg.name.clone(),
                            reason: format!(
                                "ambiguous target method `{}.{}`",
                                adt_seg.name, meth_seg.name
                            ),
                        },
                    );
                    return (None, Some(adt_key));
                }
                binder.record(meth_seg, FormalBinding::Unresolved(meth_seg.name.clone()));
                return (None, Some(adt_key));
            }
        }
        for mid in &rest[..rest.len() - 1] {
            if !mod_path.is_empty() {
                mod_path.push('.');
            }
            mod_path.push_str(&mid.name);
            binder.record(
                mid,
                FormalBinding::FormalItem {
                    module_path: mod_path.clone(),
                    kind: "module",
                    name: mid.name.clone(),
                },
            );
        }
        let last = &rest[rest.len() - 1];
        if let Some((sym, adt_key, _)) = binder.index.module_item_info(&mod_path, &last.name) {
            if symbol_matches_decl_target(sym.kind, target_kind) {
                binder.record(last, FormalBinding::ProgramSymbol(binder.canon_sym(&sym)));
                return (Some(sym), adt_key);
            }
            binder.record(
                last,
                FormalBinding::Ambiguous {
                    name: last.name.clone(),
                    reason: format!(
                        "formal declaration target `{}` has incompatible symbol kind {:?}",
                        last.name, sym.kind
                    ),
                },
            );
            return (None, None);
        }
        binder.record(last, FormalBinding::Unresolved(last.name.clone()));
        return (None, None);
    }

    for seg in target {
        binder.record(seg, FormalBinding::Unresolved(seg.name.clone()));
    }
    (None, None)
}

fn populate_program_vars_from_bindings(
    binder: &mut FormalBinder<'_>,
    bindings: BTreeMap<String, VisibleLocalBinding>,
) {
    for (name, lb) in bindings {
        let sym = binder.canon_sym(&lb.symbol);
        let adt_key = lb.adt_key.or_else(|| {
            binder
                .index
                .resolve_adt_key(&binder.current_module, binder.module_file, &lb.ty)
        });
        binder.program_vars.insert(
            name,
            (
                FormalBinding::ProgramSymbol(sym),
                ValueTypeInfo::from_adt(adt_key, lb.elem_adt_key),
            ),
        );
    }
}

fn decl_container_tag(decl: &SpannedFormalDecl, is_sidecar: bool) -> &'static str {
    match (decl, is_sidecar) {
        (SpannedFormalDecl::Spec(_), false) => "inline:spec",
        (SpannedFormalDecl::Spec(_), true) => "sidecar:spec",
        (SpannedFormalDecl::Inv(_), false) => "inline:inv",
        (SpannedFormalDecl::Inv(_), true) => "sidecar:inv",
        (SpannedFormalDecl::Model(_), false) => "inline:model",
        (SpannedFormalDecl::Model(_), true) => "sidecar:model",
        (SpannedFormalDecl::Lemma(_), false) => "inline:lemma",
        (SpannedFormalDecl::Lemma(_), true) => "sidecar:lemma",
        (SpannedFormalDecl::Law(_), false) => "inline:law",
        (SpannedFormalDecl::Law(_), true) => "sidecar:law",
        (SpannedFormalDecl::Protocol(_), false) => "inline:protocol",
        (SpannedFormalDecl::Protocol(_), true) => "sidecar:protocol",
        (SpannedFormalDecl::Proof(_), false) => "inline:proof",
        (SpannedFormalDecl::Proof(_), true) => "sidecar:proof",
        (SpannedFormalDecl::Axiom(_), false) => "inline:axiom",
        (SpannedFormalDecl::Axiom(_), true) => "sidecar:axiom",
        (SpannedFormalDecl::GhostStruct(_), false) => "inline:ghost_struct",
        (SpannedFormalDecl::GhostStruct(_), true) => "sidecar:ghost_struct",
    }
}

fn stmt_container_tag(stmt: &SpannedFormalStmtNode) -> &'static str {
    match stmt {
        SpannedFormalStmtNode::Assert(_) => "stmt:assert",
        SpannedFormalStmtNode::Invariant(_) => "stmt:invariant",
        SpannedFormalStmtNode::Decreases(_) => "stmt:decreases",
        SpannedFormalStmtNode::Ghost(_) => "stmt:ghost",
        SpannedFormalStmtNode::Proof(_) => "stmt:proof",
        SpannedFormalStmtNode::Reason(_) => "stmt:reason",
    }
}

fn register_formal_decl_in_catalog(decl: &SpannedFormalDecl, catalog: &mut ModuleFormalCatalog) {
    match decl {
        SpannedFormalDecl::Model(m) => {
            catalog
                .items
                .insert(m.name.name.clone(), ("model", BTreeMap::new()));
        }
        SpannedFormalDecl::Lemma(l) => {
            catalog
                .items
                .insert(l.name.name.clone(), ("lemma", BTreeMap::new()));
        }
        SpannedFormalDecl::Law(l) => {
            catalog
                .items
                .insert(l.name.name.clone(), ("law", BTreeMap::new()));
        }
        SpannedFormalDecl::Protocol(p) => {
            catalog
                .items
                .insert(p.name.name.clone(), ("protocol", BTreeMap::new()));
        }
        SpannedFormalDecl::Axiom(a) => {
            catalog
                .items
                .insert(a.name.name.clone(), ("axiom", BTreeMap::new()));
        }
        SpannedFormalDecl::GhostStruct(g) => {
            let fields = g
                .fields
                .iter()
                .map(|(n, t)| (n.name.clone(), t.text.clone()))
                .collect();
            catalog
                .items
                .insert(g.name.name.clone(), ("ghost_struct", fields));
        }
        SpannedFormalDecl::Spec(_) | SpannedFormalDecl::Inv(_) | SpannedFormalDecl::Proof(_) => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_formal_decl(
    index: &SemanticIndex,
    user_files: &BTreeSet<FileId>,
    current_module: &str,
    module_file: FileId,
    source_text: &str,
    formal_catalog: &ModuleFormalCatalog,
    decl: &SpannedFormalDecl,
    decl_key: String,
    enclosing: Option<&EnclosingContainer>,
    sites: &mut Vec<BoundFormalSite>,
) {
    let owner_label = decl_key.clone();
    let mut binder = FormalBinder {
        index,
        user_files,
        current_module: current_module.to_owned(),
        module_file,
        source_text,
        formal_catalog,
        decl_key,
        owner_label: owner_label.clone(),
        next_local_idx: 0,
        value_binders: Vec::new(),
        type_binders: Vec::new(),
        extra_vars: Vec::new(),
        program_vars: BTreeMap::new(),
        in_old: false,
        sites,
    };

    match decl {
        SpannedFormalDecl::Spec(sp) => {
            let (fn_sym, owner_adt) =
                resolve_decl_target(&mut binder, &sp.target, enclosing, DeclTargetKind::Callable);
            let mut fn_ret_ty = ValueTypeInfo::default();
            if let Some(ref sym) = fn_sym {
                let params = index.fn_param_bindings(sym);
                populate_program_vars_from_bindings(&mut binder, params);
                let (ret_adt, ret_elem) = index.fn_result_adt_keys(sym);
                fn_ret_ty = ValueTypeInfo::from_adt(ret_adt, ret_elem);
            }
            if !binder.program_vars.contains_key("self")
                && let Some(ref adt_key) = owner_adt
            {
                binder.program_vars.insert(
                    "self".to_owned(),
                    (
                        FormalBinding::ImplicitSelf {
                            owner: owner_label.clone(),
                        },
                        ValueTypeInfo::from_adt(Some(adt_key.clone()), None),
                    ),
                );
            }
            for clause in &sp.clauses {
                binder.walk_clause(clause, &fn_ret_ty, owner_adt.as_deref());
            }
        }
        SpannedFormalDecl::Inv(iv) => {
            let (_, owner_adt) =
                resolve_decl_target(&mut binder, &iv.target, enclosing, DeclTargetKind::TypeAdt);
            if let Some(ref adt_key) = owner_adt {
                binder.program_vars.insert(
                    "self".to_owned(),
                    (
                        FormalBinding::ImplicitSelf {
                            owner: owner_label.clone(),
                        },
                        ValueTypeInfo::from_adt(Some(adt_key.clone()), None),
                    ),
                );
                for f in index.adt_fields(adt_key) {
                    binder.program_vars.insert(
                        f.name,
                        (
                            FormalBinding::ProgramSymbol(binder.canon_sym(&f.symbol)),
                            ValueTypeInfo::from_adt(f.adt_key, f.elem_adt_key),
                        ),
                    );
                }
            }
            for clause in &iv.clauses {
                binder.walk_clause(clause, &ValueTypeInfo::default(), owner_adt.as_deref());
            }
        }
        SpannedFormalDecl::Model(m) => {
            binder.record(
                &m.name,
                FormalBinding::FormalItem {
                    module_path: current_module.to_owned(),
                    kind: "model",
                    name: m.name.name.clone(),
                },
            );
            for g in &m.generics {
                let b = binder.fresh_local("generic_param");
                binder.record(g, b.clone());
                binder.type_binders.push((g.name.clone(), b));
            }
            for (pname, pty) in &m.params {
                let vty = binder.resolve_type_text(pty);
                let b = binder.fresh_local("header_param");
                binder.record(pname, b.clone());
                binder.extra_vars.push((pname.name.clone(), b, vty));
            }
            if let Some(rty) = &m.return_ty {
                binder.resolve_type_text(rty);
            }
            if let Some(body) = &m.body {
                binder.walk_expr(body);
            }
        }
        SpannedFormalDecl::Lemma(l) => {
            binder.record(
                &l.name,
                FormalBinding::FormalItem {
                    module_path: current_module.to_owned(),
                    kind: "lemma",
                    name: l.name.name.clone(),
                },
            );
            for g in &l.generics {
                let b = binder.fresh_local("generic_param");
                binder.record(g, b.clone());
                binder.type_binders.push((g.name.clone(), b));
            }
            for (pname, pty) in &l.params {
                let vty = binder.resolve_type_text(pty);
                let b = binder.fresh_local("header_param");
                binder.record(pname, b.clone());
                binder.extra_vars.push((pname.name.clone(), b, vty));
            }
            let ret_ty = l
                .return_ty
                .as_ref()
                .map(|r| binder.resolve_type_text(r))
                .unwrap_or_default();
            if let Some(dec) = &l.decreases {
                binder.walk_expr(dec);
            }
            for req in &l.requires {
                binder.walk_expr(req);
            }
            for ens in &l.ensures {
                let saved = binder.extra_vars.len();
                binder.extra_vars.push((
                    "result".to_owned(),
                    FormalBinding::ImplicitResult {
                        owner: owner_label.clone(),
                    },
                    ret_ty.clone(),
                ));
                binder.walk_expr(ens);
                binder.extra_vars.truncate(saved);
            }
            binder.walk_proof_steps(&l.proof);
            if let Some(body) = &l.body_expr {
                binder.walk_expr(body);
            }
        }
        SpannedFormalDecl::Law(l) => {
            binder.record(
                &l.name,
                FormalBinding::FormalItem {
                    module_path: current_module.to_owned(),
                    kind: "law",
                    name: l.name.name.clone(),
                },
            );
            for (pname, pty) in &l.params {
                let vty = binder.resolve_type_text(pty);
                let b = binder.fresh_local("header_param");
                binder.record(pname, b.clone());
                binder.extra_vars.push((pname.name.clone(), b, vty));
            }
            binder.walk_expr(&l.prop);
            binder.walk_proof_steps(&l.proof);
        }
        SpannedFormalDecl::Protocol(p) => {
            let proto_adt = index.resolve_adt_key(current_module, module_file, &p.name.name);
            if let Some(ref adt_key) = proto_adt
                && let Some(adt_sym) = index.adt_symbol(adt_key)
            {
                binder.record(
                    &p.name,
                    FormalBinding::ProgramSymbol(binder.canon_sym(&adt_sym)),
                );
            } else {
                binder.record(
                    &p.name,
                    FormalBinding::FormalItem {
                        module_path: current_module.to_owned(),
                        kind: "protocol",
                        name: p.name.name.clone(),
                    },
                );
            }
            for (pname, pty) in &p.params {
                let vty = binder.resolve_type_text(pty);
                let b = binder.fresh_local("header_param");
                binder.record(pname, b.clone());
                binder.extra_vars.push((pname.name.clone(), b, vty));
            }
            for flag in ["cancelled", "inactive", "rejected"] {
                binder.extra_vars.push((
                    flag.to_owned(),
                    FormalBinding::ImplicitProtocolFlag(flag),
                    ValueTypeInfo::default(),
                ));
            }
            for clause in &p.clauses {
                binder.walk_clause(clause, &ValueTypeInfo::default(), proto_adt.as_deref());
            }
        }
        SpannedFormalDecl::Proof(pf) => {
            let (fn_sym, owner_adt) = resolve_decl_target(
                &mut binder,
                &pf.target,
                enclosing,
                DeclTargetKind::CallableOrFormal,
            );
            let mut fn_ret_ty = ValueTypeInfo::default();
            if let Some(ref sym) = fn_sym {
                let params = index.fn_param_bindings(sym);
                populate_program_vars_from_bindings(&mut binder, params);
                let (ret_adt, ret_elem) = index.fn_result_adt_keys(sym);
                fn_ret_ty = ValueTypeInfo::from_adt(ret_adt, ret_elem);
            }
            if !binder.program_vars.contains_key("self")
                && let Some(ref adt_key) = owner_adt
            {
                binder.program_vars.insert(
                    "self".to_owned(),
                    (
                        FormalBinding::ImplicitSelf {
                            owner: owner_label.clone(),
                        },
                        ValueTypeInfo::from_adt(Some(adt_key.clone()), None),
                    ),
                );
            }
            for clause in &pf.clauses {
                binder.walk_clause(clause, &fn_ret_ty, owner_adt.as_deref());
            }
            binder.walk_proof_steps(&pf.steps);
        }
        SpannedFormalDecl::Axiom(a) => {
            binder.record(
                &a.name,
                FormalBinding::FormalItem {
                    module_path: current_module.to_owned(),
                    kind: "axiom",
                    name: a.name.name.clone(),
                },
            );
            for (pname, pty) in &a.params {
                let vty = binder.resolve_type_text(pty);
                let b = binder.fresh_local("header_param");
                binder.record(pname, b.clone());
                binder.extra_vars.push((pname.name.clone(), b, vty));
            }
            binder.walk_expr(&a.prop);
        }
        SpannedFormalDecl::GhostStruct(g) => {
            binder.record(
                &g.name,
                FormalBinding::FormalItem {
                    module_path: current_module.to_owned(),
                    kind: "ghost_struct",
                    name: g.name.name.clone(),
                },
            );
            for (fname, fty) in &g.fields {
                binder.record(
                    fname,
                    FormalBinding::FormalItem {
                        module_path: current_module.to_owned(),
                        kind: "ghost_field",
                        name: format!("{}.{}", g.name.name, fname.name),
                    },
                );
                binder.resolve_type_text(fty);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_formal_stmt(
    index: &SemanticIndex,
    user_files: &BTreeSet<FileId>,
    current_module: &str,
    module_file: FileId,
    source_text: &str,
    formal_catalog: &ModuleFormalCatalog,
    stmt_span: Span,
    stmt: &SpannedFormalStmtNode,
    stmt_key: String,
    sites: &mut Vec<BoundFormalSite>,
) {
    let mut binder = FormalBinder {
        index,
        user_files,
        current_module: current_module.to_owned(),
        module_file,
        source_text,
        formal_catalog,
        decl_key: stmt_key.clone(),
        owner_label: stmt_key,
        next_local_idx: 0,
        value_binders: Vec::new(),
        type_binders: Vec::new(),
        extra_vars: Vec::new(),
        program_vars: BTreeMap::new(),
        in_old: false,
        sites,
    };
    let visible = index.visible_locals_at(module_file, stmt_span.start);
    populate_program_vars_from_bindings(&mut binder, visible);
    match stmt {
        SpannedFormalStmtNode::Assert(e)
        | SpannedFormalStmtNode::Invariant(e)
        | SpannedFormalStmtNode::Decreases(e) => {
            binder.walk_expr(e);
        }
        SpannedFormalStmtNode::Ghost(stmts) => {
            for gs in stmts {
                binder.walk_ghost_stmt(gs);
            }
        }
        SpannedFormalStmtNode::Proof(steps) => {
            binder.walk_proof_steps(steps);
        }
        SpannedFormalStmtNode::Reason(_) => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_module_formal_bindings(
    snapshot: &SemanticQuerySnapshot,
    user_files: &BTreeSet<FileId>,
    src: &SourceIdentity,
    input: &dyn InputView,
    max_source_bytes: usize,
    strict_parse: bool,
    out: &mut SnapshotFormalBindings,
) -> Result<(), RenameRejectReason> {
    let index = snapshot.index();
    let current_module = index
        .file_module_path(src.file_id)
        .unwrap_or(src.logical_path.as_str())
        .to_owned();
    let sidecar_path = input.canonicalize(&src.path.with_extension("zilp"));
    let has_sidecar = input.file_state(&sidecar_path).exists();

    let unit = SourceUnit::new(
        src.file_id,
        src.module_id,
        src.display_path.clone(),
        src.text.as_ref().to_owned(),
    );
    let parsed = zil_syntax::parse(&unit);
    if !parsed.module.has_formal_or_ghost && !has_sidecar {
        return Ok(());
    }

    let mut inline_decls: Vec<(SpannedFormalDecl, Option<EnclosingContainer>)> = Vec::new();
    let mut inline_stmts: Vec<(Span, SpannedFormalStmtNode)> = Vec::new();
    let mut formal_catalog = ModuleFormalCatalog::default();

    let mut parse_meta_item =
        |meta: &MetaItem, enc: Option<EnclosingContainer>| -> Result<(), RenameRejectReason> {
            match parse_formal_meta_item_spanned(src.file_id, &src.text, meta) {
                Some(Ok(decl)) => {
                    register_formal_decl_in_catalog(&decl, &mut formal_catalog);
                    inline_decls.push((decl, enc));
                }
                Some(Err(err)) if strict_parse => {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "inline formal declaration in `{}` failed to parse: {}",
                        src.path.display(),
                        err.message
                    )));
                }
                None | Some(Err(_)) => {}
            }
            Ok(())
        };

    let mut parse_fn_stmts = |f: &Function| -> Result<(), RenameRejectReason> {
        let mut raw_stmts = Vec::new();
        collect_formal_stmts_in_fn(f, &mut raw_stmts);
        for fs in raw_stmts {
            match parse_formal_stmt_spanned(src.file_id, &src.text, fs) {
                Ok(node) => inline_stmts.push((fs.span, node)),
                Err(err) if strict_parse => {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "inline formal statement in `{}` failed to parse: {}",
                        src.path.display(),
                        err.message
                    )));
                }
                Err(_) => {}
            }
        }
        Ok(())
    };

    for item in &parsed.module.items {
        match &item.kind {
            ItemKind::Meta(meta) => parse_meta_item(meta, None)?,
            ItemKind::Function(f) => parse_fn_stmts(f)?,
            ItemKind::Aggregate(a) => {
                let enc = EnclosingContainer {
                    adt_key: Some(format!("{current_module}::{}", a.name)),
                    trait_sym: None,
                    container_span: item.span,
                };
                for m in &a.methods {
                    match &m.kind {
                        ItemKind::Meta(meta) => parse_meta_item(meta, Some(enc.clone()))?,
                        ItemKind::Function(f) => parse_fn_stmts(f)?,
                        _ => {}
                    }
                }
            }
            ItemKind::Trait(t) => {
                let trait_sym = index
                    .module_item_info(&current_module, &t.name)
                    .map(|(s, _, _)| s);
                let enc = EnclosingContainer {
                    adt_key: None,
                    trait_sym,
                    container_span: item.span,
                };
                for m in &t.members {
                    match &m.kind {
                        ItemKind::Meta(meta) => parse_meta_item(meta, Some(enc.clone()))?,
                        ItemKind::Function(f) => parse_fn_stmts(f)?,
                        _ => {}
                    }
                }
            }
            ItemKind::Impl(imp) => {
                let target_txt = type_ref_text(&imp.target);
                let adt_key = index.resolve_adt_key(&current_module, src.file_id, &target_txt);
                let enc = EnclosingContainer {
                    adt_key,
                    trait_sym: None,
                    container_span: item.span,
                };
                for m in &imp.members {
                    match &m.kind {
                        ItemKind::Meta(meta) => parse_meta_item(meta, Some(enc.clone()))?,
                        ItemKind::Function(f) => parse_fn_stmts(f)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    // Parse companion `.zilp` sidecar if present.
    let mut sidecar_text: Option<String> = None;
    let mut sidecar_decls: Vec<SpannedFormalDecl> = Vec::new();
    if has_sidecar {
        match input.read_file(&sidecar_path, max_source_bytes) {
            Ok(loaded) => {
                let s_unit = SourceUnit::new(
                    FileId(0),
                    src.module_id,
                    sidecar_path.display().to_string(),
                    loaded.text.as_ref().to_owned(),
                );
                match parse_zilp_source_spanned(&s_unit) {
                    Ok(decls) => {
                        for d in &decls {
                            register_formal_decl_in_catalog(d, &mut formal_catalog);
                        }
                        sidecar_decls = decls;
                        sidecar_text = Some(loaded.text.as_ref().to_owned());
                    }
                    Err(diags) => {
                        if strict_parse {
                            let msg = diags
                                .first()
                                .map(|d| d.message.clone())
                                .unwrap_or_else(|| "invalid `.zilp` syntax".into());
                            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                                "formal sidecar `{}` failed to parse: {msg}",
                                sidecar_path.display()
                            )));
                        }
                    }
                }
            }
            Err(err) => {
                if strict_parse {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "cannot read formal sidecar `{}`: {err:?}",
                        sidecar_path.display()
                    )));
                }
            }
        }
    }

    if !inline_decls.is_empty() || !inline_stmts.is_empty() {
        let norm = normalize_input_path(&src.path);
        let entry = out.files.entry(norm).or_insert_with(|| FileFormalBindings {
            path: src.path.clone(),
            is_sidecar: false,
            containers: Vec::new(),
            sites: Vec::new(),
        });
        for (idx, (decl, enc)) in inline_decls.iter().enumerate() {
            entry.containers.push(decl_container_tag(decl, false));
            bind_formal_decl(
                index,
                user_files,
                &current_module,
                src.file_id,
                &src.text,
                &formal_catalog,
                decl,
                format!("inline:{idx}"),
                enc.as_ref(),
                &mut entry.sites,
            );
        }
        for (idx, (stmt_span, node)) in inline_stmts.iter().enumerate() {
            entry.containers.push(stmt_container_tag(node));
            bind_formal_stmt(
                index,
                user_files,
                &current_module,
                src.file_id,
                &src.text,
                &formal_catalog,
                *stmt_span,
                node,
                format!("stmt:{idx}"),
                &mut entry.sites,
            );
        }
        entry.sites.sort_by_key(|s| (s.span.start, s.span.end));
    }

    if let Some(ref text) = sidecar_text {
        let norm = normalize_input_path(&sidecar_path);
        let entry = out.files.entry(norm).or_insert_with(|| FileFormalBindings {
            path: sidecar_path.clone(),
            is_sidecar: true,
            containers: Vec::new(),
            sites: Vec::new(),
        });
        for (idx, decl) in sidecar_decls.iter().enumerate() {
            entry.containers.push(decl_container_tag(decl, true));
            bind_formal_decl(
                index,
                user_files,
                &current_module,
                src.file_id,
                text,
                &formal_catalog,
                decl,
                format!("sidecar:{idx}"),
                None,
                &mut entry.sites,
            );
        }
        entry.sites.sort_by_key(|s| (s.span.start, s.span.end));
    }

    Ok(())
}

fn collect_snapshot_formal_bindings(
    snapshot: &SemanticQuerySnapshot,
    input: &dyn InputView,
    max_source_bytes: usize,
    strict_parse: bool,
) -> Result<SnapshotFormalBindings, RenameRejectReason> {
    let user_files: BTreeSet<FileId> = snapshot
        .sources
        .values()
        .filter(|src| src.origin != SourceOrigin::EmbeddedStd)
        .map(|src| src.file_id)
        .collect();
    let mut out = SnapshotFormalBindings::default();
    for src in snapshot.sources.values() {
        if src.origin == SourceOrigin::EmbeddedStd {
            continue;
        }
        collect_module_formal_bindings(
            snapshot,
            &user_files,
            src,
            input,
            max_source_bytes,
            strict_parse,
            &mut out,
        )?;
    }
    Ok(out)
}

// ============================================================================
// Public Entry Point 1: Formal Reference Discovery (Find References & Rename)
// ============================================================================

/// Collects every formal occurrence (inline `#spec`/`#inv`/`#proof`/`#assert`/
/// `#invariant`/`#decreases`/`#ghost`/`#protocol`/`#lemma`/`#law`/`#model` and
/// companion `.zilp` sidecars) bound to `target`.
///
/// When `strict_for_rename` is `true`, fails closed on any parse error or any
/// ambiguous/unresolved formal identifier matching `target.record.name`.
pub(crate) fn collect_formal_occurrences(
    snapshot: &SemanticQuerySnapshot,
    input: &dyn InputView,
    max_source_bytes: usize,
    target: &ResolvedSymbolTarget,
    strict_for_rename: bool,
) -> Result<Vec<FormalOccurrence>, RenameRejectReason> {
    let bindings =
        collect_snapshot_formal_bindings(snapshot, input, max_source_bytes, strict_for_rename)?;
    let target_group: BTreeSet<SymbolId> = target
        .group_symbols
        .iter()
        .map(|s| snapshot.index().canonical_symbol(s))
        .collect();
    let target_name = &target.record.name;

    let mut out = Vec::new();
    let mut seen: BTreeSet<(PathBuf, usize, usize)> = BTreeSet::new();

    for (norm_path, file_bindings) in &bindings.files {
        for site in &file_bindings.sites {
            match &site.binding {
                FormalBinding::ProgramSymbol(sym) if target_group.contains(sym) => {
                    if seen.insert((norm_path.clone(), site.span.start, site.span.end)) {
                        out.push(FormalOccurrence {
                            path: file_bindings.path.clone(),
                            file: site.file,
                            span: site.span,
                            is_sidecar: file_bindings.is_sidecar,
                        });
                    }
                }
                FormalBinding::Ambiguous { name, reason }
                    if strict_for_rename && name == target_name =>
                {
                    return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                        "ambiguous formal reference `{name}` in `{}` at byte {}..{} ({reason}) cannot be safely renamed",
                        file_bindings.path.display(),
                        site.span.start,
                        site.span.end
                    )));
                }
                FormalBinding::Unresolved(name) if strict_for_rename && name == target_name => {
                    return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                        "unresolved formal reference `{name}` in `{}` at byte {}..{} cannot be safely renamed",
                        file_bindings.path.display(),
                        site.span.start,
                        site.span.end
                    )));
                }
                _ => {}
            }
        }
    }

    Ok(out)
}

// ============================================================================
// Public Entry Point 2: Full Pre/Post Formal Binding Equivalence Verification
// ============================================================================

/// Shifts a pre-edit byte span across sorted non-overlapping edits for one file.
/// Returns `(shifted_start, shifted_end, was_exact_edited_site)`.
fn shift_span_across_edits(
    file_edits: Option<&Vec<&VerifiedTextEdit>>,
    span: Span,
) -> Result<(usize, usize, bool), RenameRejectReason> {
    let Some(edits) = file_edits else {
        return Ok((span.start, span.end, false));
    };
    let mut delta: isize = 0;
    for edit in edits {
        if edit.span.end <= span.start {
            delta += edit.new_text.len() as isize - (edit.span.end - edit.span.start) as isize;
            continue;
        }
        if edit.span.start == span.start && edit.span.end == span.end {
            let new_start = (span.start as isize + delta) as usize;
            let new_end = new_start + edit.new_text.len();
            return Ok((new_start, new_end, true));
        }
        if edit.span.start < span.end && span.start < edit.span.end {
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "formal occurrence {}..{} partially overlapped rename edit {}..{}",
                span.start, span.end, edit.span.start, edit.span.end
            )));
        }
        break;
    }
    let new_start = (span.start as isize + delta) as usize;
    let new_end = (span.end as isize + delta) as usize;
    Ok((new_start, new_end, false))
}

/// Compares two non-target `ProgramSymbol` bindings across pre/post snapshots by
/// verifying their declaration kind, normalized declaration path, and edit-shifted
/// declaration `selection_span` are identical (immune to local disambiguator renumbering
/// while catching every lexical capture or scope change).
fn non_target_symbols_equivalent(
    pre_snap: &SemanticQuerySnapshot,
    post_snap: &SemanticQuerySnapshot,
    edits_by_path: &BTreeMap<PathBuf, Vec<&VerifiedTextEdit>>,
    pre_sym: &SymbolId,
    post_sym: &SymbolId,
) -> Result<bool, RenameRejectReason> {
    if pre_sym.kind != post_sym.kind {
        return Ok(false);
    }
    let (Some(pre_rec), Some(post_rec)) = (
        pre_snap.index().symbol_info(pre_sym),
        post_snap.index().symbol_info(post_sym),
    ) else {
        return Ok(pre_sym == post_sym);
    };
    let (Some(pre_src), Some(post_src)) = (
        pre_snap.source(pre_rec.location.file),
        post_snap.source(post_rec.location.file),
    ) else {
        return Ok(pre_sym == post_sym);
    };
    let pre_norm = normalize_input_path(&pre_src.path);
    let post_norm = normalize_input_path(&post_src.path);
    if pre_norm != post_norm {
        return Ok(false);
    }
    let (exp_start, exp_end, _) = shift_span_across_edits(
        edits_by_path.get(&pre_norm),
        pre_rec.location.selection_span,
    )?;
    Ok(post_rec.location.selection_span.start == exp_start
        && post_rec.location.selection_span.end == exp_end)
}

/// Verifies full 1-to-1 formal semantic binding equivalence between the pre-rename
/// snapshot (`pre_snap`, `pre_input`) and post-rename snapshot (`post_snap`, `overlay`),
/// then verifies all inline and `.zilp` contracts parse cleanly and pass
/// strict pure-frontend formal syntax validation (zero `zil-prove` / SMT / Lean calls).
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_formal_rename_equivalence(
    pre_snap: &SemanticQuerySnapshot,
    pre_input: &dyn InputView,
    post_snap: &SemanticQuerySnapshot,
    overlay: &dyn InputView,
    plan: &RenamePlan,
    new_target_group: &BTreeSet<SymbolId>,
    max_source_bytes: usize,
) -> Result<(), RenameRejectReason> {
    let pre_bindings =
        collect_snapshot_formal_bindings(pre_snap, pre_input, max_source_bytes, true)?;
    let post_bindings =
        collect_snapshot_formal_bindings(post_snap, overlay, max_source_bytes, true)?;

    let old_target_group: BTreeSet<SymbolId> = plan
        .target
        .group_symbols
        .iter()
        .map(|s| pre_snap.index().canonical_symbol(s))
        .collect();
    let new_target_canon: BTreeSet<SymbolId> = new_target_group
        .iter()
        .map(|s| post_snap.index().canonical_symbol(s))
        .collect();
    let old_name = &plan.target.record.name;
    let new_name = &plan.new_name;

    let mut edits_by_path: BTreeMap<PathBuf, Vec<&VerifiedTextEdit>> = BTreeMap::new();
    for edit in &plan.edits {
        edits_by_path
            .entry(normalize_input_path(&edit.path))
            .or_default()
            .push(edit);
    }
    for edits in edits_by_path.values_mut() {
        edits.sort_by_key(|e| (e.span.start, e.span.end));
    }

    let all_paths: BTreeSet<PathBuf> = pre_bindings
        .files
        .keys()
        .chain(post_bindings.files.keys())
        .cloned()
        .collect();

    for norm_path in all_paths {
        let (Some(pre_file), Some(post_file)) = (
            pre_bindings.files.get(&norm_path),
            post_bindings.files.get(&norm_path),
        ) else {
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "formal contract set changed unexpectedly for `{}` after rename",
                norm_path.display()
            )));
        };

        if pre_file.containers != post_file.containers {
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "formal contract structure changed in `{}` after rename",
                post_file.path.display()
            )));
        }

        if pre_file.sites.len() != post_file.sites.len() {
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "formal identifier count changed in `{}` from {} to {} after rename",
                post_file.path.display(),
                pre_file.sites.len(),
                post_file.sites.len()
            )));
        }

        let file_edits = edits_by_path.get(&norm_path);
        for (pre_site, post_site) in pre_file.sites.iter().zip(post_file.sites.iter()) {
            let (exp_start, exp_end, was_edited) =
                shift_span_across_edits(file_edits, pre_site.span)?;
            if post_site.span.start != exp_start || post_site.span.end != exp_end {
                return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                    "formal identifier span alignment drifted in `{}` (expected {}..{}, got {}..{})",
                    post_file.path.display(),
                    exp_start,
                    exp_end,
                    post_site.span.start,
                    post_site.span.end
                )));
            }

            if was_edited {
                let pre_ok = matches!(
                    &pre_site.binding,
                    FormalBinding::ProgramSymbol(s) if old_target_group.contains(s)
                );
                if !pre_ok {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "edited formal site `{}` in `{}` did not belong to rename target",
                        pre_site.name,
                        post_file.path.display()
                    )));
                }
                let post_ok = matches!(
                    &post_site.binding,
                    FormalBinding::ProgramSymbol(s) if new_target_canon.contains(s)
                );
                if !post_ok {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "rename to `{new_name}` changed formal binding in `{}` at byte {}..{} (captured by {:?})",
                        post_file.path.display(),
                        post_site.span.start,
                        post_site.span.end,
                        post_site.binding
                    )));
                }
            } else {
                if matches!(
                    &pre_site.binding,
                    FormalBinding::ProgramSymbol(s) if old_target_group.contains(s)
                ) {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "missed formal reference `{}` in `{}` at byte {}..{}",
                        pre_site.name,
                        pre_file.path.display(),
                        pre_site.span.start,
                        pre_site.span.end
                    )));
                }
                if matches!(
                    &post_site.binding,
                    FormalBinding::ProgramSymbol(s) if new_target_canon.contains(s)
                ) {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "rename to `{new_name}` captured unedited formal reference `{}` in `{}` at byte {}..{}",
                        post_site.name,
                        post_file.path.display(),
                        post_site.span.start,
                        post_site.span.end
                    )));
                }

                let preserved = match (&pre_site.binding, &post_site.binding) {
                    (FormalBinding::ProgramSymbol(pre_s), FormalBinding::ProgramSymbol(post_s)) => {
                        non_target_symbols_equivalent(
                            pre_snap,
                            post_snap,
                            &edits_by_path,
                            pre_s,
                            post_s,
                        )?
                    }
                    (
                        FormalBinding::ImplicitResult { owner: a },
                        FormalBinding::ImplicitResult { owner: b },
                    )
                    | (
                        FormalBinding::ImplicitSelf { owner: a },
                        FormalBinding::ImplicitSelf { owner: b },
                    ) => a == b,
                    (
                        FormalBinding::ImplicitProtocolFlag(a),
                        FormalBinding::ImplicitProtocolFlag(b),
                    )
                    | (FormalBinding::Builtin(a), FormalBinding::Builtin(b)) => a == b,
                    (
                        FormalBinding::FormalLocal {
                            decl_key: d1,
                            kind: k1,
                            index: i1,
                        },
                        FormalBinding::FormalLocal {
                            decl_key: d2,
                            kind: k2,
                            index: i2,
                        },
                    ) => (d1, k1, i1) == (d2, k2, i2),
                    (
                        FormalBinding::FormalItem {
                            module_path: m1,
                            kind: k1,
                            name: n1,
                        },
                        FormalBinding::FormalItem {
                            module_path: m2,
                            kind: k2,
                            name: n2,
                        },
                    ) => (m1, k1, n1) == (m2, k2, n2),
                    (
                        FormalBinding::Ambiguous { name: a1, .. },
                        FormalBinding::Ambiguous { name: a2, .. },
                    ) => {
                        if a1 == old_name || a1 == new_name || a2 == old_name || a2 == new_name {
                            false
                        } else {
                            a1 == a2
                        }
                    }
                    (FormalBinding::Unresolved(u1), FormalBinding::Unresolved(u2)) => {
                        if u1 == old_name || u1 == new_name || u2 == old_name || u2 == new_name {
                            false
                        } else {
                            u1 == u2
                        }
                    }
                    _ => false,
                };
                if !preserved {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "rename to `{new_name}` altered unedited formal binding `{}` in `{}` at byte {}..{} ({:?} -> {:?})",
                        post_site.name,
                        post_file.path.display(),
                        post_site.span.start,
                        post_site.span.end,
                        pre_site.binding,
                        post_site.binding
                    )));
                }
            }
        }
    }

    verify_formal_spec_lowering(post_snap, overlay, max_source_bytes)
}

fn verify_formal_spec_lowering(
    post_snap: &SemanticQuerySnapshot,
    overlay: &dyn InputView,
    max_source_bytes: usize,
) -> Result<(), RenameRejectReason> {
    for src in post_snap.sources.values() {
        if src.origin == SourceOrigin::EmbeddedStd {
            continue;
        }
        let unit = SourceUnit::new(
            src.file_id,
            src.module_id,
            src.display_path.clone(),
            src.text.as_ref().to_owned(),
        );
        let parsed = zil_syntax::parse(&unit);
        if !parsed.diagnostics.is_empty() {
            let msg = parsed
                .diagnostics
                .first()
                .map(|d| d.message.clone())
                .unwrap_or_else(|| "parse error".into());
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "module `{}` failed to parse after rename: {msg}",
                src.path.display()
            )));
        }
        let sidecar_path = overlay.canonicalize(&src.path.with_extension("zilp"));
        let has_sidecar = overlay.file_state(&sidecar_path).exists();
        if !parsed.module.has_formal_or_ghost && !has_sidecar {
            continue;
        }

        let mut inline_items: Vec<FormalItem> = Vec::new();
        for item in &parsed.module.items {
            match &item.kind {
                ItemKind::Meta(meta) => {
                    if let Some(fi) = meta_item_to_formal_item(meta, &src.text) {
                        inline_items.push(fi);
                    }
                }
                ItemKind::Aggregate(a) => {
                    for m in &a.methods {
                        if let ItemKind::Meta(meta) = &m.kind
                            && let Some(fi) = meta_item_to_formal_item(meta, &src.text)
                        {
                            inline_items.push(fi);
                        }
                    }
                }
                ItemKind::Trait(t) => {
                    for m in &t.members {
                        if let ItemKind::Meta(meta) = &m.kind
                            && let Some(fi) = meta_item_to_formal_item(meta, &src.text)
                        {
                            inline_items.push(fi);
                        }
                    }
                }
                ItemKind::Impl(imp) => {
                    for m in &imp.members {
                        if let ItemKind::Meta(meta) = &m.kind
                            && let Some(fi) = meta_item_to_formal_item(meta, &src.text)
                        {
                            inline_items.push(fi);
                        }
                    }
                }
                _ => {}
            }
        }
        for fi in &inline_items {
            if let Err(e) = parse_formal_item(fi) {
                return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                    "inline formal declaration in `{}` failed to parse after rename: {}",
                    src.path.display(),
                    e.message
                )));
            }
        }

        let _sidecar_items: Vec<FormalItem> = if has_sidecar {
            let sidecar_src =
                overlay
                    .read_file(&sidecar_path, max_source_bytes)
                    .map_err(|err| {
                        RenameRejectReason::PostEditVerificationFailed(format!(
                            "cannot read patched `{}`: {err:?}",
                            sidecar_path.display()
                        ))
                    })?;
            let sidecar_unit = SourceUnit::new(
                FileId(0),
                src.module_id,
                sidecar_path.display().to_string(),
                sidecar_src.text.as_ref().to_owned(),
            );
            let parsed_sidecar = parse_zilp_source(&sidecar_unit).map_err(|diags| {
                let msg = diags
                    .first()
                    .map(|d| d.message.clone())
                    .unwrap_or_else(|| "invalid `.zilp` syntax".into());
                RenameRejectReason::PostEditVerificationFailed(format!(
                    "patched `{}` failed to parse: {msg}",
                    sidecar_path.display()
                ))
            })?;
            for fi in &parsed_sidecar {
                if let Err(e) = parse_formal_item(fi) {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "formal declaration in `{}` failed to parse after rename: {}",
                        sidecar_path.display(),
                        e.message
                    )));
                }
            }
            parsed_sidecar
        } else {
            Vec::new()
        };
    }
    Ok(())
}
