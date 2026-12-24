//! Conservative source formatting. Only trivia outside syntax islands changes.
//! Logical newline positions, syntax tokens, comments, and literal bytes stay
//! intact. This is intentionally not an AST pretty-printer that guesses where
//! semicolons or line continuations can be inserted.
use crate::ast::*;
use crate::token::{Symbol, Token, TokenKind};
use zil_base::{CompileResult, Diagnostic, Limits, Phase, SourceUnit, Span};

pub fn format(source: &SourceUnit) -> CompileResult<String> {
    format_with_limits(source, &Limits::default())
}

pub fn format_with_limits(source: &SourceUnit, limits: &Limits) -> CompileResult<String> {
    let parsed = crate::parse_with_limits(source, limits);
    if !parsed.is_ok() {
        return Err(parsed.diagnostics);
    }
    let mut island_spans = Vec::new();
    collect_module_islands(&parsed.module, &mut island_spans);
    let tokens = &parsed.tokens;
    let mut out = String::with_capacity(source.text.len());
    let mut at_line_start = true;
    let mut horizontal_space = false;
    let mut braces = 0usize;
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        match token.kind {
            TokenKind::Eof => break,
            TokenKind::Whitespace => {
                horizontal_space = true;
                index += 1;
                continue;
            }
            TokenKind::Newline => {
                out.push('\n');
                at_line_start = true;
                horizontal_space = false;
                index += 1;
                continue;
            }
            _ => {}
        }
        if at_line_start {
            let indentation =
                braces.saturating_sub(usize::from(token.kind == TokenKind::Symbol(Symbol::RBrace)));
            out.extend(std::iter::repeat_n(' ', indentation * 4));
        } else if horizontal_space {
            out.push(' ');
        }
        horizontal_space = false;
        at_line_start = false;

        // A syntax island's language can give trivia its own meaning. Preserve
        // its entire delimited payload using the exact AST `SyntaxExt` span.
        if let Some(island) = island_spans
            .iter()
            .find(|span| span.start == token.span.start)
        {
            out.push_str(&source.text[island.start..island.end]);
            while index < tokens.len() && tokens[index].span.end <= island.end {
                index += 1;
            }
            continue;
        }
        out.push_str(token.text(&source.text));
        if token.kind == TokenKind::Symbol(Symbol::LBrace) {
            braces += 1;
        }
        if token.kind == TokenKind::Symbol(Symbol::RBrace) {
            braces = braces.saturating_sub(1);
        }
        index += 1;
    }
    let formatted = SourceUnit::new(source.file_id, source.module_id, &source.path, out);
    let reparsed = crate::parse_with_limits(&formatted, limits);
    if !reparsed.is_ok() || !same_tokens(tokens, &source.text, &reparsed.tokens, &formatted.text) {
        return Err(vec![Diagnostic::error(
            Phase::Parse,
            "E-FORMAT-INVARIANT",
            Some(source.span()),
            "formatting changed syntax tokens or a logical newline",
        )]);
    }
    Ok(formatted.text)
}

fn collect_module_islands(module: &Module, out: &mut Vec<Span>) {
    for item in &module.items {
        collect_item_islands(item, out);
    }
}

fn collect_item_islands(item: &Item, out: &mut Vec<Span>) {
    match &item.kind {
        ItemKind::Function(f) => collect_fn_islands(f, out),
        ItemKind::Aggregate(a) => {
            for m in &a.methods {
                collect_item_islands(m, out);
            }
        }
        ItemKind::Trait(t) => {
            for m in &t.members {
                collect_item_islands(m, out);
            }
        }
        ItemKind::Impl(i) => {
            for m in &i.members {
                collect_item_islands(m, out);
            }
        }
        ItemKind::Const(c) => {
            if let Some(v) = &c.value {
                collect_expr_islands(v, out);
            }
        }
        ItemKind::Extern { function, .. } => collect_fn_islands(function, out),
        ItemKind::Meta(m) => match m {
            MetaItem::If {
                condition,
                then_items,
                else_items,
            } => {
                collect_expr_islands(condition, out);
                for it in then_items {
                    collect_item_islands(it, out);
                }
                for it in else_items {
                    collect_item_islands(it, out);
                }
            }
            MetaItem::For {
                iterable, items, ..
            } => {
                collect_expr_islands(iterable, out);
                for it in items {
                    collect_item_islands(it, out);
                }
            }
            MetaItem::Emit(e) => collect_expr_islands(e, out),
            MetaItem::Formal(_) => {}
        },
        ItemKind::Import(_) | ItemKind::Enum(_) | ItemKind::TypeAlias(_) => {}
    }
}

fn collect_fn_islands(f: &Function, out: &mut Vec<Span>) {
    match &f.body {
        FunctionBody::Block(b) => collect_block_islands(b, out),
        FunctionBody::Expression(e) => collect_expr_islands(e, out),
        FunctionBody::Declaration => {}
    }
}

fn collect_block_islands(b: &Block, out: &mut Vec<Span>) {
    for s in &b.statements {
        collect_stmt_islands(s, out);
    }
}

fn collect_stmt_islands(s: &Stmt, out: &mut Vec<Span>) {
    match &s.kind {
        StmtKind::Binding { value, .. } | StmtKind::Yield(value) | StmtKind::Expression(value) => {
            collect_expr_islands(value, out)
        }
        StmtKind::Return(Some(v)) => collect_expr_islands(v, out),
        StmtKind::Return(None) | StmtKind::Break(_) | StmtKind::Continue(_) => {}
        StmtKind::Defer(b) | StmtKind::Unsafe(b) | StmtKind::Loop { body: b, .. } => {
            collect_block_islands(b, out)
        }
        StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_islands(condition, out);
            collect_block_islands(then_body, out);
            if let Some(eb) = else_body {
                match eb {
                    ElseBranch::Block(b) => collect_block_islands(b, out),
                    ElseBranch::If(nested) => collect_stmt_islands(nested, out),
                }
            }
        }
        StmtKind::While {
            condition, body, ..
        } => {
            collect_cond_islands(condition, out);
            collect_block_islands(body, out);
        }
        StmtKind::For { iterable, body, .. } => {
            collect_expr_islands(iterable, out);
            collect_block_islands(body, out);
        }
        StmtKind::Assign { target, value, .. }
        | StmtKind::CoalesceAssign { target, value }
        | StmtKind::XorAssign { target, value } => {
            collect_expr_islands(target, out);
            collect_expr_islands(value, out);
        }
        StmtKind::Meta(m) => match m {
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => {
                collect_expr_islands(condition, out);
                collect_block_islands(then_body, out);
                if let Some(eb) = else_body {
                    collect_block_islands(eb, out);
                }
            }
            MetaStatement::For { iterable, body, .. } => {
                collect_expr_islands(iterable, out);
                collect_block_islands(body, out);
            }
            MetaStatement::Emit(e) => collect_expr_islands(e, out),
            MetaStatement::Formal(_) => {}
        },
    }
}

fn collect_cond_islands(c: &Condition, out: &mut Vec<Span>) {
    match c {
        Condition::Expression(e) | Condition::Let { value: e, .. } => collect_expr_islands(e, out),
    }
}

fn collect_arrow_islands(body: &ArrowBody, out: &mut Vec<Span>) {
    match body {
        ArrowBody::Expression(e) => collect_expr_islands(e, out),
        ArrowBody::Block(b) => collect_block_islands(b, out),
        ArrowBody::ValueBlock { block, tail, .. } => {
            collect_block_islands(block, out);
            collect_expr_islands(tail, out);
        }
    }
}

fn collect_expr_islands(e: &Expr, out: &mut Vec<Span>) {
    match &e.kind {
        ExprKind::SyntaxExt { tree, .. } => out.push(tree.span),
        ExprKind::Group(inner)
        | ExprKind::Ascribed { value: inner, .. }
        | ExprKind::Not { expr: inner }
        | ExprKind::Neg { expr: inner }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Deref { expr: inner }
        | ExprKind::Place { expr: inner, .. }
        | ExprKind::AddrOf { expr: inner, .. }
        | ExprKind::Propagate { expr: inner }
        | ExprKind::Member { object: inner, .. }
        | ExprKind::TypeApply { callee: inner, .. }
        | ExprKind::MetaEval(inner)
        | ExprKind::MetaSplice(inner) => collect_expr_islands(inner, out),
        ExprKind::Return(Some(inner)) => collect_expr_islands(inner, out),
        ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
            for el in elems {
                collect_expr_islands(el, out);
            }
        }
        ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_islands(expr, out);
            for step in postfix {
                match step {
                    ChainStep::Index { index, .. } => collect_expr_islands(index, out),
                    ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_islands(s, out);
                        }
                        if let Some(en) = end {
                            collect_expr_islands(en, out);
                        }
                    }
                    ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_islands(&a.value, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ExprKind::Xor { left, right }
        | ExprKind::Binary { left, right, .. }
        | ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ExprKind::Index {
            object: left,
            index: right,
        } => {
            collect_expr_islands(left, out);
            collect_expr_islands(right, out);
        }
        ExprKind::Match { value, arms } => {
            collect_expr_islands(value, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_islands(g, out);
                }
                collect_arrow_islands(&arm.body, out);
            }
        }
        ExprKind::Call { callee, arguments } => {
            collect_expr_islands(callee, out);
            for a in arguments {
                collect_expr_islands(&a.value, out);
            }
        }
        ExprKind::Slice { object, start, end } => {
            collect_expr_islands(object, out);
            if let Some(s) = start {
                collect_expr_islands(s, out);
            }
            if let Some(en) = end {
                collect_expr_islands(en, out);
            }
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_islands(t, out);
            }
            if let Some(b) = base {
                collect_expr_islands(b, out);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_islands(v, out);
                }
            }
        }
        ExprKind::Closure { body, .. } => collect_arrow_islands(body, out),
        ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_expr_islands(condition, out);
            collect_expr_islands(then_value, out);
            collect_expr_islands(else_value, out);
        }
        ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock(body) => collect_block_islands(body, out),
        ExprKind::Go { body, .. } => match body {
            GoBody::Expr(inner) => collect_expr_islands(inner, out),
            GoBody::Block(b) => collect_block_islands(b, out),
        },
        ExprKind::Select { arms } => {
            for arm in arms {
                collect_expr_islands(&arm.candidate, out);
                collect_arrow_islands(&arm.handler, out);
            }
        }
        ExprKind::Quote { template, .. } => {
            for h in &template.holes {
                collect_expr_islands(&h.value, out);
            }
        }
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Return(None)
        | ExprKind::Break(_)
        | ExprKind::Continue(_) => {}
    }
}
fn same_tokens(before: &[Token], before_text: &str, after: &[Token], after_text: &str) -> bool {
    let significant = |kind: TokenKind| kind != TokenKind::Whitespace;
    let mut left = before.iter().filter(|t| significant(t.kind));
    let mut right = after.iter().filter(|t| significant(t.kind));
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(a), Some(b))
                if a.kind == b.kind
                    && (a.kind == TokenKind::Newline
                        || a.text(before_text) == b.text(after_text)) => {}
            _ => return false,
        }
    }
}
