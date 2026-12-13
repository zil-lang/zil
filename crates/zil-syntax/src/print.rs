//! Canonical AST printer driven by `crate::syntax_table` (`zil_scope.md §2.5`).
//!
//! All surface operator/sigil spellings come from `crate::syntax_table`; changing
//! a surface symbol requires updating only `syntax_table.rs`.

use crate::ast::*;
use crate::syntax_table::{NodeForm, assign_op_form, binary_op_form, surface};
use zil_base::{FileId, Span};

/// Target surface style for printing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintStyle {
    /// Canonical ZIL 2.0 surface syntax from `syntax_table`.
    Zil2,
    /// Temporary 1.5 emission used during Stage 1A pre-cutover round-trip checks;
    /// removed at the Stage 1B cutover.
    Zil15,
}

pub fn print_module(module: &Module) -> String {
    print_module_with_style(module, PrintStyle::Zil2)
}

pub fn print_module_with_style(module: &Module, style: PrintStyle) -> String {
    let mut p = Printer::new(style);
    p.module(module);
    p.out
}

pub fn print_type(ty: &TypeRef) -> String {
    print_type_with_style(ty, PrintStyle::Zil2)
}

pub fn print_type_with_style(ty: &TypeRef, style: PrintStyle) -> String {
    let mut p = Printer::new(style);
    p.ty(ty);
    p.out
}

pub fn print_expr(expr: &Expr) -> String {
    print_expr_with_style(expr, PrintStyle::Zil2)
}

pub fn print_expr_with_style(expr: &Expr, style: PrintStyle) -> String {
    let mut p = Printer::new(style);
    p.expr(expr);
    p.out
}

pub fn print_pattern(pat: &Pattern) -> String {
    print_pattern_with_style(pat, PrintStyle::Zil2)
}

pub fn print_pattern_with_style(pat: &Pattern, style: PrintStyle) -> String {
    let mut p = Printer::new(style);
    p.pattern(pat);
    p.out
}

struct Printer {
    style: PrintStyle,
    out: String,
    indent: usize,
}

impl Printer {
    fn new(style: PrintStyle) -> Self {
        Self {
            style,
            out: String::new(),
            indent: 0,
        }
    }

    fn push(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn push_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
    }

    fn module(&mut self, module: &Module) {
        for (i, item) in module.items.iter().enumerate() {
            if i > 0 {
                self.push("\n");
            }
            self.item(item);
            self.push("\n");
        }
    }

    fn attributes(&mut self, attrs: &[Attribute], inline: bool) {
        for attr in attrs {
            if !inline {
                self.push_indent();
            }
            self.push("#[");
            self.push(&attr.path.join("."));
            if !attr.arguments.is_empty() {
                self.push("(");
                for (i, a) in attr.arguments.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.expr(a);
                }
                self.push(")");
            } else if let Some(s) = &attr.string_value {
                self.push(" = ");
                self.push(s);
            }
            self.push("]");
            if inline {
                self.push(" ");
            } else {
                self.push("\n");
            }
        }
    }

    fn item(&mut self, item: &Item) {
        self.attributes(&item.attributes, false);
        self.push_indent();
        if item.public {
            self.push("pub ");
        }
        match &item.kind {
            ItemKind::Import(imp) => {
                if imp.syntax {
                    self.push("syntax use ");
                } else {
                    self.push("import ");
                }
                self.push(&imp.path.join("."));
                if let Some(alias) = &imp.alias {
                    self.push(" as ");
                    self.push(alias);
                }
            }
            ItemKind::Function(f) => self.function(f),
            ItemKind::Aggregate(a) => self.aggregate(a),
            ItemKind::Enum(e) => self.enum_decl(e),
            ItemKind::Trait(t) => self.trait_decl(t),
            ItemKind::Impl(i) => self.impl_block(i),
            ItemKind::TypeAlias(ta) => self.type_alias(ta),
            ItemKind::Const(c) => self.const_decl(c),
            ItemKind::Extern { abi, function } => {
                self.push("extern ");
                self.push(abi);
                self.push(" ");
                self.function(function);
            }
            ItemKind::Meta(m) => self.meta_item(m),
        }
    }

    fn function(&mut self, f: &Function) {
        self.push("fn ");
        self.push(&f.name);
        self.generics(&f.generics);
        self.push("(");
        for (i, p) in f.params.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.param(p);
        }
        self.push(")");
        if let Some(ret) = &f.return_type {
            self.push(" -> ");
            self.ty(ret);
        }
        self.where_clause(&f.where_clause);
        if let Some(contract) = &f.with_contract {
            self.push(" ");
            self.with_contract(contract);
        }
        if !f.contract.is_empty() {
            self.push(" contract { ");
            for (i, c) in f.contract.iter().enumerate() {
                if i > 0 {
                    self.push("; ");
                }
                self.push(&c.name);
                self.push("(");
                for (j, t) in c.terms.iter().enumerate() {
                    if j > 0 {
                        self.push(", ");
                    }
                    self.contract_term(t);
                }
                self.push(")");
            }
            self.push(" }");
        }
        match &f.body {
            FunctionBody::Block(b) => {
                self.push(" ");
                self.block(b);
            }
            FunctionBody::Expression(e) => {
                self.push(" => ");
                self.expr(e);
            }
            FunctionBody::Declaration => self.push(";"),
        }
    }

    fn contract_term(&mut self, t: &ContractTerm) {
        self.push(&t.path.join("."));
        if !t.type_args.is_empty() {
            self.generic_args(&t.type_args);
        }
        if !t.arguments.is_empty() {
            self.push("(");
            for (i, a) in t.arguments.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.contract_term(a);
            }
            self.push(")");
        } else if let Some(idx) = &t.index {
            self.push("[");
            self.contract_term(idx);
            self.push("]");
        }
    }

    fn with_contract(&mut self, c: &Contract) {
        self.push(surface(NodeForm::Contract));
        self.push(" ");
        for (i, item) in c.items.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            match item {
                ContractItem::Sync(_) => self.push("sync"),
                ContractItem::Access(a) => {
                    match &a.scope {
                        AccessTarget::Scope(s) => {
                            self.push(surface(NodeForm::ScopeParam));
                            self.push(&s.path.join("."));
                        }
                        AccessTarget::SelfReceiver => self.push("self"),
                    }
                    match &a.mode {
                        AccessMode::Read => self.push(surface(NodeForm::AccessRead)),
                        AccessMode::Write => self.push(surface(NodeForm::AccessWrite)),
                        AccessMode::Fields(fields) => {
                            self.push("{");
                            for (j, f) in fields.iter().enumerate() {
                                if j > 0 {
                                    self.push(", ");
                                }
                                match f {
                                    FieldAccess::Place(_) => self.push(surface(NodeForm::Place)),
                                    FieldAccess::Field {
                                        path,
                                        wildcard,
                                        unique,
                                        ..
                                    } => {
                                        if *wildcard {
                                            self.push("_");
                                        } else {
                                            self.push(&path.join("."));
                                        }
                                        self.push(surface(if *unique {
                                            NodeForm::AccessWrite
                                        } else {
                                            NodeForm::AccessRead
                                        }));
                                    }
                                }
                            }
                            self.push("}");
                        }
                    }
                }
            }
        }
    }

    fn param(&mut self, p: &Param) {
        self.attributes(&p.attributes, true);
        if p.give {
            self.push("give ");
        }
        self.push(&p.name);
        self.push(": ");
        self.ty(&p.ty);
    }

    fn generics(&mut self, params: &[GenericParam]) {
        if params.is_empty() {
            return;
        }
        self.push("<");
        for (i, g) in params.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            match &g.kind {
                GenericParamKind::Scope => {
                    match self.style {
                        PrintStyle::Zil2 => self.push(surface(NodeForm::ScopeParam)),
                        PrintStyle::Zil15 => self.push("life "),
                    }
                    self.push(&g.name);
                }
                GenericParamKind::Const(ty) => {
                    self.push("#");
                    self.push(&g.name);
                    self.push(": ");
                    self.ty(ty);
                }
                GenericParamKind::Type(bounds) => {
                    self.push(&g.name);
                    if !bounds.is_empty() {
                        self.push(": ");
                        self.bounds(bounds);
                    }
                }
            }
        }
        self.push(">");
    }

    fn bounds(&mut self, bounds: &[TypeRef]) {
        for (i, b) in bounds.iter().enumerate() {
            if i > 0 {
                self.push(" + ");
            }
            self.ty(b);
        }
    }

    fn where_clause(&mut self, clauses: &[BoundClause]) {
        if clauses.is_empty() {
            return;
        }
        self.push(" where ");
        for (i, c) in clauses.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            match &c.subject {
                BoundSubject::Scope(name) => {
                    match self.style {
                        PrintStyle::Zil2 => self.push(surface(NodeForm::ScopeParam)),
                        PrintStyle::Zil15 => self.push("'"),
                    }
                    self.push(name);
                    self.push(": ");
                    if let Some(bound) = &c.scope_bound {
                        match self.style {
                            PrintStyle::Zil2 => self.push(surface(NodeForm::ScopeParam)),
                            PrintStyle::Zil15 => self.push("'"),
                        }
                        self.push(bound);
                    }
                }
                BoundSubject::Type(ty) => {
                    self.ty(ty);
                    self.push(": ");
                    self.bounds(&c.bounds);
                }
            }
        }
    }

    fn aggregate(&mut self, a: &Aggregate) {
        match a.kind {
            AggregateKind::Struct => self.push("struct "),
            AggregateKind::Resource => self.push("resource "),
            AggregateKind::Package => self.push("package "),
        }
        if a.scope_addr.is_some() {
            self.push(surface(NodeForm::ScopeParam));
        }
        self.push(&a.name);
        self.generics(&a.generics);
        if let Some(addr) = a.scope_addr {
            match addr {
                ScopeAddr::Native => {}
                ScopeAddr::U32 => self.push(": u32"),
                ScopeAddr::U16 => self.push(": u16"),
            }
        }
        self.push(" {\n");
        self.indent += 1;
        for f in &a.fields {
            self.field(f);
            self.push("\n");
        }
        for m in &a.methods {
            self.item(m);
            self.push("\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn field(&mut self, f: &Field) {
        self.attributes(&f.attributes, false);
        self.push_indent();
        if f.public {
            self.push("pub ");
        }
        if f.manages {
            self.push("manages ");
        }
        self.push(&f.name);
        self.push(": ");
        self.ty(&f.ty);
        if let Some(def) = &f.default {
            self.push(" = ");
            self.expr(def);
        }
        self.push(",");
    }

    fn enum_decl(&mut self, e: &EnumDecl) {
        self.push("enum ");
        self.push(&e.name);
        self.generics(&e.generics);
        self.push(" {\n");
        self.indent += 1;
        for v in &e.variants {
            self.attributes(&v.attributes, false);
            self.push_indent();
            self.push(&v.name);
            match &v.fields {
                VariantFields::Unit => {}
                VariantFields::Tuple(fields) => {
                    self.push("(");
                    for (i, f) in fields.iter().enumerate() {
                        if i > 0 {
                            self.push(", ");
                        }
                        if f.manages {
                            self.push("manages ");
                        }
                        self.ty(&f.ty);
                    }
                    self.push(")");
                }
                VariantFields::Record(fields) => {
                    self.push(" {\n");
                    self.indent += 1;
                    for f in fields {
                        self.field(f);
                        self.push("\n");
                    }
                    self.indent -= 1;
                    self.push_indent();
                    self.push("}");
                }
            }
            self.push(",\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn trait_decl(&mut self, t: &TraitDecl) {
        self.push("trait ");
        self.push(&t.name);
        self.generics(&t.generics);
        if !t.bounds.is_empty() {
            self.push(": ");
            self.bounds(&t.bounds);
        }
        self.push(" {\n");
        self.indent += 1;
        for m in &t.members {
            self.item(m);
            self.push("\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn impl_block(&mut self, i: &ImplBlock) {
        self.push("impl");
        self.generics(&i.generics);
        self.push(" ");
        if let Some(tr) = &i.trait_type {
            self.ty(tr);
            self.push(" for ");
        }
        self.ty(&i.target);
        if let Some(recv) = &i.receiver_default {
            self.push(" (");
            self.param(recv);
            self.push(")");
        }
        self.where_clause(&i.where_clause);
        self.push(" {\n");
        self.indent += 1;
        for m in &i.members {
            self.item(m);
            self.push("\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn type_alias(&mut self, ta: &TypeAlias) {
        self.push("type ");
        self.push(&ta.name);
        self.generics(&ta.generics);
        if !ta.bounds.is_empty() {
            self.push(": ");
            self.bounds(&ta.bounds);
        }
        if let Some(val) = &ta.value {
            self.push(" = ");
            self.ty(val);
        }
    }

    fn const_decl(&mut self, c: &ConstDecl) {
        self.push("const ");
        self.push(&c.name);
        if let Some(ty) = &c.ty {
            self.push(": ");
            self.ty(ty);
        }
        if let Some(val) = &c.value {
            self.push(" = ");
            self.expr(val);
        }
    }

    fn meta_item(&mut self, m: &MetaItem) {
        match m {
            MetaItem::If {
                condition,
                then_items,
                else_items,
            } => {
                self.push("#if (");
                self.expr(condition);
                self.push(") {\n");
                self.indent += 1;
                for it in then_items {
                    self.item(it);
                    self.push("\n");
                }
                self.indent -= 1;
                self.push_indent();
                self.push("}");
                if !else_items.is_empty() {
                    self.push(" else {\n");
                    self.indent += 1;
                    for it in else_items {
                        self.item(it);
                        self.push("\n");
                    }
                    self.indent -= 1;
                    self.push_indent();
                    self.push("}");
                }
            }
            MetaItem::For {
                binding,
                iterable,
                items,
            } => {
                self.push("#for (");
                self.push(binding);
                self.push(" in ");
                self.expr(iterable);
                self.push(") {\n");
                self.indent += 1;
                for it in items {
                    self.item(it);
                    self.push("\n");
                }
                self.indent -= 1;
                self.push_indent();
                self.push("}");
            }
            MetaItem::Emit(e) => {
                self.push("#emit ");
                self.expr(e);
            }
        }
    }

    fn generic_args(&mut self, args: &[GenericArg]) {
        self.push("<");
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            match a {
                GenericArg::Scope(s) => {
                    match self.style {
                        PrintStyle::Zil2 => self.push(surface(NodeForm::ScopeParam)),
                        PrintStyle::Zil15 => self.push("'"),
                    }
                    self.push(&s.path.join("."));
                }
                GenericArg::Type(t) => self.ty(t),
                GenericArg::Const(e) => self.expr(e),
                GenericArg::AssociatedBinding(b) => self.dyn_binding_inline(b),
            }
        }
        self.push(">");
    }

    fn dyn_binding_inline(&mut self, b: &DynBinding) {
        match &b.kind {
            DynBindingKind::Type { member, value } => {
                self.push(&member.join("."));
                self.push(" = ");
                self.ty(value);
            }
            DynBindingKind::Constant { member, ty, value } => {
                self.push("const ");
                self.push(&member.join("."));
                self.push(": ");
                self.ty(ty);
                self.push(" = ");
                self.expr(value);
            }
            DynBindingKind::Method { member, arguments } => {
                self.push("fn ");
                self.push(&member.join("."));
                self.push("::");
                self.generic_args(arguments);
            }
        }
    }

    fn source_ref(&mut self, src: &SourceRef) {
        match src {
            SourceRef::Path(p) => self.push(&p.join(".")),
            SourceRef::Set(items) => {
                self.push("(");
                for (i, s) in items.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.source_ref(s);
                }
                self.push(")");
            }
        }
    }

    fn ty_needs_parens_for_postfix(kind: &TypeKind) -> bool {
        matches!(
            kind,
            TypeKind::Union(_)
                | TypeKind::ErrorUnion { .. }
                | TypeKind::Function { .. }
                | TypeKind::ForeignFunction { .. }
                | TypeKind::ForScope { .. }
                | TypeKind::Impl(_)
        )
    }

    fn ty(&mut self, ty: &TypeRef) {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                let callable =
                    path.len() == 1 && matches!(path[0].as_str(), "Fn" | "FnMut" | "FnOnce");
                if callable && args.len() == 2 {
                    self.push(&path[0]);
                    self.push("(");
                    if let GenericArg::Type(TypeRef {
                        kind: TypeKind::Tuple(params),
                        ..
                    }) = &args[0]
                    {
                        for (i, p) in params.iter().enumerate() {
                            if i > 0 {
                                self.push(", ");
                            }
                            self.ty(p);
                        }
                    }
                    self.push(") -> ");
                    if let GenericArg::Type(res) = &args[1] {
                        self.ty(res);
                    }
                } else {
                    self.push(&path.join("."));
                    if !args.is_empty() {
                        self.generic_args(args);
                    }
                }
            }
            TypeKind::Ref {
                ty: inner,
                unique,
                source,
            } => match self.style {
                PrintStyle::Zil2 => {
                    if Self::ty_needs_parens_for_postfix(&inner.kind) {
                        self.push("(");
                        self.ty(inner);
                        self.push(")");
                    } else {
                        self.ty(inner);
                    }
                    self.push(surface(if *unique {
                        NodeForm::RefUnique
                    } else {
                        NodeForm::RefShared
                    }));
                    if let Some(src) = source {
                        self.source_ref(src);
                    }
                }
                PrintStyle::Zil15 => {
                    self.push("&");
                    if let Some(src) = source {
                        self.push("'");
                        self.source_ref(src);
                        self.push(" ");
                    }
                    if *unique {
                        self.push("mut ");
                    }
                    if Self::ty_needs_parens_for_postfix(&inner.kind) {
                        self.push("(");
                        self.ty(inner);
                        self.push(")");
                    } else {
                        self.ty(inner);
                    }
                }
            },
            TypeKind::ScopePtr { ty: inner, scope } => {
                if Self::ty_needs_parens_for_postfix(&inner.kind) {
                    self.push("(");
                    self.ty(inner);
                    self.push(")");
                } else {
                    self.ty(inner);
                }
                self.push(surface(NodeForm::ScopePtr));
                if let Some(s) = scope {
                    self.push(&s.path.join("."));
                }
            }
            TypeKind::RawPtr { ty: inner, write } => {
                if Self::ty_needs_parens_for_postfix(&inner.kind) {
                    self.push("(");
                    self.ty(inner);
                    self.push(")");
                } else {
                    self.ty(inner);
                }
                self.push(surface(if *write {
                    NodeForm::RawPtrWrite
                } else {
                    NodeForm::RawPtrRead
                }));
            }
            TypeKind::Optional { ty: inner } => {
                if Self::ty_needs_parens_for_postfix(&inner.kind) {
                    self.push("(");
                    self.ty(inner);
                    self.push(")");
                } else {
                    self.ty(inner);
                }
                self.push(surface(NodeForm::Optional));
            }
            TypeKind::ErrorUnion { ok, err } => match self.style {
                PrintStyle::Zil2 => {
                    if matches!(ok.kind, TypeKind::ErrorUnion { .. }) {
                        self.push("(");
                        self.ty(ok);
                        self.push(")");
                    } else {
                        self.ty(ok);
                    }
                    self.push(surface(NodeForm::ErrorUnion));
                    if matches!(err.kind, TypeKind::ErrorUnion { .. }) {
                        self.push("(");
                        self.ty(err);
                        self.push(")");
                    } else {
                        self.ty(err);
                    }
                }
                PrintStyle::Zil15 => {
                    self.ty(err);
                    self.push("!");
                    self.ty(ok);
                }
            },
            TypeKind::Union(members) => {
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        self.push(" | ");
                    }
                    self.ty(m);
                }
            }
            TypeKind::Tuple(elems) => {
                self.push("(");
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.ty(e);
                }
                if elems.len() == 1 {
                    self.push(",");
                }
                self.push(")");
            }
            TypeKind::Group(inner) => {
                self.push("(");
                self.ty(inner);
                self.push(")");
            }
            TypeKind::Array { element, length } => {
                self.push("[");
                self.ty(element);
                if let Some(len) = length {
                    self.push("; ");
                    self.expr(len);
                }
                self.push("]");
            }
            TypeKind::Function {
                params,
                result,
                contract,
            } => {
                self.push("fn(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.ty(p);
                }
                self.push(") -> ");
                self.ty(result);
                if let Some(c) = contract {
                    self.push(" ");
                    self.with_contract(c);
                }
            }
            TypeKind::ForeignFunction {
                abi,
                params,
                result,
            } => {
                self.push("extern ");
                self.push(abi);
                self.push(" fn(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.ty(p);
                }
                self.push(") -> ");
                self.ty(result);
            }
            TypeKind::Dyn {
                path,
                args,
                bindings,
            } => {
                self.push("dyn ");
                let callable =
                    path.len() == 1 && matches!(path[0].as_str(), "Fn" | "FnMut" | "FnOnce");
                if callable && args.len() == 2 {
                    self.push(&path[0]);
                    self.push("(");
                    if let GenericArg::Type(TypeRef {
                        kind: TypeKind::Tuple(params),
                        ..
                    }) = &args[0]
                    {
                        for (i, p) in params.iter().enumerate() {
                            if i > 0 {
                                self.push(", ");
                            }
                            self.ty(p);
                        }
                    }
                    self.push(") -> ");
                    if let GenericArg::Type(res) = &args[1] {
                        self.ty(res);
                    }
                } else {
                    self.push(&path.join("."));
                    if !args.is_empty() {
                        self.generic_args(args);
                    }
                }
                if !bindings.is_empty() {
                    self.push(" {\n");
                    self.indent += 1;
                    for b in bindings {
                        self.push_indent();
                        match &b.kind {
                            DynBindingKind::Type { member, value } => {
                                self.push("type ");
                                self.push(&member.join("."));
                                self.push(" = ");
                                self.ty(value);
                            }
                            DynBindingKind::Constant { member, ty, value } => {
                                self.push("const ");
                                self.push(&member.join("."));
                                self.push(": ");
                                self.ty(ty);
                                self.push(" = ");
                                self.expr(value);
                            }
                            DynBindingKind::Method { member, arguments } => {
                                self.push("fn ");
                                self.push(&member.join("."));
                                self.push("::");
                                self.generic_args(arguments);
                            }
                        }
                        self.push("\n");
                    }
                    self.indent -= 1;
                    self.push_indent();
                    self.push("}");
                }
            }
            TypeKind::ForScope { scope, ty: inner } => {
                match self.style {
                    PrintStyle::Zil2 => {
                        self.push(surface(NodeForm::ForScope));
                        self.push(scope);
                        self.push("> ");
                    }
                    PrintStyle::Zil15 => {
                        self.push("for<life ");
                        self.push(scope);
                        self.push("> ");
                    }
                }
                self.ty(inner);
            }
            TypeKind::Impl(bounds) => {
                self.push("impl ");
                self.bounds(bounds);
            }
            TypeKind::MetaEval(e) => {
                self.push("#(");
                self.expr(e);
                self.push(")");
            }
            TypeKind::MetaSplice(e) => {
                self.push("#splice(");
                self.expr(e);
                self.push(")");
            }
            TypeKind::MetaBlock(b) => {
                self.push("#");
                self.block(b);
            }
        }
    }

    fn block(&mut self, b: &Block) {
        self.push("{\n");
        self.indent += 1;
        for s in &b.statements {
            self.stmt(s);
            self.push("\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn stmt(&mut self, s: &Stmt) {
        self.push_indent();
        match &s.kind {
            StmtKind::Binding {
                mutable,
                pattern,
                ty,
                value,
            } => {
                self.push(if *mutable { "var " } else { "let " });
                self.pattern(pattern);
                if let Some(ty) = ty {
                    self.push(": ");
                    self.ty(ty);
                }
                self.push(" = ");
                self.expr(value);
            }
            StmtKind::Return(val) => {
                self.push("return");
                if let Some(v) = val {
                    self.push(" ");
                    self.expr(v);
                }
            }
            StmtKind::Yield(val) => {
                self.push("yield ");
                self.expr(val);
            }
            StmtKind::Break => self.push("break"),
            StmtKind::Continue => self.push("continue"),
            StmtKind::Defer(body) => {
                self.push("defer ");
                // Parser wraps defer body in a single Closure expression; unwrap if present.
                if let [
                    Stmt {
                        kind:
                            StmtKind::Expression(Expr {
                                kind:
                                    ExprKind::Closure {
                                        body: ArrowBody::Block(inner),
                                        ..
                                    },
                                ..
                            }),
                        ..
                    },
                ] = body.statements.as_slice()
                {
                    self.block(inner);
                } else {
                    self.block(body);
                }
            }
            StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.push("if ");
                self.condition(condition);
                self.push(" ");
                self.block(then_body);
                if let Some(eb) = else_body {
                    self.push(" else ");
                    match eb {
                        ElseBranch::Block(b) => self.block(b),
                        ElseBranch::If(nested) => {
                            let saved = self.indent;
                            self.indent = 0;
                            self.stmt(nested);
                            self.indent = saved;
                        }
                    }
                }
            }
            StmtKind::While {
                label,
                condition,
                body,
            } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push("while ");
                self.condition(condition);
                self.push(" ");
                self.block(body);
            }
            StmtKind::For {
                label,
                pattern,
                iterable,
                body,
            } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push("for ");
                self.pattern(pattern);
                self.push(" in ");
                self.expr(iterable);
                self.push(" ");
                self.block(body);
            }
            StmtKind::Loop { label, body } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push("loop ");
                self.block(body);
            }
            StmtKind::Match { value, arms } => {
                self.push("match ");
                self.expr(value);
                self.push(" {\n");
                self.indent += 1;
                for arm in arms {
                    self.push_indent();
                    self.pattern(&arm.pattern);
                    if let Some(g) = &arm.guard {
                        self.push(" if ");
                        self.expr(g);
                    }
                    self.push(" => ");
                    self.arrow_body(&arm.body);
                    self.push(",\n");
                }
                self.indent -= 1;
                self.push_indent();
                self.push("}");
            }
            StmtKind::Unsafe(b) => {
                self.push("unsafe ");
                self.block(b);
            }
            StmtKind::Assign { target, op, value } => {
                self.expr(target);
                self.push(" ");
                self.push(surface(assign_op_form(*op)));
                self.push(" ");
                self.expr(value);
            }
            StmtKind::CoalesceAssign { target, value } => {
                self.expr(target);
                self.push(" ");
                self.push(surface(NodeForm::CoalesceAssign));
                self.push(" ");
                self.expr(value);
            }
            StmtKind::XorAssign { target, value } => {
                self.expr(target);
                self.push(" ");
                match self.style {
                    PrintStyle::Zil2 => self.push(surface(NodeForm::XorAssign)),
                    PrintStyle::Zil15 => self.push("^="),
                }
                self.push(" ");
                self.expr(value);
            }
            StmtKind::Expression(e) => self.expr(e),
            StmtKind::Meta(m) => self.meta_stmt(m),
        }
    }

    fn meta_stmt(&mut self, m: &MetaStatement) {
        match m {
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => {
                self.push("#if (");
                self.expr(condition);
                self.push(") ");
                self.block(then_body);
                if let Some(eb) = else_body {
                    self.push(" else ");
                    self.block(eb);
                }
            }
            MetaStatement::For {
                binding,
                iterable,
                body,
            } => {
                self.push("#for (");
                self.push(binding);
                self.push(" in ");
                self.expr(iterable);
                self.push(") ");
                self.block(body);
            }
            MetaStatement::Emit(e) => {
                self.push("#emit ");
                self.expr(e);
            }
        }
    }

    fn condition(&mut self, c: &Condition) {
        match c {
            Condition::Expression(e) => self.expr(e),
            Condition::Let { pattern, value } => {
                self.push("let ");
                self.pattern(pattern);
                self.push(" = ");
                self.expr(value);
            }
        }
    }

    fn arrow_body(&mut self, body: &ArrowBody) {
        match body {
            ArrowBody::Expression(e) => self.expr(e),
            ArrowBody::Block(b) => self.block(b),
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Name(n) => self.push(n),
            PatternKind::Wildcard => self.push("_"),
            PatternKind::Literal(l) => self.literal(l),
            PatternKind::BindRef { unique, pattern } => match self.style {
                PrintStyle::Zil2 => {
                    self.pattern(pattern);
                    self.push(surface(if *unique {
                        NodeForm::BindRefUnique
                    } else {
                        NodeForm::BindRefShared
                    }));
                }
                PrintStyle::Zil15 => {
                    self.push(if *unique { "ref mut " } else { "ref " });
                    self.pattern(pattern);
                }
            },
            PatternKind::BindSome { pattern } => {
                self.pattern(pattern);
                self.push(surface(NodeForm::BindSome));
            }
            PatternKind::Deref { mutable, pattern } => {
                self.push(if *mutable { "&mut " } else { "&" });
                self.pattern(pattern);
            }
            PatternKind::ErrorArm { is_error, pattern } => {
                self.push(if *is_error { ".err(" } else { ".ok(" });
                self.pattern(pattern);
                self.push(")");
            }
            PatternKind::Tuple(elems) => {
                self.push("(");
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.pattern(e);
                }
                self.push(")");
            }
            PatternKind::Constructor { path, arguments } => {
                self.push(&path.join("."));
                self.push("(");
                for (i, a) in arguments.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.pattern(a);
                }
                self.push(")");
            }
            PatternKind::RecordConstructor { path, fields, rest } => {
                self.push(&path.join("."));
                self.push(" { ");
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.push(&f.name);
                    self.push(": ");
                    self.pattern(&f.pattern);
                }
                if *rest {
                    if !fields.is_empty() {
                        self.push(", ");
                    }
                    self.push("..");
                }
                self.push(" }");
            }
        }
    }

    fn expr_needs_parens_for_postfix(kind: &ExprKind) -> bool {
        matches!(
            kind,
            ExprKind::Binary { .. }
                | ExprKind::Xor { .. }
                | ExprKind::Coalesce { .. }
                | ExprKind::Pipeline { .. }
                | ExprKind::Not { .. }
                | ExprKind::Neg { .. }
                | ExprKind::Give { .. }
                | ExprKind::Closure { .. }
                | ExprKind::Go { .. }
                | ExprKind::Return(_)
        )
    }

    fn expr_with_postfix_base(&mut self, e: &Expr) {
        if Self::expr_needs_parens_for_postfix(&e.kind) {
            self.push("(");
            self.expr(e);
            self.push(")");
        } else {
            self.expr(e);
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Literal(l) => self.literal(l),
            ExprKind::Name(n) => self.push(n),
            ExprKind::ReceiverMember(n) => {
                self.push(".");
                self.push(n);
            }
            ExprKind::Group(inner) => {
                self.push("(");
                self.expr(inner);
                self.push(")");
            }
            ExprKind::Ascribed { value, .. } => self.expr(value),
            ExprKind::Tuple(elems) => {
                self.push("(");
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.expr(el);
                }
                if elems.len() == 1 {
                    self.push(",");
                }
                self.push(")");
            }
            ExprKind::Array(elems) => {
                self.push("[");
                for (i, el) in elems.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.expr(el);
                }
                self.push("]");
            }
            ExprKind::Not { expr } => {
                self.push(surface(NodeForm::Not));
                self.expr_with_postfix_base(expr);
            }
            ExprKind::Neg { expr } => {
                self.push(surface(NodeForm::Neg));
                self.expr_with_postfix_base(expr);
            }
            ExprKind::Give { expr } => {
                self.push("give ");
                self.expr(expr);
            }
            ExprKind::Borrow { expr, unique } => match self.style {
                PrintStyle::Zil2 => {
                    self.expr_with_postfix_base(expr);
                    self.push(surface(if *unique {
                        NodeForm::BorrowUnique
                    } else {
                        NodeForm::BorrowShared
                    }));
                }
                PrintStyle::Zil15 => {
                    self.push(if *unique { "&mut " } else { "&" });
                    self.expr_with_postfix_base(expr);
                }
            },
            ExprKind::Deref { expr } => match self.style {
                PrintStyle::Zil2 => {
                    self.expr_with_postfix_base(expr);
                    self.push(surface(NodeForm::Deref));
                }
                PrintStyle::Zil15 => {
                    self.push("*");
                    self.expr_with_postfix_base(expr);
                }
            },
            ExprKind::Place { expr, scope } => {
                self.expr_with_postfix_base(expr);
                self.push(surface(NodeForm::Place));
                if let Some(s) = scope {
                    self.push(&s.path.join("."));
                }
            }
            ExprKind::AddrOf { expr, write } => {
                self.expr_with_postfix_base(expr);
                self.push(surface(if *write {
                    NodeForm::AddrOfWrite
                } else {
                    NodeForm::AddrOfRead
                }));
            }
            ExprKind::Propagate { expr } => {
                self.expr_with_postfix_base(expr);
                match self.style {
                    PrintStyle::Zil2 => self.push(surface(NodeForm::Propagate)),
                    PrintStyle::Zil15 => self.push("?"),
                }
            }
            ExprKind::OptionalChain { expr, postfix } => {
                self.expr_with_postfix_base(expr);
                for step in postfix {
                    match step {
                        ChainStep::Member {
                            member, optional, ..
                        } => {
                            if *optional {
                                self.push(surface(NodeForm::OptionalChainDot));
                            } else {
                                self.push(".");
                            }
                            self.member_name(member);
                        }
                        ChainStep::Index {
                            index, optional, ..
                        } => {
                            if *optional {
                                self.push(surface(NodeForm::OptionalChainIndex));
                            } else {
                                self.push("[");
                            }
                            self.expr(index);
                            self.push("]");
                        }
                        ChainStep::Slice { start, end, .. } => {
                            self.push("[");
                            if let Some(s) = start {
                                self.expr(s);
                            }
                            self.push("..");
                            if let Some(e) = end {
                                self.expr(e);
                            }
                            self.push("]");
                        }
                        ChainStep::Call { arguments, .. } => {
                            self.call_args(arguments);
                        }
                        ChainStep::TypeApply { arguments, .. } => {
                            self.push("::");
                            self.generic_args(arguments);
                        }
                        ChainStep::Propagate { .. } => {
                            self.push(surface(NodeForm::Propagate));
                        }
                        ChainStep::Deref { .. } => {
                            self.push(surface(NodeForm::Deref));
                        }
                        ChainStep::Borrow { unique, .. } => {
                            self.push(surface(if *unique {
                                NodeForm::BorrowUnique
                            } else {
                                NodeForm::BorrowShared
                            }));
                        }
                        ChainStep::AddrOf { write, .. } => {
                            self.push(surface(if *write {
                                NodeForm::AddrOfWrite
                            } else {
                                NodeForm::AddrOfRead
                            }));
                        }
                        ChainStep::Place { scope, .. } => {
                            self.push(surface(NodeForm::Place));
                            if let Some(s) = scope {
                                self.push(&s.path.join("."));
                            }
                        }
                    }
                }
            }
            ExprKind::Coalesce { expr, else_expr } => {
                self.expr(expr);
                self.push(" ");
                self.push(surface(NodeForm::Coalesce));
                self.push(" ");
                self.expr(else_expr);
            }
            ExprKind::Xor { left, right } => {
                self.expr(left);
                self.push(" ");
                match self.style {
                    PrintStyle::Zil2 => self.push(surface(NodeForm::Xor)),
                    PrintStyle::Zil15 => self.push("^"),
                }
                self.push(" ");
                self.expr(right);
            }
            ExprKind::Binary { op, left, right } => {
                self.expr(left);
                self.push(" ");
                self.push(surface(binary_op_form(*op)));
                self.push(" ");
                self.expr(right);
            }
            ExprKind::Pipeline { input, target } => {
                self.expr(input);
                self.push(" ");
                self.push(surface(NodeForm::Pipeline));
                self.push(" ");
                self.expr(target);
            }
            ExprKind::Member { object, member } => {
                self.expr_with_postfix_base(object);
                self.push(".");
                self.member_name(member);
            }
            ExprKind::TypeApply { callee, arguments } => {
                self.expr_with_postfix_base(callee);
                self.push("::");
                self.generic_args(arguments);
            }
            ExprKind::Call { callee, arguments } => {
                self.expr_with_postfix_base(callee);
                self.call_args(arguments);
            }
            ExprKind::Index { object, index } => {
                self.expr_with_postfix_base(object);
                self.push("[");
                self.expr(index);
                self.push("]");
            }
            ExprKind::Slice { object, start, end } => {
                self.expr_with_postfix_base(object);
                self.push("[");
                if let Some(s) = start {
                    self.expr(s);
                }
                self.push("..");
                if let Some(en) = end {
                    self.expr(en);
                }
                self.push("]");
            }
            ExprKind::Record { ty, base, fields } => {
                if let Some(t) = ty {
                    self.expr(t);
                    self.push(" ");
                } else {
                    self.push(".");
                }
                self.push("{ ");
                let mut first = true;
                if let Some(b) = base {
                    self.push("...");
                    self.expr(b);
                    first = false;
                }
                for f in fields {
                    if !first {
                        self.push(", ");
                    }
                    first = false;
                    self.push(&f.name);
                    if let Some(v) = &f.value {
                        self.push(": ");
                        self.expr(v);
                    }
                }
                self.push(" }");
            }
            ExprKind::Closure {
                move_capture,
                params,
                return_type,
                body,
                ..
            } => {
                if *move_capture {
                    self.push("move ");
                }
                self.push("(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.push(&p.name);
                    if let Some(ty) = &p.ty {
                        self.push(": ");
                        self.ty(ty);
                    }
                }
                self.push(")");
                if let Some(ret) = return_type {
                    self.push(" -> ");
                    self.ty(ret);
                }
                self.push(" => ");
                self.arrow_body(body);
            }
            ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                self.push("if ");
                self.expr(condition);
                self.push(" { ");
                self.expr(then_value);
                self.push(" } else { ");
                self.expr(else_value);
                self.push(" }");
            }
            ExprKind::Merge { label, scope, body } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push(surface(NodeForm::Merge));
                self.push(&scope.path.join("."));
                self.push(" ");
                self.block(body);
            }
            ExprKind::Go { scope, body } => {
                self.push(surface(NodeForm::Go));
                if let Some(s) = scope {
                    self.push(surface(NodeForm::ScopeParam));
                    self.push(&s.path.join("."));
                }
                self.push(" ");
                match body {
                    GoBody::Expr(e) => self.expr(e),
                    GoBody::Block(b) => self.block(b),
                }
            }
            ExprKind::Select { arms } => {
                self.push(surface(NodeForm::Select));
                self.push(" {\n");
                self.indent += 1;
                for arm in arms {
                    self.push_indent();
                    self.pattern(&arm.pattern);
                    self.push(" = ");
                    self.expr(&arm.candidate);
                    self.push(" => ");
                    self.arrow_body(&arm.handler);
                    self.push(",\n");
                }
                self.indent -= 1;
                self.push_indent();
                self.push("}");
            }
            ExprKind::SyncBlock { block } => {
                self.push(surface(NodeForm::SyncBlock));
                self.push(" ");
                self.block(block);
            }
            ExprKind::Block { label, block } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.block(block);
            }
            ExprKind::Return(val) => {
                self.push("return");
                if let Some(v) = val {
                    self.push(" ");
                    self.expr(v);
                }
            }
            ExprKind::Break => self.push("break"),
            ExprKind::Continue => self.push("continue"),
            ExprKind::MetaEval(e) => {
                self.push("#(");
                self.expr(e);
                self.push(")");
            }
            ExprKind::MetaSplice(e) => {
                self.push("#splice(");
                self.expr(e);
                self.push(")");
            }
            ExprKind::Quote { category, template } => {
                self.push("quote<");
                self.push(match category {
                    SyntaxCategory::Expr => "Expr",
                    SyntaxCategory::Type => "Type",
                    SyntaxCategory::StmtList => "StmtList",
                    SyntaxCategory::ItemList => "ItemList",
                });
                self.push("> ");
                self.quote_token_tree(&template.tree, &template.holes);
            }
            ExprKind::MetaBlock(b) => {
                self.push("#");
                self.block(b);
            }
            ExprKind::SyntaxExt { path, tree } => {
                match self.style {
                    PrintStyle::Zil2 => {
                        self.push(surface(NodeForm::SyntaxExt));
                        self.push(&path.join("."));
                        self.push(" ");
                    }
                    PrintStyle::Zil15 => {
                        self.push(&path.join("."));
                        self.push("!");
                    }
                }
                self.token_tree(tree);
            }
        }
    }

    fn member_name(&mut self, member: &MemberName) {
        match member {
            MemberName::Name(n) | MemberName::Constrained { name: n, .. } => self.push(n),
            MemberName::TupleIndex(i) => self.push(&i.to_string()),
        }
    }

    fn call_args(&mut self, arguments: &[Argument]) {
        self.push("(");
        for (i, a) in arguments.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            if a.spread {
                self.push("...");
            }
            self.expr(&a.value);
        }
        self.push(")");
    }

    fn literal(&mut self, l: &Literal) {
        match l {
            Literal::Integer(s) | Literal::Float(s) | Literal::String(s) | Literal::Char(s) => {
                self.push(s)
            }
            Literal::Bool(b) => self.push(if *b { "true" } else { "false" }),
        }
    }

    fn token_tree(&mut self, tree: &TokenTree) {
        let (open, close) = match tree.delimiter {
            Delimiter::Parenthesis => ("(", ")"),
            Delimiter::Bracket => ("[", "]"),
            Delimiter::Brace => ("{", "}"),
        };
        self.push(open);
        for child in &tree.children {
            match child {
                TokenTreeEntry::Token { text, .. } => self.push(text),
                TokenTreeEntry::Tree(inner) => self.token_tree(inner),
            }
        }
        self.push(close);
    }

    fn quote_token_tree(&mut self, tree: &QuoteTokenTree, holes: &[QuoteHole]) {
        let (open, close) = match tree.delimiter {
            Delimiter::Parenthesis => ("(", ")"),
            Delimiter::Bracket => ("[", "]"),
            Delimiter::Brace => ("{", "}"),
        };
        self.push(open);
        for child in &tree.children {
            match child {
                QuoteTokenTreeEntry::Token { text, .. } => self.push(text),
                QuoteTokenTreeEntry::Tree(inner) => self.quote_token_tree(inner, holes),
                QuoteTokenTreeEntry::Hole { index, .. } => {
                    self.push("$(");
                    if let Some(h) = holes.get(*index as usize) {
                        self.expr(&h.value);
                    }
                    self.push(")");
                }
            }
        }
        self.push(close);
    }
}

/// Zero all byte spans in a cloned AST so two parsed modules can be compared for
/// exact node-level round-trip equality (`parse -> print -> parse`).
pub fn strip_spans(module: &mut Module) {
    let z = Span::new(FileId(0), 0, 0);
    module.span = z;
    for item in &mut module.items {
        strip_item(item, z);
    }
}

fn strip_item(item: &mut Item, z: Span) {
    item.span = z;
    for a in &mut item.attributes {
        strip_attr(a, z);
    }
    match &mut item.kind {
        ItemKind::Import(_) => {}
        ItemKind::Function(f) => strip_fn(f, z),
        ItemKind::Aggregate(a) => {
            for g in &mut a.generics {
                strip_generic_param(g, z);
            }
            for f in &mut a.fields {
                strip_field(f, z);
            }
            for m in &mut a.methods {
                strip_item(m, z);
            }
        }
        ItemKind::Enum(e) => {
            for g in &mut e.generics {
                strip_generic_param(g, z);
            }
            for v in &mut e.variants {
                v.span = z;
                for a in &mut v.attributes {
                    strip_attr(a, z);
                }
                match &mut v.fields {
                    VariantFields::Unit => {}
                    VariantFields::Tuple(fs) => {
                        for f in fs {
                            f.span = z;
                            strip_ty(&mut f.ty, z);
                        }
                    }
                    VariantFields::Record(fs) => {
                        for f in fs {
                            strip_field(f, z);
                        }
                    }
                }
            }
        }
        ItemKind::Trait(t) => {
            for g in &mut t.generics {
                strip_generic_param(g, z);
            }
            for b in &mut t.bounds {
                strip_ty(b, z);
            }
            for m in &mut t.members {
                strip_item(m, z);
            }
        }
        ItemKind::Impl(i) => {
            for g in &mut i.generics {
                strip_generic_param(g, z);
            }
            if let Some(tr) = &mut i.trait_type {
                strip_ty(tr, z);
            }
            strip_ty(&mut i.target, z);
            if let Some(p) = &mut i.receiver_default {
                strip_param(p, z);
            }
            for w in &mut i.where_clause {
                strip_bound(w, z);
            }
            for m in &mut i.members {
                strip_item(m, z);
            }
        }
        ItemKind::TypeAlias(ta) => {
            for g in &mut ta.generics {
                strip_generic_param(g, z);
            }
            for b in &mut ta.bounds {
                strip_ty(b, z);
            }
            if let Some(v) = &mut ta.value {
                strip_ty(v, z);
            }
        }
        ItemKind::Const(c) => {
            if let Some(t) = &mut c.ty {
                strip_ty(t, z);
            }
            if let Some(v) = &mut c.value {
                strip_expr(v, z);
            }
        }
        ItemKind::Extern { function, .. } => strip_fn(function, z),
        ItemKind::Meta(m) => match m {
            MetaItem::If {
                condition,
                then_items,
                else_items,
            } => {
                strip_expr(condition, z);
                for it in then_items {
                    strip_item(it, z);
                }
                for it in else_items {
                    strip_item(it, z);
                }
            }
            MetaItem::For {
                iterable, items, ..
            } => {
                strip_expr(iterable, z);
                for it in items {
                    strip_item(it, z);
                }
            }
            MetaItem::Emit(e) => strip_expr(e, z),
        },
    }
}

fn strip_attr(a: &mut Attribute, z: Span) {
    a.span = z;
    for arg in &mut a.arguments {
        strip_expr(arg, z);
    }
}

fn strip_fn(f: &mut Function, z: Span) {
    f.span = z;
    for g in &mut f.generics {
        strip_generic_param(g, z);
    }
    for p in &mut f.params {
        strip_param(p, z);
    }
    if let Some(r) = &mut f.return_type {
        strip_ty(r, z);
    }
    for w in &mut f.where_clause {
        strip_bound(w, z);
    }
    for c in &mut f.contract {
        c.span = z;
        for t in &mut c.terms {
            strip_contract_term(t, z);
        }
    }
    if let Some(c) = &mut f.with_contract {
        strip_with_contract(c, z);
    }
    match &mut f.body {
        FunctionBody::Block(b) => strip_block(b, z),
        FunctionBody::Expression(e) => strip_expr(e, z),
        FunctionBody::Declaration => {}
    }
}

fn strip_contract_term(t: &mut ContractTerm, z: Span) {
    t.span = z;
    for a in &mut t.type_args {
        strip_generic_arg(a, z);
    }
    for a in &mut t.arguments {
        strip_contract_term(a, z);
    }
    if let Some(i) = &mut t.index {
        strip_contract_term(i, z);
    }
}

fn strip_with_contract(c: &mut Contract, z: Span) {
    c.span = z;
    for item in &mut c.items {
        match item {
            ContractItem::Sync(s) => *s = z,
            ContractItem::Access(a) => {
                a.span = z;
                if let AccessMode::Fields(fs) = &mut a.mode {
                    for f in fs {
                        match f {
                            FieldAccess::Place(s) => *s = z,
                            FieldAccess::Field { span, .. } => *span = z,
                        }
                    }
                }
            }
        }
    }
}

fn strip_param(p: &mut Param, z: Span) {
    p.span = z;
    for a in &mut p.attributes {
        strip_attr(a, z);
    }
    strip_ty(&mut p.ty, z);
}

fn strip_field(f: &mut Field, z: Span) {
    f.span = z;
    for a in &mut f.attributes {
        strip_attr(a, z);
    }
    strip_ty(&mut f.ty, z);
    if let Some(d) = &mut f.default {
        strip_expr(d, z);
    }
}

fn strip_generic_param(g: &mut GenericParam, z: Span) {
    g.span = z;
    match &mut g.kind {
        GenericParamKind::Type(bs) => {
            for b in bs {
                strip_ty(b, z);
            }
        }
        GenericParamKind::Scope => {}
        GenericParamKind::Const(t) => strip_ty(t, z),
    }
}

fn strip_generic_arg(a: &mut GenericArg, z: Span) {
    match a {
        GenericArg::Scope(_) => {}
        GenericArg::Type(t) => strip_ty(t, z),
        GenericArg::Const(e) => strip_expr(e, z),
        GenericArg::AssociatedBinding(b) => strip_dyn_binding(b, z),
    }
}

fn strip_dyn_binding(b: &mut DynBinding, z: Span) {
    b.span = z;
    match &mut b.kind {
        DynBindingKind::Type { value, .. } => strip_ty(value, z),
        DynBindingKind::Constant { ty, value, .. } => {
            strip_ty(ty, z);
            strip_expr(value, z);
        }
        DynBindingKind::Method { arguments, .. } => {
            for a in arguments {
                strip_generic_arg(a, z);
            }
        }
    }
}

fn strip_bound(b: &mut BoundClause, z: Span) {
    b.span = z;
    if let BoundSubject::Type(t) = &mut b.subject {
        strip_ty(t, z);
    }
    for t in &mut b.bounds {
        strip_ty(t, z);
    }
}

fn strip_ty(t: &mut TypeRef, z: Span) {
    t.span = z;
    match &mut t.kind {
        TypeKind::Named { args, .. } => {
            for a in args {
                strip_generic_arg(a, z);
            }
        }
        TypeKind::Ref { ty, .. }
        | TypeKind::ScopePtr { ty, .. }
        | TypeKind::RawPtr { ty, .. }
        | TypeKind::Optional { ty }
        | TypeKind::ForScope { ty, .. }
        | TypeKind::Group(ty) => strip_ty(ty, z),
        TypeKind::ErrorUnion { ok, err } => {
            strip_ty(ok, z);
            strip_ty(err, z);
        }
        TypeKind::Tuple(ts) | TypeKind::Union(ts) | TypeKind::Impl(ts) => {
            for x in ts {
                strip_ty(x, z);
            }
        }
        TypeKind::Array { element, length } => {
            strip_ty(element, z);
            if let Some(l) = length {
                strip_expr(l, z);
            }
        }
        TypeKind::Function {
            params,
            result,
            contract,
        } => {
            for p in params {
                strip_ty(p, z);
            }
            strip_ty(result, z);
            if let Some(c) = contract {
                strip_with_contract(c, z);
            }
        }
        TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                strip_ty(p, z);
            }
            strip_ty(result, z);
        }
        TypeKind::Dyn { args, bindings, .. } => {
            for a in args {
                strip_generic_arg(a, z);
            }
            for b in bindings {
                strip_dyn_binding(b, z);
            }
        }
        TypeKind::MetaEval(e) | TypeKind::MetaSplice(e) => strip_expr(e, z),
        TypeKind::MetaBlock(b) => strip_block(b, z),
    }
}

fn strip_block(b: &mut Block, z: Span) {
    b.span = z;
    for s in &mut b.statements {
        strip_stmt(s, z);
    }
}

fn strip_stmt(s: &mut Stmt, z: Span) {
    s.span = z;
    match &mut s.kind {
        StmtKind::Binding {
            pattern, ty, value, ..
        } => {
            strip_pat(pattern, z);
            if let Some(t) = ty {
                strip_ty(t, z);
            }
            strip_expr(value, z);
        }
        StmtKind::Return(v) => {
            if let Some(e) = v {
                strip_expr(e, z);
            }
        }
        StmtKind::Yield(e) | StmtKind::Expression(e) => strip_expr(e, z),
        StmtKind::Break | StmtKind::Continue => {}
        StmtKind::Defer(b) | StmtKind::Unsafe(b) | StmtKind::Loop { body: b, .. } => {
            strip_block(b, z)
        }
        StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            strip_cond(condition, z);
            strip_block(then_body, z);
            if let Some(eb) = else_body {
                match eb {
                    ElseBranch::Block(b) => strip_block(b, z),
                    ElseBranch::If(st) => strip_stmt(st, z),
                }
            }
        }
        StmtKind::While {
            condition, body, ..
        } => {
            strip_cond(condition, z);
            strip_block(body, z);
        }
        StmtKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            strip_pat(pattern, z);
            strip_expr(iterable, z);
            strip_block(body, z);
        }
        StmtKind::Match { value, arms } => {
            strip_expr(value, z);
            for arm in arms {
                arm.span = z;
                strip_pat(&mut arm.pattern, z);
                if let Some(g) = &mut arm.guard {
                    strip_expr(g, z);
                }
                strip_arrow(&mut arm.body, z);
            }
        }
        StmtKind::Assign { target, value, .. }
        | StmtKind::CoalesceAssign { target, value }
        | StmtKind::XorAssign { target, value } => {
            strip_expr(target, z);
            strip_expr(value, z);
        }
        StmtKind::Meta(m) => match m {
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => {
                strip_expr(condition, z);
                strip_block(then_body, z);
                if let Some(eb) = else_body {
                    strip_block(eb, z);
                }
            }
            MetaStatement::For { iterable, body, .. } => {
                strip_expr(iterable, z);
                strip_block(body, z);
            }
            MetaStatement::Emit(e) => strip_expr(e, z),
        },
    }
}

fn strip_cond(c: &mut Condition, z: Span) {
    match c {
        Condition::Expression(e) => strip_expr(e, z),
        Condition::Let { pattern, value } => {
            strip_pat(pattern, z);
            strip_expr(value, z);
        }
    }
}

fn strip_arrow(a: &mut ArrowBody, z: Span) {
    match a {
        ArrowBody::Expression(e) => strip_expr(e, z),
        ArrowBody::Block(b) => strip_block(b, z),
    }
}

fn strip_pat(p: &mut Pattern, z: Span) {
    p.span = z;
    match &mut p.kind {
        PatternKind::Name(_) | PatternKind::Wildcard | PatternKind::Literal(_) => {}
        PatternKind::BindRef { pattern, .. }
        | PatternKind::BindSome { pattern }
        | PatternKind::Deref { pattern, .. }
        | PatternKind::ErrorArm { pattern, .. } => strip_pat(pattern, z),
        PatternKind::Tuple(ps) | PatternKind::Constructor { arguments: ps, .. } => {
            for x in ps {
                strip_pat(x, z);
            }
        }
        PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                f.span = z;
                strip_pat(&mut f.pattern, z);
            }
        }
    }
}

fn strip_expr(e: &mut Expr, z: Span) {
    e.span = z;
    match &mut e.kind {
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Break
        | ExprKind::Continue => {}
        ExprKind::Group(x)
        | ExprKind::Not { expr: x }
        | ExprKind::Neg { expr: x }
        | ExprKind::Borrow { expr: x, .. }
        | ExprKind::Deref { expr: x }
        | ExprKind::Place { expr: x, .. }
        | ExprKind::AddrOf { expr: x, .. }
        | ExprKind::Propagate { expr: x }
        | ExprKind::Give { expr: x }
        | ExprKind::MetaEval(x)
        | ExprKind::MetaSplice(x) => strip_expr(x, z),
        ExprKind::Return(opt) => {
            if let Some(x) = opt {
                strip_expr(x, z);
            }
        }
        ExprKind::Ascribed { ty, value } => {
            strip_ty(ty, z);
            strip_expr(value, z);
        }
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
            for x in xs {
                strip_expr(x, z);
            }
        }
        ExprKind::OptionalChain { expr, postfix } => {
            strip_expr(expr, z);
            for step in postfix {
                match step {
                    ChainStep::Member { span, member, .. } => {
                        *span = z;
                        if let MemberName::Constrained { owner, .. } = member {
                            strip_ty(owner, z);
                        }
                    }
                    ChainStep::Index { index, span, .. } => {
                        *span = z;
                        strip_expr(index, z);
                    }
                    ChainStep::Slice { start, end, span } => {
                        *span = z;
                        if let Some(s) = start {
                            strip_expr(s, z);
                        }
                        if let Some(e) = end {
                            strip_expr(e, z);
                        }
                    }
                    ChainStep::Call { arguments, span } => {
                        *span = z;
                        for a in arguments {
                            a.span = z;
                            strip_expr(&mut a.value, z);
                        }
                    }
                    ChainStep::TypeApply { arguments, span } => {
                        *span = z;
                        for a in arguments {
                            strip_generic_arg(a, z);
                        }
                    }
                    ChainStep::Propagate { span }
                    | ChainStep::Deref { span }
                    | ChainStep::Borrow { span, .. }
                    | ChainStep::AddrOf { span, .. }
                    | ChainStep::Place { span, .. } => *span = z,
                }
            }
        }
        ExprKind::Coalesce { expr, else_expr } => {
            strip_expr(expr, z);
            strip_expr(else_expr, z);
        }
        ExprKind::Xor { left, right } | ExprKind::Binary { left, right, .. } => {
            strip_expr(left, z);
            strip_expr(right, z);
        }
        ExprKind::Pipeline { input, target } => {
            strip_expr(input, z);
            strip_expr(target, z);
        }
        ExprKind::Member { object, member } => {
            strip_expr(object, z);
            if let MemberName::Constrained { owner, .. } = member {
                strip_ty(owner, z);
            }
        }
        ExprKind::TypeApply { callee, arguments } => {
            strip_expr(callee, z);
            for a in arguments {
                strip_generic_arg(a, z);
            }
        }
        ExprKind::Call { callee, arguments } => {
            strip_expr(callee, z);
            for a in arguments {
                a.span = z;
                strip_expr(&mut a.value, z);
            }
        }
        ExprKind::Index { object, index } => {
            strip_expr(object, z);
            strip_expr(index, z);
        }
        ExprKind::Slice { object, start, end } => {
            strip_expr(object, z);
            if let Some(s) = start {
                strip_expr(s, z);
            }
            if let Some(e) = end {
                strip_expr(e, z);
            }
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                strip_expr(t, z);
            }
            if let Some(b) = base {
                strip_expr(b, z);
            }
            for f in fields {
                f.span = z;
                if let Some(v) = &mut f.value {
                    strip_expr(v, z);
                }
            }
        }
        ExprKind::Closure {
            params,
            return_type,
            body,
            ..
        } => {
            for p in params {
                p.span = z;
                if let Some(t) = &mut p.ty {
                    strip_ty(t, z);
                }
            }
            if let Some(r) = return_type {
                strip_ty(r, z);
            }
            strip_arrow(body, z);
        }
        ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            strip_expr(condition, z);
            strip_expr(then_value, z);
            strip_expr(else_value, z);
        }
        ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock(body) => strip_block(body, z),
        ExprKind::Go { body, .. } => match body {
            GoBody::Expr(e) => strip_expr(e, z),
            GoBody::Block(b) => strip_block(b, z),
        },
        ExprKind::Select { arms } => {
            for arm in arms {
                arm.span = z;
                strip_pat(&mut arm.pattern, z);
                strip_expr(&mut arm.candidate, z);
                strip_arrow(&mut arm.handler, z);
            }
        }
        ExprKind::Quote { template, .. } => {
            strip_quote_tree(&mut template.tree, z);
            for h in &mut template.holes {
                h.span = z;
                strip_expr(&mut h.value, z);
            }
            for s in &mut template.name_sites {
                s.span = z;
                s.token_index = 0;
            }
        }
        ExprKind::SyntaxExt { tree, .. } => strip_token_tree(tree, z),
    }
}

fn strip_token_tree(tree: &mut TokenTree, z: Span) {
    tree.span = z;
    for c in &mut tree.children {
        match c {
            TokenTreeEntry::Token { span, .. } => *span = z,
            TokenTreeEntry::Tree(t) => strip_token_tree(t, z),
        }
    }
}

fn strip_quote_tree(tree: &mut QuoteTokenTree, z: Span) {
    tree.span = z;
    for c in &mut tree.children {
        match c {
            QuoteTokenTreeEntry::Token { span, .. } | QuoteTokenTreeEntry::Hole { span, .. } => {
                *span = z
            }
            QuoteTokenTreeEntry::Tree(t) => strip_quote_tree(t, z),
        }
    }
}
