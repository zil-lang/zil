use super::*;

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
    fn pratt(&mut self, min: u8, record: bool) -> P<Expr> {
        self.nested(|p| p.pratt_inner(min, record))
    }
    fn pratt_inner(&mut self, min: u8, record: bool) -> P<Expr> {
        let left = self.prefix(record)?;
        self.pratt_tail(left, min, record)
    }
    fn pratt_tail(&mut self, mut left: Expr, min: u8, record: bool) -> P<Expr> {
        let mut chain_depth = 0usize;
        loop {
            let token = self.peek();
            if self.type_const_expression
                && matches!(
                    token.kind,
                    TokenKind::Symbol(Symbol::Gt | Symbol::GtEq | Symbol::Shr)
                )
            {
                break;
            }
            let Some((precedence, op)) = binary(token.kind) else {
                break;
            };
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
            if precedence == 4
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
            if precedence == 5
                && matches!(
                    left.kind,
                    ExprKind::Binary {
                        op: BinaryOp::Range,
                        ..
                    }
                )
            {
                return self.fail("E-PARSE-RANGE-CHAIN", "range operators do not associate");
            }
            self.bump();
            self.newlines();
            if matches!(op, InfixOp::Pipeline) && self.closure_ahead() {
                return self.fail(
                    "E-PARSE-PIPE-LAMBDA",
                    "a pipeline lambda target must be parenthesized",
                );
            }
            let right = self.pratt(precedence + 1, record)?;
            let span = left.span.join(right.span);
            left = Expr {
                semantic: Default::default(),
                kind: match op {
                    InfixOp::Binary(op) => ExprKind::Binary {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    InfixOp::Xor => ExprKind::Xor {
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    InfixOp::Pipeline => ExprKind::Pipeline {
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
        enum PrefixKind {
            Not,
            Neg,
            Deref,
            Borrow,
            Give,
        }
        let op = match self.peek().kind {
            TokenKind::Symbol(Symbol::Bang | Symbol::Tilde) => Some(PrefixKind::Not),
            TokenKind::Symbol(Symbol::Minus) => Some(PrefixKind::Neg),
            TokenKind::Symbol(Symbol::Star) => Some(PrefixKind::Deref),
            TokenKind::Symbol(Symbol::Amp) => Some(PrefixKind::Borrow),
            _ if self.at_word("give") => Some(PrefixKind::Give),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            if matches!(op, PrefixKind::Borrow | PrefixKind::Give) {
                self.newlines();
            }
            let unique = if matches!(op, PrefixKind::Borrow) && self.eat_word("mut") {
                self.newlines();
                true
            } else {
                false
            };
            let operand = Box::new(self.nested(|p| p.prefix(record))?);
            let kind = match op {
                PrefixKind::Not => ExprKind::Not { expr: operand },
                PrefixKind::Neg => ExprKind::Neg { expr: operand },
                PrefixKind::Deref => ExprKind::Deref { expr: operand },
                PrefixKind::Borrow => ExprKind::Borrow {
                    expr: operand,
                    unique,
                },
                PrefixKind::Give => ExprKind::Give { expr: operand },
            };
            return Ok(Expr {
                semantic: Default::default(),
                kind,
                span: self.span_from(start),
            });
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
            } else {
                return self.fail("E-PARSE-HASH-DISPATCH", "expression `#` must be immediately followed on the same logical line by `(` or `{`");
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
            let start = object.span;
            let kind = if self.eat(Symbol::Dot) {
                self.newlines();
                let member = if self.peek().kind == TokenKind::TupleIndex {
                    let token = self.bump();
                    let digits = self.text(&token).replace('_', "");
                    let Ok(index) = digits.parse() else {
                        return self.fail("E-PARSE-TUPLE-INDEX", "tuple index is too large");
                    };
                    MemberName::TupleIndex(index)
                } else {
                    MemberName::Name(
                        self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?,
                    )
                };
                ExprKind::Member {
                    object: Box::new(object),
                    member,
                }
            } else if self.eat(Symbol::ColonColon) {
                let arguments = self.type_args()?;
                ExprKind::TypeApply {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.eat(Symbol::LParen) {
                let arguments = self.scoped(true, |p| {
                    let mut values = Vec::new();
                    while !p.at(Symbol::RParen) {
                        let start = p.peek().span;
                        let spread = p.eat(Symbol::Ellipsis);
                        let value = p.expr(true)?;
                        values.push(Argument {
                            spread,
                            value,
                            span: p.span_from(start),
                        });
                        if !p.eat(Symbol::Comma) {
                            break;
                        }
                    }
                    p.expect(Symbol::RParen)?;
                    Ok(values)
                })?;
                ExprKind::Call {
                    callee: Box::new(object),
                    arguments,
                }
            } else if self.eat(Symbol::LBracket) {
                let (first, second, slice) = self.scoped(true, |p| {
                    let first = if p.at(Symbol::DotDot) {
                        None
                    } else {
                        Some(Box::new(p.pratt(6, true)?))
                    };
                    let slice = p.eat(Symbol::DotDot);
                    let second = if slice && !p.at(Symbol::RBracket) {
                        Some(Box::new(p.pratt(6, true)?))
                    } else {
                        None
                    };
                    p.expect(Symbol::RBracket)?;
                    Ok((first, second, slice))
                })?;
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
            } else if self.eat(Symbol::Question) {
                ExprKind::Propagate {
                    expr: Box::new(object),
                }
            } else if record && self.at(Symbol::LBrace) && value_type_path(&object) {
                object = self.record(Some(object))?;
                continue;
            } else if self.at(Symbol::Bang) && expression_path(&object).is_some() {
                let path = expression_path(&object).expect("checked above");
                self.bump();
                let tree = self.token_tree()?;
                ExprKind::SyntaxExt { path, tree }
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
                let name = p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?;
                let value = if p.eat(Symbol::Colon) {
                    Some(p.expr(true)?)
                } else {
                    None
                };
                fields.push(RecordField {
                    name,
                    value,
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
enum InfixOp {
    Pipeline,
    Xor,
    Binary(BinaryOp),
}

fn binary(kind: TokenKind) -> Option<(u8, InfixOp)> {
    let TokenKind::Symbol(symbol) = kind else {
        return None;
    };
    Some(match symbol {
        Symbol::Pipe => (1, InfixOp::Pipeline),
        Symbol::BarBar => (2, InfixOp::Binary(BinaryOp::Or)),
        Symbol::AmpAmp => (3, InfixOp::Binary(BinaryOp::And)),
        Symbol::EqEq => (4, InfixOp::Binary(BinaryOp::Equal)),
        Symbol::BangEq => (4, InfixOp::Binary(BinaryOp::NotEqual)),
        Symbol::Lt => (4, InfixOp::Binary(BinaryOp::Less)),
        Symbol::LtEq => (4, InfixOp::Binary(BinaryOp::LessEqual)),
        Symbol::Gt => (4, InfixOp::Binary(BinaryOp::Greater)),
        Symbol::GtEq => (4, InfixOp::Binary(BinaryOp::GreaterEqual)),
        Symbol::DotDot => (5, InfixOp::Binary(BinaryOp::Range)),
        Symbol::DotDotEq => (5, InfixOp::Binary(BinaryOp::RangeInclusive)),
        Symbol::Bar => (6, InfixOp::Binary(BinaryOp::BitOr)),
        Symbol::Caret | Symbol::BarCaret => (7, InfixOp::Xor),
        Symbol::Amp => (8, InfixOp::Binary(BinaryOp::BitAnd)),
        Symbol::Shl => (9, InfixOp::Binary(BinaryOp::ShiftLeft)),
        Symbol::Shr => (9, InfixOp::Binary(BinaryOp::ShiftRight)),
        Symbol::Plus => (10, InfixOp::Binary(BinaryOp::Add)),
        Symbol::Minus => (10, InfixOp::Binary(BinaryOp::Subtract)),
        Symbol::PlusWrapping => (10, InfixOp::Binary(BinaryOp::AddWrapping)),
        Symbol::MinusWrapping => (10, InfixOp::Binary(BinaryOp::SubtractWrapping)),
        Symbol::Star => (11, InfixOp::Binary(BinaryOp::Multiply)),
        Symbol::Slash => (11, InfixOp::Binary(BinaryOp::Divide)),
        Symbol::Percent => (11, InfixOp::Binary(BinaryOp::Remainder)),
        Symbol::StarWrapping => (11, InfixOp::Binary(BinaryOp::MultiplyWrapping)),
        _ => return None,
    })
}
