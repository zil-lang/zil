//! CFG dominator/natural-loop discovery and AST-to-Body-IR program-point binding.

use super::*;

pub(super) fn compute_rpo(func: &Function) -> Vec<usize> {
    let mut visited = BTreeSet::new();
    let mut post = Vec::new();
    pub(super) fn dfs(
        func: &Function,
        bi: usize,
        visited: &mut BTreeSet<usize>,
        post: &mut Vec<usize>,
    ) {
        if bi >= func.body.blocks.len() || !visited.insert(bi) {
            return;
        }
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                dfs(func, tgt.index(), visited, post);
            }
        }
        post.push(bi);
    }
    dfs(func, 0, &mut visited, &mut post);
    post.reverse();
    post
}

pub(super) fn compute_natural_loops(func: &Function) -> BTreeMap<usize, BTreeSet<usize>> {
    let n = func.body.blocks.len();
    if n == 0 {
        return BTreeMap::new();
    }
    let mut reachable = BTreeSet::new();
    let mut q = VecDeque::new();
    reachable.insert(0usize);
    q.push_back(0usize);
    let mut preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    while let Some(bi) = q.pop_front() {
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                let t = tgt.index();
                preds.entry(t).or_default().push(bi);
                if reachable.insert(t) {
                    q.push_back(t);
                }
            }
        }
    }

    let mut dom: Vec<BTreeSet<usize>> = vec![reachable.clone(); n];
    dom[0] = [0usize].into_iter().collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &reachable {
            if b == 0 {
                continue;
            }
            let mut inter: Option<BTreeSet<usize>> = None;
            if let Some(ps) = preds.get(&b) {
                for &p in ps {
                    if !reachable.contains(&p) {
                        continue;
                    }
                    inter = Some(match inter {
                        None => dom[p].clone(),
                        Some(cur) => cur.intersection(&dom[p]).copied().collect(),
                    });
                }
            }
            let mut new_dom = inter.unwrap_or_default();
            new_dom.insert(b);
            if new_dom != dom[b] {
                dom[b] = new_dom;
                changed = true;
            }
        }
    }

    let mut back_edges: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &bi in &reachable {
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                let hdr = tgt.index();
                if dom[bi].contains(&hdr) {
                    back_edges.entry(hdr).or_default().push(bi);
                }
            }
        }
    }

    let mut out = BTreeMap::new();
    for (hdr, srcs) in back_edges {
        let mut loop_blocks = BTreeSet::new();
        loop_blocks.insert(hdr);
        let mut stack = srcs;
        while let Some(b) = stack.pop() {
            if loop_blocks.insert(b)
                && let Some(ps) = preds.get(&b)
            {
                for &p in ps {
                    if reachable.contains(&p) && !loop_blocks.contains(&p) {
                        stack.push(p);
                    }
                }
            }
        }
        out.insert(hdr, loop_blocks);
    }
    out
}

pub(super) fn compute_cancel_unwind_blocks(func: &Function) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut q = VecDeque::new();
    for blk in &func.body.blocks {
        if let Terminator::Call {
            cancel: Some(c), ..
        } = &blk.terminator
            && out.insert(c.index())
        {
            q.push_back(c.index());
        }
    }
    while let Some(bi) = q.pop_front() {
        if let Some(blk) = func.body.blocks.get(bi) {
            for (_, tgt) in blk.terminator.edges() {
                if out.insert(tgt.index()) {
                    q.push_back(tgt.index());
                }
            }
        }
    }
    out
}

pub(super) fn span_nonempty(s: Span) -> bool {
    s.end > s.start
}

pub(super) fn span_contains(outer: Span, inner: Span) -> bool {
    span_nonempty(outer)
        && span_nonempty(inner)
        && outer.file == inner.file
        && inner.start >= outer.start
        && inner.end <= outer.end
}

pub(super) fn span_overlaps(a: Span, b: Span) -> bool {
    span_nonempty(a) && span_nonempty(b) && a.file == b.file && a.start < b.end && b.start < a.end
}

pub(super) fn func_has_real_spans(func: &Function) -> bool {
    func.body.blocks.iter().any(|b| {
        span_nonempty(b.terminator_span) || b.instructions.iter().any(|i| span_nonempty(i.span))
    })
}

pub(super) fn block_has_span_in(func: &Function, bi: usize, range: Span) -> bool {
    let Some(blk) = func.body.blocks.get(bi) else {
        return false;
    };
    span_overlaps(range, blk.terminator_span)
        || blk
            .instructions
            .iter()
            .any(|i| span_overlaps(range, i.span))
}

pub(super) fn loop_exit_block(func: &Function, loop_blocks: &BTreeSet<usize>) -> Option<usize> {
    for &bi in loop_blocks {
        if let Some(blk) = func.body.blocks.get(bi) {
            for (ek, tgt) in blk.terminator.edges() {
                if ek != EdgeKind::CallCancel && !loop_blocks.contains(&tgt.index()) {
                    return Some(tgt.index());
                }
            }
        }
    }
    None
}

pub(super) fn find_loop_header_for_ast(
    func: &Function,
    rpo: &[usize],
    natural_loops: &BTreeMap<usize, BTreeSet<usize>>,
    has_real_spans: bool,
    loop_span: Span,
    loop_ord: usize,
) -> Option<usize> {
    if has_real_spans && span_nonempty(loop_span) {
        let mut candidates: Vec<(usize, usize)> = natural_loops
            .iter()
            .filter(|(_, blks)| {
                blks.iter()
                    .any(|&bi| block_has_span_in(func, bi, loop_span))
            })
            .map(|(&hdr, blks)| (blks.len(), hdr))
            .collect();
        candidates.sort_unstable();
        if let Some(&(_, hdr)) = candidates.first() {
            return Some(hdr);
        }
    }
    let ordered_hdrs: Vec<usize> = rpo
        .iter()
        .copied()
        .filter(|b| natural_loops.contains_key(b))
        .collect();
    ordered_hdrs
        .get(loop_ord)
        .copied()
        .or_else(|| ordered_hdrs.first().copied())
}

pub(super) fn reachable_in_subset(
    func: &Function,
    start: usize,
    allowed: &BTreeSet<usize>,
    stop_set: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut q = VecDeque::new();
    if allowed.contains(&start) {
        out.insert(start);
        q.push_back(start);
    }
    while let Some(bi) = q.pop_front() {
        let Some(blk) = func.body.blocks.get(bi) else {
            continue;
        };
        for (ek, tgt) in blk.terminator.edges() {
            if ek == EdgeKind::CallCancel {
                continue;
            }
            let t = tgt.index();
            if allowed.contains(&t) && !stop_set.contains(&t) && out.insert(t) {
                q.push_back(t);
            }
        }
    }
    out
}

pub(super) fn find_branch_exclusive_blocks(
    func: &Function,
    chosen: usize,
    others: &[usize],
    allowed: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let empty = BTreeSet::new();
    let r_chosen = reachable_in_subset(func, chosen, allowed, &empty);
    let mut r_others = BTreeSet::new();
    for &o in others {
        r_others.extend(reachable_in_subset(func, o, allowed, &empty));
    }
    // Join blocks are reachable from BOTH `chosen` and at least one sibling branch (excluding `chosen` itself).
    let mut join: BTreeSet<usize> = r_chosen.intersection(&r_others).copied().collect();
    join.remove(&chosen);
    let mut exclusive = reachable_in_subset(func, chosen, allowed, &join);
    if allowed.contains(&chosen) {
        exclusive.insert(chosen);
    }
    exclusive
}

pub(super) fn switch_true_false_targets(
    arms: &[(u128, zil_ir::body::BlockId)],
    otherwise: usize,
) -> (usize, usize) {
    let t_bb = arms
        .iter()
        .find(|(v, _)| *v != 0)
        .map(|(_, b)| b.index())
        .unwrap_or(otherwise);
    let f_bb = arms
        .iter()
        .find(|(v, _)| *v == 0)
        .map(|(_, b)| b.index())
        .unwrap_or(otherwise);
    (t_bb, f_bb)
}

/// Anchors an inline `#assert` / `#proof { assert }` / `#ghost assert` statement directly
/// onto an exact `(block, before_inst)` Body-IR program point (R3).
pub(super) fn bind_inline_point(
    func: &Function,
    ir: &IrModule,
    rpo: &[usize],
    natural_loops: &BTreeMap<usize, BTreeSet<usize>>,
    rec: &FnFormalStmtRecord,
) -> Option<(usize, usize)> {
    let has_real = func_has_real_spans(func);
    let mut allowed: BTreeSet<usize> = rpo.iter().copied().collect();

    // 1. Narrow `allowed` along the enclosing AST control-flow path (if/else/match/while).
    for step in &rec.control_path {
        match step {
            AstControlStep::Closure { .. } => {}
            AstControlStep::WhileBody {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) = find_loop_header_for_ast(
                    func,
                    rpo,
                    natural_loops,
                    has_real,
                    *loop_span,
                    *loop_ord,
                ) && let Some(blks) = natural_loops.get(&hdr)
                {
                    let mut body_only = blks.clone();
                    if body_only.len() > 1 {
                        body_only.remove(&hdr);
                    }
                    let inter: BTreeSet<usize> =
                        allowed.intersection(&body_only).copied().collect();
                    if !inter.is_empty() {
                        allowed = inter;
                    }
                }
            }
            AstControlStep::IfThen {
                cond_span,
                if_span,
                if_ord,
            }
            | AstControlStep::IfElse {
                cond_span,
                if_span,
                if_ord,
            } => {
                let is_then = matches!(step, AstControlStep::IfThen { .. });
                let switches: Vec<usize> = rpo
                    .iter()
                    .copied()
                    .filter(|&bi| {
                        allowed.contains(&bi)
                            && matches!(func.body.blocks[bi].terminator, Terminator::Switch { .. })
                    })
                    .collect();
                let sw_bb = if has_real {
                    switches
                        .iter()
                        .copied()
                        .find(|&bi| {
                            let ts = func.body.blocks[bi].terminator_span;
                            span_overlaps(*cond_span, ts)
                        })
                        .or_else(|| {
                            switches.iter().copied().find(|&bi| {
                                let ts = func.body.blocks[bi].terminator_span;
                                span_contains(*if_span, ts)
                                    && (!span_nonempty(rec.span) || ts.start <= rec.span.start)
                            })
                        })
                        .or_else(|| switches.get(*if_ord).copied())
                } else {
                    switches
                        .get(*if_ord)
                        .copied()
                        .or_else(|| switches.first().copied())
                };
                if let Some(sb) = sw_bb
                    && let Terminator::Switch {
                        arms, otherwise, ..
                    } = &func.body.blocks[sb].terminator
                {
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    let (chosen, other) = if is_then { (t_bb, f_bb) } else { (f_bb, t_bb) };
                    let narrowed = find_branch_exclusive_blocks(func, chosen, &[other], &allowed);
                    if !narrowed.is_empty() {
                        allowed = narrowed;
                    }
                }
            }
            AstControlStep::MatchArm {
                scrut_span,
                match_ord,
                arm_idx,
                arm_span,
                lit_val,
            } => {
                let switches: Vec<usize> = rpo
                    .iter()
                    .copied()
                    .filter(|&bi| {
                        allowed.contains(&bi)
                            && matches!(func.body.blocks[bi].terminator, Terminator::Switch { .. })
                    })
                    .collect();
                let sw_bb = if has_real {
                    switches
                        .iter()
                        .copied()
                        .find(|&bi| {
                            span_overlaps(*scrut_span, func.body.blocks[bi].terminator_span)
                        })
                        .or_else(|| switches.get(*match_ord).copied())
                        .or_else(|| switches.first().copied())
                } else {
                    switches
                        .get(*match_ord)
                        .copied()
                        .or_else(|| switches.first().copied())
                };
                if let Some(sb) = sw_bb
                    && let Terminator::Switch {
                        arms, otherwise, ..
                    } = &func.body.blocks[sb].terminator
                {
                    let all_targets: Vec<usize> = arms
                        .iter()
                        .map(|(_, b)| b.index())
                        .chain(std::iter::once(otherwise.index()))
                        .collect();
                    let chosen = lit_val
                        .and_then(|v| {
                            arms.iter()
                                .find(|(av, _)| *av == v as u128)
                                .map(|(_, b)| b.index())
                        })
                        .or_else(|| {
                            if has_real && span_nonempty(*arm_span) {
                                all_targets
                                    .iter()
                                    .copied()
                                    .find(|&t| block_has_span_in(func, t, *arm_span))
                            } else {
                                None
                            }
                        })
                        .or_else(|| arms.get(*arm_idx).map(|(_, b)| b.index()))
                        .unwrap_or_else(|| otherwise.index());
                    let others: Vec<usize> =
                        all_targets.into_iter().filter(|&t| t != chosen).collect();
                    let narrowed = find_branch_exclusive_blocks(func, chosen, &others, &allowed);
                    if !narrowed.is_empty() {
                        allowed = narrowed;
                    }
                }
            }
        }
    }

    let ordered_allowed: Vec<usize> = rpo
        .iter()
        .copied()
        .filter(|b| allowed.contains(b))
        .collect();
    if ordered_allowed.is_empty() {
        return None;
    }

    // 2. Pinpoint exact `(block, before_inst)` inside `ordered_allowed`.
    // 2a. Real-span lowered Body IR (exact source spans from `zil-typeck`).
    if has_real {
        if let Some((next_span, next_hint)) = &rec.next_stmt
            && span_nonempty(*next_span)
        {
            if let AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } = next_hint
                && let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, true, *loop_span, *loop_ord)
            {
                return Some((hdr, 0));
            }
            for &bi in &ordered_allowed {
                let blk = &func.body.blocks[bi];
                for (ii, inst) in blk.instructions.iter().enumerate() {
                    if span_overlaps(*next_span, inst.span) {
                        return Some((bi, ii));
                    }
                }
                if span_overlaps(*next_span, blk.terminator_span) {
                    return Some((bi, blk.instructions.len()));
                }
            }
        }
        if let Some((prev_span, prev_hint)) = &rec.prev_stmt
            && span_nonempty(*prev_span)
        {
            if let AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } = prev_hint
                && let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, true, *loop_span, *loop_ord)
                && let Some(blks) = natural_loops.get(&hdr)
                && let Some(exit_bb) = loop_exit_block(func, blks)
            {
                return Some((exit_bb, 0));
            }
            let mut last_match: Option<(usize, usize)> = None;
            for &bi in &ordered_allowed {
                let blk = &func.body.blocks[bi];
                for (ii, inst) in blk.instructions.iter().enumerate() {
                    if span_overlaps(*prev_span, inst.span) {
                        last_match = Some((bi, ii + 1));
                    }
                }
                if span_overlaps(*prev_span, blk.terminator_span) {
                    match &blk.terminator {
                        Terminator::Call { target, .. } | Terminator::Goto { target } => {
                            last_match = Some((target.index(), 0));
                        }
                        _ => {
                            last_match = Some((bi, blk.instructions.len()));
                        }
                    }
                }
            }
            if let Some(pt) = last_match {
                return Some(pt);
            }
        }
        return Some((ordered_allowed[0], 0));
    }

    // 2b. Zero-span synthetic Body IR: structural neighbor matching (never guessing AST values!).
    if let Some((_, prev_hint)) = &rec.prev_stmt {
        match prev_hint {
            AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, false, *loop_span, *loop_ord)
                    && let Some(blks) = natural_loops.get(&hdr)
                    && let Some(exit_bb) = loop_exit_block(func, blks)
                {
                    return Some((exit_bb, 0));
                }
            }
            AstNeighborHint::AssignField { base, field } => {
                if let Some(pt) =
                    find_last_field_assign_point(func, ir, &ordered_allowed, base, field)
                {
                    return Some(pt);
                }
            }
            AstNeighborHint::AssignLocal(name) => {
                if let Some(pt) = find_last_local_assign_point(func, &ordered_allowed, name) {
                    return Some(pt);
                }
            }
            AstNeighborHint::CallIdent(cname) => {
                if let Some(pt) = find_after_call_ident_point(func, ir, &ordered_allowed, cname) {
                    return Some(pt);
                }
            }
            AstNeighborHint::IfStmt { .. } | AstNeighborHint::Return | AstNeighborHint::Other => {}
        }
    }
    if let Some((_, next_hint)) = &rec.next_stmt {
        match next_hint {
            AstNeighborHint::CallIdent(cname) => {
                if let Some(pt) = find_before_call_ident_point(func, ir, &ordered_allowed, cname) {
                    return Some(pt);
                }
            }
            AstNeighborHint::Return => {
                for &bi in &ordered_allowed {
                    let blk = &func.body.blocks[bi];
                    if matches!(blk.terminator, Terminator::Return { .. }) {
                        return Some((bi, blk.instructions.len()));
                    }
                }
            }
            AstNeighborHint::AssignField { base, field } => {
                if let Some((bi, ii)) =
                    find_last_field_assign_point(func, ir, &ordered_allowed, base, field)
                {
                    return Some((bi, ii.saturating_sub(1)));
                }
            }
            AstNeighborHint::AssignLocal(name) => {
                if let Some((bi, ii)) = find_last_local_assign_point(func, &ordered_allowed, name) {
                    return Some((bi, ii.saturating_sub(1)));
                }
            }
            AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, false, *loop_span, *loop_ord)
                {
                    return Some((hdr, 0));
                }
            }
            AstNeighborHint::IfStmt { .. } | AstNeighborHint::Other => {}
        }
    }
    Some((ordered_allowed[0], 0))
}

pub(super) fn find_last_field_assign_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    base: &str,
    field: &str,
) -> Option<(usize, usize)> {
    let mut found = None;
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if let InstructionKind::Assign { dest, .. } = &inst.kind
                && let PlaceRoot::Local(loc) = dest.root
                && let Some(fi) = first_field_proj(dest)
                && let Some(ld) = func.body.locals.get(loc.index())
                && ld.name.as_deref() == Some(base)
                && find_adt_field_idx(ir, ld.ty, field) == Some(fi)
            {
                found = Some((bi, ii + 1));
            }
        }
    }
    found
}

pub(super) fn find_last_local_assign_point(
    func: &Function,
    blocks: &[usize],
    name: &str,
) -> Option<(usize, usize)> {
    let mut found = None;
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if let InstructionKind::Assign { dest, .. } = &inst.kind
                && let Some(loc) = dest.as_local()
                && func
                    .body
                    .locals
                    .get(loc.index())
                    .and_then(|d| d.name.as_deref())
                    == Some(name)
            {
                found = Some((bi, ii + 1));
            }
        }
    }
    found
}

pub(super) fn callee_matches_name(
    func: &Function,
    ir: &IrModule,
    callee: &Callee,
    target: &str,
) -> bool {
    match callee {
        Callee::Direct(fid) => ir.functions.get(fid.index()).is_some_and(|f| {
            f.name == target || f.name.split(['.', ':']).next_back() == Some(target)
        }),
        Callee::DynSlot { object, .. } | Callee::Indirect(object) => {
            if let Operand::Copy(p) | Operand::Move(p) = object
                && let Some(loc) = p.as_local()
            {
                return func
                    .body
                    .locals
                    .get(loc.index())
                    .and_then(|d| d.name.as_deref())
                    == Some(target);
            }
            false
        }
        _ => false,
    }
}

pub(super) fn find_before_call_ident_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    cname: &str,
) -> Option<(usize, usize)> {
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        if let Terminator::Call { callee, .. } = &blk.terminator
            && callee_matches_name(func, ir, callee, cname)
        {
            return Some((bi, blk.instructions.len()));
        }
    }
    None
}

pub(super) fn find_after_call_ident_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    cname: &str,
) -> Option<(usize, usize)> {
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        if let Terminator::Call { callee, target, .. } = &blk.terminator
            && callee_matches_name(func, ir, callee, cname)
        {
            return Some((target.index(), 0));
        }
    }
    None
}

// ============================================================================
// Part 3: Callable Validation & Semantic Model Equivalence
// ============================================================================

/// Returns `Some(arity)` iff `ty` is genuinely callable (`Dyn`, `BoxDyn`, `FnPtr`, `Closure`
/// after peeling refs/scope ptrs), using exact `ClosureDef` arity from `TyTable` (R8!).
/// Returns `None` for non-callable types such as `i64`, `bool`, or plain structs!
pub(super) fn callable_ty_info(tys: &zil_ir::body::TyTable, mut ty: TyId) -> Option<Option<usize>> {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => {
                let arity = tys.dyn_def(*def).slots.first().map(|s| s.params.len());
                return Some(arity);
            }
            Some(TyKind::FnPtr { params, .. }) => return Some(Some(params.len())),
            Some(TyKind::Closure { def, .. }) => {
                return Some(tys.closure(*def).map(|c| c.params.len()));
            }
            _ => return None,
        }
    }
    None
}

/// Checks if `ty` is a 1-arg callable returning `Bool` (for explicit `inactive` guard callbacks),
/// including exact `ClosureDef` arity & return type inspection (R8!).
pub(super) fn is_bool_guard_callable_ty(tys: &zil_ir::body::TyTable, mut ty: TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => {
                return tys.dyn_def(*def).slots.first().is_some_and(|s| {
                    s.params.len() == 1 && matches!(tys.get(s.result), Some(TyKind::Bool))
                });
            }
            Some(TyKind::FnPtr { params, result }) => {
                return params.len() == 1 && matches!(tys.get(*result), Some(TyKind::Bool));
            }
            Some(TyKind::Closure { def, .. }) => {
                return tys.closure(*def).is_some_and(|c| {
                    c.params.len() == 1 && matches!(tys.get(c.result), Some(TyKind::Bool))
                });
            }
            _ => return false,
        }
    }
    false
}

pub(super) fn formal_expr_mentions_ident(e: &FormalExpr, target: &str) -> bool {
    match e {
        FormalExpr::Ident(s) => s == target,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. } => formal_expr_mentions_ident(expr, target),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => formal_expr_mentions_ident(lhs, target) || formal_expr_mentions_ident(rhs, target),
        FormalExpr::Call { args, .. } => args.iter().any(|a| formal_expr_mentions_ident(a, target)),
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_expr_mentions_ident(receiver, target)
                || args.iter().any(|a| formal_expr_mentions_ident(a, target))
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_expr_mentions_ident(cond, target)
                || formal_expr_mentions_ident(then_br, target)
                || formal_expr_mentions_ident(else_br, target)
        }
        FormalExpr::ListLit(elems) => elems.iter().any(|x| formal_expr_mentions_ident(x, target)),
        FormalExpr::Slice { base, start, end } => {
            formal_expr_mentions_ident(base, target)
                || start
                    .as_deref()
                    .is_some_and(|e| formal_expr_mentions_ident(e, target))
                || end
                    .as_deref()
                    .is_some_and(|e| formal_expr_mentions_ident(e, target))
        }
        FormalExpr::Quant { var, body, .. } => {
            var != target && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Lambda { params, body } => {
            !params.iter().any(|p| p == target) && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Int(_) | FormalExpr::Bool(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            false
        }
    }
}

pub(super) fn find_after_id_param(
    machine: &ProtocolMachine,
    proto_arg_exprs: &BTreeMap<String, FormalExpr>,
) -> Option<String> {
    pub(super) fn scan(
        stmts: &[GhostStmt],
        cb_args: &[String],
        proto_arg_exprs: &BTreeMap<String, FormalExpr>,
    ) -> Option<String> {
        for st in stmts {
            match st {
                GhostStmt::Assert(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs,
                    rhs,
                }) => {
                    if let (FormalExpr::Ident(a), FormalExpr::Ident(b)) =
                        (lhs.as_ref(), rhs.as_ref())
                    {
                        if cb_args.iter().any(|p| p == a) && proto_arg_exprs.contains_key(b) {
                            return Some(b.clone());
                        }
                        if cb_args.iter().any(|p| p == b) && proto_arg_exprs.contains_key(a) {
                            return Some(a.clone());
                        }
                    }
                }
                GhostStmt::If {
                    then_stmts,
                    else_stmts,
                    ..
                } => {
                    if let Some(f) = scan(then_stmts, cb_args, proto_arg_exprs)
                        .or_else(|| scan(else_stmts, cb_args, proto_arg_exprs))
                    {
                        return Some(f);
                    }
                }
                _ => {}
            }
        }
        None
    }
    for h in &machine.after_handlers {
        if let Some(f) = scan(&h.stmts, &h.args, proto_arg_exprs) {
            return Some(f);
        }
    }
    None
}

pub(crate) fn find_closure_ir_fn(
    ir: &IrModule,
    closure_span: Span,
    closure_ord: usize,
) -> Option<usize> {
    let closures: Vec<usize> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| f.body.closure.is_some())
        .map(|(i, _)| i)
        .collect();
    if span_nonempty(closure_span)
        && let Some(&fi) = closures.iter().find(|&&i| {
            let f = &ir.functions[i];
            f.body.blocks.iter().any(|b| {
                span_overlaps(closure_span, b.terminator_span)
                    || b.instructions
                        .iter()
                        .any(|inst| span_overlaps(closure_span, inst.span))
            })
        })
    {
        return Some(fi);
    }
    closures.get(closure_ord).copied()
}

/// Computes the transitive set of fields of `&mut` / `ScopePtr` parameter `param_idx` written by
/// `callee` (up to call depth 3), returning `None` if `callee` may write arbitrary/unknown fields.
/// Returns `true` if `ty` (or any transitive constituent) may provide interior mutability
/// through a shared reference (e.g. `ScopePtr`, `RawPtr`, `Dyn`, opaque non-Vec handle, or
/// unknown/deep type). Only pure value types (`Int`, `Bool`, `Float`, `Vec<pure>`, plain ADTs)
/// return `false`.
pub(super) fn ty_contains_interior_ptr(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
    depth: usize,
) -> bool {
    use zil_ir::body::{OpaqueTy, TyKind};
    if depth > 8 {
        return true;
    }
    match tys.get(ty) {
        Some(TyKind::Unit | TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) | TyKind::Never) => {
            false
        }
        Some(TyKind::Ref { pointee, .. } | TyKind::Slice(pointee)) => {
            ty_contains_interior_ptr(tys, *pointee, depth + 1)
        }
        Some(TyKind::Array { element, .. }) => ty_contains_interior_ptr(tys, *element, depth + 1),
        Some(TyKind::Opaque(OpaqueTy::Vec { element })) => {
            ty_contains_interior_ptr(tys, *element, depth + 1)
        }
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .any(|&e| ty_contains_interior_ptr(tys, e, depth + 1)),
        Some(TyKind::Adt { adt, .. }) => tys.adt(*adt).variants.iter().any(|v| {
            v.fields
                .iter()
                .any(|f| ty_contains_interior_ptr(tys, f.ty, depth + 1))
        }),
        // ScopePtr, RawPtr, Dyn, BoxDyn, Closure, non-Vec Opaque, FnPtr, ErrorUnion, or missing:
        // conservatively treat as potentially containing interior mutability.
        _ => true,
    }
}

/// Collects every `ScopePtr` region reachable inside `ty`, and sets `*has_raw = true` if a
/// `RawPtr` (or unknown/deep/opaque interior pointer) is encountered.
pub(super) fn collect_scope_ptr_regions(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
    depth: usize,
    regions: &mut BTreeSet<zil_ir::body::Region>,
    has_raw: &mut bool,
) {
    use zil_ir::body::{OpaqueTy, TyKind};
    if depth > 8 {
        *has_raw = true;
        return;
    }
    match tys.get(ty) {
        Some(TyKind::Unit | TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) | TyKind::Never) => {}
        Some(TyKind::ScopePtr {
            region, pointee, ..
        }) => {
            regions.insert(*region);
            collect_scope_ptr_regions(tys, *pointee, depth + 1, regions, has_raw);
        }
        Some(TyKind::RawPtr { .. }) => {
            *has_raw = true;
        }
        Some(TyKind::Ref { pointee, .. } | TyKind::Slice(pointee)) => {
            collect_scope_ptr_regions(tys, *pointee, depth + 1, regions, has_raw);
        }
        Some(TyKind::Array { element, .. }) => {
            collect_scope_ptr_regions(tys, *element, depth + 1, regions, has_raw);
        }
        Some(TyKind::Opaque(OpaqueTy::Vec { element })) => {
            collect_scope_ptr_regions(tys, *element, depth + 1, regions, has_raw);
        }
        Some(TyKind::Tuple(elems)) => {
            for &e in elems {
                collect_scope_ptr_regions(tys, e, depth + 1, regions, has_raw);
            }
        }
        Some(TyKind::Adt { adt, .. }) => {
            for v in &tys.adt(*adt).variants {
                for f in &v.fields {
                    collect_scope_ptr_regions(tys, f.ty, depth + 1, regions, has_raw);
                }
            }
        }
        _ => {}
    }
}

/// Recursively verifies from Body IR that direct callee `fid` treats parameter `param_idx` as a
/// strictly read-only shared reference (no interior `ScopePtr`/`RawPtr`, no `AddrOf`/`PtrCast`,
/// no writes through aliases, no `Foreign`/opaque/mutating calls on aliases).
pub(crate) fn callee_param_is_readonly_shared(
    ir: &IrModule,
    fid: zil_ir::body::FnId,
    param_idx: usize,
    depth: usize,
) -> bool {
    if depth > 3 {
        return false;
    }
    let Some(callee_fn) = ir.functions.get(fid.index()) else {
        return false;
    };
    if callee_fn.body.blocks.is_empty() || param_idx >= callee_fn.body.param_count as usize {
        return false;
    }
    let target_loc = Local::from_index(param_idx);
    let Some(param_decl) = callee_fn.body.locals.get(target_loc.index()) else {
        return false;
    };
    let Some(zil_ir::body::TyKind::Ref {
        mutability: zil_ir::body::Mutability::Shared,
        pointee,
        ..
    }) = ir.tys.get(param_decl.ty)
    else {
        return false;
    };
    if ty_contains_interior_ptr(&ir.tys, *pointee, 0) {
        return false;
    }

    let mut aliases: BTreeSet<Local> = BTreeSet::new();
    aliases.insert(target_loc);
    let operand_touches_alias = |op: &Operand, aliases: &BTreeSet<Local>| -> bool {
        matches!(
            op,
            Operand::Copy(p) | Operand::Move(p)
                if matches!(p.root, PlaceRoot::Local(b) if aliases.contains(&b))
        )
    };
    let max_iters = callee_fn.body.locals.len().saturating_add(1);
    for _ in 0..max_iters {
        let prev = aliases.len();
        for blk in &callee_fn.body.blocks {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    match value {
                        Rvalue::AddrOf { place, .. } => {
                            if let PlaceRoot::Local(b) = place.root
                                && aliases.contains(&b)
                            {
                                return false;
                            }
                        }
                        Rvalue::PtrCast { operand, .. }
                        | Rvalue::PtrAdd { ptr: operand, .. }
                        | Rvalue::UnsizeDyn { operand, .. }
                        | Rvalue::Convert { operand, .. } => {
                            if operand_touches_alias(operand, &aliases) {
                                return false;
                            }
                        }
                        Rvalue::ErrorUnion { value: operand, .. } => {
                            if matches!(
                                operand,
                                Operand::Copy(p) | Operand::Move(p)
                                    if matches!(p.root, PlaceRoot::Local(b) if aliases.contains(&b))
                                        && p.projections.is_empty()
                            ) {
                                return false;
                            }
                        }
                        Rvalue::Aggregate { operands, .. } => {
                            if operands.iter().any(|op| {
                                matches!(
                                    op,
                                    Operand::Copy(p) | Operand::Move(p)
                                        if matches!(p.root, PlaceRoot::Local(b) if aliases.contains(&b))
                                            && p.projections.is_empty()
                                )
                            }) {
                                return false;
                            }
                        }
                        Rvalue::Reserve { place, .. } => {
                            if let PlaceRoot::Local(b) = place.root
                                && aliases.contains(&b)
                            {
                                return false;
                            }
                        }
                        Rvalue::Ref {
                            mutability, place, ..
                        }
                        | Rvalue::SliceRef {
                            mutability, place, ..
                        } => {
                            if let PlaceRoot::Local(b) = place.root
                                && aliases.contains(&b)
                            {
                                if *mutability != zil_ir::body::Mutability::Shared {
                                    return false;
                                }
                                let Some(dl) = dest.as_local() else {
                                    return false;
                                };
                                aliases.insert(dl);
                            }
                        }
                        Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                            if let PlaceRoot::Local(b) = p.root
                                && aliases.contains(&b)
                            {
                                if let Some(dl) = dest.as_local() {
                                    let dl_is_ptr_like =
                                        callee_fn.body.locals.get(dl.index()).is_none_or(|d| {
                                            matches!(
                                                ir.tys.get(d.ty),
                                                Some(
                                                    zil_ir::body::TyKind::Ref { .. }
                                                        | zil_ir::body::TyKind::ScopePtr { .. }
                                                        | zil_ir::body::TyKind::RawPtr { .. }
                                                ) | None
                                            )
                                        });
                                    if dl_is_ptr_like {
                                        aliases.insert(dl);
                                    }
                                } else if p.projections.is_empty() {
                                    return false;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if aliases.len() == prev {
            break;
        }
    }

    let place_writes_alias = |p: &zil_ir::body::Place| -> bool {
        p.as_local().is_none() && matches!(p.root, PlaceRoot::Local(b) if aliases.contains(&b))
    };

    for blk in &callee_fn.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, .. } if place_writes_alias(dest) => return false,
                InstructionKind::Replace { place, value, .. } => {
                    if place_writes_alias(place)
                        || matches!(
                            value,
                            Operand::Copy(p) | Operand::Move(p)
                                if matches!(p.root, PlaceRoot::Local(b) if aliases.contains(&b))
                                    && p.projections.is_empty()
                        )
                    {
                        return false;
                    }
                }
                InstructionKind::Swap { left, right }
                    if place_writes_alias(left) || place_writes_alias(right) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        match &blk.terminator {
            Terminator::Return {
                value: Operand::Copy(p) | Operand::Move(p),
            } => {
                if let PlaceRoot::Local(b) = p.root
                    && aliases.contains(&b)
                    && p.projections.is_empty()
                {
                    return false;
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                if place_writes_alias(dest) {
                    return false;
                }
                let touches_alias = args.iter().any(|a| operand_touches_alias(a, &aliases));
                if !touches_alias {
                    continue;
                }
                match callee {
                    Callee::Intrinsic(
                        IntrinsicOp::VecLen
                        | IntrinsicOp::VecBorrow {
                            mutability: zil_ir::body::Mutability::Shared,
                        }
                        | IntrinsicOp::AsyncIsCancelled,
                    ) => {}
                    Callee::Direct(sub_fid) => {
                        for (sub_ai, a) in args.iter().enumerate() {
                            if let Operand::Copy(p) | Operand::Move(p) = a
                                && let PlaceRoot::Local(b) = p.root
                                && aliases.contains(&b)
                                && (!p.projections.is_empty()
                                    || !callee_param_is_readonly_shared(
                                        ir,
                                        *sub_fid,
                                        sub_ai,
                                        depth + 1,
                                    ))
                            {
                                return false;
                            }
                        }
                    }
                    _ => return false,
                }
            }
            _ => {}
        }
    }
    true
}

pub(crate) fn callee_param_written_fields(
    ir: &IrModule,
    fid: zil_ir::body::FnId,
    param_idx: usize,
    depth: usize,
) -> Option<BTreeSet<FieldIdx>> {
    if depth > 3 {
        return None;
    }
    let callee_fn = ir.functions.get(fid.index())?;
    if callee_fn.body.blocks.is_empty() {
        return None;
    }
    if param_idx >= callee_fn.body.param_count as usize {
        return Some(BTreeSet::new());
    }
    let target_loc = Local::from_index(param_idx);
    let mut base_aliases: BTreeSet<Local> = BTreeSet::new();
    let mut field_aliases: BTreeMap<Local, FieldIdx> = BTreeMap::new();
    base_aliases.insert(target_loc);

    // Fixpoint alias collection until convergence so arbitrary alias chains, out-of-order CFG
    // blocks, and deref copies (e.g. copying a `ScopePtr` out of `(Cell@r)^`) cannot miss an alias.
    let max_iters = callee_fn.body.locals.len().saturating_add(1);
    for _ in 0..max_iters {
        let prev_len = base_aliases.len() + field_aliases.len();
        for blk in &callee_fn.body.blocks {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind
                    && let Some(dl) = dest.as_local()
                {
                    match value {
                        Rvalue::Ref { place, .. }
                        | Rvalue::SliceRef { place, .. }
                        | Rvalue::Reserve { place, .. }
                        | Rvalue::AddrOf { place, .. } => {
                            if let PlaceRoot::Local(base) = place.root {
                                if base_aliases.contains(&base) {
                                    if let Some(fi) =
                                        crate::verify::first_field_proj_before_index(place)
                                    {
                                        field_aliases.insert(dl, fi);
                                    } else {
                                        base_aliases.insert(dl);
                                    }
                                } else if let Some(&fi) = field_aliases.get(&base) {
                                    field_aliases.insert(dl, fi);
                                }
                            }
                        }
                        Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                        | Rvalue::PtrCast {
                            operand: Operand::Copy(p) | Operand::Move(p),
                            ..
                        }
                        | Rvalue::PtrAdd {
                            ptr: Operand::Copy(p) | Operand::Move(p),
                            ..
                        }
                        | Rvalue::UnsizeDyn {
                            operand: Operand::Copy(p) | Operand::Move(p),
                            ..
                        } => {
                            if let PlaceRoot::Local(sl) = p.root {
                                if base_aliases.contains(&sl) {
                                    if let Some(fi) =
                                        crate::verify::first_field_proj_before_index(p)
                                    {
                                        field_aliases.insert(dl, fi);
                                    } else {
                                        base_aliases.insert(dl);
                                    }
                                } else if let Some(&fi) = field_aliases.get(&sl) {
                                    field_aliases.insert(dl, fi);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if base_aliases.len() + field_aliases.len() == prev_len {
            break;
        }
    }

    let mut written: BTreeSet<FieldIdx> = BTreeSet::new();
    let record_place_write =
        |place: &zil_ir::body::Place, written: &mut BTreeSet<FieldIdx>| -> Option<()> {
            if place.as_local().is_some() {
                return Some(());
            }
            if let PlaceRoot::Local(base) = place.root {
                if base_aliases.contains(&base) {
                    let fi = crate::verify::first_field_proj_before_index(place)?;
                    written.insert(fi);
                } else if let Some(&fi) = field_aliases.get(&base) {
                    written.insert(fi);
                }
            }
            Some(())
        };
    let check_escaped_operand = |op: &Operand, written: &mut BTreeSet<FieldIdx>| -> Option<()> {
        if let Operand::Copy(p) | Operand::Move(p) = op
            && let PlaceRoot::Local(b) = p.root
            && p.projections.is_empty()
        {
            if base_aliases.contains(&b) {
                return None;
            }
            if let Some(&fi) = field_aliases.get(&b) {
                written.insert(fi);
            }
        }
        Some(())
    };

    for blk in &callee_fn.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    record_place_write(dest, &mut written)?;
                    match value {
                        Rvalue::Aggregate { operands, .. } => {
                            for op in operands {
                                check_escaped_operand(op, &mut written)?;
                            }
                        }
                        Rvalue::ErrorUnion { value: operand, .. } => {
                            check_escaped_operand(operand, &mut written)?;
                        }
                        _ => {}
                    }
                }
                InstructionKind::Replace { place, value, .. } => {
                    record_place_write(place, &mut written)?;
                    check_escaped_operand(value, &mut written)?;
                }
                InstructionKind::Swap { left, right } => {
                    record_place_write(left, &mut written)?;
                    record_place_write(right, &mut written)?;
                }
                _ => {}
            }
        }
        if let Terminator::Return { value } = &blk.terminator {
            check_escaped_operand(value, &mut written)?;
        }
        if let Terminator::Call {
            callee, args, dest, ..
        } = &blk.terminator
        {
            record_place_write(dest, &mut written)?;
            match callee {
                Callee::Intrinsic(
                    IntrinsicOp::VecLen
                    | IntrinsicOp::VecBorrow {
                        mutability: zil_ir::body::Mutability::Shared,
                    }
                    | IntrinsicOp::AsyncIsCancelled,
                ) => {}
                Callee::Intrinsic(
                    IntrinsicOp::VecPush
                    | IntrinsicOp::VecTryPush
                    | IntrinsicOp::VecPop
                    | IntrinsicOp::VecReserve
                    | IntrinsicOp::VecTruncate,
                ) => {
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                        && let PlaceRoot::Local(base) = p.root
                    {
                        if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        } else if base_aliases.contains(&base)
                            && let Some(fi) = crate::verify::first_field_proj_before_index(p)
                        {
                            written.insert(fi);
                        }
                    }
                }
                Callee::Direct(sub_fid) => {
                    for (sub_ai, arg) in args.iter().enumerate() {
                        if let Operand::Copy(p) | Operand::Move(p) = arg
                            && let PlaceRoot::Local(base) = p.root
                        {
                            if p.projections.is_empty()
                                && callee_param_is_readonly_shared(ir, *sub_fid, sub_ai, depth + 1)
                            {
                                continue;
                            }
                            if base_aliases.contains(&base) {
                                if let Some(fi) = crate::verify::first_field_proj_before_index(p) {
                                    written.insert(fi);
                                } else {
                                    let sub_w = callee_param_written_fields(
                                        ir,
                                        *sub_fid,
                                        sub_ai,
                                        depth + 1,
                                    )?;
                                    written.extend(sub_w);
                                }
                            } else if let Some(&fi) = field_aliases.get(&base) {
                                written.insert(fi);
                            }
                        }
                    }
                }
                Callee::Foreign(_)
                | Callee::DynSlot { .. }
                | Callee::Indirect(_)
                | Callee::Closure { .. }
                | Callee::Intrinsic(_) => {
                    // Stay 100% conservative for all foreign/dynamic/indirect/closure/unknown callees:
                    // even a shared ref could carry interior ScopePtrs or reach `trust`/FFI mutation.
                    for a in args {
                        if let Operand::Copy(p) | Operand::Move(p) = a
                            && let PlaceRoot::Local(b) = p.root
                        {
                            if base_aliases.contains(&b) {
                                return None;
                            }
                            if let Some(&fi) = field_aliases.get(&b) {
                                written.insert(fi);
                            }
                        }
                    }
                }
            }
        }
    }
    Some(written)
}
