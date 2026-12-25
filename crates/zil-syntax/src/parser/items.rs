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
            let kind = if p.at_word("fn") { ItemKind::Function(p.function()?) }
                else if p.at_word("struct") { ItemKind::Aggregate(p.aggregate()?) }
                else if p.at_word("resource") || p.at_word("package") {
                    return p.fail(
                        "E-PARSE-RETIRED-AGGREGATE",
                        "`resource` and `package` have been removed; declare an owned `struct` with `Drop` or `Linear` (or `struct @S` for grouped scope teardown)",
                    );
                }
                else if p.at_word("enum") { ItemKind::Enum(p.enum_decl()?) }
                else if p.at_word("trait") { ItemKind::Trait(p.trait_decl()?) }
                else if p.at_word("impl") { ItemKind::Impl(p.impl_block()?) }
                else if p.at_word("type") { ItemKind::TypeAlias(p.type_alias(associated)?) }
                else if p.at_word("const") { ItemKind::Const(p.const_decl(associated)?) }
                else if p.eat_word("trust") {
                    if p.eat_word("extern") {
                        if p.peek().kind != TokenKind::String { return p.fail("E-PARSE-EXTERN-ABI", "extern requires a string ABI"); }
                        let token = p.bump();
                        let abi = p.text(&token).to_owned();
                        ItemKind::Extern { abi, trusted: true, function: p.function()? }
                    } else if p.at_word("impl") {
                        return p.fail("E-PARSE-TRUST-IMPL-UNSUPPORTED", "`trust impl` is not supported in ZIL 0.10");
                    } else {
                        return p.fail("E-PARSE-EXPECTED", "`trust` at item level is only allowed before `extern`");
                    }
                }
                else if p.eat_word("extern") {
                    if p.peek().kind != TokenKind::String { return p.fail("E-PARSE-EXTERN-ABI", "extern requires a string ABI"); }
                    let token = p.bump();
                    let abi = p.text(&token).to_owned();
                    ItemKind::Extern { abi, trusted: false, function: p.function()? }
                } else if p.at_word("import") || p.at_word("syntax") {
                    if public || !attributes.is_empty() { return p.fail("E-PARSE-IMPORT-MODIFIER", "import does not accept item attributes or pub"); }
                    ItemKind::Import(p.import()?)
                } else if p.at(Symbol::Hash) {
                    if !attributes.is_empty() { return p.fail("E-PARSE-META-MODIFIER", "compile-time declaration does not accept item attributes"); }
                    let meta = p.meta_item()?;
                    if public && !matches!(meta, MetaItem::Spec { .. }) {
                        return p.fail("E-PARSE-META-MODIFIER", "only `#spec` may be declared `pub`; `#proof` and compile-time `#if`/`#for` declarations cannot be `pub`");
                    }
                    ItemKind::Meta(meta)
                } else if !attributes.is_empty() {
                    return p.fail("E-PARSE-ATTRIBUTE-ATTACHMENT", "attributes require a following declaration, field, variant, or parameter");
                } else { return p.fail("E-PARSE-MODULE-STATEMENT", "module scope requires a declaration; executable statements belong inside a function"); };
            Ok(Item { kind, attributes, public, span: p.span_from(start) })
        })
    }
    fn import(&mut self) -> P<Import> {
        let syntax = self.eat_word("syntax");
        if syntax {
            self.expect_word("use")?;
        } else {
            self.expect_word("import")?;
        }
        let mut path = vec![self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Reference)?];
        while self.eat(Symbol::Dot) {
            self.newlines();
            path.push(self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Reference)?);
        }
        if self.at(Symbol::Slash) {
            return self.fail(
                "E-PARSE-IMPORT-SEPARATOR",
                "module paths use dots; replace '/' with '.' (for example import a.b)",
            );
        }
        let alias = if self.eat_word("as") {
            Some(self.ident_kind(QuoteNameNamespace::Module, QuoteNameRole::Binding)?)
        } else if syntax {
            return self.fail(
                "E-PARSE-SYNTAX-ALIAS",
                "syntax use requires an explicit alias",
            );
        } else {
            None
        };
        self.end()?;
        Ok(Import {
            path,
            alias,
            syntax,
        })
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
        Ok(Function {
            semantic: Default::default(),
            name,
            generics,
            params,
            return_type,
            where_clause,
            with_contract,
            body,
            span: self.span_from(start),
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
        let mutable = self.eat_word("var");
        let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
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
            self.ty()?
        };
        Ok(Param {
            mutable,
            name,
            ty,
            attributes,
            span: self.span_from(start),
        })
    }
    fn aggregate(&mut self) -> P<Aggregate> {
        self.expect_word("struct")?;
        let kind = AggregateKind::Struct;
        let has_scope_at = self.eat(Symbol::At);
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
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
                    methods.push(Item {
                        kind: ItemKind::Function(function),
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
            Ok(Aggregate {
                kind,
                scope_addr,
                name,
                generics,
                fields,
                methods,
            })
        })
    }
    fn field_after_prefix(
        &mut self,
        start: Span,
        attributes: Vec<Attribute>,
        public: bool,
    ) -> P<Field> {
        let name = self.ident_kind(QuoteNameNamespace::Member, QuoteNameRole::Binding)?;
        self.expect(Symbol::Colon)?;
        let ty = self.ty()?;
        let default = if self.eat(Symbol::Eq) {
            self.newlines();
            Some(self.expr(true)?)
        } else {
            None
        };
        self.field_end()?;
        Ok(Field {
            name,
            ty,
            default,
            public,
            attributes,
            span: self.span_from(start),
        })
    }
    fn enum_decl(&mut self) -> P<EnumDecl> {
        self.expect_word("enum")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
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
                variants.push(Variant {
                    name,
                    fields,
                    attributes,
                    span: p.span_from(start),
                });
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok(EnumDecl {
                name,
                generics,
                variants,
            })
        })
    }
    fn trait_decl(&mut self) -> P<TraitDecl> {
        self.expect_word("trait")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
        let generics = self.generics()?;
        let bounds = if self.eat(Symbol::Colon) {
            self.bounds()?
        } else {
            Vec::new()
        };
        self.newlines();
        let members = self.members()?;
        Ok(TraitDecl {
            name,
            generics,
            bounds,
            members,
        })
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
                if !matches!(item.kind, ItemKind::Function(_) | ItemKind::TypeAlias(_) | ItemKind::Const(_)) {
                    p.pos = before;
                    return p.fail("E-PARSE-IMPL-MEMBER", "trait and impl bodies contain methods, associated types, or associated constants");
                }
                members.push(item);
                p.separators();
            }
            p.expect(Symbol::RBrace)?;
            Ok(members)
        })
    }
    fn type_alias(&mut self, associated: bool) -> P<TypeAlias> {
        self.expect_word("type")?;
        let name = self.ident_kind(QuoteNameNamespace::Type, QuoteNameRole::Binding)?;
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
        Ok(TypeAlias {
            name,
            generics,
            bounds,
            value,
        })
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
    fn const_decl(&mut self, associated: bool) -> P<ConstDecl> {
        self.expect_word("const")?;
        let name = self.ident_kind(QuoteNameNamespace::Value, QuoteNameRole::Binding)?;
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
        Ok(ConstDecl { name, ty, value })
    }
    fn meta_item(&mut self) -> P<MetaItem> {
        self.expect(Symbol::Hash)?;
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
        } else if self.eat_word("proof") {
            let start = self.last;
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
            self.fail(
                "E-PARSE-HASH-DISPATCH",
                "declaration `#` requires if, for, emit, spec, or proof on the same logical line",
            )
        }
    }
}
