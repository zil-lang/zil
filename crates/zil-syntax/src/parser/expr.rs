use super::*;
use crate::syntax_table::{Fixity, InfixKind, NodeForm, entry, infix_form, migration_hint};

enum BracketSpec {
    Index(Box<Expr>),
    Slice {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
}

impl Parser<'_> {
    pub(super) fn expr(&mut self, record: bool) -> P<Expr> {
        self.nested(|p| {
            let outer = std::mem::replace(&mut p.type_const_expression, false);
            let outer_guard = std::mem::replace(&mut p.in_arm_guard, false);
            let result = if p.closure_ahead() {
                p.closure()
            } else {
                p.pratt(0, record)
            };
            p.in_arm_guard = outer_guard;
            p.type_const_expression = outer;
            result
        })
    }
    /// Parse an expression where a top-level `=>` belongs to an enclosing arm
    /// (`match` guard or `select` candidate), while nested closures inside calls/parens still parse normally.
    pub(super) fn expr_no_closure(&mut self, record: bool) -> P<Expr> {
        self.nested(|p| {
            let outer = std::mem::replace(&mut p.type_const_expression, false);
            let outer_guard = std::mem::replace(&mut p.in_arm_guard, true);
            let result = p.pratt(0, record);
            p.in_arm_guard = outer_guard;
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
                        let name_span = p.last;
                        let ty = if p.eat(Symbol::Colon) {
                            Some(p.ty()?)
                        } else {
                            None
                        };
                        let param_span = p.span_from(start);
                        p.record_decl_name(param_span, name_span);
                        params.push(ClosureParam {
                            name,
                            ty,
                            span: param_span,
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
            let name_span = self.last;
            let param_span = self.span_from(param_start);
            self.record_decl_name(param_span, name_span);
            vec![ClosureParam {
                name,
                ty: None,
                span: param_span,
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
        let body = Box::new(self.expr(true)?);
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
    pub(super) fn is_block_ended_expr(expr: &Expr) -> bool {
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
    fn parse_arm_expr(&mut self) -> P<Expr> {
        if self.block_expr_ahead() {
            let expr = self.parse_block_primary()?;
            if self.safe_block_continuation_ahead(expr.span.end) {
                let expr = self.postfix(expr, true)?;
                self.pratt_tail(expr, 0, true)
            } else {
                Ok(expr)
            }
        } else {
            self.expr(true)
        }
    }
    pub(super) fn match_body(&mut self) -> P<Vec<MatchArm>> {
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut arms = Vec::new();
            if p.legacy_09_compat {
                p.separators();
            }
            while !p.at(Symbol::RBrace) && p.peek().kind != TokenKind::Eof {
                let start = p.peek().span;
                let pattern = p.pattern()?;
                let guard = if p.eat_word("if") {
                    Some(p.expr_no_closure(false)?)
                } else {
                    None
                };
                p.expect(Symbol::FatArrow)?;
                p.newlines();
                let body = p.parse_arm_expr()?;
                if Self::is_block_ended_expr(&body) {
                    let _ = p.eat(Symbol::Comma);
                } else if !p.at(Symbol::RBrace) {
                    p.field_end()?;
                } else {
                    let _ = p.eat(Symbol::Comma);
                }
                arms.push(MatchArm {
                    pattern,
                    guard,
                    body,
                    span: p.span_from(start),
                });
                if p.legacy_09_compat {
                    p.separators();
                }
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
    pub(super) fn pratt_tail(&mut self, mut left: Expr, min: u8, record: bool) -> P<Expr> {
        let mut chain_depth = 0usize;
        let pipe_prec = entry(NodeForm::Pipeline).precedence;
        let cmp_prec = entry(NodeForm::Equal).precedence;
        let range_prec = entry(NodeForm::Range).precedence;
        loop {
            if min <= pipe_prec {
                let matched_pos = if self.at_word("match") {
                    Some(self.pos)
                } else if self.legacy_09_compat && self.peek().kind == TokenKind::Newline {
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
                    // Allow postfix chaining directly after `match { ... }` (e.g. `.len()`, `!`, `?.f`).
                    left = self.postfix(left, record)?;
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
            if !self.allow_range_infix
                && matches!(
                    token.kind,
                    TokenKind::Symbol(Symbol::DotDot | Symbol::DotDotEq)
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
            if matches!(op, InfixKind::Pipeline) && !self.in_arm_guard && self.closure_ahead() {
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
    pub(super) fn block_expr_ahead(&mut self) -> bool {
        let tok = self.peek();
        if tok.kind == TokenKind::Symbol(Symbol::LBrace)
            || tok.kind == TokenKind::Symbol(Symbol::At)
        {
            return true;
        }
        if tok.kind == TokenKind::Symbol(Symbol::Hash)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        {
            return true;
        }
        if tok.kind == TokenKind::Identifier {
            let word = self.text(&tok);
            if matches!(word, "if" | "while" | "for" | "loop" | "trust" | "unsafe") {
                return true;
            }
            if word == "sync"
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
            {
                return true;
            }
            if word == "serial"
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::At))
            {
                return true;
            }
            if word == "select" && self.select_brace_ahead() {
                return true;
            }
            if self.labeled_block_ahead() {
                return true;
            }
        }
        false
    }

    fn select_brace_ahead(&self) -> bool {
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
    }

    fn labeled_block_ahead(&self) -> bool {
        self.tokens
            .get(self.pos)
            .is_some_and(|t| t.kind == TokenKind::Identifier && !keyword(self.text(t)))
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon))
            && self.tokens.get(self.pos + 2).is_some_and(|t| {
                matches!(t.kind, TokenKind::Symbol(Symbol::LBrace | Symbol::At))
                    || (t.kind == TokenKind::Symbol(Symbol::Hash)
                        && self
                            .tokens
                            .get(self.pos + 3)
                            .is_some_and(|n| n.kind == TokenKind::Symbol(Symbol::LBrace)))
                    || (t.kind == TokenKind::Identifier
                        && matches!(self.text(t), "loop" | "while" | "for"))
            })
    }

    pub(super) fn safe_block_continuation_ahead(&mut self, block_end: usize) -> bool {
        let tok = self.peek();
        match tok.kind {
            TokenKind::Symbol(
                Symbol::Pipe
                | Symbol::QuestionDot
                | Symbol::QuestionLBracket
                | Symbol::QuestionLParen
                | Symbol::DotLt
                | Symbol::ColonGt
                | Symbol::DotStar
                | Symbol::DotCaretAmp
                | Symbol::DotTildeAmp,
            ) => true,
            TokenKind::Symbol(Symbol::ColonColon) if self.legacy_09_compat => true,
            TokenKind::Identifier if self.text(&tok) == "match" => true,
            TokenKind::Symbol(Symbol::Dot) => {
                let next = self.tokens.get(self.pos + 1).map(|t| t.kind);
                next != Some(TokenKind::Symbol(Symbol::LBrace))
                    && (next == Some(TokenKind::TupleIndex) || tok.span.start == block_end)
            }
            TokenKind::Symbol(
                Symbol::Caret
                | Symbol::Tilde
                | Symbol::Bang
                | Symbol::At
                | Symbol::LParen
                | Symbol::LBracket,
            ) => tok.span.start == block_end,
            TokenKind::Symbol(sym) if sym != Symbol::Minus && infix_form(sym).is_some() => true,
            _ => false,
        }
    }

    fn looks_like_legacy_context_record(&self) -> bool {
        // Only used in `legacy_09_compat` mode (`zil fix --from-09`).
        let mut i = self.pos + 1;
        while self
            .tokens
            .get(i)
            .is_some_and(|t| t.kind == TokenKind::Newline)
        {
            i += 1;
        }
        match self.tokens.get(i) {
            Some(t) if t.kind == TokenKind::Symbol(Symbol::Ellipsis) => true,
            Some(t) if t.kind == TokenKind::Identifier && !keyword(self.text(t)) => {
                self.tokens.get(i + 1).is_some_and(|n| {
                    matches!(n.kind, TokenKind::Symbol(Symbol::Colon | Symbol::Comma))
                })
            }
            _ => false,
        }
    }

    pub(super) fn parse_block_primary(&mut self) -> P<Expr> {
        let start = self.peek().span;
        let kind = if self.labeled_block_ahead() {
            let label = self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?;
            self.expect(Symbol::Colon)?;
            if self.eat(Symbol::At) {
                let path = self.dotted_scope_path()?;
                self.newlines();
                let body = self.block()?;
                ExprKind::Merge {
                    label: Some(label),
                    scope: ScopeRef { path },
                    body,
                }
            } else if self.eat_word("loop") {
                self.newlines();
                ExprKind::Loop {
                    label: Some(label),
                    body: self.block()?,
                }
            } else if self.eat_word("while") {
                let condition = Box::new(self.condition()?);
                self.newlines();
                ExprKind::While {
                    label: Some(label),
                    condition,
                    body: self.block()?,
                }
            } else if self.eat_word("for") {
                let pattern = self.pattern()?;
                self.expect_word("in")?;
                let iterable = Box::new(self.expr(false)?);
                self.newlines();
                ExprKind::For {
                    label: Some(label),
                    pattern,
                    iterable,
                    body: self.block()?,
                }
            } else if self.eat(Symbol::Hash) {
                ExprKind::MetaBlock {
                    label: Some(label),
                    block: self.block()?,
                }
            } else {
                ExprKind::Block {
                    label: Some(label),
                    block: self.block()?,
                }
            }
        } else if self.at(Symbol::LBrace) {
            ExprKind::Block {
                label: None,
                block: self.block()?,
            }
        } else if self.eat_word("if") {
            return self.parse_if_expr(start);
        } else if self.eat_word("while") {
            let condition = Box::new(self.condition()?);
            self.newlines();
            ExprKind::While {
                label: None,
                condition,
                body: self.block()?,
            }
        } else if self.eat_word("for") {
            let pattern = self.pattern()?;
            self.expect_word("in")?;
            let iterable = Box::new(self.expr(false)?);
            self.newlines();
            ExprKind::For {
                label: None,
                pattern,
                iterable,
                body: self.block()?,
            }
        } else if self.eat_word("loop") {
            self.newlines();
            ExprKind::Loop {
                label: None,
                body: self.block()?,
            }
        } else if self.eat_word("trust") {
            self.newlines();
            ExprKind::Unsafe(self.block()?)
        } else if self.eat_word("unsafe") {
            if !self.legacy_09_compat {
                return self.fail(
                    "E-PARSE-LEGACY-UNSAFE",
                    "`unsafe { ... }` has been replaced by `trust { ... }` (run `zil fix` to migrate)",
                );
            }
            self.newlines();
            ExprKind::Unsafe(self.block()?)
        } else if self.eat(Symbol::At) {
            let path = self.dotted_scope_path()?;
            self.newlines();
            ExprKind::Merge {
                label: None,
                scope: ScopeRef { path },
                body: self.block()?,
            }
        } else if self.at_word("sync")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        {
            self.bump();
            ExprKind::SyncBlock {
                block: self.block()?,
            }
        } else if self.at_word("serial")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::At))
        {
            self.bump();
            self.expect(Symbol::At)?;
            let path = self.dotted_scope_path()?;
            self.newlines();
            ExprKind::SerialBlock {
                scope: ScopeRef { path },
                body: self.block()?,
            }
        } else if self.at_word("select") && self.select_brace_ahead() {
            self.parse_select_expr()?
        } else if self.at(Symbol::Hash)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace))
        {
            self.bump();
            ExprKind::MetaBlock {
                label: None,
                block: self.block()?,
            }
        } else {
            return self.fail("E-PARSE-EXPRESSION", "expected a block expression");
        };
        Ok(Expr {
            semantic: Default::default(),
            kind,
            span: self.span_from(start),
        })
    }

    fn parse_if_expr(&mut self, start: Span) -> P<Expr> {
        let condition = Box::new(self.condition()?);
        self.newlines();
        let then_body = self.block()?;
        self.newlines();
        let else_body = if self.eat_word("else") {
            self.newlines();
            let else_start = self.peek().span;
            Some(Box::new(if self.eat_word("if") {
                self.parse_if_expr(else_start)?
            } else {
                let b = self.block()?;
                let bspan = b.span;
                Expr {
                    semantic: Default::default(),
                    kind: ExprKind::Block {
                        label: None,
                        block: b,
                    },
                    span: bspan,
                }
            }))
        } else {
            None
        };
        Ok(Expr {
            semantic: Default::default(),
            kind: ExprKind::If {
                condition,
                then_body,
                else_body,
            },
            span: self.span_from(start),
        })
    }

    fn parse_select_expr(&mut self) -> P<ExprKind> {
        self.bump();
        self.newlines();
        self.expect(Symbol::LBrace)?;
        let arms = self.scoped(false, |p| {
            let mut arms = Vec::new();
            if p.legacy_09_compat {
                p.separators();
            }
            while !p.at(Symbol::RBrace) && p.peek().kind != TokenKind::Eof {
                let arm_start = p.peek().span;
                let pattern = p.pattern()?;
                p.expect(Symbol::Eq)?;
                p.newlines();
                let candidate = p.expr_no_closure(false)?;
                p.expect(Symbol::FatArrow)?;
                p.newlines();
                let handler = p.parse_arm_expr()?;
                if Self::is_block_ended_expr(&handler) {
                    let _ = p.eat(Symbol::Comma);
                } else if !p.at(Symbol::RBrace) {
                    p.field_end()?;
                } else {
                    let _ = p.eat(Symbol::Comma);
                }
                arms.push(SelectArm {
                    pattern,
                    candidate,
                    handler,
                    span: p.span_from(arm_start),
                });
                if p.legacy_09_compat {
                    p.separators();
                }
            }
            p.expect(Symbol::RBrace)?;
            Ok(arms)
        })?;
        Ok(ExprKind::Select { arms })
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
        if self.labeled_block_ahead() {
            return self.parse_block_primary();
        }
        let kind = if self.eat(Symbol::LParen) {
            return self.parenthesized(start);
        } else if self.eat(Symbol::LBracket) {
            self.scoped(true, |p| {
                if p.eat(Symbol::RBracket) {
                    return Ok(ExprKind::Array(Vec::new()));
                }
                let first = p.expr(true)?;
                if p.eat(Symbol::Semicolon) {
                    let length = p.expr(true)?;
                    p.expect(Symbol::RBracket)?;
                    return Ok(ExprKind::ArrayRepeat {
                        value: Box::new(first),
                        length: Box::new(length),
                    });
                }
                let mut values = vec![first];
                while p.eat(Symbol::Comma) {
                    if p.at(Symbol::RBracket) {
                        break;
                    }
                    values.push(p.expr(true)?);
                }
                p.expect(Symbol::RBracket)?;
                Ok(ExprKind::Array(values))
            })?
        } else if self.at(Symbol::LBrace) && record {
            if self.legacy_09_compat && self.looks_like_legacy_context_record() {
                return self.record(None);
            }
            return self.parse_block_primary();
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
        } else if self.at(Symbol::At)
            || self.at_word("if")
            || self.at_word("while")
            || self.at_word("for")
            || self.at_word("loop")
            || self.at_word("trust")
            || self.at_word("unsafe")
        {
            return self.parse_block_primary();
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
                GoBody::Block(self.block()?)
            } else {
                GoBody::Expr(Box::new(self.expr(record)?))
            };
            ExprKind::Go { scope, body }
        } else if record && self.at_word("select") && self.select_brace_ahead() {
            self.parse_select_expr()?
        } else if record
            && ((self.at_word("sync")
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace)))
                || (self.at_word("serial")
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::At))))
        {
            return self.parse_block_primary();
        } else if self.eat_word("return") {
            let value = if self.control_expr_end_ahead() {
                None
            } else {
                Some(Box::new(self.expr(record)?))
            };
            ExprKind::Return(value)
        } else if self.eat_word("break") {
            let label = if self.eat(Symbol::Colon) {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else if self.legacy_09_compat {
                let next = self.peek();
                let after = self
                    .tokens
                    .get(self.pos + 1)
                    .map(|t| t.kind)
                    .unwrap_or(TokenKind::Eof);
                let ends_after_ident = matches!(
                    after,
                    TokenKind::Symbol(Symbol::Semicolon | Symbol::RBrace | Symbol::Comma)
                        | TokenKind::Newline
                        | TokenKind::Eof
                );
                if next.kind == TokenKind::Identifier
                    && !keyword(self.text(&next))
                    && ends_after_ident
                {
                    Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
                } else {
                    None
                }
            } else {
                None
            };
            let value = if self.control_expr_end_ahead() {
                None
            } else {
                Some(Box::new(self.expr(record)?))
            };
            ExprKind::Break { label, value }
        } else if self.eat_word("continue") {
            let label = if self.eat(Symbol::Colon) {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else if self.peek().kind == TokenKind::Identifier {
                if !self.legacy_09_compat {
                    return self.fail(
                        "E-PARSE-LEGACY-LABEL-REF",
                        "label references require a leading colon: write `continue :label;`",
                    );
                }
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else {
                None
            };
            ExprKind::Continue(label)
        } else if self.at(Symbol::Hash) {
            let hash_end = self.bump().span.end;
            if self.peek().span.start != hash_end {
                return self.fail(
                    "E-PARSE-HASH-DISPATCH",
                    "expression `#` must be immediately followed by `(`, `{`, or an extension name `#name { ... }`",
                );
            }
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
                ExprKind::MetaBlock {
                    label: None,
                    block: self.block()?,
                }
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
    fn parse_bracket_index_or_slice(&mut self) -> P<BracketSpec> {
        self.scoped(true, |p| {
            if p.eat(Symbol::DotDot) {
                let end = if !p.at(Symbol::RBracket) {
                    Some(Box::new(p.expr(true)?))
                } else {
                    None
                };
                p.expect(Symbol::RBracket)?;
                return Ok(BracketSpec::Slice {
                    start: None,
                    end,
                    inclusive: false,
                });
            }
            if p.eat(Symbol::DotDotEq) {
                if p.at(Symbol::RBracket) {
                    return p.fail(
                        "E-PARSE-SLICE",
                        "inclusive slice range `..=` requires an upper bound",
                    );
                }
                let end = Some(Box::new(p.expr(true)?));
                p.expect(Symbol::RBracket)?;
                return Ok(BracketSpec::Slice {
                    start: None,
                    end,
                    inclusive: true,
                });
            }
            let saved_range = p.allow_range_infix;
            p.allow_range_infix = false;
            let first = p.expr(true);
            p.allow_range_infix = saved_range;
            let first = first?;
            if p.eat(Symbol::DotDot) {
                let end = if !p.at(Symbol::RBracket) {
                    Some(Box::new(p.expr(true)?))
                } else {
                    None
                };
                p.expect(Symbol::RBracket)?;
                return Ok(BracketSpec::Slice {
                    start: Some(Box::new(first)),
                    end,
                    inclusive: false,
                });
            }
            if p.eat(Symbol::DotDotEq) {
                if p.at(Symbol::RBracket) {
                    return p.fail(
                        "E-PARSE-SLICE",
                        "inclusive slice range `..=` requires an upper bound",
                    );
                }
                let end = Some(Box::new(p.expr(true)?));
                p.expect(Symbol::RBracket)?;
                return Ok(BracketSpec::Slice {
                    start: Some(Box::new(first)),
                    end,
                    inclusive: true,
                });
            }
            p.expect(Symbol::RBracket)?;
            Ok(BracketSpec::Index(Box::new(first)))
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
                match self.parse_bracket_index_or_slice()? {
                    BracketSpec::Index(index) => ChainStep::Index {
                        index,
                        optional: true,
                        span: self.span_from(step_start),
                    },
                    BracketSpec::Slice {
                        start,
                        end,
                        inclusive,
                    } => ChainStep::Slice {
                        start,
                        end,
                        inclusive,
                        optional: true,
                        span: self.span_from(step_start),
                    },
                }
            } else if self.eat(Symbol::LBracket) {
                match self.parse_bracket_index_or_slice()? {
                    BracketSpec::Index(index) => ChainStep::Index {
                        index,
                        optional: false,
                        span: self.span_from(step_start),
                    },
                    BracketSpec::Slice {
                        start,
                        end,
                        inclusive,
                    } => ChainStep::Slice {
                        start,
                        end,
                        inclusive,
                        optional: false,
                        span: self.span_from(step_start),
                    },
                }
            } else if self.eat(Symbol::QuestionLParen) {
                let arguments = self.parse_call_args()?;
                ChainStep::Call {
                    arguments,
                    optional: true,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::LParen) {
                let arguments = self.parse_call_args()?;
                ChainStep::Call {
                    arguments,
                    optional: false,
                    span: self.span_from(step_start),
                }
            } else if self.eat(Symbol::DotLt) {
                let arguments = self.type_args_after_lt()?;
                ChainStep::TypeApply {
                    arguments,
                    span: self.span_from(step_start),
                }
            } else if self.at(Symbol::ColonColon) {
                if self.legacy_09_compat {
                    self.bump();
                    let arguments = self.type_args()?;
                    ChainStep::TypeApply {
                        arguments,
                        span: self.span_from(step_start),
                    }
                } else {
                    return self.fail(
                        "E-PARSE-LEGACY-TURBOFISH",
                        "explicit generic application `::<T>` has been replaced by `.<T>` (run `zil fix` to migrate)",
                    );
                }
            } else if self.eat(Symbol::ColonGt) {
                let (target, target_span) = self.parse_numeric_cast_target()?;
                ChainStep::NumericCast {
                    target,
                    target_span,
                    span: self.span_from(step_start),
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Bang)
                && self.peek().span.start == prev_end
            {
                self.bump();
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
            } else if self.peek().kind == TokenKind::Symbol(Symbol::At)
                && self.peek().span.start == prev_end
            {
                self.bump();
                let sigil_end = self.last.end;
                let scope = self.adjacent_single_scope_ref(sigil_end)?;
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
    fn parse_numeric_cast_target(&mut self) -> P<(String, Span)> {
        let tok = self.peek().clone();
        if tok.kind == TokenKind::Identifier {
            let name = self.text(&tok);
            if matches!(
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
            ) {
                let owned = name.to_owned();
                self.bump();
                return Ok((owned, tok.span));
            }
        }
        self.fail(
            "E-PARSE-NUMERIC-CAST",
            "checked numeric cast `:>` target must be a single built-in numeric type name (i8..isize, u8..usize, f32, f64)",
        )
    }
    pub(super) fn postfix(&mut self, mut object: Expr, record: bool) -> P<Expr> {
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
            if self.at(Symbol::QuestionDot)
                || self.at(Symbol::QuestionLBracket)
                || self.at(Symbol::QuestionLParen)
            {
                return self.optional_chain(object);
            }
            let start = object.span;
            let obj_end = object.span.end;
            let mut recorded_member_span: Option<(Span, Span, Option<Span>)> = None;
            let mut recorded_call_callee: Option<Span> = None;
            let mut recorded_type_apply_callee: Option<Span> = None;
            let kind = if self.eat(Symbol::Dot) {
                let dot_span = self.last;
                self.newlines();
                let member = match self.parse_member_name() {
                    Ok(member) => member,
                    Err(()) if self.recover_incomplete_syntax => {
                        // Opt-in local recovery for trailing-dot member expressions (`p.`,
                        // `make().`, `model.`). `parse_member_name` already emitted the exact
                        // syntax error diagnostic, so validity and safety admission are unchanged.
                        let expr_span = start.join(dot_span);
                        let obj_span = object.span;
                        self.record_incomplete_member(expr_span, obj_span, dot_span);
                        return Ok(Expr {
                            semantic: Default::default(),
                            kind: ExprKind::Member {
                                object: Box::new(object),
                                member: MemberName::Name(String::new()),
                            },
                            span: expr_span,
                        });
                    }
                    Err(()) => return Err(()),
                };
                let member_span = matches!(member, MemberName::Name(_)).then_some(self.last);
                recorded_member_span = Some((object.span, dot_span, member_span));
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
            } else if self.peek().kind == TokenKind::Symbol(Symbol::At)
                && self.peek().span.start == obj_end
            {
                self.bump();
                let sigil_end = self.last.end;
                let scope = self.adjacent_single_scope_ref(sigil_end)?;
                ExprKind::Place {
                    expr: Box::new(object),
                    scope,
                }
            } else if self.eat(Symbol::DotLt) {
                recorded_type_apply_callee = Some(object.span);
                let arguments = self.type_args_after_lt()?;
                ExprKind::TypeApply {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.at(Symbol::ColonColon) {
                if self.legacy_09_compat {
                    self.bump();
                    recorded_type_apply_callee = Some(object.span);
                    let arguments = self.type_args()?;
                    ExprKind::TypeApply {
                        callee: Box::new(object),
                        arguments,
                    }
                } else {
                    return self.fail(
                        "E-PARSE-LEGACY-TURBOFISH",
                        "explicit generic application `::<T>` has been replaced by `.<T>` (run `zil fix` to migrate)",
                    );
                }
            } else if self.eat(Symbol::ColonGt) {
                let (target, target_span) = self.parse_numeric_cast_target()?;
                ExprKind::NumericCast {
                    expr: Box::new(object),
                    target,
                    target_span,
                }
            } else if self.eat(Symbol::LParen) {
                recorded_call_callee = Some(object.span);
                let arguments = self.parse_call_args()?;
                ExprKind::Call {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.eat(Symbol::LBracket) {
                match self.parse_bracket_index_or_slice()? {
                    BracketSpec::Slice {
                        start,
                        end,
                        inclusive,
                    } => ExprKind::Slice {
                        object: Box::new(object),
                        start,
                        end,
                        inclusive,
                    },
                    BracketSpec::Index(index) => ExprKind::Index {
                        object: Box::new(object),
                        index,
                    },
                }
            } else if self.peek().kind == TokenKind::Symbol(Symbol::Bang)
                && self.peek().span.start == obj_end
            {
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
                if self.legacy_09_compat {
                    self.bump();
                    ExprKind::Propagate {
                        expr: Box::new(object),
                    }
                } else {
                    let hint = migration_hint(NodeForm::Propagate)
                        .unwrap_or("propagation `x?` has been replaced by `x!`");
                    return self.fail("E-PARSE-LEGACY-TRY", hint);
                }
            } else if record && self.at(Symbol::LBrace) && value_type_path(&object) {
                object = self.record(Some(object))?;
                continue;
            } else {
                break;
            };
            let expr_span = self.span_from(start);
            if let Some((obj_span, dot_span, member_span)) = recorded_member_span {
                self.record_member(expr_span, obj_span, dot_span, member_span);
            }
            if let Some(callee_span) = recorded_call_callee {
                self.record_call(expr_span, callee_span);
            }
            if let Some(callee_span) = recorded_type_apply_callee {
                self.record_type_apply(expr_span, callee_span);
            }
            object = Expr {
                semantic: Default::default(),
                kind,
                span: expr_span,
            };
            chain_depth += 1;
        }
        Ok(object)
    }
    fn record(&mut self, ty: Option<Expr>) -> P<Expr> {
        let ty_span = ty.as_ref().map(|t| t.span);
        let start = ty_span.unwrap_or_else(|| self.peek().span);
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
                let name_span = p.last;
                let value = if p.eat(Symbol::Colon) {
                    Some(p.expr(true)?)
                } else {
                    p.record_shorthand_pun(name_span);
                    None
                };
                let field_span = p.span_from(start);
                p.record_decl_name(field_span, name_span);
                fields.push(RecordField {
                    name,
                    value,
                    ghost,
                    span: field_span,
                });
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RBrace)?;
            Ok((base, fields))
        })?;
        let expr_span = self.span_from(start);
        if let Some(ty_span) = ty_span {
            self.record_record_type(expr_span, ty_span);
        }
        Ok(Expr {
            semantic: Default::default(),
            kind: ExprKind::Record {
                ty: ty.map(Box::new),
                base,
                fields,
            },
            span: expr_span,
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
