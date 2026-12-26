//! Canonical AST printer driven by `crate::syntax_table` (`zil_scope.md §2.5`).
//!
//! All surface operator/sigil spellings come from `crate::syntax_table`; changing
//! a surface symbol requires updating only `syntax_table.rs`.

use crate::ast::*;
use crate::syntax_table::{NodeForm, assign_op_form, binary_op_form, surface};
use zil_base::{FileId, Span};

pub fn print_module(module: &Module) -> String {
    let mut p = Printer::new();
    p.module(module);
    p.out
}

pub fn print_type(ty: &TypeRef) -> String {
    let mut p = Printer::new();
    p.ty(ty);
    p.out
}

pub fn print_expr(expr: &Expr) -> String {
    let mut p = Printer::new();
    p.expr(expr);
    p.out
}

pub fn print_pattern(pat: &Pattern) -> String {
    let mut p = Printer::new();
    p.pattern(pat);
    p.out
}

pub fn print_item(item: &Item) -> String {
    let mut p = Printer::new();
    p.item(item);
    p.out
}

pub fn print_function(func: &Function) -> String {
    let mut p = Printer::new();
    p.function(func);
    p.out
}

struct Printer {
    out: String,
    indent: usize,
}

impl Printer {
    fn new() -> Self {
        Self {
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
                self.push(";");
            }
            ItemKind::Function(f) => self.function(f),
            ItemKind::Aggregate(a) => self.aggregate(a),
            ItemKind::Enum(e) => self.enum_decl(e),
            ItemKind::Trait(t) => self.trait_decl(t),
            ItemKind::Impl(i) => self.impl_block(i),
            ItemKind::TypeAlias(ta) => self.type_alias(ta),
            ItemKind::Const(c) => self.const_decl(c),
            ItemKind::Extern {
                abi,
                trusted,
                function,
            } => {
                if *trusted {
                    self.push("trust ");
                }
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
            if matches!(
                ret.kind,
                TypeKind::Function {
                    contract: Some(_),
                    ..
                }
            ) {
                self.push("(");
                self.ty(ret);
                self.push(")");
            } else {
                self.ty(ret);
            }
        }
        self.where_clause(&f.where_clause);
        if let Some(contract) = &f.with_contract {
            self.push(" ");
            self.with_contract(contract);
        }
        match &f.body {
            FunctionBody::Block(b) => {
                self.push(" ");
                self.block(b);
            }
            FunctionBody::Expression(e) => {
                self.push(" => ");
                self.expr(e);
                self.push(";");
            }
            FunctionBody::Declaration => self.push(";"),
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
                ContractItem::Trust(_) => self.push("trust"),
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
        if p.ghost {
            self.push("ghost ");
        }
        if p.mutable {
            self.push("var ");
        }
        self.push(&p.name);
        self.push(": ");
        if p.ghost
            && let TypeKind::Named { path, args } = &p.ty.kind
            && path.len() == 1
            && path[0] == "Proof"
            && let [
                GenericArg::Const(Expr {
                    kind: ExprKind::Literal(Literal::String(prop)),
                    ..
                }),
            ] = args.as_slice()
        {
            self.push("Proof<");
            self.push(prop);
            self.push(">");
        } else {
            self.ty(&p.ty);
        }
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
                    self.push(surface(NodeForm::ScopeParam));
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
                    self.push(surface(NodeForm::ScopeParam));
                    self.push(name);
                    self.push(": ");
                    if let Some(bound) = &c.scope_bound {
                        self.push(surface(NodeForm::ScopeParam));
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
        if f.ghost {
            self.push("ghost ");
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
            if i.negative {
                self.push(surface(NodeForm::Not));
            }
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
        self.push(";");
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
        self.push(";");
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
                self.push(";");
            }
            MetaItem::Spec {
                name, assume, body, ..
            } => {
                self.push("#spec");
                if *assume {
                    self.push(" assume");
                }
                if let Some(n) = name {
                    self.push(" ");
                    self.push(n);
                }
                self.push(" ");
                self.token_tree(body);
            }
            MetaItem::Proof { name, body, .. } => {
                self.push("#proof");
                if let Some(n) = name {
                    self.push(" ");
                    self.push(n);
                }
                self.push(" ");
                self.token_tree(body);
            }
            MetaItem::Formal(f) => {
                self.push("#");
                self.push(f.kind.keyword());
                if !f.raw.is_empty() {
                    self.push(" ");
                    self.push(&f.raw);
                }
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
                    self.push(surface(NodeForm::ScopeParam));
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
                self.push(".");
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
        match kind {
            TypeKind::Union(_)
            | TypeKind::ErrorUnion { .. }
            | TypeKind::Function { .. }
            | TypeKind::ForeignFunction { .. }
            | TypeKind::ForScope { .. }
            | TypeKind::Callable { .. } => true,
            TypeKind::AnonymousBound(bounds) => {
                bounds.len() > 1
                    || bounds.first().is_some_and(|b| {
                        matches!(
                            b.kind,
                            TypeKind::Callable { .. } | TypeKind::ForScope { .. }
                        )
                    })
            }
            TypeKind::Named { path, args } | TypeKind::Dyn { path, args, .. } => {
                path.len() == 1
                    && matches!(path[0].as_str(), "Fn" | "Fn^" | "Fn~" | "FnMut" | "FnOnce")
                    && args.len() == 2
            }
            _ => false,
        }
    }

    fn ty(&mut self, ty: &TypeRef) {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                let callable = path.len() == 1
                    && matches!(path[0].as_str(), "Fn" | "Fn^" | "Fn~" | "FnMut" | "FnOnce");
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
            } => {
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
            TypeKind::Relaxed(inner) => {
                self.push(surface(NodeForm::Optional));
                self.ty(inner);
            }
            TypeKind::ErrorUnion { ok, err } => {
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
                let callable = path.len() == 1
                    && matches!(path[0].as_str(), "Fn" | "Fn^" | "Fn~" | "FnMut" | "FnOnce");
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
                                self.push(".");
                                self.generic_args(arguments);
                            }
                        }
                        self.push(";\n");
                    }
                    self.indent -= 1;
                    self.push_indent();
                    self.push("}");
                }
            }
            TypeKind::ForScope { scope, ty: inner } => {
                self.push(surface(NodeForm::ForScope));
                self.push(scope);
                self.push("> ");
                self.ty(inner);
            }
            TypeKind::Callable {
                mode,
                params,
                result,
            } => {
                self.push(match mode {
                    CallableMode::Shared => surface(NodeForm::CallableShared),
                    CallableMode::Exclusive => surface(NodeForm::CallableExclusive),
                    CallableMode::Once => surface(NodeForm::CallableOnce),
                });
                self.push("(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.ty(p);
                }
                self.push(") -> ");
                self.ty(result);
            }
            TypeKind::AnonymousBound(bounds) => {
                self.push(surface(NodeForm::AnonymousBound));
                self.bounds(bounds);
            }
            TypeKind::Wildcard => self.push("_"),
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
        if let Some(tail) = &b.tail {
            self.push_indent();
            self.expr(tail);
            self.push("\n");
        }
        self.indent -= 1;
        self.push_indent();
        self.push("}");
    }

    fn stmt(&mut self, s: &Stmt) {
        self.push_indent();
        match &s.kind {
            StmtKind::Empty => self.push(";"),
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
                self.push(";");
            }
            StmtKind::Discard(value) => {
                self.push("_ = ");
                self.expr(value);
                self.push(";");
            }
            StmtKind::Defer(body) => {
                self.push("defer ");
                // Parser wraps defer body in a single Closure expression; unwrap if present.
                if let [
                    Stmt {
                        kind:
                            StmtKind::Expression {
                                expr:
                                    Expr {
                                        kind:
                                            ExprKind::Closure {
                                                body: inner_expr, ..
                                            },
                                        ..
                                    },
                                ..
                            },
                        ..
                    },
                ] = body.statements.as_slice()
                    && let ExprKind::Block { block: inner, .. } = &inner_expr.kind
                {
                    self.block(inner);
                } else {
                    self.block(body);
                }
            }
            StmtKind::Assign { target, op, value } => {
                self.expr(target);
                self.push(" ");
                self.push(surface(assign_op_form(*op)));
                self.push(" ");
                self.expr(value);
                self.push(";");
            }
            StmtKind::CoalesceAssign { target, value } => {
                self.expr(target);
                self.push(" ");
                self.push(surface(NodeForm::CoalesceAssign));
                self.push(" ");
                self.expr(value);
                self.push(";");
            }
            StmtKind::XorAssign { target, value } => {
                self.expr(target);
                self.push(" ");
                self.push(surface(NodeForm::XorAssign));
                self.push(" ");
                self.expr(value);
                self.push(";");
            }
            StmtKind::Expression { expr, has_semi } => {
                self.expr(expr);
                if *has_semi {
                    self.push(";");
                }
            }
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
                self.push(";");
            }
            MetaStatement::Formal(f) => {
                self.push("#");
                self.push(f.kind.keyword());
                if !f.raw.is_empty() {
                    self.push(" ");
                    self.push(&f.raw);
                }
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

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Name(n) => self.push(n),
            PatternKind::Wildcard => self.push("_"),
            PatternKind::Literal(l) => self.literal(l),
            PatternKind::BindRef { unique, pattern } => {
                self.pattern(pattern);
                self.push(surface(if *unique {
                    NodeForm::BindRefUnique
                } else {
                    NodeForm::BindRefShared
                }));
            }
            PatternKind::BindSome { pattern } => {
                self.pattern(pattern);
                self.push(surface(NodeForm::BindSome));
            }
            PatternKind::Deref { mutable, pattern } => {
                self.pattern(pattern);
                self.push(surface(if *mutable {
                    NodeForm::BindRefUnique
                } else {
                    NodeForm::BindRefShared
                }));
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
            PatternKind::Constructor {
                path,
                arguments,
                has_parens,
            } => {
                self.push(&path.join("."));
                if *has_parens || !arguments.is_empty() {
                    self.push("(");
                    for (i, a) in arguments.iter().enumerate() {
                        if i > 0 {
                            self.push(", ");
                        }
                        self.pattern(a);
                    }
                    self.push(")");
                }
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
            ExprKind::ArrayRepeat { value, length } => {
                self.push("[");
                self.expr(value);
                self.push("; ");
                self.expr(length);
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
            ExprKind::Borrow { expr, unique } => {
                self.expr_with_postfix_base(expr);
                self.push(surface(if *unique {
                    NodeForm::BorrowUnique
                } else {
                    NodeForm::BorrowShared
                }));
            }
            ExprKind::Deref { expr } => {
                self.expr_with_postfix_base(expr);
                self.push(surface(NodeForm::Deref));
            }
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
                self.push(surface(NodeForm::Propagate));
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
                        ChainStep::Slice {
                            start,
                            end,
                            inclusive,
                            optional,
                            ..
                        } => {
                            if *optional {
                                self.push(surface(NodeForm::OptionalChainIndex));
                            } else {
                                self.push("[");
                            }
                            if let Some(s) = start {
                                self.expr(s);
                            }
                            self.push(if *inclusive { "..=" } else { ".." });
                            if let Some(e) = end {
                                self.expr(e);
                            }
                            self.push("]");
                        }
                        ChainStep::Call {
                            arguments,
                            optional,
                            ..
                        } => {
                            if *optional {
                                self.push("?");
                            }
                            self.call_args(arguments);
                        }
                        ChainStep::TypeApply { arguments, .. } => {
                            self.push(".");
                            self.generic_args(arguments);
                        }
                        ChainStep::NumericCast { target, .. } => {
                            self.push(":>");
                            self.push(target);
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
                self.push(surface(NodeForm::Xor));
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
            ExprKind::Match { value, arms } => {
                self.expr(value);
                self.push(" ");
                self.push(surface(NodeForm::PostfixMatch));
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
                    self.expr(&arm.body);
                    self.push(",\n");
                }
                self.indent -= 1;
                self.push_indent();
                self.push("}");
            }
            ExprKind::Member { object, member } => {
                self.expr_with_postfix_base(object);
                self.push(".");
                self.member_name(member);
            }
            ExprKind::TypeApply { callee, arguments } => {
                self.expr_with_postfix_base(callee);
                self.push(".");
                self.generic_args(arguments);
            }
            ExprKind::NumericCast { expr, target, .. } => {
                self.expr_with_postfix_base(expr);
                self.push(":>");
                self.push(target);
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
            ExprKind::Slice {
                object,
                start,
                end,
                inclusive,
            } => {
                self.expr_with_postfix_base(object);
                self.push("[");
                if let Some(s) = start {
                    self.expr(s);
                }
                self.push(if *inclusive { "..=" } else { ".." });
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
                    if f.ghost {
                        self.push("ghost ");
                    }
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
                self.expr(body);
            }
            ExprKind::If {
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
                    self.expr(eb);
                }
            }
            ExprKind::While {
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
            ExprKind::For {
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
            ExprKind::Loop { label, body } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push("loop ");
                self.block(body);
            }
            ExprKind::Unsafe(b) => {
                self.push("trust ");
                self.block(b);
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
                    self.expr(&arm.handler);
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
            ExprKind::SerialBlock { scope, body } => {
                self.push(surface(NodeForm::SerialBlock));
                self.push(" @");
                self.push(&scope.path.join("."));
                self.push(" ");
                self.block(body);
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
            ExprKind::Break { label, value } => {
                self.push("break");
                if let Some(l) = label {
                    self.push(" :");
                    self.push(l);
                }
                if let Some(v) = value {
                    self.push(" ");
                    self.expr(v);
                }
            }
            ExprKind::Continue(label) => {
                self.push("continue");
                if let Some(l) = label {
                    self.push(" :");
                    self.push(l);
                }
            }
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
            ExprKind::MetaBlock { label, block } => {
                if let Some(lbl) = label {
                    self.push(lbl);
                    self.push(": ");
                }
                self.push("#");
                self.block(block);
            }
            ExprKind::SyntaxExt { path, tree } => {
                self.push(surface(NodeForm::SyntaxExt));
                self.push(&path.join("."));
                self.push(" ");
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
            if a.ghost {
                self.push("ghost ");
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
            Literal::Integer(s)
            | Literal::Float(s)
            | Literal::String(s)
            | Literal::Char(s)
            | Literal::ByteChar(s) => self.push(s),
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
            MetaItem::Spec { body, span, .. } | MetaItem::Proof { body, span, .. } => {
                *span = z;
                strip_token_tree(body, z);
            }
            MetaItem::Formal(f) => f.span = z,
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
    if let Some(c) = &mut f.with_contract {
        strip_with_contract(c, z);
    }
    match &mut f.body {
        FunctionBody::Block(b) => strip_block(b, z),
        FunctionBody::Expression(e) => strip_expr(e, z),
        FunctionBody::Declaration => {}
    }
}

fn strip_with_contract(c: &mut Contract, z: Span) {
    c.span = z;
    for item in &mut c.items {
        match item {
            ContractItem::Sync(s) | ContractItem::Trust(s) => *s = z,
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
        | TypeKind::Relaxed(ty)
        | TypeKind::ForScope { ty, .. }
        | TypeKind::Group(ty) => strip_ty(ty, z),
        TypeKind::ErrorUnion { ok, err } => {
            strip_ty(ok, z);
            strip_ty(err, z);
        }
        TypeKind::Tuple(ts) | TypeKind::Union(ts) | TypeKind::AnonymousBound(ts) => {
            for x in ts {
                strip_ty(x, z);
            }
        }
        TypeKind::Callable { params, result, .. } => {
            for p in params {
                strip_ty(p, z);
            }
            strip_ty(result, z);
        }
        TypeKind::Wildcard => {}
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
    if let Some(tail) = &mut b.tail {
        strip_expr(tail, z);
    }
}

fn strip_stmt(s: &mut Stmt, z: Span) {
    s.span = z;
    match &mut s.kind {
        StmtKind::Empty => {}
        StmtKind::Binding {
            pattern, ty, value, ..
        } => {
            strip_pat(pattern, z);
            if let Some(t) = ty {
                strip_ty(t, z);
            }
            strip_expr(value, z);
        }
        StmtKind::Discard(e) | StmtKind::Expression { expr: e, .. } => strip_expr(e, z),
        StmtKind::Defer(b) => strip_block(b, z),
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
            MetaStatement::Formal(f) => f.span = z,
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
        | ExprKind::Continue(_) => {}
        ExprKind::Group(x)
        | ExprKind::Not { expr: x }
        | ExprKind::Neg { expr: x }
        | ExprKind::Borrow { expr: x, .. }
        | ExprKind::Deref { expr: x }
        | ExprKind::Place { expr: x, .. }
        | ExprKind::AddrOf { expr: x, .. }
        | ExprKind::Propagate { expr: x }
        | ExprKind::MetaEval(x)
        | ExprKind::MetaSplice(x) => strip_expr(x, z),
        ExprKind::Return(opt) | ExprKind::Break { value: opt, .. } => {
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
                    ChainStep::Slice {
                        start, end, span, ..
                    } => {
                        *span = z;
                        if let Some(s) = start {
                            strip_expr(s, z);
                        }
                        if let Some(e) = end {
                            strip_expr(e, z);
                        }
                    }
                    ChainStep::Call {
                        arguments, span, ..
                    } => {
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
                    ChainStep::NumericCast {
                        target_span, span, ..
                    } => {
                        *target_span = z;
                        *span = z;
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
        ExprKind::Match { value, arms } => {
            strip_expr(value, z);
            for arm in arms {
                arm.span = z;
                strip_pat(&mut arm.pattern, z);
                if let Some(g) = &mut arm.guard {
                    strip_expr(g, z);
                }
                strip_expr(&mut arm.body, z);
            }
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
        ExprKind::NumericCast {
            expr, target_span, ..
        } => {
            *target_span = z;
            strip_expr(expr, z);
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
        ExprKind::Slice {
            object, start, end, ..
        } => {
            strip_expr(object, z);
            if let Some(s) = start {
                strip_expr(s, z);
            }
            if let Some(e) = end {
                strip_expr(e, z);
            }
        }
        ExprKind::ArrayRepeat { value, length } => {
            strip_expr(value, z);
            strip_expr(length, z);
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
            strip_expr(body, z);
        }
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            strip_cond(condition, z);
            strip_block(then_body, z);
            if let Some(eb) = else_body {
                strip_expr(eb, z);
            }
        }
        ExprKind::While {
            condition, body, ..
        } => {
            strip_cond(condition, z);
            strip_block(body, z);
        }
        ExprKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            strip_pat(pattern, z);
            strip_expr(iterable, z);
            strip_block(body, z);
        }
        ExprKind::Loop { body, .. }
        | ExprKind::Unsafe(body)
        | ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock { block: body, .. } => strip_block(body, z),
        ExprKind::Go { body, .. } => match body {
            GoBody::Expr(e) => strip_expr(e, z),
            GoBody::Block(b) => strip_block(b, z),
        },
        ExprKind::Select { arms } => {
            for arm in arms {
                arm.span = z;
                strip_pat(&mut arm.pattern, z);
                strip_expr(&mut arm.candidate, z);
                strip_expr(&mut arm.handler, z);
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

/// Collects every `Span` inside `func` in deterministic DFS pre-order without cloning.
/// Two structurally identical functions (same canonical `print_function`) yield equal-length
/// span sequences forming a 1-to-1 bijection for refreshing `Body` and `FunctionSourceMap`
/// byte spans after comments, erased formal items, or unrelated siblings shift offsets.
pub fn collect_fn_spans(func: &Function) -> Vec<Span> {
    let mut out = Vec::new();
    collect_fn_spans_into(func, &mut out);
    out
}

fn collect_fn_spans_into(f: &Function, out: &mut Vec<Span>) {
    out.push(f.span);
    for g in &f.generics {
        collect_generic_param_spans(g, out);
    }
    for p in &f.params {
        collect_param_spans(p, out);
    }
    if let Some(r) = &f.return_type {
        collect_ty_spans(r, out);
    }
    for w in &f.where_clause {
        collect_bound_spans(w, out);
    }
    if let Some(c) = &f.with_contract {
        collect_contract_spans(c, out);
    }
    match &f.body {
        FunctionBody::Block(b) => collect_block_spans(b, out),
        FunctionBody::Expression(e) => collect_expr_spans(e, out),
        FunctionBody::Declaration => {}
    }
}

fn collect_attr_spans(a: &Attribute, out: &mut Vec<Span>) {
    out.push(a.span);
    for arg in &a.arguments {
        collect_expr_spans(arg, out);
    }
}

fn collect_contract_spans(c: &Contract, out: &mut Vec<Span>) {
    out.push(c.span);
    for item in &c.items {
        match item {
            ContractItem::Sync(s) | ContractItem::Trust(s) => out.push(*s),
            ContractItem::Access(a) => {
                out.push(a.span);
                if let AccessMode::Fields(fs) = &a.mode {
                    for f in fs {
                        match f {
                            FieldAccess::Place(s) | FieldAccess::Field { span: s, .. } => {
                                out.push(*s)
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_param_spans(p: &Param, out: &mut Vec<Span>) {
    out.push(p.span);
    for a in &p.attributes {
        collect_attr_spans(a, out);
    }
    collect_ty_spans(&p.ty, out);
}

fn collect_generic_param_spans(g: &GenericParam, out: &mut Vec<Span>) {
    out.push(g.span);
    match &g.kind {
        GenericParamKind::Type(bs) => {
            for b in bs {
                collect_ty_spans(b, out);
            }
        }
        GenericParamKind::Scope => {}
        GenericParamKind::Const(t) => collect_ty_spans(t, out),
    }
}

fn collect_generic_arg_spans(a: &GenericArg, out: &mut Vec<Span>) {
    match a {
        GenericArg::Scope(_) => {}
        GenericArg::Type(t) => collect_ty_spans(t, out),
        GenericArg::Const(e) => collect_expr_spans(e, out),
        GenericArg::AssociatedBinding(b) => collect_dyn_binding_spans(b, out),
    }
}

fn collect_dyn_binding_spans(b: &DynBinding, out: &mut Vec<Span>) {
    out.push(b.span);
    match &b.kind {
        DynBindingKind::Type { value, .. } => collect_ty_spans(value, out),
        DynBindingKind::Constant { ty, value, .. } => {
            collect_ty_spans(ty, out);
            collect_expr_spans(value, out);
        }
        DynBindingKind::Method { arguments, .. } => {
            for a in arguments {
                collect_generic_arg_spans(a, out);
            }
        }
    }
}

fn collect_bound_spans(b: &BoundClause, out: &mut Vec<Span>) {
    out.push(b.span);
    if let BoundSubject::Type(t) = &b.subject {
        collect_ty_spans(t, out);
    }
    for t in &b.bounds {
        collect_ty_spans(t, out);
    }
}

fn collect_ty_spans(t: &TypeRef, out: &mut Vec<Span>) {
    out.push(t.span);
    match &t.kind {
        TypeKind::Named { args, .. } => {
            for a in args {
                collect_generic_arg_spans(a, out);
            }
        }
        TypeKind::Ref { ty, .. }
        | TypeKind::ScopePtr { ty, .. }
        | TypeKind::RawPtr { ty, .. }
        | TypeKind::Optional { ty }
        | TypeKind::Relaxed(ty)
        | TypeKind::ForScope { ty, .. }
        | TypeKind::Group(ty) => collect_ty_spans(ty, out),
        TypeKind::ErrorUnion { ok, err } => {
            collect_ty_spans(ok, out);
            collect_ty_spans(err, out);
        }
        TypeKind::Tuple(ts) | TypeKind::Union(ts) | TypeKind::AnonymousBound(ts) => {
            for x in ts {
                collect_ty_spans(x, out);
            }
        }
        TypeKind::Callable { params, result, .. } => {
            for p in params {
                collect_ty_spans(p, out);
            }
            collect_ty_spans(result, out);
        }
        TypeKind::Wildcard => {}
        TypeKind::Array { element, length } => {
            collect_ty_spans(element, out);
            if let Some(l) = length {
                collect_expr_spans(l, out);
            }
        }
        TypeKind::Function {
            params,
            result,
            contract,
        } => {
            for p in params {
                collect_ty_spans(p, out);
            }
            collect_ty_spans(result, out);
            if let Some(c) = contract {
                collect_contract_spans(c, out);
            }
        }
        TypeKind::ForeignFunction { params, result, .. } => {
            for p in params {
                collect_ty_spans(p, out);
            }
            collect_ty_spans(result, out);
        }
        TypeKind::Dyn { args, bindings, .. } => {
            for a in args {
                collect_generic_arg_spans(a, out);
            }
            for b in bindings {
                collect_dyn_binding_spans(b, out);
            }
        }
        TypeKind::MetaEval(e) | TypeKind::MetaSplice(e) => collect_expr_spans(e, out),
        TypeKind::MetaBlock(b) => collect_block_spans(b, out),
    }
}

fn collect_block_spans(b: &Block, out: &mut Vec<Span>) {
    out.push(b.span);
    for s in &b.statements {
        collect_stmt_spans(s, out);
    }
    if let Some(tail) = &b.tail {
        collect_expr_spans(tail, out);
    }
}

fn collect_stmt_spans(s: &Stmt, out: &mut Vec<Span>) {
    out.push(s.span);
    match &s.kind {
        StmtKind::Empty => {}
        StmtKind::Binding {
            pattern, ty, value, ..
        } => {
            collect_pat_spans(pattern, out);
            if let Some(t) = ty {
                collect_ty_spans(t, out);
            }
            collect_expr_spans(value, out);
        }
        StmtKind::Discard(e) | StmtKind::Expression { expr: e, .. } => collect_expr_spans(e, out),
        StmtKind::Defer(b) => collect_block_spans(b, out),
        StmtKind::Assign { target, value, .. }
        | StmtKind::CoalesceAssign { target, value }
        | StmtKind::XorAssign { target, value } => {
            collect_expr_spans(target, out);
            collect_expr_spans(value, out);
        }
        StmtKind::Meta(m) => match m {
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => {
                collect_expr_spans(condition, out);
                collect_block_spans(then_body, out);
                if let Some(eb) = else_body {
                    collect_block_spans(eb, out);
                }
            }
            MetaStatement::For { iterable, body, .. } => {
                collect_expr_spans(iterable, out);
                collect_block_spans(body, out);
            }
            MetaStatement::Emit(e) => collect_expr_spans(e, out),
            MetaStatement::Formal(f) => out.push(f.span),
        },
    }
}

fn collect_cond_spans(c: &Condition, out: &mut Vec<Span>) {
    match c {
        Condition::Expression(e) => collect_expr_spans(e, out),
        Condition::Let { pattern, value } => {
            collect_pat_spans(pattern, out);
            collect_expr_spans(value, out);
        }
    }
}

fn collect_pat_spans(p: &Pattern, out: &mut Vec<Span>) {
    out.push(p.span);
    match &p.kind {
        PatternKind::Name(_) | PatternKind::Wildcard | PatternKind::Literal(_) => {}
        PatternKind::BindRef { pattern, .. }
        | PatternKind::BindSome { pattern }
        | PatternKind::Deref { pattern, .. }
        | PatternKind::ErrorArm { pattern, .. } => collect_pat_spans(pattern, out),
        PatternKind::Tuple(ps) | PatternKind::Constructor { arguments: ps, .. } => {
            for x in ps {
                collect_pat_spans(x, out);
            }
        }
        PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                out.push(f.span);
                collect_pat_spans(&f.pattern, out);
            }
        }
    }
}

fn collect_expr_spans(e: &Expr, out: &mut Vec<Span>) {
    out.push(e.span);
    match &e.kind {
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Continue(_) => {}
        ExprKind::Group(x)
        | ExprKind::Not { expr: x }
        | ExprKind::Neg { expr: x }
        | ExprKind::Borrow { expr: x, .. }
        | ExprKind::Deref { expr: x }
        | ExprKind::Place { expr: x, .. }
        | ExprKind::AddrOf { expr: x, .. }
        | ExprKind::Propagate { expr: x }
        | ExprKind::MetaEval(x)
        | ExprKind::MetaSplice(x) => collect_expr_spans(x, out),
        ExprKind::Return(opt) | ExprKind::Break { value: opt, .. } => {
            if let Some(x) = opt {
                collect_expr_spans(x, out);
            }
        }
        ExprKind::Ascribed { ty, value } => {
            collect_ty_spans(ty, out);
            collect_expr_spans(value, out);
        }
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
            for x in xs {
                collect_expr_spans(x, out);
            }
        }
        ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_spans(expr, out);
            for step in postfix {
                match step {
                    ChainStep::Member { span, member, .. } => {
                        out.push(*span);
                        if let MemberName::Constrained { owner, .. } = member {
                            collect_ty_spans(owner, out);
                        }
                    }
                    ChainStep::Index { index, span, .. } => {
                        out.push(*span);
                        collect_expr_spans(index, out);
                    }
                    ChainStep::Slice {
                        start, end, span, ..
                    } => {
                        out.push(*span);
                        if let Some(s) = start {
                            collect_expr_spans(s, out);
                        }
                        if let Some(e) = end {
                            collect_expr_spans(e, out);
                        }
                    }
                    ChainStep::Call {
                        arguments, span, ..
                    } => {
                        out.push(*span);
                        for a in arguments {
                            out.push(a.span);
                            collect_expr_spans(&a.value, out);
                        }
                    }
                    ChainStep::TypeApply { arguments, span } => {
                        out.push(*span);
                        for a in arguments {
                            collect_generic_arg_spans(a, out);
                        }
                    }
                    ChainStep::NumericCast {
                        target_span, span, ..
                    } => {
                        out.push(*target_span);
                        out.push(*span);
                    }
                    ChainStep::Propagate { span }
                    | ChainStep::Deref { span }
                    | ChainStep::Borrow { span, .. }
                    | ChainStep::AddrOf { span, .. }
                    | ChainStep::Place { span, .. } => out.push(*span),
                }
            }
        }
        ExprKind::Coalesce { expr, else_expr } => {
            collect_expr_spans(expr, out);
            collect_expr_spans(else_expr, out);
        }
        ExprKind::Xor { left, right } | ExprKind::Binary { left, right, .. } => {
            collect_expr_spans(left, out);
            collect_expr_spans(right, out);
        }
        ExprKind::Pipeline { input, target } => {
            collect_expr_spans(input, out);
            collect_expr_spans(target, out);
        }
        ExprKind::Match { value, arms } => {
            collect_expr_spans(value, out);
            for arm in arms {
                out.push(arm.span);
                collect_pat_spans(&arm.pattern, out);
                if let Some(g) = &arm.guard {
                    collect_expr_spans(g, out);
                }
                collect_expr_spans(&arm.body, out);
            }
        }
        ExprKind::Member { object, member } => {
            collect_expr_spans(object, out);
            if let MemberName::Constrained { owner, .. } = member {
                collect_ty_spans(owner, out);
            }
        }
        ExprKind::TypeApply { callee, arguments } => {
            collect_expr_spans(callee, out);
            for a in arguments {
                collect_generic_arg_spans(a, out);
            }
        }
        ExprKind::NumericCast {
            expr, target_span, ..
        } => {
            out.push(*target_span);
            collect_expr_spans(expr, out);
        }
        ExprKind::Call { callee, arguments } => {
            collect_expr_spans(callee, out);
            for a in arguments {
                out.push(a.span);
                collect_expr_spans(&a.value, out);
            }
        }
        ExprKind::Index { object, index } => {
            collect_expr_spans(object, out);
            collect_expr_spans(index, out);
        }
        ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_spans(object, out);
            if let Some(s) = start {
                collect_expr_spans(s, out);
            }
            if let Some(e) = end {
                collect_expr_spans(e, out);
            }
        }
        ExprKind::ArrayRepeat { value, length } => {
            collect_expr_spans(value, out);
            collect_expr_spans(length, out);
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_spans(t, out);
            }
            if let Some(b) = base {
                collect_expr_spans(b, out);
            }
            for f in fields {
                out.push(f.span);
                if let Some(v) = &f.value {
                    collect_expr_spans(v, out);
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
                out.push(p.span);
                if let Some(t) = &p.ty {
                    collect_ty_spans(t, out);
                }
            }
            if let Some(r) = return_type {
                collect_ty_spans(r, out);
            }
            collect_expr_spans(body, out);
        }
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_spans(condition, out);
            collect_block_spans(then_body, out);
            if let Some(eb) = else_body {
                collect_expr_spans(eb, out);
            }
        }
        ExprKind::While {
            condition, body, ..
        } => {
            collect_cond_spans(condition, out);
            collect_block_spans(body, out);
        }
        ExprKind::For {
            pattern,
            iterable,
            body,
            ..
        } => {
            collect_pat_spans(pattern, out);
            collect_expr_spans(iterable, out);
            collect_block_spans(body, out);
        }
        ExprKind::Loop { body, .. }
        | ExprKind::Unsafe(body)
        | ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock { block: body, .. } => collect_block_spans(body, out),
        ExprKind::Go { body, .. } => match body {
            GoBody::Expr(e) => collect_expr_spans(e, out),
            GoBody::Block(b) => collect_block_spans(b, out),
        },
        ExprKind::Select { arms } => {
            for arm in arms {
                out.push(arm.span);
                collect_pat_spans(&arm.pattern, out);
                collect_expr_spans(&arm.candidate, out);
                collect_expr_spans(&arm.handler, out);
            }
        }
        ExprKind::Quote { template, .. } => {
            collect_quote_tree_spans(&template.tree, out);
            for h in &template.holes {
                out.push(h.span);
                collect_expr_spans(&h.value, out);
            }
            for s in &template.name_sites {
                out.push(s.span);
            }
        }
        ExprKind::SyntaxExt { tree, .. } => collect_token_tree_spans(tree, out),
    }
}

fn collect_token_tree_spans(tree: &TokenTree, out: &mut Vec<Span>) {
    out.push(tree.span);
    for c in &tree.children {
        match c {
            TokenTreeEntry::Token { span, .. } => out.push(*span),
            TokenTreeEntry::Tree(t) => collect_token_tree_spans(t, out),
        }
    }
}

fn collect_quote_tree_spans(tree: &QuoteTokenTree, out: &mut Vec<Span>) {
    out.push(tree.span);
    for c in &tree.children {
        match c {
            QuoteTokenTreeEntry::Token { span, .. } | QuoteTokenTreeEntry::Hole { span, .. } => {
                out.push(*span)
            }
            QuoteTokenTreeEntry::Tree(t) => collect_quote_tree_spans(t, out),
        }
    }
}
