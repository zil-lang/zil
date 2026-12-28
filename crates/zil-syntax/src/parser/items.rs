use super::*;

impl Parser<'_> {
    pub(super) fn item_list(&mut self, in_braces: bool) -> Vec<Item> {
        let mut items = Vec::new();
        self.separators();
        while self.peek().kind != TokenKind::Eof && !(in_braces && self.at(Symbol::RBrace)) {
            let before = self.pos;
            match self.item(false) {
                Ok(item) => items.push(item),
                Err(()) => self.recover(before, in_braces),
            }
            self.separators();
        }
        items
    }
    fn item(&mut self, associated: bool) -> P<Item> {
        self.nested(|p| {
            let start = p.peek().span;
            let attributes = p.attributes()?;
            let public = p.eat_word("pub");
            if p.at(Symbol::Dollar) && p.in_quote() {
                if public || !attributes.is_empty(){return p.fail("E-PARSE-QUOTE-LIST","list holes cannot take item modifiers");}
                p.quote_hole(QuoteHoleKind::ItemList)?;
                let _ = p.eat(Symbol::Semicolon);
                return Ok(Item{kind:ItemKind::Meta(MetaItem::Emit(p.quote_dummy(p.span_from(start)))),attributes,public,span:p.span_from(start)});
            }
            let mut decl_name_span: Option<Span> = None;
            let mut import_spans: Option<(Vec<Span>, Option<Span>)> = None;
            let kind = if p.at_word("fn") {
                let f = p.function()?;
                decl_name_span = p.decl_name_span(f.span);
                ItemKind::Function(f)
            } else if p.at_word("struct") {
                let (agg, name_span) = p.aggregate()?;
                decl_name_span = Some(name_span);
                ItemKind::Aggregate(agg)
            } else if p.at_word("resource") || p.at_word("package") {
                return p.fail(
                    "E-PARSE-RETIRED-AGGREGATE",
                    "`resource` and `package` have been removed; declare an owned `struct` with `Drop` or `Linear` (or `struct @S` for grouped scope teardown)",
                );
            } else if p.at_word("enum") {
                let (en, name_span) = p.enum_decl()?;
                decl_name_span = Some(name_span);
                ItemKind::Enum(en)
            } else if p.at_word("trait") {
                let (tr, name_span) = p.trait_decl()?;
                decl_name_span = Some(name_span);
                ItemKind::Trait(tr)
            } else if p.at_word("impl") {
                ItemKind::Impl(p.impl_block()?)
            } else if p.at_word("type") {
                let (ta, name_span) = p.type_alias(associated)?;
                decl_name_span = Some(name_span);
                ItemKind::TypeAlias(ta)
            } else if p.at_word("const") {
                let (cd, name_span) = p.const_decl(associated)?;
                decl_name_span = Some(name_span);
                ItemKind::Const(cd)
            } else if p.eat_word("trust") {
                if p.eat_word("extern") {
                    if p.peek().kind != TokenKind::String {
                        return p.fail("E-PARSE-EXTERN-ABI", "extern requires a string ABI");
                    }
                    let token = p.bump();
                    let abi = p.text(&token).to_owned();
                    let f = p.function()?;
                    decl_name_span = p.decl_name_span(f.span);
                    ItemKind::Extern {
                        abi,
                        trusted: true,
                        function: f,
                    }
                } else if p.at_word("impl") {
                    return p.fail(
                        "E-PARSE-TRUST-IMPL-UNSUPPORTED",
                        "`trust impl` is not supported in ZIL 0.10",
                    );
                } else {
                    return p.fail(
                        "E-PARSE-EXPECTED",
                        "`trust` at item level is only allowed before `extern`",
                    );
                }
            } else if p.eat_word("extern") {
                if p.peek().kind != TokenKind::String {
                    return p.fail("E-PARSE-EXTERN-ABI", "extern requires a string ABI");
                }
                let token = p.bump();
                let abi = p.text(&token).to_owned();
                let f = p.function()?;
                decl_name_span = p.decl_name_span(f.span);
                ItemKind::Extern {
                    abi,
                    trusted: false,
                    function: f,
                }
            } else if p.at_word("import") || p.at_word("syntax") {
                if public || !attributes.is_empty() {
                    return p.fail(
                        "E-PARSE-IMPORT-MODIFIER",
                        "import does not accept item attributes or pub",
                    );
                }
                let (imp, seg_spans, alias_span) = p.import()?;
                import_spans = Some((seg_spans, alias_span));
                ItemKind::Import(imp)
            } else if p.at(Symbol::Hash) {
                let is_formal = p.formal_item_kind_ahead().is_some();
                if !is_formal && !attributes.is_empty() {
                    return p.fail(
                        "E-PARSE-META-MODIFIER",
                        "compile-time declaration does not accept item attributes",
                    );
                }
                let mut meta = p.meta_item()?;
                let pub_allowed = matches!(&meta, MetaItem::Spec { .. })
                    || matches!(&meta, MetaItem::Formal(f) if f.kind != FormalItemKind::Proof);
                if public && !pub_allowed {
                    return p.fail(
                        "E-PARSE-META-MODIFIER",
                        "only `#spec` may be declared `pub`; `#proof` and compile-time `#if`/`#for` declarations cannot be `pub`",
                    );
                }
                if let MetaItem::Formal(f) = &mut meta {
                    f.public = public;
                }
                ItemKind::Meta(meta)
            } else if !attributes.is_empty() {
                return p.fail(
                    "E-PARSE-ATTRIBUTE-ATTACHMENT",
                    "attributes require a following declaration, field, variant, or parameter",
                );
            } else {
                return p.fail(
                    "E-PARSE-MODULE-STATEMENT",
                    "module scope requires a declaration; executable statements belong inside a function",
                );
            };
            let item_span = p.span_from(start);
            if let Some(name_span) = decl_name_span {
                p.record_decl_name(item_span, name_span);
            }
            if let Some((seg_spans, alias_span)) = import_spans {
                p.record_import(item_span, seg_spans, alias_span);
            }
            Ok(Item {
                kind,
                attributes,
                public,
                span: item_span,
            })
        })
    }
    fn import(&mut self) -> P<(Import, Vec<Span>, Option<Span>)> {
        let syntax = self.eat_word("syntax");
        if syntax {
            self.expect_word("use")?;
        } else {
            self.expect_word("import")?;
        }
        let mut path = vec![self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Reference)?];
        let mut path_spans = if self.name_spans.is_some() {
            vec![self.last]
        } else {
            Vec::new()
        };
        while self.eat(Symbol::Dot) {
            self.newlines();
            path.push(self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Reference)?);
            if self.name_spans.is_some() {
                path_spans.push(self.last);
            }
        }
        if self.at(Symbol::Slash) {
            return self.fail(
                "E-PARSE-IMPORT-SEPARATOR",
                "module paths use dots; replace '/' with '.' (for example import a.b)",
            );
        }
        let mut alias_span = None;
        let alias = if self.eat_word("as") {
            let name = self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Binding)?;
            alias_span = Some(self.last);
            Some(name)
        } else if syntax {
            return self.fail(
                "E-PARSE-SYNTAX-ALIAS",
                "syntax use requires an explicit alias",
            );
        } else {
            None
        };
        self.end()?;
        Ok((
            Import {
                path,
                alias,
                syntax,
            },
            path_spans,
            alias_span,
        ))
    }
    pub(super) fn attributes(&mut self) -> P<Vec<Attribute>> {
        let mut attributes = Vec::new();
        while self.at(Symbol::Hash)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBracket))
        {
            let start = self.bump().span;
            self.expect(Symbol::LBracket)?;
            let (path, arguments, string_value) = self.scoped(true, |p| {
                let path = p.qualified()?;
                let mut arguments = Vec::new();
                let mut string_value = None;
                if p.eat(Symbol::LParen) {
                    while !p.at(Symbol::RParen) {
                        arguments.push(p.expr(true)?);
                        if !p.eat(Symbol::Comma) {
                            break;
                        }
                    }
                    p.expect(Symbol::RParen)?;
                } else if p.eat(Symbol::Eq) {
                    if p.peek().kind != TokenKind::String {
                        return p.fail(
                            "E-PARSE-ATTRIBUTE-VALUE",
                            "attribute equals form requires a string literal",
                        );
                    }
                    let token = p.bump();
                    string_value = Some(p.text(&token).to_owned());
                }
                p.expect(Symbol::RBracket)?;
                Ok((path, arguments, string_value))
            })?;
            attributes.push(Attribute {
                path,
                arguments,
                string_value,
                span: self.span_from(start),
            });
            self.newlines();
        }
        if !attributes.is_empty()
            && matches!(
                self.peek().kind,
                TokenKind::Eof
                    | TokenKind::Symbol(
                        Symbol::RBrace | Symbol::RParen | Symbol::Comma | Symbol::Semicolon
                    )
            )
        {
            return self.fail(
                "E-PARSE-ATTRIBUTE-ATTACHMENT",
                "attributes require a following declaration, field, variant, or parameter",
            );
        }
        Ok(attributes)
    }
    pub(super) fn function(&mut self) -> P<Function> {
        let start = self.expect_word("fn")?.span;
        let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let generics = self.generics()?;
        self.expect(Symbol::LParen)?;
        let params = self.scoped(true, |p| {
            let mut params = Vec::new();
            while !p.at(Symbol::RParen) {
                params.push(p.parameter()?);
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RParen)?;
            Ok(params)
        })?;
        let return_type = if self.eat(Symbol::Arrow) {
            self.newlines();
            Some(self.return_type()?)
        } else {
            None
        };
        self.newlines();
        let where_clause = self.where_clause()?;
        self.newlines();
        let with_contract = self.with_contract()?;
        self.newlines();
        if self.at_word("contract") {
            return self.fail(
                "E-PARSE-RETIRED-CONTRACT",
                "`contract { ... }` has been removed; use `with ...` contract clauses",
            );
        }
        let body = if self.at(Symbol::LBrace) {
            FunctionBody::Block(self.block()?)
        } else if self.eat(Symbol::FatArrow) {
            self.newlines();
            if self.at(Symbol::LBrace) && !self.legacy_09_compat {
                return self.fail(
                    "E-PARSE-FN-ARROW-BLOCK",
                    "`fn name() => { ... }` has been removed; write `fn name() { ... }` or `fn name() => expr;`",
                );
            } else if self.at(Symbol::LBrace) {
                FunctionBody::Block(self.block()?)
            } else {
                let value = self.expr(true)?;
                self.end()?;
                FunctionBody::Expression(value)
            }
        } else if self.eat(Symbol::Semicolon) {
            FunctionBody::Declaration
        } else if self.legacy_09_compat
            && matches!(
                self.peek().kind,
                TokenKind::Newline | TokenKind::Symbol(Symbol::RBrace) | TokenKind::Eof
            )
        {
            if self.peek().kind == TokenKind::Newline {
                self.bump();
            }
            FunctionBody::Declaration
        } else {
            return self.fail(
                "E-PARSE-FUNCTION-BODY",
                "function requires a block, arrow expression, or declaration semicolon",
            );
        };
        let fn_span = self.span_from(start);
        self.record_decl_name(fn_span, name_span);
        Ok(Function {
            semantic: Default::default(),
            name,
            generics,
            params,
            return_type,
            where_clause,
            with_contract,
            body,
            span: fn_span,
        })
    }
    pub(super) fn with_contract(&mut self) -> P<Option<Contract>> {
        if !self.eat_word("with") {
            return Ok(None);
        }
        let start = self.last;
        let mut items = Vec::new();
        loop {
            let item_start = self.peek().span;
            if self.eat_word("sync") {
                items.push(ContractItem::Sync(self.span_from(item_start)));
            } else if self.eat_word("trust") {
                items.push(ContractItem::Trust(self.span_from(item_start)));
            } else if self.eat(Symbol::At) {
                let path = self.dotted_scope_path()?;
                let scope = AccessTarget::Scope(ScopeRef { path });
                let mode = if self.eat(Symbol::Caret) {
                    AccessMode::Read
                } else if self.eat(Symbol::Tilde) {
                    AccessMode::Write
                } else if self.eat(Symbol::LBrace) {
                    AccessMode::Fields(self.field_access_list()?)
                } else {
                    return self.fail(
                        "E-PARSE-CONTRACT-ACCESS",
                        "expected `^`, `~`, or `{ ... }` after scope access target",
                    );
                };
                items.push(ContractItem::Access(Access {
                    scope,
                    mode,
                    span: self.span_from(item_start),
                }));
            } else if self.eat_word("self") {
                self.expect(Symbol::LBrace)?;
                let fields = self.field_access_list()?;
                items.push(ContractItem::Access(Access {
                    scope: AccessTarget::SelfReceiver,
                    mode: AccessMode::Fields(fields),
                    span: self.span_from(item_start),
                }));
            } else {
                return self.fail(
                    "E-PARSE-CONTRACT",
                    "expected `sync`, `trust`, `@scope^`/`@scope~`/`@scope{...}`, or `self{...}` after `with`",
                );
            }
            if !self.at(Symbol::Comma) {
                break;
            }
            let mut next = self.pos + 1;
            while self
                .tokens
                .get(next)
                .is_some_and(|t| t.kind == TokenKind::Newline)
            {
                next += 1;
            }
            let continues = self.tokens.get(next).is_some_and(|t| {
                t.kind == TokenKind::Symbol(Symbol::At)
                    || (t.kind == TokenKind::Identifier
                        && (self.text(t) == "sync"
                            || self.text(t) == "trust"
                            || (self.text(t) == "self"
                                && self
                                    .tokens
                                    .get(next + 1)
                                    .is_some_and(|n| n.kind == TokenKind::Symbol(Symbol::LBrace)))))
            });
            if !continues {
                break;
            }
            self.bump();
            self.newlines();
        }
        Ok(Some(Contract {
            items,
            span: self.span_from(start),
        }))
    }
    fn field_access_list(&mut self) -> P<Vec<FieldAccess>> {
        self.scoped(true, |p| {
            let mut list = Vec::new();
            while !p.at(Symbol::RBrace) {
                let start = p.peek().span;
                if p.eat(Symbol::At) {
                    list.push(FieldAccess::Place(p.span_from(start)));
                } else if p.eat_word("_") {
                    let unique = if p.eat(Symbol::Tilde) {
                        true
                    } else if p.eat(Symbol::Caret) {
                        false
                    } else {
                        return p.fail(
                            "E-PARSE-CONTRACT-ACCESS",
                            "expected `^` or `~` after `_` in field access contract",
                        );
                    };
                    list.push(FieldAccess::Field {
                        path: Vec::new(),
                        wildcard: true,
                        unique,
                        span: p.span_from(start),
                    });
                } else {
                    let mut path =
                        vec![p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?];
                    while p.eat(Symbol::Dot) {
                        path.push(
                            p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Reference)?,
                        );
                    }
                    let unique = if p.eat(Symbol::Tilde) {
                        true
                    } else if p.eat(Symbol::Caret) {
                        false
                    } else {
                        return p.fail(
                            "E-PARSE-CONTRACT-ACCESS",
                            "expected `^` or `~` after field path in access contract",
                        );
                    };
                    list.push(FieldAccess::Field {
                        path,
                        wildcard: false,
                        unique,
                        span: p.span_from(start),
                    });
                }
                if !p.eat(Symbol::Comma) {
                    break;
                }
            }
            p.expect(Symbol::RBrace)?;
            Ok(list)
        })
    }
    fn parameter(&mut self) -> P<Param> {
        let start = self.peek().span;
        let attributes = self.attributes()?;
        if self.at_word("give") {
            return self.fail(
                "E-PARSE-RETIRED-GIVE",
                "`give` has been removed; owned values move implicitly (`self` for consuming receivers)",
            );
        }
        let ghost = self.at_word("ghost")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|next| next.kind == TokenKind::Identifier);
        if ghost {
            self.bump();
            self.has_formal_or_ghost = true;
        }
        let mutable = self.eat_word("var");
        let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
        let name_span = self.last;
        if mutable && name == "self" {
            return self.fail(
                "E-PARSE-VAR-SELF",
                "`var self` is not allowed; use `self~` for an exclusive receiver or `self` for a consuming receiver",
            );
        }
        let ty = if name == "self" && !self.at(Symbol::Colon) {
            let self_ty = TypeRef {
                kind: TypeKind::Named {
                    path: vec!["Self".to_owned()],
                    args: Vec::new(),
                },
                span: self.last,
            };
            if self.eat(Symbol::Caret) {
                let sigil_end = self.last.end;
                let source = if self.peek().kind == TokenKind::Identifier
                    && self.peek().span.start == sigil_end
                {
                    Some(SourceRef::Path(self.dotted_scope_path()?))
                } else {
                    None
                };
                TypeRef {
                    kind: TypeKind::Ref {
                        ty: Box::new(self_ty),
                        unique: false,
                        source,
                    },
                    span: self.span_from(start),
                }
            } else if self.eat(Symbol::Tilde) {
                let sigil_end = self.last.end;
                let source = if self.peek().kind == TokenKind::Identifier
                    && self.peek().span.start == sigil_end
                {
                    Some(SourceRef::Path(self.dotted_scope_path()?))
                } else {
                    None
                };
                TypeRef {
                    kind: TypeKind::Ref {
                        ty: Box::new(self_ty),
                        unique: true,
                        source,
                    },
                    span: self.span_from(start),
                }
            } else if self.eat(Symbol::At) {
                let sigil_end = self.last.end;
                let scope = self.adjacent_scope_ref(sigil_end)?;
                TypeRef {
                    kind: TypeKind::ScopePtr {
                        ty: Box::new(self_ty),
                        scope,
                    },
                    span: self.span_from(start),
                }
            } else {
                self_ty
            }
        } else {
            self.expect(Symbol::Colon)?;
            if ghost
                && self.at_word("Proof")
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::Lt))
            {
                let p_start = self.bump().span;
                self.expect(Symbol::Lt)?;
                let inner_start = self.peek().span.start;
                let mut inner_end = inner_start;
                let mut paren = 0usize;
                let mut bracket = 0usize;
                let mut angle = 1usize;
                while angle > 0 && self.peek().kind != TokenKind::Eof {
                    match self.peek().kind {
                        TokenKind::Symbol(Symbol::LParen) => paren += 1,
                        TokenKind::Symbol(Symbol::RParen) => paren = paren.saturating_sub(1),
                        TokenKind::Symbol(Symbol::LBracket) => bracket += 1,
                        TokenKind::Symbol(Symbol::RBracket) => bracket = bracket.saturating_sub(1),
                        TokenKind::Symbol(Symbol::Lt) if paren == 0 && bracket == 0 => angle += 1,
                        TokenKind::Symbol(Symbol::Gt) if paren == 0 && bracket == 0 => {
                            let closes_param = self.tokens.get(self.pos + 1).is_some_and(|n| {
                                matches!(
                                    n.kind,
                                    TokenKind::Symbol(Symbol::Comma | Symbol::RParen)
                                        | TokenKind::Newline
                                        | TokenKind::Eof
                                )
                            });
                            if angle > 1 || closes_param {
                                angle -= 1;
                                if angle == 0 {
                                    self.bump();
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                    let tok = self.bump();
                    inner_end = tok.span.end;
                }
                let prop_text = if inner_end >= inner_start && inner_end <= self.source.text.len() {
                    self.source.text[inner_start..inner_end].trim().to_owned()
                } else {
                    String::new()
                };
                TypeRef {
                    kind: TypeKind::Named {
                        path: vec!["Proof".to_owned()],
                        args: vec![GenericArg::Const(Expr {
                            kind: ExprKind::Literal(Literal::String(prop_text)),
                            span: self.span_from(p_start),
                            semantic: Default::default(),
                        })],
                    },
                    span: self.span_from(p_start),
                }
            } else {
                self.ty()?
            }
        };
        let param_span = self.span_from(start);
        self.record_decl_name(param_span, name_span);
        Ok(Param {
            mutable,
            ghost,
            name,
            ty,
            attributes,
            span: param_span,
        })
    }
    fn aggregate(&mut self) -> P<(Aggregate, Span)> {
        self.expect_word("struct")?;
        let kind = AggregateKind::Struct;
        let has_scope_at = self.eat(Symbol::At);
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let generics = self.generics()?;
        let scope_addr = if has_scope_at {
            if self.eat(Symbol::Colon) {
                let width = self.ident()?;
                match width.as_str() {
                    "u32" => Some(ScopeAddr::U32),
                    "u16" => Some(ScopeAddr::U16),
                    _ => {
                        return self.fail(
                            "E-PARSE-COMPACT-SCOPE",
                            "compact scope width must be `u32` or `u16`",
                        );
                    }
                }
            } else {
                Some(ScopeAddr::Native)
            }
        } else {
            None
        };
        self.newlines();
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut fields = Vec::new();
            let mut methods = Vec::new();
            p.separators();
            while !p.at(Symbol::RBrace) {
                if p.peek().kind == TokenKind::Eof {
                    return p.fail("E-PARSE-EXPECTED", "unclosed aggregate declaration");
                }
                let start = p.peek().span;
                let attributes = p.attributes()?;
                let public = p.eat_word("pub");
                if p.at_word("fn") {
                    let function = p.function()?;
                    let method_span = p.span_from(start);
                    if let Some(fn_name_span) = p.decl_name_span(function.span) {
                        p.record_decl_name(method_span, fn_name_span);
                    }
                    methods.push(Item {
                        kind: ItemKind::Function(function),
                        attributes,
                        public,
                        span: method_span,
                    });
                } else if p.formal_item_kind_ahead().is_some() {
                    let mut meta = p.meta_item()?;
                    let pub_allowed = matches!(&meta, MetaItem::Spec { .. })
                        || matches!(
                            &meta,
                            MetaItem::Formal(f)
                                if matches!(
                                    f.kind,
                                    FormalItemKind::Spec
                                        | FormalItemKind::Model
                                        | FormalItemKind::Protocol
                                        | FormalItemKind::Inv
                                        | FormalItemKind::GhostStruct
                                )
                        );
                    if public && !pub_allowed {
                        return p.fail(
                            "E-PARSE-META-MODIFIER",
                            "`pub` is only valid on `#spec` declarations, not on `#proof` or other `#` items",
                        );
                    }
                    if let MetaItem::Formal(f) = &mut meta {
                        f.public = public;
                    }
                    p.has_formal_or_ghost = true;
                    methods.push(Item {
                        kind: ItemKind::Meta(meta),
                        attributes,
                        public,
                        span: p.span_from(start),
                    });
                } else {
                    if p.at_word("manages") {
                        return p.fail(
                            "E-PARSE-RETIRED-MANAGES",
                            "`manages` has been removed; declare ordinary owned fields on `struct`",
                        );
                    }
                    fields.push(p.field_after_prefix(start, attributes, public)?);
                }
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok((
                Aggregate {
                    kind,
                    scope_addr,
                    name,
                    generics,
                    fields,
                    methods,
                },
                name_span,
            ))
        })
    }
    fn field_after_prefix(
        &mut self,
        start: Span,
        attributes: Vec<Attribute>,
        public: bool,
    ) -> P<Field> {
        let ghost = self.at_word("ghost")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|next| next.kind == TokenKind::Identifier);
        if ghost {
            self.bump();
            self.has_formal_or_ghost = true;
        }
        let name = self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Binding)?;
        let name_span = self.last;
        self.expect(Symbol::Colon)?;
        let ty = self.ty()?;
        let default = if self.eat(Symbol::Eq) {
            self.newlines();
            Some(self.expr(true)?)
        } else {
            None
        };
        self.field_end()?;
        let field_span = self.span_from(start);
        self.record_decl_name(field_span, name_span);
        Ok(Field {
            name,
            ty,
            default,
            public,
            ghost,
            attributes,
            span: field_span,
        })
    }
    fn enum_decl(&mut self) -> P<(EnumDecl, Span)> {
        self.expect_word("enum")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let generics = self.generics()?;
        self.newlines();
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut variants = Vec::new();
            p.separators();
            while !p.at(Symbol::RBrace) {
                let start = p.peek().span;
                let attributes = p.attributes()?;
                let name = p.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Binding)?;
                let variant_name_span = p.last;
                let fields = if p.eat(Symbol::LParen) {
                    let fields = p.scoped(true, |p| {
                        let mut fields = Vec::new();
                        p.newlines();
                        while !p.at(Symbol::RParen) {
                            let start = p.peek().span;
                            if p.at_word("manages") {
                                return p.fail(
                                    "E-PARSE-RETIRED-MANAGES",
                                    "`manages` has been removed; declare ordinary owned fields",
                                );
                            }
                            let ty = p.ty()?;
                            fields.push(VariantTupleField {
                                ty,
                                span: p.span_from(start),
                            });
                            p.newlines();
                            if !p.eat(Symbol::Comma) {
                                break;
                            }
                            p.newlines();
                        }
                        p.expect(Symbol::RParen)?;
                        Ok(fields)
                    })?;
                    VariantFields::Tuple(fields)
                } else if p.eat(Symbol::LBrace) {
                    let mut fields = Vec::new();
                    p.separators();
                    while !p.at(Symbol::RBrace) {
                        let start = p.peek().span;
                        let attributes = p.attributes()?;
                        let public = p.eat_word("pub");
                        if p.at_word("manages") {
                            return p.fail(
                                "E-PARSE-RETIRED-MANAGES",
                                "`manages` has been removed; declare ordinary owned fields",
                            );
                        }
                        fields.push(p.field_after_prefix(start, attributes, public)?);
                        p.separators();
                    }
                    p.expect(Symbol::RBrace)?;
                    VariantFields::Record(fields)
                } else {
                    VariantFields::Unit
                };
                p.field_end()?;
                let variant_span = p.span_from(start);
                p.record_decl_name(variant_span, variant_name_span);
                variants.push(Variant {
                    name,
                    fields,
                    attributes,
                    span: variant_span,
                });
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok((
                EnumDecl {
                    name,
                    generics,
                    variants,
                },
                name_span,
            ))
        })
    }
    fn trait_decl(&mut self) -> P<(TraitDecl, Span)> {
        self.expect_word("trait")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let generics = self.generics()?;
        let bounds = if self.eat(Symbol::Colon) {
            self.bounds()?
        } else {
            Vec::new()
        };
        self.newlines();
        let members = self.members()?;
        Ok((
            TraitDecl {
                name,
                generics,
                bounds,
                members,
            },
            name_span,
        ))
    }
    fn impl_block(&mut self) -> P<ImplBlock> {
        self.expect_word("impl")?;
        let generics = self.generics()?;
        let negative = self.eat(Symbol::Bang);
        let first = self.ty()?;
        let (trait_type, target) = if self.eat_word("for") {
            (Some(first), self.ty()?)
        } else if negative {
            return self.fail(
                "E-PARSE-NEGATIVE-IMPL",
                "negative impl must be a trait impl (`impl !Trait for Type { ... }`)",
            );
        } else {
            (None, first)
        };
        let receiver_default = if self.eat(Symbol::LParen) {
            if trait_type.is_some() {
                return self.fail("E-PARSE-TRAIT-RECEIVER-DEFAULT", "a trait impl inherits receiver contracts from the trait and cannot declare a group receiver default");
            }
            Some(self.scoped(true, |p| {
                let param = p.parameter()?;
                if param.name != "self" || !param.attributes.is_empty() {
                    return p.fail(
                        "E-PARSE-RECEIVER-DEFAULT",
                        "impl receiver default must be `self: Type` with an optional give prefix",
                    );
                }
                p.expect(Symbol::RParen)?;
                Ok(param)
            })?)
        } else {
            None
        };
        self.newlines();
        let where_clause = self.where_clause()?;
        self.newlines();
        let members = self.members()?;
        Ok(ImplBlock {
            generics,
            negative,
            trait_type,
            target,
            receiver_default,
            where_clause,
            members,
        })
    }
    fn members(&mut self) -> P<Vec<Item>> {
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut members = Vec::new();
            p.separators();
            while !p.at(Symbol::RBrace) {
                let before = p.pos;
                let item = p.item(true)?;
                if !matches!(
                    item.kind,
                    ItemKind::Function(_)
                        | ItemKind::TypeAlias(_)
                        | ItemKind::Const(_)
                        | ItemKind::Meta(
                            MetaItem::Formal(_) | MetaItem::Spec { .. } | MetaItem::Proof { .. }
                        )
                ) {
                    p.pos = before;
                    return p.fail("E-PARSE-IMPL-MEMBER", "trait and impl bodies contain methods, associated types, or associated constants");
                }
                if matches!(item.kind, ItemKind::Meta(_)) {
                    p.has_formal_or_ghost = true;
                }
                members.push(item);
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok(members)
        })
    }
    fn type_alias(&mut self, associated: bool) -> P<(TypeAlias, Span)> {
        self.expect_word("type")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let generics = self.generics()?;
        let bounds = if associated && self.eat(Symbol::Colon) {
            self.bounds()?
        } else {
            Vec::new()
        };
        let value = if self.eat(Symbol::Eq) {
            self.newlines();
            let mut value = self.ty()?;
            // Only a direct dyn alias RHS accepts this block. A function body
            // after `-> &dyn Trait` is never consumed as a type binding block.
            if matches!(value.kind, TypeKind::Dyn { .. }) && self.at(Symbol::LBrace) {
                let bindings = self.dyn_bindings()?;
                let TypeKind::Dyn {
                    bindings: target, ..
                } = &mut value.kind
                else {
                    unreachable!()
                };
                *target = bindings;
            }
            Some(value)
        } else if associated {
            None
        } else {
            return self.fail("E-PARSE-TYPE-ALIAS", "module type alias requires a value");
        };
        self.end()?;
        Ok((
            TypeAlias {
                name,
                generics,
                bounds,
                value,
            },
            name_span,
        ))
    }
    fn dyn_bindings(&mut self) -> P<Vec<DynBinding>> {
        self.expect(Symbol::LBrace)?;
        self.scoped(false, |p| {
            let mut bindings = Vec::new();
            p.separators();
            while !p.at(Symbol::RBrace) && p.peek().kind != TokenKind::Eof {
                let binding = p.nested(|p| {
                    let start = p.peek().span;
                    let kind = if p.eat_word("type") {
                        let member = p.qualified_kind(QuoteNameNamespace::Type)?;
                        p.expect(Symbol::Eq)?;
                        DynBindingKind::Type {
                            member,
                            value: p.ty()?,
                        }
                    } else if p.eat_word("const") {
                        let member = p.qualified_kind(QuoteNameNamespace::Value)?;
                        p.expect(Symbol::Colon)?;
                        let ty = p.ty()?;
                        p.expect(Symbol::Eq)?;
                        DynBindingKind::Constant {
                            member,
                            ty,
                            value: p.expr(true)?,
                        }
                    } else if p.eat_word("fn") {
                        let member = p.qualified_kind(QuoteNameNamespace::Value)?;
                        let arguments = if p.eat(Symbol::DotLt) {
                            p.type_args_after_lt()?
                        } else if p.legacy_09_compat && p.eat(Symbol::ColonColon) {
                            p.type_args()?
                        } else if p.at(Symbol::ColonColon) {
                            return p.fail(
                                "E-PARSE-LEGACY-TURBOFISH",
                                "explicit generic application `::<T>` has been replaced by `.<T>` (run `zil fix` to migrate)",
                            );
                        } else {
                            return p.fail(
                                "E-PARSE-DYN-BINDING",
                                "dyn method specialization requires explicit type arguments `.<T>`",
                            );
                        };
                        DynBindingKind::Method { member, arguments }
                    } else {
                        return p.fail(
                        "E-PARSE-DYN-BINDING",
                        "dyn bindings contain type/const equations or explicit method applications",
                    );
                    };
                    let span = p.span_from(start);
                    p.end()?;
                    Ok(DynBinding { kind, span })
                })?;
                bindings.push(binding);
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok(bindings)
        })
    }
    fn const_decl(&mut self, associated: bool) -> P<(ConstDecl, Span)> {
        self.expect_word("const")?;
        let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
        let name_span = self.last;
        let mut consumed_eq = false;
        let ty = if self.eat(Symbol::Colon) {
            let (t, eq) = self.ty_before_binding_eq()?;
            consumed_eq = eq;
            Some(t)
        } else if associated {
            return self.fail(
                "E-PARSE-ASSOCIATED-CONST",
                "associated constant requires an explicit type",
            );
        } else {
            None
        };
        let value = if consumed_eq || self.eat(Symbol::Eq) {
            self.newlines();
            Some(self.expr(true)?)
        } else if associated {
            None
        } else {
            return self.fail("E-PARSE-CONST", "module constant requires an initializer");
        };
        self.end()?;
        Ok((ConstDecl { name, ty, value }, name_span))
    }
    pub(super) fn formal_item_kind_ahead(&mut self) -> Option<FormalItemKind> {
        if !self.at(Symbol::Hash) {
            return None;
        }
        let next = self.tokens.get(self.pos + 1)?;
        if next.kind != TokenKind::Identifier {
            return None;
        }
        Self::formal_item_kind_word(next.text(&self.source.text))
    }
    fn formal_item_kind_word(word: &str) -> Option<FormalItemKind> {
        match word {
            "spec" => Some(FormalItemKind::Spec),
            "inv" => Some(FormalItemKind::Inv),
            "model" => Some(FormalItemKind::Model),
            "lemma" => Some(FormalItemKind::Lemma),
            "law" => Some(FormalItemKind::Law),
            "protocol" => Some(FormalItemKind::Protocol),
            "proof" => Some(FormalItemKind::Proof),
            "axiom" => Some(FormalItemKind::Axiom),
            "ghost" => Some(FormalItemKind::GhostStruct),
            _ => None,
        }
    }
    pub(super) fn scan_formal_raw(&mut self, allow_line_form: bool) -> P<(String, Span)> {
        let raw_start = self.peek().span.start;
        let mut raw_end = raw_start;
        let mut end_span = self.last;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut brace = 0usize;
        let mut seen_brace = false;
        while self.peek().kind != TokenKind::Eof {
            if paren == 0 && bracket == 0 && brace == 0 {
                if seen_brace {
                    break;
                }
                if self.at(Symbol::Semicolon) {
                    let t = self.bump();
                    raw_end = t.span.start;
                    end_span = t.span;
                    break;
                }
                if self.at(Symbol::RBrace) {
                    break;
                }
                if allow_line_form {
                    if self.peek().kind == TokenKind::Newline {
                        let mut look = self.pos + 1;
                        while self
                            .tokens
                            .get(look)
                            .is_some_and(|t| t.kind == TokenKind::Newline)
                        {
                            look += 1;
                        }
                        let next_is_lbrace = self
                            .tokens
                            .get(look)
                            .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace));
                        if !next_is_lbrace {
                            break;
                        }
                    } else if raw_end > raw_start && !self.at(Symbol::LBrace) {
                        let next_start = self.peek().span.start;
                        if next_start >= raw_end
                            && self
                                .source
                                .text
                                .get(raw_end..next_start)
                                .is_some_and(|gap| gap.contains('\n'))
                        {
                            break;
                        }
                    }
                }
            }
            match self.peek().kind {
                TokenKind::Symbol(Symbol::LParen) => paren += 1,
                TokenKind::Symbol(Symbol::RParen) => paren = paren.saturating_sub(1),
                TokenKind::Symbol(Symbol::LBracket) => bracket += 1,
                TokenKind::Symbol(Symbol::RBracket) => bracket = bracket.saturating_sub(1),
                TokenKind::Symbol(Symbol::LBrace) => {
                    brace += 1;
                    seen_brace = true;
                }
                TokenKind::Symbol(Symbol::RBrace) => {
                    if brace == 0 {
                        break;
                    }
                    brace -= 1;
                    let t = self.bump();
                    raw_end = t.span.end;
                    end_span = t.span;
                    if brace == 0 && paren == 0 && bracket == 0 {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            let t = self.bump();
            if t.kind != TokenKind::Newline {
                raw_end = t.span.end;
                end_span = t.span;
            }
        }
        if paren != 0 || bracket != 0 || brace != 0 {
            return self.fail(
                "E-PARSE-FORMAL-UNCLOSED",
                "unclosed delimiter in formal declaration",
            );
        }
        let raw = if raw_end >= raw_start && raw_end <= self.source.text.len() {
            self.source.text[raw_start..raw_end].trim().to_owned()
        } else {
            String::new()
        };
        Ok((raw, end_span))
    }
    fn meta_item(&mut self) -> P<MetaItem> {
        let hash_span = self.expect(Symbol::Hash)?.span;
        if self.eat_word("if") {
            let condition = self.meta_condition()?;
            self.newlines();
            self.expect(Symbol::LBrace)?;
            let then_items = self.scoped(false, |p| {
                let items = p.item_list(true);
                p.expect(Symbol::RBrace)?;
                Ok(items)
            })?;
            self.newlines();
            let else_items = if self.eat_word("else") {
                self.newlines();
                self.expect(Symbol::LBrace)?;
                self.scoped(false, |p| {
                    let items = p.item_list(true);
                    p.expect(Symbol::RBrace)?;
                    Ok(items)
                })?
            } else {
                Vec::new()
            };
            Ok(MetaItem::If {
                condition,
                then_items,
                else_items,
            })
        } else if self.eat_word("for") {
            let (binding, iterable) = self.meta_iteration()?;
            self.newlines();
            self.expect(Symbol::LBrace)?;
            let items = self.scoped(false, |p| {
                let items = p.item_list(true);
                p.expect(Symbol::RBrace)?;
                Ok(items)
            })?;
            Ok(MetaItem::For {
                binding,
                iterable,
                items,
            })
        } else if self.eat_word("emit") {
            let value = self.expr(true)?;
            self.end()?;
            Ok(MetaItem::Emit(value))
        } else if self.eat_word("spec") {
            let start = self.last;
            self.has_formal_or_ghost = true;
            let is_anchor = self.at_word("assume")
                || self.at(Symbol::LBrace)
                || (self.peek().kind == TokenKind::Identifier
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace)));
            if is_anchor {
                let assume = self.eat_word("assume");
                let name = if self.peek().kind == TokenKind::Identifier {
                    let tok = self.bump();
                    Some(self.text(&tok).to_owned())
                } else {
                    None
                };
                self.newlines();
                if !self.at(Symbol::LBrace) {
                    return self.fail("E-PARSE-EXPECTED", "`#spec` requires a `{ ... }` body");
                }
                let body = self.token_tree()?;
                Ok(MetaItem::Spec {
                    name,
                    assume,
                    body,
                    span: self.span_from(start),
                })
            } else {
                let (raw, end_span) = self.scan_formal_raw(false)?;
                Ok(MetaItem::Formal(FormalItem {
                    kind: FormalItemKind::Spec,
                    raw,
                    public: false,
                    origin: FormalOrigin::Inline,
                    span: Span::new(hash_span.file, hash_span.start, end_span.end),
                }))
            }
        } else if self.eat_word("proof") {
            let start = self.last;
            self.has_formal_or_ghost = true;
            let is_anchor = self.at(Symbol::LBrace)
                || (self.peek().kind == TokenKind::Identifier
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(|t| t.kind == TokenKind::Symbol(Symbol::LBrace)));
            if is_anchor {
                let name = if self.peek().kind == TokenKind::Identifier {
                    let tok = self.bump();
                    Some(self.text(&tok).to_owned())
                } else {
                    None
                };
                self.newlines();
                if !self.at(Symbol::LBrace) {
                    return self.fail("E-PARSE-EXPECTED", "`#proof` requires a `{ ... }` body");
                }
                let body = self.token_tree()?;
                Ok(MetaItem::Proof {
                    name,
                    body,
                    span: self.span_from(start),
                })
            } else {
                let (raw, end_span) = self.scan_formal_raw(false)?;
                Ok(MetaItem::Formal(FormalItem {
                    kind: FormalItemKind::Proof,
                    raw,
                    public: false,
                    origin: FormalOrigin::Inline,
                    span: Span::new(hash_span.file, hash_span.start, end_span.end),
                }))
            }
        } else if let Some(kind) = self
            .tokens
            .get(self.pos)
            .filter(|t| t.kind == TokenKind::Identifier)
            .and_then(|t| Self::formal_item_kind_word(t.text(&self.source.text)))
        {
            self.bump();
            self.has_formal_or_ghost = true;
            let allow_line = matches!(
                kind,
                FormalItemKind::Model | FormalItemKind::Law | FormalItemKind::Axiom
            );
            let (raw, end_span) = self.scan_formal_raw(allow_line)?;
            Ok(MetaItem::Formal(FormalItem {
                kind,
                raw,
                public: false,
                origin: FormalOrigin::Inline,
                span: Span::new(hash_span.file, hash_span.start, end_span.end),
            }))
        } else {
            self.fail(
                "E-PARSE-HASH-DISPATCH",
                "declaration `#` requires if, for, emit, spec, proof, or a formal keyword on the same logical line",
            )
        }
    }
}
