use super::*;

impl Parser<'_> {
    /// Only closure bodies are value-producing blocks. Keep ordinary Block
    /// parsing unchanged, then turn reachable tail paths into explicit returns.
    pub(super) fn closure_block(&mut self) -> P<Block> {
        let mut body = self.block(true)?;
        self.closure_tail(&mut body)?;
        Ok(body)
    }

    fn closure_tail(&mut self, body: &mut Block) -> P<()> {
        self.nested(|p| {
            let closing = Span::new(body.span.file, body.span.end - 1, body.span.end - 1);
            let Some(last) = body.statements.last_mut() else {
                body.statements.push(Stmt {
                    semantic: Default::default(),
                    kind: StmtKind::Return(None),
                    span: closing,
                });
                return Ok(());
            };
            let after_value = match &last.kind {
                StmtKind::Expression(value) => value.span.end,
                _ => last.span.end,
            };
            let first = p.tokens.partition_point(|t| t.span.start < after_value);
            let discarded = p.tokens[first..]
                .iter()
                .take_while(|t| t.span.start < body.span.end)
                .any(|t| t.kind == TokenKind::Symbol(Symbol::Semicolon));
            if !discarded {
                match &mut last.kind {
                    StmtKind::Expression(_) => {
                        let StmtKind::Expression(value) =
                            std::mem::replace(&mut last.kind, StmtKind::Return(None))
                        else {
                            unreachable!("matched expression")
                        };
                        last.kind = StmtKind::Return(Some(value));
                        return Ok(());
                    }
                    StmtKind::If { .. } => return p.closure_tail_if(last),
                    _ => {}
                }
            }
            // Explicitly terminated paths have no Unit continuation. This also
            // covers match arms that all return, without making match a value
            // expression or changing the ordinary block tail rules.
            if !p.closure_path_ends(last)? {
                body.statements.push(Stmt {
                    semantic: Default::default(),
                    kind: StmtKind::Return(None),
                    span: closing,
                });
            }
            Ok(())
        })
    }

    fn closure_path_ends(&mut self, statement: &Stmt) -> P<bool> {
        self.nested(|p| {
            Ok(match &statement.kind {
                StmtKind::Return(_) | StmtKind::Break(_) | StmtKind::Continue(_) => true,
                StmtKind::Unsafe(body) => p.closure_block_ends(body)?,
                StmtKind::If {
                    then_body,
                    else_body: Some(other),
                    ..
                } => {
                    p.closure_block_ends(then_body)?
                        && match other {
                            ElseBranch::Block(body) => p.closure_block_ends(body)?,
                            ElseBranch::If(statement) => p.closure_path_ends(statement)?,
                        }
                }
                StmtKind::Expression(expr) => p.closure_expr_ends(expr)?,
                _ => false,
            })
        })
    }

    fn closure_expr_ends(&mut self, expr: &Expr) -> P<bool> {
        self.nested(|p| match &expr.kind {
            ExprKind::Return(_) | ExprKind::Break(_) | ExprKind::Continue(_) => Ok(true),
            ExprKind::Group(inner) => p.closure_expr_ends(inner),
            ExprKind::Match { arms, .. } => {
                if arms.is_empty() {
                    return Ok(false);
                }
                for arm in arms {
                    let ends = match &arm.body {
                        ArrowBody::Block(body) => p.closure_block_ends(body)?,
                        ArrowBody::ValueBlock { tail, .. } | ArrowBody::Expression(tail) => {
                            p.closure_expr_ends(tail)?
                        }
                    };
                    if !ends {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        })
    }

    fn closure_block_ends(&mut self, body: &Block) -> P<bool> {
        match body.statements.last() {
            Some(statement) => self.closure_path_ends(statement),
            None => Ok(false),
        }
    }

    fn closure_tail_if(&mut self, statement: &mut Stmt) -> P<()> {
        self.nested(|p| {
            let StmtKind::If {
                then_body,
                else_body,
                ..
            } = &mut statement.kind
            else {
                unreachable!("tail branch is an if statement")
            };
            p.closure_tail(then_body)?;
            match else_body {
                Some(ElseBranch::Block(body)) => p.closure_tail(body)?,
                Some(ElseBranch::If(nested)) => p.closure_tail_if(nested)?,
                None => {
                    let span =
                        Span::new(statement.span.file, statement.span.end, statement.span.end);
                    *else_body = Some(ElseBranch::Block(Block {
                        statements: vec![Stmt {
                            semantic: Default::default(),
                            kind: StmtKind::Return(None),
                            span,
                        }],
                        span,
                    }));
                }
            }
            Ok(())
        })
    }

    pub(super) fn block(&mut self, arrow: bool) -> P<Block> {
        self.nested(|p| {
            let start = p.expect(Symbol::LBrace)?.span;
            p.scoped(false, |p| {
                let mut statements = Vec::new();
                p.separators();
                while !p.at(Symbol::RBrace) && p.peek().kind != TokenKind::Eof {
                    let before = p.pos;
                    if arrow && p.peek().kind == TokenKind::Identifier
                        && p.tokens.get(p.pos + 1).is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon)) {
                        let _: P<()> = p.fail("E-PARSE-RECORD-BLOCK", "`=> { ... }` is a statement block; parenthesize a record expression as `=> ({ ... })`");
                        p.recover(before, true);
                    } else {
                        match p.statement() {
                            Ok(stmt) => statements.push(stmt),
                            Err(()) => p.recover(before, true),
                        }
                    }
                    p.separators();
                }
                p.expect(Symbol::RBrace)?;
                Ok(Block { statements, span: p.span_from(start) })
            })
        })
    }
    pub(super) fn statement(&mut self) -> P<Stmt> {
        self.nested(|p| p.statement_inner())
    }
    fn statement_inner(&mut self) -> P<Stmt> {
        let start = self.peek().span;
        if self.at(Symbol::Hash)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBracket))
        {
            return self.fail(
                "E-PARSE-ATTRIBUTE-ATTACHMENT",
                "attributes cannot attach to an executable statement",
            );
        }
        if self.in_quote() && self.quote_list_hole_ahead()? {
            self.quote_hole(QuoteHoleKind::StmtList)?;
            self.end()?;
            return Ok(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression(self.quote_dummy(self.span_from(start))),
                span: self.span_from(start),
            });
        }
        let kind = if self.at_word("let") || self.at_word("var") {
            let mutable = self.eat_word("var");
            if !mutable {
                self.expect_word("let")?;
            }
            let pattern = self.pattern()?;
            let ty = if self.eat(Symbol::Colon) {
                Some(self.ty()?)
            } else {
                None
            };
            self.expect(Symbol::Eq)?;
            self.newlines();
            let value = self.expr(true)?;
            self.end()?;
            StmtKind::Binding {
                mutable,
                pattern,
                ty,
                value,
            }
        } else if self.eat_word("return") {
            let value = if self.end_ahead() {
                None
            } else {
                Some(self.expr(true)?)
            };
            self.end()?;
            StmtKind::Return(value)
        } else if self.eat_word("yield") {
            let value = self.expr(true)?;
            self.end()?;
            StmtKind::Yield(value)
        } else if self.eat_word("break") {
            let label = if self.peek().kind == TokenKind::Identifier {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else {
                None
            };
            self.end()?;
            StmtKind::Break(label)
        } else if self.eat_word("continue") {
            let label = if self.peek().kind == TokenKind::Identifier {
                Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?)
            } else {
                None
            };
            self.end()?;
            StmtKind::Continue(label)
        } else if self.eat_word("defer") {
            self.newlines();
            let body = self.block(false)?;
            let span = body.span;
            // §7.1. The registration owns an ordinary lexical closure. Its
            // expression receives the same declaration and capture coordinates
            // as any authored closure. Do not turn its last statement into a return.
            self.synthetic_nodes(3, span)?;
            let action = Expr {
                kind: ExprKind::Closure {
                    context: Default::default(),
                    move_capture: false,
                    params: Vec::new(),
                    return_type: Some(TypeRef {
                        kind: TypeKind::Tuple(Vec::new()),
                        span,
                    }),
                    body: ArrowBody::Block(body),
                },
                span,
                semantic: Default::default(),
            };
            StmtKind::Defer(Block {
                statements: vec![Stmt {
                    kind: StmtKind::Expression(action),
                    span,
                    semantic: Default::default(),
                }],
                span,
            })
        } else if self.eat_word("if") {
            let condition = self.condition()?;
            self.newlines();
            let then_body = self.block(false)?;
            self.newlines();
            let else_body = if self.eat_word("else") {
                self.newlines();
                Some(if self.at_word("if") {
                    ElseBranch::If(Box::new(self.statement()?))
                } else {
                    ElseBranch::Block(self.block(false)?)
                })
            } else {
                None
            };
            StmtKind::If {
                condition,
                then_body,
                else_body,
            }
        } else if self.peek().kind == TokenKind::Identifier
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Colon))
            && self.tokens.get(self.pos + 2).is_some_and(|t| {
                t.kind == TokenKind::Identifier
                    && matches!(t.text(&self.source.text), "while" | "for" | "loop")
            })
        {
            let label = Some(self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?);
            self.expect(Symbol::Colon)?;
            if self.eat_word("while") {
                let condition = self.condition()?;
                self.newlines();
                let body = self.block(false)?;
                StmtKind::While {
                    label,
                    condition,
                    body,
                }
            } else if self.eat_word("for") {
                let pattern = self.pattern()?;
                self.expect_word("in")?;
                let iterable = self.expr(false)?;
                self.newlines();
                let body = self.block(false)?;
                StmtKind::For {
                    label,
                    pattern,
                    iterable,
                    body,
                }
            } else {
                self.expect_word("loop")?;
                self.newlines();
                StmtKind::Loop {
                    label,
                    body: self.block(false)?,
                }
            }
        } else if self.eat_word("while") {
            let condition = self.condition()?;
            self.newlines();
            let body = self.block(false)?;
            StmtKind::While {
                label: None,
                condition,
                body,
            }
        } else if self.eat_word("for") {
            let pattern = self.pattern()?;
            self.expect_word("in")?;
            let iterable = self.expr(false)?;
            self.newlines();
            let body = self.block(false)?;
            StmtKind::For {
                label: None,
                pattern,
                iterable,
                body,
            }
        } else if self.eat_word("loop") {
            self.newlines();
            StmtKind::Loop {
                label: None,
                body: self.block(false)?,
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
            let expr_span = self.span_from(start);
            StmtKind::Expression(Expr {
                kind: ExprKind::Match {
                    value: Box::new(value),
                    arms,
                },
                span: expr_span,
                semantic: Default::default(),
            })
        } else if self.at_word("with") {
            return self.fail(
                "E-PARSE-WITH-REMOVED",
                "`with x = expr { ... }` has been removed; use a lexical block `{ let x = expr; ... }` (`with` is reserved for contract clauses)",
            );
        } else if self.eat_word("unsafe") {
            self.newlines();
            StmtKind::Unsafe(self.block(false)?)
        } else if self.at_word("fn") {
            return self.fail("E-PARSE-NESTED-NAMED-FN", "named functions may not be declared in a statement block; use a module function or an anonymous closure");
        } else if self.meta_statement_ahead() {
            StmtKind::Meta(self.meta_statement()?)
        } else {
            let target = self.expr(true)?;
            enum AssignKind {
                Op(AssignOp),
                Xor,
                Coalesce,
            }
            if self.at(Symbol::CaretEq)
                || (self.at(Symbol::Eq)
                    && matches!(target.kind, ExprKind::Borrow { unique: false, .. })
                    && target.span.end == self.peek().span.start)
            {
                let hint =
                    crate::syntax_table::migration_hint(crate::syntax_table::NodeForm::XorAssign)
                        .unwrap_or("`^=` has been replaced by `|^=`");
                return self.fail("E-PARSE-LEGACY-XOR-ASSIGN", hint);
            }
            let assignment = match self.peek().kind {
                TokenKind::Symbol(Symbol::Eq) => Some(AssignKind::Op(AssignOp::Set)),
                TokenKind::Symbol(Symbol::PlusEq) => Some(AssignKind::Op(AssignOp::Add)),
                TokenKind::Symbol(Symbol::MinusEq) => Some(AssignKind::Op(AssignOp::Subtract)),
                TokenKind::Symbol(Symbol::StarEq) => Some(AssignKind::Op(AssignOp::Multiply)),
                TokenKind::Symbol(Symbol::SlashEq) => Some(AssignKind::Op(AssignOp::Divide)),
                TokenKind::Symbol(Symbol::PercentEq) => Some(AssignKind::Op(AssignOp::Remainder)),
                TokenKind::Symbol(Symbol::AmpEq) => Some(AssignKind::Op(AssignOp::BitAnd)),
                TokenKind::Symbol(Symbol::BarEq) => Some(AssignKind::Op(AssignOp::BitOr)),
                TokenKind::Symbol(Symbol::BarCaretEq) => Some(AssignKind::Xor),
                TokenKind::Symbol(Symbol::QuestionQuestionEq) => Some(AssignKind::Coalesce),
                _ => None,
            };
            let result = if let Some(kind) = assignment {
                self.bump();
                self.newlines();
                let value = self.expr(true)?;
                match kind {
                    AssignKind::Op(op) => StmtKind::Assign { target, op, value },
                    AssignKind::Xor => StmtKind::XorAssign { target, value },
                    AssignKind::Coalesce => StmtKind::CoalesceAssign { target, value },
                }
            } else {
                StmtKind::Expression(target)
            };
            self.end()?;
            result
        };
        Ok(Stmt {
            semantic: Default::default(),
            kind,
            span: self.span_from(start),
        })
    }
    fn end_ahead(&mut self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Newline
                | TokenKind::Eof
                | TokenKind::Symbol(Symbol::Semicolon | Symbol::RBrace)
        )
    }
    fn condition(&mut self) -> P<Condition> {
        if self.eat_word("let") {
            let pattern = self.pattern()?;
            self.expect(Symbol::Eq)?;
            self.newlines();
            Ok(Condition::Let {
                pattern,
                value: self.expr(false)?,
            })
        } else {
            Ok(Condition::Expression(self.expr(false)?))
        }
    }
    pub(super) fn pattern(&mut self) -> P<Pattern> {
        self.nested(|p| {
            let start = p.peek().span;
            let kind = if p.at(Symbol::Dollar) && p.in_quote() {
                PatternKind::Name(p.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?)
            } else if let Some(value) = p.literal() {
                PatternKind::Literal(value)
            } else if p.eat_word("_") {
                PatternKind::Wildcard
            } else if p.at_word("ref") {
                let hint = crate::syntax_table::migration_hint(
                    crate::syntax_table::NodeForm::BindRefShared,
                )
                .unwrap_or(
                    "pattern `ref p` / `ref mut p` has been replaced by postfix `p^` / `p~`",
                );
                return p.fail("E-PARSE-LEGACY-REF-PAT", hint);
            } else if p.at(Symbol::Amp) || p.at(Symbol::AmpAmp) {
                return p.fail(
                    "E-PARSE-LEGACY-DEREF-PAT",
                    "prefix `&p` / `&mut p` patterns have been replaced by postfix `p^` / `p~`",
                );
            } else if p.eat(Symbol::Dot) {
                let is_error = if p.eat_word("ok") {
                    false
                } else if p.eat_word("err") {
                    true
                } else {
                    return p.fail("E-PARSE-PATTERN", "expected .ok(pattern) or .err(pattern)");
                };
                p.expect(Symbol::LParen)?;
                let pattern = Box::new(p.pattern()?);
                p.expect(Symbol::RParen)?;
                PatternKind::ErrorArm { is_error, pattern }
            } else if p.eat(Symbol::LParen) {
                PatternKind::Tuple(p.pattern_list()?)
            } else {
                let path = p.qualified()?;
                if p.eat(Symbol::LParen) {
                    PatternKind::Constructor {
                        path,
                        arguments: p.pattern_list()?,
                    }
                } else if p.eat(Symbol::LBrace) {
                    let (fields, rest) = p.scoped(true, |p| {
                        let mut fields = Vec::new();
                        let mut rest = false;
                        p.newlines();
                        while !p.at(Symbol::RBrace) {
                            if p.eat(Symbol::DotDot) {
                                rest = true;
                                p.newlines();
                                let _ = p.eat(Symbol::Comma);
                                p.newlines();
                                break;
                            }
                            let start = p.peek().span;
                            let name =
                                p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?;
                            let pattern = if p.eat(Symbol::Colon) {
                                p.pattern()?
                            } else {
                                Pattern {
                                    kind: PatternKind::Name(name.clone()),
                                    span: p.span_from(start),
                                }
                            };
                            fields.push(RecordPatternField {
                                name,
                                pattern,
                                span: p.span_from(start),
                            });
                            p.newlines();
                            if !p.eat(Symbol::Comma) {
                                break;
                            }
                            p.newlines();
                        }
                        p.expect(Symbol::RBrace)?;
                        Ok((fields, rest))
                    })?;
                    PatternKind::RecordConstructor { path, fields, rest }
                } else if path.len() == 1 {
                    PatternKind::Name(path.into_iter().next().expect("nonempty path"))
                } else {
                    return p.fail(
                        "E-PARSE-PATTERN",
                        "qualified patterns require a constructor argument list",
                    );
                }
            };
            let mut pat = Pattern {
                kind,
                span: p.span_from(start),
            };
            loop {
                if p.eat(Symbol::Caret) {
                    pat = Pattern {
                        kind: PatternKind::BindRef {
                            unique: false,
                            pattern: Box::new(pat),
                        },
                        span: p.span_from(start),
                    };
                } else if p.eat(Symbol::Tilde) {
                    pat = Pattern {
                        kind: PatternKind::BindRef {
                            unique: true,
                            pattern: Box::new(pat),
                        },
                        span: p.span_from(start),
                    };
                } else if p.eat(Symbol::Question) {
                    pat = Pattern {
                        kind: PatternKind::BindSome {
                            pattern: Box::new(pat),
                        },
                        span: p.span_from(start),
                    };
                } else {
                    break;
                }
            }
            Ok(pat)
        })
    }
    fn pattern_list(&mut self) -> P<Vec<Pattern>> {
        self.scoped(true, |p| {
            let mut values = Vec::new();
            while !p.at(Symbol::RParen) {
                values.push(p.pattern()?);
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RParen)?;
            Ok(values)
        })
    }
    fn formal_stmt_kind_ahead(&mut self) -> Option<FormalStmtKind> {
        if !self.at(Symbol::Hash) {
            return None;
        }
        let next = self.tokens.get(self.pos + 1)?;
        if next.kind != TokenKind::Identifier {
            return None;
        }
        match next.text(&self.source.text) {
            "proof" => Some(FormalStmtKind::Proof),
            "invariant" => Some(FormalStmtKind::Invariant),
            "assert" => Some(FormalStmtKind::Assert),
            "reason" => Some(FormalStmtKind::Reason),
            "decreases" => Some(FormalStmtKind::Decreases),
            "ghost" => Some(FormalStmtKind::Ghost),
            _ => None,
        }
    }
    fn meta_statement_ahead(&mut self) -> bool {
        self.at(Symbol::Hash)
            && (self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| matches!(t.text(&self.source.text), "if" | "for" | "emit"))
                || self.formal_stmt_kind_ahead().is_some())
    }
    fn meta_statement(&mut self) -> P<MetaStatement> {
        let start = self.expect(Symbol::Hash)?.span;
        if let Some(kind) = self.formal_stmt_kind_ahead_after_hash() {
            self.bump();
            self.has_formal_or_ghost = true;
            let (raw, end_span) = self.scan_formal_raw(true)?;
            return Ok(MetaStatement::Formal(FormalStmt {
                kind,
                raw,
                span: Span::new(start.file, start.start, end_span.end),
            }));
        }
        if self.eat_word("if") {
            let condition = self.meta_condition()?;
            self.newlines();
            let then_body = self.block(false)?;
            self.newlines();
            let else_body = if self.eat_word("else") {
                self.newlines();
                Some(self.block(false)?)
            } else {
                None
            };
            Ok(MetaStatement::If {
                condition,
                then_body,
                else_body,
            })
        } else if self.eat_word("for") {
            let (binding, iterable) = self.meta_iteration()?;
            self.newlines();
            let body = self.block(false)?;
            Ok(MetaStatement::For {
                binding,
                iterable,
                body,
            })
        } else if self.eat_word("emit") {
            let value = self.expr(true)?;
            self.end()?;
            Ok(MetaStatement::Emit(value))
        } else {
            self.fail("E-PARSE-HASH-DISPATCH", "invalid compile-time statement")
        }
    }
    fn formal_stmt_kind_ahead_after_hash(&self) -> Option<FormalStmtKind> {
        let cur = self.tokens.get(self.pos)?;
        if cur.kind != TokenKind::Identifier {
            return None;
        }
        match cur.text(&self.source.text) {
            "proof" => Some(FormalStmtKind::Proof),
            "invariant" => Some(FormalStmtKind::Invariant),
            "assert" => Some(FormalStmtKind::Assert),
            "reason" => Some(FormalStmtKind::Reason),
            "decreases" => Some(FormalStmtKind::Decreases),
            "ghost" => Some(FormalStmtKind::Ghost),
            _ => None,
        }
    }
    pub(super) fn meta_condition(&mut self) -> P<Expr> {
        self.expect(Symbol::LParen)?;
        self.scoped(true, |p| {
            let value = p.expr(true)?;
            p.expect(Symbol::RParen)?;
            Ok(value)
        })
    }
    pub(super) fn meta_iteration(&mut self) -> P<(String, Expr)> {
        self.expect(Symbol::LParen)?;
        self.scoped(true, |p| {
            let binding = p.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
            p.expect_word("in")?;
            let value = p.expr(true)?;
            p.expect(Symbol::RParen)?;
            Ok((binding, value))
        })
    }
}
