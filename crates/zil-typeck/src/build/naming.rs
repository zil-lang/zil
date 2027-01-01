use super::*;

/// Drops blocks unreachable from the entry and renumbers the rest.
pub(super) fn prune(blocks: Vec<Block>) -> (Vec<Block>, Vec<BlockId>) {
    if blocks.is_empty() {
        return (blocks, Vec::new());
    }
    let mut reachable = vec![false; blocks.len()];
    let mut stack = vec![0usize];
    while let Some(b) = stack.pop() {
        if std::mem::replace(&mut reachable[b], true) {
            continue;
        }
        for (_, t) in blocks[b].terminator.edges() {
            if !reachable[t.index()] {
                stack.push(t.index());
            }
        }
    }
    let mut remap = vec![BlockId(u32::MAX); blocks.len()];
    let mut n = 0;
    for (i, r) in reachable.iter().enumerate() {
        if *r {
            remap[i] = BlockId::from_index(n);
            n += 1;
        }
    }
    let map = |b: BlockId| remap[b.index()];
    let pruned = blocks
        .into_iter()
        .enumerate()
        .filter(|(i, _)| reachable[*i])
        .map(|(_, mut block)| {
            block.terminator = match block.terminator {
                Terminator::Goto { target } => Terminator::Goto {
                    target: map(target),
                },
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => Terminator::Switch {
                    discr,
                    arms: arms.into_iter().map(|(v, b)| (v, map(b))).collect(),
                    otherwise: map(otherwise),
                },
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    cancel,
                } => Terminator::Call {
                    callee,
                    args,
                    dest,
                    target: map(target),
                    cancel: cancel.map(map),
                },
                Terminator::Assert {
                    cond,
                    expected,
                    target,
                    trap,
                } => Terminator::Assert {
                    cond,
                    expected,
                    target: map(target),
                    trap,
                },
                t @ (Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_)) => {
                    t
                }
            };
            block
        })
        .collect();
    (pruned, remap)
}

pub(super) fn build_fn_source_map(
    function: FnId,
    module_path: String,
    decl_span: Span,
    origin: zil_ir::body::FunctionOrigin,
    body: &Body,
    eval_rels: Vec<SourceRelation>,
) -> FunctionSourceMap {
    let mut relations = eval_rels;
    let mut spans = Vec::new();
    let decl_start = u32::try_from(decl_span.start).unwrap_or(u32::MAX);
    for (idx, decl) in body.locals.iter().enumerate() {
        if decl.name.is_some() {
            relations.push(SourceRelation::Binding {
                node: NodeId(decl_start.saturating_add(idx as u32)),
                local: Local::from_index(idx),
            });
        }
    }
    for (bi, block) in body.blocks.iter().enumerate() {
        let block_id = BlockId::from_index(bi);
        for (ii, inst) in block.instructions.iter().enumerate() {
            let at = OpLocation {
                block: block_id,
                instruction: Some(ii as u32),
            };
            spans.push((at, inst.span));
            let inst_start = u32::try_from(inst.span.start).unwrap_or(u32::MAX);
            for access in inst.kind.accesses() {
                for proj in &access.place.projections {
                    if let Projection::Field(field) = *proj {
                        relations.push(SourceRelation::FieldSelect {
                            node: NodeId(inst_start),
                            field,
                            at,
                        });
                    }
                }
            }
            if matches!(
                inst.kind,
                InstructionKind::Drop { .. } | InstructionKind::Abandon { .. }
            ) {
                relations.push(SourceRelation::ResourceOp {
                    node: NodeId(inst_start),
                    at,
                });
            }
        }
        let term_at = OpLocation {
            block: block_id,
            instruction: None,
        };
        spans.push((term_at, block.terminator_span));
        let term_start = u32::try_from(block.terminator_span.start).unwrap_or(u32::MAX);
        for access in block.terminator.accesses() {
            for proj in &access.place.projections {
                if let Projection::Field(field) = *proj {
                    relations.push(SourceRelation::FieldSelect {
                        node: NodeId(term_start),
                        field,
                        at: term_at,
                    });
                }
            }
        }
        if matches!(
            block.terminator,
            Terminator::Call {
                callee: Callee::Intrinsic(_),
                ..
            }
        ) {
            relations.push(SourceRelation::ResourceOp {
                node: NodeId(term_start),
                at: term_at,
            });
        }
    }
    FunctionSourceMap {
        function,
        module_path,
        declaration: NodeId(decl_start),
        declaration_span: decl_span,
        origin,
        relations,
        spans,
    }
}

/// Evaluates a compile-time expression of type `Type` through the full
/// `zil-solve -> zil-check -> zil-interp` pipeline and recovers its interned
/// `Ty` identity.
#[allow(clippy::too_many_arguments)]
pub fn eval_ct_type_expr<'a>(
    items: &Items<'a>,
    types: &mut Types,
    thir: &mut [Option<Rc<ThirFn>>],
    owner_fn: FnRef,
    locals: &[LocalInfo],
    inner: &Expr,
    diags: &mut Vec<Diagnostic>,
    limits: Limits,
    ct: &mut dyn ConstEvaluator,
    span: Span,
) -> Option<Ty> {
    let mut ct_mono = Mono::new_with_store(
        items,
        types,
        ThirStore::Mutable(thir),
        Vec::new(),
        None,
        diags,
        limits,
        None,
    );
    ct_mono.is_ct_eval = true;
    ct_mono.reinferring.push(owner_fn);
    ct_mono.lower_foreigns();
    let result = ct_mono.lower_ty(inner.ty, span)?;
    let sig = FnSig {
        params: Vec::new(),
        result,
        type_params: 0,
        region_params: 0,
        role: FnRole::Normal,
        resume_mode: ResumeMode::Local,
        state_contracts: Vec::new(),
    };
    let synthetic_thir = ThirFn {
        locals: locals.to_vec(),
        params: Vec::new(),
        body: Expr {
            kind: ExprKind::Return(Some(Box::new(inner.clone()))),
            ty: inner.ty,
            span,
        },
        closures: Vec::new(),
        opaque_return: None,
        opaque_return_ty: None,
    };
    let mut b = Builder::new(
        &mut ct_mono,
        owner_fn,
        &synthetic_thir,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        sig.clone(),
    );
    b.function(&synthetic_thir);
    let failed = b.failed;
    let (body, _) = b.finish();
    if failed {
        return None;
    }
    let entry = FnId::from_index(ct_mono.module.functions.len());
    ct_mono.module.functions.push(Function {
        name: "$ct_type_eval".to_string(),
        sig,
        body,
    });
    ct_mono.run();
    let ct_module = std::mem::take(&mut ct_mono.module);
    drop(ct_mono);
    match ct.eval(ct_module, entry, span) {
        Ok(CtValue::Int {
            ty: IntTy::U32,
            bits,
        }) => {
            let idx = bits as usize;
            if idx < types.len() {
                Some(Ty(idx as u32))
            } else {
                diags.push(diag::error(
                    diag::TYPE_INFERENCE,
                    span,
                    "compile-time Type evaluation returned an invalid type identity",
                ));
                None
            }
        }
        Ok(_) => {
            diags.push(diag::error(
                diag::TYPE_MISMATCH,
                span,
                "compile-time type expression `#(...)` must evaluate to a `Type` value",
            ));
            None
        }
        Err(d) => {
            diags.push(d);
            None
        }
    }
}

/// Formats a deterministic, order-independent, bounded-length canonical tag for
/// a generic function's concrete type arguments (e.g. `::<g0.Rec0__h0123456789abcdef>`).
///
/// The 64-bit SHA-256 suffix is computed over the COMPLETE untruncated type
/// structure (never stopping at depth 16); only the short human-readable prefix
/// is bounded for symbol compactness.
pub(crate) fn format_mono_args_tag(types: &Types, items: &Items<'_>, args: &[Ty]) -> String {
    let mut hasher = zil_base::FingerprintBuilder::new();
    hasher.update(b"zil-mono-args-v1\0");
    hasher.update(&(args.len() as u64).to_le_bytes());
    for &arg in args {
        hash_canonical_ty(types, items, arg, &mut hasher, 0);
    }
    let hex = hasher.digest().to_hex();

    let mut display = String::with_capacity(64);
    for (idx, &arg) in args.iter().enumerate() {
        if idx > 0 {
            display.push(',');
        }
        format_mono_ty(types, items, arg, &mut display, 0, 8);
    }
    // Keep a short readable prefix (bounded to 40 chars) plus the full-structure
    // 64-bit SHA-256 suffix so LLVM/COFF/ELF symbol names stay compact and collision-free.
    let mut prefix = String::with_capacity(40);
    for ch in display.chars() {
        if prefix.len() >= 40 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            prefix.push(ch);
        } else {
            prefix.push('_');
        }
    }
    format!("::<{prefix}__h{}>", &hex[..16])
}

/// Formats an order-independent canonical symbol label for any concrete type
/// (used for non-ADT trait impl method names so interner `Ty(N)` IDs never leak).
pub(crate) fn format_canonical_ty_label(types: &Types, items: &Items<'_>, ty: Ty) -> String {
    let mut display = String::with_capacity(32);
    format_mono_ty(types, items, ty, &mut display, 0, 8);
    let mut hasher = zil_base::FingerprintBuilder::new();
    hasher.update(b"zil-impl-target-v1\0");
    hash_canonical_ty(types, items, ty, &mut hasher, 0);
    let hex = hasher.digest().to_hex();
    let mut clean = String::with_capacity(display.len().min(32));
    for ch in display.chars() {
        if clean.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            clean.push(ch);
        } else {
            clean.push('_');
        }
    }
    if display.len() <= 32
        && display
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        clean
    } else {
        format!("{clean}__h{}", &hex[..12])
    }
}

pub(super) fn hash_canonical_ty(
    types: &Types,
    items: &Items<'_>,
    ty: Ty,
    h: &mut zil_base::FingerprintBuilder,
    depth: u16,
) {
    // Generous structural ceiling (never truncates normal or deep generic chains).
    if depth >= 1024 {
        h.update(&[0xff]);
        return;
    }
    let next = depth + 1;
    match types.data(ty) {
        TyData::Unit => h.update(&[1]),
        TyData::Bool => h.update(&[2]),
        TyData::Never => h.update(&[3]),
        TyData::Int(i) => {
            h.update(&[4]);
            h.update(format!("{i:?}").as_bytes());
            h.update(&[0]);
        }
        TyData::Float(f) => {
            h.update(&[5]);
            h.update(format!("{f:?}").as_bytes());
            h.update(&[0]);
        }
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            h.update(&[6]);
            let name = &items.adt(*adt).name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&(regions.len() as u32).to_le_bytes());
            for r in regions {
                match r {
                    Some(id) => {
                        h.update(&[1]);
                        h.update(&id.to_le_bytes());
                    }
                    None => h.update(&[0]),
                }
            }
            h.update(&(scope_addrs.len() as u32).to_le_bytes());
            for sa in scope_addrs {
                h.update(format!("{sa:?}").as_bytes());
                h.update(&[0]);
            }
            h.update(&(args.len() as u32).to_le_bytes());
            for a in args {
                hash_canonical_ty(types, items, *a, h, next);
            }
        }
        TyData::Tuple(elems) => {
            h.update(&[7]);
            h.update(&(elems.len() as u32).to_le_bytes());
            for e in elems {
                hash_canonical_ty(types, items, *e, h, next);
            }
        }
        TyData::Union { members: elems, .. } => {
            h.update(&[8]);
            h.update(&(elems.len() as u32).to_le_bytes());
            for e in elems {
                hash_canonical_ty(types, items, *e, h, next);
            }
        }
        TyData::Array { element, length } => {
            h.update(&[9]);
            h.update(&length.to_le_bytes());
            hash_canonical_ty(types, items, *element, h, next);
        }
        TyData::Slice(elem) => {
            h.update(&[10]);
            hash_canonical_ty(types, items, *elem, h, next);
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            h.update(&[11, u8::from(*mutable)]);
            match region {
                Some(r) => {
                    h.update(&[1]);
                    h.update(&r.to_le_bytes());
                }
                None => h.update(&[0]),
            }
            hash_canonical_ty(types, items, *pointee, h, next);
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            h.update(&[31]);
            match scope {
                Some(r) => {
                    h.update(&[1]);
                    h.update(&r.to_le_bytes());
                }
                None => h.update(&[0]),
            }
            h.update(format!("{addr:?}").as_bytes());
            h.update(&[0]);
            hash_canonical_ty(types, items, *pointee, h, next);
        }
        TyData::RawPtr { write, pointee } => {
            h.update(&[30, u8::from(*write)]);
            hash_canonical_ty(types, items, *pointee, h, next);
        }
        TyData::Opaque(op) => {
            h.update(&[14]);
            match op {
                OpaqueKind::Mutex(e) => {
                    h.update(&[3]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::MutexGuard(e) => {
                    h.update(&[4]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::ForeignHandle => h.update(&[8]),
                OpaqueKind::ForeignCallback { params, result } => {
                    h.update(&[9]);
                    h.update(&(params.len() as u32).to_le_bytes());
                    for p in params {
                        hash_canonical_ty(types, items, *p, h, next);
                    }
                    hash_canonical_ty(types, items, *result, h, next);
                }
                OpaqueKind::SyncCell(k) => {
                    h.update(&[10]);
                    h.update(format!("{k:?}").as_bytes());
                    h.update(&[0]);
                }
                OpaqueKind::CVoid => h.update(&[11]),
                OpaqueKind::ScopeArena(addr) => {
                    h.update(&[12]);
                    h.update(format!("{addr:?}").as_bytes());
                    h.update(&[0]);
                }
                OpaqueKind::Pool(e) => {
                    h.update(&[13]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::Vec(e) => {
                    h.update(&[16]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::VecIntoIter(e) => {
                    h.update(&[21]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::Cell(e) => {
                    h.update(&[15]);
                    hash_canonical_ty(types, items, *e, h, next);
                }
                OpaqueKind::PoolKey(scope) => {
                    h.update(&[14]);
                    match scope {
                        Some(r) => {
                            h.update(&[1]);
                            h.update(&r.to_le_bytes());
                        }
                        None => h.update(&[0]),
                    }
                }
                OpaqueKind::AsyncTaskScope(scope) => {
                    h.update(&[16]);
                    match scope {
                        Some(r) => {
                            h.update(&[1]);
                            h.update(&r.to_le_bytes());
                        }
                        None => h.update(&[0]),
                    }
                }
                OpaqueKind::AsyncTask { region, result } => {
                    h.update(&[17]);
                    match region {
                        Some(r) => {
                            h.update(&[1]);
                            h.update(&r.to_le_bytes());
                        }
                        None => h.update(&[0]),
                    }
                    hash_canonical_ty(types, items, *result, h, next);
                }
                OpaqueKind::AsyncTaskGroup => {
                    h.update(&[18]);
                }
                OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                } => {
                    h.update(&[19]);
                    match region {
                        Some(r) => {
                            h.update(&[1]);
                            h.update(&r.to_le_bytes());
                        }
                        None => h.update(&[0]),
                    }
                    h.update(&target_fn.0.to_le_bytes());
                    h.update(&(type_args.len() as u32).to_le_bytes());
                    for t in type_args {
                        hash_canonical_ty(types, items, *t, h, next);
                    }
                    h.update(&(params.len() as u32).to_le_bytes());
                    for p in params {
                        hash_canonical_ty(types, items, *p, h, next);
                    }
                    hash_canonical_ty(types, items, *result, h, next);
                }
            }
        }
        TyData::ErrorUnion { ok, err } => {
            h.update(&[15]);
            hash_canonical_ty(types, items, *err, h, next);
            hash_canonical_ty(types, items, *ok, h, next);
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            h.update(&[16, u8::from(*requires_trust), u8::from(*sync_only)]);
            h.update(&(params.len() as u32).to_le_bytes());
            for p in params {
                hash_canonical_ty(types, items, *p, h, next);
            }
            hash_canonical_ty(types, items, *result, h, next);
        }
        TyData::Closure {
            owner,
            id,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            ..
        } => {
            h.update(&[17]);
            let name = &items.func(*owner).name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&id.0.to_le_bytes());
            h.update(format!("{kind:?}").as_bytes());
            h.update(&[0]);
            h.update(&(owner_args.len() as u32).to_le_bytes());
            for a in owner_args {
                hash_canonical_ty(types, items, *a, h, next);
            }
            h.update(&(owner_scope_addrs.len() as u32).to_le_bytes());
            for sa in owner_scope_addrs {
                let tag: u8 = match sa {
                    ScopeAddr::Native => 0,
                    ScopeAddr::U32 => 1,
                    ScopeAddr::U16 => 2,
                };
                h.update(&[tag]);
            }
            h.update(&(owner_scope_eq.len() as u32).to_le_bytes());
            for &eq in owner_scope_eq {
                h.update(&eq.to_le_bytes());
            }
        }
        TyData::ImplCallable {
            owner,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            ..
        } => {
            h.update(&[18]);
            let name = &items.func(*owner).name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(format!("{kind:?}").as_bytes());
            h.update(&[0]);
            h.update(&(owner_args.len() as u32).to_le_bytes());
            for a in owner_args {
                hash_canonical_ty(types, items, *a, h, next);
            }
            h.update(&(owner_scope_addrs.len() as u32).to_le_bytes());
            for sa in owner_scope_addrs {
                let tag: u8 = match sa {
                    ScopeAddr::Native => 0,
                    ScopeAddr::U32 => 1,
                    ScopeAddr::U16 => 2,
                };
                h.update(&[tag]);
            }
            h.update(&(owner_scope_eq.len() as u32).to_le_bytes());
            for &eq in owner_scope_eq {
                h.update(&eq.to_le_bytes());
            }
        }
        TyData::OpaqueReturn { owner, owner_args } => {
            h.update(&[30]);
            let name = &items.func(*owner).name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&(owner_args.len() as u32).to_le_bytes());
            for a in owner_args {
                hash_canonical_ty(types, items, *a, h, next);
            }
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            ..
        } => {
            h.update(&[19]);
            let name = &items.traits[trait_ref.0 as usize].name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&(trait_args.len() as u32).to_le_bytes());
            for a in trait_args {
                hash_canonical_ty(types, items, *a, h, next);
            }
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            h.update(&[28]);
            let kb = match kind {
                zil_ir::body::ClosureKind::Fn => 0u8,
                zil_ir::body::ClosureKind::FnMut => 1u8,
                zil_ir::body::ClosureKind::FnOnce => 2u8,
            };
            h.update(&[kb]);
            h.update(&(params.len() as u32).to_le_bytes());
            for p in params {
                hash_canonical_ty(types, items, *p, h, next);
            }
            hash_canonical_ty(types, items, *result, h, next);
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            context,
            ..
        } => {
            h.update(&[20]);
            let name = &items.traits[trait_ref.0 as usize].name;
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
            h.update(&(trait_args.len() as u32).to_le_bytes());
            for a in trait_args {
                hash_canonical_ty(types, items, *a, h, next);
            }
            match context {
                Some(ctx) => {
                    h.update(&[1]);
                    hash_canonical_ty(types, items, *ctx, h, next);
                }
                None => h.update(&[0]),
            }
        }
        TyData::Param(p) => {
            h.update(&[21]);
            h.update(&p.to_le_bytes());
        }
        TyData::SelfParam => h.update(&[22]),
        TyData::Assoc { base, name, .. } => {
            h.update(&[23]);
            hash_canonical_ty(types, items, *base, h, next);
            h.update(&(name.len() as u32).to_le_bytes());
            h.update(name.as_bytes());
        }
        TyData::ArrayConst { element, length } => {
            h.update(&[24]);
            hash_canonical_ty(types, items, *element, h, next);
            hash_canonical_ty(types, items, *length, h, next);
        }
        TyData::ConstParam(p) => {
            h.update(&[25]);
            h.update(&p.to_le_bytes());
        }
        TyData::ConstU32(v) => {
            h.update(&[26]);
            h.update(&v.to_le_bytes());
        }
        TyData::Type => h.update(&[27]),
        TyData::Var(v) => {
            h.update(&[28]);
            h.update(format!("{v:?}").as_bytes());
            h.update(&[0]);
        }
        TyData::Error => h.update(&[29]),
    }
}

pub(super) fn format_mono_ty(
    types: &Types,
    items: &Items<'_>,
    ty: Ty,
    out: &mut String,
    depth: u8,
    max_depth: u8,
) {
    if depth > max_depth {
        out.push_str("...");
        return;
    }
    match types.data(ty) {
        TyData::Unit => out.push_str("unit"),
        TyData::Bool => out.push_str("bool"),
        TyData::Never => out.push_str("never"),
        TyData::Int(i) => out.push_str(&format!("{i:?}")),
        TyData::Float(f) => out.push_str(&format!("{f:?}")),
        TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs,
        } => {
            out.push_str(&items.adt(*adt).name);
            if !args.is_empty() || !regions.is_empty() {
                out.push('<');
                for (i, r) in regions.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    match r {
                        Some(id) => out.push_str(&format!("'r{id}")),
                        None => out.push_str("'_"),
                    }
                }
                for (i, a) in args.iter().enumerate() {
                    if i > 0 || !regions.is_empty() {
                        out.push(',');
                    }
                    format_mono_ty(types, items, *a, out, depth + 1, max_depth);
                }
                out.push('>');
            }
            if !scope_addrs.is_empty() {
                let resolved: Vec<ScopeAddr> = scope_addrs
                    .iter()
                    .map(|s| resolve_scope_addr_spec(*s, &[]))
                    .collect();
                out.push_str(&format_scope_addr_tag(&resolved));
            }
        }
        TyData::Tuple(elems) => {
            out.push_str("tup(");
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
            }
            out.push(')');
        }
        TyData::Union { members: elems, .. } => {
            out.push_str("union(");
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
            }
            out.push(')');
        }
        TyData::Array { element, length } => {
            out.push_str("arr[");
            format_mono_ty(types, items, *element, out, depth + 1, max_depth);
            out.push_str(&format!(";{length}]"));
        }
        TyData::Slice(elem) => {
            out.push_str("slice[");
            format_mono_ty(types, items, *elem, out, depth + 1, max_depth);
            out.push(']');
        }
        TyData::Ref {
            region,
            mutable,
            pointee,
        } => {
            out.push('&');
            if let Some(r) = region {
                out.push_str(&format!("r{r}_"));
            }
            if *mutable {
                out.push_str("mut_");
            }
            format_mono_ty(types, items, *pointee, out, depth + 1, max_depth);
        }
        TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } => {
            out.push_str("scope_ptr_");
            if let Some(r) = scope {
                out.push_str(&format!("r{r}_"));
            }
            match resolve_scope_addr_spec(*addr, &[]) {
                ScopeAddr::Native => {}
                ScopeAddr::U32 => out.push_str("u32_"),
                ScopeAddr::U16 => out.push_str("u16_"),
            }
            format_mono_ty(types, items, *pointee, out, depth + 1, max_depth);
        }
        TyData::RawPtr { write, pointee } => {
            out.push_str(if *write { "raw_mut_" } else { "raw_const_" });
            format_mono_ty(types, items, *pointee, out, depth + 1, max_depth);
        }
        TyData::Opaque(op) => match op {
            OpaqueKind::CVoid => out.push_str("c_void"),
            OpaqueKind::Mutex(e) => {
                out.push_str("Mutex<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::MutexGuard(e) => {
                out.push_str("MutexGuard<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::ForeignHandle => out.push_str("ForeignHandle"),
            OpaqueKind::ForeignCallback { params, result } => {
                out.push_str("ForeignCallback(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    format_mono_ty(types, items, *p, out, depth + 1, max_depth);
                }
                out.push_str(")->");
                format_mono_ty(types, items, *result, out, depth + 1, max_depth);
            }
            OpaqueKind::SyncCell(k) => out.push_str(&format!("SyncCell<{k:?}>")),
            OpaqueKind::ScopeArena(a) => out.push_str(&format!("ScopeArena<{a:?}>")),
            OpaqueKind::Pool(e) => {
                out.push_str("Pool<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::Vec(e) => {
                out.push_str("Vec<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::VecIntoIter(e) => {
                out.push_str("VecIntoIter<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::Cell(e) => {
                out.push_str("Cell<");
                format_mono_ty(types, items, *e, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::PoolKey(s) => match s {
                Some(r) => out.push_str(&format!("Key<r{r}>")),
                None => out.push_str("Key"),
            },
            OpaqueKind::AsyncTaskScope(s) => match s {
                Some(r) => out.push_str(&format!("AsyncTaskScope<r{r}>")),
                None => out.push_str("AsyncTaskScope"),
            },
            OpaqueKind::AsyncTask { region, result } => {
                match region {
                    Some(r) => out.push_str(&format!("Task<r{r},")),
                    None => out.push_str("Task<,"),
                }
                format_mono_ty(types, items, *result, out, depth + 1, max_depth);
                out.push('>');
            }
            OpaqueKind::AsyncTaskGroup => out.push_str("TaskGroup"),
            OpaqueKind::AsyncTaskReservation { region, result, .. } => {
                match region {
                    Some(r) => out.push_str(&format!("TaskReservation<r{r},")),
                    None => out.push_str("TaskReservation<,"),
                }
                format_mono_ty(types, items, *result, out, depth + 1, max_depth);
                out.push('>');
            }
        },
        TyData::ErrorUnion { ok, err } => {
            out.push_str("err(");
            format_mono_ty(types, items, *err, out, depth + 1, max_depth);
            out.push('!');
            format_mono_ty(types, items, *ok, out, depth + 1, max_depth);
            out.push(')');
        }
        TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        } => {
            out.push_str("fn(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                format_mono_ty(types, items, *p, out, depth + 1, max_depth);
            }
            out.push_str(")->");
            format_mono_ty(types, items, *result, out, depth + 1, max_depth);
            if *sync_only || *requires_trust {
                out.push_str(" with ");
                if *sync_only {
                    out.push_str("sync");
                    if *requires_trust {
                        out.push(',');
                    }
                }
                if *requires_trust {
                    out.push_str("trust");
                }
            }
        }
        TyData::Closure {
            owner,
            id,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            ..
        } => {
            out.push_str(&format!(
                "cl({}#{}#{:?}",
                items.func(*owner).name,
                id.0,
                kind
            ));
            for a in owner_args {
                out.push(',');
                format_mono_ty(types, items, *a, out, depth + 1, max_depth);
            }
            if !owner_scope_addrs.is_empty() {
                out.push_str(&format_scope_addr_tag(owner_scope_addrs));
            }
            if !owner_scope_eq.is_empty() {
                out.push_str(&format_scope_eq_tag(owner_scope_eq));
            }
            out.push(')');
        }
        TyData::ImplCallable {
            owner,
            owner_args,
            owner_scope_addrs,
            owner_scope_eq,
            kind,
            ..
        } => {
            out.push_str(&format!("impl_fn({}#{:?}", items.func(*owner).name, kind));
            for a in owner_args {
                out.push(',');
                format_mono_ty(types, items, *a, out, depth + 1, max_depth);
            }
            if !owner_scope_addrs.is_empty() {
                out.push_str(&format_scope_addr_tag(owner_scope_addrs));
            }
            if !owner_scope_eq.is_empty() {
                out.push_str(&format_scope_eq_tag(owner_scope_eq));
            }
            out.push(')');
        }
        TyData::OpaqueReturn { owner, owner_args } => {
            out.push_str(&format!("opaque_ret({}", items.func(*owner).name));
            for a in owner_args {
                out.push(',');
                format_mono_ty(types, items, *a, out, depth + 1, max_depth);
            }
            out.push(')');
        }
        TyData::Dyn {
            trait_ref,
            trait_args,
            ..
        } => {
            out.push_str("dyn<");
            out.push_str(&items.traits[trait_ref.0 as usize].name);
            for a in trait_args {
                out.push(',');
                format_mono_ty(types, items, *a, out, depth + 1, max_depth);
            }
            out.push('>');
        }
        TyData::DynCallable {
            kind,
            params,
            result,
        } => {
            let label = match kind {
                zil_ir::body::ClosureKind::Fn => "dyn_Fn^",
                zil_ir::body::ClosureKind::FnMut => "dyn_Fn~",
                zil_ir::body::ClosureKind::FnOnce => "dyn_Fn",
            };
            out.push_str(label);
            out.push('(');
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                format_mono_ty(types, items, *p, out, depth + 1, max_depth);
            }
            out.push_str(")->");
            format_mono_ty(types, items, *result, out, depth + 1, max_depth);
        }
        TyData::BoxDyn {
            trait_ref,
            trait_args,
            context,
            ..
        } => {
            out.push_str("OwnedDyn<");
            out.push_str(&items.traits[trait_ref.0 as usize].name);
            for a in trait_args {
                out.push(',');
                format_mono_ty(types, items, *a, out, depth + 1, max_depth);
            }
            if let Some(ctx) = context {
                out.push(';');
                format_mono_ty(types, items, *ctx, out, depth + 1, max_depth);
            }
            out.push('>');
        }
        TyData::Param(p) => out.push_str(&format!("P{p}")),
        TyData::SelfParam => out.push_str("Self"),
        TyData::Assoc { base, name, .. } => {
            format_mono_ty(types, items, *base, out, depth + 1, max_depth);
            out.push('.');
            out.push_str(name);
        }
        TyData::ArrayConst { element, length } => {
            out.push_str("arrc[");
            format_mono_ty(types, items, *element, out, depth + 1, max_depth);
            out.push(';');
            format_mono_ty(types, items, *length, out, depth + 1, max_depth);
            out.push(']');
        }
        TyData::ConstParam(p) => out.push_str(&format!("CP{p}")),
        TyData::ConstU32(v) => out.push_str(&format!("C{v}")),
        TyData::Type => out.push_str("Type"),
        TyData::Var(v) => out.push_str(&format!("{v:?}")),
        TyData::Error => out.push_str("Err"),
    }
}

#[cfg(test)]
mod mono_naming_tests {
    use super::*;
    use crate::ModuleInput;

    #[test]
    pub(super) fn deep_nested_generics_beyond_depth_16_produce_distinct_mono_tags() {
        let mut types = Types::default();
        let items = Items {
            modules: Vec::new(),
            mod_by_path: HashMap::new(),
            fns: Vec::new(),
            adts: Vec::new(),
            foreigns: Vec::new(),
            traits: Vec::new(),
            trait_impls: Vec::new(),
            inherent_impls: Vec::new(),
            adt_kinds: Vec::new(),
            adt_names: Vec::new(),
            adt_implicit_scope: Vec::new(),
            adt_scope_addrs: Vec::new(),
            consts: Vec::new(),
        };
        let mut t_a = types.intern(TyData::Int(IntTy::I32));
        let mut t_b = types.intern(TyData::Int(IntTy::I64));
        for _ in 0..20 {
            t_a = types.intern(TyData::Tuple(vec![t_a]));
            t_b = types.intern(TyData::Tuple(vec![t_b]));
        }
        let tag_a = format_mono_args_tag(&types, &items, &[t_a]);
        let tag_b = format_mono_args_tag(&types, &items, &[t_b]);
        assert_ne!(
            tag_a, tag_b,
            "types differing only at depth 20 must hash to distinct mono tags"
        );
    }

    #[test]
    fn non_adt_trait_impl_uses_canonical_type_name_not_ty_debug_id() {
        let src = r#"
trait Marker {
  fn tag(self: Self) -> i32;
}
impl Marker for i64 {
  fn tag(self: i64) -> i32 { return 7; }
}
impl Marker for bool {
  fn tag(self: bool) -> i32 { return 9; }
}
fn main() -> i32 {
  let x: i64 = 1;
  let b: bool = true;
  return x.tag() + b.tag();
}
"#;
        let unit =
            zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "main.zil", src);
        let ast = zil_syntax::parse(&unit).into_result().expect("parse");
        let lowered = crate::lower_program(
            &[ModuleInput {
                path: "main".to_string(),
                ast: &ast,
                resolved_imports: None,
            }],
            crate::Limits::default(),
            None,
        )
        .expect("lower");
        let impl_names: Vec<&str> = lowered
            .module
            .functions
            .iter()
            .map(|f| f.name.as_str())
            .filter(|n| n.contains("Marker::tag"))
            .collect();
        assert_eq!(
            impl_names.len(),
            2,
            "expected 2 trait impls: {impl_names:?}"
        );
        for name in &impl_names {
            assert!(
                !name.contains("Ty("),
                "non-ADT trait impl name must not leak internal Ty(N) ID: {name}"
            );
        }
        assert!(
            impl_names.iter().any(|n| n.contains("I64")),
            "expected canonical I64 impl name: {impl_names:?}"
        );
        assert!(
            impl_names.iter().any(|n| n.contains("bool")),
            "expected canonical bool impl name: {impl_names:?}"
        );
    }
}
