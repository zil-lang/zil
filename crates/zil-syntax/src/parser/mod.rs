//! Recovery-oriented recursive descent and Pratt parsing. No name/type queries.
mod expr;
mod items;
mod quote;
mod stmt;
mod types;

use crate::ast::*;
use crate::token::{Symbol, Token, TokenKind};
use zil_base::{Diagnostic, Limits, Phase, SourceUnit, Span};

type P<T> = Result<T, ()>;

pub(crate) fn module(
    source: &SourceUnit,
    raw: &[Token],
    limits: &Limits,
) -> (Module, Vec<Diagnostic>, Vec<Diagnostic>, usize, bool) {
    let mut parser = make_parser(source, raw, limits, false, false, false);
    let items = parser.item_list(false);
    (
        Module {
            id: source.module_id,
            items,
            span: source.span(),
            has_formal_or_ghost: parser.has_formal_or_ghost,
        },
        parser.diagnostics,
        parser.warnings,
        parser.nodes,
        parser.type_meta_candidate,
    )
}

/// Opt-in parser entry point that records exact identifier token spans in
/// [`crate::SyntaxNameSpans`] without altering ordinary [`module`] parsing.
///
/// When `recover_incomplete_syntax` is `false`, the parse tree and diagnostics are
/// identical to [`module`]. Only partial semantic snapshot recovery sets it to `true`.
pub(crate) fn module_with_name_spans(
    source: &SourceUnit,
    raw: &[Token],
    limits: &Limits,
    recover_incomplete_syntax: bool,
) -> (
    Module,
    Vec<Diagnostic>,
    Vec<Diagnostic>,
    usize,
    bool,
    crate::SyntaxNameSpans,
) {
    let mut parser = make_parser(source, raw, limits, false, true, recover_incomplete_syntax);
    let items = parser.item_list(false);
    let name_spans = parser.name_spans.take().map(|b| *b).unwrap_or_default();
    (
        Module {
            id: source.module_id,
            items,
            span: source.span(),
            has_formal_or_ghost: parser.has_formal_or_ghost,
        },
        parser.diagnostics,
        parser.warnings,
        parser.nodes,
        parser.type_meta_candidate,
        name_spans,
    )
}

/// Parse with 0.9 legacy forms (`match expr {}`, `FnMut`/`FnOnce`, `-> impl`,
/// newline terminators, `void`, bare `{ x: 1 }`) accepted solely for AST-driven
/// `zil fix` migration (`crate::fix`).
pub(crate) fn module_for_09_migrate(
    source: &SourceUnit,
    raw: &[Token],
    limits: &Limits,
) -> (Module, Vec<Diagnostic>, Vec<Diagnostic>, usize, bool) {
    let mut parser = make_parser(source, raw, limits, true, false, false);
    let items = parser.item_list(false);
    (
        Module {
            id: source.module_id,
            items,
            span: source.span(),
            has_formal_or_ghost: parser.has_formal_or_ghost,
        },
        parser.diagnostics,
        parser.warnings,
        parser.nodes,
        parser.type_meta_candidate,
    )
}

fn make_parser<'a>(
    source: &'a SourceUnit,
    raw: &'a [Token],
    limits: &'a Limits,
    legacy_09_compat: bool,
    collect_name_spans: bool,
    recover_incomplete_syntax: bool,
) -> Parser<'a> {
    let mut tokens = Vec::new();
    for token in raw {
        match token.kind {
            TokenKind::Whitespace | TokenKind::LineComment => {}
            TokenKind::Newline => {
                // In ZIL-0.10, newlines are pure whitespace. Only legacy 0.9
                // migration mode retains logical newlines as terminators.
                if legacy_09_compat {
                    tokens.push(token.clone());
                }
            }
            TokenKind::BlockComment => {
                if legacy_09_compat && let Some(i) = token.text(&source.text).find(['\r', '\n']) {
                    let start = token.span.start + i;
                    tokens.push(Token {
                        kind: TokenKind::Newline,
                        span: Span::new(source.file_id, start, start + 1),
                    });
                }
            }
            _ => tokens.push(token.clone()),
        }
    }
    if tokens.last().is_none_or(|t| t.kind != TokenKind::Eof) {
        tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::new(source.file_id, source.text.len(), source.text.len()),
        });
    }
    Parser {
        source,
        raw,
        tokens,
        pos: 0,
        last: Span::new(source.file_id, 0, 0),
        diagnostics: Vec::new(),
        warnings: Vec::new(),
        soft_newlines: !legacy_09_compat,
        depth: 0,
        nodes: 0,
        limits,
        quote_frames: Vec::new(),
        type_meta_candidate: false,
        type_const_expression: false,
        allow_binding_qq_eq_split: false,
        consumed_binding_qq_eq: false,
        allow_range_infix: true,
        allow_fn_type_with_contract: true,
        in_arm_guard: false,
        legacy_09_compat,
        has_formal_or_ghost: false,
        name_spans: if collect_name_spans {
            Some(Box::default())
        } else {
            None
        },
        recover_incomplete_syntax,
    }
}

struct Parser<'a> {
    source: &'a SourceUnit,
    raw: &'a [Token],
    tokens: Vec<Token>,
    pos: usize,
    last: Span,
    diagnostics: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
    soft_newlines: bool,
    depth: usize,
    nodes: usize,
    limits: &'a Limits,
    quote_frames: Vec<quote::QuoteFrame>,
    type_meta_candidate: bool,
    /// The outermost typed associated-constant RHS stops at a type closer.
    /// Parenthesized/subexpression parsing restores ordinary value operators.
    type_const_expression: bool,
    /// Only true at the outermost type annotation immediately preceding a binding `=`.
    /// Permits splitting `let x:i32??=None;` into `i32??` + `=` while keeping expression `??=` longest-match.
    allow_binding_qq_eq_split: bool,
    consumed_binding_qq_eq: bool,
    /// False only for the top-level start expression inside `[...]` / `?[...]` so
    /// `a[i ?? 0]` and `a[lo..=hi]` share one unified bracket parser.
    allow_range_infix: bool,
    /// False directly in unparenthesized function return position (`fn f() -> fn() -> i32 with trust`)
    /// so trailing `with ...` attaches to the outer declaration; parentheses restore `true`.
    allow_fn_type_with_contract: bool,
    /// True at top level of a `match` guard or `select` candidate so trailing `=>` belongs to
    /// the enclosing arm rather than a pipeline lambda target (`v if v |> pred => ...`).
    in_arm_guard: bool,
    /// Internal-only flag for `zil fix` AST migration from 0.9 surface syntax.
    legacy_09_compat: bool,
    /// Set iff parsing observed any formal directive or contextual `ghost` modifier.
    has_formal_or_ghost: bool,
    /// Opt-in exact identifier token span table for semantic indexing (E7.3).
    /// Boxed so ordinary compilation pays 8 bytes (`None`) instead of inline map storage.
    name_spans: Option<Box<crate::SyntaxNameSpans>>,
    /// True strictly during `PartialWithErrors` semantic snapshot recovery after formal
    /// parsing has already failed; always `false` for ordinary compilation and formal `diagnose`.
    recover_incomplete_syntax: bool,
}

impl Parser<'_> {
    fn peek(&mut self) -> Token {
        if self.soft_newlines {
            self.newlines();
        }
        self.tokens[self.pos].clone()
    }
    fn bump(&mut self) -> Token {
        let token = self.peek();
        if token.kind != TokenKind::Eof {
            self.pos += 1;
        }
        self.last = token.span;
        token
    }
    fn text(&self, token: &Token) -> &str {
        token.text(&self.source.text)
    }
    fn at(&mut self, symbol: Symbol) -> bool {
        self.peek().kind == TokenKind::Symbol(symbol)
    }
    fn at_word(&mut self, word: &str) -> bool {
        let token = self.peek();
        token.kind == TokenKind::Identifier && self.text(&token) == word
    }
    fn eat(&mut self, symbol: Symbol) -> bool {
        if self.at(symbol) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_word(&mut self, word: &str) -> bool {
        if self.at_word(word) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, symbol: Symbol) -> P<Token> {
        if self.at(symbol) {
            Ok(self.bump())
        } else {
            self.fail("E-PARSE-EXPECTED", format!("expected {symbol:?}"))
        }
    }
    fn expect_word(&mut self, word: &str) -> P<Token> {
        if self.at_word(word) {
            Ok(self.bump())
        } else {
            self.fail("E-PARSE-EXPECTED", format!("expected `{word}`"))
        }
    }
    fn ident(&mut self) -> P<String> {
        self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Reference)
    }
    fn ident_kind(&mut self, namespace: QuoteNameNamespace, role: QuoteNameRole) -> P<String> {
        if self.at(Symbol::Dollar) && self.in_quote() {
            self.quote_hole(QuoteHoleKind::Ident { namespace, role })?;
            // This temporary validation AST is discarded by quote(). Its empty
            // field is never a name or authority in the emitted template.
            return Ok(String::new());
        }
        let token = self.peek();
        if token.kind == TokenKind::Identifier && !keyword(self.text(&token)) {
            self.bump();
            Ok(self.text(&token).to_owned())
        } else {
            self.fail("E-PARSE-IDENTIFIER", "expected an identifier")
        }
    }
    fn fail<T>(&mut self, code: &str, message: impl Into<String>) -> P<T> {
        let span = self.peek().span;
        self.diagnostics
            .push(Diagnostic::error(Phase::Parse, code, Some(span), message));
        Err(())
    }
    fn warn(&mut self, code: &str, span: Span, message: impl Into<String>) {
        self.warnings
            .push(Diagnostic::warning(Phase::Parse, code, Some(span), message));
    }
    fn span_from(&self, start: Span) -> Span {
        start.join(self.last)
    }
    fn newlines(&mut self) {
        while self.tokens[self.pos].kind == TokenKind::Newline {
            self.pos += 1;
        }
    }
    fn separators(&mut self) {
        while matches!(
            self.tokens[self.pos].kind,
            TokenKind::Newline | TokenKind::Symbol(Symbol::Semicolon)
        ) {
            if !self.legacy_09_compat
                && self.tokens[self.pos].kind == TokenKind::Symbol(Symbol::Semicolon)
            {
                let span = self.tokens[self.pos].span;
                self.warn(
                    "W-PARSE-REDUNDANT-SEMICOLON",
                    span,
                    "redundant empty semicolon `;`",
                );
            }
            self.pos += 1;
        }
    }
    fn scoped<T>(&mut self, soft: bool, f: impl FnOnce(&mut Self) -> P<T>) -> P<T> {
        let saved = self.soft_newlines;
        let saved_qq = self.allow_binding_qq_eq_split;
        let saved_range = self.allow_range_infix;
        let saved_fn_contract = self.allow_fn_type_with_contract;
        self.soft_newlines = if self.legacy_09_compat { soft } else { true };
        self.allow_binding_qq_eq_split = false;
        self.allow_range_infix = true;
        self.allow_fn_type_with_contract = true;
        let result = f(self);
        self.soft_newlines = saved;
        self.allow_binding_qq_eq_split = saved_qq;
        self.allow_range_infix = saved_range;
        self.allow_fn_type_with_contract = saved_fn_contract;
        result
    }
    fn synthetic_nodes(&mut self, count: usize, span: Span) -> P<()> {
        if count > self.limits.max_nodes.saturating_sub(self.nodes) {
            self.diagnostics.push(Diagnostic::limit(
                Phase::Parse,
                "syntax node limit exceeded",
                Some(span),
            ));
            return Err(());
        }
        self.nodes += count;
        Ok(())
    }
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> P<T>) -> P<T> {
        self.enter_nested()?;
        let result = f(self);
        self.depth -= 1;
        result
    }
    fn enter_nested(&mut self) -> P<()> {
        if self.depth >= self.limits.max_call_depth || self.nodes >= self.limits.max_nodes {
            let span = self.peek().span;
            self.diagnostics.push(Diagnostic::limit(
                Phase::Parse,
                "syntax nesting or node limit exceeded",
                Some(span),
            ));
            return Err(());
        }
        self.depth += 1;
        self.nodes += 1;
        Ok(())
    }
    fn end(&mut self) -> P<()> {
        let kind = self.peek().kind;
        if self.legacy_09_compat {
            match kind {
                TokenKind::Newline | TokenKind::Symbol(Symbol::Semicolon) => {
                    self.bump();
                    Ok(())
                }
                TokenKind::Symbol(Symbol::RBrace) | TokenKind::Eof => Ok(()),
                _ => self.fail(
                    "E-PARSE-TERMINATOR",
                    "expected a semicolon, logical newline, or closing brace after the complete statement",
                ),
            }
        } else if kind == TokenKind::Symbol(Symbol::Semicolon) {
            self.bump();
            Ok(())
        } else {
            self.fail(
                "E-PARSE-TERMINATOR",
                "expected `;` after statement or declaration",
            )
        }
    }
    fn field_end(&mut self) -> P<()> {
        if self.eat(Symbol::Comma) {
            Ok(())
        } else if self.legacy_09_compat {
            self.end()
        } else if self.at(Symbol::RBrace) {
            Ok(())
        } else {
            self.fail(
                "E-PARSE-TERMINATOR",
                "expected `,` or `}` after field or variant",
            )
        }
    }
    fn qualified(&mut self) -> P<Vec<String>> {
        self.qualified_kind(QuoteNameNamespace::Value)
    }
    fn qualified_kind(&mut self, namespace: QuoteNameNamespace) -> P<Vec<String>> {
        let mut path = vec![self.ident_kind(namespace, QuoteNameRole::Reference)?];
        while self.eat(Symbol::Dot) {
            self.newlines();
            path.push(self.ident_kind(namespace, QuoteNameRole::Reference)?);
        }
        Ok(path)
    }
    fn qualified_with_spans(&mut self) -> P<(Vec<String>, Vec<Span>)> {
        self.qualified_kind_with_spans(QuoteNameNamespace::Value)
    }
    fn qualified_kind_with_spans(
        &mut self,
        namespace: QuoteNameNamespace,
    ) -> P<(Vec<String>, Vec<Span>)> {
        let mut path = vec![self.ident_kind(namespace, QuoteNameRole::Reference)?];
        let mut spans = if self.name_spans.is_some() {
            vec![self.last]
        } else {
            Vec::new()
        };
        while self.eat(Symbol::Dot) {
            self.newlines();
            path.push(self.ident_kind(namespace, QuoteNameRole::Reference)?);
            if self.name_spans.is_some() {
                spans.push(self.last);
            }
        }
        Ok((path, spans))
    }
    #[inline]
    fn record_decl_name(&mut self, owner: Span, name: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.decl_names.insert(owner, name);
        }
    }
    #[inline]
    fn decl_name_span(&self, owner: Span) -> Option<Span> {
        self.name_spans
            .as_ref()
            .and_then(|ns| ns.decl_names.get(&owner).copied())
    }
    #[inline]
    fn record_import(&mut self, item_span: Span, path_spans: Vec<Span>, alias_span: Option<Span>) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.import_spans.insert(item_span, (path_spans, alias_span));
        }
    }
    #[inline]
    fn record_type_path(&mut self, ty_span: Span, seg_spans: Vec<Span>) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.type_path_spans.insert(ty_span, seg_spans);
        }
    }
    #[inline]
    fn record_member(
        &mut self,
        expr_span: Span,
        obj_span: Span,
        dot_span: Span,
        member_span: Option<Span>,
    ) {
        if let Some(ns) = self.name_spans.as_mut() {
            if let Some(ms) = member_span {
                ns.member_names.insert(expr_span, ms);
            }
            ns.member_objects.insert(expr_span, obj_span);
            ns.member_dots.insert(expr_span, dot_span);
        }
    }
    #[inline]
    fn record_incomplete_member(&mut self, expr_span: Span, obj_span: Span, dot_span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.member_objects.insert(expr_span, obj_span);
            ns.member_dots.insert(expr_span, dot_span);
            ns.incomplete_members.insert(expr_span);
        }
    }
    pub(super) fn expr_ends_in_incomplete_member(&self, expr: &Expr) -> bool {
        if !self.recover_incomplete_syntax {
            return false;
        }
        let Some(ns) = self.name_spans.as_ref() else {
            return false;
        };
        if ns.incomplete_members.contains(&expr.span) {
            return true;
        }
        match &expr.kind {
            ExprKind::Return(Some(inner))
            | ExprKind::Break {
                value: Some(inner), ..
            }
            | ExprKind::Binary { right: inner, .. } => self.expr_ends_in_incomplete_member(inner),
            _ => false,
        }
    }
    #[inline]
    fn record_call(&mut self, call_span: Span, callee_span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.call_callees.insert(call_span, callee_span);
        }
    }
    #[inline]
    fn record_type_apply(&mut self, expr_span: Span, callee_span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.type_apply_callees.insert(expr_span, callee_span);
        }
    }
    #[inline]
    fn record_record_type(&mut self, expr_span: Span, ty_span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.record_types.insert(expr_span, ty_span);
        }
    }
    #[inline]
    fn record_pattern_path(&mut self, pat_span: Span, seg_spans: Vec<Span>) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.pattern_path_spans.insert(pat_span, seg_spans);
        }
    }
    #[cold]
    #[inline(never)]
    pub(super) fn record_scope_ref(&mut self, path: Vec<String>, spans: Vec<Span>) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.scope_refs.push((path, spans));
        }
    }
    #[cold]
    #[inline(never)]
    pub(super) fn record_single_scope_ref_cold(&mut self, name: &str, span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.scope_refs.push((vec![name.to_owned()], vec![span]));
        }
    }
    #[inline]
    pub(super) fn record_shorthand_pun(&mut self, name_span: Span) {
        if self.name_spans.is_some() {
            self.record_shorthand_pun_cold(name_span);
        }
    }
    #[cold]
    #[inline(never)]
    fn record_shorthand_pun_cold(&mut self, name_span: Span) {
        if let Some(ns) = self.name_spans.as_mut() {
            ns.shorthand_puns.insert(name_span);
        }
    }
    fn recover(&mut self, before: usize, in_block: bool) {
        // Keep a closing brace for its owner; otherwise make progress and stop at
        // a complete separator. Skipped text remains in the lossless token tape.
        let mut depth = 0usize;
        loop {
            let token = self.tokens[self.pos].clone();
            match token.kind {
                TokenKind::Eof => break,
                TokenKind::Symbol(Symbol::RBrace) if depth == 0 && in_block => break,
                TokenKind::Newline | TokenKind::Symbol(Symbol::Semicolon) if depth == 0 => {
                    self.pos += 1;
                    break;
                }
                TokenKind::Symbol(Symbol::LBrace | Symbol::LParen | Symbol::LBracket) => depth += 1,
                TokenKind::Symbol(Symbol::RBrace | Symbol::RParen | Symbol::RBracket) => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
            self.pos += 1;
            if depth == 0
                && self.pos > before
                && item_keyword(self.tokens[self.pos].text(&self.source.text))
            {
                break;
            }
        }
        if self.pos == before
            && self.tokens[self.pos].kind != TokenKind::Eof
            && !(in_block && self.tokens[self.pos].kind == TokenKind::Symbol(Symbol::RBrace))
        {
            self.pos += 1;
        }
    }
    fn literal(&mut self) -> Option<Literal> {
        let token = self.peek();
        let text = self.text(&token).to_owned();
        let value = match token.kind {
            TokenKind::Integer => Literal::Integer(text),
            TokenKind::Float => Literal::Float(text),
            TokenKind::String => Literal::String(text),
            TokenKind::Char => Literal::Char(text),
            TokenKind::ByteChar => Literal::ByteChar(text),
            TokenKind::Identifier if text == "true" => Literal::Bool(true),
            TokenKind::Identifier if text == "false" => Literal::Bool(false),
            _ => return None,
        };
        self.bump();
        Some(value)
    }
}

fn keyword(text: &str) -> bool {
    matches!(
        text,
        "fn" | "let"
            | "var"
            | "return"
            | "yield"
            | "if"
            | "else"
            | "while"
            | "for"
            | "in"
            | "loop"
            | "match"
            | "with"
            | "trust"
            | "unsafe"
            | "break"
            | "continue"
            | "defer"
            | "import"
            | "use"
            | "as"
            | "pub"
            | "extern"
            | "struct"
            | "resource"
            | "package"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "const"
            | "manages"
            | "life"
            | "ref"
            | "mut"
            | "give"
            | "move"
            | "dyn"
            | "where"
            | "contract"
            | "true"
            | "false"
    )
}
fn item_keyword(text: &str) -> bool {
    matches!(
        text,
        "fn" | "pub"
            | "import"
            | "syntax"
            | "trust"
            | "extern"
            | "struct"
            | "resource"
            | "package"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "const"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{FileId, ModuleId, ResultCategory};
    fn parse_text(text: &str) -> crate::ParseResult {
        crate::parse(&SourceUnit::new(FileId(4), ModuleId(1), "test.zil", text))
    }
    fn ok(text: &str) -> Module {
        let result = parse_text(text);
        assert!(
            result.is_ok(),
            "source: {text}\ndiagnostics: {:?}",
            result.diagnostics
        );
        result.module
    }
    fn rejected(text: &str, code: &str) {
        let result = parse_text(text);
        assert!(
            result.diagnostics.iter().any(|d| d.code == code),
            "source: {text}\ndiagnostics: {:?}",
            result.diagnostics
        );
        assert!(!result.is_ok());
        for diagnostic in result.diagnostics {
            assert!(diagnostic.span.is_some());
        }
    }
    #[test]
    fn real_function_body_and_pratt_precedence() {
        let module = ok(
            "fn main() -> i32 { let x = 2 + 3 * 4; var y: i32 = x; while y > 0 { y -= 1; }; return x; }",
        );
        let ItemKind::Function(function) = &module.items[0].kind else {
            panic!("function AST");
        };
        let FunctionBody::Block(body) = &function.body else {
            panic!("block AST");
        };
        assert_eq!(body.statements.len(), 4);
        let StmtKind::Binding { value, .. } = &body.statements[0].kind else {
            panic!("binding AST");
        };
        let ExprKind::Binary {
            op: BinaryOp::Add,
            right,
            ..
        } = &value.kind
        else {
            panic!("addition root");
        };
        assert!(matches!(
            right.kind,
            ExprKind::Binary {
                op: BinaryOp::Multiply,
                ..
            }
        ));
    }
    #[test]
    fn receivers_records_and_function_types() {
        ok(
            "struct Point { x: i32, y: i32 }\nimpl Point(self: Self^) { fn sum() -> i32 => .x + .y;\n fn shift(self: Self~, n: i32) { .x += n; } }\ntrait Read { fn get(self: Self^) -> i32; }\nimpl Read for Point { fn get() -> i32 => .x; }\ntype F = (fn(i32) -> i32!E)?;\nfn pair() -> Point => (.{x: 1, y: 2});",
        );
    }
    #[test]
    fn trait_equations_keep_full_typed_rhs_outside_formal_actuals() {
        let module = ok(
            "trait A<T>{type Item;const COUNT:usize;}fn use_bound<X:A<i32,Item=i32^,const COUNT:usize=(8usize >> 1usize)+2usize>>(){}",
        );
        let ItemKind::Function(function) = &module.items[1].kind else {
            panic!("function");
        };
        let GenericParamKind::Type(bounds) = &function.generics[0].kind else {
            panic!("type formal");
        };
        let TypeKind::Named { args, .. } = &bounds[0].kind else {
            panic!("trait application");
        };
        assert_eq!(args.len(), 3);
        assert!(
            matches!(&args[0], GenericArg::Type(TypeRef { kind: TypeKind::Named { path, .. }, .. }) if path == &["i32"])
        );
        let GenericArg::AssociatedBinding(binding) = &args[1] else {
            panic!("type premise");
        };
        assert!(
            matches!(&binding.kind, DynBindingKind::Type { member, value: TypeRef { kind: TypeKind::Ref { .. }, .. } } if member == &["Item"])
        );
        let GenericArg::AssociatedBinding(binding) = &args[2] else {
            panic!("constant premise");
        };
        assert!(
            matches!(&binding.kind, DynBindingKind::Constant { member, ty: TypeRef { kind: TypeKind::Named { path, .. }, .. }, value: Expr { kind: ExprKind::Binary { op: BinaryOp::Add, .. }, .. } } if member == &["COUNT"] && path == &["usize"])
        );
        assert_eq!(function.generics.len(), 1);
    }
    #[test]
    fn associated_constant_comparisons_and_nested_type_closers_are_distinct() {
        ok("trait Flag{const OK:bool;}fn f<T:Flag<const OK:bool=(3u32>2u32)>>(){}");
        ok("trait Outer<T>{}trait Flag{const OK:bool;}fn f<T:Outer<Flag<const OK:bool=true>>>(){}");
    }
    #[test]
    fn closures_pipelines_and_compile_time_forms() {
        ok(
            "#[cfg(true)]\nfn f<T, #N: usize>(x: T) -> [T; N] where T: Copy { let cb = move (n: i32) => n + 1; let p = 1 |> ((x) => x + 1); let a = #(1 + 2); let b = #{ a }; #if (true) { cb(p); } else { cb(0); } }\n#if (true) { const N = 2; } else { const N = 3; }\nsyntax use build.tokens as b;\nfn island() { #b.tokens { fn x ( [a] ) }; }",
        );
    }
    #[test]
    fn newlines_are_logical_and_do_not_back_join() {
        let module = ok(
            "fn f() { return;\n(1);\nlet a = 1 +\n2;\nlet b = (a\n+ 3);\na;\n(4);\na /* break\n here */ (5); }",
        );
        let ItemKind::Function(function) = &module.items[0].kind else {
            panic!();
        };
        let FunctionBody::Block(body) = &function.body else {
            panic!();
        };
        assert_eq!(body.statements.len(), 7);
        assert!(matches!(
            body.statements[0].kind,
            StmtKind::Expression {
                expr: Expr {
                    kind: ExprKind::Return(None),
                    ..
                },
                has_semi: true
            }
        ));
    }
    #[test]
    fn frozen_parse_rejections_are_specific() {
        rejected(
            "impl Read for Point(self: Self^) {}",
            "E-PARSE-TRAIT-RECEIVER-DEFAULT",
        );
        rejected("fn f() { fn nested() {} }", "E-PARSE-NESTED-NAMED-FN");
        rejected("fn f() { let x = 1 |> (x) => x; }", "E-PARSE-PIPE-LAMBDA");
        rejected("fn f() -> Point => { x: 1 };", "E-PARSE-FN-ARROW-BLOCK");
        rejected(
            "fn f() { let x = .{ a: 1, ...p }; }",
            "E-PARSE-SPREAD-POSITION",
        );
        rejected("let x = 1;", "E-PARSE-MODULE-STATEMENT");
        rejected("fn f() { let x = 1 < 2 < 3; }", "E-PARSE-COMPARISON-CHAIN");
        rejected("fn f() { #\n(1); }", "E-PARSE-HASH-DISPATCH");
        rejected("fn f() -> void {}", "E-PARSE-RETIRED-VOID");
        rejected("fn f() { let x = #{ yield 1; }; }", "E-PARSE-RETIRED-YIELD");
    }
    #[test]
    fn nested_type_closers_do_not_change_shift_tokens() {
        let result = parse_text("type X = Outer<Inner<u8>>;\nfn f(x: i32) -> i32 => x >> 1;");
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        assert_eq!(
            result
                .tokens
                .iter()
                .filter(|t| t.kind == TokenKind::Symbol(Symbol::Shr))
                .count(),
            2
        );
    }
    #[test]
    fn dyn_alias_bindings_are_explicit_and_do_not_consume_function_bodies() {
        let result = parse_text(
            "type Reader = dyn Read<bool> { type Item = i32; const COUNT:usize = 3; fn pick.<i32>; fn pick.<bool>; };\nfn read_it(x:dyn Read^)->dyn Read^ { return x; }",
        );
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        let ItemKind::TypeAlias(alias) = &result.module.items[0].kind else {
            panic!()
        };
        let TypeKind::Dyn { bindings, .. } = &alias.value.as_ref().unwrap().kind else {
            panic!()
        };
        assert_eq!(bindings.len(), 4);
        assert!(matches!(bindings[0].kind, DynBindingKind::Type { .. }));
        assert!(matches!(bindings[1].kind, DynBindingKind::Constant { .. }));
        assert!(matches!(bindings[2].kind, DynBindingKind::Method { .. }));
        let ItemKind::Function(function) = &result.module.items[1].kind else {
            panic!()
        };
        assert!(matches!(function.body, FunctionBody::Block(_)));
        rejected(
            "type Reader=dyn Read { fn pick.<i32> {} };",
            "E-PARSE-TERMINATOR",
        );
        rejected(
            "type Reader=dyn Read { fn pick::<i32>; };",
            "E-PARSE-LEGACY-TURBOFISH",
        );
        rejected("type Reader=dyn Read { let x=3; };", "E-PARSE-DYN-BINDING");
    }
    #[test]
    fn malformed_source_recovers_to_later_item() {
        let result = parse_text("fn broken(x i32) {}\nfn good() -> i32 => 7;");
        assert!(!result.is_ok());
        assert!(
            result
                .module
                .items
                .iter()
                .any(|item| matches!(&item.kind, ItemKind::Function(f) if f.name == "good"))
        );
    }
    #[test]
    fn nesting_limits_are_resource_limits() {
        let source = SourceUnit::new(
            FileId(1),
            ModuleId(1),
            "limit.zil",
            "fn f() { let x = (((((1))))); }",
        );
        let limits = Limits {
            max_call_depth: 5,
            ..Limits::default()
        };
        let result = crate::parse_with_limits(&source, &limits);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.category == ResultCategory::ResourceLimit)
        );
    }
    #[test]
    fn with_contracts_accept_and_retired_contract_and_give_reject() {
        ok(
            "pub fn touch<@p>(x: Node@p) -> i32 with @p{x^}, sync { return x.val; }\nfn transfer(x: Owned) -> Owned { return x; }",
        );
        rejected(
            "fn f() contract { result(give) } {}",
            "E-PARSE-RETIRED-CONTRACT",
        );
        rejected(
            "fn f(give x: Owned) -> Owned { return x; }",
            "E-PARSE-RETIRED-GIVE",
        );
        rejected(
            "fn f(x: Owned) -> Owned { return give x; }",
            "E-PARSE-RETIRED-GIVE",
        );
    }
    #[test]
    fn syntax_islands_preserve_trivia_inside_each_delimiter() {
        let module = ok("fn f() { #b.tokens { // line\n a /* nested /* inner */ */ (\n  x\t) }; }");
        let ItemKind::Function(function) = &module.items[0].kind else {
            panic!();
        };
        let FunctionBody::Block(body) = &function.body else {
            panic!();
        };
        let StmtKind::Expression { expr, .. } = &body.statements[0].kind else {
            panic!();
        };
        let ExprKind::SyntaxExt { tree, .. } = &expr.kind else {
            panic!();
        };
        fn text(tree: &TokenTree) -> String {
            let (open, close) = match tree.delimiter {
                Delimiter::Brace => ('{', '}'),
                Delimiter::Bracket => ('[', ']'),
                Delimiter::Parenthesis => ('(', ')'),
            };
            let mut out = String::from(open);
            for child in &tree.children {
                match child {
                    TokenTreeEntry::Token { text, .. } => out.push_str(text),
                    TokenTreeEntry::Tree(t) => out.push_str(&text(t)),
                }
            }
            out.push(close);
            out
        }
        assert_eq!(
            text(tree),
            "{ // line\n a /* nested /* inner */ */ (\n  x\t) }"
        );
    }
    #[test]
    fn chains_are_bounded_before_recursive_ast_drop() {
        for expression in [
            std::iter::repeat_n("1", 600).collect::<Vec<_>>().join("+"),
            format!("x{}", ".x".repeat(600)),
        ] {
            let result = parse_text(&format!("fn f() {{ let x = {expression}; }}"));
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|d| d.category == ResultCategory::ResourceLimit)
            );
        }
    }
    #[test]
    fn control_heads_slices_and_type_arrows_have_one_parse() {
        ok(
            "fn f(a: [i32], b: [i32]?, i: usize?, p: Point) { if (Point { x: 1 }).x > 0 { return; }\n let s0 = a[(1 < 2)..];\n let s1 = a[..];\n let s2 = a[1 | 2];\n let s3 = a[i ?? 0];\n let s4 = b?[i ?? 0];\n let s5 = a[0..=2]^;\n let s6 = b?[0..2]^;\n let s7 = b?[0..=2]^; }\ntype A = fn() -> i32?;\ntype B = (fn() -> i32)?;\ntype C = (fn() -> i32!E)^;",
        );
        rejected("fn f(a: [i32]) { let x = a[]; }", "E-PARSE-EXPRESSION");
        rejected("fn f(a: [i32]) { let x = a[0..=]; }", "E-PARSE-SLICE");
        rejected("type F = &fn() -> i32;", "E-PARSE-LEGACY-REF-TYPE");
        rejected("fn f() { let mut = 1; }", "E-PARSE-IDENTIFIER");
        rejected("fn f() { let x = 1 := 2; }", "E-PARSE-TERMINATOR");
    }
    #[test]
    fn unified_block_expr_strict_semicolons_discard_labels_and_postfix_adjacency() {
        let parsed = parse_text(
            "fn f(flag: bool, x: i32) -> i32 {\n\
                ;;\n\
                _ = x;\n\
                let r: Point = .{ x: 1 };\n\
                let a = outer: {\n\
                    if flag {\n\
                        break :outer 10;\n\
                    }\n\
                    20\n\
                };\n\
                let b = trust { x + 1 };\n\
                let c = x match { 0 => 1, _ => { let t = a + b; t } } |> inc;\n\
                c\n\
            }",
        );
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.code == "W-PARSE-REDUNDANT-SEMICOLON"),
            "{:?}",
            parsed.warnings
        );
        let printed = crate::print::print_module(&parsed.module);
        let reparsed = parse_text(&printed);
        assert!(
            reparsed.is_ok(),
            "printed:\n{printed}\ndiags:{:?}",
            reparsed.diagnostics
        );
        // Spaced postfix `!` / `@` must not attach as postfix operators.
        let spaced = parse_text("fn g(flag: bool, v: i32) -> bool { if flag { work(); }\n !flag }");
        assert!(spaced.is_ok(), "{:?}", spaced.diagnostics);
        let spaced_scope = parse_text("fn h() { if true { work(); }\n @g { work(); } }");
        assert!(spaced_scope.is_ok(), "{:?}", spaced_scope.diagnostics);
        // Adjacent `!` attaches as postfix propagate.
        let adj = parse_text("fn k() -> i32!E { let v = { call() }!; v }");
        assert!(adj.is_ok(), "{:?}", adj.diagnostics);
    }
}

pub(crate) fn generated(
    source: &SourceUnit,
    raw: &[Token],
    category: SyntaxCategory,
    limits: &Limits,
) -> (
    Option<crate::GeneratedSyntax>,
    Vec<Diagnostic>,
    Vec<Diagnostic>,
    usize,
    bool,
) {
    let mut p = make_parser(source, raw, limits, false, false, false);
    p.newlines();
    let syntax = match category {
        SyntaxCategory::Expr => p.expr(true).map(crate::GeneratedSyntax::Expr),
        SyntaxCategory::Type => p.ty().map(crate::GeneratedSyntax::Type),
        SyntaxCategory::ItemList => Ok(crate::GeneratedSyntax::ItemList(p.item_list(false))),
        SyntaxCategory::StmtList => {
            let mut statements = Vec::new();
            while p.peek().kind != TokenKind::Eof {
                let before = p.pos;
                match p.parse_stmt_item(false) {
                    Ok(stmt::BlockItem::Stmt(s)) => statements.push(s),
                    Ok(stmt::BlockItem::Tail(expr)) => {
                        let span = expr.span;
                        statements.push(Stmt {
                            semantic: Default::default(),
                            kind: StmtKind::Expression {
                                expr,
                                has_semi: false,
                            },
                            span,
                        });
                    }
                    Err(()) => p.recover(before, false),
                }
            }
            Ok(crate::GeneratedSyntax::StmtList(statements))
        }
    }
    .ok();
    p.newlines();
    if p.peek().kind != TokenKind::Eof {
        let _: P<()> = p.fail(
            "E-PARSE-GENERATED-TRAILING",
            "generated category must consume its complete input",
        );
    }
    (
        syntax,
        p.diagnostics,
        p.warnings,
        p.nodes,
        p.type_meta_candidate,
    )
}

#[cfg(test)]
mod quote_tests;
