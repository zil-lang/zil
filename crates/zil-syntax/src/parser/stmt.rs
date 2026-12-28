use super::*;

#[allow(clippy::large_enum_variant)]
pub(super) enum BlockItem {
    Stmt(Stmt),
    Tail(Expr),
}

impl Parser<'_> {
    /// Unified `BlockExpr = "{", { Statement | MetaStatement }, [ Expr ], "}"`.
    pub(super) fn block(&mut self) -> P<Block> {
        self.nested(|p| {
            let start = p.expect(Symbol::LBrace)?.span;
            p.scoped(false, |p| {
                let mut statements = Vec::new();
                let mut tail = None;
                if p.legacy_09_compat {
                    p.newlines();
                }
                while !p.at(Symbol::RBrace) && p.peek().kind != TokenKind::Eof {
                    let before = p.pos;
                    match p.parse_stmt_item(true) {
                        Ok(BlockItem::Stmt(stmt)) => statements.push(stmt),
                        Ok(BlockItem::Tail(expr)) => {
                            tail = Some(Box::new(expr));
                            if p.legacy_09_compat {
                                p.newlines();
                            }
                            break;
                        }
                        Err(()) => p.recover(before, true),
                    }
                    if p.legacy_09_compat {
                        p.newlines();
                    }
                }
                let span = if p.expect(Symbol::RBrace).is_err() {
                    if p.recover_incomplete_syntax && p.peek().kind == TokenKind::Eof {
                        p.last = p.peek().span;
                        p.span_from(start)
                    } else {
                        return Err(());
                    }
                } else {
                    p.span_from(start)
                };
                Ok(Block {
                    statements,
                    tail,
                    span,
                })
            })
        })
    }

    pub(super) fn parse_stmt_item(&mut self, in_block: bool) -> P<BlockItem> {
        self.nested(|p| p.parse_stmt_item_inner(in_block))
    }

    fn parse_stmt_item_inner(&mut self, in_block: bool) -> P<BlockItem> {
        let start = self.peek().span;
        if self.at(Symbol::Semicolon) {
            let tok = self.bump();
            if !self.legacy_09_compat {
                self.warn(
                    "W-PARSE-REDUNDANT-SEMICOLON",
                    tok.span,
                    "redundant empty semicolon `;`",
                );
            }
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Empty,
                span: tok.span,
            }));
        }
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
            let _ = self.eat(Symbol::Semicolon);
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression {
                    expr: self.quote_dummy(self.span_from(start)),
                    has_semi: true,
                },
                span: self.span_from(start),
            }));
        }
        if self.at_word("let") || self.at_word("var") {
            let mutable = self.eat_word("var");
            if !mutable {
                self.expect_word("let")?;
            }
            let pattern = self.pattern()?;
            let mut consumed_eq = false;
            let ty = if self.eat(Symbol::Colon) {
                let (t, eq) = self.ty_before_binding_eq()?;
                consumed_eq = eq;
                Some(t)
            } else {
                None
            };
            if !consumed_eq {
                self.expect(Symbol::Eq)?;
            }
            self.newlines();
            let value = self.expr(true)?;
            if !self.expr_ends_in_incomplete_member(&value) || self.at(Symbol::Semicolon) {
                self.end()?;
            }
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Binding {
                    mutable,
                    pattern,
                    ty,
                    value,
                },
                span: self.span_from(start),
            }));
        }
        // Canonical explicit discard statement: `_ = expr;`
        if self.at_word("_")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Eq))
        {
            self.bump();
            self.expect(Symbol::Eq)?;
            self.newlines();
            let value = self.expr(true)?;
            self.end()?;
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Discard(value),
                span: self.span_from(start),
            }));
        }
        if self.eat_word("defer") {
            self.newlines();
            let body = self.block()?;
            let span = body.span;
            // The registration owns an ordinary lexical closure returning `()`.
            self.synthetic_nodes(3, span)?;
            let body_expr = Expr {
                kind: ExprKind::Block {
                    label: None,
                    block: body,
                },
                span,
                semantic: Default::default(),
            };
            let action = Expr {
                kind: ExprKind::Closure {
                    context: Default::default(),
                    move_capture: false,
                    params: Vec::new(),
                    return_type: Some(TypeRef {
                        kind: TypeKind::Tuple(Vec::new()),
                        span,
                    }),
                    body: Box::new(body_expr),
                },
                span,
                semantic: Default::default(),
            };
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Defer(Block {
                    statements: vec![Stmt {
                        kind: StmtKind::Expression {
                            expr: action,
                            has_semi: true,
                        },
                        span,
                        semantic: Default::default(),
                    }],
                    tail: None,
                    span,
                }),
                span: self.span_from(start),
            }));
        }
        if self.at_word("yield") {
            if !self.legacy_09_compat {
                return self.fail(
                    "E-PARSE-RETIRED-YIELD",
                    "`yield` has been removed; use a tail expression in `#{ ... }` or labeled `break :label value;`",
                );
            }
            self.bump();
            let value = self.expr(true)?;
            let _ = self.eat(Symbol::Semicolon);
            return Ok(BlockItem::Tail(value));
        }
        if self.at_word("with") {
            return self.fail(
                "E-PARSE-WITH-REMOVED",
                "`with x = expr { ... }` has been removed; use a lexical block `{ let x = expr; ... }` (`with` is reserved for contract clauses)",
            );
        }
        if self.at_word("fn") {
            return self.fail(
                "E-PARSE-NESTED-NAMED-FN",
                "named functions may not be declared in a statement block; use a module function or an anonymous closure",
            );
        }
        if self.meta_statement_ahead() {
            let meta = self.meta_statement()?;
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Meta(meta),
                span: self.span_from(start),
            }));
        }
        if self.at_word("match") && !self.legacy_09_compat {
            return self.fail(
                "E-PARSE-LEGACY-MATCH",
                "prefix `match value { ... }` has been replaced by postfix `value match { ... }` (run `zil fix` to migrate)",
            );
        }
        // Block-keyword-headed expression: terminates cleanly at `}` without `;`
        // unless followed by a safe continuation operator.
        if self.block_expr_ahead() {
            let expr = self.parse_block_primary()?;
            if self.safe_block_continuation_ahead(expr.span.end) {
                let expr = self.postfix(expr, true)?;
                let expr = self.pratt_tail(expr, 0, true)?;
                return self.finish_expr_or_assign(start, expr, in_block);
            }
            if self.eat(Symbol::Semicolon) {
                return Ok(BlockItem::Stmt(Stmt {
                    semantic: Default::default(),
                    kind: StmtKind::Expression {
                        expr,
                        has_semi: true,
                    },
                    span: self.span_from(start),
                }));
            }
            if in_block && self.at(Symbol::RBrace) {
                return Ok(BlockItem::Tail(expr));
            }
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression {
                    expr,
                    has_semi: false,
                },
                span: self.span_from(start),
            }));
        }
        let target = self.expr(true)?;
        self.finish_expr_or_assign(start, target, in_block)
    }

    fn finish_expr_or_assign(&mut self, start: Span, target: Expr, in_block: bool) -> P<BlockItem> {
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
        if let Some(kind) = assignment {
            self.bump();
            self.newlines();
            let value = self.expr(true)?;
            if !self.expr_ends_in_incomplete_member(&value) || self.at(Symbol::Semicolon) {
                self.end()?;
            }
            let stmt_kind = match kind {
                AssignKind::Op(op) => StmtKind::Assign { target, op, value },
                AssignKind::Xor => StmtKind::XorAssign { target, value },
                AssignKind::Coalesce => StmtKind::CoalesceAssign { target, value },
            };
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: stmt_kind,
                span: self.span_from(start),
            }));
        }
        if self.eat(Symbol::Semicolon) {
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression {
                    expr: target,
                    has_semi: true,
                },
                span: self.span_from(start),
            }));
        }
        if in_block && self.at(Symbol::RBrace) {
            if !self.legacy_09_compat
                && !self.expr_ends_in_incomplete_member(&target)
                && matches!(
                    target.kind,
                    ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue(_)
                )
            {
                return self.fail(
                    "E-PARSE-TERMINATOR",
                    "`return`, `break`, and `continue` statements require a trailing `;`",
                );
            }
            return Ok(BlockItem::Tail(target));
        }
        if self.expr_ends_in_incomplete_member(&target) {
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression {
                    expr: target,
                    has_semi: false,
                },
                span: self.span_from(start),
            }));
        }
        if self.legacy_09_compat {
            self.end()?;
            return Ok(BlockItem::Stmt(Stmt {
                semantic: Default::default(),
                kind: StmtKind::Expression {
                    expr: target,
                    has_semi: true,
                },
                span: self.span_from(start),
            }));
        }
        if self.end().is_err()
            && !(self.recover_incomplete_syntax && in_block && self.peek().kind == TokenKind::Eof)
        {
            return Err(());
        }
        Ok(BlockItem::Stmt(Stmt {
            semantic: Default::default(),
            kind: StmtKind::Expression {
                expr: target,
                has_semi: true,
            },
            span: self.span_from(start),
        }))
    }

    pub(super) fn condition(&mut self) -> P<Condition> {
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
                let (path, path_spans) = p.qualified_with_spans()?;
                if p.eat(Symbol::LParen) {
                    let kind = PatternKind::Constructor {
                        path,
                        arguments: p.pattern_list()?,
                        has_parens: true,
                    };
                    let pat_span = p.span_from(start);
                    p.record_pattern_path(pat_span, path_spans);
                    kind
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
                            let name_span = p.last;
                            let pattern = if p.eat(Symbol::Colon) {
                                p.pattern()?
                            } else {
                                p.record_shorthand_pun(name_span);
                                Pattern {
                                    kind: PatternKind::Name(name.clone()),
                                    span: p.span_from(start),
                                }
                            };
                            let field_span = p.span_from(start);
                            p.record_decl_name(field_span, name_span);
                            fields.push(RecordPatternField {
                                name,
                                pattern,
                                span: field_span,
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
                    let pat_span = p.span_from(start);
                    p.record_pattern_path(pat_span, path_spans);
                    PatternKind::RecordConstructor { path, fields, rest }
                } else if path.len() == 1 {
                    PatternKind::Name(path.into_iter().next().expect("nonempty path"))
                } else {
                    let pat_span = p.span_from(start);
                    p.record_pattern_path(pat_span, path_spans);
                    PatternKind::Constructor {
                        path,
                        arguments: Vec::new(),
                        has_parens: false,
                    }
                }
            };
            let mut pat = Pattern {
                kind,
                span: p.span_from(start),
            };
            loop {
                if p.eat(Symbol::Caret) {
                    let inner_name = p.decl_name_span(pat.span).or(match &pat.kind {
                        PatternKind::Name(_) => Some(pat.span),
                        _ => None,
                    });
                    let next_span = p.span_from(start);
                    if let Some(ns) = inner_name {
                        p.record_decl_name(next_span, ns);
                    }
                    pat = Pattern {
                        kind: PatternKind::BindRef {
                            unique: false,
                            pattern: Box::new(pat),
                        },
                        span: next_span,
                    };
                } else if p.eat(Symbol::Tilde) {
                    let inner_name = p.decl_name_span(pat.span).or(match &pat.kind {
                        PatternKind::Name(_) => Some(pat.span),
                        _ => None,
                    });
                    let next_span = p.span_from(start);
                    if let Some(ns) = inner_name {
                        p.record_decl_name(next_span, ns);
                    }
                    pat = Pattern {
                        kind: PatternKind::BindRef {
                            unique: true,
                            pattern: Box::new(pat),
                        },
                        span: next_span,
                    };
                } else if p.eat(Symbol::Question) {
                    let inner_name = p.decl_name_span(pat.span).or(match &pat.kind {
                        PatternKind::Name(_) => Some(pat.span),
                        _ => None,
                    });
                    let next_span = p.span_from(start);
                    if let Some(ns) = inner_name {
                        p.record_decl_name(next_span, ns);
                    }
                    pat = Pattern {
                        kind: PatternKind::BindSome {
                            pattern: Box::new(pat),
                        },
                        span: next_span,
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
        Self::formal_stmt_kind_word(next.text(&self.source.text))
    }

    fn formal_stmt_kind_word(word: &str) -> Option<FormalStmtKind> {
        match word {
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
        if let Some(kind) = self
            .tokens
            .get(self.pos)
            .filter(|t| t.kind == TokenKind::Identifier)
            .and_then(|t| Self::formal_stmt_kind_word(t.text(&self.source.text)))
        {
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
            let then_body = self.block()?;
            self.newlines();
            let else_body = if self.eat_word("else") {
                self.newlines();
                Some(self.block()?)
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
            let body = self.block()?;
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
