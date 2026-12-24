use super::*;
use crate::syntax_table::{Fixity, InfixKind, NodeForm, entry, infix_form, migration_hint};

type BracketSlice = (Option<Box<Expr>>, Option<Box<Expr>>, bool);

impl Parser<'_> {
    pub(super) fn expr(&mut self, record: bool) -> P<Expr> {
        self.nested(|p| {
            let outer = std::mem::replace(&mut p.type_const_expression, false);
            let result = if p.closure_ahead() {
                p.closure()
            } else {
                p.pratt(0, record)
            };
            p.type_const_expression = outer;
            result
        })
    }
    pub(super) fn associated_const_expression(&mut self) -> P<Expr> {
        let outer = std::mem::replace(&mut self.type_const_expression, true);
        let result = self.pratt(0, true);
        self.type_const_expression = outer;
        result
    }
    fn closure_ahead(&mut self) -> bool {
        self.peek();
        let mut i = self.pos;
        if self.tokens[i].text(&self.source.text) == "move" {
            i += 1;
        }
        if self.tokens[i].kind == TokenKind::Identifier {
            i += 1;
            if self.soft_newlines {
                while self.tokens[i].kind == TokenKind::Newline {
                    i += 1;
                }
            }
            return matches!(
                self.tokens[i].kind,
                TokenKind::Symbol(Symbol::FatArrow | Symbol::Arrow)
            );
        }
        if self.tokens[i].kind != TokenKind::Symbol(Symbol::LParen) {
            return false;
        }
        let mut depth = 0usize;
        while i < self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::Symbol(Symbol::LParen) => depth += 1,
                TokenKind::Symbol(Symbol::RParen) => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        if self.soft_newlines {
                            while self.tokens[i].kind == TokenKind::Newline {
                                i += 1;
                            }
                        }
                        return matches!(
                            self.tokens[i].kind,
                            TokenKind::Symbol(Symbol::FatArrow | Symbol::Arrow)
                        );
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            i += 1;
        }
        false
    }
    fn closure(&mut self) -> P<Expr> {
        let start = self.peek().span;
        let move_capture = self.eat_word("move");
        let params = if self.eat(Symbol::LParen) {
            self.scoped(true, |p| {
                let mut params = Vec::new();
                if !p.at(Symbol::RParen) {
                    loop {
                        let start = p.peek().span;
                        let name =
                            p.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
                        let ty = if p.eat(Symbol::Colon) {
                            Some(p.ty()?)
                        } else {
                            None
                        };
                        params.push(ClosureParam {
                            name,
                            ty,
                            span: p.span_from(start),
                        });
                        if !p.eat(Symbol::Comma) || p.at(Symbol::RParen) {
                            break;
                        }
                    }
                }
                p.expect(Symbol::RParen)?;
                Ok(params)
            })?
        } else {
            let param_start = self.peek().span;
            let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
            vec![ClosureParam {
                name,
                ty: None,
                span: self.span_from(param_start),
            }]
        };
        let return_type = if self.eat(Symbol::Arrow) {
            self.newlines();
            Some(self.ty()?)
        } else {
            None
        };
        self.expect(Symbol::FatArrow)?;
        self.newlines();
        let body = if self.at(Symbol::LBrace) {
            ArrowBody::Block(self.closure_block()?)
        } else {
            ArrowBody::Expression(Box::new(self.expr(true)?))
        };
        Ok(Expr {
            semantic: Default::default(),
            kind: ExprKind::Closure {
                context: ClosureContextMarker::default(),
                move_capture,
                params,
                return_type,
                body,
            },
            span: self.span_from(start),
        })
    }
    pub(super) fn arrow_body(&mut self) -> P<ArrowBody> {
        if self.at(Symbol::LBrace) {
            Ok(ArrowBody::Block(self.block(true)?))
        } else {
            Ok(ArrowBody::Expression(Box::new(self.expr(true)?)))
        }
    }
    pub(super) fn match_arm_body(&mut self) -> P<ArrowBody> {
        if self.at(Symbol::LBrace) {
            let mut body = self.block(true)?;
            let block_end = body.span.end;
            if let Some(Stmt {
                kind: StmtKind::Expression(tail),
                ..
            }) = body.statements.pop_if(|last| {
                if let StmtKind::Expression(expr) = &last.kind {
                    let first = self
                        .tokens
                        .partition_point(|t| t.span.start < expr.span.end);
                    !self.tokens[first..]
                        .iter()
                        .take_while(|t| t.span.start < block_end)
                        .any(|t| t.kind == TokenKind::Symbol(Symbol::Semicolon))
                } else {
                    false
                }
            }) {
                let span = body.span;
                return Ok(ArrowBody::ValueBlock {
                    block: body,
                    tail: Box::new(tail),
                    span,
                });
            }
            Ok(ArrowBody::Block(body))
        } else {
            Ok(ArrowBody::Expression(Box::new(self.expr(true)?)))
        }
    }
    pub(super) fn match_body(&mut self) -> P<Vec<MatchArm>> {
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut arms = Vec::new();
            p.separators();
            while !p.at(Symbol::RBrace) {
                let start = p.peek().span;
                let pattern = p.pattern()?;
                let guard = if p.eat_word("if") {
                    Some(p.expr(false)?)
                } else {
                    None
                };
                p.expect(Symbol::FatArrow)?;
                p.newlines();
                let body = p.match_arm_body()?;
                p.field_end()?;
                arms.push(MatchArm {
                    pattern,
                    guard,
                    body,
                    span: p.span_from(start),
                });
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok(arms)
        })
    }
    fn postfix_match_across_newline(&self) -> Option<usize> {
        let mut i = self.pos;
        while self
            .tokens
            .get(i)
            .is_some_and(|t| t.kind == TokenKind::Newline)
        {
            i += 1;
        }
        let match_tok = self.tokens.get(i)?;
        if match_tok.kind != TokenKind::Identifier || self.text(match_tok) != "match" {
            return None;
        }
        let mut j = i + 1;
        while self
            .tokens
            .get(j)
            .is_some_and(|t| t.kind == TokenKind::Newline)
        {
            j += 1;
        }
        if self
            .tokens
            .get(j)
            .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        {
            Some(i)
        } else {
            None
        }
    }
    fn pratt(&mut self, min: u8, record: bool) -> P<Expr> {
        self.nested(|p| p.pratt_inner(min, record))
    }
    fn pratt_inner(&mut self, min: u8, record: bool) -> P<Expr> {
        let left = self.prefix(record)?;
        self.pratt_tail(left, min, record)
    }
    fn pratt_tail(&mut self, mut left: Expr, min: u8, record: bool) -> P<Expr> {
        let mut chain_depth = 0usize;
        let pipe_prec = entry(NodeForm::Pipeline).precedence;
        let cmp_prec = entry(NodeForm::Equal).precedence;
        let range_prec = entry(NodeForm::Range).precedence;
        loop {
            if min <= pipe_prec {
                let matched_pos = if self.at_word("match") {
                    Some(self.pos)
                } else if self.peek().kind == TokenKind::Newline {
                    self.postfix_match_across_newline()
                } else {
                    None
                };
                if let Some(mpos) = matched_pos {
                    chain_depth += 1;
                    if chain_depth >= self.limits.max_call_depth {
                        self.diagnostics.push(Diagnostic::limit(
                            Phase::Parse,
                            "expression chain nesting limit exceeded",
                            Some(self.tokens[mpos].span),
                        ));
                        return Err(());
                    }
                    self.pos = mpos;
                    self.bump();
                    self.newlines();
                    let arms = self.match_body()?;
                    let span = left.span.join(self.last);
                    left = Expr {
                        semantic: Default::default(),
                        kind: ExprKind::Match {
                            value: Box::new(left),
                            arms,
                        },
                        span,
                    };
                    continue;
                }
            }
            let token = self.peek();
            if self.type_const_expression
                && matches!(
                    token.kind,
                    TokenKind::Symbol(Symbol::Gt | Symbol::GtEq | Symbol::Shr)
                )
            {
                break;
            }
            if token.kind == TokenKind::Symbol(Symbol::Caret) {
                if let Some(next) = self.tokens.get(self.pos + 1)
                    && next.kind == TokenKind::Symbol(Symbol::Eq)
                    && token.span.end == next.span.start
                {
                    let hint = migration_hint(NodeForm::XorAssign)
                        .unwrap_or("`^=` has been replaced by `|^=`");
                    return self.fail("E-PARSE-LEGACY-XOR-ASSIGN", hint);
                }
                let hint = migration_hint(NodeForm::Xor).unwrap_or(
                    "use `|^` for bitwise XOR; postfix borrow `x^` has no space before `^`",
                );
                return self.fail("E-PARSE-LEGACY-XOR", hint);
            }
            let TokenKind::Symbol(sym) = token.kind else {
                break;
            };
            let Some((info, op)) = infix_form(sym) else {
                break;
            };
            let precedence = info.precedence;
            if precedence < min {
                break;
            }
            chain_depth += 1;
            if chain_depth >= self.limits.max_call_depth {
                self.diagnostics.push(Diagnostic::limit(
                    Phase::Parse,
                    "expression chain nesting limit exceeded",
                    Some(token.span),
                ));
                return Err(());
            }
            if precedence == cmp_prec
                && matches!(
                    left.kind,
                    ExprKind::Binary {
                        op: BinaryOp::Equal
                            | BinaryOp::NotEqual
                            | BinaryOp::Less
                            | BinaryOp::LessEqual
                            | BinaryOp::Greater
                            | BinaryOp::GreaterEqual,
                        ..
                    }
                )
            {
                return self.fail(
                    "E-PARSE-COMPARISON-CHAIN",
                    "comparisons do not associate; parenthesize the intended comparison",
                );
            }
            if precedence == range_prec
                && matches!(
                    left.kind,
                    ExprKind::Binary {
                        op: BinaryOp::Range | BinaryOp::RangeInclusive,
                        ..
                    }
                )
            {
                return self.fail("E-PARSE-RANGE-CHAIN", "range operators do not associate");
            }
            self.bump();
            self.newlines();
            if matches!(op, InfixKind::Pipeline) && self.closure_ahead() {
                return self.fail(
                    "E-PARSE-PIPE-LAMBDA",
                    "a pipeline lambda target must be parenthesized",
                );
            }
            let next_min = if info.fixity == Fixity::InfixRight {
                precedence
            } else {
                precedence + 1
            };
            let right = self.pratt(next_min, record)?;
            let span = left.span.join(right.span);
            left = Expr {
                semantic: Default::default(),
                kind: match op {
                    InfixKind::Binary(op) => ExprKind::Binary {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    InfixKind::Xor => ExprKind::Xor {
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    InfixKind::Coalesce => ExprKind::Coalesce {
                        expr: Box::new(left),
                        else_expr: Box::new(right),
                    },
                    InfixKind::Pipeline => ExprKind::Pipeline {
                        input: Box::new(left),
                        target: Box::new(right),
                    },
                },
                span,
            };
        }
        Ok(left)
    }
    fn prefix(&mut self, record: bool) -> P<Expr> {
        let start = self.peek().span;
        match self.peek().kind {
            TokenKind::Symbol(Symbol::Tilde) => {
                let hint = migration_hint(NodeForm::Not)
                    .unwrap_or("prefix `~x` has been replaced by `!x`");
                return self.fail("E-PARSE-LEGACY-BITNOT", hint);
            }
            TokenKind::Symbol(Symbol::Star) => {
                let hint = migration_hint(NodeForm::Deref)
                    .unwrap_or("prefix `*x` has been replaced by postfix `x.*`");
                return self.fail("E-PARSE-LEGACY-DEREF", hint);
            }
            TokenKind::Symbol(Symbol::Amp) => {
                let hint = migration_hint(NodeForm::BorrowShared)
                    .unwrap_or("prefix `&x` / `&mut x` has been replaced by postfix `x^` / `x~`");
                return self.fail("E-PARSE-LEGACY-BORROW", hint);
            }
            TokenKind::Symbol(Symbol::Bang) => {
                self.bump();
                let operand = Box::new(self.nested(|p| p.prefix(record))?);
                return Ok(Expr {
                    semantic: Default::default(),
                    kind: ExprKind::Not { expr: operand },
                    span: self.span_from(start),
                });
            }
            TokenKind::Symbol(Symbol::Minus) => {
                self.bump();
                let operand = Box::new(self.nested(|p| p.prefix(record))?);
                return Ok(Expr {
                    semantic: Default::default(),
                    kind: ExprKind::Neg { expr: operand },
                    span: self.span_from(start),
                });
            }
            _ if self.at_word("give") => {
                return self.fail(
                    "E-PARSE-RETIRED-GIVE",
                    "`give` has been removed; owned values move implicitly",
                );
            }
            _ => {}
        }
        let first = self.primary(record)?;
        self.postfix(first, record)
    }
    fn primary(&mut self, record: bool) -> P<Expr> {
        let start = self.peek().span;
        if let Some(literal) = self.literal() {
            return Ok(Expr {
                semantic: Default::default(),
                kind: ExprKind::Literal(literal),
                span: self.span_from(start),
            });
        }
        if self.quote_ahead() {
            return self.quote();
        }
        if self.at(Symbol::Dollar) {
            self.quote_hole(QuoteHoleKind::Expr)?;
            return Ok(self.quote_dummy(self.span_from(start)));
        }
        // Labeled block (`name: { ... }`) or labeled merge block (`name: @g { ... }`).
        if self.peek().kind == TokenKind::Identifier
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon))
            && self
                .tokens
                .get(self.pos + 2)
                .is_some_and(|t| matches!(t.kind, TokenKind::Symbol(Symbol::LBrace | Symbol::At)))
        {
            let label = self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?;
            self.expect(Symbol::Colon)?;
            let kind = if self.eat(Symbol::At) {
                let path = self.dotted_scope_path()?;
                self.newlines();
                let body = self.block(false)?;
                ExprKind::Merge {
                    label: Some(label),
                    scope: ScopeRef { path },
                    body,
                }
            } else {
                let block = self.block(false)?;
                ExprKind::Block {
                    label: Some(label),
                    block,
                }
            };
            return Ok(Expr {
                semantic: Default::default(),
                kind,
                span: self.span_from(start),
            });
        }
        let kind = if self.eat(Symbol::LParen) {
            return self.parenthesized(start);
        } else if self.eat(Symbol::LBracket) {
            let values = self.scoped(true, |p| {
                let mut values = Vec::new();
                while !p.at(Symbol::RBracket) {
                    values.push(p.expr(true)?);
                    if !p.eat(Symbol::Comma) {
                        break;
                    }
                }
                p.expect(Symbol::RBracket)?;
                Ok(values)
            })?;
            ExprKind::Array(values)
        } else if self.at(Symbol::LBrace) && record {
            return self.record(None);
        } else if self.eat(Symbol::Dot) {
            self.newlines();
            if self.at(Symbol::LBrace) {
                let mut value = self.record(None)?;
                value.span = self.span_from(start);
                return Ok(value);
            }
            ExprKind::ReceiverMember(
                self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?,
            )
        } else if self.eat(Symbol::At) {
            let path = self.dotted_scope_path()?;
            self.newlines();
            let body = self.block(false)?;
            ExprKind::Merge {
                label: None,
                scope: ScopeRef { path },
                body,
            }
        } else if self.eat_word("go") {
            let scope = if self.eat(Symbol::At) {
                Some(ScopeRef {
                    path: self.dotted_scope_path()?,
                })
            } else {
                None
            };
            self.newlines();
            let body = if self.at(Symbol::LBrace) {
                GoBody::Block(self.block(false)?)
            } else {
                GoBody::Expr(Box::new(self.expr(record)?))
            };
            ExprKind::Go { scope, body }
        } else if record && self.at_word("select") && {
            let mut i = self.pos + 1;
            while self
                .tokens
                .get(i)
                .is_some_and(|t| t.kind == TokenKind::Newline)
            {
                i += 1;
            }
            self.tokens
                .get(i)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        } {
            self.bump();
            self.newlines();
            self.expect(Symbol::LBrace)?;
            let arms = self.scoped(false, |p| {
                let mut arms = Vec::new();
                p.separators();
                while !p.at(Symbol::RBrace) {
                    let arm_start = p.peek().span;
                    let pattern = p.pattern()?;
                    p.expect(Symbol::Eq)?;
                    p.newlines();
                    let candidate = p.expr(false)?;
                    p.expect(Symbol::FatArrow)?;
                    p.newlines();
                    let handler = p.arrow_body()?;
                    p.field_end()?;
                    arms.push(SelectArm {
                        pattern,
                        candidate,
                        handler,
                        span: p.span_from(arm_start),
                    });
                    p.separators();
                }
                p.expect(Symbol::RBrace)?;
                Ok(arms)
            })?;
            ExprKind::Select { arms }
        } else if record
            && self.at_word("sync")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        {
            self.bump();
            ExprKind::SyncBlock {
                block: self.block(false)?,
            }
        } else if record
            && self.at_word("serial")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::At))
        {
            self.bump();
            self.expect(Symbol::At)?;
            let path = self.dotted_scope_path()?;
            self.newlines();
            let body = self.block(false)?;
            ExprKind::SerialBlock {
                scope: ScopeRef { path },
                body,
            }
        } else if self.eat_word("return") {
            let value = if self.control_expr_end_ahead() {
                None
            } else {
                Some(Box::new(self.expr(record)?))
            };
            ExprKind::Return(value)
        } else if self.eat_word("break") {
            let label = if self.peek().kind == TokenKind::Identifier {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else {
                None
            };
            ExprKind::Break(label)
        } else if self.eat_word("continue") {
            let label = if self.peek().kind == TokenKind::Identifier {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else {
                None
            };
            ExprKind::Continue(label)
        } else if self.eat_word("if") {
            let condition = self.expr(false)?;
            self.newlines();
            self.expect(Symbol::LBrace)?;
            self.newlines();
            let then_value = self.scoped(false, |p| p.expr(true))?;
            self.newlines();
            self.expect(Symbol::RBrace)?;
            self.newlines();
            self.expect_word("else")?;
            self.newlines();
            self.expect(Symbol::LBrace)?;
            self.newlines();
            let else_value = self.scoped(false, |p| p.expr(true))?;
            self.newlines();
            self.expect(Symbol::RBrace)?;
            ExprKind::If {
                condition: Box::new(condition),
                then_value: Box::new(then_value),
                else_value: Box::new(else_value),
            }
        } else if self.eat(Symbol::Hash) {
            if self.at(Symbol::LBracket) {
                return self.fail(
                    "E-PARSE-ATTRIBUTE-ATTACHMENT",
                    "attributes cannot attach to a value expression",
                );
            } else if self.splice_ahead() {
                self.bump();
                self.expect(Symbol::LParen)?;
                let value = self.scoped(true, |p| {
                    let value = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(value)
                })?;
                ExprKind::MetaSplice(Box::new(value))
            } else if self.eat(Symbol::LParen) {
                let value = self.scoped(true, |p| {
                    let e = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(e)
                })?;
                ExprKind::MetaEval(Box::new(value))
            } else if self.at(Symbol::LBrace) {
                ExprKind::MetaBlock(self.block(false)?)
            } else if self.peek().kind == TokenKind::Identifier {
                let path = self.qualified()?;
                let tree = self.token_tree()?;
                ExprKind::SyntaxExt { path, tree }
            } else {
                return self.fail(
                    "E-PARSE-HASH-DISPATCH",
                    "expression `#` must be followed by `(`, `{`, or an extension name `#name { ... }`",
                );
            }
        } else if self.at_word("match") {
            if !self.legacy_09_compat {
                return self.fail(
                    "E-PARSE-LEGACY-MATCH",
                    "prefix `match value { ... }` has been replaced by postfix `value match { ... }` (run `zil fix` to migrate)",
                );
            }
            self.bump();
            let value = self.expr(false)?;
            self.newlines();
            let arms = self.match_body()?;
            ExprKind::Match {
                value: Box::new(value),
                arms,
            }
        } else if self.peek().kind == TokenKind::Identifier {
            ExprKind::Name(self.ident()?)
        } else {
            return self.fail("E-PARSE-EXPRESSION", "expected an expression");
        };
        Ok(Expr {
            semantic: Default::default(),
            kind,
            span: self.span_from(start),
        })
    }
    fn control_expr_end_ahead(&mut self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Newline
                | TokenKind::Eof
                | TokenKind::Symbol(
                    Symbol::Semicolon
                        | Symbol::RBrace
                        | Symbol::RParen
                        | Symbol::RBracket
                        | Symbol::Comma
                )
        )
    }
    fn parenthesized(&mut self, start: Span) -> P<Expr> {
        let saved_depth = self.depth;
        let saved_const = std::mem::replace(&mut self.type_const_expression, false);
        let result = self.scoped(true, |p| {
            let mut openings = vec![start];
            // Each nested ordinary expression still enters its expr and Pratt
            // nodes. Its postfix/infix continuation resumes after the group.
            while p.at(Symbol::LParen) && !p.closure_ahead() {
                p.enter_nested()?;
                p.enter_nested()?;
                openings.push(p.bump().span);
            }
            let mut first = if p.at(Symbol::RParen) {
                None
            } else {
                Some(p.expr(true)?)
            };
            loop {
                let kind = match first.take() {
                    None => ExprKind::Tuple(Vec::new()),
                    Some(value) if p.eat(Symbol::Comma) => {
                        let mut elements = vec![value];
                        while !p.at(Symbol::RParen) {
                            elements.push(p.expr(true)?);
                            if !p.eat(Symbol::Comma) {
                                break;
                            }
                        }
                        ExprKind::Tuple(elements)
                    }
                    Some(value) => ExprKind::Group(Box::new(value)),
                };
                p.expect(Symbol::RParen)?;
                let start = openings.pop().expect("current parenthesis");
                let value = Expr {
                    semantic: Default::default(),
                    kind,
                    span: p.span_from(start),
                };
                if openings.is_empty() {
                    return Ok(value);
                }
                let value = p.postfix(value, true)?;
                first = Some(p.pratt_tail(value, 0, true)?);
                p.depth -= 2;
            }
        });
        self.depth = saved_depth;
        self.type_const_expression = saved_const;
        result
    }
    fn parse_member_name(&mut self) -> P<MemberName> {
        if self.peek().kind == TokenKind::TupleIndex {
            let token = self.bump();
            let digits = self.text(&token).replace('_', "");
            let Ok(index) = digits.parse() else {
                return self.fail("E-PARSE-TUPLE-INDEX", "tuple index is too large");
            };
            Ok(MemberName::TupleIndex(index))
        } else {
            Ok(MemberName::Name(self.ident_kind(
                QuoteNameNamespace::Member,
                QuoteNameRole::Reference,
            )?))
        }
    }
    fn parse_call_args(&mut self) -> P<Vec<Argument>> {
        self.scoped(true, |p| {
            let mut values = Vec::new();
            while !p.at(Symbol::RParen) {
                let start = p.peek().span;
                let ghost = p.at_word("ghost")
                    && p.tokens.get(p.pos + 1).is_some_and(|next| {
                        matches!(
                            next.kind,
                            TokenKind::Identifier
                                | TokenKind::Integer
                                | TokenKind::String
                                | TokenKind::Symbol(
                                    Symbol::LParen | Symbol::LBracket | Symbol::Bang
                                )
                        )
                    });
                if ghost {
                    p.bump();
                    p.has_formal_or_ghost = true;
                }
                let spread = p.eat(Symbol::Ellipsis);
                let value = p.expr(true)?;
                values.push(Argument {
                    spread,
                    ghost,
                    value,
                    span: p.span_from(start),
                });
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RParen)?;
            Ok(values)
        })
    }
    fn parse_bracket_index_or_slice(&mut self) -> P<BracketSlice> {
        let above_range = entry(NodeForm::Range).precedence + 1;
        self.scoped(true, |p| {
            let first = if p.at(Symbol::DotDot) {
                None
            } else {
                Some(Box::new(p.pratt(above_range, true)?))
            };
            let slice = p.eat(Symbol::DotDot);
            let second = if slice && !p.at(Symbol::RBracket) {
                Some(Box::new(p.pratt(above_range, true)?))
            } else {
                None
            };
            p.expect(Symbol::RBracket)?;
            Ok((first, second, slice))
        })
    }
    fn optional_chain(&mut self, base: Expr) -> P<Expr> {
        let start = base.span;
        let mut steps = Vec::new();
        let mut chain_depth = 0usize;
        loop {
            if chain_depth >= self.limits.max_call_depth {
                let span = self.peek().span;
                self.diagnostics.push(Diagnostic::limit(
                    Phase::Parse,
                    "optional chain nesting limit exceeded",
                    Some(span),
                ));
                return Err(());
            }
            let step_start = self.peek().span;
            let prev_end = self.last.end;
            let step = if self.eat(Symbol::QuestionDot) {
                self.newlines();
                let member = self.parse_member_name()?;
                ChainStep::Member {
                    member,
                    optional: true,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::Dot) {
                self.newlines();
                let member = self.parse_member_name()?;
                ChainStep::Member {
                    member,
                    optional: false,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::QuestionLBracket) {
                let index = self.scoped(true, |p| {
                    let idx = p.expr(true)?;
                    p.expect(Symbol::RBracket)?;
                    Ok(idx)
                })?;
                ChainStep::Index {
                    index: Box::new(index),
                    optional: true,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::LBracket) {
                let (first, second, slice) = self.parse_bracket_index_or_slice()?;
                if slice {
                    ChainStep::Slice {
                        start: first,
                        end: second,
                        span: self.span_from(step_start),
                    }
                } else {
                    ChainStep::Index {
                        index: first.expect("non-slice index"),
                        optional: false,
                        span: self.span_from(step_start),
                    }
                }
            } else if self.eat(Symbol::LParen) {
                let arguments = self.parse_call_args()?;
                ChainStep::Call {
                    arguments,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::ColonColon) {
                let arguments = self.type_args()?;
                ChainStep::TypeApply {
                    arguments,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::Bang) {
                ChainStep::Propagate {
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::DotStar) {
                ChainStep::Deref {
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::DotCaretAmp) {
                ChainStep::AddrOf {
                    write: false,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::DotTildeAmp) {
                ChainStep::AddrOf {
                    write: true,
                    span: self.span_from(step_start),
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Caret)
                && self.peek().span.start == prev_end
            {
                self.bump();
                ChainStep::Borrow {
                    unique: false,
                    span: self.span_from(step_start),
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Tilde)
                && self.peek().span.start == prev_end
            {
                self.bump();
                ChainStep::Borrow {
                    unique: true,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::At) {
                let sigil_end = self.last.end;
                let scope = self.adjacent_scope_ref(sigil_end)?;
                ChainStep::Place {
                    scope,
                    span: self.span_from(step_start),
                }
            } else {
                break;
            };
            steps.push(step);
            chain_depth += 1;
        }
        Ok(Expr {
            semantic: Default::default(),
            kind: ExprKind::OptionalChain {
                expr: Box::new(base),
                postfix: steps,
            },
            span: self.span_from(start),
        })
    }
    fn postfix(&mut self, mut object: Expr, record: bool) -> P<Expr> {
        let mut chain_depth = 0usize;
        loop {
            if chain_depth >= self.limits.max_call_depth {
                let span = self.peek().span;
                self.diagnostics.push(Diagnostic::limit(
                    Phase::Parse,
                    "postfix chain nesting limit exceeded",
                    Some(span),
                ));
                return Err(());
            }
            if self.at(Symbol::QuestionDot) || self.at(Symbol::QuestionLBracket) {
                return self.optional_chain(object);
            }
            let start = object.span;
            let obj_end = object.span.end;
            let kind = if self.eat(Symbol::Dot) {
                self.newlines();
                let member = self.parse_member_name()?;
                ExprKind::Member {
                    object: Box::new(object),
                    member,
                }
            } else if self.eat(Symbol::DotStar) {
                ExprKind::Deref {
                    expr: Box::new(object),
                }
            } else if self.eat(Symbol::DotCaretAmp) {
                ExprKind::AddrOf {
                    expr: Box::new(object),
                    write: false,
                }
            } else if self.eat(Symbol::DotTildeAmp) {
                ExprKind::AddrOf {
                    expr: Box::new(object),
                    write: true,
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Caret)
                && self.peek().span.start == obj_end
            {
                self.bump();
                ExprKind::Borrow {
                    expr: Box::new(object),
                    unique: false,
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Tilde)
                && self.peek().span.start == obj_end
            {
                self.bump();
                ExprKind::Borrow {
                    expr: Box::new(object),
                    unique: true,
                }
            } else if self.eat(Symbol::At) {
                let sigil_end = self.last.end;
                let scope = self.adjacent_scope_ref(sigil_end)?;
                ExprKind::Place {
                    expr: Box::new(object),
                    scope,
                }
            } else if self.eat(Symbol::ColonColon) {
                let arguments = self.type_args()?;
                ExprKind::TypeApply {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.eat(Symbol::LParen) {
                let arguments = self.parse_call_args()?;
                ExprKind::Call {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.eat(Symbol::LBracket) {
                let (first, second, slice) = self.parse_bracket_index_or_slice()?;
                if slice {
                    ExprKind::Slice {
                        object: Box::new(object),
                        start: first,
                        end: second,
                    }
                } else {
                    ExprKind::Index {
                        object: Box::new(object),
                        index: first.expect("non-slice index is parsed"),
                    }
                }
            } else if self.at(Symbol::Bang) {
                if expression_path(&object).is_some()
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
                {
                    let hint = migration_hint(NodeForm::SyntaxExt).unwrap_or(
                        "syntax extension `name! { ... }` has been replaced by `#name { ... }`",
                    );
                    return self.fail("E-PARSE-LEGACY-SYNTAX-EXT", hint);
                }
                self.bump();
                ExprKind::Propagate {
                    expr: Box::new(object),
                }
            } else if self.at(Symbol::Question) {
                let hint = migration_hint(NodeForm::Propagate)
                    .unwrap_or("propagation `x?` has been replaced by `x!`");
                return self.fail("E-PARSE-LEGACY-TRY", hint);
            } else if record && self.at(Symbol::LBrace) && value_type_path(&object) {
                object = self.record(Some(object))?;
                continue;
            } else {
                break;
            };
            object = Expr {
                semantic: Default::default(),
                kind,
                span: self.span_from(start),
            };
            chain_depth += 1;
        }
        Ok(object)
    }
    fn record(&mut self, ty: Option<Expr>) -> P<Expr> {
        let start = ty.as_ref().map_or_else(|| self.peek().span, |t| t.span);
        self.expect(Symbol::LBrace)?;
        let (base, fields) = self.scoped(true, |p| {
            let mut base = None;
            let mut fields = Vec::new();
            if p.eat(Symbol::Ellipsis) {
                base = Some(Box::new(p.expr(true)?));
                if !p.eat(Symbol::Comma) {
                    p.expect(Symbol::RBrace)?;
                    return Ok((base, fields));
                }
            }
            while !p.at(Symbol::RBrace) {
                if p.at(Symbol::Ellipsis) {
                    return p.fail(
                        "E-PARSE-SPREAD-POSITION",
                        "record spread must occur once, before all named fields",
                    );
                }
                let start = p.peek().span;
                let ghost = p.at_word("ghost")
                    && p.tokens
                        .get(p.pos + 1)
                        .is_some_and(|next| next.kind == TokenKind::Identifier);
                if ghost {
                    p.bump();
                    p.has_formal_or_ghost = true;
                }
                let name = p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?;
                let value = if p.eat(Symbol::Colon) {
                    Some(p.expr(true)?)
                } else {
                    None
                };
                fields.push(RecordField {
                    name,
                    value,
                    ghost,
                    span: p.span_from(start),
                });
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RBrace)?;
            Ok((base, fields))
        })?;
        Ok(Expr {
            semantic: Default::default(),
            kind: ExprKind::Record {
                ty: ty.map(Box::new),
                base,
                fields,
            },
            span: self.span_from(start),
        })
    }
    pub(super) fn token_tree(&mut self) -> P<TokenTree> {
        let start = self.peek().span.start;
        let mut raw_pos = self.raw.partition_point(|t| t.span.start < start);
        let tree = self.raw_token_tree(&mut raw_pos)?;
        while self.tokens[self.pos].span.start < tree.span.end {
            self.pos += 1;
        }
        self.last = tree.span;
        Ok(tree)
    }
    fn raw_token_tree(&mut self, raw_pos: &mut usize) -> P<TokenTree> {
        self.nested(|p| {
            let opening = p.raw[*raw_pos].clone();
            let start = opening.span;
            let (delimiter, close) = match opening.kind {
                TokenKind::Symbol(Symbol::LParen) => (Delimiter::Parenthesis, Symbol::RParen),
                TokenKind::Symbol(Symbol::LBracket) => (Delimiter::Bracket, Symbol::RBracket),
                TokenKind::Symbol(Symbol::LBrace) => (Delimiter::Brace, Symbol::RBrace),
                _ => {
                    return p.fail(
                        "E-PARSE-TOKEN-TREE",
                        "expected a balanced syntax island delimiter",
                    );
                }
            };
            *raw_pos += 1;
            let mut children = Vec::new();
            loop {
                let token = p.raw[*raw_pos].clone();
                if token.kind == TokenKind::Symbol(close) {
                    *raw_pos += 1;
                    return Ok(TokenTree {
                        delimiter,
                        children,
                        span: start.join(token.span),
                    });
                }
                match token.kind {
                    TokenKind::Symbol(Symbol::LParen | Symbol::LBracket | Symbol::LBrace) => {
                        children.push(TokenTreeEntry::Tree(p.raw_token_tree(raw_pos)?))
                    }
                    TokenKind::Eof
                    | TokenKind::Symbol(Symbol::RParen | Symbol::RBracket | Symbol::RBrace) => {
                        p.diagnostics.push(Diagnostic::error(
                            Phase::Parse,
                            "E-PARSE-TOKEN-TREE",
                            Some(token.span),
                            "unclosed or mismatched syntax island delimiter",
                        ));
                        return Err(());
                    }
                    _ => {
                        children.push(TokenTreeEntry::Token {
                            text: p.text(&token).to_owned(),
                            span: token.span,
                        });
                        *raw_pos += 1;
                    }
                }
            }
        })
    }
}

fn value_type_path(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Name(_) => true,
        ExprKind::Member {
            object,
            member: MemberName::Name(_),
        } => value_type_path(object),
        ExprKind::TypeApply { callee, .. } => value_type_path(callee),
        _ => false,
    }
}
fn expression_path(expr: &Expr) -> Option<Vec<String>> {
    match &expr.kind {
        ExprKind::Name(name) => Some(vec![name.clone()]),
        ExprKind::Member {
            object,
            member: MemberName::Name(name),
        } => {
            let mut path = expression_path(object)?;
            path.push(name.clone());
            Some(path)
        }
        _ => None,
    }
}
