//! Independent semantic verification of `serial @w { ... }` lexical serial
//! scope executors (`spec/async.md §13.3–§13.4`, `spec/semantic-kernel.md §10.6`).
//!
//! Runs inside `verify_stackless_async_contracts` (shared by `zil-solve` and
//! `zil-check`) directly over Body IR without trusting solver certificates:
//! 1. Interprocedural nested-`serial` rejection (`serial @a { foo() }` or
//!    `serial @a { go { serial @b { ... } } }`).
//! 2. Whole-domain borrow barrier across every suspension point, suspending
//!    call argument, `go` capture, and serial `go` return value:
//!    `∀ b ∈ LiveLoans(p), Dependencies(b) ∩ ReleasedDomains(p) = ∅`.

#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use zil_ir::body::{
    AggregateKind, BlockId, Callee, ClosureId, EdgeKind, FnId, FnRole, InstructionKind,
    IntrinsicOp, Local, Module, OpLocation, OpaqueTy, Operand, Place, PlaceRoot, PlaceTypes,
    Projection, Region, Rvalue, Terminator, TyId, TyKind, TyTable, type_place,
};

use crate::async_verify::{callee_stackless_suspends, resolve_closure_fn, resolve_dyn_id};
use crate::loans::Liveness;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DomainOrigin {
    /// Scope-owning local (or `ScopeArena` / `struct @S` / `&mut ScopeArena`) in this body.
    ScopeLocal(Local),
    /// Active serialized domain inherited from an enclosing `serial @w` call/spawn edge.
    External,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SerialEntryCtx {
    fn_idx: usize,
    is_go_task: bool,
    active_on_entry: bool,
    domain_params: BTreeSet<usize>,
    domain_captures: BTreeSet<usize>,
}

struct BodyPlaceCx<'a> {
    body: &'a zil_ir::body::Body,
    tys: &'a TyTable,
}

impl PlaceTypes for BodyPlaceCx<'_> {
    fn local_ty(&self, local: Local) -> Option<TyId> {
        self.body.locals.get(local.index()).map(|d| d.ty)
    }

    fn capture_ty(&self, index: u32) -> Option<TyId> {
        let cid = self.body.closure?;
        self.tys.closure(cid)?.captures.get(index as usize).copied()
    }

    fn tys(&self) -> &TyTable {
        self.tys
    }
}

/// True if a value of `ty` can carry an ordinary borrow (`T^` / `T~` / slice / wrapper).
/// `ScopePtr` (`T@w`, `dyn Trait@w`, `(dyn Fn^)@w`) is NOT an ordinary borrow and returns `false`.
fn ty_may_carry_ref(module: &Module, ty: TyId) -> bool {
    let mut seen = Vec::new();
    ty_may_carry_ref_in(module, ty, &mut seen)
}

fn ty_may_carry_ref_in(module: &Module, ty: TyId, seen: &mut Vec<TyId>) -> bool {
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let tys = &module.tys;
    let res = match tys.get(ty) {
        Some(TyKind::Ref { .. }) => true,
        Some(
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. },
        ) => false,
        Some(TyKind::Param(_)) => true,
        Some(TyKind::Tuple(elems)) => elems.iter().any(|&e| ty_may_carry_ref_in(module, e, seen)),
        Some(TyKind::Array { element, .. } | TyKind::Slice(element)) => {
            ty_may_carry_ref_in(module, *element, seen)
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            ty_may_carry_ref_in(module, *ok, seen) || ty_may_carry_ref_in(module, *err, seen)
        }
        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
            def.variants.iter().any(|v| {
                v.fields.iter().any(|f| {
                    let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                    ty_may_carry_ref_in(module, fty, seen)
                })
            })
        }),
        Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
            cd.captures.iter().any(|&c| {
                let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                ty_may_carry_ref_in(module, cty, seen)
            })
        }),
        Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => module
            .dyn_impls
            .iter()
            .filter(|di| di.dyn_id == *def)
            .any(|di| ty_may_carry_ref_in(module, di.concrete_ty, seen)),
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::Vec { element: inner }
            | OpaqueTy::VecIntoIter { element: inner }
            | OpaqueTy::Pool { element: inner }
            | OpaqueTy::Cell { inner }
            | OpaqueTy::Mutex { payload: inner }
            | OpaqueTy::MutexGuard { payload: inner, .. }
            | OpaqueTy::AsyncTask { result: inner, .. }
            | OpaqueTy::AsyncTaskReservation { result: inner, .. } => {
                ty_may_carry_ref_in(module, *inner, seen)
            }
            OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::SyncCell(_)
            | OpaqueTy::ScopeArena { .. }
            | OpaqueTy::PoolKey { .. }
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::SerialExec => false,
        },
        None => false,
    };
    seen.pop();
    res
}

/// True if a value of `ty` can carry a `ScopePtr` or scope owner/arena reference.
fn ty_may_carry_scope_ptr(module: &Module, ty: TyId) -> bool {
    let mut seen = Vec::new();
    ty_may_carry_scope_ptr_in(module, ty, &mut seen)
}

fn ty_may_carry_scope_ptr_in(module: &Module, ty: TyId, seen: &mut Vec<TyId>) -> bool {
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let tys = &module.tys;
    let res = match tys.get(ty) {
        Some(TyKind::ScopePtr { .. }) => true,
        Some(TyKind::Ref { pointee, .. }) => ty_may_carry_scope_ptr_in(module, *pointee, seen),
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::ScopeArena { .. } | OpaqueTy::PoolKey { .. } => true,
            OpaqueTy::Vec { element: inner }
            | OpaqueTy::VecIntoIter { element: inner }
            | OpaqueTy::Pool { element: inner }
            | OpaqueTy::Cell { inner }
            | OpaqueTy::Mutex { payload: inner }
            | OpaqueTy::MutexGuard { payload: inner, .. }
            | OpaqueTy::AsyncTask { result: inner, .. }
            | OpaqueTy::AsyncTaskReservation { result: inner, .. } => {
                ty_may_carry_scope_ptr_in(module, *inner, seen)
            }
            OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::SyncCell(_)
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::SerialExec => false,
        },
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .any(|&e| ty_may_carry_scope_ptr_in(module, e, seen)),
        Some(TyKind::Array { element, .. } | TyKind::Slice(element)) => {
            ty_may_carry_scope_ptr_in(module, *element, seen)
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            ty_may_carry_scope_ptr_in(module, *ok, seen)
                || ty_may_carry_scope_ptr_in(module, *err, seen)
        }
        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
            def.scope_addr.is_some()
                || def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        ty_may_carry_scope_ptr_in(module, fty, seen)
                    })
                })
        }),
        Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
            cd.captures.iter().any(|&c| {
                let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                ty_may_carry_scope_ptr_in(module, cty, seen)
            })
        }),
        Some(TyKind::Dyn { .. } | TyKind::BoxDyn { .. } | TyKind::Param(_)) => true,
        Some(
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. },
        )
        | None => false,
    };
    seen.pop();
    res
}

fn is_scope_owner_ty(tys: &TyTable, ty: TyId) -> bool {
    match tys.get(ty) {
        Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => true,
        Some(TyKind::Adt { adt, .. }) => tys.get_adt(*adt).is_some_and(|d| d.scope_addr.is_some()),
        Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
            Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => true,
            Some(TyKind::Adt { adt, .. }) => {
                tys.get_adt(*adt).is_some_and(|d| d.scope_addr.is_some())
            }
            _ => false,
        },
        _ => false,
    }
}

fn is_arena_ref_ty(tys: &TyTable, ty: TyId) -> bool {
    matches!(
        tys.get(ty),
        Some(TyKind::Ref { pointee, .. })
            if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })))
    )
}

fn place_derefs_scope_ptr(place: &Place, cx: &BodyPlaceCx<'_>) -> bool {
    let mut cur_ty = match place.root {
        PlaceRoot::Local(l) => cx.local_ty(l),
        PlaceRoot::Capture(i) => cx.capture_ty(i),
    };
    for (idx, step) in place.projections.iter().enumerate() {
        let Some(ct) = cur_ty else { break };
        if matches!(step, Projection::Deref | Projection::CompactDeref(_))
            && matches!(cx.tys.get(ct), Some(TyKind::ScopePtr { .. }))
        {
            return true;
        }
        cur_ty = type_place(&place.prefix(idx + 1), cx).ok().map(|t| t.ty());
    }
    false
}

fn compute_fn_enters_serial(
    module: &Module,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Vec<bool> {
    let n = module.functions.len();
    let mut enters = vec![false; n];
    for (fi, func) in module.functions.iter().enumerate() {
        if func.body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|i| matches!(i.kind, InstructionKind::SerialEnter { .. }))
        }) {
            enters[fi] = true;
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if enters[fi] {
                continue;
            }
            let mut found = false;
            for block in &func.body.blocks {
                if let Terminator::Call { callee, args, .. } = &block.terminator {
                    match callee {
                        Callee::Direct(g) if g.index() < n && enters[g.index()] => {
                            found = true;
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn(module, &func.body, closure, closure_to_fn)
                                && enters[cfn.index()]
                            {
                                found = true;
                            }
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn
                            | IntrinsicOp::TaskReserveStart
                            | IntrinsicOp::SelectRace
                            | IntrinsicOp::TryJoin),
                        ) => {
                            let check_arg = |arg: &Operand| -> bool {
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, &func.body, p, closure_to_fn)
                                {
                                    enters[cfn.index()]
                                } else {
                                    false
                                }
                            };
                            if *op == IntrinsicOp::GoSpawn {
                                if args.get(1).is_some_and(check_arg) {
                                    found = true;
                                }
                            } else if *op == IntrinsicOp::TaskReserveStart {
                                if args.get(2).is_some_and(check_arg) {
                                    found = true;
                                }
                            } else if args.iter().any(check_arg) {
                                found = true;
                            }
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
                if found {
                    break;
                }
            }
            if found {
                enters[fi] = true;
                changed = true;
            }
        }
    }
    enters
}

fn resolve_closure_def(
    module: &Module,
    body: &zil_ir::body::Body,
    place: &Place,
) -> Option<ClosureId> {
    let cx = BodyPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut ty = type_place(place, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Closure { def, .. } => return Some(*def),
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Never
            | TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Adt { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return None,
        }
    }
    None
}

pub(crate) fn verify_serial_scope_executors(
    module: &Module,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Result<(), (FnId, &'static str)> {
    let fn_enters_serial = compute_fn_enters_serial(module, closure_to_fn);
    let any_serial = fn_enters_serial.iter().any(|&b| b);
    if !any_serial {
        return Ok(());
    }

    let mut visited: HashSet<SerialEntryCtx> = HashSet::new();
    let mut queue: Vec<SerialEntryCtx> = Vec::new();
    for (fi, func) in module.functions.iter().enumerate() {
        let has_local_serial = func.body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|i| matches!(i.kind, InstructionKind::SerialEnter { .. }))
        });
        if has_local_serial {
            let ctx = SerialEntryCtx {
                fn_idx: fi,
                is_go_task: false,
                active_on_entry: false,
                domain_params: BTreeSet::new(),
                domain_captures: BTreeSet::new(),
            };
            if visited.insert(ctx.clone()) {
                queue.push(ctx);
            }
        }
    }

    while let Some(ctx) = queue.pop() {
        verify_one_serial_context(
            module,
            &ctx,
            stackless_suspends,
            closure_to_fn,
            &fn_enters_serial,
            &mut visited,
            &mut queue,
        )?;
    }

    Ok(())
}

const SLOT_PAGE_SIZE: usize = 16;

/// Compact inline set for per-slot domain/alias facts.
///
/// Invariant: `Many(set)` always holds at least 2 elements so structural
/// `PartialEq` matches mathematical set equality and empty/singleton slots
/// require zero heap allocations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum SlotSet<T> {
    #[default]
    Empty,
    One(T),
    Many(BTreeSet<T>),
}

impl<T: Copy + Ord> SlotSet<T> {
    #[inline]
    fn new() -> Self {
        Self::Empty
    }

    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    fn contains(&self, val: &T) -> bool {
        match self {
            Self::Empty => false,
            Self::One(x) => x == val,
            Self::Many(s) => s.contains(val),
        }
    }

    #[inline]
    fn clear(&mut self) {
        *self = Self::Empty;
    }

    #[inline]
    fn insert(&mut self, val: T) -> bool {
        match self {
            Self::Empty => {
                *self = Self::One(val);
                true
            }
            Self::One(x) => {
                if *x == val {
                    false
                } else {
                    let prev = *x;
                    let mut set = BTreeSet::new();
                    set.insert(prev);
                    set.insert(val);
                    *self = Self::Many(set);
                    true
                }
            }
            Self::Many(s) => s.insert(val),
        }
    }

    #[inline]
    fn is_subset(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, _) => true,
            (Self::One(_), Self::Empty) => false,
            (Self::One(a), Self::One(b)) => a == b,
            (Self::One(a), Self::Many(b)) => b.contains(a),
            (Self::Many(_), Self::Empty | Self::One(_)) => false,
            (Self::Many(a), Self::Many(b)) => a.is_subset(b),
        }
    }

    fn union_with(&mut self, other: &Self) -> bool {
        match other {
            Self::Empty => false,
            Self::One(x) => self.insert(*x),
            Self::Many(src) => match self {
                Self::Empty => {
                    *self = Self::Many(src.clone());
                    true
                }
                Self::One(prev) => {
                    let mut set = src.clone();
                    set.insert(*prev);
                    *self = Self::Many(set);
                    true
                }
                Self::Many(dst) => {
                    let before = dst.len();
                    for &item in src {
                        dst.insert(item);
                    }
                    dst.len() != before
                }
            },
        }
    }

    #[inline]
    fn for_each(&self, mut f: impl FnMut(T)) {
        match self {
            Self::Empty => {}
            Self::One(x) => f(*x),
            Self::Many(s) => {
                for &x in s {
                    f(x);
                }
            }
        }
    }

    #[cfg(test)]
    fn to_btree_set(&self) -> BTreeSet<T> {
        let mut out = BTreeSet::new();
        self.for_each(|x| {
            out.insert(x);
        });
        out
    }
}

/// Paged copy-on-write slot array used strictly within a single function's
/// single-threaded dataflow pass (`Rc` never escapes into cross-thread state).
///
/// Unchanged pages are shared by `Rc` across CFG forks and skipped in O(1) via
/// `Rc::ptr_eq` at merges; no-op mutations (clearing an empty slot, assigning
/// an equal set, extending with an existing subset) never trigger `Rc::make_mut`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slots<T> {
    len: usize,
    pages: Vec<Rc<Vec<SlotSet<T>>>>,
}

impl<T: Copy + Ord> Slots<T> {
    fn all_empty(len: usize) -> Self {
        if len == 0 {
            return Self {
                len: 0,
                pages: Vec::new(),
            };
        }
        let full_pages = len / SLOT_PAGE_SIZE;
        let rem = len % SLOT_PAGE_SIZE;
        let mut pages = Vec::with_capacity(full_pages + usize::from(rem > 0));
        if full_pages > 0 {
            let shared_empty = Rc::new(vec![SlotSet::Empty; SLOT_PAGE_SIZE]);
            for _ in 0..full_pages {
                pages.push(Rc::clone(&shared_empty));
            }
        }
        if rem > 0 {
            pages.push(Rc::new(vec![SlotSet::Empty; rem]));
        }
        Self { len, pages }
    }

    fn from_vec(v: Vec<SlotSet<T>>) -> Self {
        let len = v.len();
        if len == 0 {
            return Self {
                len: 0,
                pages: Vec::new(),
            };
        }
        let mut shared_empty: Option<Rc<Vec<SlotSet<T>>>> = None;
        let pages = v
            .chunks(SLOT_PAGE_SIZE)
            .map(|chunk| {
                if chunk.len() == SLOT_PAGE_SIZE && chunk.iter().all(SlotSet::is_empty) {
                    Rc::clone(
                        shared_empty
                            .get_or_insert_with(|| Rc::new(vec![SlotSet::Empty; SLOT_PAGE_SIZE])),
                    )
                } else {
                    Rc::new(chunk.to_vec())
                }
            })
            .collect();
        Self { len, pages }
    }

    #[inline]
    fn slot(&self, i: usize) -> &SlotSet<T> {
        &self.pages[i / SLOT_PAGE_SIZE][i % SLOT_PAGE_SIZE]
    }
}

/// Internal abstraction allowing tests to run block-by-block differential
/// checks comparing paged COW [`Slots`] against a naive `Vec<BTreeSet<T>>`
/// oracle without adding runtime overhead to production builds.
trait SlotStore<T: Copy + Ord>: Clone + PartialEq + Eq {
    fn all_empty(len: usize) -> Self;
    fn from_vec(v: Vec<SlotSet<T>>) -> Self;
    fn contains(&self, i: usize, val: &T) -> bool;
    fn clone_slot(&self, i: usize) -> SlotSet<T>;
    fn union_slot_into(&self, i: usize, dst: &mut SlotSet<T>);
    fn for_each_in_slot(&self, i: usize, f: impl FnMut(T));
    fn set_slot(&mut self, i: usize, val: SlotSet<T>);
    fn clear_slot(&mut self, i: usize);
    fn extend_slot(&mut self, i: usize, src: &SlotSet<T>);
    fn join(&mut self, other: &Self) -> bool;
    #[cfg(test)]
    fn to_normalized(&self) -> Vec<BTreeSet<T>>;
}

impl<T: Copy + Ord> SlotStore<T> for Slots<T> {
    fn all_empty(len: usize) -> Self {
        Slots::all_empty(len)
    }

    fn from_vec(v: Vec<SlotSet<T>>) -> Self {
        Slots::from_vec(v)
    }

    #[inline]
    fn contains(&self, i: usize, val: &T) -> bool {
        self.slot(i).contains(val)
    }

    #[inline]
    fn clone_slot(&self, i: usize) -> SlotSet<T> {
        self.slot(i).clone()
    }

    #[inline]
    fn union_slot_into(&self, i: usize, dst: &mut SlotSet<T>) {
        dst.union_with(self.slot(i));
    }

    #[inline]
    fn for_each_in_slot(&self, i: usize, f: impl FnMut(T)) {
        self.slot(i).for_each(f);
    }

    #[inline]
    fn set_slot(&mut self, i: usize, val: SlotSet<T>) {
        if *self.slot(i) == val {
            return;
        }
        Rc::make_mut(&mut self.pages[i / SLOT_PAGE_SIZE])[i % SLOT_PAGE_SIZE] = val;
    }

    #[inline]
    fn clear_slot(&mut self, i: usize) {
        if self.slot(i).is_empty() {
            return;
        }
        Rc::make_mut(&mut self.pages[i / SLOT_PAGE_SIZE])[i % SLOT_PAGE_SIZE].clear();
    }

    #[inline]
    fn extend_slot(&mut self, i: usize, src: &SlotSet<T>) {
        if src.is_subset(self.slot(i)) {
            return;
        }
        Rc::make_mut(&mut self.pages[i / SLOT_PAGE_SIZE])[i % SLOT_PAGE_SIZE].union_with(src);
    }

    fn join(&mut self, other: &Self) -> bool {
        assert_eq!(self.len, other.len, "Slots::join slot count mismatch");
        assert_eq!(
            self.pages.len(),
            other.pages.len(),
            "Slots::join page count mismatch"
        );
        let mut grew = false;
        for (old_page, next_page) in self.pages.iter_mut().zip(&other.pages) {
            assert_eq!(
                old_page.len(),
                next_page.len(),
                "Slots::join page length mismatch"
            );
            if Rc::ptr_eq(old_page, next_page) {
                continue;
            }
            let needs_update = old_page
                .iter()
                .zip(next_page.iter())
                .any(|(old_set, next_set)| !next_set.is_subset(old_set));
            if !needs_update {
                continue;
            }
            let old_mut = Rc::make_mut(old_page);
            for (old_set, next_set) in old_mut.iter_mut().zip(next_page.iter()) {
                if old_set.union_with(next_set) {
                    grew = true;
                }
            }
        }
        grew
    }

    #[cfg(test)]
    fn to_normalized(&self) -> Vec<BTreeSet<T>> {
        let mut out = Vec::with_capacity(self.len);
        for page in &self.pages {
            for set in page.iter() {
                out.push(set.to_btree_set());
            }
        }
        debug_assert_eq!(out.len(), self.len);
        out
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FlowState<
    P: SlotStore<DomainOrigin> = Slots<DomainOrigin>,
    B: SlotStore<DomainOrigin> = Slots<DomainOrigin>,
    R: SlotStore<usize> = Slots<usize>,
> {
    active_serial: Option<DomainOrigin>,
    ptr_origins: P,
    borrow_origins: B,
    /// Alias/points-to target slots for ordinary references (`&T` / `&mut T` / slices / guards)
    /// so mutations through `&mut Vec` / `&Cell` / `&mut Pool` / `*r = v` propagate back into
    /// underlying container slots and reads through references observe subsequent mutations.
    ref_targets: R,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct NormalizedBlockState {
    active_serial: Option<DomainOrigin>,
    ptr_origins: Vec<BTreeSet<DomainOrigin>>,
    borrow_origins: Vec<BTreeSet<DomainOrigin>>,
    ref_targets: Vec<BTreeSet<usize>>,
}

#[cfg(test)]
#[derive(Default, Debug, PartialEq, Eq)]
struct BlockTrace {
    entry: Vec<Option<NormalizedBlockState>>,
    exit: Vec<Option<NormalizedBlockState>>,
}

fn place_has_deref(place: &Place) -> bool {
    place
        .projections
        .iter()
        .any(|p| matches!(p, Projection::Deref | Projection::CompactDeref(_)))
}

fn verify_one_serial_context(
    module: &Module,
    ctx: &SerialEntryCtx,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
    fn_enters_serial: &[bool],
    visited: &mut HashSet<SerialEntryCtx>,
    queue: &mut Vec<SerialEntryCtx>,
) -> Result<(), (FnId, &'static str)> {
    verify_one_serial_context_with_store::<
        Slots<DomainOrigin>,
        Slots<DomainOrigin>,
        Slots<usize>,
        false,
    >(
        module,
        ctx,
        stackless_suspends,
        closure_to_fn,
        fn_enters_serial,
        visited,
        queue,
        #[cfg(test)]
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_one_serial_context_with_store<P, B, R, const RECORD_TRACE: bool>(
    module: &Module,
    ctx: &SerialEntryCtx,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
    fn_enters_serial: &[bool],
    visited: &mut HashSet<SerialEntryCtx>,
    queue: &mut Vec<SerialEntryCtx>,
    #[cfg(test)] trace: Option<&mut BlockTrace>,
) -> Result<(), (FnId, &'static str)>
where
    P: SlotStore<DomainOrigin>,
    B: SlotStore<DomainOrigin>,
    R: SlotStore<usize>,
{
    let fid = FnId::from_index(ctx.fn_idx);
    let func = &module.functions[ctx.fn_idx];
    let body = &func.body;
    if body.blocks.is_empty() {
        return Ok(());
    }

    let cx = BodyPlaceCx {
        body,
        tys: &module.tys,
    };
    let live = Liveness::compute(body);
    let num_locals = body.locals.len();
    let num_captures = body.captures.len();
    let num_slots = num_locals + num_captures;

    let slot_of_root = |root: PlaceRoot| -> Option<usize> {
        match root {
            PlaceRoot::Local(l) if l.index() < num_locals => Some(l.index()),
            PlaceRoot::Capture(c) if (c as usize) < num_captures => Some(num_locals + c as usize),
            PlaceRoot::Local(_) | PlaceRoot::Capture(_) => None,
        }
    };

    let slot_is_scope_owner = |slot: usize| -> bool {
        if slot < num_locals {
            is_scope_owner_ty(&module.tys, body.locals[slot].ty)
        } else {
            body.captures
                .get(slot - num_locals)
                .is_some_and(|&t| is_scope_owner_ty(&module.tys, t))
        }
    };

    let transitive_ref_targets = |st: &FlowState<P, B, R>, root: PlaceRoot| -> SlotSet<usize> {
        let mut out = SlotSet::new();
        let Some(start) = slot_of_root(root) else {
            return out;
        };
        let mut stack: Vec<usize> = Vec::new();
        st.ref_targets.for_each_in_slot(start, |t| stack.push(t));
        while let Some(t) = stack.pop() {
            if t < num_slots && out.insert(t) {
                st.ref_targets.for_each_in_slot(t, |nxt| {
                    if !out.contains(&nxt) {
                        stack.push(nxt);
                    }
                });
            }
        }
        out
    };

    let slot_and_ref_targets = |st: &FlowState<P, B, R>, root: PlaceRoot| -> SlotSet<usize> {
        let mut out = transitive_ref_targets(st, root);
        if let Some(s) = slot_of_root(root) {
            out.insert(s);
        }
        out
    };

    // Map region parameter `r` to scope-owning parameter local(s) whose type carries `Region::Param(r)`.
    let mut region_param_scopes: HashMap<u32, Vec<Local>> = HashMap::new();
    for p in body.params() {
        if let Some(decl) = body.locals.get(p.index())
            && is_scope_owner_ty(&module.tys, decl.ty)
            && let Some(TyKind::Ref {
                region: Region::Param(r),
                ..
            }) = module.tys.get(decl.ty)
        {
            region_param_scopes.entry(*r).or_default().push(p);
        }
    }

    // Build initial entry state.
    let mut init_ptr: Vec<SlotSet<DomainOrigin>> = vec![SlotSet::Empty; num_slots];

    for (li, decl) in body.locals.iter().enumerate() {
        let l = Local::from_index(li);
        if is_scope_owner_ty(&module.tys, decl.ty) {
            init_ptr[li].insert(DomainOrigin::ScopeLocal(l));
        }
        if li < body.param_count as usize {
            for r in module.tys.regions_in(decl.ty) {
                if let Some(scope_locals) = region_param_scopes.get(&r) {
                    for &sl in scope_locals {
                        init_ptr[li].insert(DomainOrigin::ScopeLocal(sl));
                    }
                }
            }
            if ctx.domain_params.contains(&li) {
                init_ptr[li].insert(DomainOrigin::External);
            }
        }
    }
    for ci in 0..num_captures {
        if ctx.domain_captures.contains(&ci) {
            init_ptr[num_locals + ci].insert(DomainOrigin::External);
        }
    }

    let mut closure_cap_origins: HashMap<ClosureId, Vec<SlotSet<DomainOrigin>>> = HashMap::new();

    let mut in_states: Vec<Option<FlowState<P, B, R>>> = vec![None; body.blocks.len()];
    #[cfg(test)]
    let mut out_states: Vec<Option<NormalizedBlockState>> = if RECORD_TRACE {
        vec![None; body.blocks.len()]
    } else {
        Vec::new()
    };
    in_states[0] = Some(FlowState {
        active_serial: if ctx.active_on_entry {
            Some(DomainOrigin::External)
        } else {
            None
        },
        ptr_origins: P::from_vec(init_ptr),
        borrow_origins: B::all_empty(num_slots),
        ref_targets: R::all_empty(num_slots),
    });
    let mut worklist = vec![0usize];

    while let Some(bi) = worklist.pop() {
        let mut st = in_states[bi].clone().unwrap();
        let block = &body.blocks[bi];

        let place_ptr_origins = |st: &FlowState<P, B, R>, p: &Place| -> SlotSet<DomainOrigin> {
            let mut out = slot_of_root(p.root)
                .map(|s| st.ptr_origins.clone_slot(s))
                .unwrap_or_default();
            if place_has_deref(p) {
                transitive_ref_targets(st, p.root).for_each(|t| {
                    st.ptr_origins.union_slot_into(t, &mut out);
                });
            }
            out
        };
        let place_borrow_origins = |st: &FlowState<P, B, R>, p: &Place| -> SlotSet<DomainOrigin> {
            let mut out = slot_of_root(p.root)
                .map(|s| st.borrow_origins.clone_slot(s))
                .unwrap_or_default();
            if place_has_deref(p) {
                transitive_ref_targets(st, p.root).for_each(|t| {
                    st.borrow_origins.union_slot_into(t, &mut out);
                });
            }
            out
        };
        let place_ref_targets = |st: &FlowState<P, B, R>, p: &Place| -> SlotSet<usize> {
            if place_has_deref(p) {
                let mut out = SlotSet::new();
                transitive_ref_targets(st, p.root).for_each(|t| {
                    st.ref_targets.union_slot_into(t, &mut out);
                });
                out
            } else {
                slot_of_root(p.root)
                    .map(|s| st.ref_targets.clone_slot(s))
                    .unwrap_or_default()
            }
        };
        let place_container_ptrs = |st: &FlowState<P, B, R>, p: &Place| -> SlotSet<DomainOrigin> {
            let mut out = SlotSet::new();
            slot_and_ref_targets(st, p.root).for_each(|t| {
                st.ptr_origins.union_slot_into(t, &mut out);
            });
            out
        };
        let place_container_borrows =
            |st: &FlowState<P, B, R>, p: &Place| -> SlotSet<DomainOrigin> {
                let mut out = SlotSet::new();
                slot_and_ref_targets(st, p.root).for_each(|t| {
                    st.borrow_origins.union_slot_into(t, &mut out);
                });
                out
            };
        let operand_ptr_origins =
            |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<DomainOrigin> {
                match op {
                    Operand::Copy(p) | Operand::Move(p) => place_ptr_origins(st, p),
                    Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
                }
            };
        let operand_borrow_origins =
            |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<DomainOrigin> {
                match op {
                    Operand::Copy(p) | Operand::Move(p) => place_borrow_origins(st, p),
                    Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
                }
            };
        let operand_ref_targets = |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<usize> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_ref_targets(st, p),
                Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
            }
        };
        let operand_target_slots = |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<usize> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => slot_and_ref_targets(st, p.root),
                Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
            }
        };
        let operand_container_ptrs =
            |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<DomainOrigin> {
                match op {
                    Operand::Copy(p) | Operand::Move(p) => place_container_ptrs(st, p),
                    Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
                }
            };
        let operand_container_borrows =
            |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<DomainOrigin> {
                match op {
                    Operand::Copy(p) | Operand::Move(p) => place_container_borrows(st, p),
                    Operand::Const(_) | Operand::Pooled(_) => SlotSet::new(),
                }
            };
        let operand_container_ref_targets =
            |st: &FlowState<P, B, R>, op: &Operand| -> SlotSet<usize> {
                let mut out = SlotSet::new();
                operand_target_slots(st, op).for_each(|t| {
                    st.ref_targets.union_slot_into(t, &mut out);
                });
                out
            };

        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::SerialEnter { scope, .. } => {
                    if st.active_serial.is_some() {
                        return Err((
                            fid,
                            "nested `serial` blocks are not allowed (`spec/async.md §13.4`)",
                        ));
                    }
                    st.active_serial = Some(DomainOrigin::ScopeLocal(*scope));
                }
                InstructionKind::SerialExit { .. } => {
                    st.active_serial = None;
                }
                InstructionKind::StorageDead(l) => {
                    if l.index() < num_locals {
                        st.borrow_origins.clear_slot(l.index());
                        st.ref_targets.clear_slot(l.index());
                        if !is_scope_owner_ty(&module.tys, body.locals[l.index()].ty) {
                            st.ptr_origins.clear_slot(l.index());
                        }
                    }
                }
                InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                    if place.projections.is_empty()
                        && let PlaceRoot::Local(l) = place.root
                        && l.index() < num_locals
                    {
                        st.borrow_origins.clear_slot(l.index());
                    }
                }
                InstructionKind::Assign { dest, value } => {
                    let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                    let mut new_ptr = SlotSet::new();
                    let mut new_borrow = SlotSet::new();
                    let mut new_refs = SlotSet::new();
                    match value {
                        Rvalue::Ref { place, .. }
                        | Rvalue::Reserve { place, .. }
                        | Rvalue::SliceRef { place, .. } => {
                            let base_ptrs = place_ptr_origins(&st, place);
                            let base_borrows = place_borrow_origins(&st, place);
                            if place_has_deref(place) {
                                new_refs = transitive_ref_targets(&st, place.root);
                            } else if let Some(s) = slot_of_root(place.root) {
                                new_refs.insert(s);
                            }
                            let is_shared_dyn_fn = dest_ty.is_some_and(|t| {
                                matches!(
                                    module.tys.get(t),
                                    Some(TyKind::Ref {
                                        mutability: zil_ir::body::Mutability::Shared,
                                        pointee,
                                        ..
                                    }) if matches!(
                                        module.tys.get(*pointee),
                                        Some(TyKind::Dyn { def, .. })
                                            if module
                                                .tys
                                                .get_dyn(*def)
                                                .is_some_and(|d| d.name == "Fn^")
                                    )
                                )
                            });
                            if dest_ty.is_some_and(|t| is_arena_ref_ty(&module.tys, t)) {
                                new_ptr = base_ptrs;
                            } else {
                                let root_is_owner = match place.root {
                                    PlaceRoot::Local(l) => body
                                        .locals
                                        .get(l.index())
                                        .is_some_and(|d| is_scope_owner_ty(&module.tys, d.ty)),
                                    PlaceRoot::Capture(c) => body
                                        .captures
                                        .get(c as usize)
                                        .is_some_and(|&t| is_scope_owner_ty(&module.tys, t)),
                                };
                                if !is_shared_dyn_fn
                                    && !base_ptrs.is_empty()
                                    && (place_derefs_scope_ptr(place, &cx) || root_is_owner)
                                {
                                    new_borrow.union_with(&base_ptrs);
                                }
                                new_borrow.union_with(&base_borrows);
                                if is_shared_dyn_fn
                                    || dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t))
                                {
                                    new_ptr = base_ptrs;
                                }
                            }
                        }
                        Rvalue::Use(op) => {
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                new_ptr = operand_ptr_origins(&st, op);
                            }
                            if dest_ty.is_some_and(|t| ty_may_carry_ref(module, t)) {
                                new_borrow = operand_borrow_origins(&st, op);
                            }
                            new_refs = operand_ref_targets(&st, op);
                        }
                        Rvalue::Aggregate { kind, operands } => {
                            if let AggregateKind::Closure { def, .. } = kind {
                                let entry = closure_cap_origins
                                    .entry(*def)
                                    .or_insert_with(|| vec![SlotSet::Empty; operands.len()]);
                                if entry.len() < operands.len() {
                                    entry.resize_with(operands.len(), SlotSet::new);
                                }
                                for (i, op) in operands.iter().enumerate() {
                                    let ops = operand_container_ptrs(&st, op);
                                    entry[i].union_with(&ops);
                                }
                            }
                            let want_ptr =
                                dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                            let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
                            for op in operands {
                                if want_ptr {
                                    let ops = operand_container_ptrs(&st, op);
                                    new_ptr.union_with(&ops);
                                }
                                if want_ref {
                                    let ops = operand_borrow_origins(&st, op);
                                    new_borrow.union_with(&ops);
                                }
                                let ops = operand_ref_targets(&st, op);
                                new_refs.union_with(&ops);
                            }
                        }
                        Rvalue::ErrorUnion { value: op, .. }
                        | Rvalue::UnsizeDyn { operand: op, .. } => {
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                new_ptr = operand_container_ptrs(&st, op);
                            }
                            if dest_ty.is_some_and(|t| ty_may_carry_ref(module, t)) {
                                new_borrow = operand_borrow_origins(&st, op);
                            }
                            new_refs = operand_ref_targets(&st, op);
                        }
                        Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::Unary { .. }
                        | Rvalue::Binary { .. }
                        | Rvalue::Convert { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::FnRef(_)
                        | Rvalue::ForeignFnRef(_)
                        | Rvalue::StaticUtf(_) => {}
                    }
                    if place_has_deref(dest) {
                        transitive_ref_targets(&st, dest.root).for_each(|t| {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins.extend_slot(t, &new_ptr);
                            }
                            st.borrow_origins.extend_slot(t, &new_borrow);
                            st.ref_targets.extend_slot(t, &new_refs);
                        });
                    } else if let PlaceRoot::Local(dl) = dest.root
                        && dl.index() < num_locals
                    {
                        if dest.projections.is_empty() {
                            if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                                new_ptr.insert(DomainOrigin::ScopeLocal(dl));
                            }
                            st.ptr_origins.set_slot(dl.index(), new_ptr);
                            st.borrow_origins.set_slot(dl.index(), new_borrow);
                            st.ref_targets.set_slot(dl.index(), new_refs);
                        } else {
                            st.ptr_origins.extend_slot(dl.index(), &new_ptr);
                            st.borrow_origins.extend_slot(dl.index(), &new_borrow);
                            st.ref_targets.extend_slot(dl.index(), &new_refs);
                        }
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    let old_ptrs = place_ptr_origins(&st, place);
                    let old_borrows = place_borrow_origins(&st, place);
                    let old_refs = place_ref_targets(&st, place);
                    if old.index() < num_locals {
                        st.ptr_origins.set_slot(old.index(), old_ptrs);
                        st.borrow_origins.set_slot(old.index(), old_borrows);
                        st.ref_targets.set_slot(old.index(), old_refs);
                    }
                    let vp = operand_ptr_origins(&st, value);
                    let vb = operand_borrow_origins(&st, value);
                    let vr = operand_ref_targets(&st, value);
                    if place_has_deref(place) {
                        transitive_ref_targets(&st, place.root).for_each(|t| {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins.extend_slot(t, &vp);
                            }
                            st.borrow_origins.extend_slot(t, &vb);
                            st.ref_targets.extend_slot(t, &vr);
                        });
                    } else if let PlaceRoot::Local(dl) = place.root
                        && dl.index() < num_locals
                    {
                        if place.projections.is_empty() {
                            st.ptr_origins.set_slot(dl.index(), vp);
                            st.borrow_origins.set_slot(dl.index(), vb);
                            st.ref_targets.set_slot(dl.index(), vr);
                        } else {
                            st.ptr_origins.extend_slot(dl.index(), &vp);
                            st.borrow_origins.extend_slot(dl.index(), &vb);
                            st.ref_targets.extend_slot(dl.index(), &vr);
                        }
                    }
                }
                InstructionKind::Swap { left, right } => {
                    let lp = place_ptr_origins(&st, left);
                    let lb = place_borrow_origins(&st, left);
                    let lr = place_ref_targets(&st, left);
                    let rp = place_ptr_origins(&st, right);
                    let rb = place_borrow_origins(&st, right);
                    let rr = place_ref_targets(&st, right);
                    if place_has_deref(left) {
                        transitive_ref_targets(&st, left.root).for_each(|t| {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins.extend_slot(t, &rp);
                            }
                            st.borrow_origins.extend_slot(t, &rb);
                            st.ref_targets.extend_slot(t, &rr);
                        });
                    } else if let PlaceRoot::Local(l) = left.root
                        && l.index() < num_locals
                    {
                        st.ptr_origins.extend_slot(l.index(), &rp);
                        st.borrow_origins.extend_slot(l.index(), &rb);
                        st.ref_targets.extend_slot(l.index(), &rr);
                    }
                    if place_has_deref(right) {
                        transitive_ref_targets(&st, right.root).for_each(|t| {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins.extend_slot(t, &lp);
                            }
                            st.borrow_origins.extend_slot(t, &lb);
                            st.ref_targets.extend_slot(t, &lr);
                        });
                    } else if let PlaceRoot::Local(r) = right.root
                        && r.index() < num_locals
                    {
                        st.ptr_origins.extend_slot(r.index(), &lp);
                        st.borrow_origins.extend_slot(r.index(), &lb);
                        st.ref_targets.extend_slot(r.index(), &lr);
                    }
                }
                InstructionKind::StorageLive(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }

        let mut call_dest_ptrs = SlotSet::new();
        let mut call_dest_borrows = SlotSet::new();
        let mut call_dest_refs = SlotSet::new();
        let mut enqueue_ctx = |next: SerialEntryCtx| {
            if visited.insert(next.clone()) {
                queue.push(next);
            }
        };

        match &block.terminator {
            Terminator::Return { value } => {
                if ctx.is_go_task
                    && let Some(active) = st.active_serial
                    && operand_borrow_origins(&st, value).contains(&active)
                {
                    return Err((
                        fid,
                        "serial task cannot return an ordinary borrow depending on the serialized scope domain (`spec/async.md §13.4`)",
                    ));
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                // 1. Interprocedural checks and propagation when a serial domain is active.
                if let Some(active) = st.active_serial {
                    // Reject calling any function/closure/task that enters another `serial` block.
                    let callee_enters_serial = match callee {
                        Callee::Direct(g) => {
                            fn_enters_serial.get(g.index()).copied().unwrap_or(false)
                        }
                        Callee::Closure { closure, .. } => {
                            resolve_closure_fn(module, body, closure, closure_to_fn)
                                .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                .unwrap_or(false)
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
                        ) => {
                            let cidx = if *op == IntrinsicOp::TaskReserveStart {
                                2
                            } else {
                                1
                            };
                            args.get(cidx)
                                .and_then(|a| match a {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                    }
                                    Operand::Const(_) | Operand::Pooled(_) => None,
                                })
                                .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                .unwrap_or(false)
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            args.iter().any(|a| {
                                matches!(a, Operand::Copy(p) | Operand::Move(p)
                                    if resolve_closure_fn(module, body, p, closure_to_fn)
                                        .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                        .unwrap_or(false))
                            })
                        }
                        Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => false,
                    };
                    if callee_enters_serial {
                        return Err((
                            fid,
                            "nested `serial` blocks are not allowed (`spec/async.md §13.4`)",
                        ));
                    }

                    // Whole-domain borrow barrier at every suspending call (`spec/async.md §13.3`).
                    let is_susp = callee_stackless_suspends(
                        callee,
                        module,
                        body,
                        stackless_suspends,
                        closure_to_fn,
                    );
                    if is_susp {
                        let at = OpLocation {
                            block: BlockId::from_index(bi),
                            instruction: None,
                        };
                        let live_after = live.after(at);
                        let overwritten = if dest.projections.is_empty() {
                            dest.as_local()
                        } else {
                            None
                        };
                        for l_idx in live_after.iter() {
                            if l_idx < num_locals
                                && Some(Local::from_index(l_idx)) != overwritten
                                && st.borrow_origins.contains(l_idx, &active)
                            {
                                return Err((
                                    fid,
                                    "cannot hold borrow of serialized scope domain across a suspension point (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        for ci in 0..num_captures {
                            if st.borrow_origins.contains(num_locals + ci, &active) {
                                return Err((
                                    fid,
                                    "cannot hold captured borrow of serialized scope domain across a suspension point (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        for arg in args {
                            if operand_container_borrows(&st, arg).contains(&active) {
                                return Err((
                                    fid,
                                    "cannot pass borrow of serialized scope domain into a suspending call (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        match callee {
                            Callee::Closure { closure, .. } => {
                                if place_container_borrows(&st, closure).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot invoke suspending closure capturing borrow of serialized scope domain (`spec/async.md §13.3`)",
                                    ));
                                }
                            }
                            Callee::DynSlot { object, .. } => {
                                if operand_container_borrows(&st, object).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot invoke suspending dynamic method on borrow of serialized scope domain (`spec/async.md §13.3`)",
                                    ));
                                }
                            }
                            Callee::Direct(_)
                            | Callee::Indirect(_)
                            | Callee::Foreign(_)
                            | Callee::Intrinsic(_) => {}
                        }
                    }

                    // Propagate serialized domain provenance across calls, `go` spawns, and `dyn` dispatch.
                    let mut arg_domain_params = BTreeSet::new();
                    for (ai, arg) in args.iter().enumerate() {
                        if operand_container_ptrs(&st, arg).contains(&active) {
                            arg_domain_params.insert(ai);
                        }
                    }
                    let closure_domain_caps = |p: &Place| -> BTreeSet<usize> {
                        let mut caps = BTreeSet::new();
                        let Some(cdef) = resolve_closure_def(module, body, p) else {
                            return caps;
                        };
                        if let Some(cap_origins) = closure_cap_origins.get(&cdef) {
                            for (ci, origins) in cap_origins.iter().enumerate() {
                                if origins.contains(&active) {
                                    caps.insert(ci);
                                }
                            }
                        }
                        caps
                    };

                    match callee {
                        Callee::Direct(g) if g.index() < module.functions.len() => {
                            enqueue_ctx(SerialEntryCtx {
                                fn_idx: g.index(),
                                is_go_task: false,
                                active_on_entry: true,
                                domain_params: arg_domain_params,
                                domain_captures: BTreeSet::new(),
                            });
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn(module, body, closure, closure_to_fn)
                            {
                                enqueue_ctx(SerialEntryCtx {
                                    fn_idx: cfn.index(),
                                    is_go_task: false,
                                    active_on_entry: true,
                                    domain_params: arg_domain_params,
                                    domain_captures: closure_domain_caps(closure),
                                });
                            }
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
                        ) => {
                            let cidx = if *op == IntrinsicOp::TaskReserveStart {
                                2
                            } else {
                                1
                            };
                            if let Some(arg) = args.get(cidx) {
                                if operand_container_borrows(&st, arg).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot capture borrow of serialized scope domain into a spawned `go` task (`spec/async.md §13.3`)",
                                    ));
                                }
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                {
                                    enqueue_ctx(SerialEntryCtx {
                                        fn_idx: cfn.index(),
                                        is_go_task: true,
                                        active_on_entry: true,
                                        domain_params: BTreeSet::new(),
                                        domain_captures: closure_domain_caps(p),
                                    });
                                }
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            for arg in args {
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                {
                                    enqueue_ctx(SerialEntryCtx {
                                        fn_idx: cfn.index(),
                                        is_go_task: false,
                                        active_on_entry: true,
                                        domain_params: BTreeSet::new(),
                                        domain_captures: closure_domain_caps(p),
                                    });
                                }
                            }
                        }
                        Callee::DynSlot { object, slot } => {
                            if let Some(dyn_id) = resolve_dyn_id(module, body, object) {
                                let obj_is_domain =
                                    operand_container_ptrs(&st, object).contains(&active);
                                let mut dyn_param_set = BTreeSet::new();
                                if obj_is_domain {
                                    dyn_param_set.insert(0);
                                }
                                for (ai, arg) in args.iter().enumerate() {
                                    if operand_container_ptrs(&st, arg).contains(&active) {
                                        dyn_param_set.insert(ai + 1);
                                    }
                                }
                                for (di_fn_idx, f) in module.functions.iter().enumerate() {
                                    if let FnRole::DynSlotImpl {
                                        dyn_id: d,
                                        concrete_ty,
                                        slot: s,
                                    } = f.sig.role
                                        && d == dyn_id
                                        && s == *slot
                                    {
                                        enqueue_ctx(SerialEntryCtx {
                                            fn_idx: di_fn_idx,
                                            is_go_task: false,
                                            active_on_entry: true,
                                            domain_params: dyn_param_set.clone(),
                                            domain_captures: BTreeSet::new(),
                                        });
                                        if let Some(TyKind::Closure { def, .. }) =
                                            module.tys.get(concrete_ty)
                                            && let Some(&cfn) = closure_to_fn.get(def)
                                        {
                                            let mut cap_set = BTreeSet::new();
                                            if let Some(cap_origins) = closure_cap_origins.get(def)
                                            {
                                                for (ci, origins) in cap_origins.iter().enumerate()
                                                {
                                                    if origins.contains(&active) {
                                                        cap_set.insert(ci);
                                                    }
                                                }
                                            }
                                            if obj_is_domain
                                                && let Some(cdef) = module.tys.closure(*def)
                                            {
                                                for (ci, &cap_ty) in
                                                    cdef.captures.iter().enumerate()
                                                {
                                                    if ty_may_carry_scope_ptr(module, cap_ty) {
                                                        cap_set.insert(ci);
                                                    }
                                                }
                                            }
                                            enqueue_ctx(SerialEntryCtx {
                                                fn_idx: cfn.index(),
                                                is_go_task: false,
                                                active_on_entry: true,
                                                domain_params: arg_domain_params.clone(),
                                                domain_captures: cap_set,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }

                // 2. Propagate container mutations and compute `dest` origins for `CallReturn`.
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                let want_ptr = dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
                match callee {
                    Callee::Intrinsic(
                        IntrinsicOp::ScopePlace { .. }
                        | IntrinsicOp::ScopeTryPlace { .. }
                        | IntrinsicOp::ScopeMergeBegin { .. },
                    ) => {
                        if let Some(a0) = args.first() {
                            call_dest_ptrs = operand_ptr_origins(&st, a0);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::VecPush | IntrinsicOp::PoolPut | IntrinsicOp::CellSet,
                    ) => {
                        if let (Some(c_arg), Some(v_arg)) = (args.first(), args.get(1)) {
                            let vp = operand_container_ptrs(&st, v_arg);
                            let vb = operand_borrow_origins(&st, v_arg);
                            let vr = operand_ref_targets(&st, v_arg);
                            operand_target_slots(&st, c_arg).for_each(|t| {
                                if !slot_is_scope_owner(t) {
                                    st.ptr_origins.extend_slot(t, &vp);
                                }
                                st.borrow_origins.extend_slot(t, &vb);
                                st.ref_targets.extend_slot(t, &vr);
                            });
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecTryPush) => {
                        if let (Some(c_arg), Some(v_arg)) = (args.first(), args.get(1)) {
                            let vp = operand_container_ptrs(&st, v_arg);
                            let vb = operand_borrow_origins(&st, v_arg);
                            let vr = operand_ref_targets(&st, v_arg);
                            operand_target_slots(&st, c_arg).for_each(|t| {
                                if !slot_is_scope_owner(t) {
                                    st.ptr_origins.extend_slot(t, &vp);
                                }
                                st.borrow_origins.extend_slot(t, &vb);
                                st.ref_targets.extend_slot(t, &vr);
                            });
                            if want_ptr {
                                call_dest_ptrs = vp;
                            }
                            if want_ref {
                                call_dest_borrows = vb;
                            }
                            call_dest_refs = vr;
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::CellNew | IntrinsicOp::VecIntoIter | IntrinsicOp::MutexCreate,
                    ) => {
                        if let Some(a0) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, a0);
                            }
                            if want_ref {
                                call_dest_borrows = operand_borrow_origins(&st, a0);
                            }
                            call_dest_refs = operand_ref_targets(&st, a0);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::CellReplace) => {
                        if let Some(c_arg) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, c_arg);
                            }
                            if want_ref {
                                call_dest_borrows = operand_container_borrows(&st, c_arg);
                            }
                            call_dest_refs = operand_container_ref_targets(&st, c_arg);
                            if let Some(v_arg) = args.get(1) {
                                let vp = operand_container_ptrs(&st, v_arg);
                                let vb = operand_borrow_origins(&st, v_arg);
                                let vr = operand_ref_targets(&st, v_arg);
                                operand_target_slots(&st, c_arg).for_each(|t| {
                                    if !slot_is_scope_owner(t) {
                                        st.ptr_origins.extend_slot(t, &vp);
                                    }
                                    st.borrow_origins.extend_slot(t, &vb);
                                    st.ref_targets.extend_slot(t, &vr);
                                });
                            }
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::CellGet
                        | IntrinsicOp::VecPop
                        | IntrinsicOp::PoolRemove
                        | IntrinsicOp::VecIntoIterNext,
                    ) => {
                        if let Some(c_arg) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, c_arg);
                            }
                            if want_ref {
                                call_dest_borrows = operand_container_borrows(&st, c_arg);
                            }
                            call_dest_refs = operand_container_ref_targets(&st, c_arg);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::VecBorrow { .. }
                        | IntrinsicOp::VecSlice { .. }
                        | IntrinsicOp::PoolGet { .. }
                        | IntrinsicOp::MutexLock
                        | IntrinsicOp::MutexValue,
                    ) => {
                        if let Some(a0) = args.first() {
                            call_dest_borrows = operand_container_borrows(&st, a0);
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, a0);
                            }
                            call_dest_refs = operand_target_slots(&st, a0);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::SerialExecNew
                        | IntrinsicOp::TaskScopeNew
                        | IntrinsicOp::ScopeArenaNew { .. }
                        | IntrinsicOp::ScopeArenaReset
                        | IntrinsicOp::ScopeMergeCommit { .. }
                        | IntrinsicOp::ScopeMergeRollback { .. }
                        | IntrinsicOp::PoolNew
                        | IntrinsicOp::PoolLen
                        | IntrinsicOp::VecNew
                        | IntrinsicOp::VecLen
                        | IntrinsicOp::VecCapacity
                        | IntrinsicOp::VecReserve
                        | IntrinsicOp::VecTruncate
                        | IntrinsicOp::VecIntoIterLen
                        | IntrinsicOp::MutexUnlock
                        | IntrinsicOp::GoSpawn
                        | IntrinsicOp::TaskReserveStart
                        | IntrinsicOp::TaskTryReserve
                        | IntrinsicOp::TaskGroupNew
                        | IntrinsicOp::TaskGroupCapacity
                        | IntrinsicOp::TaskGroupAvailable
                        | IntrinsicOp::YieldNow
                        | IntrinsicOp::AsyncSleepUntil
                        | IntrinsicOp::AsyncWaitI32
                        | IntrinsicOp::AsyncWakeI32
                        | IntrinsicOp::AsyncWaitI64
                        | IntrinsicOp::AsyncWakeI64
                        | IntrinsicOp::AsyncIsCancelled
                        | IntrinsicOp::TaskIsReady
                        | IntrinsicOp::TaskScopeWait
                        | IntrinsicOp::TaskScopeCancelWait
                        | IntrinsicOp::AsyncTaskScopeEpoch
                        | IntrinsicOp::AsyncWaitTaskScope
                        | IntrinsicOp::AsyncIoWait
                        | IntrinsicOp::AsyncIoClose,
                    ) => {}
                    Callee::Direct(_)
                    | Callee::Indirect(_)
                    | Callee::Closure { .. }
                    | Callee::DynSlot { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {
                        // Conservatively propagate container/reference mutations performed by
                        // helper functions (e.g. `push_handle(handles~, state)` or `set_cell(cell^, state)`).
                        let mut all_arg_ptrs = SlotSet::new();
                        let mut all_arg_borrows = SlotSet::new();
                        let mut all_arg_refs = SlotSet::new();
                        for arg in args {
                            all_arg_ptrs.union_with(&operand_container_ptrs(&st, arg));
                            all_arg_borrows.union_with(&operand_container_borrows(&st, arg));
                            all_arg_refs.union_with(&operand_ref_targets(&st, arg));
                        }
                        if let Callee::Closure { closure, .. } = callee {
                            all_arg_ptrs.union_with(&place_container_ptrs(&st, closure));
                            all_arg_borrows.union_with(&place_container_borrows(&st, closure));
                            all_arg_refs.union_with(&place_ref_targets(&st, closure));
                        } else if let Callee::DynSlot { object, .. } = callee {
                            all_arg_ptrs.union_with(&operand_container_ptrs(&st, object));
                            all_arg_borrows.union_with(&operand_container_borrows(&st, object));
                            all_arg_refs.union_with(&operand_ref_targets(&st, object));
                        }
                        if !all_arg_ptrs.is_empty() || !all_arg_borrows.is_empty() {
                            for arg in args {
                                let arg_ty = match arg {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        type_place(p, &cx).ok().map(|t| t.ty())
                                    }
                                    Operand::Const(_) | Operand::Pooled(_) => None,
                                };
                                if let Some(ty) = arg_ty
                                    && let Some(TyKind::Ref {
                                        mutability,
                                        pointee,
                                        ..
                                    }) = module.tys.get(ty)
                                    && !is_arena_ref_ty(&module.tys, ty)
                                    && !is_scope_owner_ty(&module.tys, *pointee)
                                {
                                    let writable = *mutability
                                        == zil_ir::body::Mutability::Exclusive
                                        || matches!(
                                            module.tys.get(*pointee),
                                            Some(TyKind::Opaque(
                                                OpaqueTy::Cell { .. } | OpaqueTy::Mutex { .. }
                                            ))
                                        );
                                    if writable {
                                        let dst_ptr = ty_may_carry_scope_ptr(module, *pointee);
                                        let dst_ref = ty_may_carry_ref(module, *pointee);
                                        if dst_ptr || dst_ref {
                                            operand_target_slots(&st, arg).for_each(|t| {
                                                if dst_ptr && !slot_is_scope_owner(t) {
                                                    st.ptr_origins.extend_slot(t, &all_arg_ptrs);
                                                }
                                                if dst_ref {
                                                    st.borrow_origins
                                                        .extend_slot(t, &all_arg_borrows);
                                                    st.ref_targets.extend_slot(t, &all_arg_refs);
                                                }
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        if want_ptr {
                            call_dest_ptrs = all_arg_ptrs.clone();
                        }
                        if want_ref {
                            call_dest_borrows = all_arg_borrows;
                            call_dest_borrows.union_with(&all_arg_ptrs);
                        }
                        call_dest_refs = all_arg_refs;
                    }
                }
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => {}
        }

        #[cfg(test)]
        if RECORD_TRACE {
            out_states[bi] = Some(NormalizedBlockState {
                active_serial: st.active_serial,
                ptr_origins: st.ptr_origins.to_normalized(),
                borrow_origins: st.borrow_origins.to_normalized(),
                ref_targets: st.ref_targets.to_normalized(),
            });
        }

        let valid_edges: Vec<(EdgeKind, usize)> = block
            .terminator
            .edges()
            .into_iter()
            .filter_map(|(edge_kind, target)| {
                let ti = target.index();
                (ti < body.blocks.len()).then_some((edge_kind, ti))
            })
            .collect();
        let edge_count = valid_edges.len();
        let mut st_opt = Some(st);
        for (edge_idx, (edge_kind, ti)) in valid_edges.into_iter().enumerate() {
            let mut next = if edge_idx + 1 == edge_count {
                st_opt.take().expect("last outgoing edge owns flow state")
            } else {
                st_opt
                    .as_ref()
                    .expect("non-last outgoing edge borrows flow state")
                    .clone()
            };
            if edge_kind == EdgeKind::CallReturn
                && let Terminator::Call { dest, .. } = &block.terminator
            {
                if place_has_deref(dest) {
                    transitive_ref_targets(&next, dest.root).for_each(|t| {
                        if !slot_is_scope_owner(t) {
                            next.ptr_origins.extend_slot(t, &call_dest_ptrs);
                        }
                        next.borrow_origins.extend_slot(t, &call_dest_borrows);
                        next.ref_targets.extend_slot(t, &call_dest_refs);
                    });
                } else if let PlaceRoot::Local(dl) = dest.root
                    && dl.index() < num_locals
                {
                    if dest.projections.is_empty() {
                        if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                            call_dest_ptrs.insert(DomainOrigin::ScopeLocal(dl));
                        }
                        next.ptr_origins
                            .set_slot(dl.index(), call_dest_ptrs.clone());
                        next.borrow_origins
                            .set_slot(dl.index(), call_dest_borrows.clone());
                        next.ref_targets
                            .set_slot(dl.index(), call_dest_refs.clone());
                    } else {
                        next.ptr_origins.extend_slot(dl.index(), &call_dest_ptrs);
                        next.borrow_origins
                            .extend_slot(dl.index(), &call_dest_borrows);
                        next.ref_targets.extend_slot(dl.index(), &call_dest_refs);
                    }
                }
            }

            match &mut in_states[ti] {
                None => {
                    in_states[ti] = Some(next);
                    worklist.push(ti);
                }
                Some(existing) => {
                    // Always evaluate all three joins without short-circuiting so
                    // simultaneous growth across ptr/borrow/ref sets at a merge is never lost.
                    let grew_ptr = existing.ptr_origins.join(&next.ptr_origins);
                    let grew_borrow = existing.borrow_origins.join(&next.borrow_origins);
                    let grew_ref = existing.ref_targets.join(&next.ref_targets);
                    if grew_ptr || grew_borrow || grew_ref {
                        worklist.push(ti);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    if RECORD_TRACE && let Some(tr) = trace {
        tr.entry = in_states
            .into_iter()
            .map(|opt| {
                opt.map(|st| NormalizedBlockState {
                    active_serial: st.active_serial,
                    ptr_origins: st.ptr_origins.to_normalized(),
                    borrow_origins: st.borrow_origins.to_normalized(),
                    ref_targets: st.ref_targets.to_normalized(),
                })
            })
            .collect();
        tr.exit = out_states;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_base::{FileId, Span};
    use zil_ir::body::{
        Block, Body, ConstValue, FnSig, Function, Instruction, IntTy, LocalDecl, Mutability,
        ParamEnv, ResumeMode, ScopeAddr,
    };

    /// Completely independent naive `Vec<BTreeSet<T>>` oracle representation with
    /// zero page sharing and zero inline-set representation.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct NaiveBTreeSlots<T>(Vec<BTreeSet<T>>);

    impl<T: Copy + Ord> SlotStore<T> for NaiveBTreeSlots<T> {
        fn all_empty(len: usize) -> Self {
            Self(vec![BTreeSet::new(); len])
        }

        fn from_vec(v: Vec<SlotSet<T>>) -> Self {
            Self(v.into_iter().map(|s| s.to_btree_set()).collect())
        }

        fn contains(&self, i: usize, val: &T) -> bool {
            self.0[i].contains(val)
        }

        fn clone_slot(&self, i: usize) -> SlotSet<T> {
            let mut out = SlotSet::new();
            for &x in &self.0[i] {
                out.insert(x);
            }
            out
        }

        fn union_slot_into(&self, i: usize, dst: &mut SlotSet<T>) {
            for &x in &self.0[i] {
                dst.insert(x);
            }
        }

        fn for_each_in_slot(&self, i: usize, mut f: impl FnMut(T)) {
            for &x in &self.0[i] {
                f(x);
            }
        }

        fn set_slot(&mut self, i: usize, val: SlotSet<T>) {
            self.0[i] = val.to_btree_set();
        }

        fn clear_slot(&mut self, i: usize) {
            self.0[i].clear();
        }

        fn extend_slot(&mut self, i: usize, src: &SlotSet<T>) {
            src.for_each(|x| {
                self.0[i].insert(x);
            });
        }

        fn join(&mut self, other: &Self) -> bool {
            assert_eq!(self.0.len(), other.0.len());
            let mut grew = false;
            for (dst, src) in self.0.iter_mut().zip(&other.0) {
                let before = dst.len();
                for &item in src {
                    dst.insert(item);
                }
                if dst.len() != before {
                    grew = true;
                }
            }
            grew
        }

        fn to_normalized(&self) -> Vec<BTreeSet<T>> {
            self.0.clone()
        }
    }

    fn run_differential_check(
        module: &Module,
        ctx: &SerialEntryCtx,
        stackless_suspends: &[bool],
        fn_enters_serial: &[bool],
    ) -> (Result<(), (FnId, &'static str)>, BlockTrace) {
        let closure_to_fn = HashMap::new();
        let mut cow_visited = HashSet::new();
        let mut cow_queue = Vec::new();
        let mut cow_trace = BlockTrace::default();
        let cow_res = verify_one_serial_context_with_store::<
            Slots<DomainOrigin>,
            Slots<DomainOrigin>,
            Slots<usize>,
            true,
        >(
            module,
            ctx,
            stackless_suspends,
            &closure_to_fn,
            fn_enters_serial,
            &mut cow_visited,
            &mut cow_queue,
            Some(&mut cow_trace),
        );

        let mut naive_visited = HashSet::new();
        let mut naive_queue = Vec::new();
        let mut naive_trace = BlockTrace::default();
        let naive_res = verify_one_serial_context_with_store::<
            NaiveBTreeSlots<DomainOrigin>,
            NaiveBTreeSlots<DomainOrigin>,
            NaiveBTreeSlots<usize>,
            true,
        >(
            module,
            ctx,
            stackless_suspends,
            &closure_to_fn,
            fn_enters_serial,
            &mut naive_visited,
            &mut naive_queue,
            Some(&mut naive_trace),
        );

        assert_eq!(cow_res, naive_res, "COW vs naive verdict mismatch");
        assert_eq!(
            cow_visited, naive_visited,
            "COW vs naive visited contexts mismatch"
        );
        assert_eq!(
            cow_queue, naive_queue,
            "COW vs naive enqueued contexts mismatch"
        );
        assert_eq!(
            cow_trace.entry, naive_trace.entry,
            "COW vs naive per-block ENTRY facts diverged"
        );
        assert_eq!(
            cow_trace.exit, naive_trace.exit,
            "COW vs naive per-block EXIT facts diverged"
        );
        (cow_res, cow_trace)
    }

    fn dummy_span() -> Span {
        Span::new(FileId(0), 0, 0)
    }

    fn inst(kind: InstructionKind) -> Instruction {
        Instruction {
            kind,
            span: dummy_span(),
        }
    }

    fn block(instructions: Vec<Instruction>, terminator: Terminator) -> Block {
        Block {
            instructions,
            terminator,
            terminator_span: dummy_span(),
        }
    }

    fn local_place(i: usize) -> Place {
        Place::local(Local::from_index(i))
    }

    fn deref_local(i: usize) -> Place {
        Place {
            root: PlaceRoot::Local(Local::from_index(i)),
            projections: vec![Projection::Deref],
        }
    }

    #[test]
    fn slots_cow_sharing_guard_and_tail_page_invariants() {
        // 0-slot boundary
        let mut empty0 = Slots::<usize>::all_empty(0);
        assert_eq!(empty0.pages.len(), 0);
        assert!(!empty0.join(&Slots::all_empty(0)));

        // 40 slots => 2 full pages (16 + 16) + 1 tail page (8).
        let base = Slots::<usize>::all_empty(40);
        assert_eq!(base.pages.len(), 3);
        assert_eq!(base.pages[0].len(), 16);
        assert_eq!(base.pages[1].len(), 16);
        assert_eq!(base.pages[2].len(), 8);
        // Full empty pages share the exact same Rc allocation.
        assert!(Rc::ptr_eq(&base.pages[0], &base.pages[1]));

        // Branch A mutates slot 0; branch B must still observe empty slot 0 and share pages 1 & 2.
        let mut branch_a = base.clone();
        let mut branch_b = base.clone();
        let mut one = SlotSet::new();
        one.insert(7);
        branch_a.set_slot(0, one.clone());
        assert!(branch_a.contains(0, &7));
        assert!(!branch_b.contains(0, &7));
        assert!(!Rc::ptr_eq(&branch_a.pages[0], &branch_b.pages[0]));
        assert!(Rc::ptr_eq(&branch_a.pages[1], &branch_b.pages[1]));
        assert!(Rc::ptr_eq(&branch_a.pages[2], &branch_b.pages[2]));

        // No-op mutations must not break Rc sharing.
        let before_page1 = Rc::clone(&branch_a.pages[1]);
        branch_a.clear_slot(16);
        branch_a.set_slot(17, SlotSet::Empty);
        branch_a.extend_slot(18, &SlotSet::Empty);
        assert!(
            Rc::ptr_eq(&branch_a.pages[1], &before_page1),
            "no-op clear/set/extend must not trigger Rc::make_mut"
        );

        // Distinct-Rc equal-content page join must return false and avoid unnecessary COW.
        let mut equal_other = Slots::<usize>::all_empty(40);
        equal_other.set_slot(0, one.clone());
        assert!(!Rc::ptr_eq(&branch_a.pages[0], &equal_other.pages[0]));
        let before_page0 = Rc::clone(&branch_a.pages[0]);
        assert!(!branch_a.join(&equal_other));
        assert!(
            Rc::ptr_eq(&branch_a.pages[0], &before_page0),
            "joining an equal-content distinct page must not clone the target page"
        );

        // Cross-page & tail-page mutations: slot 15 (end page 0), 16 (start page 1), 39 (tail page end).
        let mut tail_val = SlotSet::new();
        tail_val.insert(99);
        branch_b.set_slot(15, tail_val.clone());
        branch_b.set_slot(16, tail_val.clone());
        branch_b.set_slot(39, tail_val.clone());
        assert!(branch_a.join(&branch_b));
        assert!(branch_a.contains(0, &7));
        assert!(branch_a.contains(15, &99));
        assert!(branch_a.contains(16, &99));
        assert!(branch_a.contains(39, &99));
        // Second join with same branch is a fixed point.
        assert!(!branch_a.join(&branch_b));
    }

    #[test]
    #[should_panic(expected = "Slots::join slot count mismatch")]
    fn slots_join_rejects_mismatched_tail_page_lengths() {
        let mut a = Slots::<usize>::all_empty(20);
        let b = Slots::<usize>::all_empty(24);
        let _ = a.join(&b);
    }

    #[test]
    fn differential_diamond_three_sets_simultaneous_growth_and_cross_page_indirect_writes() {
        // 40 locals (3 pages: 16, 16, 8) testing simultaneous growth of ptr_origins,
        // borrow_origins, and ref_targets at BB5 merge, cross-page indirect *r = v writes,
        // Swap, Replace, Drop, StorageDead, and a 2-iteration loop back-edge.
        let mut module = Module::default();
        let unit_ty = module.tys.intern(TyKind::Unit);
        let i32_ty = module.tys.intern(TyKind::Int(IntTy::I32));
        let arena_ty = module.tys.intern(TyKind::Opaque(OpaqueTy::ScopeArena {
            addr: ScopeAddr::Native,
        }));
        let scope_ptr_ty = module.tys.intern(TyKind::ScopePtr {
            region: Region::Static,
            addr: ScopeAddr::Native,
            pointee: i32_ty,
        });
        let ref_i32_ty = module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            pointee: i32_ty,
        });
        let mut_ref_i32_ty = module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            pointee: i32_ty,
        });
        let mut_ref_sptr_ty = module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            pointee: scope_ptr_ty,
        });

        let mut locals = vec![
            LocalDecl {
                ty: i32_ty,
                name: None
            };
            40
        ];
        locals[0].ty = arena_ty;
        locals[1].ty = arena_ty;
        locals[2].ty = i32_ty;
        locals[3].ty = mut_ref_i32_ty;
        locals[4].ty = scope_ptr_ty;
        locals[5].ty = ref_i32_ty;
        locals[16].ty = mut_ref_sptr_ty;
        locals[17].ty = scope_ptr_ty;
        locals[18].ty = scope_ptr_ty;
        locals[37].ty = scope_ptr_ty;
        locals[38].ty = scope_ptr_ty;
        locals[39].ty = i32_ty;

        let bb0 = block(
            vec![inst(InstructionKind::Assign {
                dest: local_place(16),
                value: Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Exclusive,
                    place: local_place(38),
                },
            })],
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::ScopePlace {
                    addr: ScopeAddr::Native,
                }),
                args: vec![Operand::Copy(local_place(0))],
                dest: local_place(17),
                target: BlockId::from_index(1),
                cancel: None,
            },
        );
        let bb1 = block(
            vec![],
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::ScopePlace {
                    addr: ScopeAddr::Native,
                }),
                args: vec![Operand::Copy(local_place(1))],
                dest: local_place(18),
                target: BlockId::from_index(2),
                cancel: None,
            },
        );
        let bb2 = block(
            vec![],
            Terminator::Switch {
                discr: Operand::Copy(local_place(2)),
                arms: vec![(0, BlockId::from_index(3))],
                otherwise: BlockId::from_index(4),
            },
        );
        // Branch A (BB3): sets local 4 = local 17 (ptr 0), local 5 = &*local 17 (borrow 0),
        // local 3 = &mut local 20 (ref_target 20), and indirect *local 16 = local 17 (mutates slot 38).
        let bb3 = block(
            vec![
                inst(InstructionKind::Assign {
                    dest: local_place(4),
                    value: Rvalue::Use(Operand::Copy(local_place(17))),
                }),
                inst(InstructionKind::Assign {
                    dest: local_place(5),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Shared,
                        place: deref_local(17),
                    },
                }),
                inst(InstructionKind::Assign {
                    dest: local_place(3),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: local_place(20),
                    },
                }),
                inst(InstructionKind::Assign {
                    dest: deref_local(16),
                    value: Rvalue::Use(Operand::Copy(local_place(17))),
                }),
            ],
            Terminator::Goto {
                target: BlockId::from_index(5),
            },
        );
        // Branch B (BB4): sets local 4 = local 18 (ptr 1), local 5 = &*local 18 (borrow 1),
        // local 3 = &mut local 39 (ref_target 39 in tail page), indirect *local 16 = local 18.
        let bb4 = block(
            vec![
                inst(InstructionKind::Assign {
                    dest: local_place(4),
                    value: Rvalue::Use(Operand::Copy(local_place(18))),
                }),
                inst(InstructionKind::Assign {
                    dest: local_place(5),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Shared,
                        place: deref_local(18),
                    },
                }),
                inst(InstructionKind::Assign {
                    dest: local_place(3),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: local_place(39),
                    },
                }),
                inst(InstructionKind::Assign {
                    dest: deref_local(16),
                    value: Rvalue::Use(Operand::Copy(local_place(18))),
                }),
            ],
            Terminator::Goto {
                target: BlockId::from_index(5),
            },
        );
        // Merge (BB5) + Loop back-edge (BB6) forcing 2nd iteration non-trivial Swap + Replace + StorageDead + Drop + Return.
        let bb5 = block(
            vec![
                // Swap genuinely distinct slots across page 0 (local 4) and tail page 2 (local 35):
                // local 4 carries ptr_origins {0, 1}; local 35 acquires ref_target 14 in BB6.
                inst(InstructionKind::Swap {
                    left: local_place(4),
                    right: local_place(35),
                }),
                inst(InstructionKind::Replace {
                    place: local_place(37),
                    value: Operand::Copy(local_place(4)),
                    old: Local::from_index(36),
                }),
            ],
            Terminator::Switch {
                discr: Operand::Copy(local_place(2)),
                arms: vec![(1, BlockId::from_index(6))],
                otherwise: BlockId::from_index(7),
            },
        );
        let bb6 = block(
            vec![
                inst(InstructionKind::Assign {
                    dest: local_place(3),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: local_place(15),
                    },
                }),
                inst(InstructionKind::Assign {
                    dest: local_place(35),
                    value: Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: local_place(14),
                    },
                }),
                inst(InstructionKind::StorageDead(Local::from_index(19))),
            ],
            Terminator::Goto {
                target: BlockId::from_index(5),
            },
        );
        // BB7: Drop clears borrow_origins[5], StorageDead clears non-empty non-owners (local 3 ref_targets,
        // local 4 ptr_origins + ref_targets), and StorageDead on scope-owner local 0 preserves ptr_origins[0].
        let bb7 = block(
            vec![
                inst(InstructionKind::Drop {
                    place: local_place(5),
                }),
                inst(InstructionKind::StorageDead(Local::from_index(3))),
                inst(InstructionKind::StorageDead(Local::from_index(4))),
                inst(InstructionKind::StorageDead(Local::from_index(0))),
            ],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );

        module.functions.push(Function {
            name: "diamond_loop_cross_page".into(),
            sig: FnSig {
                params: vec![],
                result: unit_ty,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![],
            },
            body: Body {
                locals,
                param_count: 0,
                captures: vec![],
                closure: None,
                result: unit_ty,
                param_env: ParamEnv::default(),
                drop_flags: vec![],
                blocks: vec![bb0, bb1, bb2, bb3, bb4, bb5, bb6, bb7],
            },
        });

        let ctx = SerialEntryCtx {
            fn_idx: 0,
            is_go_task: false,
            active_on_entry: false,
            domain_params: BTreeSet::new(),
            domain_captures: BTreeSet::new(),
        };
        let (res, trace) = run_differential_check(&module, &ctx, &[false], &[false]);
        assert!(res.is_ok());

        // Verify BB5 entry captured simultaneous growth of all 3 sets (ptr, borrow, ref_targets)
        // AND loop 2nd iteration brought slot 15 into local 3's ref_targets!
        let bb5_in = trace.entry[5].as_ref().expect("BB5 reachable");
        assert_eq!(
            bb5_in.ptr_origins[4],
            BTreeSet::from([
                DomainOrigin::ScopeLocal(Local::from_index(0)),
                DomainOrigin::ScopeLocal(Local::from_index(1)),
            ])
        );
        assert_eq!(
            bb5_in.ptr_origins[38],
            BTreeSet::from([
                DomainOrigin::ScopeLocal(Local::from_index(0)),
                DomainOrigin::ScopeLocal(Local::from_index(1)),
            ])
        );
        assert_eq!(
            bb5_in.borrow_origins[5],
            BTreeSet::from([
                DomainOrigin::ScopeLocal(Local::from_index(0)),
                DomainOrigin::ScopeLocal(Local::from_index(1)),
            ])
        );
        assert_eq!(bb5_in.ref_targets[3], BTreeSet::from([15, 20, 39]));

        // Verify BB5 Swap genuinely mutated both local 4 (gained ref_target 14 from local 35)
        // and local 35 (gained ptr_origins {0, 1} from local 4).
        let bb5_out = trace.exit[5].as_ref().expect("BB5 exit");
        assert_eq!(bb5_out.ref_targets[4], BTreeSet::from([14]));
        assert_eq!(
            bb5_out.ptr_origins[35],
            BTreeSet::from([
                DomainOrigin::ScopeLocal(Local::from_index(0)),
                DomainOrigin::ScopeLocal(Local::from_index(1)),
            ])
        );

        // Verify branch isolation: BB3 exit sees ONLY branch A's origins, BB4 exit sees ONLY branch B's.
        let bb3_out = trace.exit[3].as_ref().expect("BB3 reachable");
        let bb4_out = trace.exit[4].as_ref().expect("BB4 reachable");
        assert_eq!(
            bb3_out.ptr_origins[4],
            BTreeSet::from([DomainOrigin::ScopeLocal(Local::from_index(0))])
        );
        assert_eq!(
            bb4_out.ptr_origins[4],
            BTreeSet::from([DomainOrigin::ScopeLocal(Local::from_index(1))])
        );
        assert_eq!(bb3_out.ref_targets[3], BTreeSet::from([20]));
        assert_eq!(bb4_out.ref_targets[3], BTreeSet::from([39]));

        // Verify BB7 Drop cleared borrow_origins[5], StorageDead cleared non-empty non-owners (3, 4),
        // and StorageDead preserved scope-owner local 0's ptr_origins.
        let bb7_out = trace.exit[7].as_ref().expect("BB7 reachable");
        assert!(bb7_out.borrow_origins[5].is_empty());
        assert!(bb7_out.ref_targets[3].is_empty());
        assert!(bb7_out.ptr_origins[4].is_empty());
        assert!(bb7_out.ref_targets[4].is_empty());
        assert_eq!(
            bb7_out.ptr_origins[0],
            BTreeSet::from([DomainOrigin::ScopeLocal(Local::from_index(0))])
        );
    }

    #[test]
    fn slot_set_exhaustive_algebra_matches_btree_set() {
        let universes: &[&[u32]] = &[&[], &[1], &[2], &[1, 2], &[2, 3], &[1, 2, 3], &[1, 3, 5, 7]];
        let to_slot_set = |xs: &[u32]| -> SlotSet<u32> {
            let mut s = SlotSet::new();
            for &x in xs {
                s.insert(x);
            }
            s
        };
        for &a_slice in universes {
            let a_slot = to_slot_set(a_slice);
            let a_bt: BTreeSet<u32> = a_slice.iter().copied().collect();
            assert_eq!(a_slot.is_empty(), a_bt.is_empty());
            assert_eq!(a_slot.to_btree_set(), a_bt);
            for probe in 0..8 {
                assert_eq!(a_slot.contains(&probe), a_bt.contains(&probe));
            }
            for &b_slice in universes {
                let b_slot = to_slot_set(b_slice);
                let b_bt: BTreeSet<u32> = b_slice.iter().copied().collect();
                assert_eq!(a_slot == b_slot, a_bt == b_bt);
                assert_eq!(a_slot.is_subset(&b_slot), a_bt.is_subset(&b_bt));

                let mut merged_slot = a_slot.clone();
                let mut merged_bt = a_bt.clone();
                let before = merged_bt.len();
                merged_bt.extend(&b_bt);
                let expected_grew = merged_bt.len() != before;
                let actual_grew = merged_slot.union_with(&b_slot);
                assert_eq!(actual_grew, expected_grew);
                assert_eq!(merged_slot.to_btree_set(), merged_bt);
                let mut seen = Vec::new();
                merged_slot.for_each(|x| seen.push(x));
                let expected_order: Vec<u32> = merged_bt.iter().copied().collect();
                assert_eq!(seen, expected_order);
            }
            let mut cleared = a_slot.clone();
            cleared.clear();
            assert!(cleared.is_empty());
            assert_eq!(cleared, SlotSet::Empty);
        }
    }

    #[test]
    fn differential_two_edge_call_return_vs_cancel_isolation() {
        // Passing (`Ok(())`) 2-edge `Terminator::Call` (`CallReturn` + `CallCancel`) verifying
        // that `CallReturn` updates `dest` (ptr_origins) while `CallCancel` does NOT observe
        // `dest`'s update, exercising the `st_opt.clone()` + `st_opt.take()` edge loop live.
        let mut module = Module::default();
        let unit_ty = module.tys.intern(TyKind::Unit);
        let i32_ty = module.tys.intern(TyKind::Int(IntTy::I32));
        let arena_ty = module.tys.intern(TyKind::Opaque(OpaqueTy::ScopeArena {
            addr: ScopeAddr::Native,
        }));
        let scope_ptr_ty = module.tys.intern(TyKind::ScopePtr {
            region: Region::Static,
            addr: ScopeAddr::Native,
            pointee: i32_ty,
        });

        let mut locals = vec![
            LocalDecl {
                ty: i32_ty,
                name: None,
            };
            24
        ];
        locals[0].ty = arena_ty;
        locals[18].ty = scope_ptr_ty; // dest sits in tail page (index 18 >= 16)

        let bb0 = block(
            vec![],
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::ScopePlace {
                    addr: ScopeAddr::Native,
                }),
                args: vec![Operand::Copy(local_place(0))],
                dest: local_place(18),
                target: BlockId::from_index(1),
                cancel: Some(BlockId::from_index(2)),
            },
        );
        let bb1 = block(
            vec![],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );
        let bb2 = block(
            vec![],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );

        module.functions.push(Function {
            name: "two_edge_call_return_vs_cancel".into(),
            sig: FnSig {
                params: vec![],
                result: unit_ty,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![],
            },
            body: Body {
                locals,
                param_count: 0,
                captures: vec![],
                closure: None,
                result: unit_ty,
                param_env: ParamEnv::default(),
                drop_flags: vec![],
                blocks: vec![bb0, bb1, bb2],
            },
        });

        let ctx = SerialEntryCtx {
            fn_idx: 0,
            is_go_task: false,
            active_on_entry: false,
            domain_params: BTreeSet::new(),
            domain_captures: BTreeSet::new(),
        };
        let (res, trace) = run_differential_check(&module, &ctx, &[false], &[false]);
        assert!(res.is_ok());

        let bb1_in = trace.entry[1].as_ref().expect("CallReturn BB1 visited");
        let bb2_in = trace.entry[2].as_ref().expect("CallCancel BB2 visited");
        assert_eq!(
            bb1_in.ptr_origins[18],
            BTreeSet::from([DomainOrigin::ScopeLocal(Local::from_index(0))]),
            "CallReturn successor must observe dest ptr_origins update"
        );
        assert!(
            bb2_in.ptr_origins[18].is_empty(),
            "CallCancel successor must NOT observe CallReturn dest mutation"
        );
    }

    #[test]
    fn differential_active_serial_suspend_cancel_and_nested_rejections() {
        let mut module = Module::default();
        let unit_ty = module.tys.intern(TyKind::Unit);
        let i32_ty = module.tys.intern(TyKind::Int(IntTy::I32));
        let exec_ty = module.tys.intern(TyKind::Opaque(OpaqueTy::SerialExec));
        let arena_ty = module.tys.intern(TyKind::Opaque(OpaqueTy::ScopeArena {
            addr: ScopeAddr::Native,
        }));
        let scope_ptr_ty = module.tys.intern(TyKind::ScopePtr {
            region: Region::Static,
            addr: ScopeAddr::Native,
            pointee: i32_ty,
        });
        let ref_i32_ty = module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            pointee: i32_ty,
        });

        // Case 1: 24 locals (16 + 8 tail page), borrow lives in tail page local 22 across yield
        // with an explicit cancel/defer edge (2 outgoing edges from Call).
        let mut locals = vec![
            LocalDecl {
                ty: i32_ty,
                name: None
            };
            24
        ];
        locals[0].ty = arena_ty;
        locals[1].ty = scope_ptr_ty;
        locals[20].ty = exec_ty;
        locals[22].ty = ref_i32_ty;
        locals[23].ty = unit_ty;

        let bb0 = block(
            vec![inst(InstructionKind::SerialEnter {
                exec: Local::from_index(20),
                scope: Local::from_index(0),
            })],
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::ScopePlace {
                    addr: ScopeAddr::Native,
                }),
                args: vec![Operand::Copy(local_place(0))],
                dest: local_place(1),
                target: BlockId::from_index(1),
                cancel: None,
            },
        );
        let bb1 = block(
            vec![inst(InstructionKind::Assign {
                dest: local_place(22),
                value: Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Shared,
                    place: deref_local(1),
                },
            })],
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::YieldNow),
                args: vec![],
                dest: local_place(23),
                target: BlockId::from_index(2),
                cancel: Some(BlockId::from_index(3)),
            },
        );
        let bb2 = block(
            vec![
                inst(InstructionKind::Assign {
                    dest: local_place(2),
                    value: Rvalue::Use(Operand::Copy(deref_local(22))),
                }),
                inst(InstructionKind::SerialExit {
                    exec: Local::from_index(20),
                }),
            ],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );
        let bb3 = block(
            vec![inst(InstructionKind::SerialExit {
                exec: Local::from_index(20),
            })],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );

        module.functions.push(Function {
            name: "serial_suspend_violation_tail_page".into(),
            sig: FnSig {
                params: vec![],
                result: unit_ty,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![],
            },
            body: Body {
                locals: locals.clone(),
                param_count: 0,
                captures: vec![],
                closure: None,
                result: unit_ty,
                param_env: ParamEnv::default(),
                drop_flags: vec![],
                blocks: vec![bb0, bb1, bb2, bb3],
            },
        });

        // Case 2: nested SerialEnter rejection matches naive oracle verbatim.
        let nested_bb0 = block(
            vec![
                inst(InstructionKind::SerialEnter {
                    exec: Local::from_index(20),
                    scope: Local::from_index(0),
                }),
                inst(InstructionKind::SerialEnter {
                    exec: Local::from_index(20),
                    scope: Local::from_index(0),
                }),
            ],
            Terminator::Return {
                value: Operand::Const(ConstValue::Unit),
            },
        );
        module.functions.push(Function {
            name: "nested_serial_violation".into(),
            sig: FnSig {
                params: vec![],
                result: unit_ty,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![],
            },
            body: Body {
                locals,
                param_count: 0,
                captures: vec![],
                closure: None,
                result: unit_ty,
                param_env: ParamEnv::default(),
                drop_flags: vec![],
                blocks: vec![nested_bb0],
            },
        });

        let ctx0 = SerialEntryCtx {
            fn_idx: 0,
            is_go_task: false,
            active_on_entry: false,
            domain_params: BTreeSet::new(),
            domain_captures: BTreeSet::new(),
        };
        let (res0, _) = run_differential_check(&module, &ctx0, &[true, false], &[true, true]);
        let err0 = res0.expect_err("borrow across suspension in tail page must be rejected");
        assert_eq!(err0.0, FnId::from_index(0));
        assert!(
            err0.1
                .contains("cannot hold borrow of serialized scope domain")
        );

        let ctx1 = SerialEntryCtx {
            fn_idx: 1,
            is_go_task: false,
            active_on_entry: false,
            domain_params: BTreeSet::new(),
            domain_captures: BTreeSet::new(),
        };
        let (res1, _) = run_differential_check(&module, &ctx1, &[true, false], &[true, true]);
        let err1 = res1.expect_err("nested serial block must be rejected");
        assert_eq!(err1.0, FnId::from_index(1));
        assert!(err1.1.contains("nested `serial` blocks"));
    }
}
