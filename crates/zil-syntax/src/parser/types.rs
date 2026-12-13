use super::*;
use crate::syntax_table::{NodeForm, migration_hint};

impl Parser<'_> {
    pub(super) fn ty(&mut self) -> P<TypeRef> {
        self.nested(|p| p.type_inner())
    }
    fn type_inner(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.eat_word("extern") {
            let token = self.peek().clone();
            if token.kind != TokenKind::String {
                return self.fail(
                    "E-PARSE-FOREIGN-TYPE",
                    "external callback type requires an ABI string",
                );
            }
            self.bump();
            let abi = self.text(&token).to_owned();
            self.expect_word("fn")?;
            self.expect(Symbol::LParen)?;
            let params = self.type_list(Symbol::RParen)?;
            self.expect(Symbol::Arrow)?;
            self.newlines();
            let result = Box::new(self.ty()?);
            return Ok(TypeRef {
                kind: TypeKind::ForeignFunction {
                    abi,
                    params,
                    result,
                },
                span: self.span_from(start),
            });
        }
        if self.eat_word("fn") {
            self.expect(Symbol::LParen)?;
            let params = self.type_list(Symbol::RParen)?;
            self.expect(Symbol::Arrow)?;
            self.newlines();
            let result = Box::new(self.ty()?);
            let contract = self.with_contract()?;
            return Ok(TypeRef {
                kind: TypeKind::Function {
                    params,
                    result,
                    contract,
                },
                span: self.span_from(start),
            });
        }
        let mut members = vec![self.postfix_type()?];
        while self.eat(Symbol::Bar) {
            self.newlines();
            members.push(self.postfix_type()?);
        }
        let mut value = if members.len() == 1 {
            members.pop().expect("one type member")
        } else {
            TypeRef {
                kind: TypeKind::Union(members),
                span: self.span_from(start),
            }
        };
        if self.eat(Symbol::Bang) {
            self.newlines();
            let err = self.ty()?;
            value = TypeRef {
                kind: TypeKind::ErrorUnion {
                    ok: Box::new(value),
                    err: Box::new(err),
                },
                span: self.span_from(start),
            };
        }
        Ok(value)
    }
    fn postfix_type(&mut self) -> P<TypeRef> {
        let mut value = self.type_primary()?;
        loop {
            let start = value.span;
            if self.eat(Symbol::Caret) {
                let sigil_end = self.last.end;
                if self.peek().kind == TokenKind::Symbol(Symbol::Amp)
                    && self.peek().span.start == sigil_end
                {
                    self.bump();
                    value = TypeRef {
                        kind: TypeKind::RawPtr {
                            ty: Box::new(value),
                            write: false,
                        },
                        span: self.span_from(start),
                    };
                } else {
                    let source = self.adjacent_source_ref(sigil_end)?;
                    value = TypeRef {
                        kind: TypeKind::Ref {
                            ty: Box::new(value),
                            unique: false,
                            source,
                        },
                        span: self.span_from(start),
                    };
                }
            } else if self.eat(Symbol::Tilde) {
                let sigil_end = self.last.end;
                if self.peek().kind == TokenKind::Symbol(Symbol::Amp)
                    && self.peek().span.start == sigil_end
                {
                    self.bump();
                    value = TypeRef {
                        kind: TypeKind::RawPtr {
                            ty: Box::new(value),
                            write: true,
                        },
                        span: self.span_from(start),
                    };
                } else {
                    let source = self.adjacent_source_ref(sigil_end)?;
                    value = TypeRef {
                        kind: TypeKind::Ref {
                            ty: Box::new(value),
                            unique: true,
                            source,
                        },
                        span: self.span_from(start),
                    };
                }
            } else if self.eat(Symbol::At) {
                let sigil_end = self.last.end;
                let scope = self.adjacent_scope_ref(sigil_end)?;
                value = TypeRef {
                    kind: TypeKind::ScopePtr {
                        ty: Box::new(value),
                        scope,
                    },
                    span: self.span_from(start),
                };
            } else if self.eat(Symbol::Question) {
                value = TypeRef {
                    kind: TypeKind::Optional {
                        ty: Box::new(value),
                    },
                    span: self.span_from(start),
                };
            } else if self.eat(Symbol::QuestionQuestion) {
                // Longest-match lexer produces `??` for `T??`; in type position
                // this denotes two nested optional layers `Option<Option<T>>`.
                let first = TypeRef {
                    kind: TypeKind::Optional {
                        ty: Box::new(value),
                    },
                    span: self.span_from(start),
                };
                value = TypeRef {
                    kind: TypeKind::Optional {
                        ty: Box::new(first),
                    },
                    span: self.span_from(start),
                };
            } else {
                break;
            }
        }
        Ok(value)
    }
    pub(super) fn adjacent_scope_ref(&mut self, sigil_end: usize) -> P<Option<ScopeRef>> {
        if self.peek().kind == TokenKind::Identifier && self.peek().span.start == sigil_end {
            let path = self.dotted_scope_path()?;
            Ok(Some(ScopeRef { path }))
        } else {
            Ok(None)
        }
    }
    pub(super) fn dotted_scope_path(&mut self) -> P<Vec<String>> {
        let mut path = vec![self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?];
        while self.eat(Symbol::Dot) {
            path.push(self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?);
        }
        Ok(path)
    }
    fn adjacent_source_ref(&mut self, sigil_end: usize) -> P<Option<SourceRef>> {
        if self.peek().span.start != sigil_end {
            return Ok(None);
        }
        if self.eat(Symbol::LParen) {
            let items = self.scoped(true, |p| {
                let mut items = Vec::new();
                while !p.at(Symbol::RParen) {
                    items.push(p.source_ref_atom()?);
                    if !p.eat(Symbol::Comma) {
                        break;
                    }
                }
                p.expect(Symbol::RParen)?;
                Ok(items)
            })?;
            Ok(Some(SourceRef::Set(items)))
        } else if self.peek().kind == TokenKind::Identifier {
            Ok(Some(SourceRef::Path(self.dotted_scope_path()?)))
        } else {
            Ok(None)
        }
    }
    fn source_ref_atom(&mut self) -> P<SourceRef> {
        if self.eat(Symbol::LParen) {
            let items = self.scoped(true, |p| {
                let mut items = Vec::new();
                while !p.at(Symbol::RParen) {
                    items.push(p.source_ref_atom()?);
                    if !p.eat(Symbol::Comma) {
                        break;
                    }
                }
                p.expect(Symbol::RParen)?;
                Ok(items)
            })?;
            Ok(SourceRef::Set(items))
        } else {
            Ok(SourceRef::Path(self.dotted_scope_path()?))
        }
    }
    fn type_primary(&mut self) -> P<TypeRef> {
        self.nested(|p| p.type_primary_inner())
    }
    fn type_primary_inner(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.at(Symbol::Dollar) && self.in_quote() {
            self.quote_hole(QuoteHoleKind::Type)?;
            return Ok(TypeRef {
                kind: TypeKind::Named {
                    path: Vec::new(),
                    args: Vec::new(),
                },
                span: self.span_from(start),
            });
        }
        let kind = if self.at(Symbol::Amp) {
            let hint = migration_hint(NodeForm::RefShared)
                .unwrap_or("use postfix `T^` / `T~` instead of prefix `&T` / `&mut T`");
            return self.fail("E-PARSE-LEGACY-REF-TYPE", hint);
        } else if self.eat(Symbol::LParen) {
            self.scoped(true, |p| {
                if p.eat(Symbol::RParen) {
                    return Ok(TypeKind::Tuple(Vec::new()));
                }
                let first = p.ty()?;
                if p.eat(Symbol::Comma) {
                    let mut values = vec![first];
                    while !p.at(Symbol::RParen) {
                        values.push(p.ty()?);
                        if !p.eat(Symbol::Comma) {
                            break;
                        }
                    }
                    p.expect(Symbol::RParen)?;
                    Ok(TypeKind::Tuple(values))
                } else {
                    p.expect(Symbol::RParen)?;
                    Ok(TypeKind::Group(Box::new(first)))
                }
            })?
        } else if self.eat(Symbol::LBracket) {
            self.scoped(true, |p| {
                let element = Box::new(p.ty()?);
                let length = if p.eat(Symbol::Semicolon) {
                    Some(Box::new(p.expr(true)?))
                } else {
                    None
                };
                p.expect(Symbol::RBracket)?;
                Ok(TypeKind::Array { element, length })
            })?
        } else if self.eat_word("dyn") {
            let path = self.qualified_kind(QuoteNameNamespace::Type)?;
            let args = self.nominal_type_args(&path)?;
            TypeKind::Dyn {
                path,
                args,
                bindings: Vec::new(),
            }
        } else if self.eat_word("for") {
            self.expect(Symbol::Lt)?;
            let scope = self.scoped(true, |p| {
                if p.eat_word("life") {
                    let hint = migration_hint(NodeForm::ForScope)
                        .unwrap_or("use `for<@a>` instead of `for<life a>`");
                    return p.fail("E-PARSE-LEGACY-LIFE", hint);
                }
                p.expect(Symbol::At)?;
                let scope = p.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?;
                p.close_angle()?;
                Ok(scope)
            })?;
            let ty = Box::new(self.ty()?);
            TypeKind::ForScope { scope, ty }
        } else if self.eat(Symbol::Hash) {
            let kind = if self.splice_ahead() {
                self.bump();
                self.expect(Symbol::LParen)?;
                let value = self.scoped(true, |p| {
                    let value = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(value)
                })?;
                TypeKind::MetaSplice(Box::new(value))
            } else if self.eat(Symbol::LParen) {
                let value = self.scoped(true, |p| {
                    let value = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(value)
                })?;
                TypeKind::MetaEval(Box::new(value))
            } else if self.at(Symbol::LBrace) {
                TypeKind::MetaBlock(self.block(false)?)
            } else {
                return self.fail(
                    "E-PARSE-HASH-DISPATCH",
                    "type `#` must be immediately followed by `(` or `{`",
                );
            };
            self.type_meta_candidate = true;
            kind
        } else {
            let path = self.qualified_kind(QuoteNameNamespace::Type)?;
            let args = self.nominal_type_args(&path)?;
            TypeKind::Named { path, args }
        };
        Ok(TypeRef {
            kind,
            span: self.span_from(start),
        })
    }
    /// The public callable spelling has a parameter list. Its existing nominal
    /// AST representation still carries Args as a tuple plus the result type.
    fn nominal_type_args(&mut self, path: &[String]) -> P<Vec<GenericArg>> {
        let callable = path.len() == 1 && matches!(path[0].as_str(), "Fn" | "FnMut" | "FnOnce");
        if callable {
            if self.at(Symbol::Lt) {
                return self.fail(
                    "E-PARSE-CALLABLE-SYNTAX",
                    "use `Fn(A) -> R`, `FnMut(A) -> R` or `FnOnce(A) -> R`; Args tuples are internal",
                );
            }
            let start = self.expect(Symbol::LParen)?.span;
            let params = self.type_list(Symbol::RParen)?;
            let tuple = TypeRef {
                kind: TypeKind::Tuple(params),
                span: self.span_from(start),
            };
            self.expect(Symbol::Arrow)?;
            self.newlines();
            let result = self.ty()?;
            Ok(vec![GenericArg::Type(tuple), GenericArg::Type(result)])
        } else if self.at(Symbol::Lt) {
            self.type_args()
        } else {
            Ok(Vec::new())
        }
    }
    pub(super) fn return_type(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.eat_word("impl") {
            let bounds = self.bounds()?;
            Ok(TypeRef {
                kind: TypeKind::Impl(bounds),
                span: self.span_from(start),
            })
        } else {
            self.ty()
        }
    }
    pub(super) fn type_list(&mut self, close: Symbol) -> P<Vec<TypeRef>> {
        self.scoped(true, |p| {
            let mut list = Vec::new();
            while !p.at(close) {
                list.push(p.ty()?);
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(close)?;
            Ok(list)
        })
    }
    pub(super) fn type_args(&mut self) -> P<Vec<GenericArg>> {
        self.expect(Symbol::Lt)?;
        self.scoped(true, |p| {
            let mut args = Vec::new();
            loop {
                let start = p.peek().span;
                if p.eat_word("const") {
                    let member = p.qualified_kind(QuoteNameNamespace::Member)?;
                    p.expect(Symbol::Colon)?;
                    let ty = p.ty()?;
                    p.expect(Symbol::Eq)?;
                    let value = p.associated_const_expression()?;
                    args.push(GenericArg::AssociatedBinding(DynBinding {
                        kind: DynBindingKind::Constant { member, ty, value },
                        span: p.span_from(start),
                    }));
                } else if p.eat(Symbol::At) {
                    let path = p.dotted_scope_path()?;
                    args.push(GenericArg::Scope(ScopeRef { path }));
                } else if p.eat(Symbol::Minus) {
                    let value = match p.literal() {
                        Some(Literal::Integer(text)) => Literal::Integer(format!("-{text}")),
                        Some(Literal::Float(text)) => Literal::Float(format!("-{text}")),
                        _ => {
                            return p.fail(
                                "E-PARSE-CONST-ARGUMENT",
                                "minus in a generic argument requires a numeric literal",
                            );
                        }
                    };
                    args.push(GenericArg::Const(Expr {
                        semantic: Default::default(),
                        kind: ExprKind::Literal(value),
                        span: p.span_from(start),
                    }));
                } else if matches!(p.peek().kind, TokenKind::Integer | TokenKind::Float)
                    || p.at_word("true")
                    || p.at_word("false")
                {
                    let value = p.literal().expect("literal type argument checked above");
                    args.push(GenericArg::Const(Expr {
                        semantic: Default::default(),
                        kind: ExprKind::Literal(value),
                        span: p.span_from(start),
                    }));
                } else {
                    let argument = p.ty()?;
                    if p.eat(Symbol::Eq) {
                        let TypeKind::Named {
                            path: member,
                            args: parameters,
                        } = argument.kind
                        else {
                            return p.fail(
                                "E-PARSE-ASSOCIATED-BINDING",
                                "associated type equation needs a member path",
                            );
                        };
                        if !parameters.is_empty() {
                            return p.fail(
                                "E-PARSE-ASSOCIATED-BINDING",
                                "associated type equation member cannot have arguments",
                            );
                        }
                        let value = p.ty()?;
                        args.push(GenericArg::AssociatedBinding(DynBinding {
                            kind: DynBindingKind::Type { member, value },
                            span: p.span_from(start),
                        }));
                    } else {
                        args.push(GenericArg::Type(argument));
                    }
                }
                if !p.eat(Symbol::Comma) || p.at_angle_close() {
                    break;
                }
            }
            p.close_angle()?;
            Ok(args)
        })
    }
    pub(super) fn generics(&mut self) -> P<Vec<GenericParam>> {
        if !self.eat(Symbol::Lt) {
            return Ok(Vec::new());
        }
        self.scoped(true, |p| {
            let mut params = Vec::new();
            loop {
                let start = p.peek().span;
                let (name, kind) = if p.eat_word("life") {
                    let hint = migration_hint(NodeForm::ScopeParam)
                        .unwrap_or("use `<@a>` instead of `<life a>`");
                    return p.fail("E-PARSE-LEGACY-LIFE", hint);
                } else if p.eat(Symbol::At) {
                    (
                        p.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?,
                        GenericParamKind::Scope,
                    )
                } else if p.eat(Symbol::Hash) {
                    let name = p.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
                    p.expect(Symbol::Colon)?;
                    (name, GenericParamKind::Const(p.ty()?))
                } else {
                    let name = p.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
                    let bounds = if p.eat(Symbol::Colon) {
                        p.bounds()?
                    } else {
                        Vec::new()
                    };
                    (name, GenericParamKind::Type(bounds))
                };
                params.push(GenericParam {
                    name,
                    kind,
                    span: p.span_from(start),
                });
                if !p.eat(Symbol::Comma) || p.at_angle_close() {
                    break;
                }
            }
            p.close_angle()?;
            Ok(params)
        })
    }
    fn at_angle_close(&mut self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Symbol(Symbol::Gt | Symbol::Shr | Symbol::GtEq)
        )
    }
    fn close_angle(&mut self) -> P<()> {
        let token = self.peek();
        match token.kind {
            TokenKind::Symbol(Symbol::Gt) => {
                self.bump();
                Ok(())
            }
            TokenKind::Symbol(Symbol::Shr | Symbol::GtEq) => {
                // Keep the lexical tape untouched. Only the parser cursor splits
                // a type-context closer; value-context >> remains one operator.
                self.tokens[self.pos] = Token {
                    kind: TokenKind::Symbol(if token.kind == TokenKind::Symbol(Symbol::Shr) {
                        Symbol::Gt
                    } else {
                        Symbol::Eq
                    }),
                    span: Span::new(token.span.file, token.span.start + 1, token.span.end),
                };
                self.last = Span::new(token.span.file, token.span.start, token.span.start + 1);
                Ok(())
            }
            _ => self.fail(
                "E-PARSE-EXPECTED",
                "expected closing `>` in a type argument or parameter list",
            ),
        }
    }
    fn bound_item(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.eat(Symbol::Question) {
            let inner = self.ty()?;
            Ok(TypeRef {
                kind: TypeKind::Relaxed(Box::new(inner)),
                span: self.span_from(start),
            })
        } else {
            self.ty()
        }
    }
    pub(super) fn bounds(&mut self) -> P<Vec<TypeRef>> {
        let mut bounds = vec![self.bound_item()?];
        while self.eat(Symbol::Plus) {
            self.newlines();
            bounds.push(self.bound_item()?);
        }
        Ok(bounds)
    }
    pub(super) fn where_clause(&mut self) -> P<Vec<BoundClause>> {
        if !self.eat_word("where") {
            return Ok(Vec::new());
        }
        let mut clauses = Vec::new();
        loop {
            let start = self.peek().span;
            let (subject, bounds, scope_bound) = if self.eat(Symbol::At) {
                let name = self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?;
                self.expect(Symbol::Colon)?;
                self.expect(Symbol::At)?;
                let target =
                    self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?;
                (BoundSubject::Scope(name), Vec::new(), Some(target))
            } else {
                let ty = self.ty()?;
                self.expect(Symbol::Colon)?;
                (BoundSubject::Type(ty), self.bounds()?, None)
            };
            clauses.push(BoundClause {
                subject,
                bounds,
                scope_bound,
                span: self.span_from(start),
            });
            if !self.eat(Symbol::Comma) {
                break;
            }
            self.newlines();
        }
        Ok(clauses)
    }
}
