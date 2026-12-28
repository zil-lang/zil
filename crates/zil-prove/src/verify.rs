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
    BinOp, ConstValue, FieldIdx, Function, IntTy, Local, Module as IrModule, Operand, Place,
    PlaceRoot, Projection, Rvalue, TyId, TyKind, TyTable, UnOp,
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

fn smt_sort_for_ir_ty(tys: &TyTable, ty: TyId) -> &'static str {
    if is_vec_ty(tys, ty) {
        "(Seq Int)"
    } else if matches!(tys.get(ty), Some(TyKind::Bool)) {
        "Bool"
    } else {
        "Int"
    }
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
    pub(crate) local_adt: BTreeMap<Local, zil_ir::body::AdtId>,
    pub(crate) local_bounds: BTreeMap<Local, (String, String)>,
    pub(crate) sym_bounds: BTreeMap<String, (String, String)>,
    pub(crate) field_expr: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_sort: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_bounds: BTreeMap<(Local, FieldIdx), (String, String)>,
    pub(crate) field_version: BTreeMap<(Local, FieldIdx), HeapVersion>,
    pub(crate) adt_field_names: BTreeMap<(Local, String), FieldIdx>,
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
            local_adt: BTreeMap::new(),
            local_bounds: BTreeMap::new(),
            sym_bounds: BTreeMap::new(),
            field_expr: BTreeMap::new(),
            field_sort: BTreeMap::new(),
            field_bounds: BTreeMap::new(),
            field_version: BTreeMap::new(),
            adt_field_names: BTreeMap::new(),
            name_to_local: BTreeMap::new(),
            ref_alias: BTreeMap::new(),
            indexed_ref_alias: BTreeMap::new(),
            len_cache: BTreeMap::new(),
            declared: BTreeMap::new(),
            sym_labels: BTreeMap::new(),
            heap_version: HeapVersion::default(),
            counter: 0,
            pointer_width: 64,
        }
    }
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
        let tys = &ir.tys;
        let pw = crate::reuse::normalize_pointer_width(pointer_width);
        let mut env = Self {
            pointer_width: pw,
            ..Self::default()
        };
        for (i, decl) in func.body.locals.iter().enumerate() {
            let loc = Local::from_index(i);
            let label = decl.name.clone().unwrap_or_else(|| format!("local_{i}"));
            if let Some(name) = &decl.name {
                env.name_to_local.entry(name.clone()).or_insert(loc);
            }
            if matches!(tys.get(decl.ty), Some(TyKind::Ref { .. })) {
                env.local_is_ref.insert(loc);
            }
            if let Some(TyKind::ScopePtr { region, .. }) = tys.get(decl.ty) {
                env.local_is_scope_ptr.insert(loc);
                env.local_scope_region.insert(loc, *region);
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
                if let Some(TyKind::Int(ity)) = tys.get(f.ty) {
                    let b = int_ty_bounds(*ity, self.pointer_width);
                    self.field_bounds.insert((loc, fidx), b.clone());
                    self.sym_bounds.insert(fsym, b);
                }
            }
        }
    }

    pub(crate) fn fresh_sym_for_local(&mut self, l: Local) -> String {
        let sort = if self.local_is_seq.contains(&l) {
            "(Seq Int)"
        } else if self.local_is_bool.contains(&l) {
            "Bool"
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
    /// (`ScopePtr`) field and non-ADT `ScopePtr` local NOT explicitly covered by `explicit_stables`.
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

    pub(crate) fn is_int_place(&self, p: &Place) -> bool {
        p.as_local().is_some_and(|l| self.local_is_int.contains(&l))
    }

    pub(crate) fn int_ty_for_place(&self, p: &Place) -> Option<IntTy> {
        p.as_local()
            .and_then(|l| self.local_int_ty.get(&l).copied())
    }

    pub(crate) fn int_ty_for_operand(&self, op: &Operand) -> Option<IntTy> {
        match op {
            Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
            Operand::Copy(p) | Operand::Move(p) => self.int_ty_for_place(p),
            _ => None,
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
                if let PlaceRoot::Local(base) = p.root
                    && let Some(fi) = first_field_proj_before_index(p)
                {
                    let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                    return self.field_sort.get(&(root, fi)).map(String::as_str) == Some("Bool");
                }
                false
            }
            _ => false,
        }
    }

    pub(crate) fn int_bounds_for_place(&self, p: &Place) -> (String, String) {
        p.as_local()
            .and_then(|l| self.local_bounds.get(&l).cloned())
            .unwrap_or_else(|| int_ty_bounds(IntTy::Isize, self.pointer_width))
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
            Operand::Copy(p) | Operand::Move(p) => {
                if let PlaceRoot::Local(base) = p.root {
                    let base_expr = if let Some(fi) = first_field_proj_before_index(p) {
                        let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                        self.field_expr.get(&(root, fi)).cloned()
                    } else if let Some(&(root, Some(fi))) = self.ref_alias.get(&base) {
                        self.field_expr.get(&(root, fi)).cloned()
                    } else if p
                        .projections
                        .iter()
                        .any(|pr| matches!(pr, Projection::Deref))
                        && let Some(&(root, None)) = self.ref_alias.get(&base)
                    {
                        self.local_expr.get(&root).cloned()
                    } else {
                        self.local_expr.get(&base).cloned()
                    };
                    let mut expr = base_expr.unwrap_or_else(|| format!("l_{}", base.0));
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

    /// Havocs other `ScopePtr` locals in the same region that may alias `root` on a direct write.
    fn havoc_aliased_scope_ptrs(&mut self, root: Local, written_field: Option<FieldIdx>) {
        let Some(&reg) = self.local_scope_region.get(&root) else {
            return;
        };
        let root_adt = self.local_adt.get(&root).copied();
        let others: Vec<Local> = self
            .local_is_scope_ptr
            .iter()
            .copied()
            .filter(|&sl| {
                sl != root
                    && self.local_scope_region.get(&sl) == Some(&reg)
                    && self.ref_alias.get(&sl).map(|(b, _)| *b) != Some(root)
                    && (root_adt.is_none()
                        || !self.local_adt.contains_key(&sl)
                        || self.local_adt.get(&sl).copied() == root_adt)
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
        if dest.as_local().is_none()
            && let PlaceRoot::Local(base) = dest.root
        {
            // Any write through an index projection (`arr[i] = v`, `s[i] = v`, `s.arr[i] = v`,
            // `arr[i].val = v`) MUST havoc the owning `(Seq Int)` container.
            if place_has_index(dest) {
                self.havoc_place_container(dest);
                return;
            }
            if let Some(fi) = first_field_proj_before_index(dest) {
                let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                let val = self.eval_rvalue_smt(rvalue, None);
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
                let val = self.eval_rvalue_smt(rvalue, None);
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
            } else {
                self.havoc_all_fields_of(d);
            }
        }
        self.ref_alias.remove(&d);
        self.indexed_ref_alias.remove(&d);
        let expr = self.eval_rvalue_smt(rvalue, Some(d));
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

    fn eval_operand_with_sort(&mut self, op: &Operand, fallback_sort: &str) -> String {
        if let Operand::Copy(p) | Operand::Move(p) = op
            && place_has_field_after_index(p)
        {
            return self.alloc_sym(fallback_sort, "elem_field");
        }
        self.operand_smt(op)
    }

    fn eval_rvalue_smt(&mut self, rvalue: &Rvalue, dest_local: Option<Local>) -> String {
        match rvalue {
            Rvalue::Use(op) | Rvalue::Convert { operand: op, .. } => {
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
                    }
                }
                self.eval_operand_with_sort(op, "Int")
            }
            Rvalue::Unary { op, operand } => {
                let sort = if matches!(op, UnOp::Not) {
                    "Bool"
                } else {
                    "Int"
                };
                let inner = self.eval_operand_with_sort(operand, sort);
                match op {
                    UnOp::Not => format!("(not {inner})"),
                    UnOp::Neg => format!("(- {inner})"),
                    UnOp::WrappingNeg => {
                        if let Some(ity) =
                            dest_local.and_then(|l| self.local_int_ty.get(&l).copied())
                        {
                            smt_wrap_int_for_width(&format!("(- {inner})"), ity, self.pointer_width)
                        } else if let Some(dl) = dest_local {
                            self.fresh_sym_for_local(dl)
                        } else {
                            format!("(- {inner})")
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
                let l = self.eval_operand_with_sort(lhs, "Int");
                let r = self.eval_operand_with_sort(rhs, "Int");
                let dst_int_ty = dest_local.and_then(|l| self.local_int_ty.get(&l).copied());
                let pw = self.pointer_width;
                match op {
                    BinOp::Add => format!("(+ {l} {r})"),
                    BinOp::Sub => format!("(- {l} {r})"),
                    BinOp::Mul => format!("(* {l} {r})"),
                    BinOp::Div => smt_trunc_div(&l, &r),
                    BinOp::Rem => smt_trunc_rem(&l, &r),
                    BinOp::WrappingAdd => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(+ {l} {r})"), ity, pw))
                        .unwrap_or_else(|| format!("(+ {l} {r})")),
                    BinOp::WrappingSub => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(- {l} {r})"), ity, pw))
                        .unwrap_or_else(|| format!("(- {l} {r})")),
                    BinOp::WrappingMul => dst_int_ty
                        .map(|ity| smt_wrap_int_for_width(&format!("(* {l} {r})"), ity, pw))
                        .unwrap_or_else(|| format!("(* {l} {r})")),
                    BinOp::Eq => format!("(= {l} {r})"),
                    BinOp::Ne => format!("(not (= {l} {r}))"),
                    BinOp::Lt => format!("(< {l} {r})"),
                    BinOp::Le => format!("(<= {l} {r})"),
                    BinOp::Gt => format!("(> {l} {r})"),
                    BinOp::Ge => format!("(>= {l} {r})"),
                    _ => dest_local
                        .map(|dl| self.fresh_sym_for_local(dl))
                        .unwrap_or_else(|| "0".to_owned()),
                }
            }
            Rvalue::Len(place) => {
                let pw = crate::reuse::normalize_pointer_width(self.pointer_width);
                let max_len = ((1u128 << (pw - 1)) - 1).to_string();
                if let PlaceRoot::Local(src_loc) = place.root {
                    if let Some(existing) = self.len_cache.get(&src_loc).cloned() {
                        existing
                    } else if let Some(dl) = dest_local {
                        let sym = self.fresh_sym_for_local(dl);
                        self.sym_bounds
                            .insert(sym.clone(), ("0".to_owned(), max_len));
                        self.len_cache.insert(src_loc, sym.clone());
                        sym
                    } else {
                        "0".to_owned()
                    }
                } else if let Some(dl) = dest_local {
                    let sym = self.fresh_sym_for_local(dl);
                    self.sym_bounds
                        .insert(sym.clone(), ("0".to_owned(), max_len));
                    sym
                } else {
                    "0".to_owned()
                }
            }
            _ => dest_local
                .map(|dl| self.fresh_sym_for_local(dl))
                .unwrap_or_else(|| "0".to_owned()),
        }
    }
}

pub(crate) fn int_ty_bounds(ty: IntTy, pointer_width: u32) -> (String, String) {
    let pw = crate::reuse::normalize_pointer_width(pointer_width);
    match ty {
        IntTy::I8 => ("(- 128)".to_owned(), "127".to_owned()),
        IntTy::I16 => ("(- 32768)".to_owned(), "32767".to_owned()),
        IntTy::I32 => ("(- 2147483648)".to_owned(), "2147483647".to_owned()),
        IntTy::I64 => (
            "(- 9223372036854775808)".to_owned(),
            "9223372036854775807".to_owned(),
        ),
        IntTy::Isize => {
            let half = 1u128 << (pw - 1);
            (format!("(- {half})"), (half - 1).to_string())
        }
        IntTy::U8 => ("0".to_owned(), "255".to_owned()),
        IntTy::U16 => ("0".to_owned(), "65535".to_owned()),
        IntTy::U32 => ("0".to_owned(), "4294967295".to_owned()),
        IntTy::U64 => ("0".to_owned(), "18446744073709551615".to_owned()),
        IntTy::Usize => ("0".to_owned(), ((1u128 << pw) - 1).to_string()),
    }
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
