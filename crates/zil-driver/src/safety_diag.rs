//! Structured safety diagnostics for borrow conflicts, move-after-use errors,
//! escaping borrows, and multi-error reporting (C4).
//!
//! Translates [`zil_solve::SolveError`] records into structured [`Diagnostic`]s
//! carrying primary source spans, rule names, origins, related locations
//! (`BorrowCreated`, `ConflictingAccess`, `LaterUse`, `Input`), and raw IR
//! evidence fallback whenever source mapping is unavailable.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_base::{
    Diagnostic, DiagnosticIrLocation, DiagnosticRelatedLocation, DiagnosticRole, Phase,
    ResultCategory, Span,
};
use zil_check::{Violation, ViolationKind};
use zil_ir::body::{
    BlockId, Body, ClosureCallMode, ConstraintError, FnId, FunctionSourceMap, InstructionKind,
    Local, Module, Mutability, OpLocation, Place, PlaceAccess, PlaceRelation, PlaceRoot,
    Projection, Rvalue, SourceMap, TyTable,
};
use zil_solve::SolveError;

/// Formats all solver errors into structured diagnostics, preserving compatible
/// error codes (`E-SAFETY-SOLVE` / `E-RESOURCE-LIMIT` / `E-CANCELLED`), exact primary spans,
/// rule notes, related locations, and raw fallback evidence.
#[cold]
#[inline(never)]
pub(crate) fn format_solve_errors(
    errors: &[SolveError],
    module: &Module,
    source_map: &SourceMap,
    ast_modules: &[(&str, &zil_syntax::ast::Module)],
) -> (ResultCategory, Vec<Diagnostic>) {
    if errors.iter().any(|e| matches!(e, SolveError::Cancelled)) {
        let (category, diag) = crate::classify_solve_errors(errors);
        return (category, vec![diag]);
    }
    if let Some(SolveError::ResourceLimit { function }) = errors
        .iter()
        .find(|e| matches!(e, SolveError::ResourceLimit { .. }))
    {
        return (
            ResultCategory::ResourceLimit,
            vec![format_resource_limit(*function, module, source_map)],
        );
    }

    let mut out = Vec::with_capacity(errors.len());
    for err in errors {
        let diag = match err {
            SolveError::Cancelled => continue,
            SolveError::Violation {
                function,
                violation,
            } => format_violation(*function, violation, module, source_map, ast_modules),
            SolveError::ResourceLimit { function } => {
                format_resource_limit(*function, module, source_map)
            }
        };
        if !out.contains(&diag) {
            out.push(diag);
        }
    }
    if out.is_empty() {
        out.push(Diagnostic::error(
            Phase::Analyze,
            "E-SAFETY-SOLVE",
            None,
            format!("solver rejected: {errors:?}"),
        ));
    }
    (ResultCategory::SafeReject, out)
}

fn format_resource_limit(function: FnId, module: &Module, source_map: &SourceMap) -> Diagnostic {
    let fn_name = module
        .functions
        .get(function.index())
        .map(|f| f.name.as_str())
        .unwrap_or("<unknown-function>");
    let fmap = source_map.functions.iter().find(|m| m.function == function);
    let span = fmap.and_then(|m| m.spans.first().map(|(_, s)| *s));
    Diagnostic::limit(
        Phase::Analyze,
        format!("safety solver exhausted analysis step budget in `{fn_name}` ({function:?})"),
        span,
    )
    .with_note("increase the analysis budget via `--work-profile` or split the function into smaller helpers")
}

#[cold]
#[inline(never)]
pub(crate) fn format_violation(
    function: FnId,
    violation: &Violation,
    module: &Module,
    source_map: &SourceMap,
    ast_modules: &[(&str, &zil_syntax::ast::Module)],
) -> Diagnostic {
    let func = module.functions.get(function.index());
    let fn_name = func
        .map(|f| f.name.as_str())
        .unwrap_or("<unknown-function>");
    let fmap = source_map.functions.iter().find(|m| m.function == function);
    let mut primary_span = fmap.and_then(|m| lookup_span(m, violation.at));
    let primary_ir = ir_location(function, violation.at);
    let ast_fn = find_ast_function(fn_name, primary_span, fmap, ast_modules);

    let mut extra_notes: Vec<String> = Vec::new();
    let (rule, message, mut related, origin_note) = match &violation.kind {
        ViolationKind::LoanConflict { place, loan } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            let loan_span = fmap.and_then(|m| lookup_span(m, *loan));
            let loan_desc = func
                .and_then(|f| describe_borrow_origin(&f.body, *loan, &module.tys))
                .unwrap_or_else(|| "borrow created here".to_string());
            rels.push(DiagnosticRelatedLocation {
                role: DiagnosticRole::BorrowCreated,
                span: loan_span,
                ir: Some(ir_location(function, *loan)),
                message: loan_desc,
            });
            if let Some(f) = func {
                if let Some(susp_loc) = find_suspension_between(&f.body, *loan, violation.at) {
                    let susp_span = fmap.and_then(|m| lookup_span(m, susp_loc));
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::SuspensionPoint,
                        span: susp_span,
                        ir: Some(ir_location(function, susp_loc)),
                        message: "borrow crosses async suspension point here".to_string(),
                    });
                }
                if let Some(holder) = borrow_holder_local(&f.body, *loan)
                    && let Some(later_loc) = find_later_use_of_local(&f.body, violation.at, holder)
                {
                    let later_span = fmap.and_then(|m| lookup_span(m, later_loc));
                    let holder_name = format_local(holder, &f.body);
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::LaterUse,
                        span: later_span,
                        ir: Some(ir_location(function, later_loc)),
                        message: format!("borrow `{holder_name}` later used here"),
                    });
                }
            }
            (
                "borrow-conflict",
                format!(
                    "borrow conflict (LoanConflict) in `{fn_name}`: conflicting access to `{place_str}` while an active borrow is in effect"
                ),
                rels,
                Some(format!(
                    "origin: place=`{place_str}` loan=bb{}:{}",
                    loan.block.0,
                    loan.instruction
                        .map_or_else(|| "term".to_string(), |i| i.to_string())
                )),
            )
        }
        ViolationKind::UseOfUninit { place } | ViolationKind::UseOfMaybeUninit { place } => {
            const MAX_REACHING_DEINITS: usize = 4;
            let maybe = matches!(violation.kind, ViolationKind::UseOfMaybeUninit { .. });
            let kind_tag = if maybe {
                "UseOfMaybeUninit"
            } else {
                "UseOfUninit"
            };
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            let mut reaching: Vec<(OpLocation, bool, Option<Span>)> = func
                .map(|f| find_reaching_deinits(&f.body, violation.at, place))
                .unwrap_or_default()
                .into_iter()
                .map(|(loc, was_drop)| (loc, was_drop, fmap.and_then(|m| lookup_span(m, loc))))
                .collect();
            reaching.sort_by_key(|(loc, _, span)| {
                (
                    span.map_or(usize::MAX, |s| s.start),
                    span.map_or(usize::MAX, |s| s.end),
                    loc.block.0,
                    loc.instruction.unwrap_or(u32::MAX),
                )
            });
            let mut seen_spans: Vec<Span> = Vec::new();
            let mut emitted: Vec<(OpLocation, bool, Option<Span>)> = Vec::new();
            for (deinit_loc, was_drop, deinit_span) in reaching {
                if let Some(sp) = deinit_span {
                    if seen_spans.contains(&sp) {
                        continue;
                    }
                    seen_spans.push(sp);
                }
                emitted.push((deinit_loc, was_drop, deinit_span));
                if emitted.len() >= MAX_REACHING_DEINITS {
                    break;
                }
            }
            let (rule, msg, origin) = if !emitted.is_empty() {
                for &(deinit_loc, was_drop, deinit_span) in &emitted {
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::ConflictingAccess,
                        span: deinit_span,
                        ir: Some(ir_location(function, deinit_loc)),
                        message: if was_drop {
                            format!("value `{place_str}` dropped here")
                        } else {
                            format!("value `{place_str}` moved here")
                        },
                    });
                }
                let all_drops = emitted.iter().all(|&(_, was_drop, _)| was_drop);
                let rule = if all_drops {
                    "use-after-drop"
                } else {
                    "use-after-move"
                };
                let verb = if all_drops { "dropped" } else { "moved" };
                let qualifier = if maybe { "possibly " } else { "" };
                let locs_str = emitted
                    .iter()
                    .map(|(deinit_loc, _, _)| {
                        format!(
                            "bb{}:{}",
                            deinit_loc.block.0,
                            deinit_loc
                                .instruction
                                .map_or_else(|| "term".to_string(), |i| i.to_string())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                (
                    rule,
                    format!(
                        "use of {qualifier}{verb} value `{place_str}` ({kind_tag}) in `{fn_name}`"
                    ),
                    Some(format!(
                        "origin: place=`{place_str}` prior_{verb}={locs_str}"
                    )),
                )
            } else {
                let qualifier = if maybe { "possibly " } else { "" };
                (
                    "use-of-uninitialized",
                    format!(
                        "use of {qualifier}uninitialized value `{place_str}` ({kind_tag}) in `{fn_name}`"
                    ),
                    Some(format!("origin: place=`{place_str}`")),
                )
            };
            (rule, msg, rels, origin)
        }
        ViolationKind::ReturnsLocalBorrow { loan } => {
            let loan_span = fmap.and_then(|m| lookup_span(m, *loan));
            let rels = vec![DiagnosticRelatedLocation {
                role: DiagnosticRole::BorrowCreated,
                span: loan_span,
                ir: Some(ir_location(function, *loan)),
                message: "borrow of local storage created here".to_string(),
            }];
            (
                "returns-local-borrow",
                format!(
                    "returning local borrow (ReturnsLocalBorrow) in `{fn_name}`: returned value references local frame storage"
                ),
                rels,
                Some(format!("origin: loan=bb{}", loan.block.0)),
            )
        }
        ViolationKind::EscapingLocalBorrow { loan } => {
            let loan_span = fmap.and_then(|m| lookup_span(m, *loan));
            let rels = vec![DiagnosticRelatedLocation {
                role: DiagnosticRole::BorrowCreated,
                span: loan_span,
                ir: Some(ir_location(function, *loan)),
                message: "borrow of local storage created here".to_string(),
            }];
            (
                "escaping-local-borrow",
                format!(
                    "escaping local borrow (EscapingLocalBorrow) in `{fn_name}`: borrow of local storage outlives frame"
                ),
                rels,
                Some(format!("origin: loan=bb{}", loan.block.0)),
            )
        }
        ViolationKind::RegionEscape { region } => {
            let mut rels = Vec::new();
            if let Some(sp) = ast_fn.and_then(|f| f.return_type.as_ref().map(|t| t.span)) {
                rels.push(DiagnosticRelatedLocation {
                    role: DiagnosticRole::Contract,
                    span: Some(sp),
                    ir: None,
                    message: format!(
                        "return region contract of `{fn_name}` rejects region #{region}"
                    ),
                });
            }
            extra_notes.push(
                "return an owned value or tie the borrowed region explicitly in the function signature"
                    .to_string(),
            );
            (
                "region-escape",
                format!(
                    "region escape (RegionEscape) in `{fn_name}`: borrow from region #{region} flows into a disallowed return type"
                ),
                rels,
                Some(format!("origin: region=#{region}")),
            )
        }
        ViolationKind::LeakedObligation { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            if let Some(f) = func
                && let Some(init_loc) = find_reaching_init(&f.body, violation.at, place)
            {
                rels.push(DiagnosticRelatedLocation {
                    role: DiagnosticRole::DefinedHere,
                    span: fmap.and_then(|m| lookup_span(m, init_loc)),
                    ir: Some(ir_location(function, init_loc)),
                    message: format!("resource obligation for `{place_str}` acquired here"),
                });
            }
            extra_notes.push(
                "linear or owning resources must be consumed, returned, or explicitly disposed before exit"
                    .to_string(),
            );
            (
                "leaked-obligation",
                format!(
                    "leaked resource obligation (LeakedObligation) in `{fn_name}`: `{place_str}` must be consumed or dropped before exit"
                ),
                rels,
                Some(format!("origin: place=`{place_str}`")),
            )
        }
        ViolationKind::OverwriteLive { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            if let Some(f) = func
                && let Some(init_loc) = find_reaching_init(&f.body, violation.at, place)
            {
                rels.push(DiagnosticRelatedLocation {
                    role: DiagnosticRole::DefinedHere,
                    span: fmap.and_then(|m| lookup_span(m, init_loc)),
                    ir: Some(ir_location(function, init_loc)),
                    message: format!("live value in `{place_str}` initialized here"),
                });
            }
            extra_notes.push(
                "consume or drop the existing value before overwriting its storage".to_string(),
            );
            (
                "overwrite-live-obligation",
                format!(
                    "overwrite of live value (OverwriteLive) in `{fn_name}`: `{place_str}` still holds an active cleanup obligation"
                ),
                rels,
                Some(format!("origin: place=`{place_str}`")),
            )
        }
        ViolationKind::WriteIntoUninitParent { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            if let Some(f) = func
                && let PlaceRoot::Local(root_local) = place.root
            {
                let root_place = Place::local(root_local);
                for (deinit_loc, was_drop) in
                    find_reaching_deinits(&f.body, violation.at, &root_place)
                        .into_iter()
                        .take(2)
                {
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::ConflictingAccess,
                        span: fmap.and_then(|m| lookup_span(m, deinit_loc)),
                        ir: Some(ir_location(function, deinit_loc)),
                        message: if was_drop {
                            "parent aggregate dropped here".to_string()
                        } else {
                            "parent aggregate moved here".to_string()
                        },
                    });
                }
            }
            extra_notes
                .push("re-initialize the parent aggregate before writing its fields".to_string());
            (
                "write-into-uninit-parent",
                format!(
                    "write into uninitialized aggregate (WriteIntoUninitParent) in `{fn_name}`: `{place_str}`"
                ),
                rels,
                Some(format!("origin: place=`{place_str}`")),
            )
        }
        ViolationKind::UnknownVariant { place, expected } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            (
                "unknown-variant",
                format!(
                    "unknown active variant (UnknownVariant) in `{fn_name}`: `{place_str}` expected variant #{expected}"
                ),
                Vec::new(),
                Some(format!("origin: place=`{place_str}` variant=#{expected}")),
            )
        }
        ViolationKind::Constraint(ConstraintError::Operator { reason }) => {
            let mut rels = Vec::new();
            let contract_span = ast_fn.and_then(|f| f.with_contract.as_ref().map(|c| c.span));
            let is_non_offending_terminator = violation.at.block.0 == u32::MAX
                || (violation.at.instruction.is_none()
                    && func
                        .and_then(|f| f.body.blocks.get(violation.at.block.index()))
                        .is_none_or(|b| {
                            matches!(
                                b.terminator,
                                zil_ir::body::Terminator::Goto { .. }
                                    | zil_ir::body::Terminator::Unreachable
                            ) || (matches!(b.terminator, zil_ir::body::Terminator::Return { .. })
                                && b.terminator
                                    .accesses()
                                    .iter()
                                    .all(|a| a.place.first_deref().is_none()))
                        }));
            let rule = if reason.contains("with @") || reason.contains("scope contract") {
                if let Some(sp) = contract_span {
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::Contract,
                        span: Some(sp),
                        ir: None,
                        message: format!("declared domain access contract on `{fn_name}`"),
                    });
                }
                if primary_span.is_none() || is_non_offending_terminator {
                    primary_span = contract_span.or_else(|| ast_fn.map(|f| f.span));
                }
                extra_notes.push(
                    "declare the required domain capability (`with @D^` or `with @D~`) on the function or remove the unauthorized domain access"
                        .to_string(),
                );
                "domain-contract"
            } else if reason.contains("with self") {
                if let Some(sp) = contract_span {
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::Contract,
                        span: Some(sp),
                        ir: None,
                        message: format!("declared receiver field contract on `{fn_name}`"),
                    });
                }
                if primary_span.is_none() || is_non_offending_terminator {
                    primary_span = contract_span.or_else(|| ast_fn.map(|f| f.span));
                }
                "receiver-field-contract"
            } else if reason.contains("suspend")
                || reason.contains("async")
                || reason.contains("cancel")
                || reason.contains("sync")
            {
                if let Some(f) = func
                    && let Some(susp_loc) = find_reaching_suspension(&f.body, violation.at)
                    && let Some(susp_span) = fmap.and_then(|m| lookup_span(m, susp_loc))
                {
                    rels.push(DiagnosticRelatedLocation {
                        role: DiagnosticRole::SuspensionPoint,
                        span: Some(susp_span),
                        ir: Some(ir_location(function, susp_loc)),
                        message: "async suspension point on path to violation".to_string(),
                    });
                }
                extra_notes.push(
                    "ensure borrows, `sync` blocks, and cleanup paths respect async suspension boundaries"
                        .to_string(),
                );
                "async-contract"
            } else {
                "constraint-violation"
            };
            (
                rule,
                format!("safety contract violation in `{fn_name}`: {reason}"),
                rels,
                None,
            )
        }
        other => (
            "safety-violation",
            format!("safety violation in `{fn_name}`: {other:?}"),
            Vec::new(),
            None,
        ),
    };

    let mut diag = Diagnostic::error(Phase::Analyze, "E-SAFETY-SOLVE", primary_span, message)
        .with_rule(rule)
        .with_reason(rule.replace('-', "_"))
        .with_origin(zil_base::DiagnosticOrigin::RootCause);
    diag.notes.push(format!("rule: {rule}"));
    if let Some(origin) = origin_note {
        diag.notes.push(origin);
    }
    diag.notes.append(&mut extra_notes);
    let any_unlocated = primary_span.is_none() || related.iter().any(|r| r.span.is_none());
    if any_unlocated {
        diag.notes.push(format!(
            "evidence: function={fn_name} ir=fn{}:bb{}:{} violation={violation:?}",
            primary_ir.function,
            violation.at.block.0,
            violation
                .at
                .instruction
                .map_or_else(|| "term".to_string(), |i| i.to_string())
        ));
    }
    diag.related.append(&mut related);
    diag
}

fn find_ast_function<'a>(
    fn_name: &str,
    primary_span: Option<Span>,
    fmap: Option<&FunctionSourceMap>,
    ast_modules: &[(&str, &'a zil_syntax::ast::Module)],
) -> Option<&'a zil_syntax::ast::Function> {
    use zil_syntax::ast::ItemKind;

    let file_hint = primary_span
        .map(|s| s.file)
        .or_else(|| fmap.and_then(|m| m.spans.first().map(|(_, s)| s.file)));
    let short_name = fn_name
        .rsplit("::")
        .next()
        .unwrap_or(fn_name)
        .rsplit('.')
        .next()
        .unwrap_or(fn_name);
    // Strip monomorphization suffixes like `foo$inst0` or `foo<i32>`.
    let base_name = short_name.split(['<', '$']).next().unwrap_or(short_name);

    let mut fallback: Option<&'a zil_syntax::ast::Function> = None;
    let mut inspect_fn =
        |f: &'a zil_syntax::ast::Function| -> Option<&'a zil_syntax::ast::Function> {
            if let Some(fh) = file_hint
                && f.span.file != fh
            {
                return None;
            }
            if let Some(ps) = primary_span
                && f.span.file == ps.file
                && f.span.start <= ps.start
                && ps.end <= f.span.end
            {
                return Some(f);
            }
            if (f.name == fn_name || f.name == short_name || f.name == base_name)
                && fallback.is_none()
            {
                fallback = Some(f);
            }
            None
        };

    for (_, ast_mod) in ast_modules {
        for item in &ast_mod.items {
            match &item.kind {
                ItemKind::Function(f) => {
                    if let Some(hit) = inspect_fn(f) {
                        return Some(hit);
                    }
                }
                ItemKind::Aggregate(a) => {
                    for m in &a.methods {
                        if let ItemKind::Function(f) = &m.kind
                            && let Some(hit) = inspect_fn(f)
                        {
                            return Some(hit);
                        }
                    }
                }
                ItemKind::Impl(imp) => {
                    for m in &imp.members {
                        if let ItemKind::Function(f) = &m.kind
                            && let Some(hit) = inspect_fn(f)
                        {
                            return Some(hit);
                        }
                    }
                }
                ItemKind::Trait(t) => {
                    for m in &t.members {
                        if let ItemKind::Function(f) = &m.kind
                            && let Some(hit) = inspect_fn(f)
                        {
                            return Some(hit);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fallback
}

fn ir_location(function: FnId, at: OpLocation) -> DiagnosticIrLocation {
    DiagnosticIrLocation {
        function: function.0,
        block: Some(at.block.0),
        instruction: at.instruction,
    }
}

fn lookup_span(fmap: &FunctionSourceMap, at: OpLocation) -> Option<Span> {
    if let Some((_, span)) = fmap.spans.iter().find(|(loc, _)| *loc == at) {
        return Some(*span);
    }
    // If terminator span is missing, fall back ONLY to the last instruction in the
    // exact same basic block — never to an unrelated span in another block.
    if at.instruction.is_none() {
        return fmap
            .spans
            .iter()
            .rev()
            .find(|(loc, _)| loc.block == at.block)
            .map(|(_, span)| *span);
    }
    None
}

fn compute_reverse_reachable(body: &Body, target: BlockId) -> BTreeSet<BlockId> {
    let mut preds: BTreeMap<BlockId, Vec<BlockId>> = BTreeMap::new();
    for (bi, blk) in body.blocks.iter().enumerate() {
        let src = BlockId(bi as u32);
        for (_, succ) in blk.terminator.edges() {
            preds.entry(succ).or_default().push(src);
        }
    }
    let mut can_reach = BTreeSet::new();
    let mut queue = VecDeque::new();
    can_reach.insert(target);
    queue.push_back(target);
    while let Some(b) = queue.pop_front() {
        if let Some(ps) = preds.get(&b) {
            for &p in ps {
                if can_reach.insert(p) {
                    queue.push_back(p);
                }
            }
        }
    }
    can_reach
}

fn find_reaching_suspension(body: &Body, to: OpLocation) -> Option<OpLocation> {
    if to.instruction.is_none()
        && let Some(blk) = body.blocks.get(to.block.index())
        && matches!(
            blk.terminator,
            zil_ir::body::Terminator::Call {
                cancel: Some(_),
                ..
            }
        )
    {
        return Some(to);
    }
    find_suspension_between(
        body,
        OpLocation {
            block: BlockId(0),
            instruction: Some(0),
        },
        to,
    )
}

/// Finds a suspension point (`Terminator::Call { cancel: Some(_) }`) that lies on an
/// actual CFG execution path from `from` to `to` (both forward-reachable from `from`
/// AND whose continuation can reach `to`). Returns `None` if suspension points only
/// exist on unrelated/early-return branches.
fn find_suspension_between(body: &Body, from: OpLocation, to: OpLocation) -> Option<OpLocation> {
    let can_reach_to = compute_reverse_reachable(body, to.block);
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();

    if from.instruction.is_some() {
        visited.insert(from.block);
        queue.push_back(from.block);
    } else if let Some(start_blk) = body.blocks.get(from.block.index()) {
        // `from` is already the terminator of `from.block`; only successors execute after it.
        for (_, succ) in start_blk.terminator.edges() {
            if visited.insert(succ) {
                queue.push_back(succ);
            }
        }
    }

    while let Some(b) = queue.pop_front() {
        let Some(blk) = body.blocks.get(b.index()) else {
            continue;
        };
        if let zil_ir::body::Terminator::Call {
            target,
            cancel: Some(cancel_bb),
            ..
        } = blk.terminator
        {
            // A call terminator in `b` executes strictly before `to` iff resuming from it
            // (`target` or `cancel_bb`) can still reach `to.block`.
            let continuation_reaches_to =
                can_reach_to.contains(&target) || can_reach_to.contains(&cancel_bb);
            if continuation_reaches_to {
                return Some(OpLocation {
                    block: b,
                    instruction: None,
                });
            }
        }
        // Do not walk past `to.block` unless a successor can loop back to `to.block`.
        if b == to.block {
            for (_, succ) in blk.terminator.edges() {
                if can_reach_to.contains(&succ) && visited.insert(succ) {
                    queue.push_back(succ);
                }
            }
            continue;
        }
        for (_, succ) in blk.terminator.edges() {
            if can_reach_to.contains(&succ) && visited.insert(succ) {
                queue.push_back(succ);
            }
        }
    }
    None
}

fn find_reaching_init(body: &Body, before: OpLocation, target: &Place) -> Option<OpLocation> {
    let can_reach = compute_reverse_reachable(body, before.block);
    // Prefer an earlier initialization in the same basic block first.
    if let Some(blk) = body.blocks.get(before.block.index()) {
        let limit = before
            .instruction
            .map(|i| i as usize)
            .unwrap_or(blk.instructions.len());
        for (ii, inst) in blk.instructions.iter().enumerate().take(limit).rev() {
            if inst.kind.accesses().iter().any(|acc| {
                matches!(acc.access, PlaceAccess::Init)
                    && acc.place.relation(target) != PlaceRelation::Disjoint
            }) {
                return Some(OpLocation {
                    block: before.block,
                    instruction: Some(ii as u32),
                });
            }
        }
    }
    for (bi, blk) in body.blocks.iter().enumerate() {
        let bid = BlockId(bi as u32);
        if bid == before.block || !can_reach.contains(&bid) {
            continue;
        }
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if inst.kind.accesses().iter().any(|acc| {
                matches!(acc.access, PlaceAccess::Init)
                    && acc.place.relation(target) != PlaceRelation::Disjoint
            }) {
                return Some(OpLocation {
                    block: bid,
                    instruction: Some(ii as u32),
                });
            }
        }
        if blk.terminator.accesses().iter().any(|acc| {
            matches!(acc.access, PlaceAccess::Init)
                && acc.place.relation(target) != PlaceRelation::Disjoint
        }) {
            return Some(OpLocation {
                block: bid,
                instruction: None,
            });
        }
    }
    None
}

fn format_local(local: Local, body: &Body) -> String {
    body.locals
        .get(local.index())
        .and_then(|d| d.name.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| format!("_{}", local.0))
}

fn format_place(place: &Place, body: Option<&Body>, tys: &TyTable) -> String {
    let mut out = match place.root {
        PlaceRoot::Local(l) => body
            .map(|b| format_local(l, b))
            .unwrap_or_else(|| format!("_{}", l.0)),
        PlaceRoot::Capture(idx) => format!("capture#{idx}"),
    };
    for proj in &place.projections {
        match proj {
            Projection::Field(fref) => {
                let name = tys
                    .adt(fref.adt)
                    .variants
                    .get(fref.variant.0 as usize)
                    .and_then(|v| v.fields.get(fref.field.0 as usize))
                    .map(|f| f.name.as_str());
                if let Some(name) = name {
                    out.push('.');
                    out.push_str(name);
                } else {
                    out.push_str(&format!(".field#{}", fref.field.0));
                }
            }
            Projection::TupleField(idx) => out.push_str(&format!(".{idx}")),
            Projection::ErrorArm(ok) => out.push_str(if *ok { ".ok" } else { ".err" }),
            Projection::Index(idx) => {
                let idx_name = body
                    .map(|b| format_local(*idx, b))
                    .unwrap_or_else(|| format!("_{}", idx.0));
                out.push_str(&format!("[{idx_name}]"));
            }
            Projection::ConstIndex(idx) => out.push_str(&format!("[{idx}]")),
            Projection::Deref => out.push_str(".*"),
            Projection::CompactDeref(_) => out.push_str(".*"),
        }
    }
    out
}

fn describe_borrow_origin(body: &Body, loan: OpLocation, tys: &TyTable) -> Option<String> {
    let block = body.blocks.get(loan.block.index())?;
    let idx = loan.instruction? as usize;
    let inst = block.instructions.get(idx)?;
    if let InstructionKind::Assign { value, .. } = &inst.kind {
        match value {
            Rvalue::Ref {
                mutability, place, ..
            }
            | Rvalue::SliceRef {
                mutability, place, ..
            } => {
                let kind = match mutability {
                    Mutability::Shared => "shared",
                    Mutability::Exclusive => "exclusive",
                };
                let p = format_place(place, Some(body), tys);
                return Some(format!("{kind} borrow of `{p}` created here"));
            }
            Rvalue::Reserve { place, .. } => {
                let p = format_place(place, Some(body), tys);
                return Some(format!("exclusive reservation of `{p}` created here"));
            }
            _ => {}
        }
    }
    None
}

fn borrow_holder_local(body: &Body, loan: OpLocation) -> Option<Local> {
    let block = body.blocks.get(loan.block.index())?;
    let idx = loan.instruction? as usize;
    let inst = block.instructions.get(idx)?;
    if let InstructionKind::Assign { dest, .. } = &inst.kind
        && dest.projections.is_empty()
        && let PlaceRoot::Local(local) = dest.root
    {
        return Some(local);
    }
    None
}

fn accesses_local(accesses: &[zil_ir::body::Access<'_>], local: Local) -> bool {
    accesses.iter().any(|acc| {
        matches!(acc.place.root, PlaceRoot::Local(l) if l == local)
            && !matches!(acc.access, PlaceAccess::Init)
    })
}

fn find_later_use_of_local(body: &Body, after: OpLocation, local: Local) -> Option<OpLocation> {
    let start_block = body.blocks.get(after.block.index())?;
    if let Some(after_idx) = after.instruction {
        for (i, inst) in start_block
            .instructions
            .iter()
            .enumerate()
            .skip(after_idx as usize + 1)
        {
            if accesses_local(&inst.kind.accesses(), local) {
                return Some(OpLocation {
                    block: after.block,
                    instruction: Some(i as u32),
                });
            }
        }
        if accesses_local(&start_block.terminator.accesses(), local) {
            return Some(OpLocation {
                block: after.block,
                instruction: None,
            });
        }
    }

    // BFS forward through successor blocks.
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for (_, succ) in start_block.terminator.edges() {
        if visited.insert(succ) {
            queue.push_back(succ);
        }
    }
    while let Some(b) = queue.pop_front() {
        let Some(blk) = body.blocks.get(b.index()) else {
            continue;
        };
        for (i, inst) in blk.instructions.iter().enumerate() {
            if accesses_local(&inst.kind.accesses(), local) {
                return Some(OpLocation {
                    block: b,
                    instruction: Some(i as u32),
                });
            }
        }
        if accesses_local(&blk.terminator.accesses(), local) {
            return Some(OpLocation {
                block: b,
                instruction: None,
            });
        }
        for (_, succ) in blk.terminator.edges() {
            if visited.insert(succ) {
                queue.push_back(succ);
            }
        }
    }
    None
}

fn places_overlap(a: &Place, b: &Place) -> bool {
    a.root == b.root && !matches!(a.relation(b), PlaceRelation::Disjoint)
}

fn is_direct_tracked_place(place: &Place) -> bool {
    !place.projections.iter().any(|p| {
        matches!(
            p,
            Projection::Deref
                | Projection::CompactDeref(_)
                | Projection::Index(_)
                | Projection::ConstIndex(_)
        )
    })
}

fn tracked_prefix(place: &Place) -> Place {
    let len = place
        .projections
        .iter()
        .position(|p| {
            matches!(
                p,
                Projection::Deref
                    | Projection::CompactDeref(_)
                    | Projection::Index(_)
                    | Projection::ConstIndex(_)
            )
        })
        .unwrap_or(place.projections.len());
    place.prefix(len)
}

fn place_covers(writer: &Place, place: &Place) -> bool {
    writer.root == place.root
        && matches!(
            writer.relation(place),
            PlaceRelation::Equal | PlaceRelation::Contains
        )
}

type DeinitState = BTreeMap<(OpLocation, Place), bool>;

fn apply_deinit_accesses(
    state: &mut DeinitState,
    loc: OpLocation,
    accesses: &[zil_ir::body::Access<'_>],
    target: &Place,
) {
    for acc in accesses {
        match acc.access {
            PlaceAccess::Init => {
                if is_direct_tracked_place(&acc.place) {
                    let covers_target = place_covers(&acc.place, target);
                    state.retain(|(_, prev_place), _| {
                        !covers_target && !place_covers(&acc.place, prev_place)
                    });
                }
            }
            PlaceAccess::Move | PlaceAccess::CallClosure(ClosureCallMode::Once) => {
                let p = tracked_prefix(&acc.place);
                if places_overlap(&p, target) {
                    state.insert((loc, p), false);
                }
            }
            PlaceAccess::Drop => {
                let p = tracked_prefix(&acc.place);
                if places_overlap(&p, target) {
                    state.insert((loc, p), true);
                }
            }
            PlaceAccess::Copy
            | PlaceAccess::Borrow(_)
            | PlaceAccess::AddrOf { .. }
            | PlaceAccess::ReplaceInstance
            | PlaceAccess::InspectTag
            | PlaceAccess::InspectLen
            | PlaceAccess::CallClosure(ClosureCallMode::Shared | ClosureCallMode::Mut) => {}
        }
    }
}

fn apply_deinit_instruction(
    state: &mut DeinitState,
    loc: OpLocation,
    kind: &InstructionKind,
    target: &Place,
) {
    match kind {
        InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) => {
            let local_place = Place::local(*l);
            let covers_target = place_covers(&local_place, target);
            state.retain(|(_, prev_place), _| {
                !covers_target && !place_covers(&local_place, prev_place)
            });
        }
        _ => {
            apply_deinit_accesses(state, loc, &kind.accesses(), target);
        }
    }
}

/// Forward reaching-deinit dataflow over `body` returning every `(OpLocation, was_drop)`
/// deinitialization of a place overlapping `target` that reaches `at` along at least
/// one CFG path without being killed by an intervening re-initialization.
fn find_reaching_deinits(body: &Body, at: OpLocation, target: &Place) -> Vec<(OpLocation, bool)> {
    let n = body.blocks.len();
    if n == 0 || at.block.index() >= n {
        return Vec::new();
    }

    let target_tracked = tracked_prefix(target);
    let mut entry: Vec<Option<DeinitState>> = vec![None; n];
    entry[0] = Some(BTreeMap::new());

    let mut worklist = VecDeque::new();
    let mut in_worklist = vec![false; n];
    worklist.push_back(BlockId(0));
    in_worklist[0] = true;

    let max_iters = n.saturating_mul(64).max(4096);
    let mut iters = 0usize;

    while let Some(b) = worklist.pop_front() {
        in_worklist[b.index()] = false;
        iters += 1;
        if iters > max_iters {
            return Vec::new();
        }
        let Some(mut state) = entry[b.index()].clone() else {
            continue;
        };
        let blk = &body.blocks[b.index()];
        for (i, inst) in blk.instructions.iter().enumerate() {
            let loc = OpLocation {
                block: b,
                instruction: Some(i as u32),
            };
            apply_deinit_instruction(&mut state, loc, &inst.kind, &target_tracked);
        }
        let term_loc = OpLocation {
            block: b,
            instruction: None,
        };
        apply_deinit_accesses(
            &mut state,
            term_loc,
            &blk.terminator.accesses(),
            &target_tracked,
        );

        for (edge_kind, succ) in blk.terminator.edges() {
            if succ.index() >= n {
                continue;
            }
            let edge_acc = blk.terminator.edge_accesses(edge_kind);
            let edge_state = if edge_acc.is_empty() {
                state.clone()
            } else {
                let mut s = state.clone();
                apply_deinit_accesses(&mut s, term_loc, &edge_acc, &target_tracked);
                s
            };
            let changed = match &mut entry[succ.index()] {
                None => {
                    entry[succ.index()] = Some(edge_state);
                    true
                }
                Some(old) => {
                    let mut c = false;
                    for (k, v) in edge_state {
                        match old.entry(k) {
                            std::collections::btree_map::Entry::Vacant(e) => {
                                e.insert(v);
                                c = true;
                            }
                            std::collections::btree_map::Entry::Occupied(mut e) => {
                                if *e.get() != v {
                                    *e.get_mut() = v;
                                    c = true;
                                }
                            }
                        }
                    }
                    c
                }
            };
            if changed && !in_worklist[succ.index()] {
                in_worklist[succ.index()] = true;
                worklist.push_back(succ);
            }
        }
    }

    let Some(mut state) = entry[at.block.index()].clone() else {
        return Vec::new();
    };
    let blk = &body.blocks[at.block.index()];
    let limit = at.instruction.map_or(blk.instructions.len(), |i| {
        (i as usize).min(blk.instructions.len())
    });
    for (i, inst) in blk.instructions.iter().enumerate().take(limit) {
        let loc = OpLocation {
            block: at.block,
            instruction: Some(i as u32),
        };
        apply_deinit_instruction(&mut state, loc, &inst.kind, &target_tracked);
    }

    let mut ordered: BTreeMap<(u32, u32), (OpLocation, bool)> = BTreeMap::new();
    for ((loc, _), was_drop) in state {
        let key = (loc.block.0, loc.instruction.unwrap_or(u32::MAX));
        ordered.entry(key).or_insert((loc, was_drop));
    }
    ordered.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlocatable_span_preserves_code_ir_and_raw_evidence() {
        let empty_module = Module::default();
        let empty_smap = SourceMap::default();
        let violation = Violation {
            at: OpLocation {
                block: BlockId(2),
                instruction: Some(3),
            },
            kind: ViolationKind::LoanConflict {
                place: Place::local(Local(1)),
                loan: OpLocation {
                    block: BlockId(0),
                    instruction: Some(1),
                },
            },
        };
        let (cat, diags) = format_solve_errors(
            &[SolveError::Violation {
                function: FnId(0),
                violation,
            }],
            &empty_module,
            &empty_smap,
            &[],
        );
        assert_eq!(cat, ResultCategory::SafeReject);
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(d.code, "E-SAFETY-SOLVE");
        assert!(d.span.is_none());
        assert!(d.notes.iter().any(|n| n == "rule: borrow-conflict"));
        assert!(
            d.notes
                .iter()
                .any(|n| n.starts_with("evidence:") && n.contains("LoanConflict")),
            "unlocatable violation must retain raw evidence note: {:?}",
            d.notes
        );
        assert_eq!(d.related.len(), 1);
        assert_eq!(d.related[0].role, DiagnosticRole::BorrowCreated);
        assert!(d.related[0].span.is_none());
        assert_eq!(
            d.related[0].ir,
            Some(DiagnosticIrLocation {
                function: 0,
                block: Some(0),
                instruction: Some(1),
            })
        );
    }

    #[test]
    fn empty_reaching_deinits_falls_back_to_use_of_uninitialized_without_false_origin() {
        let empty_module = Module::default();
        let empty_smap = SourceMap::default();
        let violation = Violation {
            at: OpLocation {
                block: BlockId(0),
                instruction: Some(0),
            },
            kind: ViolationKind::UseOfUninit {
                place: Place::local(Local(0)),
            },
        };
        let (cat, diags) = format_solve_errors(
            &[SolveError::Violation {
                function: FnId(0),
                violation,
            }],
            &empty_module,
            &empty_smap,
            &[],
        );
        assert_eq!(cat, ResultCategory::SafeReject);
        assert_eq!(diags.len(), 1);
        let d = &diags[0];
        assert_eq!(d.code, "E-SAFETY-SOLVE");
        assert!(d.notes.iter().any(|n| n == "rule: use-of-uninitialized"));
        assert!(d.related.is_empty());
    }
}
