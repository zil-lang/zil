//! Opt-in parser-emitted exact identifier token spans for semantic indexing (E7.3).
//!
//! Ordinary compilation (`parse`, `parse_with_limits`, `parse_with_attribute_context`)
//! does not allocate or populate [`SyntaxNameSpans`]. Callers that need exact
//! identifier spans (such as editor definition/hover indexing) invoke
//! [`crate::parse_with_limits_and_name_spans`], which records token spans directly
//! from real `TokenKind::Identifier` tokens consumed by the parser (after lexer
//! comment/trivia stripping).

use std::collections::{HashMap, HashSet};
use zil_base::Span;

/// Exact parser-emitted identifier token spans keyed by their owning AST node `Span`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyntaxNameSpans {
    /// Owning declaration / field / variant / parameter / generic / record-field span
    /// -> exact identifier token span.
    pub decl_names: HashMap<Span, Span>,
    /// `ItemKind::Import` item span -> `(path_segment_spans, optional_alias_span)`.
    pub import_spans: HashMap<Span, (Vec<Span>, Option<Span>)>,
    /// `TypeKind::Named` or `TypeKind::Dyn` `TypeRef.span` -> per-segment token spans.
    pub type_path_spans: HashMap<Span, Vec<Span>>,
    /// `ExprKind::Member` expression span -> exact member identifier token span.
    pub member_names: HashMap<Span, Span>,
    /// `ExprKind::Member` expression span -> receiver/object expression span.
    pub member_objects: HashMap<Span, Span>,
    /// `ExprKind::Member` expression span -> exact `.` token span.
    pub member_dots: HashMap<Span, Span>,
    /// `ExprKind::Member` expression spans created by opt-in local recovery for
    /// trailing-dot expressions (`p.`, `make().`, `model.`).
    pub incomplete_members: HashSet<Span>,
    /// `ExprKind::Call` expression span -> callee expression span.
    pub call_callees: HashMap<Span, Span>,
    /// `ExprKind::TypeApply` expression span -> inner callee expression span.
    pub type_apply_callees: HashMap<Span, Span>,
    /// `ExprKind::Record` expression span -> explicit type head expression span.
    pub record_types: HashMap<Span, Span>,
    /// `PatternKind::Constructor` or `PatternKind::RecordConstructor` span -> per-segment token spans.
    pub pattern_path_spans: HashMap<Span, Vec<Span>>,
    /// Parser-emitted scope/domain reference paths (`@D`, `T@p`, `T^a`, `with @D`,
    /// `serial @w`, `x@p`, `merge @D`, `go@s`, `GenericArg::Scope`) -> `(segments, token_spans)`.
    pub scope_refs: Vec<(Vec<String>, Vec<Span>)>,
    /// Exact identifier token spans of shorthand record-literal fields (`Point { x }`)
    /// and shorthand record-pattern fields (`Point { x }`) where a single token names
    /// both the struct/variant field and the local variable binding.
    pub shorthand_puns: HashSet<Span>,
}

impl SyntaxNameSpans {
    /// Unwraps `TypeApply` wrappers around an expression span to reach the
    /// underlying callee head (`Name` or `Member`).
    pub fn unwrap_type_apply(&self, mut span: Span) -> Span {
        for _ in 0..8 {
            if let Some(&inner) = self.type_apply_callees.get(&span) {
                span = inner;
            } else {
                break;
            }
        }
        span
    }

    /// Resolves the exact identifier span and optional qualifier/receiver span
    /// for a call expression (`make()`, `make().get()`, `model.read /* c */ ()`,
    /// `model.id.<i32>()`).
    pub fn call_target_and_qualifier(&self, call_span: Span) -> Option<(Span, Option<Span>)> {
        let callee = self.call_callees.get(&call_span).copied()?;
        Some(self.expr_head_target_and_qualifier(callee))
    }

    /// Resolves the exact identifier span and optional qualifier span for an
    /// expression head (`Name`, `Member`, or `TypeApply`).
    pub fn expr_head_target_and_qualifier(&self, head_span: Span) -> (Span, Option<Span>) {
        let unwrapped = self.unwrap_type_apply(head_span);
        if let Some(&member_span) = self.member_names.get(&unwrapped) {
            let obj_span = self.member_objects.get(&unwrapped).copied();
            (member_span, obj_span)
        } else {
            (unwrapped, None)
        }
    }

    /// Resolves the exact type/variant head span for an ADT construction expression
    /// (`Point { x: 1 }`, `model.Color.Red`, `Color.Some(1)`).
    pub fn adt_expr_head(&self, expr_span: Span) -> Span {
        if let Some(&ty_span) = self.record_types.get(&expr_span) {
            return self.unwrap_type_apply(ty_span);
        }
        if let Some(&callee_span) = self.call_callees.get(&expr_span) {
            return self.unwrap_type_apply(callee_span);
        }
        self.unwrap_type_apply(expr_span)
    }
}
