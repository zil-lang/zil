//! Shared Symbolic State Primitives (`SymEnv`, `ProphecyStore`, `DomainHeap`) & Exact IR Identity Resolution.
//!
//! All symbolic CFG execution, ordinary `#spec` verification, inline `#assert`/`#invariant`/`#proof`
//! verification, checked arithmetic `no_trap` verification, and `#protocol` verification have been
//! unified into the SINGLE engine [`crate::sym_exec`] backed by [`crate::expr`] (R1–R8).
//!
//! Legacy duplicate execution paths previously in this file (`verify_function_spec_body_ir`,
//! `collect_symbolic_return_paths`, `summarize_vec_counting_loop`, `verify_checked_arith_no_trap`,
//! `verify_inline_function_statements`, `check_inline_assertion`, and `encode_formal_in_env`) have
//! been deleted.

use crate::ledger::VerificationLevel;
use crate::smt::{SmtSolver, smt_trunc_div, smt_trunc_rem, smt_wrap_int_for_width};
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    AdtId, BinOp, ConstValue, FieldIdx, FloatTy, Function, IntTy, IntrinsicOp, Local,
    Module as IrModule, OpaqueTy, Operand, Place, PlaceRoot, Projection, Rvalue, SyncCellKind,
    TyId, TyKind, TyTable, UnOp,
};

// ---- Creusot Borrow-Identity Prophecy Model ---------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BorrowId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProphecyBorrow {
    pub id: BorrowId,
    pub parent: Option<BorrowId>,
    pub cur_sym: String,
    pub fin_sym: String,
    pub resolved: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ProphecyStore {
    next_id: u32,
    borrows: BTreeMap<BorrowId, ProphecyBorrow>,
    constraints: Vec<String>,
}

impl ProphecyStore {
    pub fn open_borrow(&mut self, cur_sym: String, parent: Option<BorrowId>) -> BorrowId {
        let id = BorrowId(self.next_id);
        self.next_id += 1;
        let fin_sym = format!("fin_b{}", id.0);
        self.borrows.insert(
            id,
            ProphecyBorrow {
                id,
                parent,
                cur_sym,
                fin_sym,
                resolved: false,
            },
        );
        id
    }

    pub fn write_borrow(&mut self, id: BorrowId, new_val_sym: String) {
        if let Some(b) = self.borrows.get_mut(&id) {
            b.cur_sym = new_val_sym;
        }
    }

    pub fn resolve_borrow(&mut self, id: BorrowId) {
        let Some((cur, fin, parent)) = self.borrows.get_mut(&id).map(|b| {
            b.resolved = true;
            (b.cur_sym.clone(), b.fin_sym.clone(), b.parent)
        }) else {
            return;
        };
        self.constraints.push(format!("(= {fin} {cur})"));
        if let Some(pid) = parent
            && let Some(p) = self.borrows.get_mut(&pid)
        {
            p.cur_sym = fin;
        }
    }

    pub fn get(&self, id: BorrowId) -> Option<&ProphecyBorrow> {
        self.borrows.get(&id)
    }

    pub fn constraints(&self) -> &[String] {
        &self.constraints
    }
}

// ---- Domain Projection Lens (`GhostAllocId` + full `Place` path) ------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GhostAllocId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogicPlacePath {
    pub alloc: GhostAllocId,
    pub fields: Vec<u32>,
}

impl LogicPlacePath {
    pub fn from_ir_place(alloc: GhostAllocId, place: &Place) -> Self {
        let mut fields = Vec::new();
        for proj in &place.projections {
            if let Projection::Field(f) = proj {
                fields.push(f.field.0);
            }
        }
        Self { alloc, fields }
    }

    pub fn is_prefix_of(&self, other: &Self) -> bool {
        self.alloc == other.alloc
            && self.fields.len() <= other.fields.len()
            && self.fields == other.fields[..self.fields.len()]
    }
}

#[derive(Clone, Debug, Default)]
pub struct DomainHeap {
    next_alloc: u32,
    values: BTreeMap<LogicPlacePath, String>,
}

impl DomainHeap {
    pub fn fresh_alloc(&mut self, init_sym: String) -> GhostAllocId {
        let id = GhostAllocId(self.next_alloc);
        self.next_alloc += 1;
        self.values.insert(
            LogicPlacePath {
                alloc: id,
                fields: Vec::new(),
            },
            init_sym,
        );
        id
    }

    pub fn write(&mut self, path: LogicPlacePath, val_sym: String) {
        self.values.retain(|k, _| !path.is_prefix_of(k));
        self.values.insert(path, val_sym);
    }

    pub fn read(&self, path: &LogicPlacePath) -> Option<&str> {
        self.values.get(path).map(String::as_str)
    }
}

#[derive(Clone, Debug)]
pub struct VerifyOptions {
    pub level: VerificationLevel,
    pub bounded_steps: usize,
    pub solver: SmtSolver,
    pub strict: bool,
    pub pointer_width: u32,
    pub cancellation: Option<zil_base::CancellationToken>,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            level: VerificationLevel::Smt,
            bounded_steps: 12,
            solver: SmtSolver::Z3,
            strict: false,
            pointer_width: 64,
            cancellation: None,
        }
    }
}

/// Splits a ZIL function/method name (`mod.Struct::method`, `Struct.method`, `fn_name`) into
/// its non-empty path segments.
pub(crate) fn split_path_segments(name: &str) -> Vec<&str> {
    name.split(['.', ':']).filter(|s| !s.is_empty()).collect()
}

/// Strictly resolves a `#spec` target path (`["Second", "score"]` or `["apply_search_update"]`)
/// against Body IR functions with ZERO IR-order dependence:
/// 1. Exact full segment match (`ir_segs == target_segs`);
/// 2. Qualified suffix match (`target_segs.len() >= 2 && ir_segs.ends_with(target_segs)`);
///    NEVER falls back to short-name matching when the user qualified the receiver/module!
/// 3. Unique unqualified short-name match (`target_segs.len() == 1`); fails on ambiguity!
pub(crate) fn resolve_ir_function<'a>(
    ir: &'a IrModule,
    target_segs: &[String],
) -> Result<(usize, &'a Function), String> {
    resolve_ir_function_in_module(ir, target_segs, None)
}

pub(crate) fn resolve_ir_function_in_module<'a>(
    ir: &'a IrModule,
    target_segs: &[String],
    unqualified_mod_prefix: Option<&[String]>,
) -> Result<(usize, &'a Function), String> {
    let target_str = target_segs.join(".");
    if target_segs.is_empty() {
        return Err("empty `#spec` target path".to_owned());
    }
    let t_refs: Vec<&str> = target_segs
        .iter()
        .flat_map(|s| split_path_segments(s))
        .collect();

    let exact: Vec<(usize, &Function)> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| split_path_segments(&f.name) == t_refs)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!(
            "`#spec {target_str}` matches {} functions identically in Body IR",
            exact.len()
        ));
    }

    if t_refs.len() >= 2 {
        let suffix: Vec<(usize, &Function)> = ir
            .functions
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                let segs = split_path_segments(&f.name);
                segs.len() >= t_refs.len() && segs[segs.len() - t_refs.len()..] == t_refs[..]
            })
            .collect();
        if suffix.len() == 1 {
            return Ok(suffix[0]);
        }
        if suffix.len() > 1 {
            let names: Vec<&str> = suffix.iter().map(|(_, f)| f.name.as_str()).collect();
            return Err(format!(
                "ambiguous qualified `#spec {target_str}` matches multiple functions: {}",
                names.join(", ")
            ));
        }
        // Module-scoped unique method match: ONLY when the user wrote an unqualified single-segment
        // `#spec method` inside module `mod_prefix`, match an actual `::` method `<mod_prefix>.<Type>::<leaf>`
        // owned directly by a type in `mod_prefix` (NEVER matching submodule free functions `m.sub.foo`
        // or user-qualified paths like `Second.score` -> `Second.Inner::score`).
        if let Some(mod_prefix) = unqualified_mod_prefix
            && !mod_prefix.is_empty()
            && t_refs.len() == mod_prefix.len() + 1
            && t_refs[..mod_prefix.len()]
                .iter()
                .zip(mod_prefix.iter())
                .all(|(a, b)| *a == b.as_str())
        {
            let leaf = t_refs[t_refs.len() - 1];
            let mod_method: Vec<(usize, &Function)> = ir
                .functions
                .iter()
                .enumerate()
                .filter(|(_, f)| {
                    let Some((owner_path, method_leaf)) = f.name.rsplit_once("::") else {
                        return false;
                    };
                    if method_leaf != leaf {
                        return false;
                    }
                    let owner_segs = split_path_segments(owner_path);
                    owner_segs.len() == mod_prefix.len() + 1
                        && owner_segs[..mod_prefix.len()]
                            .iter()
                            .zip(mod_prefix.iter())
                            .all(|(a, b)| *a == b.as_str())
                })
                .collect();
            if mod_method.len() == 1 {
                return Ok(mod_method[0]);
            }
            if mod_method.len() > 1 {
                let names: Vec<&str> = mod_method.iter().map(|(_, f)| f.name.as_str()).collect();
                return Err(format!(
                    "ambiguous module-qualified `#spec {target_str}` matches multiple methods: {}",
                    names.join(", ")
                ));
            }
        }
        return Err(format!(
            "qualified `#spec {target_str}` not found in Body IR"
        ));
    }

    let short = t_refs[0];
    let by_short: Vec<(usize, &Function)> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| split_path_segments(&f.name).last().copied() == Some(short))
        .collect();
    match by_short.as_slice() {
        [only] => Ok(*only),
        [] => Err(format!(
            "`#spec {target_str}` refers to a function not found in Body IR"
        )),
        many => {
            let names: Vec<&str> = many.iter().map(|(_, f)| f.name.as_str()).collect();
            Err(format!(
                "ambiguous unqualified `#spec {target_str}` matches multiple functions ({}); qualify with `Type.{short}`",
                names.join(", ")
            ))
        }
    }
}

pub(crate) fn place_has_index(p: &Place) -> bool {
    p.projections
        .iter()
        .any(|pr| matches!(pr, Projection::Index(_) | Projection::ConstIndex(_)))
}

/// Returns the first `Projection::Field` appearing *before* any `Index`/`ConstIndex`
/// projection. For `arr[i].val` (`[Index(i), Field(val)]`), returns `None` so callers
/// operate on the owning container `arr` rather than a nonexistent field of `arr`.
pub(crate) fn first_field_proj_before_index(p: &Place) -> Option<FieldIdx> {
    for proj in &p.projections {
        match proj {
            Projection::Field(fr) => return Some(fr.field),
            Projection::Index(_) | Projection::ConstIndex(_) => return None,
            _ => {}
        }
    }
    None
}

/// Returns true iff `p` projects a struct field *after* an array/slice index (`arr[i].field`).
pub(crate) fn place_has_field_after_index(p: &Place) -> bool {
    let mut seen_index = false;
    for proj in &p.projections {
        match proj {
            Projection::Index(_) | Projection::ConstIndex(_) => seen_index = true,
            Projection::Field(_) if seen_index => return true,
            _ => {}
        }
    }
    false
}

// ---- Shared Symbolic SSA Environment for Body IR (Scalar + Struct + Vec) ----

fn is_vec_ty(tys: &TyTable, mut ty: TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(
                TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. })
                | TyKind::Slice(_)
                | TyKind::Array { .. },
            ) => return true,
            _ => return false,
        }
    }
    false
}

pub(crate) fn float_smt_sort(fty: FloatTy) -> &'static str {
    match fty {
        FloatTy::F32 => "(_ FloatingPoint 8 24)",
        FloatTy::F64 => "(_ FloatingPoint 11 53)",
    }
}

pub(crate) fn format_ieee_float_const(ty: FloatTy, bits: u128) -> String {
    crate::numeric_ops::format_ieee_float_bits(ty, bits)
}

pub(crate) fn smt_sort_for_ir_ty(tys: &TyTable, ty: TyId) -> &'static str {
    if is_vec_ty(tys, ty) {
        "(Seq Int)"
    } else {
        match tys.get(ty) {
            Some(TyKind::Bool) => "Bool",
            Some(TyKind::Float(fty)) => float_smt_sort(*fty),
            _ => "Int",
        }
    }
}

/// Extracts `(inner_sort, inner_int_ty, inner_float_ty)` if `ty` (peeling refs/scope/raw ptrs)
/// is a `Cell<T>` or `SyncCell(kind)`.
pub(crate) fn cell_inner_ty_info(
    tys: &TyTable,
    mut ty: TyId,
) -> Option<(&'static str, Option<IntTy>, Option<FloatTy>)> {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Opaque(OpaqueTy::Cell { inner })) => {
                let sort = smt_sort_for_ir_ty(tys, *inner);
                let ity = match tys.get(*inner) {
                    Some(TyKind::Int(i)) => Some(*i),
                    _ => None,
                };
                let fty = match tys.get(*inner) {
                    Some(TyKind::Float(f)) => Some(*f),
                    _ => None,
                };
                return Some((sort, ity, fty));
            }
            Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) => {
                let ity = match kind {
                    SyncCellKind::I32 => IntTy::I32,
                    SyncCellKind::I64 => IntTy::I64,
                    SyncCellKind::Usize => IntTy::Usize,
                };
                return Some(("Int", Some(ity), None));
            }
            _ => return None,
        }
    }
    None
}

/// Matches `crate::expr::FormalEvalCtx::injective_field_proj_sym` bit-for-bit so nested
/// field updates `s.inner.x = 99` synchronize cleanly with `FormalExpr` lowering!
pub(crate) fn injective_field_proj_sym(base_smt: &str, field_name: &str) -> String {
    fn hex_encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len() * 2);
        for b in s.as_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
    format!("fp_{}__{}", hex_encode(base_smt), hex_encode(field_name))
}

/// Returns all `Projection::Field` entries appearing before any `Index`/`ConstIndex` projection.
pub(crate) fn field_projs_before_index(p: &Place) -> Vec<(AdtId, FieldIdx)> {
    let mut out = Vec::new();
    for proj in &p.projections {
        match proj {
            Projection::Field(fr) => out.push((fr.adt, fr.field)),
            Projection::Index(_) | Projection::ConstIndex(_) => break,
            _ => {}
        }
    }
    out
}

fn first_field_proj(p: &Place) -> Option<FieldIdx> {
    first_field_proj_before_index(p)
}

pub(crate) fn peel_adt_id(tys: &TyTable, mut ty: TyId) -> Option<zil_ir::body::AdtId> {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Adt { adt, .. }) => return Some(*adt),
            _ => return None,
        }
    }
    None
}

/// Monotonic abstract heap version incremented at suspension points and interfering calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeapVersion(pub u32);

/// Typed semantic binder identity (never raw user identifier string concatenation).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BinderId {
    Local(Local),
    Field {
        base: Local,
        field: FieldIdx,
        version: HeapVersion,
    },
    QuantVar(u32),
    LoopCursor {
        header: usize,
        id: u32,
    },
    ProtoVar {
        proto: usize,
        name: String,
        id: u32,
    },
    Fresh(u32),
}

#[derive(Clone, Debug)]
pub(crate) struct SymEnv {
    pub(crate) local_expr: BTreeMap<Local, String>,
    pub(crate) local_is_bool: BTreeSet<Local>,
    pub(crate) local_is_int: BTreeSet<Local>,
    pub(crate) local_is_seq: BTreeSet<Local>,
    pub(crate) local_is_ref: BTreeSet<Local>,
    pub(crate) local_is_scope_ptr: BTreeSet<Local>,
    pub(crate) local_scope_region: BTreeMap<Local, zil_ir::body::Region>,
    pub(crate) local_int_ty: BTreeMap<Local, IntTy>,
    pub(crate) local_float_ty: BTreeMap<Local, FloatTy>,
    pub(crate) pointee_int_ty: BTreeMap<Local, IntTy>,
    pub(crate) pointee_float_ty: BTreeMap<Local, FloatTy>,
    pub(crate) pointee_is_bool: BTreeSet<Local>,
    pub(crate) local_adt: BTreeMap<Local, zil_ir::body::AdtId>,
    pub(crate) local_bounds: BTreeMap<Local, (String, String)>,
    pub(crate) sym_bounds: BTreeMap<String, (String, String)>,
    pub(crate) field_expr: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_sort: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_int_ty: BTreeMap<(Local, FieldIdx), IntTy>,
    pub(crate) field_float_ty: BTreeMap<(Local, FieldIdx), FloatTy>,
    pub(crate) field_adt: BTreeMap<(Local, FieldIdx), AdtId>,
    pub(crate) local_array_len: BTreeMap<Local, u32>,
    pub(crate) field_array_len: BTreeMap<(Local, FieldIdx), u32>,
    pub(crate) field_bounds: BTreeMap<(Local, FieldIdx), (String, String)>,
    pub(crate) field_version: BTreeMap<(Local, FieldIdx), HeapVersion>,
    pub(crate) adt_field_names: BTreeMap<(Local, String), FieldIdx>,
    /// Cached `(AdtId, FieldIdx) -> field_name` for nested field projection reads/writes.
    pub(crate) adt_field_name_by_id: BTreeMap<(AdtId, FieldIdx), String>,
    /// Interior-mutability `Cell<T>` / `SyncCell` current value per `(root_local, opt_field)`.
    pub(crate) cell_val: BTreeMap<(Local, Option<FieldIdx>), String>,
    pub(crate) cell_inner_sort: BTreeMap<(Local, Option<FieldIdx>), String>,
    pub(crate) cell_inner_int_ty: BTreeMap<(Local, Option<FieldIdx>), IntTy>,
    pub(crate) cell_inner_float_ty: BTreeMap<(Local, Option<FieldIdx>), FloatTy>,
    /// Local `CellNew` / `SyncInit` slots known to be freshly created and not aliased with params.
    pub(crate) cell_is_private_fresh: BTreeSet<Local>,
    /// Fresh local allocation IDs for disjointness (parameters have NO entry -> may alias!).
    pub(crate) fresh_alloc_id: BTreeMap<Local, u32>,
    pub(crate) next_alloc_id: u32,
    /// Pending SMT equality facts emitted by nested field updates (`s.inner.x = 99`),
    /// drained into the caller's path/edge facts after `step_assign_with_ir`.
    pub(crate) pending_facts: Vec<String>,
    pub(crate) name_to_local: BTreeMap<String, Local>,
    pub(crate) ref_alias: BTreeMap<Local, (Local, Option<FieldIdx>)>,
    /// Tracks references created from an indexed container place (e.g. `arr[i]~` or `s.arr[i]~`),
    /// so writes through `*elem_ref` havoc the owning `(Seq Int)` container without corrupting its sort.
    pub(crate) indexed_ref_alias: BTreeMap<Local, (Local, Option<FieldIdx>)>,
    pub(crate) len_cache: BTreeMap<Local, String>,
    pub(crate) declared: BTreeMap<String, String>,
    /// Diagnostic-only human-readable origin labels (`v0 -> "cell_value"`, `v2 -> "cell.value@h0"`).
    /// NEVER consulted for identity or equality.
    pub(crate) sym_labels: BTreeMap<String, String>,
    pub(crate) heap_version: HeapVersion,
    pub(crate) counter: u32,
    pub(crate) pointer_width: u32,
    /// Set to `true` when an exact operation (e.g. general symbolic bitwise op) was
    /// over-approximated to a fresh havoc symbol, so SAT models become `CandidateCounterexample`
    /// rather than false concrete `Refuted` verdicts.
    pub(crate) over_approximated: bool,
    /// Set to `Some(reason)` when an operation has no sound SMT encoding (e.g., symbolic
    /// floating-point `%` `fmod`), so obligations fail closed as `Unsupported` (`Incomplete`)
    /// instead of emitting an unsound or unconstrained encoding.
    pub(crate) unsupported_rvalue_reason: Option<String>,
}

impl Default for SymEnv {
    fn default() -> Self {
        Self {
            local_expr: BTreeMap::new(),
            local_is_bool: BTreeSet::new(),
            local_is_int: BTreeSet::new(),
            local_is_seq: BTreeSet::new(),
            local_is_ref: BTreeSet::new(),
            local_is_scope_ptr: BTreeSet::new(),
            local_scope_region: BTreeMap::new(),
            local_int_ty: BTreeMap::new(),
            local_float_ty: BTreeMap::new(),
            pointee_int_ty: BTreeMap::new(),
            pointee_float_ty: BTreeMap::new(),
            pointee_is_bool: BTreeSet::new(),
            local_adt: BTreeMap::new(),
            local_bounds: BTreeMap::new(),
            sym_bounds: BTreeMap::new(),
            field_expr: BTreeMap::new(),
            field_sort: BTreeMap::new(),
            field_int_ty: BTreeMap::new(),
            field_float_ty: BTreeMap::new(),
            field_adt: BTreeMap::new(),
            local_array_len: BTreeMap::new(),
            field_array_len: BTreeMap::new(),
            field_bounds: BTreeMap::new(),
            field_version: BTreeMap::new(),
            adt_field_names: BTreeMap::new(),
            adt_field_name_by_id: BTreeMap::new(),
            cell_val: BTreeMap::new(),
            cell_inner_sort: BTreeMap::new(),
            cell_inner_int_ty: BTreeMap::new(),
            cell_inner_float_ty: BTreeMap::new(),
            cell_is_private_fresh: BTreeSet::new(),
            fresh_alloc_id: BTreeMap::new(),
            next_alloc_id: 1,
            pending_facts: Vec::new(),
            name_to_local: BTreeMap::new(),
            ref_alias: BTreeMap::new(),
            indexed_ref_alias: BTreeMap::new(),
            len_cache: BTreeMap::new(),
            declared: BTreeMap::new(),
            sym_labels: BTreeMap::new(),
            heap_version: HeapVersion::default(),
            counter: 0,
            pointer_width: 64,
            over_approximated: false,
            unsupported_rvalue_reason: None,
        }
    }
}

/// Computes the smallest `v<N>` counter strictly greater than every `v<K>` symbol in `declared`.
pub(crate) fn next_free_v_counter(declared: &BTreeMap<String, String>) -> u32 {
    let mut next = 0u32;
    for k in declared.keys() {
        if let Some(rest) = k.strip_prefix('v')
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = rest.parse::<u32>()
        {
            next = next.max(n.saturating_add(1));
        }
    }
    next
}

impl SymEnv {
    /// Allocates a globally fresh SMT symbol (`v0`, `v1`, ...) from the single unified
    /// symbol namespace, recording its sort in `declared` and diagnostic label in `sym_labels`.
    pub(crate) fn alloc_sym(&mut self, sort: &str, label: impl Into<String>) -> String {
        loop {
            let id = self.counter;
            self.counter += 1;
            let sym = format!("v{id}");
            if !self.declared.contains_key(&sym) {
                self.declared.insert(sym.clone(), sort.to_owned());
                self.sym_labels.insert(sym.clone(), label.into());
                return sym;
            }
        }
    }

    pub(crate) fn fresh_int_sym(&mut self, label: impl Into<String>) -> String {
        self.alloc_sym("Int", label)
    }

    pub(crate) fn from_function_with_width(
        func: &Function,
        ir: &IrModule,
        pointer_width: u32,
    ) -> Self {
        Self::from_function_with_start_counter(func, ir, pointer_width, 0)
    }

    /// Initializes a `SymEnv` for `func` starting its fresh-symbol counter at `start_counter`
    /// so inlined callees can NEVER allocate `v<N>` symbols colliding with caller locals/fields.
    pub(crate) fn from_function_with_start_counter(
        func: &Function,
        ir: &IrModule,
        pointer_width: u32,
        start_counter: u32,
    ) -> Self {
        let tys = &ir.tys;
        let pw = crate::reuse::normalize_pointer_width(pointer_width);
        let mut env = Self {
            pointer_width: pw,
            counter: start_counter,
            ..Self::default()
        };
        // Cache every ADT's field names once so nested field projection reads/writes work anywhere.
        for adt_idx in 0..tys.adt_count() {
            let adt_id = AdtId(adt_idx as u32);
            let adt = tys.adt(adt_id);
            if let Some(v) = adt.variants.first() {
                for (fi, f) in v.fields.iter().enumerate() {
                    env.adt_field_name_by_id
                        .insert((adt_id, FieldIdx(fi as u32)), f.name.clone());
                }
            }
        }
        for (i, decl) in func.body.locals.iter().enumerate() {
            let loc = Local::from_index(i);
            let label = decl.name.clone().unwrap_or_else(|| format!("local_{i}"));
            if let Some(name) = &decl.name {
                env.name_to_local.entry(name.clone()).or_insert(loc);
            }
            if let Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) = tys.get(decl.ty)
            {
                match tys.get(*pointee) {
                    Some(TyKind::Int(ity)) => {
                        env.pointee_int_ty.insert(loc, *ity);
                    }
                    Some(TyKind::Float(fty)) => {
                        env.pointee_float_ty.insert(loc, *fty);
                    }
                    Some(TyKind::Bool) => {
                        env.pointee_is_bool.insert(loc);
                    }
                    Some(TyKind::Array { length, .. }) => {
                        env.local_array_len.insert(loc, *length);
                    }
                    _ => {}
                }
            }
            if matches!(tys.get(decl.ty), Some(TyKind::Ref { .. })) {
                env.local_is_ref.insert(loc);
            }
            if let Some(TyKind::ScopePtr { region, .. }) = tys.get(decl.ty) {
                env.local_is_scope_ptr.insert(loc);
                env.local_scope_region.insert(loc, *region);
            }
            if let Some(TyKind::Array { length, .. }) = tys.get(decl.ty) {
                env.local_array_len.insert(loc, *length);
            }
            if let Some((csort, city, cfty)) = cell_inner_ty_info(tys, decl.ty) {
                let csym = env.alloc_sym(csort, format!("cell_{label}@h0"));
                if let Some(ity) = city {
                    let b = int_ty_bounds(ity, pw);
                    env.sym_bounds.insert(csym.clone(), b);
                    env.cell_inner_int_ty.insert((loc, None), ity);
                }
                if let Some(fty) = cfty {
                    env.cell_inner_float_ty.insert((loc, None), fty);
                }
                env.cell_inner_sort.insert((loc, None), csort.to_owned());
                env.cell_val.insert((loc, None), csym);
            }
            if is_vec_ty(tys, decl.ty) {
                env.local_is_seq.insert(loc);
                let sym = env.alloc_sym("(Seq Int)", label);
                env.local_expr.insert(loc, sym);
            } else {
                match tys.get(decl.ty) {
                    Some(TyKind::Bool) => {
                        env.local_is_bool.insert(loc);
                        let sym = env.alloc_sym("Bool", label);
                        env.local_expr.insert(loc, sym);
                    }
                    Some(TyKind::Int(ity)) => {
                        let bounds = int_ty_bounds(*ity, pw);
                        env.local_is_int.insert(loc);
                        env.local_int_ty.insert(loc, *ity);
                        env.local_bounds.insert(loc, bounds.clone());
                        let sym = env.alloc_sym("Int", label);
                        env.sym_bounds.insert(sym.clone(), bounds);
                        env.local_expr.insert(loc, sym);
                    }
                    Some(TyKind::Float(fty)) => {
                        env.local_float_ty.insert(loc, *fty);
                        let sym = env.alloc_sym(float_smt_sort(*fty), label);
                        env.local_expr.insert(loc, sym);
                    }
                    _ => {
                        let sym = env.alloc_sym("Int", label.clone());
                        env.local_expr.insert(loc, sym);
                        env.init_adt_fields(loc, &label, decl.ty, tys);
                    }
                }
            }
        }
        env
    }

    fn init_adt_fields(&mut self, loc: Local, base_label: &str, ty: TyId, tys: &TyTable) {
        let Some(adt_id) = peel_adt_id(tys, ty) else {
            return;
        };
        self.local_adt.insert(loc, adt_id);
        let adt = tys.adt(adt_id);
        if let Some(v) = adt.variants.first() {
            for (fi, f) in v.fields.iter().enumerate() {
                let fidx = FieldIdx(fi as u32);
                let sort = smt_sort_for_ir_ty(tys, f.ty).to_owned();
                let fsym = self.alloc_sym(
                    &sort,
                    format!("{base_label}.{}@h{}", f.name, self.heap_version.0),
                );
                self.adt_field_names.insert((loc, f.name.clone()), fidx);
                self.field_sort.insert((loc, fidx), sort);
                self.field_expr.insert((loc, fidx), fsym.clone());
                self.field_version.insert((loc, fidx), self.heap_version);
                if let Some(sub_adt) = peel_adt_id(tys, f.ty) {
                    self.field_adt.insert((loc, fidx), sub_adt);
                }
                if let Some(TyKind::Array { length, .. }) = tys.get(f.ty) {
                    self.field_array_len.insert((loc, fidx), *length);
                }
                if let Some(TyKind::Int(ity)) = tys.get(f.ty) {
                    let b = int_ty_bounds(*ity, self.pointer_width);
                    self.field_int_ty.insert((loc, fidx), *ity);
                    self.field_bounds.insert((loc, fidx), b.clone());
                    self.sym_bounds.insert(fsym.clone(), b);
                } else if let Some(TyKind::Float(fty)) = tys.get(f.ty) {
                    self.field_float_ty.insert((loc, fidx), *fty);
                }
                if let Some((csort, city, cfty)) = cell_inner_ty_info(tys, f.ty) {
                    let csym = self.alloc_sym(
                        csort,
                        format!("cell_{base_label}.{}@h{}", f.name, self.heap_version.0),
                    );
                    if let Some(ity) = city {
                        let b = int_ty_bounds(ity, self.pointer_width);
                        self.sym_bounds.insert(csym.clone(), b);
                        self.cell_inner_int_ty.insert((loc, Some(fidx)), ity);
                    }
                    if let Some(fty) = cfty {
                        self.cell_inner_float_ty.insert((loc, Some(fidx)), fty);
                    }
                    self.cell_inner_sort
                        .insert((loc, Some(fidx)), csort.to_owned());
                    self.cell_val.insert((loc, Some(fidx)), csym);
                }
            }
        }
    }

    pub(crate) fn fresh_sym_for_local(&mut self, l: Local) -> String {
        let sort = if self.local_is_seq.contains(&l) {
            "(Seq Int)"
        } else if self.local_is_bool.contains(&l) {
            "Bool"
        } else if let Some(&fty) = self.local_float_ty.get(&l) {
            float_smt_sort(fty)
        } else {
            "Int"
        };
        let sym = self.alloc_sym(sort, format!("l{}#h{}", l.0, self.heap_version.0));
        if let Some(bounds) = self.local_bounds.get(&l).cloned() {
            self.sym_bounds.insert(sym.clone(), bounds);
        }
        self.local_expr.insert(l, sym.clone());
        sym
    }

    pub(crate) fn fresh_seq_sym(&mut self, prefix: &str) -> String {
        self.alloc_sym("(Seq Int)", format!("{prefix}@h{}", self.heap_version.0))
    }

    pub(crate) fn havoc_field(&mut self, base: Local, fi: FieldIdx) -> String {
        let sort = self
            .field_sort
            .get(&(base, fi))
            .cloned()
            .unwrap_or_else(|| "Int".to_owned());
        let sym = self.alloc_sym(
            &sort,
            format!("l{}.f{}@h{}", base.0, fi.0, self.heap_version.0),
        );
        if let Some(b) = self.field_bounds.get(&(base, fi)).cloned() {
            self.sym_bounds.insert(sym.clone(), b);
        }
        self.field_expr.insert((base, fi), sym.clone());
        self.field_version.insert((base, fi), self.heap_version);
        sym
    }

    pub(crate) fn havoc_all_fields_of(&mut self, base: Local) {
        let keys: Vec<FieldIdx> = self
            .field_expr
            .keys()
            .filter_map(|(b, fi)| (*b == base).then_some(*fi))
            .collect();
        for fi in keys {
            self.havoc_field(base, fi);
        }
    }

    /// Returns every environment-accessible (`ScopePtr`) `(Local, FieldIdx)` in `self.field_expr`
    /// that is NOT explicitly covered by `explicit_stables`.
    pub(crate) fn non_stable_domain_fields(
        &self,
        func: &Function,
        ir: &IrModule,
        explicit_stables: &[String],
    ) -> Vec<(Local, FieldIdx)> {
        let multi_region = func.sig.region_params > 1;
        let mut out = Vec::new();
        for &(base, fi) in self.field_expr.keys() {
            let Some(local_decl) = func.body.locals.get(base.index()) else {
                continue;
            };
            let region_prefix: Option<String> = match ir.tys.get(local_decl.ty) {
                Some(TyKind::ScopePtr { region, .. }) => {
                    Some(crate::protocol::format_ir_region(*region))
                }
                _ => None,
            };
            let Some(reg) = region_prefix else {
                continue;
            };
            let root = self.ref_alias.get(&base).map(|(r, _)| *r).unwrap_or(base);
            let named_param = local_decl.name.as_deref().or_else(|| {
                func.body
                    .locals
                    .get(root.index())
                    .and_then(|d| d.name.as_deref())
            });
            let adt_name = self
                .local_adt
                .get(&base)
                .map(|&id| ir.tys.adt(id).name.as_str())
                .unwrap_or("");
            let fname = self
                .local_adt
                .get(&base)
                .and_then(|&id| ir.tys.adt(id).variants.first())
                .and_then(|v| v.fields.get(fi.0 as usize))
                .map(|f| f.name.as_str())
                .unwrap_or("");
            let param_scope = named_param.map(|pn| format!("{reg}.{pn}.{fname}"));
            let typed_scope = format!("{reg}.{adt_name}.{fname}");
            let is_stable = explicit_stables.iter().any(|cl| {
                let by_param = param_scope
                    .as_deref()
                    .is_some_and(|ps| crate::protocol::stable_clause_covers_scope(cl, ps));
                let by_type = !adt_name.is_empty()
                    && (!multi_region || cl.trim_start().starts_with('@'))
                    && crate::protocol::stable_clause_covers_scope(cl, &typed_scope);
                by_param || by_type
            });
            if !is_stable {
                out.push((base, fi));
            }
        }
        out
    }

    /// Returns every non-ADT `ScopePtr` local (e.g. `Vec<T>@s` or `i64@s`) NOT covered by
    /// `explicit_stables`.
    pub(crate) fn non_stable_domain_locals(
        &self,
        func: &Function,
        ir: &IrModule,
        explicit_stables: &[String],
    ) -> Vec<Local> {
        let mut out = Vec::new();
        for &loc in &self.local_is_scope_ptr {
            if self.local_adt.contains_key(&loc) {
                continue;
            }
            let Some(local_decl) = func.body.locals.get(loc.index()) else {
                continue;
            };
            let Some(TyKind::ScopePtr { region, .. }) = ir.tys.get(local_decl.ty) else {
                continue;
            };
            let reg = crate::protocol::format_ir_region(*region);
            let root = self.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
            let named_param = local_decl.name.as_deref().or_else(|| {
                func.body
                    .locals
                    .get(root.index())
                    .and_then(|d| d.name.as_deref())
            });
            let is_stable = named_param.is_some_and(|pn| {
                let scope = format!("{reg}.{pn}");
                explicit_stables
                    .iter()
                    .any(|cl| crate::protocol::stable_clause_covers_scope(cl, &scope))
            });
            if !is_stable {
                out.push(loc);
            }
        }
        out
    }

    /// Advances `heap_version` at a suspension point and havocs every environment-accessible
    /// (`ScopePtr`) field, non-ADT `ScopePtr` local, and non-private `Cell`/`SyncCell` slot
    /// NOT explicitly covered by `explicit_stables`.
    /// Returns `(havoced_fields, havoced_locals)`.
    pub(crate) fn advance_heap_version_at_suspend(
        &mut self,
        func: &Function,
        ir: &IrModule,
        explicit_stables: &[String],
    ) -> (Vec<(Local, FieldIdx)>, Vec<Local>) {
        self.heap_version = HeapVersion(self.heap_version.0.saturating_add(1));
        let fields = self.non_stable_domain_fields(func, ir, explicit_stables);
        for &(base, fi) in &fields {
            self.havoc_field(base, fi);
        }
        let locals = self.non_stable_domain_locals(func, ir, explicit_stables);
        for &loc in &locals {
            self.fresh_sym_for_local(loc);
        }
        // Havoc all non-private `Cell`/`SyncCell` slots across suspension unless explicitly stable.
        let cell_slots: Vec<(Local, Option<FieldIdx>)> = self.cell_val.keys().copied().collect();
        for slot in cell_slots {
            let (base, opt_fi) = slot;
            if self.cell_is_private_fresh.contains(&base) {
                continue;
            }
            let root = self.ref_alias.get(&base).map(|(r, _)| *r).unwrap_or(base);
            let named = func
                .body
                .locals
                .get(root.index())
                .and_then(|d| d.name.as_deref());
            let is_stable = named.is_some_and(|pn| {
                let scope = match opt_fi {
                    Some(fi) => {
                        let fname = self
                            .local_adt
                            .get(&root)
                            .and_then(|&id| self.adt_field_name_by_id.get(&(id, fi)))
                            .map(String::as_str)
                            .unwrap_or("");
                        format!("{pn}.{fname}")
                    }
                    None => pn.to_owned(),
                };
                explicit_stables
                    .iter()
                    .any(|cl| crate::protocol::stable_clause_covers_scope(cl, &scope))
            });
            if !is_stable {
                self.havoc_cell_slot(slot);
            }
        }
        (fields, locals)
    }

    pub(crate) fn resolve_struct_base(&self, p: &Place) -> Option<Local> {
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(&(orig, None)) = self.ref_alias.get(&base) {
            return Some(orig);
        }
        Some(base)
    }

    pub(crate) fn resolve_vec_slot(&self, op: &Operand) -> Option<(Local, Option<FieldIdx>)> {
        let (Operand::Copy(p) | Operand::Move(p)) = op else {
            return None;
        };
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(fi) = first_field_proj(p) {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            return Some((root, Some(fi)));
        }
        if let Some(&aliased) = self.ref_alias.get(&base) {
            return Some(aliased);
        }
        if self.local_is_seq.contains(&base) {
            return Some((base, None));
        }
        None
    }

    pub(crate) fn read_vec_slot(&self, slot: (Local, Option<FieldIdx>)) -> Option<String> {
        match slot {
            (base, Some(fi)) => self.field_expr.get(&(base, fi)).cloned(),
            (base, None) => self.local_expr.get(&base).cloned(),
        }
    }

    pub(crate) fn write_vec_slot(&mut self, slot: (Local, Option<FieldIdx>), val: String) {
        match slot {
            (base, Some(fi)) => {
                self.field_expr.insert((base, fi), val);
            }
            (base, None) => {
                self.local_expr.insert(base, val);
            }
        }
    }

    pub(crate) fn declarations(&self) -> Vec<String> {
        self.declared
            .iter()
            .map(|(n, s)| format!("(declare-const {n} {s})"))
            .collect()
    }

    pub(crate) fn type_domain_hyps(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (sym, (lo, hi)) in &self.sym_bounds {
            out.push(format!("(and (<= {lo} {sym}) (<= {sym} {hi}))"));
        }
        out
    }

    #[allow(dead_code)]
    pub(crate) fn is_int_place(&self, p: &Place) -> bool {
        self.int_ty_for_place(p).is_some()
    }

    pub(crate) fn int_ty_for_place(&self, p: &Place) -> Option<IntTy> {
        if let Some(l) = p.as_local() {
            return self.local_int_ty.get(&l).copied();
        }
        if place_has_index(p) {
            return None;
        }
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        let fields = field_projs_before_index(p);
        if fields.len() == 1 {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            return self.field_int_ty.get(&(root, fields[0].1)).copied();
        }
        if p.projections
            .iter()
            .any(|pr| matches!(pr, Projection::Deref))
        {
            if let Some(&(root, Some(fi))) = self.ref_alias.get(&base) {
                return self.field_int_ty.get(&(root, fi)).copied();
            }
            if let Some(&(root, None)) = self.ref_alias.get(&base)
                && let Some(&ity) = self.local_int_ty.get(&root)
            {
                return Some(ity);
            }
            return self.pointee_int_ty.get(&base).copied();
        }
        None
    }

    pub(crate) fn int_ty_for_place_in_ir(
        &self,
        p: &Place,
        func: &Function,
        ir: &IrModule,
    ) -> Option<IntTy> {
        if let Some(ity) = self.int_ty_for_place(p) {
            return Some(ity);
        }
        let ty = resolve_ir_place_ty(func, p, &ir.tys)?;
        match ir.tys.get(ty) {
            Some(TyKind::Int(ity)) => Some(*ity),
            _ => None,
        }
    }

    pub(crate) fn float_ty_for_place(&self, p: &Place) -> Option<FloatTy> {
        if let Some(l) = p.as_local() {
            return self.local_float_ty.get(&l).copied();
        }
        if place_has_index(p) {
            return None;
        }
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        let fields = field_projs_before_index(p);
        if fields.len() == 1 {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            return self.field_float_ty.get(&(root, fields[0].1)).copied();
        }
        if p.projections
            .iter()
            .any(|pr| matches!(pr, Projection::Deref))
        {
            if let Some(&(root, Some(fi))) = self.ref_alias.get(&base) {
                return self.field_float_ty.get(&(root, fi)).copied();
            }
            if let Some(&(root, None)) = self.ref_alias.get(&base)
                && let Some(&fty) = self.local_float_ty.get(&root)
            {
                return Some(fty);
            }
            return self.pointee_float_ty.get(&base).copied();
        }
        None
    }

    pub(crate) fn float_ty_for_place_in_ir(
        &self,
        p: &Place,
        func: &Function,
        ir: &IrModule,
    ) -> Option<FloatTy> {
        if let Some(fty) = self.float_ty_for_place(p) {
            return Some(fty);
        }
        let ty = resolve_ir_place_ty(func, p, &ir.tys)?;
        match ir.tys.get(ty) {
            Some(TyKind::Float(fty)) => Some(*fty),
            _ => None,
        }
    }

    pub(crate) fn sort_for_place(&self, p: &Place) -> String {
        if let Some(l) = p.as_local() {
            if self.local_is_seq.contains(&l) {
                return "(Seq Int)".to_owned();
            }
            if self.local_is_bool.contains(&l) {
                return "Bool".to_owned();
            }
            if let Some(&fty) = self.local_float_ty.get(&l) {
                return float_smt_sort(fty).to_owned();
            }
            return "Int".to_owned();
        }
        if let PlaceRoot::Local(base) = p.root {
            let fields = field_projs_before_index(p);
            if fields.len() == 1 {
                let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                if let Some(s) = self.field_sort.get(&(root, fields[0].1)) {
                    return s.clone();
                }
            }
            if p.projections
                .iter()
                .any(|pr| matches!(pr, Projection::Deref))
            {
                if let Some(&(root, Some(fi))) = self.ref_alias.get(&base)
                    && let Some(s) = self.field_sort.get(&(root, fi))
                {
                    return s.clone();
                }
                if let Some(&fty) = self.pointee_float_ty.get(&base) {
                    return float_smt_sort(fty).to_owned();
                }
                if self.pointee_is_bool.contains(&base) {
                    return "Bool".to_owned();
                }
            }
        }
        "Int".to_owned()
    }

    pub(crate) fn int_ty_for_operand(&self, op: &Operand) -> Option<IntTy> {
        match op {
            Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
            Operand::Copy(p) | Operand::Move(p) => self.int_ty_for_place(p),
            _ => None,
        }
    }

    pub(crate) fn float_ty_for_operand(&self, op: &Operand) -> Option<FloatTy> {
        match op {
            Operand::Const(ConstValue::Float { ty, .. }) => Some(*ty),
            Operand::Copy(p) | Operand::Move(p) => self.float_ty_for_place(p),
            _ => None,
        }
    }

    pub(crate) fn place_ty_kind_in_ir(
        &self,
        p: &Place,
        func: &Function,
        ir: &IrModule,
    ) -> Option<TyKind> {
        if let Some(ty_id) = resolve_ir_place_ty(func, p, &ir.tys)
            && let Some(tk) = ir.tys.get(ty_id)
        {
            return Some(tk.clone());
        }
        if let Some(ity) = self.int_ty_for_place(p) {
            return Some(TyKind::Int(ity));
        }
        self.float_ty_for_place(p).map(TyKind::Float)
    }

    pub(crate) fn operand_ty_kind_in_ir(
        &self,
        op: &Operand,
        func: &Function,
        ir: &IrModule,
    ) -> Option<TyKind> {
        match op {
            Operand::Const(ConstValue::Int { ty, .. }) => Some(TyKind::Int(*ty)),
            Operand::Const(ConstValue::Float { ty, .. }) => Some(TyKind::Float(*ty)),
            Operand::Const(ConstValue::Bool(_)) => Some(TyKind::Bool),
            Operand::Const(ConstValue::Unit) => Some(TyKind::Unit),
            Operand::Copy(p) | Operand::Move(p) => self.place_ty_kind_in_ir(p, func, ir),
            Operand::Pooled(_) => None,
        }
    }

    pub(crate) fn is_bool_operand(&self, op: &Operand) -> bool {
        match op {
            Operand::Const(ConstValue::Bool(_)) => true,
            Operand::Copy(p) | Operand::Move(p) => {
                if let Some(l) = p.as_local() {
                    return self.local_is_bool.contains(&l);
                }
                if place_has_field_after_index(p) {
                    return false;
                }
                if let PlaceRoot::Local(base) = p.root {
                    let fields = field_projs_before_index(p);
                    if fields.len() == 1 {
                        let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                        return self
                            .field_sort
                            .get(&(root, fields[0].1))
                            .map(String::as_str)
                            == Some("Bool");
                    }
                    if p.projections
                        .iter()
                        .any(|pr| matches!(pr, Projection::Deref))
                    {
                        if let Some(&(root, Some(fi))) = self.ref_alias.get(&base) {
                            return self.field_sort.get(&(root, fi)).map(String::as_str)
                                == Some("Bool");
                        }
                        return self.pointee_is_bool.contains(&base);
                    }
                }
                false
            }
            _ => false,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn int_bounds_for_place(&self, p: &Place) -> (String, String) {
        if let Some(ity) = self.int_ty_for_place(p) {
            return int_ty_bounds(ity, self.pointer_width);
        }
        p.as_local()
            .and_then(|l| self.local_bounds.get(&l).cloned())
            .unwrap_or_else(|| int_ty_bounds(IntTy::Isize, self.pointer_width))
    }

    /// Collects SMT bounds-check guards `(and (<= 0 idx) (< idx len))` for every `Projection::Index`
    /// and `Projection::ConstIndex` appearing in `place` on fixed-size arrays, slices, or `Vec`s.
    fn place_index_guards(&self, place: &Place, func: &Function, ir: &IrModule) -> Vec<String> {
        let mut guards = Vec::new();
        let PlaceRoot::Local(base) = place.root else {
            return guards;
        };
        let Some(mut ty) = func.body.locals.get(base.index()).map(|l| l.ty) else {
            return guards;
        };
        let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
        let mut cur_field: Option<FieldIdx> = None;
        let mut seen_index = false;
        for proj in &place.projections {
            match proj {
                Projection::Deref => {
                    if let Some(
                        TyKind::Ref { pointee, .. }
                        | TyKind::ScopePtr { pointee, .. }
                        | TyKind::RawPtr { pointee, .. },
                    ) = ir.tys.get(ty)
                    {
                        ty = *pointee;
                    } else {
                        break;
                    }
                }
                Projection::Field(fr) => {
                    while let Some(
                        TyKind::Ref { pointee, .. }
                        | TyKind::ScopePtr { pointee, .. }
                        | TyKind::RawPtr { pointee, .. },
                    ) = ir.tys.get(ty)
                    {
                        ty = *pointee;
                    }
                    if !seen_index && cur_field.is_none() {
                        cur_field = Some(fr.field);
                    } else {
                        cur_field = None;
                    }
                    let adt = ir.tys.adt(fr.adt);
                    if let Some(fty) = adt
                        .variants
                        .get(fr.variant.0 as usize)
                        .and_then(|v| v.fields.get(fr.field.0 as usize))
                        .map(|f| f.ty)
                    {
                        ty = fty;
                    } else {
                        break;
                    }
                }
                Projection::Index(idx_loc) => {
                    while let Some(
                        TyKind::Ref { pointee, .. }
                        | TyKind::ScopePtr { pointee, .. }
                        | TyKind::RawPtr { pointee, .. },
                    ) = ir.tys.get(ty)
                    {
                        ty = *pointee;
                    }
                    let idx_smt = self
                        .local_expr
                        .get(idx_loc)
                        .cloned()
                        .unwrap_or_else(|| format!("l_{}", idx_loc.0));
                    match ir.tys.get(ty) {
                        Some(TyKind::Array { element, length }) => {
                            guards.push(format!("(and (<= 0 {idx_smt}) (< {idx_smt} {length}))"));
                            ty = *element;
                        }
                        Some(
                            TyKind::Slice(element) | TyKind::Opaque(OpaqueTy::Vec { element }),
                        ) => {
                            let len_opt = if !seen_index {
                                if let Some(fi) = cur_field {
                                    self.field_expr
                                        .get(&(root, fi))
                                        .filter(|_| {
                                            self.field_sort
                                                .get(&(root, fi))
                                                .is_some_and(|s| s == "(Seq Int)")
                                        })
                                        .map(|s| format!("(seq.len {s})"))
                                } else if let Some(l) = self.len_cache.get(&root) {
                                    Some(l.clone())
                                } else if self.local_is_seq.contains(&root) {
                                    self.local_expr.get(&root).map(|s| format!("(seq.len {s})"))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(len_smt) = len_opt {
                                guards.push(format!(
                                    "(and (<= 0 {idx_smt}) (< {idx_smt} {len_smt}))"
                                ));
                            }
                            ty = *element;
                        }
                        _ => break,
                    }
                    seen_index = true;
                }
                Projection::ConstIndex(c) => {
                    while let Some(
                        TyKind::Ref { pointee, .. }
                        | TyKind::ScopePtr { pointee, .. }
                        | TyKind::RawPtr { pointee, .. },
                    ) = ir.tys.get(ty)
                    {
                        ty = *pointee;
                    }
                    match ir.tys.get(ty) {
                        Some(TyKind::Array { element, length }) => {
                            guards.push(format!("(and (<= 0 {c}) (< {c} {length}))"));
                            ty = *element;
                        }
                        Some(
                            TyKind::Slice(element) | TyKind::Opaque(OpaqueTy::Vec { element }),
                        ) => {
                            let len_opt = if !seen_index {
                                if let Some(fi) = cur_field {
                                    self.field_expr
                                        .get(&(root, fi))
                                        .filter(|_| {
                                            self.field_sort
                                                .get(&(root, fi))
                                                .is_some_and(|s| s == "(Seq Int)")
                                        })
                                        .map(|s| format!("(seq.len {s})"))
                                } else if let Some(l) = self.len_cache.get(&root) {
                                    Some(l.clone())
                                } else if self.local_is_seq.contains(&root) {
                                    self.local_expr.get(&root).map(|s| format!("(seq.len {s})"))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(len_smt) = len_opt {
                                guards.push(format!("(and (<= 0 {c}) (< {c} {len_smt}))"));
                            }
                            ty = *element;
                        }
                        _ => break,
                    }
                    seen_index = true;
                }
                _ => break,
            }
        }
        guards
    }

    fn operand_index_guards(&self, op: &Operand, func: &Function, ir: &IrModule) -> Vec<String> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place_index_guards(p, func, ir),
            Operand::Const(_) | Operand::Pooled(_) => Vec::new(),
        }
    }

    fn place_seq_len_smt(&self, p: &Place, func: &Function, ir: &IrModule) -> Option<String> {
        let ty = resolve_ir_place_ty(func, p, &ir.tys)?;
        let mut cur_ty = ty;
        while let Some(
            TyKind::Ref { pointee, .. }
            | TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. },
        ) = ir.tys.get(cur_ty)
        {
            cur_ty = *pointee;
        }
        match ir.tys.get(cur_ty)? {
            TyKind::Array { length, .. } => Some(length.to_string()),
            TyKind::Slice(_) | TyKind::Opaque(OpaqueTy::Vec { .. }) => {
                let PlaceRoot::Local(base) = p.root else {
                    return None;
                };
                if place_has_index(p) {
                    return None;
                }
                let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                let fields = field_projs_before_index(p);
                if fields.len() == 1 {
                    let fi = fields[0].1;
                    self.field_expr
                        .get(&(root, fi))
                        .filter(|_| {
                            self.field_sort
                                .get(&(root, fi))
                                .is_some_and(|s| s == "(Seq Int)")
                        })
                        .map(|s| format!("(seq.len {s})"))
                } else if fields.is_empty() {
                    if let Some(l) = self.len_cache.get(&root) {
                        Some(l.clone())
                    } else if self.local_is_seq.contains(&root) {
                        self.local_expr.get(&root).map(|s| format!("(seq.len {s})"))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Tri-state trap classification for any Body-IR `Assign` (`dest = rvalue`):
    /// - `NoTrap`: provably total on all inputs (no runtime trap possible).
    /// - `Checked(tag, guard_smt)`: checked operation with exact normal-execution guard.
    /// - `Unsupported(tag, reason)`: unmodeled trapping operation — MUST fail closed
    ///   (`Unsupported` / `Incomplete`, NEVER `NoTrap`!).
    pub(crate) fn rvalue_trap_check(
        &self,
        dest: &Place,
        rvalue: &Rvalue,
        func: &Function,
        ir: &IrModule,
    ) -> RvalueTrapCheck {
        let mut guards = self.place_index_guards(dest, func, ir);
        match rvalue {
            Rvalue::Use(op)
            | Rvalue::PtrCast { operand: op, .. }
            | Rvalue::UnsizeDyn { operand: op, .. }
            | Rvalue::ErrorUnion { value: op, .. }
            | Rvalue::Unary { operand: op, .. }
            | Rvalue::Convert { operand: op, .. } => {
                guards.extend(self.operand_index_guards(op, func, ir));
            }
            Rvalue::Binary { lhs, rhs, .. } => {
                guards.extend(self.operand_index_guards(lhs, func, ir));
                guards.extend(self.operand_index_guards(rhs, func, ir));
            }
            Rvalue::PtrAdd { ptr, count } => {
                guards.extend(self.operand_index_guards(ptr, func, ir));
                guards.extend(self.operand_index_guards(count, func, ir));
            }
            Rvalue::Aggregate { operands, .. } => {
                for op in operands {
                    guards.extend(self.operand_index_guards(op, func, ir));
                }
            }
            Rvalue::Ref { place, .. }
            | Rvalue::Reserve { place, .. }
            | Rvalue::AddrOf { place, .. }
            | Rvalue::Discriminant(place)
            | Rvalue::ErrorArm(place)
            | Rvalue::Len(place) => {
                guards.extend(self.place_index_guards(place, func, ir));
            }
            Rvalue::SliceRef {
                place, start, end, ..
            } => {
                guards.extend(self.place_index_guards(place, func, ir));
                if let Some(s) = start {
                    guards.extend(self.operand_index_guards(s, func, ir));
                }
                if let Some(e) = end {
                    guards.extend(self.operand_index_guards(e, func, ir));
                }
            }
            Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => {}
        }

        let dest_tk = self.place_ty_kind_in_ir(dest, func, ir);
        let dest_int_ty = match dest_tk {
            Some(TyKind::Int(ity)) => Some(ity),
            _ => self.int_ty_for_place_in_ir(dest, func, ir),
        };
        let pw = crate::reuse::normalize_pointer_width(self.pointer_width);
        let op_guard: Option<(String, String)> = match rvalue {
            Rvalue::Binary { op, lhs, rhs } => {
                let lhs_tk = self.operand_ty_kind_in_ir(lhs, func, ir);
                let rhs_tk = self.operand_ty_kind_in_ir(rhs, func, ir);
                let is_float = matches!(dest_tk, Some(TyKind::Float(_)))
                    || matches!(lhs_tk, Some(TyKind::Float(_)))
                    || matches!(rhs_tk, Some(TyKind::Float(_)))
                    || self.float_ty_for_operand(lhs).is_some()
                    || self.float_ty_for_operand(rhs).is_some()
                    || self.float_ty_for_place_in_ir(dest, func, ir).is_some();
                if is_float {
                    // Float binary arithmetic does not trap in IEEE-754, EXCEPT symbolic float `%`
                    // (`fmod`) has no sound SMT-LIB2 encoding (`fp.rem` is IEEE remainder, not fmod)
                    // and must fail closed as Unsupported when not concretely foldable.
                    if *op == BinOp::Rem {
                        let l_smt = self.operand_smt(lhs);
                        let r_smt = self.operand_smt(rhs);
                        if crate::numeric_ops::eval_smt_float_fmod_const(&l_smt, &r_smt).is_none() {
                            return RvalueTrapCheck::Unsupported(
                                "FloatRem".to_owned(),
                                format!(
                                    "symbolic floating-point remainder `%` (`fmod`) in `{}` is not supported in SMT encoding",
                                    func.name
                                ),
                            );
                        }
                    }
                    None
                } else {
                    let int_ty = dest_int_ty
                        .or_else(|| match lhs_tk {
                            Some(TyKind::Int(i)) => Some(i),
                            _ => self.int_ty_for_operand(lhs),
                        })
                        .or_else(|| match rhs_tk {
                            Some(TyKind::Int(i)) => Some(i),
                            _ => self.int_ty_for_operand(rhs),
                        });
                    if let Some(int_ty) = int_ty {
                        crate::numeric_ops::BinOpNormalGuard::for_int_binop(*op, int_ty, pw).map(
                            |guard| {
                                let l_smt = self.operand_smt(lhs);
                                let r_smt = self.operand_smt(rhs);
                                (guard.tag().to_owned(), guard.encode_smt(&l_smt, &r_smt))
                            },
                        )
                    } else if op.may_trap() {
                        return RvalueTrapCheck::Unsupported(
                            format!("{op:?}"),
                            format!(
                                "cannot resolve numeric type for trapping binary `{op:?}` in `{}`",
                                func.name
                            ),
                        );
                    } else {
                        None
                    }
                }
            }
            Rvalue::Unary { op, operand } => {
                let op_tk = self.operand_ty_kind_in_ir(operand, func, ir);
                let is_float = matches!(dest_tk, Some(TyKind::Float(_)))
                    || matches!(op_tk, Some(TyKind::Float(_)))
                    || self.float_ty_for_operand(operand).is_some()
                    || self.float_ty_for_place_in_ir(dest, func, ir).is_some();
                if is_float {
                    None
                } else {
                    let int_ty = dest_int_ty.or_else(|| match op_tk {
                        Some(TyKind::Int(i)) => Some(i),
                        _ => self.int_ty_for_operand(operand),
                    });
                    if let Some(int_ty) = int_ty {
                        crate::numeric_ops::UnOpNormalGuard::for_int_unop(*op, int_ty, pw).map(
                            |guard| {
                                let x_smt = self.operand_smt(operand);
                                (guard.tag().to_owned(), guard.encode_smt(&x_smt))
                            },
                        )
                    } else if matches!(op, UnOp::Neg) {
                        return RvalueTrapCheck::Unsupported(
                            "Neg".to_owned(),
                            format!(
                                "cannot resolve numeric type for trapping unary `Neg` in `{}`",
                                func.name
                            ),
                        );
                    } else {
                        None
                    }
                }
            }
            Rvalue::Convert { operand, to } => {
                let src_tk = self.operand_ty_kind_in_ir(operand, func, ir);
                let dst_tk = ir.tys.get(*to).cloned().or(dest_tk);
                match crate::numeric_ops::ConvertNormalGuard::classify(
                    src_tk.as_ref(),
                    dst_tk.as_ref(),
                    pw,
                ) {
                    crate::numeric_ops::ConvertCheck::NoTrap => None,
                    crate::numeric_ops::ConvertCheck::Checked(guard) => {
                        let x_smt = self.operand_smt(operand);
                        Some((guard.tag().to_owned(), guard.encode_smt(&x_smt)))
                    }
                    crate::numeric_ops::ConvertCheck::Unsupported => {
                        return RvalueTrapCheck::Unsupported(
                            "Convert".to_owned(),
                            format!(
                                "unsupported `Rvalue::Convert` ({src_tk:?} -> {dst_tk:?}) in `{}` fails closed",
                                func.name
                            ),
                        );
                    }
                }
            }
            Rvalue::SliceRef {
                place, start, end, ..
            } if start.is_some() || end.is_some() => {
                let Some(base_len) = self.place_seq_len_smt(place, func, ir) else {
                    return RvalueTrapCheck::Unsupported(
                        "SliceBounds".to_owned(),
                        format!(
                            "cannot resolve base length for sub-slice bounds check in `{}`",
                            func.name
                        ),
                    );
                };
                let start_s = start
                    .as_ref()
                    .map(|op| self.operand_smt(op))
                    .unwrap_or_else(|| "0".to_owned());
                let end_s = end
                    .as_ref()
                    .map(|op| self.operand_smt(op))
                    .unwrap_or_else(|| base_len.clone());
                Some((
                    "SliceBounds".to_owned(),
                    format!(
                        "(and (<= 0 {start_s}) (<= {start_s} {end_s}) (<= {end_s} {base_len}))"
                    ),
                ))
            }
            _ => None,
        };

        let mut tag: Option<String> = None;
        if let Some((otag, oexpr)) = op_guard {
            tag = Some(otag);
            guards.push(oexpr);
        }
        if guards.is_empty() {
            return RvalueTrapCheck::NoTrap;
        }
        let final_tag = tag.unwrap_or_else(|| "IndexBounds".to_owned());
        let combined = if guards.len() == 1 {
            guards.pop().unwrap()
        } else {
            format!("(and {})", guards.join(" "))
        };
        RvalueTrapCheck::Checked(final_tag, combined)
    }

    /// Computes the normal-execution guard `(tag, guard_smt)` for any checked/risky rvalue
    /// (`+`, `-`, `*`, `/`, `%`, `<<`, `>>`, signed unary `-`, checked `Convert`, sub-slice
    /// `SliceRef`, and array/slice/Vec `Projection::Index` bounds) on BOTH local AND non-local
    /// (`Field`/`Deref`) destinations.
    ///
    /// On the normal edge we require `R ∧ G`; on the failure edge `R ∧ ¬G` (checked under `no_trap`).
    /// Unmodeled / unsupported conversions fail closed via `"__unsupported_formal_expr"`.
    pub(crate) fn rvalue_normal_guard(
        &self,
        dest: &Place,
        rvalue: &Rvalue,
        func: &Function,
        ir: &IrModule,
    ) -> Option<(String, String)> {
        match self.rvalue_trap_check(dest, rvalue, func, ir) {
            RvalueTrapCheck::NoTrap => None,
            RvalueTrapCheck::Checked(tag, guard) => Some((tag, guard)),
            RvalueTrapCheck::Unsupported(tag, _) => {
                Some((tag, "__unsupported_formal_expr".to_owned()))
            }
        }
    }

    pub(crate) fn operand_smt(&self, op: &Operand) -> String {
        match op {
            Operand::Const(ConstValue::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Operand::Const(ConstValue::Int { ty, bits }) => {
                let signed = sign_extend(*ty, *bits, self.pointer_width);
                if signed < 0 {
                    format!("(- {})", signed.unsigned_abs())
                } else {
                    signed.to_string()
                }
            }
            Operand::Const(ConstValue::Float { ty, bits }) => {
                format_ieee_float_const(*ty, u128::from(*bits))
            }
            Operand::Copy(p) | Operand::Move(p) => {
                if let PlaceRoot::Local(base) = p.root {
                    let field_chain = field_projs_before_index(p);
                    let mut expr = if !field_chain.is_empty() {
                        let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                        let (first_adt, first_fi) = field_chain[0];
                        let mut cur = self
                            .field_expr
                            .get(&(root, first_fi))
                            .cloned()
                            .unwrap_or_else(|| {
                                let base_s = self
                                    .local_expr
                                    .get(&root)
                                    .cloned()
                                    .unwrap_or_else(|| format!("l_{}", root.0));
                                let fname = self
                                    .adt_field_name_by_id
                                    .get(&(first_adt, first_fi))
                                    .cloned()
                                    .unwrap_or_else(|| format!("f{}", first_fi.0));
                                injective_field_proj_sym(&base_s, &fname)
                            });
                        for &(adt_id, fi) in &field_chain[1..] {
                            let fname = self
                                .adt_field_name_by_id
                                .get(&(adt_id, fi))
                                .cloned()
                                .unwrap_or_else(|| format!("f{}", fi.0));
                            cur = injective_field_proj_sym(&cur, &fname);
                        }
                        cur
                    } else if let Some(&(root, Some(fi))) = self.ref_alias.get(&base) {
                        self.field_expr
                            .get(&(root, fi))
                            .cloned()
                            .unwrap_or_else(|| format!("l_{}", base.0))
                    } else if p
                        .projections
                        .iter()
                        .any(|pr| matches!(pr, Projection::Deref))
                        && let Some(&(root, None)) = self.ref_alias.get(&base)
                    {
                        self.local_expr
                            .get(&root)
                            .cloned()
                            .unwrap_or_else(|| format!("l_{}", root.0))
                    } else {
                        self.local_expr
                            .get(&base)
                            .cloned()
                            .unwrap_or_else(|| format!("l_{}", base.0))
                    };
                    for proj in &p.projections {
                        match proj {
                            Projection::Index(idx_loc) => {
                                let idx_s = self
                                    .local_expr
                                    .get(idx_loc)
                                    .cloned()
                                    .unwrap_or_else(|| format!("l_{}", idx_loc.0));
                                expr = format!("(seq.nth {expr} {idx_s})");
                            }
                            Projection::ConstIndex(c) => {
                                expr = format!("(seq.nth {expr} {c})");
                            }
                            _ => {}
                        }
                    }
                    return expr;
                }
                "0".to_owned()
            }
            _ => "0".to_owned(),
        }
    }

    /// Returns `true` iff two `ScopePtr` locals `a` and `b` are proved disjoint (either
    /// distinct fresh local allocations or incompatible nominal ADT types).
    /// Distinct scope region parameters (`@a` vs `@b`) are NOT disjoint because callers may
    /// instantiate both to the same scope and object!
    pub(crate) fn scope_ptrs_may_alias(&self, a: Local, b: Local) -> bool {
        if a == b {
            return true;
        }
        if let (Some(&id_a), Some(&id_b)) =
            (self.fresh_alloc_id.get(&a), self.fresh_alloc_id.get(&b))
            && id_a != id_b
        {
            return false;
        }
        if let (Some(&adt_a), Some(&adt_b)) = (self.local_adt.get(&a), self.local_adt.get(&b))
            && adt_a != adt_b
        {
            return false;
        }
        true
    }

    /// Havocs ALL other `ScopePtr` locals that may alias `root` on a direct write — INCLUDING
    /// `ScopePtr` parameters with DIFFERENT scope region params (`fn f<@a, @b>(x: S@a, y: S@b)`).
    pub(crate) fn havoc_aliased_scope_ptrs(
        &mut self,
        root: Local,
        written_field: Option<FieldIdx>,
    ) {
        if !self.local_is_scope_ptr.contains(&root) {
            return;
        }
        let others: Vec<Local> = self
            .local_is_scope_ptr
            .iter()
            .copied()
            .filter(|&sl| {
                sl != root
                    && self.ref_alias.get(&sl).map(|(b, _)| *b) != Some(root)
                    && self.scope_ptrs_may_alias(root, sl)
            })
            .collect();
        for other in others {
            if let Some(fi) = written_field {
                if self.field_expr.contains_key(&(other, fi)) {
                    self.havoc_field(other, fi);
                }
            } else if self.local_adt.contains_key(&other) {
                self.havoc_all_fields_of(other);
            } else {
                self.fresh_sym_for_local(other);
            }
        }
    }

    /// Resolves an operand referencing a `Cell<T>` or `SyncCell` (e.g. `&c`, `c`, `&s.c`, `s.c`)
    /// to its owning `(root_local, Option<FieldIdx>)` cell slot.
    pub(crate) fn resolve_cell_slot(&self, op: &Operand) -> Option<(Local, Option<FieldIdx>)> {
        let (Operand::Copy(p) | Operand::Move(p)) = op else {
            return None;
        };
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(fi) = first_field_proj(p) {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            if self.cell_val.contains_key(&(root, Some(fi))) {
                return Some((root, Some(fi)));
            }
        }
        if let Some(&aliased) = self.ref_alias.get(&base)
            && self.cell_val.contains_key(&aliased)
        {
            return Some(aliased);
        }
        if self.cell_val.contains_key(&(base, None)) {
            return Some((base, None));
        }
        None
    }

    pub(crate) fn havoc_cell_slot(&mut self, slot: (Local, Option<FieldIdx>)) -> String {
        let sort = self
            .cell_inner_sort
            .get(&slot)
            .cloned()
            .unwrap_or_else(|| "Int".to_owned());
        let label = match slot {
            (l, Some(fi)) => format!("cell_l{}.f{}@h{}", l.0, fi.0, self.heap_version.0),
            (l, None) => format!("cell_l{}@h{}", l.0, self.heap_version.0),
        };
        let sym = self.alloc_sym(&sort, label);
        if let Some(&ity) = self.cell_inner_int_ty.get(&slot) {
            let b = int_ty_bounds(ity, self.pointer_width);
            self.sym_bounds.insert(sym.clone(), b);
        }
        self.cell_val.insert(slot, sym.clone());
        sym
    }

    /// Havocs all OTHER potentially-aliasing `Cell`/`SyncCell` slots when `written_slot` is
    /// mutated through interior mutability. Private freshly-allocated local cells (`CellNew` /
    /// `SyncInit` that have not escaped to a shared parameter) do not alias parameter cells.
    pub(crate) fn havoc_aliased_cells(&mut self, written_slot: (Local, Option<FieldIdx>)) {
        if self.cell_is_private_fresh.contains(&written_slot.0) && written_slot.1.is_none() {
            return;
        }
        let written_sort = self.cell_inner_sort.get(&written_slot).cloned();
        let others: Vec<(Local, Option<FieldIdx>)> = self
            .cell_val
            .keys()
            .copied()
            .filter(|&other| {
                other != written_slot
                    && !(self.cell_is_private_fresh.contains(&other.0) && other.1.is_none())
                    && (written_sort.is_none()
                        || self.cell_inner_sort.get(&other) == written_sort.as_ref())
            })
            .collect();
        for other in others {
            self.havoc_cell_slot(other);
        }
    }

    /// Steps `Cell` / `SyncCell` interior-mutability intrinsics. Returns `true` if `op` was handled.
    pub(crate) fn step_cell_intrinsic(
        &mut self,
        op: IntrinsicOp,
        args: &[Operand],
        dest: &Place,
    ) -> bool {
        match op {
            IntrinsicOp::CellNew | IntrinsicOp::SyncInit => {
                if let (Some(a0), Some(dl)) = (args.first(), dest.as_local()) {
                    let init_v = self.operand_smt(a0);
                    let slot = (dl, None);
                    self.cell_val.insert(slot, init_v);
                    self.cell_is_private_fresh.insert(dl);
                    let aid = self.next_alloc_id;
                    self.next_alloc_id += 1;
                    self.fresh_alloc_id.insert(dl, aid);
                }
                true
            }
            IntrinsicOp::CellGet | IntrinsicOp::SyncLoad | IntrinsicOp::SyncLoadOrdered(_) => {
                if let (Some(a0), Some(dl)) = (args.first(), dest.as_local()) {
                    if let Some(slot) = self.resolve_cell_slot(a0)
                        && let Some(val) = self.cell_val.get(&slot).cloned()
                    {
                        self.local_expr.insert(dl, val);
                    } else {
                        self.fresh_sym_for_local(dl);
                    }
                }
                true
            }
            IntrinsicOp::CellSet | IntrinsicOp::SyncStore | IntrinsicOp::SyncStoreOrdered(_) => {
                if let (Some(a0), Some(a1)) = (args.first(), args.get(1)) {
                    let new_v = self.operand_smt(a1);
                    if let Some(slot) = self.resolve_cell_slot(a0) {
                        self.cell_val.insert(slot, new_v);
                        self.havoc_aliased_cells(slot);
                    } else {
                        // Unknown cell handle: conservatively havoc all non-private cells.
                        let slots: Vec<(Local, Option<FieldIdx>)> = self
                            .cell_val
                            .keys()
                            .copied()
                            .filter(|s| {
                                !(self.cell_is_private_fresh.contains(&s.0) && s.1.is_none())
                            })
                            .collect();
                        for s in slots {
                            self.havoc_cell_slot(s);
                        }
                    }
                }
                true
            }
            IntrinsicOp::CellReplace | IntrinsicOp::SyncExchangeOrdered(_) => {
                if let (Some(a0), Some(a1)) = (args.first(), args.get(1)) {
                    let new_v = self.operand_smt(a1);
                    if let Some(slot) = self.resolve_cell_slot(a0) {
                        let old_v = self
                            .cell_val
                            .get(&slot)
                            .cloned()
                            .unwrap_or_else(|| self.havoc_cell_slot(slot));
                        if let Some(dl) = dest.as_local() {
                            self.local_expr.insert(dl, old_v);
                        }
                        self.cell_val.insert(slot, new_v);
                        self.havoc_aliased_cells(slot);
                    } else if let Some(dl) = dest.as_local() {
                        self.fresh_sym_for_local(dl);
                    }
                }
                true
            }
            IntrinsicOp::SyncFetchAdd | IntrinsicOp::SyncFetchAddOrdered(_) => {
                if let (Some(a0), Some(a1)) = (args.first(), args.get(1)) {
                    let delta = self.operand_smt(a1);
                    if let Some(slot) = self.resolve_cell_slot(a0) {
                        let old_v = self
                            .cell_val
                            .get(&slot)
                            .cloned()
                            .unwrap_or_else(|| self.havoc_cell_slot(slot));
                        if let Some(dl) = dest.as_local() {
                            self.local_expr.insert(dl, old_v.clone());
                        }
                        let new_v = if let Some(&ity) = self.cell_inner_int_ty.get(&slot) {
                            smt_wrap_int_for_width(
                                &format!("(+ {old_v} {delta})"),
                                ity,
                                self.pointer_width,
                            )
                        } else {
                            format!("(+ {old_v} {delta})")
                        };
                        self.cell_val.insert(slot, new_v);
                        self.havoc_aliased_cells(slot);
                    } else if let Some(dl) = dest.as_local() {
                        self.fresh_sym_for_local(dl);
                    }
                }
                true
            }
            IntrinsicOp::SyncCompareExchange | IntrinsicOp::SyncCompareExchangeOrdered { .. } => {
                if let Some(a0) = args.first()
                    && let Some(slot) = self.resolve_cell_slot(a0)
                {
                    self.havoc_cell_slot(slot);
                    self.havoc_aliased_cells(slot);
                }
                if let Some(dl) = dest.as_local() {
                    self.fresh_sym_for_local(dl);
                }
                true
            }
            _ => false,
        }
    }

    /// Soundly havocs the container local or field backing an indexed place (`arr[i]`,
    /// `s[i]`, `s.arr[i]`, `arr[i].val`), preserving its `(Seq Int)` SMT sort.
    pub(crate) fn havoc_place_container(&mut self, p: &Place) -> Option<(Local, Option<FieldIdx>)> {
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(fi) = first_field_proj_before_index(p) {
            let root = self
                .indexed_ref_alias
                .get(&base)
                .or_else(|| self.ref_alias.get(&base))
                .map(|(b, _)| *b)
                .unwrap_or(base);
            self.havoc_field(root, fi);
            self.havoc_aliased_scope_ptrs(root, Some(fi));
            return Some((root, Some(fi)));
        }
        if let Some(&(root, Some(fi))) = self
            .indexed_ref_alias
            .get(&base)
            .or_else(|| self.ref_alias.get(&base))
        {
            self.havoc_field(root, fi);
            self.havoc_aliased_scope_ptrs(root, Some(fi));
            return Some((root, Some(fi)));
        }
        let root = self
            .indexed_ref_alias
            .get(&base)
            .or_else(|| self.ref_alias.get(&base))
            .map(|(b, _)| *b)
            .unwrap_or(base);
        self.fresh_sym_for_local(root);
        self.havoc_aliased_scope_ptrs(root, None);
        Some((root, None))
    }

    pub(crate) fn step_assign(&mut self, dest: &Place, rvalue: &Rvalue) {
        self.step_assign_with_ir(dest, rvalue, None);
    }

    pub(crate) fn step_assign_with_ir(
        &mut self,
        dest: &Place,
        rvalue: &Rvalue,
        ir: Option<&IrModule>,
    ) {
        if dest.as_local().is_none()
            && let PlaceRoot::Local(base) = dest.root
        {
            // Any write through an index projection (`arr[i] = v`, `s[i] = v`, `s.arr[i] = v`,
            // `arr[i].val = v`) MUST havoc the owning `(Seq Int)` container.
            if place_has_index(dest) {
                self.havoc_place_container(dest);
                return;
            }
            let field_chain = field_projs_before_index(dest);
            if field_chain.len() >= 2 {
                let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                let (top_adt, top_fi) = field_chain[0];
                let (leaf_adt, leaf_fi) = *field_chain.last().unwrap();
                let (leaf_int_ty, leaf_float_ty, leaf_sort) = ir
                    .and_then(|im| {
                        let adt = im.tys.adt(leaf_adt);
                        let fty = adt.variants.first()?.fields.get(leaf_fi.0 as usize)?.ty;
                        let ity = match im.tys.get(fty) {
                            Some(TyKind::Int(i)) => Some(*i),
                            _ => None,
                        };
                        let flty = match im.tys.get(fty) {
                            Some(TyKind::Float(f)) => Some(*f),
                            _ => None,
                        };
                        Some((ity, flty, smt_sort_for_ir_ty(&im.tys, fty).to_owned()))
                    })
                    .unwrap_or((None, None, "Int".to_owned()));
                let new_leaf_val =
                    self.eval_rvalue_smt(rvalue, None, leaf_int_ty, leaf_float_ty, &leaf_sort, ir);

                // Collect old parent expressions at each level `0..field_chain.len() - 1`.
                let mut old_parents = Vec::with_capacity(field_chain.len() - 1);
                let first_old = self
                    .field_expr
                    .get(&(root, top_fi))
                    .cloned()
                    .unwrap_or_else(|| {
                        let fname = self
                            .adt_field_name_by_id
                            .get(&(top_adt, top_fi))
                            .cloned()
                            .unwrap_or_else(|| format!("f{}", top_fi.0));
                        let base_s = self
                            .local_expr
                            .get(&root)
                            .cloned()
                            .unwrap_or_else(|| format!("l_{}", root.0));
                        injective_field_proj_sym(&base_s, &fname)
                    });
                old_parents.push(first_old.clone());
                let mut walk_parent = first_old;
                for &(adt_id, fi) in &field_chain[1..field_chain.len() - 1] {
                    let fname = self
                        .adt_field_name_by_id
                        .get(&(adt_id, fi))
                        .cloned()
                        .unwrap_or_else(|| format!("f{}", fi.0));
                    walk_parent = injective_field_proj_sym(&walk_parent, &fname);
                    old_parents.push(walk_parent.clone());
                }

                // Bottom-up functional struct update preserving all sibling fields and `old(...)`!
                let mut cur_child_val = new_leaf_val;
                for level in (1..field_chain.len()).rev() {
                    let (parent_adt, written_fi) = field_chain[level];
                    let old_parent = &old_parents[level - 1];
                    let new_parent = self.alloc_sym(
                        "Int",
                        format!("nested_upd_{}_{}", parent_adt.0, written_fi.0),
                    );
                    if let Some(im) = ir {
                        let adt = im.tys.adt(parent_adt);
                        if let Some(v) = adt.variants.first() {
                            for (fi_idx, f) in v.fields.iter().enumerate() {
                                let fidx = FieldIdx(fi_idx as u32);
                                let fsort = smt_sort_for_ir_ty(&im.tys, f.ty).to_owned();
                                let new_proj = injective_field_proj_sym(&new_parent, &f.name);
                                self.declared
                                    .entry(new_proj.clone())
                                    .or_insert_with(|| fsort.clone());
                                if let Some(TyKind::Int(ity)) = im.tys.get(f.ty) {
                                    let b = int_ty_bounds(*ity, self.pointer_width);
                                    self.sym_bounds.entry(new_proj.clone()).or_insert(b);
                                }
                                if fidx == written_fi {
                                    self.pending_facts
                                        .push(format!("(= {new_proj} {cur_child_val})"));
                                } else {
                                    let old_proj = injective_field_proj_sym(old_parent, &f.name);
                                    self.declared
                                        .entry(old_proj.clone())
                                        .or_insert_with(|| fsort.clone());
                                    if let Some(TyKind::Int(ity)) = im.tys.get(f.ty) {
                                        let b = int_ty_bounds(*ity, self.pointer_width);
                                        self.sym_bounds.entry(old_proj.clone()).or_insert(b);
                                    }
                                    self.pending_facts
                                        .push(format!("(= {new_proj} {old_proj})"));
                                }
                            }
                        }
                    } else {
                        let fname = self
                            .adt_field_name_by_id
                            .get(&(parent_adt, written_fi))
                            .cloned()
                            .unwrap_or_else(|| format!("f{}", written_fi.0));
                        let new_proj = injective_field_proj_sym(&new_parent, &fname);
                        self.declared
                            .entry(new_proj.clone())
                            .or_insert_with(|| "Int".to_owned());
                        self.pending_facts
                            .push(format!("(= {new_proj} {cur_child_val})"));
                    }
                    cur_child_val = new_parent;
                }

                self.field_expr.insert((root, top_fi), cur_child_val);
                self.havoc_aliased_scope_ptrs(root, Some(top_fi));
                return;
            }
            if let Some(fi) = first_field_proj_before_index(dest) {
                let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                let dst_ity = self.field_int_ty.get(&(root, fi)).copied();
                let dst_fty = self.field_float_ty.get(&(root, fi)).copied();
                let dst_sort = self
                    .field_sort
                    .get(&(root, fi))
                    .cloned()
                    .unwrap_or_else(|| "Int".to_owned());
                let val = self.eval_rvalue_smt(rvalue, None, dst_ity, dst_fty, &dst_sort, ir);
                self.field_expr.insert((root, fi), val);
                self.havoc_aliased_scope_ptrs(root, Some(fi));
                return;
            }
            if dest
                .projections
                .iter()
                .any(|pr| matches!(pr, Projection::Deref))
            {
                if let Some(&(root, opt_fi)) = self.indexed_ref_alias.get(&base) {
                    match opt_fi {
                        Some(fi) => {
                            self.havoc_field(root, fi);
                            self.havoc_aliased_scope_ptrs(root, Some(fi));
                        }
                        None => {
                            self.fresh_sym_for_local(root);
                            self.havoc_aliased_scope_ptrs(root, None);
                        }
                    }
                    return;
                }
                let (root, opt_fi) = self.ref_alias.get(&base).copied().unwrap_or((base, None));
                let dst_ity = self.int_ty_for_place(dest);
                let dst_fty = self.float_ty_for_place(dest);
                let dst_sort = self.sort_for_place(dest);
                let val = self.eval_rvalue_smt(rvalue, None, dst_ity, dst_fty, &dst_sort, ir);
                match opt_fi {
                    Some(fi) => {
                        self.field_expr.insert((root, fi), val);
                        self.havoc_aliased_scope_ptrs(root, Some(fi));
                    }
                    None => {
                        self.local_expr.insert(root, val);
                        if self.local_adt.contains_key(&root) {
                            if let Rvalue::Aggregate { operands, .. } = rvalue {
                                for (i, op) in operands.iter().enumerate() {
                                    let fv = self.operand_smt(op);
                                    self.field_expr.insert((root, FieldIdx(i as u32)), fv);
                                }
                            } else {
                                self.havoc_all_fields_of(root);
                            }
                        }
                        self.havoc_aliased_scope_ptrs(root, None);
                    }
                }
                return;
            }
            return;
        }

        let Some(d) = dest.as_local() else {
            return;
        };
        if let Rvalue::Ref {
            place, mutability, ..
        }
        | Rvalue::SliceRef {
            place, mutability, ..
        } = rvalue
            && let PlaceRoot::Local(base) = place.root
        {
            let is_slice_ref = matches!(rvalue, Rvalue::SliceRef { .. });
            self.ref_alias.remove(&d);
            self.indexed_ref_alias.remove(&d);
            let root = self
                .indexed_ref_alias
                .get(&base)
                .or_else(|| self.ref_alias.get(&base))
                .map(|(b, _)| *b)
                .unwrap_or(base);
            let fi = first_field_proj_before_index(place).or_else(|| {
                self.indexed_ref_alias
                    .get(&base)
                    .or_else(|| self.ref_alias.get(&base))
                    .and_then(|&(_, f)| f)
            });
            if is_slice_ref || place_has_index(place) || self.indexed_ref_alias.contains_key(&base)
            {
                self.indexed_ref_alias.insert(d, (root, fi));
                let elem_expr = if is_slice_ref || place_has_field_after_index(place) {
                    self.fresh_sym_for_local(d)
                } else {
                    self.operand_smt(&Operand::Copy(place.clone()))
                };
                self.local_expr.insert(d, elem_expr);
                if *mutability == zil_ir::body::Mutability::Exclusive {
                    match fi {
                        Some(f) => {
                            self.havoc_field(root, f);
                            self.havoc_aliased_scope_ptrs(root, Some(f));
                        }
                        None => {
                            self.fresh_sym_for_local(root);
                            self.havoc_aliased_scope_ptrs(root, None);
                        }
                    }
                }
                return;
            }
            self.ref_alias.insert(d, (root, fi));
            if let Some(f) = fi
                && let Some(val) = self.field_expr.get(&(root, f)).cloned()
            {
                self.local_expr.insert(d, val);
            } else if let Some(val) = self.local_expr.get(&root).cloned() {
                self.local_expr.insert(d, val);
            }
            return;
        }
        if let Rvalue::Aggregate { operands, .. } = rvalue
            && self.local_adt.contains_key(&d)
        {
            for (i, op) in operands.iter().enumerate() {
                let fi = FieldIdx(i as u32);
                let sort = self
                    .field_sort
                    .get(&(d, fi))
                    .cloned()
                    .unwrap_or_else(|| "Int".to_owned());
                let fv = self.eval_operand_with_sort(op, &sort);
                self.field_expr.insert((d, fi), fv);
            }
        } else if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = rvalue
            && self.local_adt.contains_key(&d)
            && !self.local_is_ref.contains(&d)
            && !self.local_is_scope_ptr.contains(&d)
        {
            let copy_from_root = if let Some(sl) = p.as_local()
                && !self.local_is_ref.contains(&sl)
                && !self.local_is_scope_ptr.contains(&sl)
            {
                Some(sl)
            } else if let PlaceRoot::Local(base) = p.root
                && p.projections
                    .iter()
                    .any(|pr| matches!(pr, Projection::Deref))
                && first_field_proj(p).is_none()
                && !place_has_index(p)
                && !self.indexed_ref_alias.contains_key(&base)
            {
                Some(self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base))
            } else {
                None
            };
            if let Some(src_root) = copy_from_root {
                let src_fields: Vec<(FieldIdx, String)> = self
                    .field_expr
                    .iter()
                    .filter_map(|(&(b, fi), v)| (b == src_root).then_some((fi, v.clone())))
                    .collect();
                if src_fields.is_empty() {
                    self.havoc_all_fields_of(d);
                } else {
                    for (fi, v) in src_fields {
                        self.field_expr.insert((d, fi), v);
                    }
                }
            } else if !place_has_index(p)
                && !field_projs_before_index(p).is_empty()
                && let Some(&dst_adt) = self.local_adt.get(&d)
                && let Some(im) = ir
                && let Some(v) = im.tys.adt(dst_adt).variants.first()
            {
                let parent_smt = self.operand_smt(&Operand::Copy(p.clone()));
                for (fi_idx, f) in v.fields.iter().enumerate() {
                    let fidx = FieldIdx(fi_idx as u32);
                    let proj = injective_field_proj_sym(&parent_smt, &f.name);
                    let fsort = smt_sort_for_ir_ty(&im.tys, f.ty).to_owned();
                    self.declared.entry(proj.clone()).or_insert(fsort);
                    if let Some(TyKind::Int(ity)) = im.tys.get(f.ty) {
                        let b = int_ty_bounds(*ity, self.pointer_width);
                        self.sym_bounds.insert(proj.clone(), b);
                    }
                    self.field_expr.insert((d, fidx), proj);
                }
            } else {
                self.havoc_all_fields_of(d);
            }
        }
        self.ref_alias.remove(&d);
        self.indexed_ref_alias.remove(&d);
        let dst_ity = self.local_int_ty.get(&d).copied();
        let dst_fty = self.local_float_ty.get(&d).copied();
        let dst_sort = self.sort_for_place(dest);
        let expr = self.eval_rvalue_smt(rvalue, Some(d), dst_ity, dst_fty, &dst_sort, ir);
        self.local_expr.insert(d, expr);
    }

    pub(crate) fn step_replace(&mut self, place: &Place, value: &Operand, old: Local) {
        let old_place = Place {
            root: PlaceRoot::Local(old),
            projections: Vec::new(),
        };
        self.step_assign(&old_place, &Rvalue::Use(Operand::Move(place.clone())));
        self.step_assign(place, &Rvalue::Use(value.clone()));
    }

    pub(crate) fn step_swap(&mut self, left: &Place, right: &Place) {
        let left_val = self.eval_operand_with_sort(&Operand::Copy(left.clone()), "Int");
        let right_val = self.eval_operand_with_sort(&Operand::Copy(right.clone()), "Int");
        let write_expr = |env: &mut SymEnv, p: &Place, val: String| {
            if let Some(dl) = p.as_local() {
                env.local_expr.insert(dl, val);
                if env.local_adt.contains_key(&dl)
                    && !env.local_is_ref.contains(&dl)
                    && !env.local_is_scope_ptr.contains(&dl)
                {
                    env.havoc_all_fields_of(dl);
                }
            } else if let PlaceRoot::Local(base) = p.root {
                if place_has_index(p) {
                    env.havoc_place_container(p);
                    return;
                }
                if let Some(fi) = first_field_proj_before_index(p) {
                    let root = env.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                    env.field_expr.insert((root, fi), val);
                    env.havoc_aliased_scope_ptrs(root, Some(fi));
                } else if p
                    .projections
                    .iter()
                    .any(|pr| matches!(pr, Projection::Deref))
                {
                    if let Some(&(root, opt_fi)) = env.indexed_ref_alias.get(&base) {
                        match opt_fi {
                            Some(fi) => {
                                env.havoc_field(root, fi);
                                env.havoc_aliased_scope_ptrs(root, Some(fi));
                            }
                            None => {
                                env.fresh_sym_for_local(root);
                                env.havoc_aliased_scope_ptrs(root, None);
                            }
                        }
                        return;
                    }
                    let (root, opt_fi) = env.ref_alias.get(&base).copied().unwrap_or((base, None));
                    match opt_fi {
                        Some(fi) => {
                            env.field_expr.insert((root, fi), val);
                            env.havoc_aliased_scope_ptrs(root, Some(fi));
                        }
                        None => {
                            env.local_expr.insert(root, val);
                            if env.local_adt.contains_key(&root) {
                                env.havoc_all_fields_of(root);
                            }
                            env.havoc_aliased_scope_ptrs(root, None);
                        }
                    }
                }
            }
        };
        write_expr(self, left, right_val);
        write_expr(self, right, left_val);
    }

    fn alloc_fresh_dest_sym(
        &mut self,
        dest_local: Option<Local>,
        dest_int_ty: Option<IntTy>,
        dest_sort: &str,
        label: &str,
    ) -> String {
        if let Some(dl) = dest_local {
            return self.fresh_sym_for_local(dl);
        }
        let sym = self.alloc_sym(dest_sort, label);
        if let Some(ity) = dest_int_ty {
            let b = int_ty_bounds(ity, self.pointer_width);
            self.sym_bounds.insert(sym.clone(), b);
        }
        sym
    }

    fn eval_operand_with_sort(&mut self, op: &Operand, fallback_sort: &str) -> String {
        if let Operand::Copy(p) | Operand::Move(p) = op {
            if place_has_field_after_index(p) {
                return self.alloc_sym(fallback_sort, "elem_field");
            }
            let sym = self.operand_smt(op);
            if sym.starts_with("fp_") && !place_has_index(p) {
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| fallback_sort.to_owned());
            }
            return sym;
        }
        self.operand_smt(op)
    }

    fn eval_rvalue_smt(
        &mut self,
        rvalue: &Rvalue,
        dest_local: Option<Local>,
        dest_int_ty: Option<IntTy>,
        dest_float_ty: Option<FloatTy>,
        dest_sort: &str,
        ir: Option<&IrModule>,
    ) -> String {
        match rvalue {
            Rvalue::Use(op) => {
                if let (Operand::Copy(p) | Operand::Move(p), Some(dl)) = (op, dest_local) {
                    if place_has_field_after_index(p) {
                        return self.fresh_sym_for_local(dl);
                    }
                    if let Some(sl) = p.as_local() {
                        if let Some(&idx_aliased) = self.indexed_ref_alias.get(&sl) {
                            self.indexed_ref_alias.insert(dl, idx_aliased);
                        } else if let Some(&aliased) = self.ref_alias.get(&sl) {
                            self.ref_alias.insert(dl, aliased);
                        } else if self.local_is_scope_ptr.contains(&sl) {
                            self.ref_alias.insert(dl, (sl, None));
                            self.local_is_scope_ptr.insert(dl);
                            if let Some(&reg) = self.local_scope_region.get(&sl) {
                                self.local_scope_region.insert(dl, reg);
                            }
                        } else if self.local_is_ref.contains(&sl) {
                            self.ref_alias.insert(dl, (sl, None));
                            self.local_is_ref.insert(dl);
                        }
                        if self.cell_val.contains_key(&(sl, None)) {
                            self.ref_alias.entry(dl).or_insert((sl, None));
                        }
                    }
                }
                self.eval_operand_with_sort(op, dest_sort)
            }
            Rvalue::Convert { operand: op, to } => {
                let src_flt = self.float_ty_for_operand(op);
                let src_int = self.int_ty_for_operand(op);
                let dst_flt = dest_float_ty.or_else(|| {
                    ir.and_then(|im| match im.tys.get(*to) {
                        Some(TyKind::Float(f)) => Some(*f),
                        _ => None,
                    })
                });
                let dst_int = dest_int_ty.or_else(|| {
                    ir.and_then(|im| match im.tys.get(*to) {
                        Some(TyKind::Int(i)) => Some(*i),
                        _ => None,
                    })
                });
                let src_sort = match (src_flt, src_int) {
                    (Some(fty), _) => float_smt_sort(fty),
                    (None, Some(_)) => "Int",
                    _ => dest_sort,
                };
                let inner = self.eval_operand_with_sort(op, src_sort);
                match (src_flt, src_int, dst_flt, dst_int) {
                    (Some(a), _, Some(b), _) if a == b => inner,
                    (Some(FloatTy::F64), _, Some(FloatTy::F32), _) => {
                        if let Some(bits) = crate::numeric_ops::eval_f64_to_f32_const(&inner) {
                            crate::numeric_ops::format_ieee_float_bits(
                                FloatTy::F32,
                                u128::from(bits),
                            )
                        } else {
                            format!("((_ to_fp 8 24) RNE {inner})")
                        }
                    }
                    (Some(FloatTy::F32), _, Some(FloatTy::F64), _) => {
                        if let Some(bits) = crate::numeric_ops::eval_f32_to_f64_const(&inner) {
                            crate::numeric_ops::format_ieee_float_bits(
                                FloatTy::F64,
                                u128::from(bits),
                            )
                        } else {
                            format!("((_ to_fp 11 53) RNE {inner})")
                        }
                    }
                    (None, Some(_), Some(FloatTy::F32), _) => {
                        format!("((_ to_fp 8 24) RNE (to_real {inner}))")
                    }
                    (None, Some(_), Some(FloatTy::F64), _) => {
                        format!("((_ to_fp 11 53) RNE (to_real {inner}))")
                    }
                    (Some(_), _, None, Some(dst_ity)) => {
                        if let Some(v) = crate::numeric_ops::eval_float_to_int_const(
                            &inner,
                            dst_ity,
                            self.pointer_width,
                        ) {
                            crate::numeric_ops::format_smt_signed(v)
                        } else {
                            format!("(to_int (fp.to_real {inner}))")
                        }
                    }
                    (None, Some(_), None, Some(_)) => {
                        // Checked integer conversion: `rvalue_normal_guard` enforces range on the
                        // normal edge, so value is preserved on normal continuation!
                        inner
                    }
                    _ => {
                        self.over_approximated = true;
                        self.alloc_fresh_dest_sym(dest_local, dst_int, dest_sort, "convert")
                    }
                }
            }
            Rvalue::Unary { op, operand } => {
                let is_flt =
                    dest_float_ty.is_some() || self.float_ty_for_operand(operand).is_some();
                let int_not_ty = if matches!(op, UnOp::Not)
                    && dest_sort != "Bool"
                    && !self.is_bool_operand(operand)
                {
                    dest_int_ty.or_else(|| self.int_ty_for_operand(operand))
                } else {
                    None
                };
                let sort = if matches!(op, UnOp::Not) && int_not_ty.is_none() {
                    "Bool"
                } else if is_flt {
                    dest_sort
                } else {
                    "Int"
                };
                let inner = self.eval_operand_with_sort(operand, sort);
                match op {
                    UnOp::Not => {
                        if let Some(ity) = int_not_ty {
                            crate::numeric_ops::encode_int_bitnot_smt(
                                ity,
                                self.pointer_width,
                                &inner,
                            )
                        } else {
                            format!("(not {inner})")
                        }
                    }
                    UnOp::Neg => {
                        if is_flt {
                            if let Some(fv) = crate::numeric_ops::parse_smt_ieee_float_const(&inner)
                            {
                                match fv.negate() {
                                    zil_base::numeric::FloatValue::F32(b) => {
                                        crate::numeric_ops::format_ieee_float_bits(
                                            FloatTy::F32,
                                            u128::from(b),
                                        )
                                    }
                                    zil_base::numeric::FloatValue::F64(b) => {
                                        crate::numeric_ops::format_ieee_float_bits(
                                            FloatTy::F64,
                                            u128::from(b),
                                        )
                                    }
                                }
                            } else {
                                format!("(fp.neg {inner})")
                            }
                        } else {
                            format!("(- {inner})")
                        }
                    }
                    UnOp::WrappingNeg => {
                        let ity = dest_int_ty.or_else(|| self.int_ty_for_operand(operand));
                        if let Some(ity) = ity {
                            smt_wrap_int_for_width(&format!("(- {inner})"), ity, self.pointer_width)
                        } else {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "wneg")
                        }
                    }
                }
            }
            Rvalue::Binary { op, lhs, rhs } => {
                let lhs_post_idx = matches!(
                    lhs,
                    Operand::Copy(p) | Operand::Move(p) if place_has_field_after_index(p)
                );
                let rhs_post_idx = matches!(
                    rhs,
                    Operand::Copy(p) | Operand::Move(p) if place_has_field_after_index(p)
                );
                if matches!(op, BinOp::Eq | BinOp::Ne) && (lhs_post_idx || rhs_post_idx) {
                    return self.alloc_sym("Bool", "elem_cmp");
                }
                let is_flt = dest_float_ty.is_some()
                    || self.float_ty_for_operand(lhs).is_some()
                    || self.float_ty_for_operand(rhs).is_some();
                let is_bool_bitwise = matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor)
                    && (dest_sort == "Bool"
                        || (self.is_bool_operand(lhs) && self.is_bool_operand(rhs)));
                let op_sort = if is_flt {
                    self.float_ty_for_operand(lhs)
                        .or_else(|| self.float_ty_for_operand(rhs))
                        .or(dest_float_ty)
                        .map(float_smt_sort)
                        .unwrap_or(dest_sort)
                } else if is_bool_bitwise {
                    "Bool"
                } else {
                    "Int"
                };
                let l = self.eval_operand_with_sort(lhs, op_sort);
                let r = self.eval_operand_with_sort(rhs, op_sort);
                if is_flt {
                    return match op {
                        BinOp::Add => format!("(fp.add RNE {l} {r})"),
                        BinOp::Sub => format!("(fp.sub RNE {l} {r})"),
                        BinOp::Mul => format!("(fp.mul RNE {l} {r})"),
                        BinOp::Div => format!("(fp.div RNE {l} {r})"),
                        BinOp::Rem => {
                            if let Some(fmod_smt) =
                                crate::numeric_ops::eval_smt_float_fmod_const(&l, &r)
                            {
                                fmod_smt
                            } else {
                                self.over_approximated = true;
                                self.unsupported_rvalue_reason.get_or_insert_with(|| {
                                    "symbolic floating-point remainder `%` (`fmod`) is not supported in SMT encoding"
                                        .to_owned()
                                });
                                self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "fmod_unsup")
                            }
                        }
                        BinOp::Eq => format!("(fp.eq {l} {r})"),
                        BinOp::Ne => format!("(not (fp.eq {l} {r}))"),
                        BinOp::Lt => format!("(fp.lt {l} {r})"),
                        BinOp::Le => format!("(fp.leq {l} {r})"),
                        BinOp::Gt => format!("(fp.gt {l} {r})"),
                        BinOp::Ge => format!("(fp.geq {l} {r})"),
                        _ => {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "fp_op")
                        }
                    };
                }
                if is_bool_bitwise {
                    return match op {
                        BinOp::BitAnd => format!("(and {l} {r})"),
                        BinOp::BitOr => format!("(or {l} {r})"),
                        BinOp::BitXor => format!("(xor {l} {r})"),
                        _ => unreachable!(),
                    };
                }
                let dst_int_ty = dest_int_ty
                    .or_else(|| self.int_ty_for_operand(lhs))
                    .or_else(|| self.int_ty_for_operand(rhs));
                let pw = self.pointer_width;
                match op {
                    BinOp::Add => format!("(+ {l} {r})"),
                    BinOp::Sub => format!("(- {l} {r})"),
                    BinOp::Mul => format!("(* {l} {r})"),
                    BinOp::Div => smt_trunc_div(&l, &r),
                    BinOp::Rem => smt_trunc_rem(&l, &r),
                    BinOp::WrappingAdd => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(+ {l} {r})"), ity, pw))
                        .unwrap_or_else(|| {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "wadd")
                        }),
                    BinOp::WrappingSub => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(- {l} {r})"), ity, pw))
                        .unwrap_or_else(|| {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "wsub")
                        }),
                    BinOp::WrappingMul => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(* {l} {r})"), ity, pw))
                        .unwrap_or_else(|| {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, None, dest_sort, "wmul")
                        }),
                    BinOp::Eq => format!("(= {l} {r})"),
                    BinOp::Ne => format!("(not (= {l} {r}))"),
                    BinOp::Lt => format!("(< {l} {r})"),
                    BinOp::Le => format!("(<= {l} {r})"),
                    BinOp::Gt => format!("(> {l} {r})"),
                    BinOp::Ge => format!("(>= {l} {r})"),
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                        if let Some(ity) = dst_int_ty {
                            if matches!(op, BinOp::Shl | BinOp::Shr)
                                && crate::numeric_ops::parse_smt_int_const(&r).is_none()
                            {
                                let sym = self.alloc_fresh_dest_sym(
                                    dest_local,
                                    Some(ity),
                                    dest_sort,
                                    "shift",
                                );
                                if let Some(axioms) =
                                    crate::numeric_ops::encode_symbolic_shift_axioms(
                                        *op, ity, pw, &l, &r, &sym,
                                    )
                                {
                                    self.pending_facts.extend(axioms);
                                }
                                sym
                            } else if let Some(exact) =
                                crate::numeric_ops::encode_int_bitwise_or_shift_smt(
                                    *op, ity, pw, &l, &r,
                                )
                            {
                                exact
                            } else {
                                // Truly symbolic general bitwise op: havoc to fresh bounded symbol
                                // AND mark `over_approximated` so SAT yields `CandidateCounterexample`,
                                // NEVER false concrete `Refuted`!
                                self.over_approximated = true;
                                self.alloc_fresh_dest_sym(
                                    dest_local, dst_int_ty, dest_sort, "bitop",
                                )
                            }
                        } else {
                            self.over_approximated = true;
                            self.alloc_fresh_dest_sym(dest_local, dst_int_ty, dest_sort, "bitop")
                        }
                    }
                }
            }
            Rvalue::Len(place) => {
                // Exact constant length for fixed-size arrays (`[T; N]`).
                if let PlaceRoot::Local(src_loc) = place.root {
                    if let Some(fi) = first_field_proj_before_index(place) {
                        let root = self
                            .ref_alias
                            .get(&src_loc)
                            .map(|(b, _)| *b)
                            .unwrap_or(src_loc);
                        if let Some(&arr_len) = self.field_array_len.get(&(root, fi)) {
                            return arr_len.to_string();
                        }
                    } else {
                        let root = self
                            .ref_alias
                            .get(&src_loc)
                            .map(|(b, _)| *b)
                            .unwrap_or(src_loc);
                        if let Some(&arr_len) = self
                            .local_array_len
                            .get(&src_loc)
                            .or_else(|| self.local_array_len.get(&root))
                        {
                            return arr_len.to_string();
                        }
                    }
                }
                let pw = crate::reuse::normalize_pointer_width(self.pointer_width);
                let max_len = ((1u128 << (pw - 1)) - 1).to_string();
                if let PlaceRoot::Local(src_loc) = place.root {
                    if let Some(existing) = self.len_cache.get(&src_loc).cloned() {
                        existing
                    } else {
                        let sym = self.alloc_fresh_dest_sym(dest_local, dest_int_ty, "Int", "len");
                        self.sym_bounds
                            .insert(sym.clone(), ("0".to_owned(), max_len));
                        self.len_cache.insert(src_loc, sym.clone());
                        sym
                    }
                } else {
                    let sym = self.alloc_fresh_dest_sym(dest_local, dest_int_ty, "Int", "len");
                    self.sym_bounds
                        .insert(sym.clone(), ("0".to_owned(), max_len));
                    sym
                }
            }
            _ => self.alloc_fresh_dest_sym(dest_local, dest_int_ty, dest_sort, "rvalue"),
        }
    }
}

pub(crate) fn resolve_ir_place_ty(func: &Function, place: &Place, tys: &TyTable) -> Option<TyId> {
    let PlaceRoot::Local(loc) = place.root else {
        return None;
    };
    let mut ty = func.body.locals.get(loc.index())?.ty;
    for proj in &place.projections {
        match proj {
            Projection::Deref => match tys.get(ty)? {
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. } => ty = *pointee,
                _ => return None,
            },
            Projection::Field(fr) => {
                while let Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. },
                ) = tys.get(ty)
                {
                    ty = *pointee;
                }
                let adt = tys.adt(fr.adt);
                let variant = adt.variants.get(fr.variant.0 as usize)?;
                ty = variant.fields.get(fr.field.0 as usize)?.ty;
            }
            Projection::Index(_) | Projection::ConstIndex(_) => {
                while let Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. },
                ) = tys.get(ty)
                {
                    ty = *pointee;
                }
                match tys.get(ty)? {
                    TyKind::Array { element, .. }
                    | TyKind::Slice(element)
                    | TyKind::Opaque(OpaqueTy::Vec { element }) => ty = *element,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(ty)
}

pub(crate) fn int_ty_bounds(ty: IntTy, pointer_width: u32) -> (String, String) {
    crate::numeric_ops::int_bounds_smt(ty, pointer_width)
}

fn sign_extend(ty: IntTy, bits: u128, pointer_width: u32) -> i128 {
    let pw = crate::reuse::normalize_pointer_width(pointer_width);
    match ty {
        IntTy::I8 => i128::from(bits as i8),
        IntTy::I16 => i128::from(bits as i16),
        IntTy::I32 => i128::from(bits as i32),
        IntTy::I64 => i128::from(bits as i64),
        IntTy::Isize => {
            let shift = 128 - pw;
            ((bits << shift) as i128) >> shift
        }
        IntTy::U8 => i128::from(bits as u8),
        IntTy::U16 => i128::from(bits as u16),
        IntTy::U32 => i128::from(bits as u32),
        IntTy::U64 => i128::from(bits as u64),
        IntTy::Usize => {
            let mask = (1u128 << pw) - 1;
            (bits & mask) as i128
        }
    }
}

/// Tri-state trap classification for Body-IR `Assign` (`dest = rvalue`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RvalueTrapCheck {
    /// Provably total rvalue with no runtime trap guard.
    NoTrap,
    /// Checked rvalue with an explicit normal-execution guard `(tag, guard_smt)`.
    Checked(String, String),
    /// Unmodeled / unsupported trapping operation — MUST fail closed (`Unsupported`/`Incomplete`, NEVER `NoTrap`!).
    Unsupported(String, String),
}

pub(crate) fn place_has_any_index_proj(place: &Place) -> bool {
    place
        .projections
        .iter()
        .any(|p| matches!(p, Projection::Index(_) | Projection::ConstIndex(_)))
}

pub(crate) fn operand_has_any_index_proj(op: &Operand) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) => place_has_any_index_proj(p),
        Operand::Const(_) | Operand::Pooled(_) => false,
    }
}

/// Sound constructive existential witness candidate for a function `#spec ensures` clause
/// (`ensures exists x: T, body`).
#[derive(Clone, Debug)]
pub(crate) struct ConstructiveExistsWitness {
    /// When pre-simplification `D(body)` is NOT syntactically trivially true, this quantifier-free
    /// universal VC proves `∀ x ∈ Domain(T). D(body)` and MUST be discharged BEFORE accepting the
    /// witness (so a witness can NEVER hide undefinedness on another input!).
    pub domain_vc: Option<crate::smt::SmtVc>,
    /// Human-readable description of the verified concrete witness (e.g. `i = 255`).
    pub witness_desc: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GroundVal {
    Bool(bool),
    Int(zil_syntax::formal::FormalInt),
}

fn collect_exists_int_cands(
    var: &str,
    expr: &zil_syntax::formal::FormalExpr,
    out: &mut Vec<zil_syntax::formal::FormalInt>,
) {
    use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalInt, FormalUnOp};
    let mut push = |v: FormalInt| {
        if !out.contains(&v) {
            out.push(v);
        }
    };
    match expr {
        FormalExpr::Int(v) => {
            push(v.clone());
        }
        FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr: inner,
        } => {
            if let FormalExpr::Int(v) = inner.as_ref() {
                push(v.negate());
            } else {
                collect_exists_int_cands(var, inner, out);
            }
        }
        FormalExpr::Unary { expr: inner, .. } | FormalExpr::Old(inner) => {
            collect_exists_int_cands(var, inner, out);
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let extract_const = |e: &FormalExpr| -> Option<FormalInt> {
                match e {
                    FormalExpr::Int(v) => Some(v.clone()),
                    FormalExpr::Unary {
                        op: FormalUnOp::Neg,
                        expr: inner,
                    } => match inner.as_ref() {
                        FormalExpr::Int(v) => Some(v.negate()),
                        _ => None,
                    },
                    _ => None,
                }
            };
            let is_var = |e: &FormalExpr| matches!(e, FormalExpr::Ident(n) if n == var);
            if matches!(
                op,
                FormalBinOp::Eq
                    | FormalBinOp::Ne
                    | FormalBinOp::Lt
                    | FormalBinOp::Le
                    | FormalBinOp::Gt
                    | FormalBinOp::Ge
            ) {
                let c_opt = if is_var(lhs) {
                    extract_const(rhs)
                } else if is_var(rhs) {
                    extract_const(lhs)
                } else {
                    None
                };
                if let Some(c) = c_opt {
                    let one = FormalInt::one();
                    push(c.clone());
                    push(c.sub(&one));
                    push(c.add(&one));
                }
            }
            collect_exists_int_cands(var, lhs, out);
            collect_exists_int_cands(var, rhs, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_exists_int_cands(var, cond, out);
            collect_exists_int_cands(var, then_br, out);
            collect_exists_int_cands(var, else_br, out);
        }
        FormalExpr::Call { args, .. } => {
            for a in args {
                collect_exists_int_cands(var, a, out);
            }
        }
        FormalExpr::Quant {
            var: qv, body: qb, ..
        } if qv != var => {
            collect_exists_int_cands(var, qb, out);
        }
        _ => {}
    }
}

fn subst_formal_var(
    expr: &zil_syntax::formal::FormalExpr,
    var: &str,
    replacement: &zil_syntax::formal::FormalExpr,
) -> zil_syntax::formal::FormalExpr {
    use zil_syntax::formal::FormalExpr;
    match expr {
        FormalExpr::Ident(name) if name == var => replacement.clone(),
        FormalExpr::Unary { op, expr: inner } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_var(inner, var, replacement)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_var(lhs, var, replacement)),
            rhs: Box::new(subst_formal_var(rhs, var, replacement)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_formal_var(cond, var, replacement)),
            then_br: Box::new(subst_formal_var(then_br, var, replacement)),
            else_br: Box::new(subst_formal_var(else_br, var, replacement)),
        },
        FormalExpr::Quant {
            kind,
            var: qv,
            ty,
            body,
        } => {
            if qv == var {
                expr.clone()
            } else {
                FormalExpr::Quant {
                    kind: *kind,
                    var: qv.clone(),
                    ty: ty.clone(),
                    body: Box::new(subst_formal_var(body, var, replacement)),
                }
            }
        }
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| subst_formal_var(a, var, replacement))
                .collect(),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_formal_var(base, var, replacement)),
            name: name.clone(),
        },
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_formal_var(base, var, replacement)),
            index: Box::new(subst_formal_var(index, var, replacement)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_formal_var(base, var, replacement)),
            start: start
                .as_ref()
                .map(|s| Box::new(subst_formal_var(s, var, replacement))),
            end: end
                .as_ref()
                .map(|e| Box::new(subst_formal_var(e, var, replacement))),
        },
        FormalExpr::Old(inner) => {
            FormalExpr::Old(Box::new(subst_formal_var(inner, var, replacement)))
        }
        FormalExpr::ListLit(items) => FormalExpr::ListLit(
            items
                .iter()
                .map(|it| subst_formal_var(it, var, replacement))
                .collect(),
        ),
        _ => expr.clone(),
    }
}

fn eval_closed_spec_formal_expr(expr: &zil_syntax::formal::FormalExpr) -> Option<GroundVal> {
    use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalInt, FormalUnOp};
    match expr {
        FormalExpr::Bool(b) => Some(GroundVal::Bool(*b)),
        FormalExpr::Int(v) => Some(GroundVal::Int(v.clone())),
        FormalExpr::Unary { op, expr: inner } => match (op, eval_closed_spec_formal_expr(inner)?) {
            (FormalUnOp::Not, GroundVal::Bool(b)) => Some(GroundVal::Bool(!b)),
            (FormalUnOp::Neg, GroundVal::Int(v)) => Some(GroundVal::Int(v.negate())),
            _ => None,
        },
        FormalExpr::Binary { op, lhs, rhs } => match op {
            FormalBinOp::And => match eval_closed_spec_formal_expr(lhs)? {
                GroundVal::Bool(false) => Some(GroundVal::Bool(false)),
                GroundVal::Bool(true) => match eval_closed_spec_formal_expr(rhs)? {
                    GroundVal::Bool(b) => Some(GroundVal::Bool(b)),
                    _ => None,
                },
                _ => None,
            },
            FormalBinOp::Or => match eval_closed_spec_formal_expr(lhs)? {
                GroundVal::Bool(true) => Some(GroundVal::Bool(true)),
                GroundVal::Bool(false) => match eval_closed_spec_formal_expr(rhs)? {
                    GroundVal::Bool(b) => Some(GroundVal::Bool(b)),
                    _ => None,
                },
                _ => None,
            },
            FormalBinOp::Implies => match eval_closed_spec_formal_expr(lhs)? {
                GroundVal::Bool(false) => Some(GroundVal::Bool(true)),
                GroundVal::Bool(true) => match eval_closed_spec_formal_expr(rhs)? {
                    GroundVal::Bool(b) => Some(GroundVal::Bool(b)),
                    _ => None,
                },
                _ => None,
            },
            FormalBinOp::Iff => match (
                eval_closed_spec_formal_expr(lhs)?,
                eval_closed_spec_formal_expr(rhs)?,
            ) {
                (GroundVal::Bool(a), GroundVal::Bool(b)) => Some(GroundVal::Bool(a == b)),
                _ => None,
            },
            FormalBinOp::Eq => Some(GroundVal::Bool(
                eval_closed_spec_formal_expr(lhs)? == eval_closed_spec_formal_expr(rhs)?,
            )),
            FormalBinOp::Ne => Some(GroundVal::Bool(
                eval_closed_spec_formal_expr(lhs)? != eval_closed_spec_formal_expr(rhs)?,
            )),
            FormalBinOp::Lt | FormalBinOp::Le | FormalBinOp::Gt | FormalBinOp::Ge => match (
                eval_closed_spec_formal_expr(lhs)?,
                eval_closed_spec_formal_expr(rhs)?,
            ) {
                (GroundVal::Int(a), GroundVal::Int(b)) => Some(GroundVal::Bool(match op {
                    FormalBinOp::Lt => a < b,
                    FormalBinOp::Le => a <= b,
                    FormalBinOp::Gt => a > b,
                    FormalBinOp::Ge => a >= b,
                    _ => unreachable!(),
                })),
                _ => None,
            },
            FormalBinOp::Add | FormalBinOp::Sub | FormalBinOp::Mul => match (
                eval_closed_spec_formal_expr(lhs)?,
                eval_closed_spec_formal_expr(rhs)?,
            ) {
                (GroundVal::Int(a), GroundVal::Int(b)) => Some(GroundVal::Int(match op {
                    FormalBinOp::Add => a.add(&b),
                    FormalBinOp::Sub => a.sub(&b),
                    FormalBinOp::Mul => a.mul(&b),
                    _ => unreachable!(),
                })),
                _ => None,
            },
            FormalBinOp::Div | FormalBinOp::Mod => match (
                eval_closed_spec_formal_expr(lhs)?,
                eval_closed_spec_formal_expr(rhs)?,
            ) {
                (GroundVal::Int(a), GroundVal::Int(b)) => {
                    let av = a.to_signed_wide()?;
                    let bv = b.to_signed_wide()?;
                    if bv == 0 {
                        return None;
                    }
                    let res = match op {
                        FormalBinOp::Div => av.checked_div(bv)?,
                        FormalBinOp::Mod => av.checked_rem(bv)?,
                        _ => unreachable!(),
                    };
                    Some(GroundVal::Int(FormalInt::from_signed_wide(res)))
                }
                _ => None,
            },
            _ => None,
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => match eval_closed_spec_formal_expr(cond)? {
            GroundVal::Bool(true) => eval_closed_spec_formal_expr(then_br),
            GroundVal::Bool(false) => eval_closed_spec_formal_expr(else_br),
            _ => None,
        },
        _ => None,
    }
}

/// Sound constructive existential witness verifier for `#spec ensures` (`exists x: T, body`):
/// 1. Type-checks and lowers `ens` via [`crate::expr::FormalEvalCtx`] (catching all name/type errors).
/// 2. Computes pre-simplification `D(body)` across the ENTIRE declared domain `T` (`∀ x ∈ T. D(body)`).
///    If non-trivial, emits a quantifier-free universal `domain_vc` that MUST be discharged before
///    accepting any witness (so `exists i: u8, i == 1 || (8 / i == 1)` is strictly REJECTED!).
/// 3. Searches concrete witnesses `w` strictly within `Domain(T)` (`lo(T) <= w <= hi(T)`, so
///    `exists i: u8, i == 256` is strictly REJECTED!) and evaluates `body[var := w]` exactly to `true`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_find_spec_exists_witness(
    ens: &zil_syntax::formal::FormalExpr,
    exit_env: &SymEnv,
    entry_env: &SymEnv,
    func: &Function,
    ir: &IrModule,
    ret_smt: &str,
    reach_exit: &str,
    ctx_declared: &BTreeMap<String, String>,
    ctx_hyps: &[String],
    vc_name: String,
    pointer_width: u32,
    models: &[zil_syntax::formal::ModelFnDecl],
    spec_lets: &BTreeMap<String, crate::expr::SpecLetBinding>,
) -> Result<Option<ConstructiveExistsWitness>, crate::expr::ExprError> {
    use crate::domain::{domain_env_for_models, domain_of_definition, is_trivially_true};
    use crate::expr::{FormalEvalCtx, LogicExpr, LogicTy};
    use zil_syntax::formal::{FormalExpr, FormalInt, FormalQuant};

    let FormalExpr::Quant {
        kind: FormalQuant::Exists,
        var,
        body,
        ..
    } = ens
    else {
        return Ok(None);
    };

    let pw = crate::reuse::normalize_pointer_width(pointer_width);
    let mut extra = BTreeMap::new();
    extra.insert("result".to_owned(), ret_smt.to_owned());
    let mut local_decls = ctx_declared.clone();
    let mut fctx = FormalEvalCtx {
        cur: exit_env,
        entry: entry_env,
        func: Some(func),
        ir: Some(ir),
        extra: &extra,
        contrib_deltas: None,
        declared: &mut local_decls,
        bound_vars: BTreeMap::new(),
        qvar_counter: 0,
        allow_standalone_idents: false,
        allow_uninterpreted_calls: false,
    };
    let logic = fctx.lower_to_logic_with_models_and_lets(ens, models, spec_lets)?;
    let LogicExpr::Quant {
        kind: FormalQuant::Exists,
        var_sym,
        var_ty,
        body: logic_body,
    } = logic
    else {
        return Ok(None);
    };

    // Substitute concrete `result` literal when known on all normal exits (and not shadowed by `var`).
    let body_with_res = if var != "result" {
        if let Some(rv) = crate::numeric_ops::parse_smt_int_const(ret_smt) {
            subst_formal_var(
                body,
                "result",
                &FormalExpr::Int(FormalInt::from_signed_wide(rv)),
            )
        } else if ret_smt == "true" {
            subst_formal_var(body, "result", &FormalExpr::Bool(true))
        } else if ret_smt == "false" {
            subst_formal_var(body, "result", &FormalExpr::Bool(false))
        } else {
            (**body).clone()
        }
    } else {
        (**body).clone()
    };

    // Collect candidate witnesses strictly within `Domain(var_ty)`!
    let mut candidates: Vec<(FormalExpr, String)> = Vec::new();
    let mut var_bounds_smt: Option<(String, String)> = None;
    let var_smt_sort: &str;
    match var_ty {
        LogicTy::Bool => {
            var_smt_sort = "Bool";
            candidates.push((FormalExpr::Bool(false), format!("{var} = false")));
            candidates.push((FormalExpr::Bool(true), format!("{var} = true")));
        }
        LogicTy::Int(width) => {
            var_smt_sort = "Int";
            let mut int_cands: Vec<FormalInt> = Vec::new();
            collect_exists_int_cands(var, &body_with_res, &mut int_cands);
            for small in [0i64, 1, -1, 2, -2] {
                let v = FormalInt::from_i64(small);
                if !int_cands.contains(&v) {
                    int_cands.push(v);
                }
            }
            if let Some((lo, hi)) = width.bounds(pw) {
                var_bounds_smt = Some((lo.to_smt_str(), hi.to_smt_str()));
                if !int_cands.contains(&lo) {
                    int_cands.push(lo.clone());
                }
                if !int_cands.contains(&hi) {
                    int_cands.push(hi.clone());
                }
                // Filter STRICTLY to `w ∈ [lo, hi]`!
                int_cands.retain(|v| v.in_range(&lo, &hi));
            }
            for v in int_cands {
                let desc = format!("{var} = {}", v.to_smt_str());
                candidates.push((FormalExpr::Int(v), desc));
            }
        }
        _ => return Ok(None),
    }

    // Verify exact ground evaluation of `body[var := w] == true` for some `w ∈ Domain(var_ty)`.
    let mut found_witness: Option<String> = None;
    for (cand, desc) in candidates {
        let inst = subst_formal_var(&body_with_res, var, &cand);
        if eval_closed_spec_formal_expr(&inst) == Some(GroundVal::Bool(true)) {
            found_witness = Some(desc);
            break;
        }
    }
    let Some(witness_desc) = found_witness else {
        return Ok(None);
    };

    // Enforce pre-simplification `∀ var ∈ Domain(var_ty). D(body)` BEFORE accepting the witness!
    let dom_env = domain_env_for_models(models, pw);
    let d_body = domain_of_definition(&logic_body, &dom_env);
    let domain_vc = if is_trivially_true(&d_body) {
        None
    } else {
        local_decls
            .entry(var_sym.clone())
            .or_insert_with(|| var_smt_sort.to_owned());
        let declarations: Vec<String> = local_decls
            .iter()
            .map(|(n, s)| format!("(declare-const {n} {s})"))
            .collect();
        let mut hypotheses: Vec<String> = ctx_hyps.to_vec();
        if let Some((lo_s, hi_s)) = var_bounds_smt {
            hypotheses.push(format!("(and (<= {lo_s} {var_sym}) (<= {var_sym} {hi_s}))"));
        }
        if reach_exit != "true" {
            hypotheses.push(reach_exit.to_owned());
        }
        let conclusion = d_body.emit_smt_for_width(pw);
        let logic = crate::passive_ssa::select_smt_logic(&declarations, &hypotheses, &conclusion);
        Some(crate::smt::SmtVc {
            name: vc_name,
            logic: logic.to_owned(),
            declarations,
            hypotheses,
            conclusion,
            allow_vacuous: false,
        })
    };

    Ok(Some(ConstructiveExistsWitness {
        domain_vc,
        witness_desc,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smt::{SmtVc, check_vc};

    #[test]
    fn prophecy_reborrow_preserves_distinct_borrow_identities() {
        let mut ps = ProphecyStore::default();
        let a = ps.open_borrow("x0".to_owned(), None);
        let b = ps.open_borrow("x0".to_owned(), Some(a));
        ps.write_borrow(b, "1".to_owned());
        ps.resolve_borrow(b);
        assert_eq!(ps.get(a).unwrap().cur_sym, "fin_b1");
        ps.write_borrow(a, "2".to_owned());
        ps.resolve_borrow(a);

        let vc = SmtVc {
            name: "prophecy_reborrow_distinct".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![
                "(declare-const fin_b0 Int)".to_owned(),
                "(declare-const fin_b1 Int)".to_owned(),
            ],
            hypotheses: ps.constraints().to_vec(),
            conclusion: "(and (= fin_b1 1) (= fin_b0 2) (not (= fin_b1 fin_b0)))".to_owned(),
            allow_vacuous: false,
        };
        let res = check_vc(&vc, SmtSolver::Z3, false);
        assert!(
            res.is_proved(false),
            "prophecy reborrow proof failed: {res:?}"
        );
    }

    #[test]
    fn domain_heap_whole_parent_write_invalidates_child_projection() {
        let mut heap = DomainHeap::default();
        let alloc = heap.fresh_alloc("obj0".to_owned());
        let child = LogicPlacePath {
            alloc,
            fields: vec![0, 1],
        };
        heap.write(child.clone(), "42".to_owned());
        assert_eq!(heap.read(&child), Some("42"));
        heap.write(
            LogicPlacePath {
                alloc,
                fields: Vec::new(),
            },
            "obj1".to_owned(),
        );
        assert_eq!(heap.read(&child), None);
    }

    #[test]
    fn p0_3_truncating_div_and_rem_match_zil_interpreter() {
        let vc_good = SmtVc {
            name: "trunc_div_rem_good".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![],
            hypotheses: vec!["true".to_owned()],
            conclusion: format!(
                "(and (= {} (- 1)) (= {} (- 1)) (= {} (- 1)) (= {} 1) (= {} 1) (= {} (- 1)))",
                smt_trunc_div("(- 3)", "2"),
                smt_trunc_rem("(- 3)", "2"),
                smt_trunc_div("3", "(- 2)"),
                smt_trunc_rem("3", "(- 2)"),
                smt_trunc_div("(- 3)", "(- 2)"),
                smt_trunc_rem("(- 3)", "(- 2)"),
            ),
            allow_vacuous: false,
        };
        assert!(
            check_vc(&vc_good, SmtSolver::Z3, false).is_proved(false),
            "truncating div/rem must match ZIL interpreter across all 4 quadrants"
        );

        let vc_euclid_wrong = SmtVc {
            name: "trunc_div_euclid_rejected".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![],
            hypotheses: vec!["true".to_owned()],
            conclusion: format!("(= {} (- 2))", smt_trunc_div("(- 3)", "2")),
            allow_vacuous: false,
        };
        assert!(
            !check_vc(&vc_euclid_wrong, SmtSolver::Z3, false).is_proved(false),
            "Euclidean `-3 / 2 == -2` MUST be refuted!"
        );
    }
}
