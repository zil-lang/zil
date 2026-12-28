//! Formal-contract reference discovery, external-linkage guards, and post-rename
//! contract verification shared by semantic references and safe rename.
//!
//! Keeps normal compilation (`zil check`, `zil build`) completely untouched: this
//! module runs strictly inside interactive `references` / `prepareRename` / `rename`
//! paths, using the compiler's own lexer, parser, and formal item parser (never
//! regex or blind text search) so comments and string literals are never edited.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use zil_base::{FileId, ModuleId, SourceUnit, Span};
use zil_syntax::ast::{
    self, Block, Expr, ExprKind, FormalItem, FormalStmt, Function, FunctionBody, Item, ItemKind,
    MetaItem, MetaStatement, Module, Stmt, StmtKind, TypeKind, TypeRef,
};
use zil_syntax::formal::{FormalDecl, meta_item_to_formal_item, parse_formal_item, parse_zilp_source};
use zil_syntax::token::{Symbol, TokenKind};
use zil_typeck::semantic_index::{ResolvedSymbolTarget, SymbolKind};

use crate::input_view::{InputView, SourceOrigin, normalize_input_path};
use crate::refactor::RenameRejectReason;
use crate::semantic_query::SemanticQuerySnapshot;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormalOccurrence {
    pub path: PathBuf,
    pub file: FileId,
    pub span: Span,
    pub is_sidecar: bool,
}

#[derive(Clone, Debug)]
struct Tok<'a> {
    kind: TokenKind,
    span: Span,
    text: &'a str,
}

fn lex_non_trivia<'a>(file_id: FileId, base_offset: usize, slice: &'a str) -> Vec<Tok<'a>> {
    let unit = SourceUnit::new(file_id, ModuleId(0), "<formal>", slice.to_owned());
    let lexed = zil_syntax::lexer::lex(&unit);
    let mut out = Vec::with_capacity(lexed.tokens.len());
    for t in lexed.tokens {
        if matches!(
            t.kind,
            TokenKind::Whitespace
                | TokenKind::Newline
                | TokenKind::LineComment
                | TokenKind::BlockComment
                | TokenKind::Eof
        ) {
            continue;
        }
        let Some(text) = slice.get(t.span.start..t.span.end) else {
            continue;
        };
        out.push(Tok {
            kind: t.kind,
            span: Span::new(file_id, base_offset + t.span.start, base_offset + t.span.end),
            text,
        });
    }
    out
}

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
                    return Some(
                        "symbol has an external-linkage attribute and cannot be renamed",
                    );
                }
                if let Some(why) = item_has_external_linkage_at(&a.methods, name, sel) {
                    return Some(why);
                }
            }
            ItemKind::Enum(e) if e.name == name => {
                if item.attributes.iter().any(is_external_linkage_attr) {
                    return Some(
                        "symbol has an external-linkage attribute and cannot be renamed",
                    );
                }
            }
            ItemKind::Trait(t) => {
                if t.name == name && item.attributes.iter().any(is_external_linkage_attr) {
                    return Some(
                        "symbol has an external-linkage attribute and cannot be renamed",
                    );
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
                    return Some(
                        "symbol has an external-linkage attribute and cannot be renamed",
                    );
                }
            }
            ItemKind::TypeAlias(ta) if ta.name == name => {
                if item.attributes.iter().any(is_external_linkage_attr) {
                    return Some(
                        "symbol has an external-linkage attribute and cannot be renamed",
                    );
                }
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

fn type_ref_head_name(ty: &TypeRef) -> Option<String> {
    match &ty.kind {
        TypeKind::Named { path, .. } => path.last().cloned(),
        TypeKind::Ref { ty: inner, .. }
        | TypeKind::ScopePtr { ty: inner, .. }
        | TypeKind::RawPtr { ty: inner, .. }
        | TypeKind::Group(inner)
        | TypeKind::Array { element: inner, .. } => type_ref_head_name(inner),
        _ => None,
    }
}

struct ModuleContext<'a> {
    logical_path: &'a str,
    file_id: FileId,
    /// Map from import alias -> set of possible imported logical paths (`a/b`, `a.b`, leaf).
    imports: BTreeMap<String, Vec<String>>,
    /// Top-level functions in this module: `name -> &Function`.
    functions: BTreeMap<String, &'a Function>,
    /// Methods in this module: `(type_name, method_name) -> &Function`.
    methods: BTreeMap<(String, String), &'a Function>,
    /// Method names grouped by bare name -> list of container type names in this module.
    method_containers: BTreeMap<String, Vec<String>>,
    /// Types declared in this module (`Struct`, `Enum`, `Trait`, `TypeAlias`).
    declared_types: BTreeSet<String>,
    /// All declared runtime item keys matching `zil-prove`'s `declared_items` rules.
    declared_items: BTreeSet<String>,
}

impl<'a> ModuleContext<'a> {
    fn from_ast(logical_path: &'a str, file_id: FileId, module: &'a Module) -> Self {
        let mut ctx = Self {
            logical_path,
            file_id,
            imports: BTreeMap::new(),
            functions: BTreeMap::new(),
            methods: BTreeMap::new(),
            method_containers: BTreeMap::new(),
            declared_types: BTreeSet::new(),
            declared_items: BTreeSet::new(),
        };
        let parent_prefix = logical_path
            .rsplit_once('/')
            .map(|(p, _)| p)
            .or_else(|| logical_path.rsplit_once('.').map(|(p, _)| p));
        for item in &module.items {
            match &item.kind {
                ItemKind::Import(imp) => {
                    let alias = imp
                        .alias
                        .clone()
                        .or_else(|| imp.path.last().cloned())
                        .unwrap_or_default();
                    if !alias.is_empty() {
                        let slash = imp.path.join("/");
                        let dot = imp.path.join(".");
                        let mut candidates = vec![slash.clone(), dot.clone()];
                        if let Some(prefix) = parent_prefix {
                            candidates.push(format!("{prefix}/{slash}"));
                            candidates.push(format!("{prefix}.{dot}"));
                        }
                        ctx.imports.insert(alias, candidates);
                    }
                }
                ItemKind::Function(f) => {
                    ctx.functions.insert(f.name.clone(), f);
                    ctx.declared_items.insert(f.name.clone());
                }
                ItemKind::Aggregate(a) => {
                    ctx.declared_types.insert(a.name.clone());
                    ctx.declared_items.insert(a.name.clone());
                    for m in &a.methods {
                        if let ItemKind::Function(f) = &m.kind {
                            ctx.methods.insert((a.name.clone(), f.name.clone()), f);
                            ctx.method_containers
                                .entry(f.name.clone())
                                .or_default()
                                .push(a.name.clone());
                            ctx.declared_items.insert(format!("{}.{}", a.name, f.name));
                            ctx.declared_items.insert(f.name.clone());
                        }
                    }
                }
                ItemKind::Enum(e) => {
                    ctx.declared_types.insert(e.name.clone());
                    ctx.declared_items.insert(e.name.clone());
                }
                ItemKind::Trait(t) => {
                    ctx.declared_types.insert(t.name.clone());
                    ctx.declared_items.insert(t.name.clone());
                    for m in &t.members {
                        if let ItemKind::Function(f) = &m.kind {
                            ctx.methods.insert((t.name.clone(), f.name.clone()), f);
                            ctx.method_containers
                                .entry(f.name.clone())
                                .or_default()
                                .push(t.name.clone());
                            ctx.declared_items.insert(format!("{}.{}", t.name, f.name));
                            ctx.declared_items.insert(f.name.clone());
                        }
                    }
                }
                ItemKind::Impl(imp) => {
                    if let Some(target_type) = type_ref_head_name(&imp.target) {
                        for m in &imp.members {
                            if let ItemKind::Function(f) = &m.kind {
                                ctx.methods.insert((target_type.clone(), f.name.clone()), f);
                                ctx.method_containers
                                    .entry(f.name.clone())
                                    .or_default()
                                    .push(target_type.clone());
                                ctx.declared_items
                                    .insert(format!("{target_type}.{}", f.name));
                                ctx.declared_items.insert(f.name.clone());
                            }
                        }
                    }
                }
                ItemKind::TypeAlias(ta) => {
                    ctx.declared_types.insert(ta.name.clone());
                    ctx.declared_items.insert(ta.name.clone());
                }
                ItemKind::Const(c) => {
                    ctx.declared_items.insert(c.name.clone());
                }
                ItemKind::Extern { function, .. } => {
                    ctx.declared_items.insert(function.name.clone());
                }
                ItemKind::Meta(_) => {}
            }
        }
        ctx
    }

    fn alias_targets_module(&self, alias: &str, target_logical_path: &str) -> bool {
        let Some(cands) = self.imports.get(alias) else {
            return false;
        };
        let norm_target = target_logical_path.replace('.', "/");
        cands.iter().any(|c| {
            c == target_logical_path || c.replace('.', "/") == norm_target
        })
    }
}

struct TargetInfo {
    kind: SymbolKind,
    old_name: String,
    decl_module_path: String,
    decl_file: FileId,
    decl_sel_span: Span,
    /// Equivalence-group `(module_path, container)` pairs for methods/fields/variants.
    group_containers: BTreeSet<(String, Option<String>)>,
}

impl TargetInfo {
    fn from_snapshot(snapshot: &SemanticQuerySnapshot, target: &ResolvedSymbolTarget) -> Self {
        let decl_src = snapshot.source(target.record.location.file);
        let decl_module_path = decl_src
            .map(|s| s.logical_path.clone())
            .unwrap_or_else(|| target.record.id.module_path.clone());
        let mut group_containers = BTreeSet::new();
        for gid in &target.group_symbols {
            if let Some(rec) = snapshot.index().symbol_info(gid) {
                let mp = snapshot
                    .source(rec.location.file)
                    .map(|s| s.logical_path.clone())
                    .unwrap_or_else(|| rec.id.module_path.clone());
                group_containers.insert((mp, rec.container.clone()));
            }
        }
        Self {
            kind: target.record.id.kind,
            old_name: target.record.name.clone(),
            decl_module_path,
            decl_file: target.record.location.file,
            decl_sel_span: target.record.location.selection_span,
            group_containers,
        }
    }

    fn matches_module(&self, logical_path: &str) -> bool {
        self.decl_module_path == logical_path
            || self.decl_module_path.replace('.', "/") == logical_path.replace('.', "/")
    }

    fn matches_container(&self, logical_path: &str, container: &str) -> bool {
        let norm = logical_path.replace('.', "/");
        self.group_containers.iter().any(|(mp, c)| {
            (mp == logical_path || mp.replace('.', "/") == norm)
                && c.as_deref() == Some(container)
        })
    }
}

fn is_formal_clause_or_builtin(ident: &str) -> bool {
    matches!(
        ident,
        "requires"
            | "ensures"
            | "ensures_cancel"
            | "invariant"
            | "decreases"
            | "no_trap"
            | "no_alloc"
            | "no_oom"
            | "stable"
            | "reason"
            | "ghost"
            | "let"
            | "var"
            | "after"
            | "body"
            | "cleanup"
            | "all"
            | "satisfies"
            | "proof"
            | "spec"
            | "inv"
            | "model"
            | "lemma"
            | "law"
            | "protocol"
            | "axiom"
            | "assume"
            | "forall"
            | "exists"
            | "old"
            | "final"
            | "contribution"
            | "result"
            | "self"
            | "true"
            | "false"
            | "if"
            | "else"
            | "by"
            | "refl"
            | "smt"
            | "induct"
            | "cases"
            | "rw"
            | "apply"
            | "use_ih"
            | "have"
            | "calc"
            | "consume"
            | "assert"
            | "len"
            | "abs"
            | "min"
            | "max"
            | "sum"
            | "count"
    )
}

fn collect_formal_binders(toks: &[Tok<'_>]) -> BTreeSet<String> {
    let mut binders = BTreeSet::new();
    let mut i = 0usize;
    while i < toks.len() {
        if toks[i].kind == TokenKind::Identifier {
            match toks[i].text {
                "forall" | "exists" => {
                    if let Some(next) = toks.get(i + 1)
                        && next.kind == TokenKind::Identifier
                    {
                        binders.insert(next.text.to_owned());
                    }
                }
                "ghost" => {
                    if let Some(kw) = toks.get(i + 1)
                        && kw.kind == TokenKind::Identifier
                        && matches!(kw.text, "let" | "var")
                        && let Some(name) = toks.get(i + 2)
                        && name.kind == TokenKind::Identifier
                    {
                        binders.insert(name.text.to_owned());
                    }
                }
                "have" => {
                    if let Some(name) = toks.get(i + 1)
                        && name.kind == TokenKind::Identifier
                    {
                        binders.insert(name.text.to_owned());
                    }
                }
                "model" | "lemma" | "law" | "protocol" | "axiom" => {
                    // Collect header parameter names `(p1: T1, p2: T2)`.
                    let mut j = i + 1;
                    while j < toks.len()
                        && toks[j].kind != TokenKind::Symbol(Symbol::LParen)
                        && toks[j].kind != TokenKind::Symbol(Symbol::LBrace)
                    {
                        j += 1;
                    }
                    if j < toks.len() && toks[j].kind == TokenKind::Symbol(Symbol::LParen) {
                        let mut depth = 0usize;
                        j += 1;
                        while j < toks.len() {
                            match toks[j].kind {
                                TokenKind::Symbol(Symbol::LParen) => depth += 1,
                                TokenKind::Symbol(Symbol::RParen) => {
                                    if depth == 0 {
                                        break;
                                    }
                                    depth -= 1;
                                }
                                TokenKind::Identifier
                                    if depth == 0
                                        && toks
                                            .get(j + 1)
                                            .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon)) =>
                                {
                                    binders.insert(toks[j].text.to_owned());
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        // Lambda parameter list `(x, y) => ...` or `|x, y| ...`
        if toks[i].kind == TokenKind::Symbol(Symbol::FatArrow) && i > 0 {
            if toks[i - 1].kind == TokenKind::Identifier {
                binders.insert(toks[i - 1].text.to_owned());
            } else if toks[i - 1].kind == TokenKind::Symbol(Symbol::RParen) {
                let mut j = i - 1;
                while j > 0 && toks[j].kind != TokenKind::Symbol(Symbol::LParen) {
                    if toks[j].kind == TokenKind::Identifier {
                        binders.insert(toks[j].text.to_owned());
                    }
                    j -= 1;
                }
            }
        }
        i += 1;
    }
    binders
}

/// Resolves a dotted target/callee path (`a`, `a.b`, or `a.b.c`) inside `mod_ctx`
/// against `target`, returning the matching token spans (if any).
#[allow(clippy::too_many_arguments)]
fn match_dotted_path(
    segs: &[&Tok<'_>],
    mod_ctx: &ModuleContext<'_>,
    target: &TargetInfo,
    enclosing_type: Option<&str>,
    strict_for_rename: bool,
    out: &mut Vec<Span>,
) -> Result<(), RenameRejectReason> {
    let same_mod = target.matches_module(mod_ctx.logical_path);
    match segs {
        [s0] => {
            if !same_mod || s0.text != target.old_name {
                return Ok(());
            }
            match target.kind {
                SymbolKind::Function
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::TypeAlias
                | SymbolKind::Const => {
                    out.push(s0.span);
                }
                SymbolKind::Method => {
                    if let Some(enc) = enclosing_type {
                        if target.matches_container(mod_ctx.logical_path, enc) {
                            out.push(s0.span);
                        }
                    } else if let Some(containers) = mod_ctx.method_containers.get(s0.text) {
                        let matching: Vec<&String> = containers
                            .iter()
                            .filter(|c| target.matches_container(mod_ctx.logical_path, c))
                            .collect();
                        if !matching.is_empty() {
                            if containers.len() > matching.len() && strict_for_rename {
                                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                                    "formal target `{}` is ambiguous across multiple types in module `{}`",
                                    s0.text, mod_ctx.logical_path
                                )));
                            }
                            out.push(s0.span);
                        }
                    }
                }
                _ => {}
            }
        }
        [s0, s1] => {
            // Case 1: `Type.method` within `mod_ctx`
            if mod_ctx.declared_types.contains(s0.text) {
                if same_mod
                    && matches!(
                        target.kind,
                        SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait | SymbolKind::TypeAlias
                    )
                    && s0.text == target.old_name
                {
                    out.push(s0.span);
                }
                if target.kind == SymbolKind::Method
                    && s1.text == target.old_name
                    && target.matches_container(mod_ctx.logical_path, s0.text)
                {
                    out.push(s1.span);
                }
            }
            // Case 2: `import_alias.item` referencing `target.decl_module_path`
            if mod_ctx.alias_targets_module(s0.text, &target.decl_module_path) {
                if target.kind == SymbolKind::Import
                    && target.matches_module(mod_ctx.logical_path)
                    && s0.text == target.old_name
                {
                    out.push(s0.span);
                }
                if matches!(
                    target.kind,
                    SymbolKind::Function
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Trait
                        | SymbolKind::TypeAlias
                        | SymbolKind::Const
                ) && s1.text == target.old_name
                {
                    out.push(s1.span);
                }
            }
        }
        [s0, s1, s2] => {
            if mod_ctx.alias_targets_module(s0.text, &target.decl_module_path) {
                if target.kind == SymbolKind::Import
                    && target.matches_module(mod_ctx.logical_path)
                    && s0.text == target.old_name
                {
                    out.push(s0.span);
                }
                if matches!(
                    target.kind,
                    SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait | SymbolKind::TypeAlias
                ) && s1.text == target.old_name
                {
                    out.push(s1.span);
                }
                if target.kind == SymbolKind::Method
                    && s2.text == target.old_name
                    && target.matches_container(&target.decl_module_path, s1.text)
                {
                    out.push(s2.span);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Scans a single formal item (`#spec`, `#inv`, `#proof`, `#lemma`, `#law`, `#model`,
/// `#protocol`, `#axiom`) for semantically resolved occurrences of `target`.
#[allow(clippy::too_many_arguments)]
fn scan_formal_item(
    file_path: &Path,
    file_id: FileId,
    is_sidecar: bool,
    file_text: &str,
    fi: &FormalItem,
    mod_ctx: &ModuleContext<'_>,
    enclosing_type: Option<&str>,
    target: &TargetInfo,
    strict_for_rename: bool,
    out: &mut Vec<FormalOccurrence>,
) -> Result<(), RenameRejectReason> {
    let decl = match parse_formal_item(fi) {
        Ok(d) => d,
        Err(e) => {
            if strict_for_rename {
                return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                    "formal declaration in `{}` has syntax errors and cannot be safely updated: {}",
                    file_path.display(),
                    e.message
                )));
            }
            return Ok(());
        }
    };
    let Some(slice) = file_text.get(fi.span.start..fi.span.end) else {
        return Ok(());
    };
    let toks = lex_non_trivia(file_id, fi.span.start, slice);
    if toks.is_empty() {
        return Ok(());
    }

    let mut matched_spans: Vec<Span> = Vec::new();
    let mut header_end = 0usize;

    // 1. Parse and match target header for `#spec`, `#inv`, `#proof`.
    let mut spec_fn: Option<(&Function, Option<&str>)> = None;
    let mut inv_type: Option<String> = None;
    let is_targeted_decl = matches!(
        decl,
        FormalDecl::Spec(_) | FormalDecl::Inv(_) | FormalDecl::Proof(_)
    );
    if is_targeted_decl {
        let mut idx = 0usize;
        if toks.get(idx).is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Hash)) {
            idx += 1;
        }
        if toks.get(idx).is_some_and(|t| t.kind == TokenKind::Identifier) {
            idx += 1; // directive keyword: spec / inv / proof
        }
        if toks
            .get(idx)
            .is_some_and(|t| t.kind == TokenKind::Identifier && t.text == "assume")
        {
            idx += 1;
        }
        let mut target_segs: Vec<&Tok<'_>> = Vec::new();
        while idx < toks.len() && toks[idx].kind != TokenKind::Symbol(Symbol::LBrace) {
            if toks[idx].kind == TokenKind::Identifier {
                target_segs.push(&toks[idx]);
            }
            idx += 1;
        }
        header_end = idx;
        if !target_segs.is_empty() {
            match_dotted_path(
                &target_segs,
                mod_ctx,
                target,
                enclosing_type,
                strict_for_rename,
                &mut matched_spans,
            )?;
            // Determine target function or struct type for param/field resolution inside body.
            match &decl {
                FormalDecl::Spec(_) | FormalDecl::Proof(_) => match target_segs.as_slice() {
                    [s0] => {
                        if let Some(enc) = enclosing_type {
                            if let Some(f) = mod_ctx.methods.get(&(enc.to_owned(), s0.text.to_owned()))
                            {
                                spec_fn = Some((f, Some(enc)));
                            }
                        } else if let Some(f) = mod_ctx.functions.get(s0.text) {
                            spec_fn = Some((f, None));
                        } else if let Some(cs) = mod_ctx.method_containers.get(s0.text)
                            && cs.len() == 1
                            && let Some(f) = mod_ctx.methods.get(&(cs[0].clone(), s0.text.to_owned()))
                        {
                            spec_fn = Some((f, Some(cs[0].as_str())));
                        }
                    }
                    [s0, s1] => {
                        if let Some(f) = mod_ctx.methods.get(&(s0.text.to_owned(), s1.text.to_owned()))
                        {
                            spec_fn = Some((f, Some(s0.text)));
                        }
                    }
                    _ => {}
                },
                FormalDecl::Inv(_) => {
                    if let [s0] = target_segs.as_slice() {
                        inv_type = Some(s0.text.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    // Build variable-type map in scope for field/method receiver resolution.
    let mut var_types: BTreeMap<String, String> = BTreeMap::new();
    let mut active_spec_params: BTreeSet<String> = BTreeSet::new();
    let mut target_param_matches_this_spec = false;
    if let Some((f, f_container)) = spec_fn {
        if let Some(c) = f_container {
            var_types.insert("self".to_owned(), c.to_owned());
        }
        if let Some(ret_ty) = f.return_type.as_ref().and_then(type_ref_head_name) {
            var_types.insert("result".to_owned(), ret_ty);
        }
        for p in &f.params {
            active_spec_params.insert(p.name.clone());
            if let Some(tn) = type_ref_head_name(&p.ty) {
                var_types.insert(p.name.clone(), tn);
            }
            if target.kind == SymbolKind::Param
                && target.decl_file == mod_ctx.file_id
                && p.name == target.old_name
                && p.span.start <= target.decl_sel_span.start
                && target.decl_sel_span.end <= p.span.end
            {
                target_param_matches_this_spec = true;
            }
        }
    }
    if let Some(ref ty_name) = inv_type {
        var_types.insert("self".to_owned(), ty_name.clone());
    } else if let Some(enc) = enclosing_type {
        var_types.entry("self".to_owned()).or_insert_with(|| enc.to_owned());
    }

    // Collect formal binders to prevent renaming shadowed variables.
    let binders = collect_formal_binders(&toks);

    // 2. Scan body tokens (and non-targeted headers like `#lemma`/`#model` types).
    let body_start = if is_targeted_decl { header_end } else { 0 };
    let mut i = body_start;
    while i < toks.len() {
        let tok = &toks[i];

        // `after [body|cleanup|all] <dotted_path> (`
        if tok.kind == TokenKind::Identifier && tok.text == "after" {
            let mut j = i + 1;
            if toks
                .get(j)
                .is_some_and(|t| t.kind == TokenKind::Identifier && matches!(t.text, "body" | "cleanup" | "all"))
            {
                j += 1;
            }
            let mut segs: Vec<&Tok<'_>> = Vec::new();
            while j < toks.len() {
                if toks[j].kind == TokenKind::Identifier {
                    segs.push(&toks[j]);
                    j += 1;
                    if toks.get(j).is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Dot)) {
                        j += 1;
                        continue;
                    }
                }
                break;
            }
            if !segs.is_empty() {
                match_dotted_path(
                    &segs,
                    mod_ctx,
                    target,
                    enclosing_type,
                    strict_for_rename,
                    &mut matched_spans,
                )?;
                i = j;
                continue;
            }
        }

        // `satisfies <dotted_path> :`
        if tok.kind == TokenKind::Identifier && tok.text == "satisfies" {
            let mut j = i + 1;
            let mut segs: Vec<&Tok<'_>> = Vec::new();
            while j < toks.len() {
                if toks[j].kind == TokenKind::Identifier {
                    segs.push(&toks[j]);
                    j += 1;
                    if toks.get(j).is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Dot)) {
                        j += 1;
                        continue;
                    }
                }
                break;
            }
            if !segs.is_empty() {
                match_dotted_path(
                    &segs,
                    mod_ctx,
                    target,
                    enclosing_type,
                    strict_for_rename,
                    &mut matched_spans,
                )?;
                i = j;
                continue;
            }
        }

        if tok.kind != TokenKind::Identifier || tok.text != target.old_name {
            i += 1;
            continue;
        }

        let prev = i.checked_sub(1).and_then(|k| toks.get(k));
        let next = toks.get(i + 1);
        let prev_is_dot = prev.is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Dot));
        let next_is_lparen = next.is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LParen));
        let next_is_colon = next.is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon));
        let prev_is_type_intro = prev.is_some_and(|t| {
            matches!(
                t.kind,
                TokenKind::Symbol(Symbol::Colon | Symbol::Arrow)
            )
        });

        match target.kind {
            SymbolKind::Function => {
                if next_is_lparen && !is_formal_clause_or_builtin(tok.text) {
                    if prev_is_dot {
                        if let Some(qual) = i.checked_sub(2).and_then(|k| toks.get(k))
                            && qual.kind == TokenKind::Identifier
                            && mod_ctx.alias_targets_module(qual.text, &target.decl_module_path)
                        {
                            matched_spans.push(tok.span);
                        }
                    } else if target.matches_module(mod_ctx.logical_path)
                        && !binders.contains(tok.text)
                        && !active_spec_params.contains(tok.text)
                    {
                        matched_spans.push(tok.span);
                    }
                }
            }
            SymbolKind::Method => {
                if next_is_lparen && !is_formal_clause_or_builtin(tok.text) {
                    if prev_is_dot {
                        if let Some(recv) = i.checked_sub(2).and_then(|k| toks.get(k))
                            && recv.kind == TokenKind::Identifier
                        {
                            if mod_ctx.declared_types.contains(recv.text) {
                                if target.matches_container(mod_ctx.logical_path, recv.text) {
                                    matched_spans.push(tok.span);
                                }
                            } else if let Some(recv_ty) = var_types.get(recv.text) {
                                if target.matches_container(mod_ctx.logical_path, recv_ty) {
                                    matched_spans.push(tok.span);
                                }
                            } else if strict_for_rename {
                                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                                    "cannot prove receiver type for `{}.{}` in formal declaration of `{}`",
                                    recv.text,
                                    tok.text,
                                    file_path.display()
                                )));
                            }
                        } else if strict_for_rename {
                            return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                                "cannot prove receiver type for `.{}` in formal declaration of `{}`",
                                tok.text,
                                file_path.display()
                            )));
                        }
                    } else if let Some(enc) = enclosing_type
                        && target.matches_container(mod_ctx.logical_path, enc)
                        && !binders.contains(tok.text)
                    {
                        matched_spans.push(tok.span);
                    }
                }
            }
            SymbolKind::Field => {
                if !next_is_lparen {
                    if prev_is_dot {
                        if let Some(base) = i.checked_sub(2).and_then(|k| toks.get(k))
                            && base.kind == TokenKind::Identifier
                        {
                            if let Some(base_ty) = var_types.get(base.text) {
                                if target.matches_container(mod_ctx.logical_path, base_ty) {
                                    matched_spans.push(tok.span);
                                }
                            } else if strict_for_rename {
                                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                                    "cannot prove base type for `{}.{}` in formal declaration of `{}`",
                                    base.text,
                                    tok.text,
                                    file_path.display()
                                )));
                            }
                        } else if strict_for_rename {
                            return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                                "cannot prove base type for `.{}` in formal declaration of `{}`",
                                tok.text,
                                file_path.display()
                            )));
                        }
                    } else if let Some(ref ty_name) = inv_type
                        && target.matches_container(mod_ctx.logical_path, ty_name)
                        && !binders.contains(tok.text)
                        && !is_formal_clause_or_builtin(tok.text)
                    {
                        matched_spans.push(tok.span);
                    }
                }
            }
            SymbolKind::Param => {
                if target_param_matches_this_spec
                    && !prev_is_dot
                    && !next_is_colon
                    && !binders.contains(tok.text)
                    && !is_formal_clause_or_builtin(tok.text)
                {
                    matched_spans.push(tok.span);
                }
            }
            SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait | SymbolKind::TypeAlias => {
                if prev_is_type_intro && target.matches_module(mod_ctx.logical_path) {
                    matched_spans.push(tok.span);
                } else if prev_is_dot
                    && let Some(qual) = i.checked_sub(2).and_then(|k| toks.get(k))
                    && qual.kind == TokenKind::Identifier
                    && mod_ctx.alias_targets_module(qual.text, &target.decl_module_path)
                {
                    matched_spans.push(tok.span);
                }
            }
            SymbolKind::Import => {
                if target.matches_module(mod_ctx.logical_path)
                    && !prev_is_dot
                    && next.is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Dot))
                {
                    matched_spans.push(tok.span);
                }
            }
            _ => {}
        }

        i += 1;
    }

    for span in matched_spans {
        out.push(FormalOccurrence {
            path: file_path.to_path_buf(),
            file: file_id,
            span,
            is_sidecar,
        });
    }
    Ok(())
}

fn collect_block_formal_stmts<'a>(block: &'a Block, out: &mut Vec<&'a FormalStmt>) {
    for stmt in &block.statements {
        collect_stmt_formal_stmts(stmt, out);
    }
    if let Some(tail) = &block.tail {
        collect_expr_formal_stmts(tail, out);
    }
}

fn collect_stmt_formal_stmts<'a>(stmt: &'a Stmt, out: &mut Vec<&'a FormalStmt>) {
    match &stmt.kind {
        StmtKind::Meta(MetaStatement::Formal(fs)) => out.push(fs),
        StmtKind::Defer(b) => collect_block_formal_stmts(b, out),
        StmtKind::Binding { value, .. }
        | StmtKind::Discard(value)
        | StmtKind::Expression { expr: value, .. } => collect_expr_formal_stmts(value, out),
        StmtKind::Assign { target, value, .. }
        | StmtKind::CoalesceAssign { target, value }
        | StmtKind::XorAssign { target, value } => {
            collect_expr_formal_stmts(target, out);
            collect_expr_formal_stmts(value, out);
        }
        StmtKind::Empty | StmtKind::Meta(_) => {}
    }
}

fn collect_cond_formal_stmts<'a>(cond: &'a ast::Condition, out: &mut Vec<&'a FormalStmt>) {
    match cond {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_expr_formal_stmts(e, out)
        }
    }
}

fn collect_expr_formal_stmts<'a>(expr: &'a Expr, out: &mut Vec<&'a FormalStmt>) {
    match &expr.kind {
        ExprKind::Block { block: b, .. }
        | ExprKind::Unsafe(b)
        | ExprKind::Merge { body: b, .. }
        | ExprKind::SyncBlock { block: b }
        | ExprKind::SerialBlock { body: b, .. }
        | ExprKind::Loop { body: b, .. } => {
            collect_block_formal_stmts(b, out);
        }
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_formal_stmts(condition, out);
            collect_block_formal_stmts(then_body, out);
            if let Some(eb) = else_body {
                collect_expr_formal_stmts(eb, out);
            }
        }
        ExprKind::While {
            condition, body, ..
        } => {
            collect_cond_formal_stmts(condition, out);
            collect_block_formal_stmts(body, out);
        }
        ExprKind::For { iterable, body, .. } => {
            collect_expr_formal_stmts(iterable, out);
            collect_block_formal_stmts(body, out);
        }
        ExprKind::Match { value, arms } => {
            collect_expr_formal_stmts(value, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_formal_stmts(g, out);
                }
                collect_expr_formal_stmts(&arm.body, out);
            }
        }
        ExprKind::Closure { body, .. } => collect_expr_formal_stmts(body, out),
        ExprKind::Go { body, .. } => match body {
            ast::GoBody::Expr(e) => collect_expr_formal_stmts(e, out),
            ast::GoBody::Block(b) => collect_block_formal_stmts(b, out),
        },
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_fn_body_formal_stmts(
    file_path: &Path,
    file_id: FileId,
    file_text: &str,
    f: &Function,
    mod_ctx: &ModuleContext<'_>,
    target: &TargetInfo,
    out: &mut Vec<FormalOccurrence>,
) {
    let mut stmts = Vec::new();
    match &f.body {
        FunctionBody::Block(b) => collect_block_formal_stmts(b, &mut stmts),
        FunctionBody::Expression(e) => collect_expr_formal_stmts(e, &mut stmts),
        FunctionBody::Declaration => return,
    }
    if stmts.is_empty() {
        return;
    }
    let fn_owns_target = matches!(target.kind, SymbolKind::Local | SymbolKind::Param)
        && target.decl_file == file_id
        && f.span.start <= target.decl_sel_span.start
        && target.decl_sel_span.end <= f.span.end;
    for fs in stmts {
        let Some(slice) = file_text.get(fs.span.start..fs.span.end) else {
            continue;
        };
        let toks = lex_non_trivia(file_id, fs.span.start, slice);
        let binders = collect_formal_binders(&toks);
        for (i, tok) in toks.iter().enumerate() {
            if tok.kind != TokenKind::Identifier || tok.text != target.old_name {
                continue;
            }
            let prev_is_dot = i
                .checked_sub(1)
                .and_then(|k| toks.get(k))
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Dot));
            let next_is_lparen = toks
                .get(i + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LParen));
            if fn_owns_target && !prev_is_dot && !binders.contains(tok.text) {
                out.push(FormalOccurrence {
                    path: file_path.to_path_buf(),
                    file: file_id,
                    span: tok.span,
                    is_sidecar: false,
                });
            } else if target.kind == SymbolKind::Function && next_is_lparen {
                if prev_is_dot {
                    if let Some(qual) = i.checked_sub(2).and_then(|k| toks.get(k))
                        && qual.kind == TokenKind::Identifier
                        && mod_ctx.alias_targets_module(qual.text, &target.decl_module_path)
                    {
                        out.push(FormalOccurrence {
                            path: file_path.to_path_buf(),
                            file: file_id,
                            span: tok.span,
                            is_sidecar: false,
                        });
                    }
                } else if target.matches_module(mod_ctx.logical_path)
                    && !binders.contains(tok.text)
                {
                    out.push(FormalOccurrence {
                        path: file_path.to_path_buf(),
                        file: file_id,
                        span: tok.span,
                        is_sidecar: false,
                    });
                }
            }
        }
    }
}

/// Discovers all semantically resolved occurrences of `target` in formal contracts
/// across every non-std `.zil` module (inline `#spec`/`#inv`/`#proof`/`#lemma`/etc.
/// and function-body `#assert`/`#invariant`/`#ghost`) AND companion `.zilp` sidecars
/// (both open editor overlays and unopened on-disk files via `input`).
pub(crate) fn collect_formal_occurrences(
    snapshot: &SemanticQuerySnapshot,
    input: &dyn InputView,
    max_source_bytes: usize,
    target: &ResolvedSymbolTarget,
    strict_for_rename: bool,
) -> Result<Vec<FormalOccurrence>, RenameRejectReason> {
    let info = TargetInfo::from_snapshot(snapshot, target);
    let local_only = matches!(info.kind, SymbolKind::Local | SymbolKind::Param);
    let mut out = Vec::new();

    for src in snapshot.sources.values() {
        if src.origin == SourceOrigin::EmbeddedStd {
            continue;
        }
        if local_only && src.file_id != info.decl_file {
            continue;
        }
        let sidecar_path = input.canonicalize(&src.path.with_extension("zilp"));
        let has_sidecar = input.file_state(&sidecar_path).exists();
        // Fast skip if neither inline `#` formal directive nor companion `.zilp` exists.
        let maybe_inline_formal = src.text.contains('#');
        if !has_sidecar && !maybe_inline_formal {
            continue;
        }

        let unit = SourceUnit::new(
            src.file_id,
            src.module_id,
            src.display_path.clone(),
            src.text.as_ref().to_owned(),
        );
        let parsed = zil_syntax::parse(&unit);
        if !parsed.is_ok() {
            if strict_for_rename && has_sidecar {
                return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                    "module `{}` has syntax errors and cannot safely update formal contracts",
                    src.path.display()
                )));
            }
            continue;
        }
        let mod_ctx = ModuleContext::from_ast(&src.logical_path, src.file_id, &parsed.module);

        // 1. Inline formal items and function-body formal statements in `.zil`.
        if parsed.module.has_formal_or_ghost {
            for item in &parsed.module.items {
                match &item.kind {
                    ItemKind::Meta(meta) => {
                        if let Some(fi) = meta_item_to_formal_item(meta, &src.text) {
                            scan_formal_item(
                                &src.path,
                                src.file_id,
                                false,
                                &src.text,
                                &fi,
                                &mod_ctx,
                                None,
                                &info,
                                strict_for_rename,
                                &mut out,
                            )?;
                        }
                    }
                    ItemKind::Function(f) => {
                        scan_fn_body_formal_stmts(
                            &src.path,
                            src.file_id,
                            &src.text,
                            f,
                            &mod_ctx,
                            &info,
                            &mut out,
                        );
                    }
                    ItemKind::Aggregate(a) => {
                        for m in &a.methods {
                            match &m.kind {
                                ItemKind::Meta(meta) => {
                                    if let Some(fi) = meta_item_to_formal_item(meta, &src.text) {
                                        scan_formal_item(
                                            &src.path,
                                            src.file_id,
                                            false,
                                            &src.text,
                                            &fi,
                                            &mod_ctx,
                                            Some(&a.name),
                                            &info,
                                            strict_for_rename,
                                            &mut out,
                                        )?;
                                    }
                                }
                                ItemKind::Function(f) => {
                                    scan_fn_body_formal_stmts(
                                        &src.path,
                                        src.file_id,
                                        &src.text,
                                        f,
                                        &mod_ctx,
                                        &info,
                                        &mut out,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    ItemKind::Trait(t) => {
                        for m in &t.members {
                            if let ItemKind::Meta(meta) = &m.kind
                                && let Some(fi) = meta_item_to_formal_item(meta, &src.text)
                            {
                                scan_formal_item(
                                    &src.path,
                                    src.file_id,
                                    false,
                                    &src.text,
                                    &fi,
                                    &mod_ctx,
                                    Some(&t.name),
                                    &info,
                                    strict_for_rename,
                                    &mut out,
                                )?;
                            }
                        }
                    }
                    ItemKind::Impl(imp) => {
                        let enc = type_ref_head_name(&imp.target);
                        for m in &imp.members {
                            match &m.kind {
                                ItemKind::Meta(meta) => {
                                    if let Some(fi) = meta_item_to_formal_item(meta, &src.text) {
                                        scan_formal_item(
                                            &src.path,
                                            src.file_id,
                                            false,
                                            &src.text,
                                            &fi,
                                            &mod_ctx,
                                            enc.as_deref(),
                                            &info,
                                            strict_for_rename,
                                            &mut out,
                                        )?;
                                    }
                                }
                                ItemKind::Function(f) => {
                                    scan_fn_body_formal_stmts(
                                        &src.path,
                                        src.file_id,
                                        &src.text,
                                        f,
                                        &mod_ctx,
                                        &info,
                                        &mut out,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // 2. Companion `.zilp` sidecar (open overlay OR unopened disk file).
        if has_sidecar && info.kind != SymbolKind::Local {
            let sidecar_src = match input.read_file(&sidecar_path, max_source_bytes) {
                Ok(s) => s,
                Err(err) => {
                    if strict_for_rename {
                        return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                            "cannot read companion proof file `{}`: {err:?}",
                            sidecar_path.display()
                        )));
                    }
                    continue;
                }
            };
            let sidecar_fid = FileId(0);
            let sidecar_unit = SourceUnit::new(
                sidecar_fid,
                src.module_id,
                sidecar_path.display().to_string(),
                sidecar_src.text.as_ref().to_owned(),
            );
            let items = match parse_zilp_source(&sidecar_unit) {
                Ok(items) => items,
                Err(diags) => {
                    if strict_for_rename {
                        let msg = diags
                            .first()
                            .map(|d| d.message.clone())
                            .unwrap_or_else(|| "invalid `.zilp` syntax".into());
                        return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                            "companion proof file `{}` cannot be safely parsed: {msg}",
                            sidecar_path.display()
                        )));
                    }
                    continue;
                }
            };
            for fi in &items {
                scan_formal_item(
                    &sidecar_path,
                    sidecar_fid,
                    true,
                    &sidecar_src.text,
                    fi,
                    &mod_ctx,
                    None,
                    &info,
                    strict_for_rename,
                    &mut out,
                )?;
            }
        }
    }

    Ok(out)
}

/// Collects all inline formal item/statement byte spans in every non-std `.zil`
/// file of `snapshot` (used by `verify_rename_plan` to separate stripped formal
/// contract edits from `SemanticIndex`-tracked runtime edits).
pub(crate) fn collect_inline_formal_spans(
    snapshot: &SemanticQuerySnapshot,
) -> BTreeMap<PathBuf, Vec<Span>> {
    let mut by_path: BTreeMap<PathBuf, Vec<Span>> = BTreeMap::new();
    for src in snapshot.sources.values() {
        if src.origin == SourceOrigin::EmbeddedStd || !src.text.contains('#') {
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
        for item in &parsed.module.items {
            match &item.kind {
                ItemKind::Meta(
                    MetaItem::Formal(_) | MetaItem::Spec { .. } | MetaItem::Proof { .. },
                ) => spans.push(item.span),
                ItemKind::Function(f) => {
                    let mut stmts = Vec::new();
                    match &f.body {
                        FunctionBody::Block(b) => collect_block_formal_stmts(b, &mut stmts),
                        FunctionBody::Expression(e) => collect_expr_formal_stmts(e, &mut stmts),
                        FunctionBody::Declaration => {}
                    }
                    spans.extend(stmts.into_iter().map(|s| s.span));
                }
                ItemKind::Aggregate(a) => {
                    for m in &a.methods {
                        match &m.kind {
                            ItemKind::Meta(
                                MetaItem::Formal(_)
                                | MetaItem::Spec { .. }
                                | MetaItem::Proof { .. },
                            ) => spans.push(m.span),
                            ItemKind::Function(f) => {
                                let mut stmts = Vec::new();
                                match &f.body {
                                    FunctionBody::Block(b) => {
                                        collect_block_formal_stmts(b, &mut stmts)
                                    }
                                    FunctionBody::Expression(e) => {
                                        collect_expr_formal_stmts(e, &mut stmts)
                                    }
                                    FunctionBody::Declaration => {}
                                }
                                spans.extend(stmts.into_iter().map(|s| s.span));
                            }
                            _ => {}
                        }
                    }
                }
                ItemKind::Trait(t) => {
                    for m in &t.members {
                        if let ItemKind::Meta(
                            MetaItem::Formal(_) | MetaItem::Spec { .. } | MetaItem::Proof { .. },
                        ) = &m.kind
                        {
                            spans.push(m.span);
                        }
                    }
                }
                ItemKind::Impl(imp) => {
                    for m in &imp.members {
                        match &m.kind {
                            ItemKind::Meta(
                                MetaItem::Formal(_)
                                | MetaItem::Spec { .. }
                                | MetaItem::Proof { .. },
                            ) => spans.push(m.span),
                            ItemKind::Function(f) => {
                                let mut stmts = Vec::new();
                                match &f.body {
                                    FunctionBody::Block(b) => {
                                        collect_block_formal_stmts(b, &mut stmts)
                                    }
                                    FunctionBody::Expression(e) => {
                                        collect_expr_formal_stmts(e, &mut stmts)
                                    }
                                    FunctionBody::Declaration => {}
                                }
                                spans.extend(stmts.into_iter().map(|s| s.span));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if !spans.is_empty() {
            by_path.insert(normalize_input_path(&src.path), spans);
        }
    }
    by_path
}

fn verify_target_declared(
    mod_ctx: &ModuleContext<'_>,
    all_mods: &BTreeMap<String, BTreeSet<String>>,
    target: &[String],
    origin: &Path,
) -> Result<(), RenameRejectReason> {
    if target.is_empty() {
        return Ok(());
    }
    let key = target.join(".");
    if mod_ctx.declared_items.contains(&key)
        || (target.len() == 1 && mod_ctx.declared_items.contains(&target[0]))
    {
        return Ok(());
    }
    if target.len() >= 2
        && let Some(cands) = mod_ctx.imports.get(&target[0])
    {
        let tail = target[1..].join(".");
        for c in cands {
            let norm = c.replace('.', "/");
            if all_mods
                .get(&norm)
                .is_some_and(|items| items.contains(&tail) || items.contains(&target[1]))
            {
                return Ok(());
            }
        }
    }
    Err(RenameRejectReason::PostEditVerificationFailed(format!(
        "formal contract target `{key}` in `{}` does not match any declared item after rename",
        origin.display()
    )))
}

/// Verifies every inline formal declaration and companion `.zilp` sidecar in the
/// post-rename overlay:
/// - All `.zilp` sidecars parse cleanly via `parse_zilp_source`.
/// - All inline and sidecar formal items parse cleanly via `parse_formal_item`.
/// - Every `#spec`, `#inv`, and `#proof` target resolves to a declared item after rename.
/// - When built with `feature = "formal"`, `zil_prove::lower_spec_module_with_source`
///   succeeds with zero errors on every module that has inline or sidecar specs.
pub(crate) fn verify_patched_formal_contracts(
    new_snap: &SemanticQuerySnapshot,
    overlay: &dyn InputView,
    max_source_bytes: usize,
) -> Result<(), RenameRejectReason> {
    let mut parsed_modules: Vec<(&crate::SourceIdentity, Module)> = Vec::new();
    let mut all_declared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for src in new_snap.sources.values() {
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
        if !parsed.is_ok() {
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
        let ctx = ModuleContext::from_ast(&src.logical_path, src.file_id, &parsed.module);
        all_declared.insert(src.logical_path.replace('.', "/"), ctx.declared_items);
        parsed_modules.push((src, parsed.module));
    }

    for (src, ast_mod) in &parsed_modules {
        let sidecar_path = overlay.canonicalize(&src.path.with_extension("zilp"));
        let has_sidecar = overlay.file_state(&sidecar_path).exists();
        if !ast_mod.has_formal_or_ghost && !has_sidecar {
            continue;
        }
        let mod_ctx = ModuleContext::from_ast(&src.logical_path, src.file_id, ast_mod);

        // Verify all inline formal items.
        let mut inline_items: Vec<FormalItem> = Vec::new();
        for item in &ast_mod.items {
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
            match parse_formal_item(fi) {
                Ok(FormalDecl::Spec(sp)) => {
                    verify_target_declared(&mod_ctx, &all_declared, &sp.target, &src.path)?;
                }
                Ok(FormalDecl::Inv(iv)) => {
                    verify_target_declared(&mod_ctx, &all_declared, &iv.target, &src.path)?;
                }
                Ok(FormalDecl::Proof(pf)) => {
                    verify_target_declared(&mod_ctx, &all_declared, &pf.target, &src.path)?;
                }
                Ok(_) => {}
                Err(e) => {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "inline formal declaration in `{}` failed to parse after rename: {}",
                        src.path.display(),
                        e.message
                    )));
                }
            }
        }

        // Verify companion `.zilp` sidecar if present.
        let mut sidecar_items: Vec<FormalItem> = Vec::new();
        if has_sidecar {
            let sidecar_src = overlay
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
            sidecar_items = parse_zilp_source(&sidecar_unit).map_err(|diags| {
                let msg = diags
                    .first()
                    .map(|d| d.message.clone())
                    .unwrap_or_else(|| "invalid `.zilp` syntax".into());
                RenameRejectReason::PostEditVerificationFailed(format!(
                    "patched `{}` failed to parse: {msg}",
                    sidecar_path.display()
                ))
            })?;
            for fi in &sidecar_items {
                match parse_formal_item(fi) {
                    Ok(FormalDecl::Spec(sp)) => {
                        verify_target_declared(&mod_ctx, &all_declared, &sp.target, &sidecar_path)?;
                    }
                    Ok(FormalDecl::Inv(iv)) => {
                        verify_target_declared(&mod_ctx, &all_declared, &iv.target, &sidecar_path)?;
                    }
                    Ok(FormalDecl::Proof(pf)) => {
                        verify_target_declared(&mod_ctx, &all_declared, &pf.target, &sidecar_path)?;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                            "formal declaration in `{}` failed to parse after rename: {}",
                            sidecar_path.display(),
                            e.message
                        )));
                    }
                }
            }
        }

        #[cfg(feature = "formal")]
        {
            let mod_label = if src.logical_path.is_empty() {
                "main"
            } else {
                src.logical_path.as_str()
            };
            if let Err(errs) =
                zil_prove::lower_spec_module_with_source(mod_label, ast_mod, &src.text, &sidecar_items)
            {
                let msg = errs
                    .first()
                    .map(|e| e.message.clone())
                    .unwrap_or_else(|| "formal spec lowering failed".into());
                return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                    "formal contract verification failed for `{}` after rename: {msg}",
                    src.path.display()
                )));
            }
        }
    }

    Ok(())
}
