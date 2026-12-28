//! Parser-based AST migrator (`zil fix`): ZIL 1.5 surface -> ZIL 2.0 surface.
//!
//! Driven exclusively by the real parser AST and `crate::syntax_table` — never
//! regex-rewrites type or expression positions. Comments, blank lines, and
//! untouched source slices are preserved verbatim via recursive span splicing.

use crate::ast::*;
use crate::syntax_table::{NodeForm, surface};
use crate::token::{Symbol, Token, TokenKind};
use std::cell::RefCell;
use std::collections::HashSet;
use zil_base::{CompileResult, Diagnostic, Limits, Phase, SourceUnit, Span};

/// Migrate a ZIL 1.5 / 0.9 source unit into ZIL 0.10 surface syntax using the
/// parser AST and `crate::syntax_table`.
pub fn migrate_15_to_20(source: &SourceUnit) -> CompileResult<String> {
    migrate_15_to_20_with_limits(source, &Limits::default())
}

fn lex_code_tokens(source: &SourceUnit, limits: &Limits) -> Vec<Token> {
    crate::lexer::lex_with_limits(source, limits)
        .tokens
        .into_iter()
        .filter(|t| !t.is_trivia() && !matches!(t.kind, TokenKind::Newline | TokenKind::Eof))
        .collect()
}

/// Computes the clean byte offset for inserting a missing `;` terminator reported
/// at `diag_start`, walking backwards past whitespace, newlines, and comments to the
/// end of the preceding non-trivia statement token.
pub fn semicolon_insertion_offset(text: &str, file: zil_base::FileId, diag_start: usize) -> usize {
    let prefix_end = diag_start.min(text.len());
    let Some(prefix) = text.get(..prefix_end) else {
        return prefix_end;
    };
    let unit = SourceUnit::new(file, zil_base::ModuleId(0), "<semi>", prefix.to_owned());
    let lexed = crate::lexer::lex(&unit);
    for tok in lexed.tokens.iter().rev() {
        if tok.is_trivia() || matches!(tok.kind, TokenKind::Newline | TokenKind::Eof) {
            continue;
        }
        return tok.span.end;
    }
    prefix_end
}

fn verify_migrated_source(
    source: &SourceUnit,
    migrated: String,
    limits: &Limits,
) -> CompileResult<String> {
    let check_unit = SourceUnit::new(
        source.file_id,
        source.module_id,
        source.path.clone(),
        migrated.clone(),
    );
    let reparsed = crate::parse_with_limits(&check_unit, limits);
    if reparsed.is_ok() {
        Ok(migrated)
    } else {
        Err(reparsed.diagnostics)
    }
}

fn migrate_with_09_parser(
    source: &SourceUnit,
    limits: &Limits,
    migrate_09: bool,
    explicit_from_09: bool,
) -> CompileResult<String> {
    let parsed = crate::parse_for_09_migrate(source, limits);
    if !parsed.is_ok() {
        return Err(parsed.diagnostics);
    }
    let mut edits = Vec::new();
    let migrator = Migrator::new(
        &source.text,
        lex_code_tokens(source, limits),
        migrate_09,
        explicit_from_09,
        true,
    );
    migrator.collect_module(&parsed.module, &mut edits);
    let diags = migrator.diagnostics.into_inner();
    if !diags.is_empty() {
        return Err(diags);
    }
    let out = apply_edits(&source.text, 0, source.text.len(), &edits);
    verify_migrated_source(source, out, limits)
}

pub fn migrate_15_to_20_with_limits(source: &SourceUnit, limits: &Limits) -> CompileResult<String> {
    let parsed = crate::parse_with_limits(source, limits);
    if parsed.is_ok() {
        let mut edits = Vec::new();
        let migrator = Migrator::new(
            &source.text,
            lex_code_tokens(source, limits),
            false,
            false,
            false,
        );
        migrator.collect_module(&parsed.module, &mut edits);
        let diags = migrator.diagnostics.into_inner();
        if !diags.is_empty() {
            return Err(diags);
        }
        let out = apply_edits(&source.text, 0, source.text.len(), &edits);
        if out == source.text {
            return Ok(out);
        }
        return verify_migrated_source(source, out, limits);
    }
    // First attempt unambiguous legacy upgrades (`unsafe` -> `trust`, `::<T>` -> `.<T>`,
    // `x?` -> `x!`, `FnMut`/`FnOnce`, prefix `match`, etc.) without mutating valid 0.10
    // block tail expressions or `Fn(...)` consuming callables. Any bare `None`/`Some`
    // ambiguity detected in legacy-parsed input MUST fail closed without modifying the file.
    match migrate_with_09_parser(source, limits, false, false) {
        Ok(out) => return Ok(out),
        Err(diags) if diags.iter().any(|d| d.code == "E-FIX-AMBIGUOUS-NONE") => {
            return Err(diags);
        }
        Err(_) => {}
    }
    match migrate_with_09_parser(source, limits, true, false) {
        Ok(out) => Ok(out),
        Err(diags) if diags.iter().any(|d| d.code == "E-FIX-AMBIGUOUS-NONE") => Err(diags),
        Err(_) => Err(parsed.diagnostics),
    }
}

/// Migrate a ZIL 0.9 source unit into ZIL 0.10 surface syntax (`match expr {}`
/// -> `expr match {}`, `Fn`/`FnMut`/`FnOnce` -> `Fn^`/`Fn~`/`Fn`, `-> impl T`
/// -> `-> #T`, `void` -> `()`, `fn f() => { ... }` -> `fn f() { ... }`,
/// `#{ yield e; }` -> `#{ e }`, `break`/`continue` `:label`, bare `{ f: v }` ->
/// `.{ f: v }`, strict semicolons and comma separators) using the parser AST.
pub fn migrate_from_zero_nine(source: &SourceUnit) -> CompileResult<String> {
    migrate_from_zero_nine_with_limits(source, &Limits::default())
}

pub fn migrate_from_zero_nine_with_limits(
    source: &SourceUnit,
    limits: &Limits,
) -> CompileResult<String> {
    migrate_with_09_parser(source, limits, true, true)
}

#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    end: usize,
    replacement: String,
}

fn apply_edits(src: &str, base_start: usize, base_end: usize, edits: &[Edit]) -> String {
    let mut sorted: Vec<&Edit> = edits
        .iter()
        .filter(|e| e.start >= base_start && e.end <= base_end)
        .collect();
    sorted.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(base_end.saturating_sub(base_start));
    let mut cursor = base_start;
    for edit in sorted {
        if edit.start < cursor {
            continue;
        }
        out.push_str(&src[cursor..edit.start]);
        out.push_str(&edit.replacement);
        cursor = edit.end;
    }
    if cursor < base_end {
        out.push_str(&src[cursor..base_end]);
    }
    out
}

fn is_block_ended_expr(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Block { .. }
            | ExprKind::If { .. }
            | ExprKind::While { .. }
            | ExprKind::For { .. }
            | ExprKind::Loop { .. }
            | ExprKind::Unsafe(_)
            | ExprKind::Merge { .. }
            | ExprKind::SyncBlock { .. }
            | ExprKind::SerialBlock { .. }
            | ExprKind::Select { .. }
            | ExprKind::MetaBlock { .. }
    )
}

struct Migrator<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    migrate_09: bool,
    rewrite_break_labels: bool,
    check_legacy_none: bool,
    value_scopes: RefCell<Vec<HashSet<String>>>,
    type_scopes: RefCell<Vec<HashSet<String>>>,
    diagnostics: RefCell<Vec<Diagnostic>>,
}

fn collect_pattern_bindings(pat: &Pattern, out: &mut HashSet<String>) {
    match &pat.kind {
        PatternKind::Name(n) => {
            out.insert(n.clone());
        }
        PatternKind::BindRef { pattern, .. }
        | PatternKind::BindSome { pattern }
        | PatternKind::Deref { pattern, .. }
        | PatternKind::ErrorArm { pattern, .. } => collect_pattern_bindings(pattern, out),
        PatternKind::Tuple(ps) | PatternKind::Constructor { arguments: ps, .. } => {
            for p in ps {
                collect_pattern_bindings(p, out);
            }
        }
        PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                collect_pattern_bindings(&f.pattern, out);
            }
        }
        PatternKind::Wildcard | PatternKind::Literal(_) => {}
    }
}

fn collect_generic_bindings(
    generics: &[GenericParam],
    vals: &mut HashSet<String>,
    tys: &mut HashSet<String>,
) {
    for g in generics {
        match g.kind {
            GenericParamKind::Type(_) => {
                tys.insert(g.name.clone());
            }
            GenericParamKind::Const(_) => {
                vals.insert(g.name.clone());
            }
            GenericParamKind::Scope => {}
        }
    }
}

fn collect_module_item_decls(
    items: &[Item],
    vals: &mut HashSet<String>,
    tys: &mut HashSet<String>,
) {
    for item in items {
        match &item.kind {
            ItemKind::Import(imp) => {
                if let Some(name) = imp.alias.as_ref().or_else(|| imp.path.last()) {
                    vals.insert(name.clone());
                    tys.insert(name.clone());
                }
            }
            ItemKind::Function(f) => {
                vals.insert(f.name.clone());
            }
            ItemKind::Extern { function, .. } => {
                vals.insert(function.name.clone());
            }
            ItemKind::Const(c) => {
                vals.insert(c.name.clone());
            }
            ItemKind::Aggregate(a) => {
                tys.insert(a.name.clone());
            }
            ItemKind::Enum(e) => {
                tys.insert(e.name.clone());
            }
            ItemKind::Trait(t) => {
                tys.insert(t.name.clone());
            }
            ItemKind::TypeAlias(ta) => {
                tys.insert(ta.name.clone());
            }
            ItemKind::Meta(MetaItem::If {
                then_items,
                else_items,
                ..
            }) => {
                collect_module_item_decls(then_items, vals, tys);
                collect_module_item_decls(else_items, vals, tys);
            }
            ItemKind::Meta(MetaItem::For { items, .. }) => {
                collect_module_item_decls(items, vals, tys);
            }
            ItemKind::Impl(_)
            | ItemKind::Meta(
                MetaItem::Emit(_)
                | MetaItem::Spec { .. }
                | MetaItem::Proof { .. }
                | MetaItem::Formal(_),
            ) => {}
        }
    }
}

impl<'a> Migrator<'a> {
    fn new(
        src: &'a str,
        tokens: Vec<Token>,
        migrate_09: bool,
        rewrite_break_labels: bool,
        check_legacy_none: bool,
    ) -> Self {
        Self {
            src,
            tokens,
            migrate_09,
            rewrite_break_labels,
            check_legacy_none,
            value_scopes: RefCell::new(Vec::new()),
            type_scopes: RefCell::new(Vec::new()),
            diagnostics: RefCell::new(Vec::new()),
        }
    }

    fn is_value_bound(&self, name: &str) -> bool {
        self.value_scopes
            .borrow()
            .iter()
            .rev()
            .any(|s| s.contains(name))
    }

    fn is_type_bound(&self, name: &str) -> bool {
        self.type_scopes
            .borrow()
            .iter()
            .rev()
            .any(|s| s.contains(name))
    }

    fn with_scopes<R>(
        &self,
        vals: HashSet<String>,
        tys: HashSet<String>,
        f: impl FnOnce() -> R,
    ) -> R {
        self.value_scopes.borrow_mut().push(vals);
        self.type_scopes.borrow_mut().push(tys);
        let res = f();
        self.value_scopes.borrow_mut().pop();
        self.type_scopes.borrow_mut().pop();
        res
    }

    fn bind_value_in_top_scope(&self, pat: &Pattern) {
        if let Some(top) = self.value_scopes.borrow_mut().last_mut() {
            collect_pattern_bindings(pat, top);
        }
    }

    fn check_from_09_prelude_decl(&self, name: &str, span: Span, what: &str) {
        if self.check_legacy_none && (name == "None" || name == "Some") {
            self.diagnostics.borrow_mut().push(Diagnostic::error(
                Phase::Parse,
                "E-FIX-AMBIGUOUS-NONE",
                Some(span),
                format!(
                    "{what} `{name}` conflicts with pre-imported `Option.{name}` in ZIL 0.10; rename it or qualify `Option.{name}` explicitly to avoid silent semantic change"
                ),
            ));
        }
    }

    fn slice(&self, span: Span) -> &'a str {
        &self.src[span.start..span.end]
    }

    fn last_tok_in(&self, start: usize, end: usize) -> Option<&Token> {
        let idx = self.tokens.partition_point(|t| t.span.end <= end);
        idx.checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .filter(|t| t.span.start >= start)
    }

    fn tok_before(&self, pos: usize) -> Option<&Token> {
        let idx = self.tokens.partition_point(|t| t.span.end <= pos);
        idx.checked_sub(1).and_then(|i| self.tokens.get(i))
    }

    fn tok_after(&self, pos: usize) -> Option<&Token> {
        let idx = self.tokens.partition_point(|t| t.span.start < pos);
        self.tokens.get(idx)
    }

    fn ensure_semi(&self, span: Span, edits: &mut Vec<Edit>) {
        if let Some(last) = self.last_tok_in(span.start, span.end)
            && last.kind != TokenKind::Symbol(Symbol::Semicolon)
        {
            edits.push(Edit {
                start: last.span.end,
                end: last.span.end,
                replacement: ";".to_owned(),
            });
        }
    }

    fn ensure_comma_sep(&self, item_span: Span, optional_if_block: bool, edits: &mut Vec<Edit>) {
        let Some(last) = self.last_tok_in(item_span.start, item_span.end) else {
            return;
        };
        if last.kind == TokenKind::Symbol(Symbol::Semicolon) {
            edits.push(Edit {
                start: last.span.start,
                end: last.span.end,
                replacement: ",".to_owned(),
            });
            return;
        }
        if last.kind == TokenKind::Symbol(Symbol::Comma) {
            return;
        }
        let next = self.tok_after(item_span.end);
        if let Some(next_tok) = next {
            if next_tok.kind == TokenKind::Symbol(Symbol::Semicolon) {
                edits.push(Edit {
                    start: next_tok.span.start,
                    end: next_tok.span.end,
                    replacement: ",".to_owned(),
                });
            } else if !optional_if_block
                && !matches!(
                    next_tok.kind,
                    TokenKind::Symbol(Symbol::Comma | Symbol::RBrace)
                )
            {
                edits.push(Edit {
                    start: last.span.end,
                    end: last.span.end,
                    replacement: ",".to_owned(),
                });
            }
        }
    }

    fn rewrite_span(&self, span: Span, collect: impl FnOnce(&mut Vec<Edit>)) -> String {
        let mut child_edits = Vec::new();
        collect(&mut child_edits);
        apply_edits(self.src, span.start, span.end, &child_edits)
    }

    fn collect_module(&self, module: &Module, edits: &mut Vec<Edit>) {
        let mut vals = HashSet::new();
        let mut tys = HashSet::new();
        collect_module_item_decls(&module.items, &mut vals, &mut tys);
        self.with_scopes(vals, tys, || {
            for item in &module.items {
                self.collect_item(item, edits);
            }
        });
    }

    fn collect_item(&self, item: &Item, edits: &mut Vec<Edit>) {
        self.collect_item_in(item, false, edits);
    }

    fn collect_item_in(&self, item: &Item, is_member: bool, edits: &mut Vec<Edit>) {
        for attr in &item.attributes {
            for arg in &attr.arguments {
                self.collect_expr(arg, edits);
            }
        }
        match &item.kind {
            ItemKind::Import(imp) => {
                if let Some(name) = imp.alias.as_ref().or_else(|| imp.path.last()) {
                    self.check_from_09_prelude_decl(name, item.span, "import");
                }
                if self.migrate_09 {
                    self.ensure_semi(item.span, edits);
                }
            }
            ItemKind::Function(f) => {
                if !is_member {
                    self.check_from_09_prelude_decl(&f.name, f.span, "function");
                }
                self.collect_fn(f, edits);
                if self.migrate_09
                    && matches!(
                        f.body,
                        FunctionBody::Expression(_) | FunctionBody::Declaration
                    )
                {
                    self.ensure_semi(item.span, edits);
                }
            }
            ItemKind::Aggregate(a) => {
                self.check_from_09_prelude_decl(&a.name, item.span, "type");
                let mut vals = HashSet::new();
                let mut tys = HashSet::new();
                collect_generic_bindings(&a.generics, &mut vals, &mut tys);
                self.with_scopes(vals, tys, || {
                    self.collect_generics(&a.generics, edits);
                    for f in &a.fields {
                        self.collect_field(f, edits);
                        if self.migrate_09 {
                            self.ensure_comma_sep(f.span, false, edits);
                        }
                    }
                    for m in &a.methods {
                        self.collect_item_in(m, true, edits);
                    }
                });
            }
            ItemKind::Enum(e) => {
                self.check_from_09_prelude_decl(&e.name, item.span, "enum");
                let mut vals = HashSet::new();
                let mut tys = HashSet::new();
                collect_generic_bindings(&e.generics, &mut vals, &mut tys);
                self.with_scopes(vals, tys, || {
                    self.collect_generics(&e.generics, edits);
                    for v in &e.variants {
                        for attr in &v.attributes {
                            for arg in &attr.arguments {
                                self.collect_expr(arg, edits);
                            }
                        }
                        match &v.fields {
                            VariantFields::Unit => {}
                            VariantFields::Tuple(fs) => {
                                for f in fs {
                                    self.collect_ty(&f.ty, edits);
                                }
                            }
                            VariantFields::Record(fs) => {
                                for f in fs {
                                    self.collect_field(f, edits);
                                    if self.migrate_09 {
                                        self.ensure_comma_sep(f.span, false, edits);
                                    }
                                }
                            }
                        }
                        if self.migrate_09 {
                            self.ensure_comma_sep(v.span, false, edits);
                        }
                    }
                });
            }
            ItemKind::Trait(t) => {
                self.check_from_09_prelude_decl(&t.name, item.span, "trait");
                let mut vals = HashSet::new();
                let mut tys = HashSet::new();
                collect_generic_bindings(&t.generics, &mut vals, &mut tys);
                self.with_scopes(vals, tys, || {
                    self.collect_generics(&t.generics, edits);
                    for b in &t.bounds {
                        self.collect_bound_ty(b, edits);
                    }
                    for m in &t.members {
                        self.collect_item_in(m, true, edits);
                    }
                });
            }
            ItemKind::Impl(i) => {
                let mut vals = HashSet::new();
                let mut tys = HashSet::new();
                collect_generic_bindings(&i.generics, &mut vals, &mut tys);
                self.with_scopes(vals, tys, || {
                    self.collect_generics(&i.generics, edits);
                    if let Some(tr) = &i.trait_type {
                        self.collect_bound_ty(tr, edits);
                    }
                    self.collect_ty(&i.target, edits);
                    if let Some(p) = &i.receiver_default {
                        self.collect_param(p, edits);
                    }
                    for w in &i.where_clause {
                        self.collect_where(w, edits);
                    }
                    for m in &i.members {
                        self.collect_item_in(m, true, edits);
                    }
                });
            }
            ItemKind::TypeAlias(ta) => {
                self.check_from_09_prelude_decl(&ta.name, item.span, "type alias");
                let mut vals = HashSet::new();
                let mut tys = HashSet::new();
                collect_generic_bindings(&ta.generics, &mut vals, &mut tys);
                self.with_scopes(vals, tys, || {
                    self.collect_generics(&ta.generics, edits);
                    for b in &ta.bounds {
                        self.collect_bound_ty(b, edits);
                    }
                    if let Some(v) = &ta.value {
                        self.collect_ty(v, edits);
                    }
                });
                if self.migrate_09 {
                    self.ensure_semi(item.span, edits);
                }
            }
            ItemKind::Const(c) => {
                self.check_from_09_prelude_decl(&c.name, item.span, "const");
                if let Some(t) = &c.ty {
                    self.collect_ty(t, edits);
                }
                if let Some(v) = &c.value {
                    self.collect_expr(v, edits);
                }
                if self.migrate_09 {
                    self.ensure_semi(item.span, edits);
                }
            }
            ItemKind::Extern { function, .. } => {
                self.check_from_09_prelude_decl(&function.name, function.span, "extern function");
                self.collect_fn(function, edits);
                if self.migrate_09 {
                    self.ensure_semi(item.span, edits);
                }
            }
            ItemKind::Meta(m) => match m {
                MetaItem::If {
                    condition,
                    then_items,
                    else_items,
                } => {
                    self.collect_expr(condition, edits);
                    for it in then_items {
                        self.collect_item(it, edits);
                    }
                    for it in else_items {
                        self.collect_item(it, edits);
                    }
                }
                MetaItem::For {
                    iterable, items, ..
                } => {
                    self.collect_expr(iterable, edits);
                    for it in items {
                        self.collect_item(it, edits);
                    }
                }
                MetaItem::Emit(e) => {
                    self.collect_expr(e, edits);
                    if self.migrate_09 {
                        self.ensure_semi(item.span, edits);
                    }
                }
                MetaItem::Spec { .. } | MetaItem::Proof { .. } | MetaItem::Formal(_) => {}
            },
        }
    }

    fn collect_fn(&self, f: &Function, edits: &mut Vec<Edit>) {
        let mut vals = HashSet::new();
        let mut tys = HashSet::new();
        collect_generic_bindings(&f.generics, &mut vals, &mut tys);
        for p in &f.params {
            vals.insert(p.name.clone());
        }
        self.with_scopes(vals, tys, || {
            self.collect_generics(&f.generics, edits);
            for p in &f.params {
                self.collect_param(p, edits);
            }
            if let Some(ret) = &f.return_type {
                self.collect_ty(ret, edits);
            }
            for w in &f.where_clause {
                self.collect_where(w, edits);
            }
            match &f.body {
                FunctionBody::Block(b) => {
                    if self.migrate_09
                        && let Some(prev) = self.tok_before(b.span.start)
                        && prev.span.start >= f.span.start
                        && prev.kind == TokenKind::Symbol(Symbol::FatArrow)
                    {
                        let bytes = self.src.as_bytes();
                        let (del_start, del_end) = if bytes.get(prev.span.end) == Some(&b' ') {
                            (prev.span.start, prev.span.end + 1)
                        } else if prev.span.start > 0
                            && bytes.get(prev.span.start - 1) == Some(&b' ')
                        {
                            (prev.span.start - 1, prev.span.end)
                        } else {
                            (prev.span.start, prev.span.end)
                        };
                        edits.push(Edit {
                            start: del_start,
                            end: del_end,
                            replacement: String::new(),
                        });
                    }
                    self.collect_block(b, edits);
                }
                FunctionBody::Expression(e) => self.collect_expr(e, edits),
                FunctionBody::Declaration => {}
            }
        });
    }

    fn collect_param(&self, p: &Param, edits: &mut Vec<Edit>) {
        self.check_from_09_prelude_decl(&p.name, p.span, "parameter");
        for attr in &p.attributes {
            for arg in &attr.arguments {
                self.collect_expr(arg, edits);
            }
        }
        self.collect_ty(&p.ty, edits);
    }

    fn collect_field(&self, f: &Field, edits: &mut Vec<Edit>) {
        for attr in &f.attributes {
            for arg in &attr.arguments {
                self.collect_expr(arg, edits);
            }
        }
        self.collect_ty(&f.ty, edits);
        if let Some(d) = &f.default {
            self.collect_expr(d, edits);
        }
    }

    fn collect_generics(&self, params: &[GenericParam], edits: &mut Vec<Edit>) {
        for g in params {
            match &g.kind {
                GenericParamKind::Scope => {
                    let raw = self.slice(g.span);
                    if raw.starts_with("life") {
                        edits.push(Edit {
                            start: g.span.start,
                            end: g.span.end,
                            replacement: format!("{}{}", surface(NodeForm::ScopeParam), g.name),
                        });
                    }
                }
                GenericParamKind::Type(bounds) => {
                    for b in bounds {
                        self.collect_bound_ty(b, edits);
                    }
                }
                GenericParamKind::Const(ty) => self.collect_ty(ty, edits),
            }
        }
    }

    fn collect_where(&self, w: &BoundClause, edits: &mut Vec<Edit>) {
        match &w.subject {
            BoundSubject::Scope(name) => {
                if let Some(bound) = &w.scope_bound
                    && self.slice(w.span).starts_with('\'')
                {
                    let sp = surface(NodeForm::ScopeParam);
                    edits.push(Edit {
                        start: w.span.start,
                        end: w.span.end,
                        replacement: format!("{sp}{name}: {sp}{bound}"),
                    });
                }
            }
            BoundSubject::Type(ty) => {
                self.collect_ty(ty, edits);
                for b in &w.bounds {
                    self.collect_bound_ty(b, edits);
                }
            }
        }
    }

    fn collect_bound_ty(&self, ty: &TypeRef, edits: &mut Vec<Edit>) {
        if let TypeKind::Named { path, args } = &ty.kind
            && path.len() == 1
            && args.is_empty()
        {
            match path[0].as_str() {
                "Transfer" if !self.is_type_bound("Transfer") => {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: "Send".to_owned(),
                    });
                    return;
                }
                "Sync" if !self.is_type_bound("Sync") => {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: "Share".to_owned(),
                    });
                    return;
                }
                _ => {}
            }
        }
        self.collect_ty(ty, edits);
    }

    fn collect_generic_args(&self, args: &[GenericArg], edits: &mut Vec<Edit>) {
        for a in args {
            match a {
                GenericArg::Scope(_) => {
                    // Scope arg spans are handled at the enclosing `<...>` container below.
                }
                GenericArg::Type(t) => self.collect_ty(t, edits),
                GenericArg::Const(e) => self.collect_expr(e, edits),
                GenericArg::AssociatedBinding(b) => self.collect_dyn_binding(b, edits),
            }
        }
    }

    fn collect_dyn_binding(&self, b: &DynBinding, edits: &mut Vec<Edit>) {
        match &b.kind {
            DynBindingKind::Type { value, .. } => self.collect_ty(value, edits),
            DynBindingKind::Constant { ty, value, .. } => {
                self.collect_ty(ty, edits);
                self.collect_expr(value, edits);
            }
            DynBindingKind::Method { arguments, .. } => {
                self.rewrite_legacy_turbofish(b.span.start, b.span.end, edits);
                self.collect_generic_args(arguments, edits);
            }
        }
    }

    fn rewrite_legacy_turbofish(&self, start: usize, end: usize, edits: &mut Vec<Edit>) {
        let idx = self.tokens.partition_point(|t| t.span.start < start);
        for tok in &self.tokens[idx..] {
            if tok.span.start >= end {
                break;
            }
            if tok.kind == TokenKind::Symbol(Symbol::ColonColon) {
                // Only rewrite `::<` (or `:: <`), never unrelated tokens.
                let next_idx = self.tokens.partition_point(|t| t.span.start < tok.span.end);
                if let Some(next) = self.tokens.get(next_idx)
                    && next.kind == TokenKind::Symbol(Symbol::Lt)
                {
                    // Collapse any space between `::` and `<` so `.` and `<` form `.<`.
                    edits.push(Edit {
                        start: tok.span.start,
                        end: next.span.start,
                        replacement: ".".to_owned(),
                    });
                }
                break;
            }
            if tok.kind == TokenKind::Symbol(Symbol::DotLt) {
                break;
            }
        }
    }

    fn rewrite_generic_arg_list(&self, span: Span, args: &[GenericArg], edits: &mut Vec<Edit>) {
        let has_scope = args.iter().any(|a| matches!(a, GenericArg::Scope(_)));
        if !has_scope {
            self.collect_generic_args(args, edits);
            return;
        }
        // Only rewrite `<...>` when a legacy `'a` lifetime token actually appears inside the
        // code token stream; modern `@a` arguments preserve all inline comments untouched.
        let start_idx = self.tokens.partition_point(|t| t.span.start < span.start);
        let mut lt_abs = None;
        let mut has_legacy_quote = false;
        for tok in &self.tokens[start_idx..] {
            if tok.span.start >= span.end {
                break;
            }
            if lt_abs.is_none() && tok.kind == TokenKind::Symbol(Symbol::Lt) {
                lt_abs = Some(tok.span.start);
                continue;
            }
            if lt_abs.is_some()
                && !matches!(tok.kind, TokenKind::Char | TokenKind::ByteChar)
                && self.slice(tok.span).starts_with('\'')
            {
                has_legacy_quote = true;
            }
        }
        let Some(lt_abs) = lt_abs.filter(|_| has_legacy_quote) else {
            self.collect_generic_args(args, edits);
            return;
        };
        let mut parts = Vec::with_capacity(args.len());
        for a in args {
            match a {
                GenericArg::Scope(s) => {
                    parts.push(format!(
                        "{}{}",
                        surface(NodeForm::ScopeParam),
                        s.path.join(".")
                    ));
                }
                GenericArg::Type(t) => {
                    parts.push(self.rewrite_span(t.span, |e| self.collect_ty(t, e)));
                }
                GenericArg::Const(c) => {
                    parts.push(self.rewrite_span(c.span, |e| self.collect_expr(c, e)));
                }
                GenericArg::AssociatedBinding(b) => {
                    parts.push(self.rewrite_span(b.span, |e| self.collect_dyn_binding(b, e)));
                }
            }
        }
        edits.push(Edit {
            start: lt_abs,
            end: span.end,
            replacement: format!("<{}>", parts.join(", ")),
        });
    }

    fn ty_needs_parens_for_postfix(kind: &TypeKind) -> bool {
        matches!(
            kind,
            TypeKind::Union(_)
                | TypeKind::ErrorUnion { .. }
                | TypeKind::Function { .. }
                | TypeKind::ForeignFunction { .. }
                | TypeKind::ForScope { .. }
                | TypeKind::Callable { .. }
                | TypeKind::AnonymousBound(_)
        )
    }

    fn render_source_ref(src: &SourceRef) -> String {
        match src {
            SourceRef::Path(p) => p.join("."),
            SourceRef::Set(items) => {
                let inner: Vec<String> = items.iter().map(Self::render_source_ref).collect();
                format!("({})", inner.join(", "))
            }
        }
    }

    fn collect_ty(&self, ty: &TypeRef, edits: &mut Vec<Edit>) {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                if self.migrate_09 && path.len() == 1 && path[0] == "void" && args.is_empty() {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: "()".to_owned(),
                    });
                } else if !args.is_empty() {
                    self.rewrite_generic_arg_list(ty.span, args, edits);
                }
            }
            TypeKind::Ref {
                ty: inner,
                unique,
                source,
            } => {
                let raw = self.slice(ty.span);
                if raw.starts_with('&') {
                    let inner_txt = self.rewrite_span(inner.span, |e| self.collect_ty(inner, e));
                    let wrapped = if Self::ty_needs_parens_for_postfix(&inner.kind) {
                        format!("({inner_txt})")
                    } else {
                        inner_txt
                    };
                    let op = surface(if *unique {
                        NodeForm::RefUnique
                    } else {
                        NodeForm::RefShared
                    });
                    let src_suffix = source
                        .as_ref()
                        .map(Self::render_source_ref)
                        .unwrap_or_default();
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: format!("{wrapped}{op}{src_suffix}"),
                    });
                } else {
                    self.collect_ty(inner, edits);
                }
            }
            TypeKind::ScopePtr { ty: inner, .. }
            | TypeKind::RawPtr { ty: inner, .. }
            | TypeKind::Optional { ty: inner }
            | TypeKind::Relaxed(inner)
            | TypeKind::Group(inner) => {
                self.collect_ty(inner, edits);
            }
            TypeKind::ErrorUnion { ok, err } => {
                // In 1.5, source order was `err!ok` (err.span.start < ok.span.start).
                // Swap to ZIL 2.0 `ok!err`!
                if err.span.start < ok.span.start {
                    let ok_txt = self.rewrite_span(ok.span, |e| self.collect_ty(ok, e));
                    let err_txt = self.rewrite_span(err.span, |e| self.collect_ty(err, e));
                    let ok_wrapped = if matches!(ok.kind, TypeKind::ErrorUnion { .. }) {
                        format!("({ok_txt})")
                    } else {
                        ok_txt
                    };
                    let err_wrapped = if matches!(err.kind, TypeKind::ErrorUnion { .. }) {
                        format!("({err_txt})")
                    } else {
                        err_txt
                    };
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: format!(
                            "{ok_wrapped}{}{err_wrapped}",
                            surface(NodeForm::ErrorUnion)
                        ),
                    });
                } else {
                    self.collect_ty(ok, edits);
                    self.collect_ty(err, edits);
                }
            }
            TypeKind::Union(members) => {
                for m in members {
                    self.collect_ty(m, edits);
                }
            }
            TypeKind::Tuple(elems) => {
                for el in elems {
                    self.collect_ty(el, edits);
                }
            }
            TypeKind::Array { element, length } => {
                self.collect_ty(element, edits);
                if let Some(l) = length {
                    self.collect_expr(l, edits);
                }
            }
            TypeKind::Function { params, result, .. }
            | TypeKind::ForeignFunction { params, result, .. } => {
                for p in params {
                    self.collect_ty(p, edits);
                }
                self.collect_ty(result, edits);
            }
            TypeKind::Dyn { args, bindings, .. } => {
                if !args.is_empty() && bindings.is_empty() {
                    self.rewrite_generic_arg_list(ty.span, args, edits);
                } else {
                    self.collect_generic_args(args, edits);
                    for b in bindings {
                        self.collect_dyn_binding(b, edits);
                    }
                }
            }
            TypeKind::ForScope { scope, ty: inner } => {
                let raw = self.slice(ty.span);
                if raw.contains("life") {
                    let inner_txt = self.rewrite_span(inner.span, |e| self.collect_ty(inner, e));
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.end,
                        replacement: format!("{}{scope}> {inner_txt}", surface(NodeForm::ForScope)),
                    });
                } else {
                    self.collect_ty(inner, edits);
                }
            }
            TypeKind::Callable {
                mode,
                params,
                result,
            } => {
                let raw = self.slice(ty.span);
                if raw.starts_with("FnMut") {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.start + 5,
                        replacement: surface(NodeForm::CallableExclusive).to_owned(),
                    });
                } else if raw.starts_with("FnOnce") {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.start + 6,
                        replacement: surface(NodeForm::CallableOnce).to_owned(),
                    });
                } else if self.rewrite_break_labels
                    && *mode == CallableMode::Shared
                    && raw.starts_with("Fn")
                    && !raw[2..].starts_with('^')
                    && !raw[2..].starts_with('~')
                {
                    edits.push(Edit {
                        start: ty.span.start,
                        end: ty.span.start + 2,
                        replacement: surface(NodeForm::CallableShared).to_owned(),
                    });
                }
                for p in params {
                    self.collect_ty(p, edits);
                }
                self.collect_ty(result, edits);
            }
            TypeKind::Wildcard => {}
            TypeKind::AnonymousBound(bounds) => {
                let raw = self.slice(ty.span);
                if raw.starts_with("impl")
                    && let Some(first) = bounds.first()
                    && first.span.start >= ty.span.start + 4
                {
                    let between = &self.src[ty.span.start + 4..first.span.start];
                    let leading_comments = if between.trim().is_empty() {
                        ""
                    } else {
                        between.trim_start()
                    };
                    edits.push(Edit {
                        start: ty.span.start,
                        end: first.span.start,
                        replacement: format!(
                            "{leading_comments}{}",
                            surface(NodeForm::AnonymousBound)
                        ),
                    });
                }
                for b in bounds {
                    self.collect_bound_ty(b, edits);
                }
            }
            TypeKind::MetaEval(e) | TypeKind::MetaSplice(e) => self.collect_expr(e, edits),
            TypeKind::MetaBlock(b) => self.collect_block(b, edits),
        }
    }

    fn collect_block(&self, b: &Block, edits: &mut Vec<Edit>) {
        self.with_scopes(HashSet::new(), HashSet::new(), || {
            for s in &b.statements {
                self.collect_stmt(s, edits);
            }
            if let Some(tail) = &b.tail {
                if self.migrate_09 {
                    if let Some(prev) = self.tok_before(tail.span.start)
                        && prev.span.start >= b.span.start
                        && prev.kind == TokenKind::Identifier
                        && prev.text(self.src) == "yield"
                    {
                        let del_end = if self.src.as_bytes().get(prev.span.end) == Some(&b' ') {
                            prev.span.end + 1
                        } else {
                            prev.span.end
                        };
                        edits.push(Edit {
                            start: prev.span.start,
                            end: del_end,
                            replacement: String::new(),
                        });
                        if let Some(after) = self.tok_after(tail.span.end)
                            && after.span.end <= b.span.end
                            && after.kind == TokenKind::Symbol(Symbol::Semicolon)
                        {
                            edits.push(Edit {
                                start: after.span.start,
                                end: after.span.end,
                                replacement: String::new(),
                            });
                        }
                    } else if matches!(
                        tail.kind,
                        ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue(_)
                    ) {
                        let has_semi = self.tok_after(tail.span.end).is_some_and(|t| {
                            t.span.end <= b.span.end
                                && t.kind == TokenKind::Symbol(Symbol::Semicolon)
                        });
                        if !has_semi {
                            edits.push(Edit {
                                start: tail.span.end,
                                end: tail.span.end,
                                replacement: ";".to_owned(),
                            });
                        }
                    }
                }
                self.collect_expr(tail, edits);
            }
        });
    }

    fn collect_stmt(&self, s: &Stmt, edits: &mut Vec<Edit>) {
        match &s.kind {
            StmtKind::Empty => {}
            StmtKind::Binding {
                pattern, ty, value, ..
            } => {
                self.collect_pattern(pattern, edits);
                if let Some(t) = ty {
                    self.collect_ty(t, edits);
                }
                self.collect_expr(value, edits);
                self.bind_value_in_top_scope(pattern);
                if self.migrate_09 {
                    self.ensure_semi(s.span, edits);
                }
            }
            StmtKind::Discard(e) => {
                self.collect_expr(e, edits);
                if self.migrate_09 {
                    self.ensure_semi(s.span, edits);
                }
            }
            StmtKind::Expression { expr: e, has_semi } => {
                self.collect_expr(e, edits);
                if self.migrate_09 && (*has_semi || !is_block_ended_expr(e)) {
                    self.ensure_semi(s.span, edits);
                }
            }
            StmtKind::Defer(body) => {
                if let [
                    Stmt {
                        kind:
                            StmtKind::Expression {
                                expr:
                                    Expr {
                                        kind:
                                            ExprKind::Closure {
                                                body: inner_expr, ..
                                            },
                                        ..
                                    },
                                ..
                            },
                        ..
                    },
                ] = body.statements.as_slice()
                    && let ExprKind::Block { block: inner, .. } = &inner_expr.kind
                {
                    self.collect_block(inner, edits);
                } else {
                    self.collect_block(body, edits);
                }
            }
            StmtKind::Assign { target, value, .. } | StmtKind::CoalesceAssign { target, value } => {
                self.collect_expr(target, edits);
                self.collect_expr(value, edits);
                if self.migrate_09 {
                    self.ensure_semi(s.span, edits);
                }
            }
            StmtKind::XorAssign { target, value } => {
                let start_idx = self
                    .tokens
                    .partition_point(|t| t.span.start < target.span.end);
                for tok in &self.tokens[start_idx..] {
                    if tok.span.end > value.span.start {
                        break;
                    }
                    if tok.kind == TokenKind::Symbol(Symbol::CaretEq) {
                        edits.push(Edit {
                            start: tok.span.start,
                            end: tok.span.end,
                            replacement: surface(NodeForm::XorAssign).to_owned(),
                        });
                        break;
                    }
                }
                self.collect_expr(target, edits);
                self.collect_expr(value, edits);
                if self.migrate_09 {
                    self.ensure_semi(s.span, edits);
                }
            }
            StmtKind::Meta(m) => match m {
                MetaStatement::If {
                    condition,
                    then_body,
                    else_body,
                } => {
                    self.collect_expr_in(condition, true, edits);
                    self.collect_block(then_body, edits);
                    if let Some(eb) = else_body {
                        self.collect_block(eb, edits);
                    }
                }
                MetaStatement::For { iterable, body, .. } => {
                    self.collect_expr_in(iterable, true, edits);
                    self.collect_block(body, edits);
                }
                MetaStatement::Emit(e) => {
                    self.collect_expr(e, edits);
                    if self.migrate_09 {
                        self.ensure_semi(s.span, edits);
                    }
                }
                MetaStatement::Formal(_) => {}
            },
        }
    }

    fn collect_cond(&self, c: &Condition, edits: &mut Vec<Edit>) {
        match c {
            Condition::Expression(e) => self.collect_expr_in(e, true, edits),
            Condition::Let { pattern, value } => {
                self.collect_pattern(pattern, edits);
                self.collect_expr_in(value, true, edits);
            }
        }
    }

    fn collect_pattern(&self, p: &Pattern, edits: &mut Vec<Edit>) {
        match &p.kind {
            PatternKind::Name(n) => {
                if self.check_legacy_none && (n == "None" || n == "Some") {
                    self.diagnostics.borrow_mut().push(Diagnostic::error(
                        Phase::Parse,
                        "E-FIX-AMBIGUOUS-NONE",
                        Some(p.span),
                        format!(
                            "bare pattern `{n}` in ZIL 0.9 was an irrefutable variable binding, whereas ZIL 0.10 pre-imports `Option.{n}`; rename the binding or write `Option.{n}` explicitly to avoid silent semantic change"
                        ),
                    ));
                }
            }
            PatternKind::Wildcard | PatternKind::Literal(_) => {}
            PatternKind::BindRef { unique, pattern } => {
                let raw = self.slice(p.span);
                if raw.starts_with("ref") {
                    let inner_txt =
                        self.rewrite_span(pattern.span, |e| self.collect_pattern(pattern, e));
                    let op = surface(if *unique {
                        NodeForm::BindRefUnique
                    } else {
                        NodeForm::BindRefShared
                    });
                    edits.push(Edit {
                        start: p.span.start,
                        end: p.span.end,
                        replacement: format!("{inner_txt}{op}"),
                    });
                } else {
                    self.collect_pattern(pattern, edits);
                }
            }
            PatternKind::BindSome { pattern }
            | PatternKind::Deref { pattern, .. }
            | PatternKind::ErrorArm { pattern, .. } => self.collect_pattern(pattern, edits),
            PatternKind::Tuple(ps) | PatternKind::Constructor { arguments: ps, .. } => {
                for x in ps {
                    self.collect_pattern(x, edits);
                }
            }
            PatternKind::RecordConstructor { fields, .. } => {
                for f in fields {
                    self.collect_pattern(&f.pattern, edits);
                }
            }
        }
    }

    fn expr_needs_parens_for_postfix(kind: &ExprKind) -> bool {
        matches!(
            kind,
            ExprKind::Binary { .. }
                | ExprKind::Xor { .. }
                | ExprKind::Coalesce { .. }
                | ExprKind::Pipeline { .. }
                | ExprKind::Match { .. }
                | ExprKind::Not { .. }
                | ExprKind::Neg { .. }
                | ExprKind::Closure { .. }
                | ExprKind::Go { .. }
                | ExprKind::Return(_)
        )
    }

    fn rewrite_postfix_operand(&self, inner: &Expr) -> String {
        let txt = self.rewrite_span(inner.span, |e| self.collect_expr(inner, e));
        if Self::expr_needs_parens_for_postfix(&inner.kind) {
            format!("({txt})")
        } else {
            txt
        }
    }

    fn collect_expr(&self, e: &Expr, edits: &mut Vec<Edit>) {
        self.collect_expr_in(e, false, edits);
    }

    fn collect_expr_in(&self, e: &Expr, needs_match_parens: bool, edits: &mut Vec<Edit>) {
        match &e.kind {
            ExprKind::Literal(_) | ExprKind::Name(_) | ExprKind::ReceiverMember(_) => {}
            ExprKind::Continue(label) => {
                if self.migrate_09
                    && label.is_some()
                    && let Some(tok) = self.tok_after(e.span.start + "continue".len())
                    && tok.span.end <= e.span.end
                    && tok.kind != TokenKind::Symbol(Symbol::Colon)
                {
                    edits.push(Edit {
                        start: tok.span.start,
                        end: tok.span.start,
                        replacement: ":".to_owned(),
                    });
                }
            }
            ExprKind::Break { label, value } => {
                if self.rewrite_break_labels
                    && label.is_some()
                    && value.is_none()
                    && let Some(tok) = self.tok_after(e.span.start + "break".len())
                    && tok.span.end <= e.span.end
                    && tok.kind != TokenKind::Symbol(Symbol::Colon)
                {
                    edits.push(Edit {
                        start: tok.span.start,
                        end: tok.span.start,
                        replacement: ":".to_owned(),
                    });
                }
                if let Some(inner) = value {
                    self.collect_expr(inner, edits);
                }
            }
            ExprKind::Group(inner) => self.collect_expr_in(inner, false, edits),
            ExprKind::Neg { expr: inner }
            | ExprKind::Place { expr: inner, .. }
            | ExprKind::AddrOf { expr: inner, .. }
            | ExprKind::MetaEval(inner)
            | ExprKind::MetaSplice(inner) => self.collect_expr_in(inner, true, edits),
            ExprKind::Return(opt) => {
                if let Some(inner) = opt {
                    self.collect_expr(inner, edits);
                }
            }
            ExprKind::Ascribed { ty, value } => {
                self.collect_ty(ty, edits);
                self.collect_expr_in(value, true, edits);
            }
            ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
                for x in xs {
                    self.collect_expr(x, edits);
                }
            }
            ExprKind::Not { expr: inner } => {
                let raw = self.slice(e.span);
                if raw.starts_with('~') {
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.start + 1,
                        replacement: surface(NodeForm::Not).to_owned(),
                    });
                }
                self.collect_expr_in(inner, true, edits);
            }
            ExprKind::Borrow {
                expr: inner,
                unique,
            } => {
                let raw = self.slice(e.span);
                if raw.starts_with('&') {
                    let base = self.rewrite_postfix_operand(inner);
                    let op = surface(if *unique {
                        NodeForm::BorrowUnique
                    } else {
                        NodeForm::BorrowShared
                    });
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement: format!("{base}{op}"),
                    });
                } else {
                    self.collect_expr_in(inner, true, edits);
                }
            }
            ExprKind::Deref { expr: inner } => {
                let raw = self.slice(e.span);
                if raw.starts_with('*') {
                    let base = self.rewrite_postfix_operand(inner);
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement: format!("{base}{}", surface(NodeForm::Deref)),
                    });
                } else {
                    self.collect_expr_in(inner, true, edits);
                }
            }
            ExprKind::Propagate { expr: inner } => {
                let raw = self.slice(e.span);
                if raw.ends_with('?') {
                    let base = self.rewrite_postfix_operand(inner);
                    // Avoid forming `!=` if the immediately following byte is `=`.
                    let need_space = self.src.as_bytes().get(e.span.end) == Some(&b'=');
                    let op = surface(NodeForm::Propagate);
                    let suffix = if need_space { " " } else { "" };
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement: format!("{base}{op}{suffix}"),
                    });
                } else {
                    self.collect_expr_in(inner, true, edits);
                }
            }
            ExprKind::OptionalChain { expr, postfix } => {
                self.collect_expr_in(expr, true, edits);
                for step in postfix {
                    match step {
                        ChainStep::Index { index, .. } => self.collect_expr(index, edits),
                        ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                self.collect_expr(s, edits);
                            }
                            if let Some(en) = end {
                                self.collect_expr(en, edits);
                            }
                        }
                        ChainStep::Call { arguments, .. } => {
                            for a in arguments {
                                self.collect_expr(&a.value, edits);
                            }
                        }
                        ChainStep::TypeApply { arguments, span } => {
                            self.rewrite_legacy_turbofish(span.start, span.end, edits);
                            self.collect_generic_args(arguments, edits);
                        }
                        ChainStep::Member { .. }
                        | ChainStep::NumericCast { .. }
                        | ChainStep::Propagate { .. }
                        | ChainStep::Deref { .. }
                        | ChainStep::Borrow { .. }
                        | ChainStep::AddrOf { .. }
                        | ChainStep::Place { .. } => {}
                    }
                }
            }
            ExprKind::Coalesce { expr, else_expr } => {
                self.collect_expr_in(expr, true, edits);
                self.collect_expr_in(else_expr, true, edits);
            }
            ExprKind::Xor { left, right } => {
                let start_idx = self
                    .tokens
                    .partition_point(|t| t.span.start < left.span.end);
                for tok in &self.tokens[start_idx..] {
                    if tok.span.end > right.span.start {
                        break;
                    }
                    if tok.kind == TokenKind::Symbol(Symbol::Caret) {
                        edits.push(Edit {
                            start: tok.span.start,
                            end: tok.span.end,
                            replacement: surface(NodeForm::Xor).to_owned(),
                        });
                        break;
                    }
                }
                self.collect_expr_in(left, true, edits);
                self.collect_expr_in(right, true, edits);
            }
            ExprKind::Binary { left, right, .. } => {
                self.collect_expr_in(left, true, edits);
                self.collect_expr_in(right, true, edits);
            }
            ExprKind::Pipeline { input, target } => {
                self.collect_expr_in(input, false, edits);
                self.collect_expr_in(target, true, edits);
            }
            ExprKind::Match { value, arms } => {
                let raw = self.slice(e.span);
                let is_prefix_match = raw.starts_with("match")
                    && value.span.start >= e.span.start + 5
                    && raw[5..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_alphanumeric() && c != '_');
                if is_prefix_match {
                    let between = &self.src[e.span.start + 5..value.span.start];
                    let leading_comments = if between.trim().is_empty() {
                        ""
                    } else {
                        between.trim_start()
                    };
                    let val_txt = self.rewrite_span(value.span, |ed| self.collect_expr(value, ed));
                    let wrapped_val =
                        if matches!(value.kind, ExprKind::Closure { .. } | ExprKind::If { .. }) {
                            format!("({val_txt})")
                        } else {
                            val_txt
                        };
                    let rest_txt = self.rewrite_span(
                        Span::new(e.span.file, value.span.end, e.span.end),
                        |ed| {
                            for arm in arms {
                                self.collect_pattern(&arm.pattern, ed);
                                let mut arm_vals = HashSet::new();
                                collect_pattern_bindings(&arm.pattern, &mut arm_vals);
                                self.with_scopes(arm_vals, HashSet::new(), || {
                                    if let Some(g) = &arm.guard {
                                        self.collect_expr(g, ed);
                                    }
                                    self.collect_expr(&arm.body, ed);
                                });
                                if self.migrate_09 {
                                    self.ensure_comma_sep(
                                        arm.span,
                                        is_block_ended_expr(&arm.body),
                                        ed,
                                    );
                                }
                            }
                        },
                    );
                    let rest_trimmed = rest_txt.trim_start();
                    let body = format!("{wrapped_val} match {rest_trimmed}");
                    let replacement = if needs_match_parens {
                        format!("{leading_comments}({body})")
                    } else {
                        format!("{leading_comments}{body}")
                    };
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement,
                    });
                } else {
                    self.collect_expr_in(value, false, edits);
                    for arm in arms {
                        self.collect_pattern(&arm.pattern, edits);
                        let mut arm_vals = HashSet::new();
                        collect_pattern_bindings(&arm.pattern, &mut arm_vals);
                        self.with_scopes(arm_vals, HashSet::new(), || {
                            if let Some(g) = &arm.guard {
                                self.collect_expr(g, edits);
                            }
                            self.collect_expr(&arm.body, edits);
                        });
                        if self.migrate_09 {
                            self.ensure_comma_sep(arm.span, is_block_ended_expr(&arm.body), edits);
                        }
                    }
                }
            }
            ExprKind::Member { object, .. } => self.collect_expr_in(object, true, edits),
            ExprKind::NumericCast { expr, .. } => self.collect_expr_in(expr, true, edits),
            ExprKind::TypeApply { callee, arguments } => {
                self.collect_expr_in(callee, true, edits);
                self.rewrite_legacy_turbofish(callee.span.end, e.span.end, edits);
                if !arguments.is_empty() {
                    self.rewrite_generic_arg_list(e.span, arguments, edits);
                }
            }
            ExprKind::Call { callee, arguments } => {
                // Rewrite legacy `error_ok::<E, T>(v)` / `error_err::<E, T>(e)` to `.ok(v)` / `.err(e)`,
                // ONLY when `error_ok` / `error_err` is not declared/imported/shadowed in scope.
                let legacy_err_ctor = match &callee.kind {
                    ExprKind::TypeApply { callee: inner, .. } => match &inner.kind {
                        ExprKind::Name(n) if n == "error_ok" && !self.is_value_bound(n) => {
                            Some(".ok")
                        }
                        ExprKind::Name(n) if n == "error_err" && !self.is_value_bound(n) => {
                            Some(".err")
                        }
                        _ => None,
                    },
                    ExprKind::Name(n) if n == "error_ok" && !self.is_value_bound(n) => Some(".ok"),
                    ExprKind::Name(n) if n == "error_err" && !self.is_value_bound(n) => {
                        Some(".err")
                    }
                    _ => None,
                };
                if let Some(ctor) = legacy_err_ctor
                    && arguments.len() == 1
                {
                    let arg_txt = self.rewrite_span(arguments[0].value.span, |ed| {
                        self.collect_expr(&arguments[0].value, ed)
                    });
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement: format!("{ctor}({arg_txt})"),
                    });
                    return;
                }
                self.collect_expr_in(callee, true, edits);
                for a in arguments {
                    self.collect_expr(&a.value, edits);
                }
            }
            ExprKind::Index { object, index } => {
                self.collect_expr_in(object, true, edits);
                self.collect_expr(index, edits);
            }
            ExprKind::Slice {
                object, start, end, ..
            } => {
                self.collect_expr_in(object, true, edits);
                if let Some(s) = start {
                    self.collect_expr(s, edits);
                }
                if let Some(en) = end {
                    self.collect_expr(en, edits);
                }
            }
            ExprKind::ArrayRepeat { value, length } => {
                self.collect_expr(value, edits);
                self.collect_expr(length, edits);
            }
            ExprKind::Record { ty, base, fields } => {
                if ty.is_none() && self.migrate_09 && self.slice(e.span).starts_with('{') {
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.start,
                        replacement: ".".to_owned(),
                    });
                }
                if let Some(t) = ty {
                    self.collect_expr_in(t, true, edits);
                }
                if let Some(b) = base {
                    self.collect_expr_in(b, true, edits);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.collect_expr(v, edits);
                    }
                }
            }
            ExprKind::Closure {
                params,
                return_type,
                body,
                ..
            } => {
                let mut vals = HashSet::new();
                for p in params {
                    self.check_from_09_prelude_decl(&p.name, p.span, "closure parameter");
                    if let Some(t) = &p.ty {
                        self.collect_ty(t, edits);
                    }
                    vals.insert(p.name.clone());
                }
                if let Some(r) = return_type {
                    self.collect_ty(r, edits);
                }
                self.with_scopes(vals, HashSet::new(), || {
                    self.collect_expr(body, edits);
                });
            }
            ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.collect_cond(condition, edits);
                let mut then_vals = HashSet::new();
                if let Condition::Let { pattern, .. } = condition.as_ref() {
                    collect_pattern_bindings(pattern, &mut then_vals);
                }
                self.with_scopes(then_vals, HashSet::new(), || {
                    self.collect_block(then_body, edits);
                });
                if let Some(eb) = else_body {
                    self.collect_expr(eb, edits);
                }
            }
            ExprKind::While {
                condition, body, ..
            } => {
                self.collect_cond(condition, edits);
                let mut loop_vals = HashSet::new();
                if let Condition::Let { pattern, .. } = condition.as_ref() {
                    collect_pattern_bindings(pattern, &mut loop_vals);
                }
                self.with_scopes(loop_vals, HashSet::new(), || {
                    self.collect_block(body, edits);
                });
            }
            ExprKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                self.collect_pattern(pattern, edits);
                self.collect_expr(iterable, edits);
                let mut loop_vals = HashSet::new();
                collect_pattern_bindings(pattern, &mut loop_vals);
                self.with_scopes(loop_vals, HashSet::new(), || {
                    self.collect_block(body, edits);
                });
            }
            ExprKind::Loop { body, .. }
            | ExprKind::Merge { body, .. }
            | ExprKind::Block { block: body, .. }
            | ExprKind::MetaBlock { block: body, .. }
            | ExprKind::SyncBlock { block: body }
            | ExprKind::SerialBlock { body, .. } => self.collect_block(body, edits),
            ExprKind::Unsafe(body) => {
                if self.slice(e.span).starts_with("unsafe") {
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.start + "unsafe".len(),
                        replacement: "trust".to_owned(),
                    });
                }
                self.collect_block(body, edits);
            }
            ExprKind::Go { body, .. } => match body {
                GoBody::Expr(inner) => self.collect_expr(inner, edits),
                GoBody::Block(b) => self.collect_block(b, edits),
            },
            ExprKind::Select { arms } => {
                for arm in arms {
                    self.collect_pattern(&arm.pattern, edits);
                    self.collect_expr(&arm.candidate, edits);
                    let mut arm_vals = HashSet::new();
                    collect_pattern_bindings(&arm.pattern, &mut arm_vals);
                    self.with_scopes(arm_vals, HashSet::new(), || {
                        self.collect_expr(&arm.handler, edits);
                    });
                    if self.migrate_09 {
                        self.ensure_comma_sep(arm.span, is_block_ended_expr(&arm.handler), edits);
                    }
                }
            }
            ExprKind::Quote { template, .. } => {
                for h in &template.holes {
                    self.collect_expr(&h.value, edits);
                }
            }
            ExprKind::SyntaxExt { path, tree } => {
                // Rewrite legacy `alias! { ... }` to `#alias { ... }`.
                let raw = self.slice(e.span);
                if !raw.starts_with('#') {
                    let body = self.slice(tree.span);
                    edits.push(Edit {
                        start: e.span.start,
                        end: e.span.end,
                        replacement: format!(
                            "{}{} {body}",
                            surface(NodeForm::SyntaxExt),
                            path.join(".")
                        ),
                    });
                }
            }
        }
    }
}
