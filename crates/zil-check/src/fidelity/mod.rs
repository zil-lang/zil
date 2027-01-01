//! Source→IR fidelity checker (`spec/semantic-kernel.md`, P0-A / P5).
//!
//! `SourceMap` produced by `zil-typeck` is candidate evidence only. This module
//! re-derives nominal field declarations and field-selection expressions
//! directly from the original parsed AST (`zil_syntax::ast::Module`), verifies
//! complete coverage of every function and every resource operation, checks
//! evaluation ordering, and rejects missing or forged relations.

mod entries;
pub use entries::{
    EntryResolveError, VerifiedEntryCandidate, VerifiedEntryTable, VerifiedFidelity,
    VerifiedWasmEntry, verify_entries_with_fidelity, verify_fidelity_and_entries,
    verify_fidelity_shared, verify_fidelity_shared_with_imports,
};

use std::collections::{HashMap, HashSet};
use zil_ir::body::{
    BlockId, Body, Callee, FieldIdx, FnId, FnRole, InstructionKind, Module, OpLocation, Projection,
    SourceMap, SourceRelation, Terminator,
};
use zil_syntax::ast;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityError {
    pub function: FnId,
    pub reason: &'static str,
}

/// Re-derives nominal field layouts, field-selection expressions, and trait
/// impl method declarations from the original AST and checks that `source_map`
/// faithfully and completely corresponds to `module`.
pub fn check_fidelity(
    module: &Module,
    source_map: &SourceMap,
    sources: &[&ast::Module],
) -> Result<(), FidelityError> {
    let pairs: Vec<(&str, &ast::Module)> = sources.iter().map(|&m| ("", m)).collect();
    check_fidelity_with_modules(module, source_map, &pairs)
}

/// Module-path-aware fidelity check that disambiguates same-named traits across
/// distinct modules (`mod_a.Op` vs `mod_b.Op`).
pub fn check_fidelity_with_modules(
    module: &Module,
    source_map: &SourceMap,
    sources: &[(&str, &ast::Module)],
) -> Result<(), FidelityError> {
    check_fidelity_inner(module, source_map, sources, None)
}

/// Module-path- and resolved-import-aware fidelity check for multi-package
/// programs where an importer's local import path (e.g. `detail` or `base.lib`)
/// maps to a distinct canonical module path (e.g. `a.detail` or `base`).
///
/// `resolved_imports[i]` must be a validated 1-to-1 list of `(alias, target_mod_path)`
/// pairs corresponding to every non-syntax, non-builtin `ItemKind::Import` in
/// `sources[i]`, with each `target_mod_path` present in `sources`.
pub fn check_fidelity_with_imports(
    module: &Module,
    source_map: &SourceMap,
    sources: &[(&str, &ast::Module)],
    resolved_imports: &[&[(&str, &str)]],
) -> Result<(), FidelityError> {
    check_fidelity_inner(module, source_map, sources, Some(resolved_imports))
}

fn check_fidelity_inner(
    module: &Module,
    source_map: &SourceMap,
    sources: &[(&str, &ast::Module)],
    resolved_imports: Option<&[&[(&str, &str)]]>,
) -> Result<(), FidelityError> {
    let module_imports = build_validated_module_imports(sources, resolved_imports)?;
    let ast_only: Vec<&ast::Module> = sources.iter().map(|(_, m)| *m).collect();
    let ast_fields = collect_ast_field_indices(&ast_only);
    let (ast_selects, ast_serial_blocks, ast_labeled_blocks, ast_jump_targets) =
        collect_ast_field_selects(&ast_only);
    let ast_impl_methods = collect_ast_impl_methods(sources, &module_imports);
    let ast_impl_blocks = collect_ast_impl_blocks(sources, &module_imports);
    let ast_trait_defaults = collect_ast_trait_default_methods(sources);
    let ast_adt_index = collect_ast_adt_index(sources);
    let ast_trait_slot_contracts =
        collect_ast_trait_slot_contracts(sources, &module_imports, &ast_adt_index);
    let mut ast_fn_scope_contracts = collect_ast_fn_scope_contracts(
        sources,
        &module_imports,
        &ast_adt_index,
        &ast_trait_slot_contracts,
    );
    ast_fn_scope_contracts.sort_unstable_by_key(|af| af.start);
    let matching_ast_fn_contracts = |decl_start: u32| -> &[AstFnScopeContract] {
        let lo = ast_fn_scope_contracts.partition_point(|af| af.start < decl_start);
        let mut hi = lo;
        while hi < ast_fn_scope_contracts.len() && ast_fn_scope_contracts[hi].start == decl_start {
            hi += 1;
        }
        &ast_fn_scope_contracts[lo..hi]
    };
    let has_module_paths = sources.iter().any(|(p, _)| !p.is_empty());
    let mut seen_fns = vec![false; module.functions.len()];
    let mut seen_oob: Vec<FnId> = Vec::new();
    let mut seen_count = 0usize;
    for fn_map in &source_map.functions {
        let idx = fn_map.function.index();
        let is_dup = if let Some(slot) = seen_fns.get_mut(idx) {
            let prev = *slot;
            if !prev {
                *slot = true;
                seen_count += 1;
            }
            prev
        } else if seen_oob.contains(&fn_map.function) {
            true
        } else {
            seen_oob.push(fn_map.function);
            seen_count += 1;
            false
        };
        if is_dup {
            return Err(FidelityError {
                function: fn_map.function,
                reason: "duplicate function entry in source map",
            });
        }
    }

    let check_one = |fn_map: &zil_ir::body::FunctionSourceMap| -> Result<(), FidelityError> {
        let fn_id = fn_map.function;
        let fail = |reason| FidelityError {
            function: fn_id,
            reason,
        };
        let Some(func) = module.functions.get(fn_id.index()) else {
            return Err(fail("source map references unknown function"));
        };
        if !sources.is_empty()
            && let FnRole::DynSlotImpl {
                dyn_id,
                concrete_ty,
                slot,
            } = func.sig.role
        {
            let Some(dyn_def) = module.tys.get_dyn(dyn_id) else {
                return Err(fail("dyn slot impl references unknown DynId"));
            };
            let Some(slot_def) = dyn_def.slots.get(slot as usize) else {
                return Err(fail("dyn slot impl references out-of-range slot"));
            };
            // Built-in callable dyn vtables (`dyn Fn^`, `dyn Fn~`, `dyn Fn`):
            // verify slot shape and concrete Closure/FnPtr compatibility directly.
            if matches!(dyn_def.name.as_str(), "Fn^" | "Fn~" | "Fn") {
                let expected_recv = match dyn_def.name.as_str() {
                    "Fn^" => Some(zil_ir::body::Mutability::Shared),
                    "Fn~" => Some(zil_ir::body::Mutability::Exclusive),
                    "Fn" => None,
                    _ => unreachable!(),
                };
                if slot != 0
                    || dyn_def.slots.len() != 1
                    || slot_def.name != "call"
                    || slot_def.receiver != expected_recv
                    || slot_def.sync_only
                    || !slot_def.scope_contracts.is_empty()
                {
                    return Err(fail(
                        "builtin callable dyn slot impl has malformed slot contract",
                    ));
                }
                let concrete_ok = match module.tys.get(concrete_ty) {
                    Some(zil_ir::body::TyKind::Closure { def, .. }) => {
                        module.tys.closure(*def).is_some_and(|c| {
                            use zil_ir::body::ClosureKind;
                            matches!(
                                (c.kind, dyn_def.name.as_str()),
                                (ClosureKind::Fn, _)
                                    | (ClosureKind::FnMut, "Fn~" | "Fn")
                                    | (ClosureKind::FnOnce, "Fn")
                            )
                        })
                    }
                    Some(zil_ir::body::TyKind::FnPtr { .. }) => true,
                    _ => false,
                };
                if !concrete_ok {
                    return Err(fail(
                        "builtin callable dyn slot impl concrete target does not satisfy callable mode",
                    ));
                }
                return Ok(());
            }
            let Some(_expected_concrete) = concrete_ty_name(&module.tys, concrete_ty) else {
                return Err(fail(
                    "dyn slot impl concrete target type has no nominal AST identity",
                ));
            };
            let expected_method = slot_def.name.as_str();
            let decl_start = fn_map.declaration.0;
            let fn_file = fn_map.spans.first().map(|(_, sp)| sp.file);
            let impl_matches = |mod_path: &str,
                                imports: &ModuleImportMap<'_>,
                                impl_type_params: &[&str],
                                impl_const_params: &[&str],
                                qualified_trait: &str,
                                trait_path: &[String],
                                trait_ast: &ast::TypeRef,
                                target_ast: &ast::TypeRef|
             -> bool {
                let mut bindings = HashMap::new();
                let mut const_bindings = HashMap::new();
                ast_trait_matches_dyn_def(
                    trait_ast,
                    qualified_trait,
                    trait_path,
                    dyn_def,
                    &module.tys,
                    mod_path,
                    imports,
                    impl_type_params,
                    impl_const_params,
                    has_module_paths,
                    &mut bindings,
                    &mut const_bindings,
                ) && ast_target_matches_ir_ty(
                    target_ast,
                    concrete_ty,
                    &module.tys,
                    mod_path,
                    imports,
                    impl_type_params,
                    impl_const_params,
                    has_module_paths,
                    &mut bindings,
                    &mut const_bindings,
                    0,
                )
            };
            let matched_span = if let Some(ast_m) = ast_impl_methods.iter().find(|m| {
                m.start == decl_start
                    && fn_file.is_none_or(|f| f == m.file)
                    && m.method_name == expected_method
                    && impl_matches(
                        m.mod_path,
                        &m.imports,
                        &m.impl_type_params,
                        &m.impl_const_params,
                        &m.qualified_trait,
                        m.trait_path,
                        m.trait_ast,
                        m.target_ast,
                    )
            }) {
                Some((ast_m.file, ast_m.start, ast_m.end))
            } else {
                // Default trait method (`spec/traits.md §5`): valid iff an AST `impl Trait<TArgs> for Concrete<Args>`
                // with exact module-qualified `(Trait<TArgs>, Concrete<Args>)` identity exists without overriding
                // `expected_method` and `decl_start` matches the exact trait's default body.
                let matching_blocks: Vec<&AstTraitImplBlock<'_>> = ast_impl_blocks
                    .iter()
                    .filter(|b| {
                        impl_matches(
                            b.mod_path,
                            &b.imports,
                            &b.impl_type_params,
                            &b.impl_const_params,
                            &b.qualified_trait,
                            b.trait_path,
                            b.trait_ast,
                            b.target_ast,
                        )
                    })
                    .collect();
                let has_inheriting_impl = !matching_blocks.is_empty()
                    && matching_blocks
                        .iter()
                        .all(|b| !b.overridden_methods.contains(&expected_method));
                let tail = dyn_def.name.rsplit('.').next().unwrap_or(&dyn_def.name);
                if has_inheriting_impl {
                    ast_trait_defaults
                        .iter()
                        .find(|d| {
                            d.start == decl_start
                                && fn_file.is_none_or(|f| f == d.file)
                                && d.method_name == expected_method
                                && (d.qualified_trait == dyn_def.name
                                    || (!has_module_paths && d.bare_trait == tail))
                        })
                        .map(|d| (d.file, d.start, d.end))
                } else {
                    None
                }
            };
            let Some((ast_file, ast_start, ast_end)) = matched_span else {
                return Err(fail(
                    "dyn slot impl function does not originate from matching AST impl Trait for Concrete method",
                ));
            };
            // Verify DynSlotSig.sync_only and DynSlotSig.scope_contracts match the exact
            // module-qualified AST trait declaration's `with` contract so forged wire modules
            // cannot flip a resumable trait slot into `sync_only: true` or strip `with @a^`.
            let exact_matches: Vec<(bool, &[zil_ir::body::ScopeAccessContract])> =
                ast_trait_slot_contracts
                    .iter()
                    .filter(|(qual, _, m_name, _, _)| {
                        qual == &dyn_def.name && *m_name == expected_method
                    })
                    .map(|(_, _, _, s, sc)| (*s, sc.as_slice()))
                    .collect();
            let resolved_ast_contract = if exact_matches.len() == 1 {
                Some(exact_matches[0])
            } else if exact_matches.len() > 1 {
                if exact_matches.iter().all(|&c| c == exact_matches[0]) {
                    Some(exact_matches[0])
                } else {
                    return Err(fail(
                        "ambiguous duplicate AST trait declarations with conflicting `with` contracts",
                    ));
                }
            } else if !has_module_paths {
                let tail = dyn_def.name.rsplit('.').next().unwrap_or(&dyn_def.name);
                let bare_matches: Vec<(bool, &[zil_ir::body::ScopeAccessContract])> =
                    ast_trait_slot_contracts
                        .iter()
                        .filter(|(_, bare, m_name, _, _)| {
                            *bare == tail && *m_name == expected_method
                        })
                        .map(|(_, _, _, s, sc)| (*s, sc.as_slice()))
                        .collect();
                if bare_matches.is_empty() {
                    None
                } else if bare_matches.iter().all(|&c| c == bare_matches[0]) {
                    Some(bare_matches[0])
                } else {
                    return Err(fail(
                        "ambiguous AST trait declarations across modules without module paths",
                    ));
                }
            } else {
                return Err(fail(
                    "dyn slot trait has no matching module-qualified AST trait declaration",
                ));
            };
            if let Some((ast_sync, ast_scope_contracts)) = resolved_ast_contract {
                if slot_def.sync_only != ast_sync {
                    return Err(fail(
                        "dyn slot `sync_only` flag disagrees with AST trait method `with sync` contract",
                    ));
                }
                if !scope_contracts_match(
                    &slot_def.scope_contracts,
                    ast_scope_contracts,
                    has_module_paths,
                ) {
                    return Err(fail(
                        "dyn slot `scope_contracts` disagrees with AST trait method `with @...` contract",
                    ));
                }
            }
            // Prevent SourceMap.declaration spoofing: every non-empty instruction/terminator
            // span of the DynSlotImpl function must lie within the AST method's source range.
            for (_, sp) in &fn_map.spans {
                if sp.end > sp.start {
                    let s = u32::try_from(sp.start).unwrap_or(u32::MAX);
                    let e = u32::try_from(sp.end).unwrap_or(u32::MAX);
                    if sp.file != ast_file || s < ast_start || e > ast_end {
                        return Err(fail(
                            "dyn slot impl spans lie outside the claimed AST trait impl method",
                        ));
                    }
                }
            }
        } else if !sources.is_empty()
            && matches!(func.sig.role, FnRole::Normal | FnRole::Drop(_))
            && func.body.closure.is_none()
            && !func.name.contains("$dyn_callable_thunk")
            && !func.name.contains("::$")
        {
            // Independently verify ordinary/Drop function `with @...` scope contracts
            // (`StateContractClause::ScopeAccess`) against the original AST declaration
            // so forged Raw/Wire modules cannot strip or weaken field-level contracts.
            let decl_start = fn_map.declaration.0;
            let fn_file = fn_map.spans.first().map(|(_, sp)| sp.file);
            let mut matching_iter = matching_ast_fn_contracts(decl_start)
                .iter()
                .filter(|af| fn_file.is_none_or(|f| f == af.file));
            if let Some(af) = matching_iter.next()
                && matching_iter.all(|other| other.scope_contracts == af.scope_contracts)
            {
                let has_ir_scope_contract = func
                    .sig
                    .state_contracts
                    .iter()
                    .any(|c| matches!(c, zil_ir::body::StateContractClause::ScopeAccess(_)));
                if has_ir_scope_contract || !af.scope_contracts.is_empty() {
                    let ir_scope_contracts: Vec<zil_ir::body::ScopeAccessContract> = func
                        .sig
                        .state_contracts
                        .iter()
                        .filter_map(|c| {
                            if let zil_ir::body::StateContractClause::ScopeAccess(sc) = c {
                                Some((**sc).clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !scope_contracts_match(
                        &ir_scope_contracts,
                        &af.scope_contracts,
                        has_module_paths,
                    ) {
                        return Err(fail(
                            "function `StateContractClause::ScopeAccess` disagrees with AST `with @...` contract",
                        ));
                    }
                }
            }
        }
        let body = &func.body;

        for (at, _) in &fn_map.spans {
            if !valid_op_location(body, *at) {
                return Err(fail("source map span references invalid op location"));
            }
        }
        let span_by_loc_cell: std::cell::OnceCell<HashMap<OpLocation, zil_base::Span>> =
            std::cell::OnceCell::new();
        let span_for_loc = |at: &OpLocation| -> Option<zil_base::Span> {
            let map = span_by_loc_cell.get_or_init(|| {
                let mut m = HashMap::with_capacity(fn_map.spans.len());
                for (loc, sp) in &fn_map.spans {
                    m.insert(*loc, *sp);
                }
                m
            });
            map.get(at).copied()
        };

        let mut eval_order: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
        let mut claimed_resource_ops: HashSet<OpLocation> = HashSet::new();
        for rel in &fn_map.relations {
            match rel {
                SourceRelation::Binding { local, .. } => {
                    if local.index() >= body.locals.len() {
                        return Err(fail("binding relation references unknown local"));
                    }
                }
                SourceRelation::FieldSelect { node, field, at } => {
                    if !op_projects_field(body, *at, *field) {
                        return Err(fail(
                            "field select relation does not match IR operation place",
                        ));
                    }
                    let Some(adt) = module.tys.get_adt(field.adt) else {
                        return Err(fail("field select references unknown ADT"));
                    };
                    let Some(fdef) = adt.field(field.variant, field.field) else {
                        return Err(fail("field select references out-of-range field"));
                    };
                    // 1. Cross-check field ordinal against original AST declaration.
                    let bare_name = adt.name.rsplit('.').next().unwrap_or(&adt.name);
                    if let Some(expected_idx) = ast_fields
                        .get(&(adt.name.as_str(), fdef.name.as_str()))
                        .or_else(|| ast_fields.get(&(bare_name, fdef.name.as_str())))
                        && *expected_idx != field.field
                    {
                        return Err(fail(
                            "field ordinal disagrees with original AST declaration",
                        ));
                    }
                    // 2. Cross-check source expression field name against IR field name.
                    // Enum variant payload fields (matched via pattern destructuring) and
                    // compiler-inserted partial-move Drop instructions do not correspond to
                    // `base.field` syntax.
                    let is_drop = at
                        .instruction
                        .and_then(|i| body.block(at.block)?.instructions.get(i as usize))
                        .is_some_and(|inst| {
                            matches!(
                                inst.kind,
                                InstructionKind::Drop { .. } | InstructionKind::Abandon { .. }
                            )
                        });
                    if adt.kind != zil_ir::body::AdtKind::Enum
                        && !is_drop
                        && fdef.name != "__scope_arena"
                        && let Some(sp) = span_for_loc(at)
                        && let Some(file_selects) = ast_selects.get(&sp.file)
                    {
                        let mut found_any = false;
                        let mut matched = false;
                        let sp_start = u32::try_from(sp.start).unwrap_or(u32::MAX);
                        let sp_end = u32::try_from(sp.end).unwrap_or(u32::MAX);
                        for &(sel_start, sel_end, name) in file_selects {
                            let in_span = sel_start == node.0
                                || (sp_end > sp_start
                                    && sel_start >= sp_start
                                    && sel_end <= sp_end);
                            if in_span {
                                found_any = true;
                                if name == fdef.name.as_str()
                                    || (adt.name == "AllocError"
                                        && fdef.name == "value"
                                        && name == "into_inner")
                                {
                                    matched = true;
                                    break;
                                }
                            }
                        }
                        if found_any && !matched {
                            return Err(fail(
                                "field name disagrees with original AST field selection",
                            ));
                        }
                    }
                }
                SourceRelation::Evaluation { node, ordinal, at } => {
                    if !valid_op_location(body, *at) {
                        return Err(fail("evaluation relation references invalid op location"));
                    }
                    let inst_pos = at.instruction.unwrap_or(u32::MAX);
                    let key = (node.0, at.block.0);
                    if let Some(&(prev_ord, prev_pos)) = eval_order.get(&key)
                        && *ordinal > prev_ord
                        && inst_pos < prev_pos
                    {
                        return Err(fail("evaluation order violates source order"));
                    }
                    eval_order.insert(key, (*ordinal, inst_pos));
                }
                SourceRelation::ResourceOp { at, .. } => {
                    if !op_is_resource_op(body, *at) {
                        return Err(fail("resource op relation does not match a resource IR op"));
                    }
                    claimed_resource_ops.insert(*at);
                }
            }
        }

        // Completeness: every Drop and Intrinsic call in the IR must be accounted
        // for in SourceMap::ResourceOp so producers cannot silently omit them.
        // Also verify that every IR serial scope executor op (`SerialEnter`,
        // `SerialExit`, `IntrinsicOp::SerialExecNew`) falls within a genuine
        // AST `serial @scope { ... }` expression span AND that `SerialEnter.scope`
        // matches the exact target domain declared by that AST `serial @scope`.
        let enclosing_ast_serial = |loc: OpLocation| -> Option<(zil_base::FileId, u32, u32, &str)> {
            let sp = span_for_loc(&loc)?;
            let ranges = ast_serial_blocks.get(&sp.file)?;
            let (Ok(s), Ok(e)) = (u32::try_from(sp.start), u32::try_from(sp.end)) else {
                return None;
            };
            ranges
                .iter()
                .filter(|(sb_start, sb_end, _)| s >= *sb_start && e <= *sb_end)
                .min_by_key(|(sb_start, sb_end, _)| sb_end - sb_start)
                .map(|(sb_start, sb_end, name)| (sp.file, *sb_start, *sb_end, name.as_str()))
        };
        let lookup_fn_ast_lifetimes = || -> Option<&[String]> {
            let decl_start = fn_map.declaration.0;
            let fn_file = fn_map.spans.first().map(|(_, sp)| sp.file);
            let mut matched = matching_ast_fn_contracts(decl_start)
                .iter()
                .filter(|af| fn_file.is_none_or(|f| f == af.file));
            matched.next().and_then(|first| {
                matched
                    .all(|other| other.lifetimes == first.lifetimes)
                    .then_some(first.lifetimes.as_slice())
            })
        };
        let scope_ptr_alias_matches = |expected_scope: &str,
                                       scope_local: zil_ir::body::Local|
         -> bool {
            // Allow `let h = State { ... }@a; serial @h { ... }` ONLY when `expected_scope`
            // names an actual `ScopePtr` local in `body` whose placement/region matches `scope_local`.
            let Some((h_idx, h_decl)) = body
                .locals
                .iter()
                .enumerate()
                .find(|(_, d)| d.name.as_deref() == Some(expected_scope))
            else {
                return false;
            };
            let Some(zil_ir::body::TyKind::ScopePtr { region, .. }) = module.tys.get(h_decl.ty)
            else {
                return false;
            };
            // Case 1: `scope_local` is a hidden param arena `&mut ScopeArena` with matching `Region::Param(r)`.
            if let Some(s_decl) = body.locals.get(scope_local.index())
                && let Some(zil_ir::body::TyKind::Ref {
                    region: zil_ir::body::Region::Param(sr),
                    ..
                }) = module.tys.get(s_decl.ty)
                && *region == zil_ir::body::Region::Param(*sr)
            {
                return true;
            }
            // Case 2: `h_local` is assigned from `ScopePlace`/`ScopeTryPlace` taking a ref rooted at `scope_local`.
            let h_local = zil_ir::body::Local::from_index(h_idx);
            let mut arena_refs: HashSet<zil_ir::body::Local> = HashSet::new();
            arena_refs.insert(scope_local);
            for b in &body.blocks {
                for ins in &b.instructions {
                    if let InstructionKind::Assign {
                        dest,
                        value: zil_ir::body::Rvalue::Ref { place, .. },
                    } = &ins.kind
                        && let Some(dl) = dest.as_local()
                        && matches!(place.root, zil_ir::body::PlaceRoot::Local(rl) if rl == scope_local)
                    {
                        arena_refs.insert(dl);
                    }
                }
            }
            body.blocks.iter().any(|b| {
                matches!(
                    &b.terminator,
                    Terminator::Call {
                        callee: Callee::Intrinsic(
                            zil_ir::body::IntrinsicOp::ScopePlace { .. }
                                | zil_ir::body::IntrinsicOp::ScopeTryPlace { .. }
                        ),
                        args,
                        dest,
                        ..
                    } if dest.as_local() == Some(h_local)
                        && args.first().is_some_and(|a0| matches!(
                            a0,
                            zil_ir::body::Operand::Copy(p) | zil_ir::body::Operand::Move(p)
                                if p.as_local().is_some_and(|l| arena_refs.contains(&l))
                        ))
                )
            })
        };
        let verify_serial_enter_domain = |scope_local: zil_ir::body::Local,
                                          sb_file: zil_base::FileId,
                                          sb_start: u32,
                                          sb_end: u32,
                                          expected_scope: &str|
         -> bool {
            let Some(decl) = body.locals.get(scope_local.index()) else {
                return false;
            };
            match module.tys.get(decl.ty) {
                // Case 1: local `ScopeArena` created by `ScopeArenaNew` for a labeled block/merge.
                Some(zil_ir::body::TyKind::Opaque(zil_ir::body::OpaqueTy::ScopeArena {
                    ..
                })) => {
                    let mut arena_new_locs = Vec::new();
                    for (abi, ablk) in body.blocks.iter().enumerate() {
                        if let Terminator::Call {
                            callee:
                                Callee::Intrinsic(zil_ir::body::IntrinsicOp::ScopeArenaNew { .. }),
                            dest,
                            ..
                        } = &ablk.terminator
                            && dest.as_local() == Some(scope_local)
                        {
                            arena_new_locs.push(OpLocation {
                                block: BlockId::from_index(abi),
                                instruction: None,
                            });
                        }
                    }
                    if arena_new_locs.len() != 1 {
                        return false;
                    }
                    if let Some(lname) = decl.name.as_deref()
                        && let Some(lbl) = lname.strip_prefix("__scope_arena_local_")
                        && lbl != expected_scope
                    {
                        return scope_ptr_alias_matches(expected_scope, scope_local);
                    }
                    let Some(arena_sp) = span_for_loc(&arena_new_locs[0]) else {
                        return false;
                    };
                    let (Ok(as_start), Ok(as_end)) =
                        (u32::try_from(arena_sp.start), u32::try_from(arena_sp.end))
                    else {
                        return false;
                    };
                    let labeled_match = arena_sp.file == sb_file
                        && ast_labeled_blocks.get(&arena_sp.file).is_some_and(|lbs| {
                            lbs.iter().any(|&(lb_s, lb_e, lbl)| {
                                lbl == expected_scope
                                    && as_start == lb_s
                                    && as_end == lb_e
                                    && sb_start >= lb_s
                                    && sb_end <= lb_e
                            })
                        });
                    labeled_match || scope_ptr_alias_matches(expected_scope, scope_local)
                }
                // Case 2: hidden scope-arena parameter `&mut ScopeArena` for `<@w>`.
                Some(zil_ir::body::TyKind::Ref {
                    region: zil_ir::body::Region::Param(r_idx),
                    pointee,
                    ..
                }) if matches!(
                    module.tys.get(*pointee),
                    Some(zil_ir::body::TyKind::Opaque(
                        zil_ir::body::OpaqueTy::ScopeArena { .. }
                    ))
                ) =>
                {
                    if scope_local.index() >= body.param_count as usize {
                        return false;
                    }
                    if let Some(lname) = decl.name.as_deref()
                        && let Some(num_str) = lname.strip_prefix("__scope_arena_")
                        && num_str.parse::<u32>().ok() != Some(*r_idx)
                    {
                        return false;
                    }
                    if let Some(lifetimes) = lookup_fn_ast_lifetimes() {
                        if lifetimes.get(*r_idx as usize).map(String::as_str)
                            == Some(expected_scope)
                        {
                            return true;
                        }
                        return scope_ptr_alias_matches(expected_scope, scope_local);
                    }
                    true
                }
                // Case 3: `struct @S` local or `&S` / `&mut S` (e.g. `serial @window`, `serial @self`).
                Some(zil_ir::body::TyKind::Adt { adt, .. })
                    if module
                        .tys
                        .get_adt(*adt)
                        .is_some_and(|d| d.scope_addr.is_some()) =>
                {
                    decl.name.as_deref() == Some(expected_scope)
                        || scope_ptr_alias_matches(expected_scope, scope_local)
                }
                Some(zil_ir::body::TyKind::Ref { pointee, .. })
                    if matches!(
                        module.tys.get(*pointee),
                        Some(zil_ir::body::TyKind::Adt { adt, .. })
                            if module
                                .tys
                                .get_adt(*adt)
                                .is_some_and(|d| d.scope_addr.is_some())
                    ) =>
                {
                    decl.name.as_deref() == Some(expected_scope)
                        || scope_ptr_alias_matches(expected_scope, scope_local)
                }
                Some(
                    zil_ir::body::TyKind::Unit
                    | zil_ir::body::TyKind::Bool
                    | zil_ir::body::TyKind::Never
                    | zil_ir::body::TyKind::Int(_)
                    | zil_ir::body::TyKind::Float(_)
                    | zil_ir::body::TyKind::Tuple(_)
                    | zil_ir::body::TyKind::Array { .. }
                    | zil_ir::body::TyKind::Slice(_)
                    | zil_ir::body::TyKind::Ref { .. }
                    | zil_ir::body::TyKind::ScopePtr { .. }
                    | zil_ir::body::TyKind::RawPtr { .. }
                    | zil_ir::body::TyKind::Adt { .. }
                    | zil_ir::body::TyKind::ErrorUnion { .. }
                    | zil_ir::body::TyKind::FnPtr { .. }
                    | zil_ir::body::TyKind::Closure { .. }
                    | zil_ir::body::TyKind::Dyn { .. }
                    | zil_ir::body::TyKind::BoxDyn { .. }
                    | zil_ir::body::TyKind::Opaque(_)
                    | zil_ir::body::TyKind::Param(_),
                )
                | None => false,
            }
        };
        for (bi, block) in body.blocks.iter().enumerate() {
            let block_id = BlockId::from_index(bi);
            for (ii, inst) in block.instructions.iter().enumerate() {
                let loc = OpLocation {
                    block: block_id,
                    instruction: Some(ii as u32),
                };
                if matches!(
                    inst.kind,
                    InstructionKind::Drop { .. } | InstructionKind::Abandon { .. }
                ) && !claimed_resource_ops.contains(&loc)
                {
                    return Err(fail("missing ResourceOp relation for IR Drop instruction"));
                }
                if !sources.is_empty() {
                    match inst.kind {
                        InstructionKind::SerialEnter { scope, .. } => {
                            let Some((sb_file, sb_start, sb_end, expected_scope)) =
                                enclosing_ast_serial(loc)
                            else {
                                return Err(fail(
                                    "IR SerialEnter/SerialExit does not correspond to any AST `serial @scope { ... }` block",
                                ));
                            };
                            if !verify_serial_enter_domain(
                                scope,
                                sb_file,
                                sb_start,
                                sb_end,
                                expected_scope,
                            ) {
                                return Err(fail(
                                    "IR SerialEnter scope local does not match AST `serial @scope` target domain",
                                ));
                            }
                        }
                        InstructionKind::SerialExit { .. } => {
                            if enclosing_ast_serial(loc).is_none() {
                                return Err(fail(
                                    "IR SerialEnter/SerialExit does not correspond to any AST `serial @scope { ... }` block",
                                ));
                            }
                        }
                        InstructionKind::Assign { .. }
                        | InstructionKind::Drop { .. }
                        | InstructionKind::Abandon { .. }
                        | InstructionKind::Replace { .. }
                        | InstructionKind::Swap { .. }
                        | InstructionKind::StorageLive(_)
                        | InstructionKind::StorageDead(_)
                        | InstructionKind::ScopeEnter(_)
                        | InstructionKind::ScopeExit { .. }
                        | InstructionKind::UnsafeEnter
                        | InstructionKind::UnsafeExit
                        | InstructionKind::SyncEnter
                        | InstructionKind::SyncExit
                        | InstructionKind::RegisterDefer { .. } => {}
                    }
                }
            }
            if let Terminator::Call {
                callee: Callee::Intrinsic(op),
                ..
            } = block.terminator
            {
                let loc = OpLocation {
                    block: block_id,
                    instruction: None,
                };
                if !claimed_resource_ops.contains(&loc) {
                    return Err(fail("missing ResourceOp relation for IR Intrinsic call"));
                }
                if !sources.is_empty()
                    && op == zil_ir::body::IntrinsicOp::SerialExecNew
                    && enclosing_ast_serial(loc).is_none()
                {
                    return Err(fail(
                        "IR SerialExecNew does not correspond to any AST `serial @scope { ... }` block",
                    ));
                }
            }
        }
        if !sources.is_empty()
            && !ast_jump_targets.is_empty()
            && !body.blocks.is_empty()
            && body.blocks.iter().any(|blk| {
                matches!(blk.terminator, Terminator::Goto { .. })
                    && u32::try_from(blk.terminator_span.start)
                        .ok()
                        .zip(u32::try_from(blk.terminator_span.end).ok())
                        .is_some_and(|(s, e)| {
                            ast_jump_targets.contains_key(&(blk.terminator_span.file, s, e))
                        })
            })
        {
            let nblocks = body.blocks.len();
            let mut reachable = vec![false; nblocks];
            let mut work = vec![BlockId::from_index(0)];
            reachable[0] = true;
            while let Some(bid) = work.pop() {
                if let Some(blk) = body.blocks.get(bid.index()) {
                    for (_, succ) in blk.terminator.edges() {
                        if let Some(slot) = reachable.get_mut(succ.index())
                            && !*slot
                        {
                            *slot = true;
                            work.push(succ);
                        }
                    }
                }
            }
            let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nblocks];
            for (bi, blk) in body.blocks.iter().enumerate() {
                if !reachable[bi] {
                    continue;
                }
                for (_, succ) in blk.terminator.edges() {
                    let si = succ.index();
                    if si < nblocks && reachable[si] {
                        preds[si].push(bi);
                    }
                }
            }
            // Compute exact dominator bitsets over reachable blocks.
            let words = nblocks.div_ceil(64).max(1);
            let mut all_reach = vec![0u64; words];
            for (bi, &is_r) in reachable.iter().enumerate() {
                if is_r {
                    all_reach[bi / 64] |= 1u64 << (bi % 64);
                }
            }
            let mut dom: Vec<Vec<u64>> = vec![vec![0u64; words]; nblocks];
            dom[0][0] = 1u64;
            for bi in 1..nblocks {
                if reachable[bi] {
                    dom[bi].clone_from(&all_reach);
                }
            }
            let mut changed = true;
            while changed {
                changed = false;
                for bi in 1..nblocks {
                    if !reachable[bi] || preds[bi].is_empty() {
                        continue;
                    }
                    let mut next = dom[preds[bi][0]].clone();
                    for &p in &preds[bi][1..] {
                        for (w, &pw) in next.iter_mut().zip(&dom[p]) {
                            *w &= pw;
                        }
                    }
                    next[bi / 64] |= 1u64 << (bi % 64);
                    if next != dom[bi] {
                        dom[bi] = next;
                        changed = true;
                    }
                }
            }
            let dominates = |a: usize, b: usize| -> bool {
                a < nblocks && b < nblocks && (dom[b][a / 64] & (1u64 << (a % 64))) != 0
            };
            let body_has_span_in = |file: zil_base::FileId, ss: u32, se: u32| -> bool {
                body.blocks.iter().any(|blk| {
                    blk.instructions.iter().any(|ins| {
                        ins.span.file == file
                            && u32::try_from(ins.span.start).is_ok_and(|s| s >= ss)
                            && u32::try_from(ins.span.end).is_ok_and(|e| e <= se)
                    }) || (!matches!(blk.terminator, Terminator::Unreachable)
                        && blk.terminator_span.file == file
                        && u32::try_from(blk.terminator_span.start).is_ok_and(|s| s >= ss)
                        && u32::try_from(blk.terminator_span.end).is_ok_and(|e| e <= se))
                })
            };

            for (bi, block) in body.blocks.iter().enumerate() {
                if !reachable[bi] {
                    continue;
                }
                let Terminator::Goto { target } = block.terminator else {
                    continue;
                };
                let sp = block.terminator_span;
                let (Ok(sp_s), Ok(sp_e)) = (u32::try_from(sp.start), u32::try_from(sp.end)) else {
                    continue;
                };
                let Some(jt) = ast_jump_targets.get(&(sp.file, sp_s, sp_e)) else {
                    continue;
                };

                if jt.is_continue {
                    // Follow only non-dominating unwind blocks belonging to this jump (`blk_span == sp`).
                    // Reaching a block that dominates `bi` (including `bi` itself in `loop { continue; }`)
                    // is a valid loop back-edge; revisiting a non-dominating unwind block is a cleanup cycle.
                    let mut cur = target.index();
                    let mut visited_unwind: HashSet<usize> = HashSet::new();
                    let land_idx = loop {
                        let Some(blk) = body.blocks.get(cur) else {
                            return Err(fail("IR break/continue targets invalid basic block"));
                        };
                        if dominates(cur, bi) {
                            break Some(cur);
                        }
                        if blk.instructions.is_empty()
                            && matches!(blk.terminator, Terminator::Unreachable)
                        {
                            break None;
                        }
                        let blk_span = blk
                            .instructions
                            .first()
                            .map(|ins| ins.span)
                            .unwrap_or(blk.terminator_span);
                        if blk_span == sp {
                            if !visited_unwind.insert(cur) {
                                return Err(fail(
                                    "IR break/continue target cycles within jump unwind",
                                ));
                            }
                            match blk.terminator {
                                Terminator::Goto { target: next }
                                | Terminator::Call { target: next, .. } => {
                                    cur = next.index();
                                    continue;
                                }
                                Terminator::Switch { .. }
                                | Terminator::Return { .. }
                                | Terminator::Assert { .. }
                                | Terminator::Unreachable
                                | Terminator::Trap(_) => break None,
                            }
                        }
                        break Some(cur);
                    };
                    let Some(h) = land_idx else {
                        continue;
                    };
                    if !dominates(h, bi) {
                        return Err(fail("IR continue target is not a dominating loop header"));
                    }
                    let has_matching_entry = preds[h].iter().any(|&p| {
                        !dominates(h, p)
                            && body.blocks.get(p).is_some_and(|pb| {
                                pb.terminator_span.file == sp.file
                                    && pb.terminator_span.start == jt.target_start as usize
                                    && pb.terminator_span.end == jt.target_end as usize
                            })
                    });
                    if !has_matching_entry {
                        return Err(fail(
                            "IR continue target does not match entry header of AST target loop",
                        ));
                    }
                } else {
                    let mut cur = target.index();
                    let mut visited_unwind: HashSet<usize> = HashSet::new();
                    let land = loop {
                        let Some(blk) = body.blocks.get(cur) else {
                            return Err(fail("IR break/continue targets invalid basic block"));
                        };
                        if blk.instructions.is_empty()
                            && matches!(blk.terminator, Terminator::Unreachable)
                        {
                            break None;
                        }
                        let blk_span = blk
                            .instructions
                            .first()
                            .map(|ins| ins.span)
                            .unwrap_or(blk.terminator_span);
                        if blk_span == sp {
                            if !visited_unwind.insert(cur) {
                                return Err(fail(
                                    "IR break/continue target cycles within jump unwind",
                                ));
                            }
                            match blk.terminator {
                                Terminator::Goto { target: next }
                                | Terminator::Call { target: next, .. } => {
                                    cur = next.index();
                                    continue;
                                }
                                Terminator::Switch { .. }
                                | Terminator::Return { .. }
                                | Terminator::Assert { .. }
                                | Terminator::Unreachable
                                | Terminator::Trap(_) => break None,
                            }
                        }
                        break Some((cur, blk_span));
                    };
                    let Some((land_idx, land_span)) = land else {
                        continue;
                    };
                    if dominates(land_idx, bi) {
                        return Err(fail("IR break target dominates break site"));
                    }
                    if land_span.file != sp.file {
                        continue;
                    }
                    let (Ok(ls), Ok(le)) =
                        (u32::try_from(land_span.start), u32::try_from(land_span.end))
                    else {
                        continue;
                    };
                    if ls > jt.target_start && le < jt.target_end {
                        return Err(fail(
                            "IR break target stays strictly inside AST target body",
                        ));
                    }
                    if let (Some(es), Some(ee)) = (jt.enclosing_start, jt.enclosing_end)
                        && (ls < es || le > ee)
                    {
                        return Err(fail(
                            "IR break target escapes enclosing AST loop or labeled block",
                        ));
                    }
                    for &(ss, se) in &jt.following_siblings {
                        if se <= ls && body_has_span_in(sp.file, ss, se) {
                            return Err(fail(
                                "IR break target skips following statement in enclosing block",
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    };

    let n = source_map.functions.len();
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(n.max(1));
    run_parallel_fidelity(n, workers, |i| check_one(&source_map.functions[i]))?;

    // Completeness: every function in the module must have a SourceMap entry.
    if seen_count != module.functions.len() {
        return Err(FidelityError {
            function: FnId(0),
            reason: "source map does not cover all functions in module",
        });
    }

    Ok(())
}

fn run_parallel_fidelity<F>(n: usize, workers: usize, check_idx: F) -> Result<(), FidelityError>
where
    F: Fn(usize) -> Result<(), FidelityError> + Sync,
{
    if workers <= 1 || n < 16 {
        for i in 0..n {
            check_idx(i)?;
        }
        return Ok(());
    }

    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct AbortOnUnwind<'a> {
        flag: &'a AtomicBool,
        armed: bool,
    }

    impl Drop for AbortOnUnwind<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.flag.store(true, Ordering::Relaxed);
            }
        }
    }

    const CHUNK: usize = 16;
    let next_idx = AtomicUsize::new(0);
    let any_failed = AtomicBool::new(false);
    let run_worker = || -> (usize, Option<(usize, FidelityError)>) {
        let mut guard = AbortOnUnwind {
            flag: &any_failed,
            armed: true,
        };
        let mut local_checked = 0usize;
        let mut first_err: Option<(usize, FidelityError)> = None;
        loop {
            if any_failed.load(Ordering::Relaxed) {
                break;
            }
            let start = next_idx.fetch_add(CHUNK, Ordering::Relaxed);
            if start >= n {
                break;
            }
            let end = (start + CHUNK).min(n);
            for i in start..end {
                if any_failed.load(Ordering::Relaxed) {
                    break;
                }
                if let Err(err) = check_idx(i) {
                    any_failed.store(true, Ordering::Relaxed);
                    first_err = Some((i, err));
                    break;
                }
                local_checked += 1;
            }
        }
        guard.armed = false;
        (local_checked, first_err)
    };
    let mut checked_count = 0usize;
    let mut first_err: Option<(usize, FidelityError)> = None;
    let mut worker_panic: Option<Box<dyn Any + Send>> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker));
        }
        let (main_checked, main_err) = run_worker();
        checked_count += main_checked;
        first_err = main_err;
        for handle in handles {
            match handle.join() {
                Ok((w_checked, w_err)) => {
                    checked_count += w_checked;
                    if let Some(cand) = w_err {
                        let take = first_err.as_ref().is_none_or(|cur| cand.0 < cur.0);
                        if take {
                            first_err = Some(cand);
                        }
                    }
                }
                Err(payload) => {
                    any_failed.store(true, Ordering::Relaxed);
                    if worker_panic.is_none() {
                        worker_panic = Some(payload);
                    }
                }
            }
        }
    });
    if let Some(payload) = worker_panic {
        std::panic::resume_unwind(payload);
    }
    if let Some((err_idx, err)) = first_err {
        for i in 0..err_idx {
            check_idx(i)?;
        }
        return Err(err);
    }
    if checked_count != n {
        return Err(FidelityError {
            function: FnId(0),
            reason: "parallel fidelity verification incomplete",
        });
    }
    Ok(())
}

fn valid_op_location(body: &Body, at: OpLocation) -> bool {
    let Some(block) = body.block(at.block) else {
        return false;
    };
    match at.instruction {
        Some(i) => (i as usize) < block.instructions.len(),
        None => true,
    }
}

fn op_projects_field(body: &Body, at: OpLocation, field: zil_ir::body::FieldRef) -> bool {
    let Some(block) = body.block(at.block) else {
        return false;
    };
    let accesses = match at.instruction {
        Some(i) => {
            let Some(inst) = block.instructions.get(i as usize) else {
                return false;
            };
            inst.kind.accesses()
        }
        None => block.terminator.accesses(),
    };
    accesses.iter().any(|a| {
        a.place
            .projections
            .iter()
            .any(|p| matches!(*p, Projection::Field(f) if f == field))
    })
}

fn op_is_resource_op(body: &Body, at: OpLocation) -> bool {
    let Some(block) = body.block(at.block) else {
        return false;
    };
    match at.instruction {
        Some(i) => block.instructions.get(i as usize).is_some_and(|inst| {
            matches!(
                inst.kind,
                InstructionKind::Drop { .. } | InstructionKind::Abandon { .. }
            )
        }),
        None => matches!(
            block.terminator,
            Terminator::Call {
                callee: Callee::Intrinsic(_),
                ..
            }
        ),
    }
}

/// Extracts `(type_name, field_name) -> FieldIdx` directly from parsed AST
/// nominal declarations without consulting typeck.
fn collect_ast_field_indices<'a>(
    sources: &[&'a ast::Module],
) -> HashMap<(&'a str, &'a str), FieldIdx> {
    let mut map = HashMap::new();
    for m in sources {
        for item in &m.items {
            match &item.kind {
                ast::ItemKind::Aggregate(a) => {
                    for (i, f) in a.fields.iter().filter(|f| !f.ghost).enumerate() {
                        map.insert((a.name.as_str(), f.name.as_str()), FieldIdx::from_index(i));
                    }
                }
                ast::ItemKind::Enum(_)
                | ast::ItemKind::Function(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Impl(_)
                | ast::ItemKind::Trait(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Import(_)
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }
    map
}

#[derive(Clone, Default)]
struct ModuleImportMap<'a> {
    by_alias: HashMap<&'a str, String>,
    by_written_path: HashMap<String, String>,
}

struct AstImplMethod<'a> {
    file: zil_base::FileId,
    start: u32,
    end: u32,
    mod_path: &'a str,
    imports: ModuleImportMap<'a>,
    impl_type_params: Vec<&'a str>,
    impl_const_params: Vec<&'a str>,
    qualified_trait: String,
    trait_path: &'a [String],
    trait_ast: &'a ast::TypeRef,
    target_ast: &'a ast::TypeRef,
    method_name: &'a str,
}

fn collect_module_imports(m: &ast::Module) -> ModuleImportMap<'_> {
    let mut map = ModuleImportMap::default();
    for item in &m.items {
        if let ast::ItemKind::Import(imp) = &item.kind
            && !imp.syntax
            && !imp.path.is_empty()
        {
            let alias = imp
                .alias
                .as_deref()
                .unwrap_or_else(|| imp.path.last().map_or("", String::as_str));
            if !alias.is_empty() {
                let joined = imp.path.join(".");
                map.by_alias.insert(alias, joined.clone());
                map.by_written_path.insert(joined.clone(), joined);
            }
        }
    }
    map
}

fn build_validated_module_imports<'a>(
    sources: &[(&'a str, &'a ast::Module)],
    resolved_imports: Option<&[&[(&str, &str)]]>,
) -> Result<Vec<ModuleImportMap<'a>>, FidelityError> {
    let Some(resolved_all) = resolved_imports else {
        return Ok(sources
            .iter()
            .map(|&(_, m)| collect_module_imports(m))
            .collect());
    };
    if resolved_all.len() != sources.len() {
        return Err(FidelityError {
            function: FnId(0),
            reason: "resolved import table length mismatch",
        });
    }
    let valid_mod_paths: HashSet<&str> = sources.iter().map(|(p, _)| *p).collect();
    let mut out = Vec::with_capacity(sources.len());
    for (&(_, m), &edges) in sources.iter().zip(resolved_all.iter()) {
        let mut edge_by_alias: HashMap<&str, &str> = HashMap::with_capacity(edges.len());
        for &(alias, target_mod_path) in edges {
            if alias.is_empty()
                || !valid_mod_paths.contains(target_mod_path)
                || edge_by_alias.insert(alias, target_mod_path).is_some()
            {
                return Err(FidelityError {
                    function: FnId(0),
                    reason: "invalid resolved import mapping",
                });
            }
        }
        let mut map = ModuleImportMap::default();
        let mut ast_import_count = 0usize;
        for item in &m.items {
            if let ast::ItemKind::Import(imp) = &item.kind {
                if imp.syntax {
                    continue;
                }
                if imp.path.len() == 2
                    && imp.path[0] == "std"
                    && (imp.path[1] == "meta" || imp.path[1] == "syntax")
                {
                    continue;
                }
                let alias = imp
                    .alias
                    .as_deref()
                    .unwrap_or_else(|| imp.path.last().map_or("", String::as_str));
                if alias.is_empty() {
                    return Err(FidelityError {
                        function: FnId(0),
                        reason: "empty import alias in AST",
                    });
                }
                ast_import_count += 1;
                let Some(&target_mod_path) = edge_by_alias.get(alias) else {
                    return Err(FidelityError {
                        function: FnId(0),
                        reason: "AST import missing from resolved import mapping",
                    });
                };
                map.by_alias.insert(alias, target_mod_path.to_string());
                map.by_written_path
                    .insert(imp.path.join("."), target_mod_path.to_string());
            }
        }
        if ast_import_count != edges.len() {
            return Err(FidelityError {
                function: FnId(0),
                reason: "resolved import mapping adds or omits an AST import",
            });
        }
        out.push(map);
    }
    Ok(out)
}

fn is_builtin_unqualified_type(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "f32"
            | "f64"
            | "Option"
            | "DynCreateError"
            | "MutexCreateError"
            | "MemoryOrder"
            | "AllocError"
    )
}

fn qualify_mod_member(mod_path: &str, member: &str) -> String {
    if mod_path.is_empty() {
        member.to_string()
    } else {
        format!("{mod_path}.{member}")
    }
}

fn resolve_ast_qualified(
    mod_path: &str,
    imports: &ModuleImportMap<'_>,
    ast_path: &[String],
) -> String {
    if ast_path.is_empty() {
        return String::new();
    }
    if ast_path.len() == 1 {
        let name = ast_path[0].as_str();
        if mod_path.is_empty() || is_builtin_unqualified_type(name) {
            return name.to_string();
        }
        return format!("{mod_path}.{name}");
    }
    if ast_path.len() >= 3 {
        let prefix = ast_path[..ast_path.len() - 1].join(".");
        if let Some(full_mod) = imports.by_written_path.get(&prefix) {
            return qualify_mod_member(full_mod, ast_path.last().unwrap());
        }
    }
    if let Some(full_mod) = imports.by_alias.get(ast_path[0].as_str()) {
        return qualify_mod_member(full_mod, &ast_path[1..].join("."));
    }
    ast_path.join(".")
}

fn concrete_ty_name(tys: &zil_ir::body::TyTable, ty: zil_ir::body::TyId) -> Option<&str> {
    use zil_ir::body::{FloatTy, IntTy, TyKind};
    match tys.get(ty)? {
        TyKind::Adt { adt, .. } => Some(tys.adt(*adt).name.as_str()),
        TyKind::Bool => Some("bool"),
        TyKind::Int(IntTy::I8) => Some("i8"),
        TyKind::Int(IntTy::I16) => Some("i16"),
        TyKind::Int(IntTy::I32) => Some("i32"),
        TyKind::Int(IntTy::I64) => Some("i64"),
        TyKind::Int(IntTy::Isize) => Some("isize"),
        TyKind::Int(IntTy::U8) => Some("u8"),
        TyKind::Int(IntTy::U16) => Some("u16"),
        TyKind::Int(IntTy::U32) => Some("u32"),
        TyKind::Int(IntTy::U64) => Some("u64"),
        TyKind::Int(IntTy::Usize) => Some("usize"),
        TyKind::Float(FloatTy::F32) => Some("f32"),
        TyKind::Float(FloatTy::F64) => Some("f64"),
        TyKind::Unit
        | TyKind::Never
        | TyKind::Ref { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::RawPtr { .. }
        | TyKind::Tuple(_)
        | TyKind::Array { .. }
        | TyKind::Slice(_)
        | TyKind::ErrorUnion { .. }
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Opaque(_)
        | TyKind::Param(_) => None,
    }
}

fn path_matches_qualified(ast_path: &[String], ir_qualified: &str) -> bool {
    if ast_path.is_empty() {
        return false;
    }
    if ast_path.len() == 1 {
        ir_qualified.rsplit('.').next().unwrap_or(ir_qualified) == ast_path[0]
    } else {
        let joined = ast_path.join(".");
        ir_qualified == joined || ir_qualified.ends_with(&format!(".{joined}"))
    }
}

fn parse_ast_u32_literal(raw: &str) -> Option<u32> {
    let cleaned = raw.replace('_', "");
    let stripped = cleaned
        .strip_suffix("usize")
        .or_else(|| cleaned.strip_suffix("isize"))
        .or_else(|| cleaned.strip_suffix("u64"))
        .or_else(|| cleaned.strip_suffix("u32"))
        .or_else(|| cleaned.strip_suffix("u16"))
        .or_else(|| cleaned.strip_suffix("u8"))
        .or_else(|| cleaned.strip_suffix("i64"))
        .or_else(|| cleaned.strip_suffix("i32"))
        .or_else(|| cleaned.strip_suffix("i16"))
        .or_else(|| cleaned.strip_suffix("i8"))
        .unwrap_or(&cleaned);
    if let Some(hex) = stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = stripped
        .strip_prefix("0b")
        .or_else(|| stripped.strip_prefix("0B"))
    {
        u32::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = stripped
        .strip_prefix("0o")
        .or_else(|| stripped.strip_prefix("0O"))
    {
        u32::from_str_radix(oct, 8).ok()
    } else {
        stripped.parse::<u32>().ok()
    }
}

fn ast_array_len_matches(
    len_expr: &ast::Expr,
    ir_len: u32,
    impl_const_params: &[&str],
    const_bindings: &mut HashMap<String, u32>,
) -> bool {
    match &len_expr.kind {
        ast::ExprKind::Group(inner) => {
            ast_array_len_matches(inner, ir_len, impl_const_params, const_bindings)
        }
        ast::ExprKind::Literal(ast::Literal::Integer(s)) => {
            parse_ast_u32_literal(s) == Some(ir_len)
        }
        ast::ExprKind::Name(n) if impl_const_params.contains(&n.as_str()) => {
            match const_bindings.get(n) {
                Some(&prev) => prev == ir_len,
                None => {
                    const_bindings.insert(n.clone(), ir_len);
                    true
                }
            }
        }
        ast::ExprKind::Literal(
            ast::Literal::Float(_)
            | ast::Literal::String(_)
            | ast::Literal::Char(_)
            | ast::Literal::Bool(_),
        )
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Ascribed { .. }
        | ast::ExprKind::Tuple(_)
        | ast::ExprKind::Array(_)
        | ast::ExprKind::Not { .. }
        | ast::ExprKind::Neg { .. }
        | ast::ExprKind::Borrow { .. }
        | ast::ExprKind::Deref { .. }
        | ast::ExprKind::Place { .. }
        | ast::ExprKind::AddrOf { .. }
        | ast::ExprKind::Propagate { .. }
        | ast::ExprKind::OptionalChain { .. }
        | ast::ExprKind::Coalesce { .. }
        | ast::ExprKind::Xor { .. }
        | ast::ExprKind::Binary { .. }
        | ast::ExprKind::Pipeline { .. }
        | ast::ExprKind::Match { .. }
        | ast::ExprKind::Member { .. }
        | ast::ExprKind::TypeApply { .. }
        | ast::ExprKind::NumericCast { .. }
        | ast::ExprKind::Call { .. }
        | ast::ExprKind::Index { .. }
        | ast::ExprKind::Slice { .. }
        | ast::ExprKind::Record { .. }
        | ast::ExprKind::Closure { .. }
        | ast::ExprKind::If { .. }
        | ast::ExprKind::Merge { .. }
        | ast::ExprKind::Go { .. }
        | ast::ExprKind::Select { .. }
        | ast::ExprKind::SyncBlock { .. }
        | ast::ExprKind::SerialBlock { .. }
        | ast::ExprKind::Block { .. }
        | ast::ExprKind::While { .. }
        | ast::ExprKind::For { .. }
        | ast::ExprKind::Loop { .. }
        | ast::ExprKind::Unsafe(_)
        | ast::ExprKind::Return(_)
        | ast::ExprKind::Break { .. }
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::MetaEval(_)
        | ast::ExprKind::MetaSplice(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::MetaBlock { .. }
        | ast::ExprKind::ArrayRepeat { .. }
        | ast::ExprKind::Literal(ast::Literal::ByteChar(_))
        | ast::ExprKind::SyntaxExt { .. } => false,
    }
}

/// Matches an AST `impl` trait header (`Op<bool>`, `Op<T>`, etc.) against the IR `DynDef`
/// name and its lowered `trait_args`, populating shared type/const bindings for the target check.
#[allow(clippy::too_many_arguments)]
fn ast_trait_matches_dyn_def(
    trait_ast: &ast::TypeRef,
    qualified_trait: &str,
    trait_path: &[String],
    dyn_def: &zil_ir::body::DynDef,
    tys: &zil_ir::body::TyTable,
    mod_path: &str,
    imports: &ModuleImportMap<'_>,
    impl_type_params: &[&str],
    impl_const_params: &[&str],
    has_module_paths: bool,
    bindings: &mut HashMap<String, zil_ir::body::TyId>,
    const_bindings: &mut HashMap<String, u32>,
) -> bool {
    let name_ok = if has_module_paths {
        qualified_trait == dyn_def.name
    } else {
        qualified_trait == dyn_def.name || path_matches_qualified(trait_path, &dyn_def.name)
    };
    if !name_ok {
        return false;
    }
    let ast::TypeKind::Named { args, .. } = &trait_ast.kind else {
        return dyn_def.trait_args.is_empty();
    };
    let ast_ty_args: Vec<&ast::TypeRef> = args
        .iter()
        .filter_map(|a| match a {
            ast::GenericArg::Type(t) => Some(t),
            ast::GenericArg::Scope(_)
            | ast::GenericArg::Const(_)
            | ast::GenericArg::AssociatedBinding(_) => None,
        })
        .collect();
    if ast_ty_args.len() != dyn_def.trait_args.len() {
        return false;
    }
    ast_ty_args
        .iter()
        .zip(dyn_def.trait_args.iter())
        .all(|(ast_a, &ir_a)| {
            ast_target_matches_ir_ty(
                ast_a,
                ir_a,
                tys,
                mod_path,
                imports,
                impl_type_params,
                impl_const_params,
                has_module_paths,
                bindings,
                const_bindings,
                0,
            )
        })
}

/// Recursively matches an AST `impl` target template (with its `impl_type_params` and
/// `impl_const_params`) against a concrete IR `TyId`, preserving module-qualified nominal
/// identity, generic type arguments, and exact array lengths.
#[allow(clippy::too_many_arguments)]
fn ast_target_matches_ir_ty(
    ast_ty: &ast::TypeRef,
    ir_ty: zil_ir::body::TyId,
    tys: &zil_ir::body::TyTable,
    mod_path: &str,
    imports: &ModuleImportMap<'_>,
    impl_type_params: &[&str],
    impl_const_params: &[&str],
    has_module_paths: bool,
    bindings: &mut HashMap<String, zil_ir::body::TyId>,
    const_bindings: &mut HashMap<String, u32>,
    depth: u32,
) -> bool {
    use zil_ir::body::{Mutability, OpaqueTy, TyKind};
    if depth > 32 {
        return false;
    }
    match &ast_ty.kind {
        ast::TypeKind::Group(inner) => ast_target_matches_ir_ty(
            inner,
            ir_ty,
            tys,
            mod_path,
            imports,
            impl_type_params,
            impl_const_params,
            has_module_paths,
            bindings,
            const_bindings,
            depth + 1,
        ),
        ast::TypeKind::Named { path, args } => {
            if path.is_empty() {
                return false;
            }
            if path.len() == 1 && args.is_empty() && impl_type_params.contains(&path[0].as_str()) {
                return match bindings.get(&path[0]) {
                    Some(&prev) => tys.same_erased_region(prev, ir_ty),
                    None => {
                        bindings.insert(path[0].clone(), ir_ty);
                        true
                    }
                };
            }
            let ast_ty_args: Vec<&ast::TypeRef> = args
                .iter()
                .filter_map(|a| match a {
                    ast::GenericArg::Type(t) => Some(t),
                    ast::GenericArg::Scope(_)
                    | ast::GenericArg::Const(_)
                    | ast::GenericArg::AssociatedBinding(_) => None,
                })
                .collect();
            let Some(ir_kind) = tys.get(ir_ty) else {
                return false;
            };
            // Handle built-in opaque container types (`Vec<T>`, `Pool<T>`, `Cell<T>`, `Mutex<T>`, etc.).
            if let TyKind::Opaque(op) = ir_kind {
                let tail = path.last().map_or("", String::as_str);
                let inner_ir = match (tail, op) {
                    ("Vec", OpaqueTy::Vec { element }) => Some(*element),
                    ("Pool", OpaqueTy::Pool { element }) => Some(*element),
                    ("VecIntoIter", OpaqueTy::VecIntoIter { element }) => Some(*element),
                    ("Cell", OpaqueTy::Cell { inner }) => Some(*inner),
                    ("Mutex", OpaqueTy::Mutex { payload }) => Some(*payload),
                    ("MutexGuard", OpaqueTy::MutexGuard { payload, .. }) => Some(*payload),
                    ("Task", OpaqueTy::AsyncTask { result, .. }) => Some(*result),
                    _ => None,
                };
                return inner_ir.is_some_and(|inner| {
                    ast_ty_args.len() == 1
                        && ast_target_matches_ir_ty(
                            ast_ty_args[0],
                            inner,
                            tys,
                            mod_path,
                            imports,
                            impl_type_params,
                            impl_const_params,
                            has_module_paths,
                            bindings,
                            const_bindings,
                            depth + 1,
                        )
                });
            }
            let Some(ir_name) = concrete_ty_name(tys, ir_ty) else {
                return false;
            };
            let ir_base = ir_name.split(['$', '@']).next().unwrap_or(ir_name);
            let qualified = resolve_ast_qualified(mod_path, imports, path);
            let name_ok = if has_module_paths {
                qualified == ir_base
            } else {
                qualified == ir_base || path_matches_qualified(path, ir_base)
            };
            if !name_ok {
                return false;
            }
            match ir_kind {
                TyKind::Adt {
                    args: ir_args_id, ..
                } => {
                    let ir_ty_args = &tys.args(*ir_args_id).tys;
                    ast_ty_args.len() == ir_ty_args.len()
                        && ast_ty_args.iter().zip(ir_ty_args.iter()).all(|(a, &ir_a)| {
                            ast_target_matches_ir_ty(
                                a,
                                ir_a,
                                tys,
                                mod_path,
                                imports,
                                impl_type_params,
                                impl_const_params,
                                has_module_paths,
                                bindings,
                                const_bindings,
                                depth + 1,
                            )
                        })
                }
                TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) => ast_ty_args.is_empty(),
                TyKind::Unit
                | TyKind::Never
                | TyKind::Tuple(_)
                | TyKind::Array { .. }
                | TyKind::Slice(_)
                | TyKind::Ref { .. }
                | TyKind::ScopePtr { .. }
                | TyKind::RawPtr { .. }
                | TyKind::ErrorUnion { .. }
                | TyKind::FnPtr { .. }
                | TyKind::Closure { .. }
                | TyKind::Dyn { .. }
                | TyKind::BoxDyn { .. }
                | TyKind::Param(_)
                | TyKind::Opaque(_) => false,
            }
        }
        ast::TypeKind::Ref { ty, unique, .. } => {
            matches!(
                tys.get(ir_ty),
                Some(TyKind::Ref {
                    mutability,
                    pointee,
                    ..
                }) if (*unique == matches!(mutability, Mutability::Exclusive))
                    && ast_target_matches_ir_ty(
                        ty,
                        *pointee,
                        tys,
                        mod_path,
                        imports,
                        impl_type_params,
                        impl_const_params,
                        has_module_paths,
                        bindings,
                        const_bindings,
                        depth + 1,
                    )
            )
        }
        ast::TypeKind::ScopePtr { ty, .. } => {
            matches!(
                tys.get(ir_ty),
                Some(TyKind::ScopePtr { pointee, .. })
                    if ast_target_matches_ir_ty(
                        ty,
                        *pointee,
                        tys,
                        mod_path,
                        imports,
                        impl_type_params,
                        impl_const_params,
                        has_module_paths,
                        bindings,
                        const_bindings,
                        depth + 1,
                    )
            )
        }
        ast::TypeKind::RawPtr { ty, write } => {
            matches!(
                tys.get(ir_ty),
                Some(TyKind::RawPtr {
                    write: ir_write,
                    pointee,
                }) if *write == *ir_write
                    && ast_target_matches_ir_ty(
                        ty,
                        *pointee,
                        tys,
                        mod_path,
                        imports,
                        impl_type_params,
                        impl_const_params,
                        has_module_paths,
                        bindings,
                        const_bindings,
                        depth + 1,
                    )
            )
        }
        ast::TypeKind::Tuple(elems) => match tys.get(ir_ty) {
            Some(TyKind::Unit) => elems.is_empty(),
            Some(TyKind::Tuple(ir_elems)) => {
                elems.len() == ir_elems.len()
                    && elems.iter().zip(ir_elems.iter()).all(|(a, &ir_a)| {
                        ast_target_matches_ir_ty(
                            a,
                            ir_a,
                            tys,
                            mod_path,
                            imports,
                            impl_type_params,
                            impl_const_params,
                            has_module_paths,
                            bindings,
                            const_bindings,
                            depth + 1,
                        )
                    })
            }
            _ => false,
        },
        ast::TypeKind::Array { element, length } => match (length, tys.get(ir_ty)) {
            (None, Some(TyKind::Slice(ir_elem))) => ast_target_matches_ir_ty(
                element,
                *ir_elem,
                tys,
                mod_path,
                imports,
                impl_type_params,
                impl_const_params,
                has_module_paths,
                bindings,
                const_bindings,
                depth + 1,
            ),
            (
                Some(len_expr),
                Some(TyKind::Array {
                    element: ir_elem,
                    length: ir_len,
                }),
            ) => {
                ast_array_len_matches(len_expr, *ir_len, impl_const_params, const_bindings)
                    && ast_target_matches_ir_ty(
                        element,
                        *ir_elem,
                        tys,
                        mod_path,
                        imports,
                        impl_type_params,
                        impl_const_params,
                        has_module_paths,
                        bindings,
                        const_bindings,
                        depth + 1,
                    )
            }
            _ => false,
        },
        ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Optional { .. }
        | ast::TypeKind::ErrorUnion { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::Dyn { .. }
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::Relaxed(_)
        | ast::TypeKind::Callable { .. }
        | ast::TypeKind::AnonymousBound(_)
        | ast::TypeKind::Wildcard
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => false,
    }
}

fn collect_impl_type_params(imp: &ast::ImplBlock) -> Vec<&str> {
    imp.generics
        .iter()
        .filter_map(|gp| match gp.kind {
            ast::GenericParamKind::Type(_) => Some(gp.name.as_str()),
            ast::GenericParamKind::Scope | ast::GenericParamKind::Const(_) => None,
        })
        .collect()
}

fn collect_impl_const_params(imp: &ast::ImplBlock) -> Vec<&str> {
    imp.generics
        .iter()
        .filter_map(|gp| match gp.kind {
            ast::GenericParamKind::Const(_) => Some(gp.name.as_str()),
            ast::GenericParamKind::Type(_) | ast::GenericParamKind::Scope => None,
        })
        .collect()
}

/// Collects full module-qualified `(file, span_start, span_end, trait_ast, target_ast, method_name)`
/// for every method declared inside an `impl Trait for Target` block in the
/// original parsed AST.
fn collect_ast_impl_methods<'a>(
    sources: &[(&'a str, &'a ast::Module)],
    module_imports: &[ModuleImportMap<'a>],
) -> Vec<AstImplMethod<'a>> {
    let mut out = Vec::new();
    for (&(mod_path, m), imports) in sources.iter().zip(module_imports.iter()) {
        for item in &m.items {
            if let ast::ItemKind::Impl(imp) = &item.kind
                && !imp.negative
                && let Some(trait_ref) = &imp.trait_type
                && let ast::TypeKind::Named {
                    path: trait_path, ..
                } = &trait_ref.kind
                && !trait_path.is_empty()
            {
                let qualified_trait = resolve_ast_qualified(mod_path, imports, trait_path);
                let impl_type_params = collect_impl_type_params(imp);
                let impl_const_params = collect_impl_const_params(imp);
                for member in &imp.members {
                    if let ast::ItemKind::Function(f) = &member.kind {
                        let start = u32::try_from(member.span.start).unwrap_or(u32::MAX);
                        let end = u32::try_from(member.span.end).unwrap_or(u32::MAX);
                        out.push(AstImplMethod {
                            file: member.span.file,
                            start,
                            end,
                            mod_path,
                            imports: imports.clone(),
                            impl_type_params: impl_type_params.clone(),
                            impl_const_params: impl_const_params.clone(),
                            qualified_trait: qualified_trait.clone(),
                            trait_path: trait_path.as_slice(),
                            trait_ast: trait_ref,
                            target_ast: &imp.target,
                            method_name: f.name.as_str(),
                        });
                    }
                }
            }
        }
    }
    out
}

struct AstTraitImplBlock<'a> {
    mod_path: &'a str,
    imports: ModuleImportMap<'a>,
    impl_type_params: Vec<&'a str>,
    impl_const_params: Vec<&'a str>,
    qualified_trait: String,
    trait_path: &'a [String],
    trait_ast: &'a ast::TypeRef,
    target_ast: &'a ast::TypeRef,
    overridden_methods: Vec<&'a str>,
}

fn collect_ast_impl_blocks<'a>(
    sources: &[(&'a str, &'a ast::Module)],
    module_imports: &[ModuleImportMap<'a>],
) -> Vec<AstTraitImplBlock<'a>> {
    let mut out = Vec::new();
    for (&(mod_path, m), imports) in sources.iter().zip(module_imports.iter()) {
        for item in &m.items {
            if let ast::ItemKind::Impl(imp) = &item.kind
                && !imp.negative
                && let Some(trait_ref) = &imp.trait_type
                && let ast::TypeKind::Named {
                    path: trait_path, ..
                } = &trait_ref.kind
                && !trait_path.is_empty()
            {
                let qualified_trait = resolve_ast_qualified(mod_path, imports, trait_path);
                let impl_type_params = collect_impl_type_params(imp);
                let impl_const_params = collect_impl_const_params(imp);
                let overridden_methods = imp
                    .members
                    .iter()
                    .filter_map(|member| {
                        if let ast::ItemKind::Function(f) = &member.kind {
                            Some(f.name.as_str())
                        } else {
                            None
                        }
                    })
                    .collect();
                out.push(AstTraitImplBlock {
                    mod_path,
                    imports: imports.clone(),
                    impl_type_params,
                    impl_const_params,
                    qualified_trait,
                    trait_path: trait_path.as_slice(),
                    trait_ast: trait_ref,
                    target_ast: &imp.target,
                    overridden_methods,
                });
            }
        }
    }
    out
}

struct AstTraitDefaultMethod<'a> {
    file: zil_base::FileId,
    start: u32,
    end: u32,
    qualified_trait: String,
    bare_trait: &'a str,
    method_name: &'a str,
}

fn collect_ast_trait_default_methods<'a>(
    sources: &[(&str, &'a ast::Module)],
) -> Vec<AstTraitDefaultMethod<'a>> {
    let mut out = Vec::new();
    for &(mod_path, m) in sources {
        for item in &m.items {
            if let ast::ItemKind::Trait(tr) = &item.kind {
                let qual = if mod_path.is_empty() {
                    tr.name.clone()
                } else {
                    format!("{mod_path}.{}", tr.name)
                };
                for member in &tr.members {
                    if let ast::ItemKind::Function(f) = &member.kind
                        && !matches!(f.body, ast::FunctionBody::Declaration)
                    {
                        let start = u32::try_from(member.span.start).unwrap_or(u32::MAX);
                        let end = u32::try_from(member.span.end).unwrap_or(u32::MAX);
                        out.push(AstTraitDefaultMethod {
                            file: member.span.file,
                            start,
                            end,
                            qualified_trait: qual.clone(),
                            bare_trait: tr.name.as_str(),
                            method_name: f.name.as_str(),
                        });
                    }
                }
            }
        }
    }
    out
}

struct AstAdtIndex {
    /// Set of module-qualified ADT names (`"mod.Type"`, or `"Type"` when module path is empty).
    adts: HashSet<String>,
    /// Type aliases `(mod_path, alias_name) -> (mod_path, target_named_path)` for resolving
    /// aliased struct names in `with @p{Alias.field~}`.
    aliases: HashMap<(String, String), (String, Vec<String>)>,
}

fn collect_ast_adt_index(sources: &[(&str, &ast::Module)]) -> AstAdtIndex {
    let mut adts = HashSet::new();
    let mut aliases = HashMap::new();
    for &(mod_path, m) in sources {
        for item in &m.items {
            match &item.kind {
                ast::ItemKind::Aggregate(a) => {
                    let q = if mod_path.is_empty() {
                        a.name.clone()
                    } else {
                        format!("{mod_path}.{}", a.name)
                    };
                    adts.insert(q);
                }
                ast::ItemKind::Enum(e) => {
                    let q = if mod_path.is_empty() {
                        e.name.clone()
                    } else {
                        format!("{mod_path}.{}", e.name)
                    };
                    adts.insert(q);
                }
                ast::ItemKind::TypeAlias(ta) => {
                    if let Some(tref) = &ta.value
                        && let ast::TypeKind::Named { path, .. } = &tref.kind
                    {
                        aliases.insert(
                            (mod_path.to_string(), ta.name.clone()),
                            (mod_path.to_string(), path.clone()),
                        );
                    }
                }
                ast::ItemKind::Function(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Impl(_)
                | ast::ItemKind::Trait(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Import(_)
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }
    AstAdtIndex { adts, aliases }
}

fn resolve_ast_adt_name(
    index: &AstAdtIndex,
    mod_path: &str,
    imports: &ModuleImportMap<'_>,
    prefix: &[String],
    depth: usize,
) -> Option<String> {
    if prefix.is_empty() || depth > 8 {
        return None;
    }
    if prefix.len() == 1 {
        let cand = qualify_mod_member(mod_path, &prefix[0]);
        if index.adts.contains(&cand) {
            return Some(cand);
        }
        if let Some((am, target)) = index
            .aliases
            .get(&(mod_path.to_string(), prefix[0].clone()))
        {
            return resolve_ast_adt_name(index, am, imports, target, depth + 1);
        }
        if let Some(imported) = imports.by_alias.get(prefix[0].as_str()) {
            if index.adts.contains(imported) {
                return Some(imported.clone());
            }
            if let Some((im, iname)) = imported.rsplit_once('.')
                && let Some((am, target)) = index.aliases.get(&(im.to_string(), iname.to_string()))
            {
                let empty = ModuleImportMap::default();
                return resolve_ast_adt_name(index, am, &empty, target, depth + 1);
            }
        }
        None
    } else {
        if prefix.len() >= 3 {
            let pfx = prefix[..prefix.len() - 1].join(".");
            if let Some(imp_mod) = imports.by_written_path.get(&pfx) {
                let cand = qualify_mod_member(imp_mod, prefix.last().unwrap());
                if index.adts.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        if let Some(imp_mod) = imports.by_alias.get(prefix[0].as_str()) {
            let cand = qualify_mod_member(imp_mod, &prefix[1..].join("."));
            if index.adts.contains(&cand) {
                return Some(cand);
            }
        }
        let direct = prefix.join(".");
        if index.adts.contains(&direct) {
            return Some(direct);
        }
        None
    }
}

fn extract_ast_scope_contracts(
    contract: Option<&ast::Contract>,
    lifetimes: &[&str],
    mod_path: &str,
    imports: &ModuleImportMap<'_>,
    adt_index: &AstAdtIndex,
) -> Vec<zil_ir::body::ScopeAccessContract> {
    let Some(c) = contract else {
        return Vec::new();
    };
    let canonicalize_path = |path: &[String]| -> Vec<String> {
        if path.len() >= 2 {
            for k in (1..path.len()).rev() {
                if let Some(canon_adt) =
                    resolve_ast_adt_name(adt_index, mod_path, imports, &path[..k], 0)
                {
                    let mut out = Vec::with_capacity(1 + (path.len() - k));
                    out.push(canon_adt);
                    out.extend(path[k..].iter().cloned());
                    return out;
                }
            }
        }
        path.to_vec()
    };
    let mut out = Vec::new();
    for it in &c.items {
        if let ast::ContractItem::Access(access) = it
            && let ast::AccessTarget::Scope(scope_ref) = &access.scope
            && let Some(sname) = scope_ref.as_single_name()
            && let Some(ridx) = lifetimes.iter().rposition(|&r| r == sname)
        {
            let sc = match &access.mode {
                ast::AccessMode::Read => zil_ir::body::ScopeAccessContract::read_only(ridx as u32),
                ast::AccessMode::Write => {
                    zil_ir::body::ScopeAccessContract::full_write(ridx as u32)
                }
                ast::AccessMode::Fields(fas) => {
                    let write_all = fas.iter().any(|fa| {
                        matches!(
                            fa,
                            ast::FieldAccess::Field {
                                wildcard: true,
                                unique: true,
                                ..
                            }
                        )
                    });
                    let read_all = write_all
                        || fas.iter().any(|fa| {
                            matches!(
                                fa,
                                ast::FieldAccess::Field {
                                    wildcard: true,
                                    unique: false,
                                    ..
                                }
                            )
                        });
                    let place = fas
                        .iter()
                        .any(|fa| matches!(fa, ast::FieldAccess::Place(_)));
                    let mut write_fields: Vec<Vec<String>> = if write_all {
                        Vec::new()
                    } else {
                        fas.iter()
                            .filter_map(|fa| match fa {
                                ast::FieldAccess::Field {
                                    path,
                                    wildcard: false,
                                    unique: true,
                                    ..
                                } if !path.is_empty() => Some(canonicalize_path(path)),
                                ast::FieldAccess::Place(_) | ast::FieldAccess::Field { .. } => None,
                            })
                            .collect()
                    };
                    write_fields.sort();
                    write_fields.dedup();
                    let mut read_fields: Vec<Vec<String>> = if read_all {
                        Vec::new()
                    } else {
                        fas.iter()
                            .filter_map(|fa| match fa {
                                ast::FieldAccess::Field {
                                    path,
                                    wildcard: false,
                                    unique: false,
                                    ..
                                } if !path.is_empty() => Some(canonicalize_path(path)),
                                ast::FieldAccess::Place(_) | ast::FieldAccess::Field { .. } => None,
                            })
                            .filter(|p| !write_fields.contains(p))
                            .collect()
                    };
                    read_fields.sort();
                    read_fields.dedup();
                    zil_ir::body::ScopeAccessContract {
                        scope_region: ridx as u32,
                        read_all,
                        write_all,
                        place,
                        read_fields,
                        write_fields,
                    }
                }
            };
            out.push(sc);
        }
    }
    out
}

fn scope_field_paths_match(
    ir_paths: &[Vec<String>],
    ast_paths: &[Vec<String>],
    has_module_paths: bool,
) -> bool {
    if has_module_paths {
        return ir_paths == ast_paths;
    }
    if ir_paths.len() != ast_paths.len() {
        return false;
    }
    let strip_head = |p: &Vec<String>| -> Vec<String> {
        let mut v = p.clone();
        if let Some(first) = v.first_mut()
            && let Some(tail) = first.rsplit('.').next()
        {
            *first = tail.to_string();
        }
        v
    };
    let mut ir_norm: Vec<Vec<String>> = ir_paths.iter().map(strip_head).collect();
    let mut ast_norm: Vec<Vec<String>> = ast_paths.iter().map(strip_head).collect();
    ir_norm.sort();
    ast_norm.sort();
    ir_norm == ast_norm
}

fn scope_contracts_match(
    ir_contracts: &[zil_ir::body::ScopeAccessContract],
    ast_contracts: &[zil_ir::body::ScopeAccessContract],
    has_module_paths: bool,
) -> bool {
    if ir_contracts.len() != ast_contracts.len() {
        return false;
    }
    let mut ir_sorted = ir_contracts.to_vec();
    let mut ast_sorted = ast_contracts.to_vec();
    ir_sorted.sort();
    ast_sorted.sort();
    ir_sorted.iter().zip(&ast_sorted).all(|(a, b)| {
        a.scope_region == b.scope_region
            && a.read_all == b.read_all
            && a.write_all == b.write_all
            && a.place == b.place
            && scope_field_paths_match(&a.read_fields, &b.read_fields, has_module_paths)
            && scope_field_paths_match(&a.write_fields, &b.write_fields, has_module_paths)
    })
}

type AstTraitSlotContract<'a> = (
    String,
    &'a str,
    &'a str,
    bool,
    Vec<zil_ir::body::ScopeAccessContract>,
);

fn collect_ast_trait_slot_contracts<'a>(
    sources: &[(&str, &'a ast::Module)],
    module_imports: &[ModuleImportMap<'_>],
    adt_index: &AstAdtIndex,
) -> Vec<AstTraitSlotContract<'a>> {
    let mut out = Vec::new();
    for (&(mod_path, m), imports) in sources.iter().zip(module_imports.iter()) {
        for item in &m.items {
            if let ast::ItemKind::Trait(tr) = &item.kind {
                let qual = if mod_path.is_empty() {
                    tr.name.clone()
                } else {
                    format!("{mod_path}.{}", tr.name)
                };
                let tr_lifetimes: Vec<&str> = tr
                    .generics
                    .iter()
                    .filter(|gp| matches!(gp.kind, ast::GenericParamKind::Scope))
                    .map(|gp| gp.name.as_str())
                    .collect();
                for member in &tr.members {
                    if let ast::ItemKind::Function(f) = &member.kind {
                        let mut full_lifetimes = tr_lifetimes.clone();
                        for gp in &f.generics {
                            if matches!(gp.kind, ast::GenericParamKind::Scope) {
                                full_lifetimes.push(gp.name.as_str());
                            }
                        }
                        let sync_only = f.with_contract.as_ref().is_some_and(|c| {
                            c.items
                                .iter()
                                .any(|it| matches!(it, ast::ContractItem::Sync(_)))
                        });
                        let mut scope_contracts = extract_ast_scope_contracts(
                            f.with_contract.as_ref(),
                            &full_lifetimes,
                            mod_path,
                            imports,
                            adt_index,
                        );
                        if matches!(f.body, ast::FunctionBody::Declaration) {
                            for ridx in 0..full_lifetimes.len() {
                                let r = ridx as u32;
                                if !scope_contracts.iter().any(|sc| sc.scope_region == r) {
                                    scope_contracts
                                        .push(zil_ir::body::ScopeAccessContract::none(r));
                                }
                            }
                        }
                        scope_contracts.sort();
                        scope_contracts.dedup();
                        out.push((
                            qual.clone(),
                            tr.name.as_str(),
                            f.name.as_str(),
                            sync_only,
                            scope_contracts,
                        ));
                    }
                }
            }
        }
    }
    out
}

struct AstFnScopeContract {
    file: zil_base::FileId,
    start: u32,
    lifetimes: Vec<String>,
    scope_contracts: Vec<zil_ir::body::ScopeAccessContract>,
}

fn collect_ast_fn_scope_contracts(
    sources: &[(&str, &ast::Module)],
    module_imports: &[ModuleImportMap<'_>],
    adt_index: &AstAdtIndex,
    trait_slots: &[AstTraitSlotContract<'_>],
) -> Vec<AstFnScopeContract> {
    let has_module_paths = sources.iter().any(|(p, _)| !p.is_empty());
    let mut out = Vec::new();
    for (&(mod_path, m), imports) in sources.iter().zip(module_imports.iter()) {
        let mut push_fn =
            |f: &ast::Function,
             outer_lifetimes: &[&str],
             inherited: &[zil_ir::body::ScopeAccessContract]| {
                let mut lifetimes = outer_lifetimes.to_vec();
                for gp in &f.generics {
                    if matches!(gp.kind, ast::GenericParamKind::Scope) {
                        lifetimes.push(gp.name.as_str());
                    }
                }
                let mut scope_contracts = extract_ast_scope_contracts(
                    f.with_contract.as_ref(),
                    &lifetimes,
                    mod_path,
                    imports,
                    adt_index,
                );
                for sc in inherited {
                    if !scope_contracts.contains(sc) {
                        scope_contracts.push(sc.clone());
                    }
                }
                scope_contracts.sort();
                scope_contracts.dedup();
                out.push(AstFnScopeContract {
                    file: f.span.file,
                    start: u32::try_from(f.span.start).unwrap_or(u32::MAX),
                    lifetimes: lifetimes.into_iter().map(String::from).collect(),
                    scope_contracts,
                });
            };
        for item in &m.items {
            match &item.kind {
                ast::ItemKind::Function(f) => push_fn(f, &[], &[]),
                ast::ItemKind::Impl(imp) => {
                    let impl_lifetimes: Vec<&str> = imp
                        .generics
                        .iter()
                        .filter(|gp| matches!(gp.kind, ast::GenericParamKind::Scope))
                        .map(|gp| gp.name.as_str())
                        .collect();
                    let trait_lookup = imp.trait_type.as_ref().and_then(|tt| {
                        if let ast::TypeKind::Named { path, args } = &tt.kind {
                            let bare = path.last()?.as_str();
                            let qual = resolve_ast_qualified(mod_path, imports, path);
                            let mut region_args: Vec<Option<u32>> = Vec::new();
                            for a in args {
                                if let ast::GenericArg::Scope(sr) = a {
                                    let idx = sr
                                        .as_single_name()
                                        .and_then(|n| impl_lifetimes.iter().rposition(|&l| l == n))
                                        .map(|i| i as u32);
                                    region_args.push(idx);
                                }
                            }
                            Some((qual, bare, region_args))
                        } else {
                            None
                        }
                    });
                    for member in &imp.members {
                        if let ast::ItemKind::Function(f) = &member.kind {
                            let mut inherited = Vec::new();
                            if let Some((ref qual, bare, ref region_args)) = trait_lookup {
                                let matched = trait_slots.iter().find(|(tq, tb, mname, _, _)| {
                                    *mname == f.name.as_str()
                                        && (tq == qual || (!has_module_paths && *tb == bare))
                                });
                                if let Some((_, _, _, _, t_contracts)) = matched {
                                    let tr_rcount = region_args.len();
                                    for sc in t_contracts {
                                        let mapped_r = if (sc.scope_region as usize) < tr_rcount {
                                            region_args[sc.scope_region as usize]
                                        } else {
                                            Some(
                                                impl_lifetimes.len() as u32
                                                    + (sc.scope_region - tr_rcount as u32),
                                            )
                                        };
                                        if let Some(r) = mapped_r {
                                            let mut mapped = sc.clone();
                                            mapped.scope_region = r;
                                            inherited.push(mapped);
                                        }
                                    }
                                }
                            }
                            push_fn(f, &impl_lifetimes, &inherited);
                        }
                    }
                }
                ast::ItemKind::Aggregate(a) => {
                    let agg_lifetimes: Vec<&str> = a
                        .generics
                        .iter()
                        .filter(|gp| matches!(gp.kind, ast::GenericParamKind::Scope))
                        .map(|gp| gp.name.as_str())
                        .collect();
                    for member in &a.methods {
                        if let ast::ItemKind::Function(f) = &member.kind {
                            push_fn(f, &agg_lifetimes, &[]);
                        }
                    }
                }
                ast::ItemKind::Enum(_)
                | ast::ItemKind::Extern { .. }
                | ast::ItemKind::Trait(_)
                | ast::ItemKind::TypeAlias(_)
                | ast::ItemKind::Const(_)
                | ast::ItemKind::Import(_)
                | ast::ItemKind::Meta(_) => {}
            }
        }
    }
    out
}

/// Collects `(span.start, span.end, field_name)` per file for every
/// `base.field` / `.field` expression in the original parsed AST.
type FileFieldSelects<'a> = HashMap<zil_base::FileId, Vec<(u32, u32, &'a str)>>;
type FileSerialBlocks = HashMap<zil_base::FileId, Vec<(u32, u32, String)>>;
type FileLabeledBlocks<'a> = HashMap<zil_base::FileId, Vec<(u32, u32, &'a str)>>;

#[derive(Clone, Debug)]
struct AstCfTarget<'a> {
    label: Option<&'a str>,
    is_loop: bool,
    start: u32,
    end: u32,
    following_siblings: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
struct AstJumpTarget {
    is_continue: bool,
    target_start: u32,
    target_end: u32,
    enclosing_start: Option<u32>,
    enclosing_end: Option<u32>,
    following_siblings: Vec<(u32, u32)>,
}

type FileJumpTargets = HashMap<(zil_base::FileId, u32, u32), AstJumpTarget>;

struct AstExprCollect<'a> {
    selects: FileFieldSelects<'a>,
    serial_blocks: FileSerialBlocks,
    labeled_blocks: FileLabeledBlocks<'a>,
    cf_stack: Vec<AstCfTarget<'a>>,
    following_stack: Vec<(u32, u32)>,
    jump_targets: FileJumpTargets,
}

fn record_ast_jump<'a>(
    map: &mut AstExprCollect<'a>,
    span: zil_base::Span,
    label: Option<&'a str>,
    is_continue: bool,
) {
    let (Ok(js), Ok(je)) = (u32::try_from(span.start), u32::try_from(span.end)) else {
        return;
    };
    let target_idx = match label {
        None => map.cf_stack.iter().rposition(|t| t.is_loop),
        Some(lbl) => map.cf_stack.iter().rposition(|t| t.label == Some(lbl)),
    };
    let Some(idx) = target_idx else {
        return;
    };
    let target = &map.cf_stack[idx];
    let enclosing = map.cf_stack[..idx]
        .iter()
        .rev()
        .find(|t| t.start <= target.start && t.end >= target.end);
    map.jump_targets.insert(
        (span.file, js, je),
        AstJumpTarget {
            is_continue,
            target_start: target.start,
            target_end: target.end,
            enclosing_start: enclosing.map(|e| e.start),
            enclosing_end: enclosing.map(|e| e.end),
            following_siblings: target.following_siblings.clone(),
        },
    );
}

fn push_labeled_span<'a>(
    labeled_blocks: &mut FileLabeledBlocks<'a>,
    span: zil_base::Span,
    label: &'a str,
) {
    if let (Ok(start), Ok(end)) = (u32::try_from(span.start), u32::try_from(span.end)) {
        labeled_blocks
            .entry(span.file)
            .or_default()
            .push((start, end, label));
    }
}

fn collect_ast_field_selects<'a>(
    sources: &[&'a ast::Module],
) -> (
    FileFieldSelects<'a>,
    FileSerialBlocks,
    FileLabeledBlocks<'a>,
    FileJumpTargets,
) {
    let mut map = AstExprCollect {
        selects: HashMap::new(),
        serial_blocks: HashMap::new(),
        labeled_blocks: HashMap::new(),
        cf_stack: Vec::new(),
        following_stack: Vec::new(),
        jump_targets: HashMap::new(),
    };
    for m in sources {
        for item in &m.items {
            collect_item_selects(item, &mut map);
        }
    }
    (
        map.selects,
        map.serial_blocks,
        map.labeled_blocks,
        map.jump_targets,
    )
}

fn collect_item_selects<'a>(item: &'a ast::Item, map: &mut AstExprCollect<'a>) {
    match &item.kind {
        ast::ItemKind::Function(f) => collect_fn_selects(f, map),
        ast::ItemKind::Impl(imp) => {
            for member in &imp.members {
                collect_item_selects(member, map);
            }
        }
        ast::ItemKind::Aggregate(agg) => {
            for member in &agg.methods {
                collect_item_selects(member, map);
            }
        }
        ast::ItemKind::Trait(tr) => {
            for member in &tr.members {
                collect_item_selects(member, map);
            }
        }
        ast::ItemKind::Const(c) => {
            if let Some(v) = &c.value {
                let saved_cf = std::mem::take(&mut map.cf_stack);
                let saved_follow = std::mem::take(&mut map.following_stack);
                collect_expr_selects(v, map);
                map.cf_stack = saved_cf;
                map.following_stack = saved_follow;
            }
        }
        ast::ItemKind::Enum(_)
        | ast::ItemKind::Extern { .. }
        | ast::ItemKind::TypeAlias(_)
        | ast::ItemKind::Import(_)
        | ast::ItemKind::Meta(_) => {}
    }
}

fn collect_fn_selects<'a>(f: &'a ast::Function, map: &mut AstExprCollect<'a>) {
    let saved_cf = std::mem::take(&mut map.cf_stack);
    let saved_follow = std::mem::take(&mut map.following_stack);
    match &f.body {
        ast::FunctionBody::Block(b) => collect_block_selects(b, map),
        ast::FunctionBody::Expression(e) => collect_expr_selects(e, map),
        ast::FunctionBody::Declaration => {}
    }
    map.cf_stack = saved_cf;
    map.following_stack = saved_follow;
}

#[allow(clippy::wildcard_enum_match_arm)]
fn collect_block_selects<'a>(b: &'a ast::Block, map: &mut AstExprCollect<'a>) {
    // Only immediate statements participate in the source-order check. Targets filter by end offset.
    let saved_len = map.following_stack.len();
    for stmt in &b.statements {
        if !matches!(stmt.kind, ast::StmtKind::Defer(_))
            && let (Ok(ss), Ok(se)) = (u32::try_from(stmt.span.start), u32::try_from(stmt.span.end))
        {
            map.following_stack.push((ss, se));
        }
    }
    if let Some(tail) = &b.tail
        && let (Ok(ss), Ok(se)) = (u32::try_from(tail.span.start), u32::try_from(tail.span.end))
    {
        map.following_stack.push((ss, se));
    }
    for stmt in &b.statements {
        match &stmt.kind {
            ast::StmtKind::Binding { pattern, value, .. } => {
                collect_pattern_selects(pattern, map);
                collect_expr_selects(value, map);
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::CoalesceAssign { target, value }
            | ast::StmtKind::XorAssign { target, value } => {
                collect_expr_selects(target, map);
                collect_expr_selects(value, map);
            }
            ast::StmtKind::Discard(e) | ast::StmtKind::Expression { expr: e, .. } => {
                collect_expr_selects(e, map);
            }
            ast::StmtKind::Defer(body) => {
                let saved_cf = std::mem::take(&mut map.cf_stack);
                let saved_follow = std::mem::take(&mut map.following_stack);
                collect_block_selects(body, map);
                map.cf_stack = saved_cf;
                map.following_stack = saved_follow;
            }
            _ => {}
        }
    }
    map.following_stack.truncate(saved_len);
    if let Some(tail) = &b.tail {
        collect_expr_selects(tail, map);
    }
}

fn collect_pattern_selects<'a>(p: &'a ast::Pattern, map: &mut AstExprCollect<'a>) {
    match &p.kind {
        ast::PatternKind::Name(_) | ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
        ast::PatternKind::BindRef { pattern, .. }
        | ast::PatternKind::BindSome { pattern }
        | ast::PatternKind::Deref { pattern, .. }
        | ast::PatternKind::ErrorArm { pattern, .. } => {
            collect_pattern_selects(pattern, map);
        }
        ast::PatternKind::Tuple(ps) | ast::PatternKind::Constructor { arguments: ps, .. } => {
            for sub in ps {
                collect_pattern_selects(sub, map);
            }
        }
        ast::PatternKind::RecordConstructor { fields, .. } => {
            for f in fields {
                if let (Ok(start), Ok(end)) =
                    (u32::try_from(f.span.start), u32::try_from(f.span.end))
                {
                    map.selects
                        .entry(f.span.file)
                        .or_default()
                        .push((start, end, f.name.as_str()));
                }
                collect_pattern_selects(&f.pattern, map);
            }
        }
    }
}

fn collect_cond_selects<'a>(c: &'a ast::Condition, map: &mut AstExprCollect<'a>) {
    match c {
        ast::Condition::Expression(e) => collect_expr_selects(e, map),
        ast::Condition::Let { pattern, value } => {
            collect_pattern_selects(pattern, map);
            collect_expr_selects(value, map);
        }
    }
}

#[allow(clippy::wildcard_enum_match_arm)]
fn collect_expr_selects<'a>(e: &'a ast::Expr, map: &mut AstExprCollect<'a>) {
    match &e.kind {
        ast::ExprKind::Member { object, member } => {
            if let ast::MemberName::Name(name) = member
                && let (Ok(start), Ok(end)) =
                    (u32::try_from(e.span.start), u32::try_from(e.span.end))
            {
                map.selects
                    .entry(e.span.file)
                    .or_default()
                    .push((start, end, name.as_str()));
            }
            collect_expr_selects(object, map);
        }
        ast::ExprKind::ReceiverMember(name) => {
            if let (Ok(start), Ok(end)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                map.selects
                    .entry(e.span.file)
                    .or_default()
                    .push((start, end, name.as_str()));
            }
        }
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => {
            collect_expr_selects(left, map);
            collect_expr_selects(right, map);
        }
        ast::ExprKind::Match { value, arms } => {
            collect_expr_selects(value, map);
            for arm in arms {
                collect_pattern_selects(&arm.pattern, map);
                if let Some(g) = &arm.guard {
                    collect_expr_selects(g, map);
                }
                collect_expr_selects(&arm.body, map);
            }
        }
        ast::ExprKind::Not { expr: operand }
        | ast::ExprKind::Neg { expr: operand }
        | ast::ExprKind::Borrow { expr: operand, .. }
        | ast::ExprKind::Deref { expr: operand }
        | ast::ExprKind::Place { expr: operand, .. }
        | ast::ExprKind::AddrOf { expr: operand, .. }
        | ast::ExprKind::Propagate { expr: operand }
        | ast::ExprKind::Group(operand)
        | ast::ExprKind::Ascribed { value: operand, .. }
        | ast::ExprKind::TypeApply {
            callee: operand, ..
        } => collect_expr_selects(operand, map),
        ast::ExprKind::OptionalChain { expr, postfix } => {
            collect_expr_selects(expr, map);
            for step in postfix {
                match step {
                    ast::ChainStep::Member { member, span, .. } => {
                        if let ast::MemberName::Name(name) = member
                            && let (Ok(start), Ok(end)) =
                                (u32::try_from(span.start), u32::try_from(span.end))
                        {
                            map.selects.entry(span.file).or_default().push((
                                start,
                                end,
                                name.as_str(),
                            ));
                        }
                    }
                    ast::ChainStep::Index { index, .. } => collect_expr_selects(index, map),
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_selects(s, map);
                        }
                        if let Some(en) = end {
                            collect_expr_selects(en, map);
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_selects(&a.value, map);
                        }
                    }
                    _ => {}
                }
            }
        }
        ast::ExprKind::Call { callee, arguments } => {
            collect_expr_selects(callee, map);
            for a in arguments {
                collect_expr_selects(&a.value, map);
            }
        }
        ast::ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_selects(object, map);
            if let Some(s) = start {
                collect_expr_selects(s, map);
            }
            if let Some(en) = end {
                collect_expr_selects(en, map);
            }
        }
        ast::ExprKind::ArrayRepeat { value, length } => {
            collect_expr_selects(value, map);
            collect_expr_selects(length, map);
        }
        ast::ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_selects(condition, map);
            collect_block_selects(then_body, map);
            if let Some(eb) = else_body {
                collect_expr_selects(eb, map);
            }
        }
        ast::ExprKind::While {
            label,
            condition,
            body,
        } => {
            if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, body.span, lbl.as_str());
            }
            collect_cond_selects(condition, map);
            let pushed =
                if let (Ok(s), Ok(en)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                    let following_siblings = map
                        .following_stack
                        .iter()
                        .copied()
                        .filter(|&(ss, _)| ss >= en)
                        .collect();
                    map.cf_stack.push(AstCfTarget {
                        label: label.as_deref(),
                        is_loop: true,
                        start: s,
                        end: en,
                        following_siblings,
                    });
                    true
                } else {
                    false
                };
            let saved_follow = std::mem::take(&mut map.following_stack);
            collect_block_selects(body, map);
            map.following_stack = saved_follow;
            if pushed {
                map.cf_stack.pop();
            }
        }
        ast::ExprKind::For {
            label,
            pattern,
            iterable,
            body,
        } => {
            if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, body.span, lbl.as_str());
            }
            collect_pattern_selects(pattern, map);
            collect_expr_selects(iterable, map);
            let pushed =
                if let (Ok(s), Ok(en)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                    let following_siblings = map
                        .following_stack
                        .iter()
                        .copied()
                        .filter(|&(ss, _)| ss >= en)
                        .collect();
                    map.cf_stack.push(AstCfTarget {
                        label: label.as_deref(),
                        is_loop: true,
                        start: s,
                        end: en,
                        following_siblings,
                    });
                    true
                } else {
                    false
                };
            let saved_follow = std::mem::take(&mut map.following_stack);
            collect_block_selects(body, map);
            map.following_stack = saved_follow;
            if pushed {
                map.cf_stack.pop();
            }
        }
        ast::ExprKind::Loop { label, body } => {
            if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, body.span, lbl.as_str());
            }
            let pushed =
                if let (Ok(s), Ok(en)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                    let following_siblings = map
                        .following_stack
                        .iter()
                        .copied()
                        .filter(|&(ss, _)| ss >= en)
                        .collect();
                    map.cf_stack.push(AstCfTarget {
                        label: label.as_deref(),
                        is_loop: true,
                        start: s,
                        end: en,
                        following_siblings,
                    });
                    true
                } else {
                    false
                };
            let saved_follow = std::mem::take(&mut map.following_stack);
            collect_block_selects(body, map);
            map.following_stack = saved_follow;
            if pushed {
                map.cf_stack.pop();
            }
        }
        ast::ExprKind::Unsafe(body) => collect_block_selects(body, map),
        ast::ExprKind::Closure { body, .. } => {
            let saved_cf = std::mem::take(&mut map.cf_stack);
            let saved_follow = std::mem::take(&mut map.following_stack);
            collect_expr_selects(body, map);
            map.cf_stack = saved_cf;
            map.following_stack = saved_follow;
        }
        ast::ExprKind::SerialBlock { scope, body } => {
            if let (Ok(start), Ok(end)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                map.serial_blocks.entry(e.span.file).or_default().push((
                    start,
                    end,
                    scope.path.join("."),
                ));
            }
            collect_block_selects(body, map);
        }
        ast::ExprKind::Merge { label, body, .. } => {
            if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, body.span, lbl.as_str());
            }
            collect_block_selects(body, map);
        }
        ast::ExprKind::Block { label, block } => {
            let pushed = if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, block.span, lbl.as_str());
                if let (Ok(s), Ok(en)) = (u32::try_from(e.span.start), u32::try_from(e.span.end)) {
                    let following_siblings = map
                        .following_stack
                        .iter()
                        .copied()
                        .filter(|&(ss, _)| ss >= en)
                        .collect();
                    map.cf_stack.push(AstCfTarget {
                        label: Some(lbl.as_str()),
                        is_loop: false,
                        start: s,
                        end: en,
                        following_siblings,
                    });
                    true
                } else {
                    false
                }
            } else {
                false
            };
            collect_block_selects(block, map);
            if pushed {
                map.cf_stack.pop();
            }
        }
        ast::ExprKind::MetaBlock { label, block } => {
            if let Some(lbl) = label {
                push_labeled_span(&mut map.labeled_blocks, e.span, lbl.as_str());
                push_labeled_span(&mut map.labeled_blocks, block.span, lbl.as_str());
            }
            let saved_cf = std::mem::take(&mut map.cf_stack);
            let saved_follow = std::mem::take(&mut map.following_stack);
            collect_block_selects(block, map);
            map.cf_stack = saved_cf;
            map.following_stack = saved_follow;
        }
        ast::ExprKind::SyncBlock { block: body } => collect_block_selects(body, map),
        ast::ExprKind::Go { body, .. } => {
            let saved_cf = std::mem::take(&mut map.cf_stack);
            let saved_follow = std::mem::take(&mut map.following_stack);
            match body {
                ast::GoBody::Expr(ex) => collect_expr_selects(ex, map),
                ast::GoBody::Block(b) => collect_block_selects(b, map),
            }
            map.cf_stack = saved_cf;
            map.following_stack = saved_follow;
        }
        ast::ExprKind::Select { arms } => {
            for arm in arms {
                collect_expr_selects(&arm.candidate, map);
                collect_expr_selects(&arm.handler, map);
            }
        }
        ast::ExprKind::Return(Some(ex)) => {
            collect_expr_selects(ex, map);
        }
        ast::ExprKind::Break { label, value } => {
            if let Some(ex) = value {
                collect_expr_selects(ex, map);
            }
            record_ast_jump(map, e.span, label.as_deref(), false);
        }
        ast::ExprKind::Continue(label) => {
            record_ast_jump(map, e.span, label.as_deref(), true);
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            for x in xs {
                collect_expr_selects(x, map);
            }
        }
        ast::ExprKind::Record { base, fields, .. } => {
            if let Some(b) = base {
                collect_expr_selects(b, map);
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_selects(v, map);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{FileId, ModuleId, NodeId, SourceUnit, Span};
    use zil_ir::body::{
        AdtDef, AdtKind, Block, Body, FieldDef, FieldRef, FnRole, FnSig, Function,
        FunctionSourceMap, GenericArgs, Instruction, InstructionKind, IntTy, Local, LocalDecl,
        Module, Operand, ParamEnv, Place, Rvalue, SourceMap, SourceRelation, Terminator, TyKind,
        TyTable, VariantDef, VariantIdx,
    };

    fn dummy_pair_module(swapped_fields: bool) -> (Module, FieldRef) {
        let mut tys = TyTable::new();
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let (f0, f1) = if swapped_fields {
            ("b", "a")
        } else {
            ("a", "b")
        };
        let adt = tys.add_adt(AdtDef {
            name: "Pair".into(),
            kind: AdtKind::Record,
            type_params: 0,
            region_params: 0,
            variants: vec![VariantDef {
                name: "Pair".into(),
                fields: vec![
                    FieldDef {
                        name: f0.into(),
                        ty: i32_ty,
                        self_pool_field: None,
                    },
                    FieldDef {
                        name: f1.into(),
                        ty: i32_ty,
                        self_pool_field: None,
                    },
                ],
            }],
            user_drop: false,
            is_linear: false,
            not_send: false,
            not_share: false,
            scope_addr: None,
            min_align: None,
        });
        let args = tys.intern_args(GenericArgs {
            tys: Vec::new(),
            regions: Vec::new(),
        });
        let pair_ty = tys.intern(TyKind::Adt { adt, args });
        let field_ref = FieldRef {
            adt,
            variant: VariantIdx(0),
            field: FieldIdx(0),
            args,
        };
        let body = Body {
            param_count: 1,
            locals: vec![
                LocalDecl {
                    ty: pair_ty,
                    name: Some("p".into()),
                },
                LocalDecl {
                    ty: i32_ty,
                    name: None,
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: i32_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::Assign {
                        dest: Place::local(Local(1)),
                        value: Rvalue::Use(Operand::Copy(Place::local(Local(0)).field(field_ref))),
                    },
                    span: Span::new(FileId(0), 0, 0),
                }],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(1))),
                },
                terminator_span: Span::new(FileId(0), 0, 0),
            }],
        };
        let module = Module {
            target: Default::default(),
            tys,
            functions: vec![Function {
                name: "main".into(),
                sig: FnSig {
                    params: vec![pair_ty],
                    result: i32_ty,
                    type_params: 0,
                    region_params: 0,
                    role: FnRole::Normal,
                    resume_mode: zil_ir::body::ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body,
            }],
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        (module, field_ref)
    }

    #[test]
    fn ast_field_ordinal_mismatch_is_rejected() {
        let unit = SourceUnit {
            file_id: FileId(0),
            module_id: ModuleId(0),
            path: "ast_fidelity.zil".into(),
            text: "struct Pair { a: i32, b: i32 }\nfn main() -> i32 { return 0; }\n".into(),
        };
        let parsed = zil_syntax::parse(&unit).into_result().expect("parses");
        let (module, field_ref) = dummy_pair_module(true);
        let smap = SourceMap {
            functions: vec![FunctionSourceMap {
                function: FnId(0),
                declaration: NodeId(0),
                module_path: String::new(),
                declaration_span: Span::new(FileId(0), 0, 0),
                origin: zil_ir::body::FunctionOrigin::TopLevel,
                relations: vec![SourceRelation::FieldSelect {
                    node: NodeId(1),
                    field: field_ref,
                    at: OpLocation {
                        block: BlockId(0),
                        instruction: Some(0),
                    },
                }],
                spans: Vec::new(),
            }],
        };
        let err = check_fidelity(&module, &smap, &[&parsed])
            .expect_err("swapped field ordinal vs AST must be rejected");
        assert!(err.reason.contains("AST"));
    }

    #[test]
    fn missing_function_entry_in_source_map_is_rejected() {
        let (module, _) = dummy_pair_module(false);
        let empty = SourceMap::default();
        let err = check_fidelity(&module, &empty, &[])
            .expect_err("empty source map must be rejected for non-empty module");
        assert!(err.reason.contains("cover all functions"));
    }

    #[test]
    fn inverted_evaluation_order_is_rejected() {
        let (mut module, _) = dummy_pair_module(false);
        // Add a second instruction so positions 0 and 1 exist.
        let copy_inst = module.functions[0].body.blocks[0].instructions[0].clone();
        module.functions[0].body.blocks[0]
            .instructions
            .push(copy_inst);
        let smap = SourceMap {
            functions: vec![FunctionSourceMap {
                function: FnId(0),
                declaration: NodeId(0),
                module_path: String::new(),
                declaration_span: Span::new(FileId(0), 0, 0),
                origin: zil_ir::body::FunctionOrigin::TopLevel,
                relations: vec![
                    SourceRelation::Evaluation {
                        node: NodeId(42),
                        ordinal: 0,
                        at: OpLocation {
                            block: BlockId(0),
                            instruction: Some(1),
                        },
                    },
                    SourceRelation::Evaluation {
                        node: NodeId(42),
                        ordinal: 1,
                        at: OpLocation {
                            block: BlockId(0),
                            instruction: Some(0),
                        },
                    },
                ],
                spans: Vec::new(),
            }],
        };
        let err = check_fidelity(&module, &smap, &[])
            .expect_err("inverted evaluation order must be rejected");
        assert!(err.reason.contains("evaluation order"));
    }

    #[test]
    fn omitted_resource_drop_in_source_map_is_rejected() {
        let (mut module, _) = dummy_pair_module(false);
        module.functions[0].body.blocks[0]
            .instructions
            .push(Instruction {
                kind: InstructionKind::Drop {
                    place: Place::local(Local(0)),
                },
                span: Span::new(FileId(0), 0, 0),
            });
        let smap = SourceMap {
            functions: vec![FunctionSourceMap {
                function: FnId(0),
                declaration: NodeId(0),
                module_path: String::new(),
                declaration_span: Span::new(FileId(0), 0, 0),
                origin: zil_ir::body::FunctionOrigin::TopLevel,
                relations: Vec::new(),
                spans: Vec::new(),
            }],
        };
        let err = check_fidelity(&module, &smap, &[])
            .expect_err("omitted ResourceOp for Drop must be rejected");
        assert!(err.reason.contains("missing ResourceOp"));
    }

    #[test]
    fn parallel_fidelity_worker_panic_mid_chunk_never_accepts_unverified_remainder() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        const N: usize = 68;
        for workers in [2usize, 6usize] {
            for round in 0..4 {
                let main_tid = std::thread::current().id();
                let worker_panicked = AtomicBool::new(false);
                let panicked_chunk_start = AtomicUsize::new(usize::MAX);
                let bad_item_checked = AtomicBool::new(false);

                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_parallel_fidelity(N, workers, |idx| {
                        let is_main = std::thread::current().id() == main_tid;
                        if is_main && idx == 0 {
                            let deadline = Instant::now() + Duration::from_secs(2);
                            while !worker_panicked.load(Ordering::Acquire)
                                && Instant::now() < deadline
                            {
                                std::thread::yield_now();
                            }
                        }
                        if !is_main
                            && idx % 16 == 0
                            && !worker_panicked.swap(true, Ordering::AcqRel)
                        {
                            panicked_chunk_start.store(idx, Ordering::Release);
                            panic!("injected fidelity worker panic at idx {idx}");
                        }
                        let pstart = panicked_chunk_start.load(Ordering::Acquire);
                        if pstart != usize::MAX && idx == pstart + 5 {
                            bad_item_checked.store(true, Ordering::Release);
                            return Err(FidelityError {
                                function: FnId::from_index(idx),
                                reason: "corrupt source map in panicking chunk remainder",
                            });
                        }
                        Ok(())
                    })
                }));

                assert!(
                    worker_panicked.load(Ordering::Acquire),
                    "workers={workers} round={round}: spawned worker must execute and inject panic"
                );
                assert!(
                    !bad_item_checked.load(Ordering::Acquire),
                    "workers={workers} round={round}: error item in panicking worker's chunk tail must remain unverified"
                );
                assert!(
                    outcome.is_err(),
                    "workers={workers} round={round}: worker panic leaving unverified functions must never return Ok(())"
                );
            }
        }
    }

    #[test]
    fn parallel_fidelity_preserves_deterministic_lowest_index_error() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        const N: usize = 68;
        for workers in [2usize, 6usize] {
            let later_failed = AtomicBool::new(false);
            let err = run_parallel_fidelity(N, workers, |idx| {
                if idx == 52 {
                    later_failed.store(true, Ordering::Release);
                    return Err(FidelityError {
                        function: FnId::from_index(idx),
                        reason: "later fidelity error",
                    });
                }
                if idx == 21 {
                    let deadline = Instant::now() + Duration::from_millis(50);
                    while !later_failed.load(Ordering::Acquire) && Instant::now() < deadline {
                        std::thread::yield_now();
                    }
                    return Err(FidelityError {
                        function: FnId::from_index(idx),
                        reason: "earlier fidelity error",
                    });
                }
                Ok(())
            })
            .expect_err("parallel fidelity must reject invalid functions");
            assert_eq!(err.function, FnId(21));
            assert_eq!(err.reason, "earlier fidelity error");
        }
    }
}
