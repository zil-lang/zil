use super::*;
use crate::syntax_table::{NodeForm, migration_hint};

impl Parser<'_> {
    pub(super) fn ty(&mut self) -> P<TypeRef> {
        let saved = self.allow_binding_qq_eq_split;
        self.allow_binding_qq_eq_split = false;
        let res = self.nested(|p| p.type_inner());
        self.allow_binding_qq_eq_split = saved;
        res
    }
    pub(super) fn ty_before_binding_eq(&mut self) -> P<(TypeRef, bool)> {
        let prev_allow = std::mem::replace(&mut self.allow_binding_qq_eq_split, true);
        let prev_consumed = std::mem::replace(&mut self.consumed_binding_qq_eq, false);
        let res = self.nested(|p| p.type_inner());
        let consumed = std::mem::replace(&mut self.consumed_binding_qq_eq, prev_consumed);
        self.allow_binding_qq_eq_split = prev_allow;
        Ok((res?, consumed))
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
            let contract = if self.allow_fn_type_with_contract {
                self.with_contract()?
            } else {
                None
            };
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
            if matches!(&value.kind, TypeKind::AnonymousBound(bs) if bs.len() > 1)
                && matches!(
                    self.peek().kind,
                    TokenKind::Symbol(
                        Symbol::Caret
                            | Symbol::Tilde
                            | Symbol::At
                            | Symbol::Question
                            | Symbol::QuestionQuestion
                    )
                )
            {
                return self.fail(
                    "E-PARSE-ANON-BOUND-PARENS",
                    "parenthesize a multi-bound anonymous trait before a postfix modifier, e.g. `(#A + B)^`",
                );
            }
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
            } else if self.allow_binding_qq_eq_split && self.eat(Symbol::QuestionQuestionEq) {
                // Only at the end of a binding type annotation expecting `=` (e.g. `let x:i32??=None;`):
                // split longest-match `??=` into two optional layers plus the binding `=`.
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
                self.consumed_binding_qq_eq = true;
                break;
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
    /// Expression-chain placement (`v@g.x`, `v@.x`): consumes at most one adjacent
    /// placement name so `.x` always remains a member projection on `(v@g)`.
    pub(super) fn adjacent_single_scope_ref(&mut self, sigil_end: usize) -> P<Option<ScopeRef>> {
        if self.peek().kind == TokenKind::Identifier && self.peek().span.start == sigil_end {
            let name = self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?;
            if self.name_spans.is_some() {
                let sp = self.last;
                self.record_single_scope_ref_cold(&name, sp);
            }
            Ok(Some(ScopeRef { path: vec![name] }))
        } else {
            Ok(None)
        }
    }
    #[cold]
    #[inline(never)]
    fn dotted_scope_path_with_spans(&mut self) -> P<Vec<String>> {
        let mut path = vec![self.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Reference)?];
        let mut spans = vec![self.last];
        while self.eat(Symbol::Dot) {
            path.push(self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?);
            spans.push(self.last);
        }
        self.record_scope_ref(path.clone(), spans);
        Ok(path)
    }
    pub(super) fn dotted_scope_path(&mut self) -> P<Vec<String>> {
        if self.name_spans.is_some() {
            return self.dotted_scope_path_with_spans();
        }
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
            let (path, path_spans) = self.qualified_kind_with_spans(QuoteNameNamespace::Type)?;
            let name_end = self.last.end;
            let args = if let Some(TypeKind::Callable {
                mode,
                params,
                result,
            }) = self.parse_callable_if_fn(&path, name_end)?
            {
                let mode_name = match mode {
                    CallableMode::Shared => "Fn^",
                    CallableMode::Exclusive => "Fn~",
                    CallableMode::Once => "Fn",
                };
                let tuple = TypeRef {
                    kind: TypeKind::Tuple(params),
                    span: self.span_from(start),
                };
                return Ok(TypeRef {
                    kind: TypeKind::Dyn {
                        path: vec![mode_name.to_owned()],
                        args: vec![GenericArg::Type(tuple), GenericArg::Type(*result)],
                        bindings: Vec::new(),
                    },
                    span: self.span_from(start),
                });
            } else {
                self.nominal_type_args(&path)?
            };
            let ty_span = self.span_from(start);
            self.record_type_path(ty_span, path_spans);
            return Ok(TypeRef {
                kind: TypeKind::Dyn {
                    path,
                    args,
                    bindings: Vec::new(),
                },
                span: ty_span,
            });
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
            if self.splice_ahead() {
                self.bump();
                self.expect(Symbol::LParen)?;
                let value = self.scoped(true, |p| {
                    let value = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(value)
                })?;
                self.type_meta_candidate = true;
                TypeKind::MetaSplice(Box::new(value))
            } else if self.eat(Symbol::LParen) {
                let value = self.scoped(true, |p| {
                    let value = p.expr(true)?;
                    p.expect(Symbol::RParen)?;
                    Ok(value)
                })?;
                self.type_meta_candidate = true;
                TypeKind::MetaEval(Box::new(value))
            } else if self.at(Symbol::LBrace) {
                self.type_meta_candidate = true;
                TypeKind::MetaBlock(self.block()?)
            } else if self.peek().kind == TokenKind::Identifier || self.at(Symbol::Question) {
                let bounds = self.anonymous_bounds()?;
                TypeKind::AnonymousBound(bounds)
            } else {
                return self.fail(
                    "E-PARSE-HASH-DISPATCH",
                    "type `#` must be followed by a trait bound (`#Trait`), `(`, or `{`",
                );
            }
        } else {
            let (path, path_spans) = self.qualified_kind_with_spans(QuoteNameNamespace::Type)?;
            let name_end = self.last.end;
            if let Some(callable_kind) = self.parse_callable_if_fn(&path, name_end)? {
                callable_kind
            } else {
                let args = self.nominal_type_args(&path)?;
                if !self.legacy_09_compat && path.len() == 1 && path[0] == "void" && args.is_empty()
                {
                    return self.fail(
                        "E-PARSE-RETIRED-VOID",
                        "`void` type has been replaced by `()` (FFI raw pointers still use `c_void`; run `zil fix` to migrate)",
                    );
                }
                let ty_span = self.span_from(start);
                self.record_type_path(ty_span, path_spans);
                return Ok(TypeRef {
                    kind: TypeKind::Named { path, args },
                    span: ty_span,
                });
            }
        };
        Ok(TypeRef {
            kind,
            span: self.span_from(start),
        })
    }

    /// Parses unified callable protocol `Fn^(A) -> R`, `Fn~(A) -> R`, or `Fn(A) -> R`
    /// (and rejects retired `FnMut` / `FnOnce` outside `legacy_09_compat` mode).
    fn parse_callable_if_fn(&mut self, path: &[String], name_end: usize) -> P<Option<TypeKind>> {
        if path.len() != 1 {
            return Ok(None);
        }
        match path[0].as_str() {
            "FnMut" | "FnOnce" => {
                if !self.legacy_09_compat {
                    return self.fail(
                        "E-PARSE-LEGACY-CALLABLE",
                        "`FnMut` and `FnOnce` have been replaced by `Fn^` (shared), `Fn~` (exclusive), and `Fn` (once) (run `zil fix` to migrate)",
                    );
                }
                if self.at(Symbol::Lt) {
                    return self.fail(
                        "E-PARSE-CALLABLE-SYNTAX",
                        "use `Fn^(A) -> R`, `Fn~(A) -> R`, or `Fn(A) -> R`; `Args` tuples are internal",
                    );
                }
                let mode = if path[0] == "FnMut" {
                    CallableMode::Exclusive
                } else {
                    CallableMode::Once
                };
                let (params, result) = self.parse_callable_sig()?;
                Ok(Some(TypeKind::Callable {
                    mode,
                    params,
                    result,
                }))
            }
            "Fn" => {
                if self.at(Symbol::Lt) {
                    return self.fail(
                        "E-PARSE-CALLABLE-SYNTAX",
                        "use `Fn^(A) -> R`, `Fn~(A) -> R`, or `Fn(A) -> R`; `Args` tuples are internal",
                    );
                }
                let tok = self.peek();
                let adjacent_sigil = tok.span.start == name_end;
                let mode = if adjacent_sigil && tok.kind == TokenKind::Symbol(Symbol::Caret) {
                    self.bump();
                    CallableMode::Shared
                } else if adjacent_sigil && tok.kind == TokenKind::Symbol(Symbol::Tilde) {
                    self.bump();
                    CallableMode::Exclusive
                } else if self.at(Symbol::LParen) {
                    if self.legacy_09_compat {
                        CallableMode::Shared
                    } else {
                        CallableMode::Once
                    }
                } else {
                    return self.fail(
                        "E-PARSE-CALLABLE-SYNTAX",
                        "use `Fn^(A) -> R`, `Fn~(A) -> R`, or `Fn(A) -> R`",
                    );
                };
                let (params, result) = self.parse_callable_sig()?;
                Ok(Some(TypeKind::Callable {
                    mode,
                    params,
                    result,
                }))
            }
            _ => Ok(None),
        }
    }

    fn parse_callable_sig(&mut self) -> P<(Vec<TypeRef>, Box<TypeRef>)> {
        if !self.at(Symbol::LParen) {
            return self.fail(
                "E-PARSE-CALLABLE-SYNTAX",
                "callable protocol requires parameter list and return type: `Fn^(A) -> R`, `Fn~(A) -> R`, or `Fn(A) -> R`",
            );
        }
        self.bump();
        let params = self.type_list(Symbol::RParen)?;
        self.expect(Symbol::Arrow)?;
        self.newlines();
        let result = if self.at_word("_") {
            let span = self.bump().span;
            Box::new(TypeRef {
                kind: TypeKind::Wildcard,
                span,
            })
        } else {
            Box::new(self.ty()?)
        };
        Ok((params, result))
    }

    /// Parses one bound atom inside `#Trait` without consuming trailing postfix
    /// borrow/scope/optional modifiers (`^`, `~`, `@`, `?`) so `#Trait^` attaches
    /// `^` outside `#Trait`.
    fn anonymous_bound_atom(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.eat(Symbol::Question) {
            let inner = self.anonymous_bound_atom()?;
            return Ok(TypeRef {
                kind: TypeKind::Relaxed(Box::new(inner)),
                span: self.span_from(start),
            });
        }
        if self.eat_word("for") {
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
            let inner = Box::new(self.anonymous_bound_atom()?);
            return Ok(TypeRef {
                kind: TypeKind::ForScope { scope, ty: inner },
                span: self.span_from(start),
            });
        }
        let (path, path_spans) = self.qualified_kind_with_spans(QuoteNameNamespace::Type)?;
        let name_end = self.last.end;
        let kind = if let Some(callable_kind) = self.parse_callable_if_fn(&path, name_end)? {
            callable_kind
        } else {
            let args = self.nominal_type_args(&path)?;
            let ty_span = self.span_from(start);
            self.record_type_path(ty_span, path_spans);
            return Ok(TypeRef {
                kind: TypeKind::Named { path, args },
                span: ty_span,
            });
        };
        Ok(TypeRef {
            kind,
            span: self.span_from(start),
        })
    }

    fn anonymous_bounds(&mut self) -> P<Vec<TypeRef>> {
        let mut bounds = vec![self.anonymous_bound_atom()?];
        while self.eat(Symbol::Plus) {
            self.newlines();
            bounds.push(self.anonymous_bound_atom()?);
        }
        Ok(bounds)
    }

    fn nominal_type_args(&mut self, _path: &[String]) -> P<Vec<GenericArg>> {
        if self.at(Symbol::Lt) {
            self.type_args()
        } else {
            Ok(Vec::new())
        }
    }

    pub(super) fn return_type(&mut self) -> P<TypeRef> {
        let start = self.peek().span;
        if self.eat_word("impl") {
            if !self.legacy_09_compat {
                return self.fail(
                    "E-PARSE-LEGACY-IMPL-TYPE",
                    "`-> impl Trait` has been replaced by `-> #Trait` (run `zil fix` to migrate)",
                );
            }
            let bounds = self.bounds()?;
            Ok(TypeRef {
                kind: TypeKind::AnonymousBound(bounds),
                span: self.span_from(start),
            })
        } else {
            let saved = self.allow_fn_type_with_contract;
            self.allow_fn_type_with_contract = false;
            let res = self.ty();
            self.allow_fn_type_with_contract = saved;
            res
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
        self.type_args_after_lt()
    }
    pub(super) fn type_args_after_lt(&mut self) -> P<Vec<GenericArg>> {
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
                let (name, name_span, kind) = if p.eat_word("life") {
                    let hint = migration_hint(NodeForm::ScopeParam)
                        .unwrap_or("use `<@a>` instead of `<life a>`");
                    return p.fail("E-PARSE-LEGACY-LIFE", hint);
                } else if p.eat(Symbol::At) {
                    let name = p.ident_kind(QuoteNameNamespace::Label, QuoteNameRole::Binding)?;
                    let name_span = p.last;
                    (name, name_span, GenericParamKind::Scope)
                } else if p.eat(Symbol::Hash) {
                    let name = p.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
                    let name_span = p.last;
                    p.expect(Symbol::Colon)?;
                    (name, name_span, GenericParamKind::Const(p.ty()?))
                } else {
                    let name = p.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
                    let name_span = p.last;
                    let bounds = if p.eat(Symbol::Colon) {
                        p.bounds()?
                    } else {
                        Vec::new()
                    };
                    (name, name_span, GenericParamKind::Type(bounds))
                };
                let param_span = p.span_from(start);
                p.record_decl_name(param_span, name_span);
                params.push(GenericParam {
                    name,
                    kind,
                    span: param_span,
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
