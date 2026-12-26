//! Structured safety diagnostics for borrow conflicts, move-after-use errors,
//! escaping borrows, and multi-error reporting (C4).
//!
//! Translates [`zil_solve::SolveError`] records into structured [`Diagnostic`]s
//! carrying primary source spans, rule names, origins, related locations
//! (`BorrowCreated`, `ConflictingAccess`, `LaterUse`, `Input`), and raw IR
//! evidence fallback whenever source mapping is unavailable.

use std::collections::{BTreeSet, VecDeque};
use zil_base::{
    Diagnostic, DiagnosticIrLocation, DiagnosticRelatedLocation, DiagnosticRole, Phase,
    ResultCategory, Span,
};
use zil_check::{Violation, ViolationKind};
use zil_ir::body::{
    Body, ConstraintError, FnId, FunctionSourceMap, InstructionKind, Local, Module, Mutability,
    OpLocation, Place, PlaceAccess, PlaceRelation, PlaceRoot, Projection, Rvalue, SourceMap,
    TyTable,
};
use zil_solve::SolveError;

/// Formats all solver errors into structured diagnostics, preserving compatible
/// error codes (`E-SAFETY-SOLVE` / `E-RESOURCE-LIMIT`), exact primary spans,
/// rule notes, related locations, and raw fallback evidence.
pub(crate) fn format_solve_errors(
    errors: &[SolveError],
    module: &Module,
    source_map: &SourceMap,
) -> (ResultCategory, Vec<Diagnostic>) {
    if let Some(SolveError::ResourceLimit { function }) = errors
        .iter()
        .find(|e| matches!(e, SolveError::ResourceLimit { .. }))
    {
        return (
            ResultCategory::ResourceLimit,
            vec![Diagnostic::limit(
                Phase::Analyze,
                format!("safety solver exhausted analysis step budget in {function:?}"),
                None,
            )],
        );
    }

    let mut out = Vec::with_capacity(errors.len());
    for err in errors {
        let diag = match err {
            SolveError::Violation {
                function,
                violation,
            } => format_violation(*function, violation, module, source_map),
            SolveError::ResourceLimit { function } => Diagnostic::limit(
                Phase::Analyze,
                format!("safety solver exhausted analysis step budget in {function:?}"),
                None,
            ),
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

pub(crate) fn format_violation(
    function: FnId,
    violation: &Violation,
    module: &Module,
    source_map: &SourceMap,
) -> Diagnostic {
    let func = module.functions.get(function.index());
    let fn_name = func
        .map(|f| f.name.as_str())
        .unwrap_or("<unknown-function>");
    let fmap = source_map.functions.iter().find(|m| m.function == function);
    let primary_span = fmap.and_then(|m| lookup_span(m, violation.at));
    let primary_ir = ir_location(function, violation.at);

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
            if let Some(f) = func
                && let Some(holder) = borrow_holder_local(&f.body, *loan)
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
            let maybe = matches!(violation.kind, ViolationKind::UseOfMaybeUninit { .. });
            let kind_tag = if maybe {
                "UseOfMaybeUninit"
            } else {
                "UseOfUninit"
            };
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            let mut rels = Vec::new();
            let prior = func.and_then(|f| find_prior_deinit(&f.body, violation.at, place));
            let (rule, msg, origin) = if let Some((deinit_loc, was_drop)) = prior {
                let deinit_span = fmap.and_then(|m| lookup_span(m, deinit_loc));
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
                let rule = if was_drop {
                    "use-after-drop"
                } else {
                    "use-after-move"
                };
                let verb = if was_drop { "dropped" } else { "moved" };
                let qualifier = if maybe { "possibly " } else { "" };
                (
                    rule,
                    format!(
                        "use of {qualifier}{verb} value `{place_str}` ({kind_tag}) in `{fn_name}`"
                    ),
                    Some(format!(
                        "origin: place=`{place_str}` prior_{verb}=bb{}:{}",
                        deinit_loc.block.0,
                        deinit_loc
                            .instruction
                            .map_or_else(|| "term".to_string(), |i| i.to_string())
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
        ViolationKind::RegionEscape { region } => (
            "region-escape",
            format!(
                "region escape (RegionEscape) in `{fn_name}`: borrow from region #{region} flows into a disallowed return type"
            ),
            Vec::new(),
            Some(format!("origin: region=#{region}")),
        ),
        ViolationKind::LeakedObligation { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            (
                "leaked-obligation",
                format!(
                    "leaked resource obligation (LeakedObligation) in `{fn_name}`: `{place_str}` must be consumed or dropped before exit"
                ),
                Vec::new(),
                Some(format!("origin: place=`{place_str}`")),
            )
        }
        ViolationKind::OverwriteLive { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            (
                "overwrite-live-obligation",
                format!(
                    "overwrite of live value (OverwriteLive) in `{fn_name}`: `{place_str}` still holds an active cleanup obligation"
                ),
                Vec::new(),
                Some(format!("origin: place=`{place_str}`")),
            )
        }
        ViolationKind::WriteIntoUninitParent { place } => {
            let place_str = format_place(place, func.map(|f| &f.body), &module.tys);
            (
                "write-into-uninit-parent",
                format!(
                    "write into uninitialized aggregate (WriteIntoUninitParent) in `{fn_name}`: `{place_str}`"
                ),
                Vec::new(),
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
        ViolationKind::Constraint(ConstraintError::Operator { reason }) => (
            "constraint-violation",
            format!("safety contract violation in `{fn_name}`: {reason}"),
            Vec::new(),
            None,
        ),
        other => (
            "safety-violation",
            format!("safety violation in `{fn_name}`: {other:?}"),
            Vec::new(),
            None,
        ),
    };

    let mut diag = Diagnostic::error(Phase::Analyze, "E-SAFETY-SOLVE", primary_span, message);
    diag.notes.push(format!("rule: {rule}"));
    if let Some(origin) = origin_note {
        diag.notes.push(origin);
    }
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
    // If terminator span is missing, fall back to last instruction in the same block.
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
    !matches!(a.relation(b), PlaceRelation::Disjoint)
}

/// Finds the nearest prior `Move` or `Drop` of a place overlapping `target`
/// reaching `at`. Returns `(location, was_drop)`.
fn find_prior_deinit(body: &Body, at: OpLocation, target: &Place) -> Option<(OpLocation, bool)> {
    let check_accesses = |accesses: &[zil_ir::body::Access<'_>]| -> Option<bool> {
        for acc in accesses {
            match acc.access {
                PlaceAccess::Move if places_overlap(&acc.place, target) => return Some(false),
                PlaceAccess::Drop if places_overlap(&acc.place, target) => return Some(true),
                _ => {}
            }
        }
        None
    };

    // 1. Scan earlier instructions in the same block in reverse order.
    let blk = body.blocks.get(at.block.index())?;
    let limit = at
        .instruction
        .map_or(blk.instructions.len(), |i| i as usize);
    for i in (0..limit).rev() {
        if let Some(was_drop) = check_accesses(&blk.instructions[i].kind.accesses()) {
            return Some((
                OpLocation {
                    block: at.block,
                    instruction: Some(i as u32),
                },
                was_drop,
            ));
        }
    }

    // 2. BFS backward through predecessor blocks.
    let preds = body.predecessors();
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(ps) = preds.get(at.block.index()) {
        for &(p, _) in ps {
            if visited.insert(p) {
                queue.push_back(p);
            }
        }
    }
    while let Some(b) = queue.pop_front() {
        let Some(pblk) = body.blocks.get(b.index()) else {
            continue;
        };
        if let Some(was_drop) = check_accesses(&pblk.terminator.accesses()) {
            return Some((
                OpLocation {
                    block: b,
                    instruction: None,
                },
                was_drop,
            ));
        }
        for i in (0..pblk.instructions.len()).rev() {
            if let Some(was_drop) = check_accesses(&pblk.instructions[i].kind.accesses()) {
                return Some((
                    OpLocation {
                        block: b,
                        instruction: Some(i as u32),
                    },
                    was_drop,
                ));
            }
        }
        if let Some(ps) = preds.get(b.index()) {
            for &(p, _) in ps {
                if visited.insert(p) {
                    queue.push_back(p);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_ir::body::BlockId;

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
}
