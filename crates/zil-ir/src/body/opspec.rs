//! OpSpec: the single definition of what each operation *attempts*.
//!
//! Four parts, each an exhaustive static function over the operation enums:
//!
//! | part        | function                                   |
//! |-------------|--------------------------------------------|
//! | operands    | [`InstructionKind::accesses`], [`Terminator::accesses`] (role per use) |
//! | places      | the same accesses, in evaluation order, plus [`Terminator::edge_accesses`] |
//! | constraints | [`check_instruction`], [`check_terminator`], [`rvalue_ty`] |
//! | effects     | [`InstructionKind::effects`], [`Terminator::effects`] |
//!
//! OpSpec never states that an attempt is safe in the current state; the
//! semantic kernel decides that from these definitions.

use super::ids::{BlockId, FieldIdx, Local, TyId};
use super::inst::{
    AggregateKind, BinOp, BodyCx, Callee, ClosureCallMode, ConstValue, EdgeKind, FnRole, FnSig,
    InstructionKind, IntrinsicOp, Operand, Rvalue, Sigs, Terminator, UnOp,
};
use super::place::{FieldRef, Place, PlaceTyError, type_place};
use super::ty::{AdtKind, IntTy, Mutability, TyKind, ValueClass};
use std::borrow::Cow;

/// Why an operand or place participates in an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OperandRole {
    /// A dynamic index read while evaluating another place.
    Index,
    /// The value of an assignment or replacement.
    Value,
    /// The n-th aggregate component.
    Component(u32),
    Lhs,
    Rhs,
    /// The n-th call argument.
    Arg(u32),
    /// The function-pointer, closure or dyn object being called.
    Callee,
    Discriminant,
    Condition,
    ReturnValue,
    DeferClosure,
    /// The place an operation writes, borrows, drops or replaces.
    Target,
    /// The local receiving a replaced instance.
    ReplacedOld,
}

/// How an operation touches one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaceAccess {
    /// Read a Copy value.
    Copy,
    /// Take the value; the place becomes uninitialized.
    Move,
    /// Initialize an uninitialized place (or overwrite a Copy value).
    Init,
    Borrow(Mutability),
    /// Take a raw pointer (`x.^&` / `x.~&`) without establishing a borrow loan.
    AddrOf {
        write: bool,
    },
    /// End the lifetime of the value and run its cleanup.
    Drop,
    /// Swap the instance at a live place.
    ReplaceInstance,
    /// Read only the active variant/arm tag.
    InspectTag,
    /// Read only the length.
    InspectLen,
    /// Use a closure environment in place for a call.
    CallClosure(ClosureCallMode),
}

/// One access in evaluation order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access<'a> {
    pub place: Cow<'a, Place>,
    pub access: PlaceAccess,
    pub role: OperandRole,
}

/// Effect categories (`_zil_design.md` §4.1). An operation may produce
/// several; none substitutes for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Effect {
    Read,
    Write,
    Init,
    Move,
    Borrow,
    Drop,
    ChangeVariant,
    Relocate,
    ReplaceInstance,
    EndLifetime,
    Create,
    Call,
    Protocol,
    Scope,
    Storage,
    MayTrap,
    Suspend,
}

impl Effect {
    pub const ALL: [Effect; 17] = [
        Effect::Read,
        Effect::Write,
        Effect::Init,
        Effect::Move,
        Effect::Borrow,
        Effect::Drop,
        Effect::ChangeVariant,
        Effect::Relocate,
        Effect::ReplaceInstance,
        Effect::EndLifetime,
        Effect::Create,
        Effect::Call,
        Effect::Protocol,
        Effect::Scope,
        Effect::Storage,
        Effect::MayTrap,
        Effect::Suspend,
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EffectSet(u32);

impl EffectSet {
    pub const EMPTY: EffectSet = EffectSet(0);
    pub fn with(self, effect: Effect) -> Self {
        EffectSet(self.0 | (1 << effect as u8))
    }
    pub fn union(self, other: EffectSet) -> Self {
        EffectSet(self.0 | other.0)
    }
    pub fn contains(self, effect: Effect) -> bool {
        self.0 & (1 << effect as u8) != 0
    }
    pub fn iter(self) -> impl Iterator<Item = Effect> {
        Effect::ALL.into_iter().filter(move |e| self.contains(*e))
    }
}

impl PlaceAccess {
    /// Effects of one access. Exhaustive.
    pub fn effects(self) -> EffectSet {
        let e = EffectSet::EMPTY;
        match self {
            PlaceAccess::Copy | PlaceAccess::InspectTag | PlaceAccess::InspectLen => {
                e.with(Effect::Read)
            }
            PlaceAccess::Move => e.with(Effect::Read).with(Effect::Move),
            PlaceAccess::Init => e.with(Effect::Write).with(Effect::Init),
            PlaceAccess::Borrow(_) => e.with(Effect::Borrow),
            PlaceAccess::AddrOf { .. } => e,
            PlaceAccess::Drop => e.with(Effect::Drop).with(Effect::EndLifetime),
            PlaceAccess::ReplaceInstance => e
                .with(Effect::Write)
                .with(Effect::ReplaceInstance)
                .with(Effect::ChangeVariant),
            PlaceAccess::CallClosure(ClosureCallMode::Shared) => e.with(Effect::Borrow),
            PlaceAccess::CallClosure(ClosureCallMode::Mut) => {
                e.with(Effect::Borrow).with(Effect::Write)
            }
            PlaceAccess::CallClosure(ClosureCallMode::Once) => {
                e.with(Effect::Read).with(Effect::Move)
            }
        }
    }
}

fn push_place<'a>(
    out: &mut Vec<Access<'a>>,
    place: &'a Place,
    access: PlaceAccess,
    role: OperandRole,
) {
    for index in place.index_locals() {
        out.push(Access {
            place: Cow::Owned(Place::local(index)),
            access: PlaceAccess::Copy,
            role: OperandRole::Index,
        });
    }
    for base in place.compact_base_locals() {
        out.push(Access {
            place: Cow::Owned(Place::local(base)),
            access: PlaceAccess::InspectLen,
            role: OperandRole::Index,
        });
    }
    out.push(Access {
        place: Cow::Borrowed(place),
        access,
        role,
    });
}

fn push_operand<'a>(out: &mut Vec<Access<'a>>, operand: &'a Operand, role: OperandRole) {
    match operand {
        Operand::Copy(p) => push_place(out, p, PlaceAccess::Copy, role),
        Operand::Move(p) => push_place(out, p, PlaceAccess::Move, role),
        Operand::Const(_) | Operand::Pooled(_) => {}
    }
}

fn push_rvalue<'a>(out: &mut Vec<Access<'a>>, rvalue: &'a Rvalue) {
    match rvalue {
        Rvalue::Use(o) => push_operand(out, o, OperandRole::Value),
        Rvalue::Ref {
            mutability, place, ..
        } => push_place(
            out,
            place,
            PlaceAccess::Borrow(*mutability),
            OperandRole::Target,
        ),
        Rvalue::Reserve { place, .. } => push_place(
            out,
            place,
            PlaceAccess::Borrow(Mutability::Shared),
            OperandRole::Target,
        ),
        Rvalue::SliceRef {
            mutability,
            place,
            start,
            end,
            ..
        } => {
            if let Some(s) = start {
                push_operand(out, s, OperandRole::Index);
            }
            if let Some(e) = end {
                push_operand(out, e, OperandRole::Index);
            }
            push_place(
                out,
                place,
                PlaceAccess::Borrow(*mutability),
                OperandRole::Target,
            );
        }
        Rvalue::AddrOf { write, place } => push_place(
            out,
            place,
            PlaceAccess::AddrOf { write: *write },
            OperandRole::Target,
        ),
        Rvalue::PtrCast { operand, .. } | Rvalue::UnsizeDyn { operand, .. } => {
            push_operand(out, operand, OperandRole::Value)
        }
        Rvalue::PtrAdd { ptr, count } => {
            push_operand(out, ptr, OperandRole::Lhs);
            push_operand(out, count, OperandRole::Rhs);
        }
        Rvalue::Aggregate { operands, .. } => {
            for (i, o) in operands.iter().enumerate() {
                push_operand(out, o, OperandRole::Component(i as u32));
            }
        }
        Rvalue::ErrorUnion { value, .. } => push_operand(out, value, OperandRole::Value),
        Rvalue::Unary { operand, .. } => push_operand(out, operand, OperandRole::Value),
        Rvalue::Binary { lhs, rhs, .. } => {
            push_operand(out, lhs, OperandRole::Lhs);
            push_operand(out, rhs, OperandRole::Rhs);
        }
        Rvalue::Convert { operand, .. } => push_operand(out, operand, OperandRole::Value),
        Rvalue::Discriminant(p) | Rvalue::ErrorArm(p) => {
            push_place(out, p, PlaceAccess::InspectTag, OperandRole::Target)
        }
        Rvalue::Len(p) => push_place(out, p, PlaceAccess::InspectLen, OperandRole::Target),
        Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => {}
    }
}

impl InstructionKind {
    /// Operands and places in evaluation order: sources left to right, then
    /// the target. This order is normative for the kernel.
    pub fn accesses(&self) -> Vec<Access<'_>> {
        let mut out = Vec::new();
        match self {
            InstructionKind::Assign { dest, value } => {
                push_rvalue(&mut out, value);
                push_place(&mut out, dest, PlaceAccess::Init, OperandRole::Target);
            }
            InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                push_place(&mut out, place, PlaceAccess::Drop, OperandRole::Target)
            }
            InstructionKind::Replace { place, value, old } => {
                push_operand(&mut out, value, OperandRole::Value);
                push_place(
                    &mut out,
                    place,
                    PlaceAccess::ReplaceInstance,
                    OperandRole::Target,
                );
                out.push(Access {
                    place: Cow::Owned(Place::local(*old)),
                    access: PlaceAccess::Init,
                    role: OperandRole::ReplacedOld,
                });
            }
            InstructionKind::Swap { left, right } => {
                push_place(
                    &mut out,
                    left,
                    PlaceAccess::ReplaceInstance,
                    OperandRole::Lhs,
                );
                push_place(
                    &mut out,
                    right,
                    PlaceAccess::ReplaceInstance,
                    OperandRole::Rhs,
                );
            }
            InstructionKind::RegisterDefer { closure, .. } => {
                push_operand(&mut out, closure, OperandRole::DeferClosure)
            }
            InstructionKind::StorageLive(_)
            | InstructionKind::StorageDead(_)
            | InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit { .. }
            | InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit
            | InstructionKind::SerialEnter { .. }
            | InstructionKind::SerialExit { .. } => {}
        }
        out
    }

    pub fn effects(&self) -> EffectSet {
        let base = match self {
            InstructionKind::Assign { value, .. } => rvalue_effects(value),
            InstructionKind::Drop { .. }
            | InstructionKind::Abandon { .. }
            | InstructionKind::Replace { .. }
            | InstructionKind::Swap { .. } => EffectSet::EMPTY,
            InstructionKind::StorageLive(_) | InstructionKind::StorageDead(_) => {
                EffectSet::EMPTY.with(Effect::Storage)
            }
            InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit { .. }
            | InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit
            | InstructionKind::SerialEnter { .. }
            | InstructionKind::SerialExit { .. } => EffectSet::EMPTY.with(Effect::Scope),
            InstructionKind::RegisterDefer { .. } => EffectSet::EMPTY.with(Effect::Scope),
        };
        self.accesses()
            .iter()
            .fold(base, |set, a| set.union(a.access.effects()))
    }
}

/// Whether a unary operation can trap when applied to a value of type `kind`.
///
/// Checked integer negation traps on signed `MIN`; float negation, bitwise/logical
/// NOT, and wrapping negation never trap.
pub const fn unop_may_trap_on(op: UnOp, kind: &TyKind) -> bool {
    match op {
        UnOp::Neg => matches!(kind, TyKind::Int(_)),
        UnOp::Not | UnOp::WrappingNeg => false,
    }
}

/// Whether a binary operation can trap when applied to operands of type `kind`.
///
/// Checked integer `+ - * / % << >>` may trap (overflow, division by zero, or
/// shift amount outside `0..N`); IEEE float operations, explicit wrapping ops
/// (`+% -% *%`), bitwise ops, and comparisons never trap.
pub const fn binop_may_trap_on(op: BinOp, kind: &TyKind) -> bool {
    match op {
        BinOp::Add
        | BinOp::Sub
        | BinOp::Mul
        | BinOp::Div
        | BinOp::Rem
        | BinOp::Shl
        | BinOp::Shr => {
            matches!(kind, TyKind::Int(_))
        }
        BinOp::WrappingAdd
        | BinOp::WrappingSub
        | BinOp::WrappingMul
        | BinOp::BitAnd
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::Eq
        | BinOp::Ne
        | BinOp::Lt
        | BinOp::Le
        | BinOp::Gt
        | BinOp::Ge => false,
    }
}

fn rvalue_effects(rvalue: &Rvalue) -> EffectSet {
    let e = EffectSet::EMPTY;
    match rvalue {
        Rvalue::Binary { op, .. } if op.may_trap() => e.with(Effect::MayTrap),
        Rvalue::Unary { op: UnOp::Neg, .. } | Rvalue::Convert { .. } => e.with(Effect::MayTrap),
        Rvalue::SliceRef { start, end, .. } if start.is_some() || end.is_some() => {
            e.with(Effect::MayTrap)
        }
        Rvalue::Use(_)
        | Rvalue::Ref { .. }
        | Rvalue::Reserve { .. }
        | Rvalue::SliceRef { .. }
        | Rvalue::AddrOf { .. }
        | Rvalue::PtrCast { .. }
        | Rvalue::PtrAdd { .. }
        | Rvalue::UnsizeDyn { .. }
        | Rvalue::Aggregate { .. }
        | Rvalue::ErrorUnion { .. }
        | Rvalue::Unary { .. }
        | Rvalue::Binary { .. }
        | Rvalue::Discriminant(_)
        | Rvalue::ErrorArm(_)
        | Rvalue::Len(_)
        | Rvalue::FnRef(_)
        | Rvalue::ForeignFnRef(_)
        | Rvalue::StaticUtf(_) => e,
    }
}

impl Terminator {
    /// Accesses performed before control leaves the block, in order.
    pub fn accesses(&self) -> Vec<Access<'_>> {
        let mut out = Vec::new();
        match self {
            Terminator::Switch { discr, .. } => {
                push_operand(&mut out, discr, OperandRole::Discriminant)
            }
            Terminator::Return { value } => push_operand(&mut out, value, OperandRole::ReturnValue),
            Terminator::Assert { cond, .. } => push_operand(&mut out, cond, OperandRole::Condition),
            Terminator::Call { callee, args, .. } => {
                match callee {
                    Callee::Indirect(o) | Callee::DynSlot { object: o, .. } => {
                        push_operand(&mut out, o, OperandRole::Callee)
                    }
                    Callee::Closure { closure, mode } => push_place(
                        &mut out,
                        closure,
                        PlaceAccess::CallClosure(*mode),
                        OperandRole::Callee,
                    ),
                    Callee::Direct(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => {}
                }
                for (i, a) in args.iter().enumerate() {
                    push_operand(&mut out, a, OperandRole::Arg(i as u32));
                }
            }
            Terminator::Goto { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
        out
    }

    /// Accesses that happen on one outgoing edge only.
    pub fn edge_accesses(&self, edge: EdgeKind) -> Vec<Access<'_>> {
        match (self, edge) {
            (Terminator::Call { dest, .. }, EdgeKind::CallReturn) => {
                let mut out = Vec::new();
                push_place(&mut out, dest, PlaceAccess::Init, OperandRole::Target);
                out
            }
            (
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Return { .. }
                | Terminator::Call { .. }
                | Terminator::Assert { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_),
                _,
            ) => Vec::new(),
        }
    }

    pub fn effects(&self) -> EffectSet {
        let base = match self {
            Terminator::Call { callee, cancel, .. } => {
                let mut e = EffectSet::EMPTY.with(Effect::Call);
                if let Callee::Intrinsic(op) = callee {
                    e = e.with(Effect::Protocol);
                    if matches!(
                        op,
                        IntrinsicOp::YieldNow
                            | IntrinsicOp::TaskScopeWait
                            | IntrinsicOp::TaskScopeCancelWait
                            | IntrinsicOp::TaskWait
                            | IntrinsicOp::TaskCancel
                            | IntrinsicOp::SelectRace
                            | IntrinsicOp::TryJoin
                            | IntrinsicOp::AsyncBlocking
                            | IntrinsicOp::AsyncSleepUntil
                            | IntrinsicOp::AsyncWaitI32
                            | IntrinsicOp::AsyncWaitI64
                            | IntrinsicOp::AsyncWaitTaskScope
                            | IntrinsicOp::AsyncIoWait
                    ) {
                        e = e.with(Effect::Suspend);
                    }
                }
                if cancel.is_some() {
                    e = e.with(Effect::Suspend);
                }
                e
            }
            Terminator::Assert { .. } | Terminator::Trap(_) => {
                EffectSet::EMPTY.with(Effect::MayTrap)
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Unreachable => EffectSet::EMPTY,
        };
        let mut set = self
            .accesses()
            .iter()
            .fold(base, |s, a| s.union(a.access.effects()));
        for (kind, _) in self.edges() {
            for a in self.edge_accesses(kind) {
                set = set.union(a.access.effects());
            }
        }
        set
    }
}

// ---- constraints ---------------------------------------------------------

/// Structural defects. Every one is a SafeReject of the candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstraintError {
    Place(PlaceTyError),
    UnknownLocal(Local),
    UnknownBlock(BlockId),
    UnknownFunction(u32),
    TypeMismatch {
        expected: TyId,
        found: TyId,
    },
    /// A type the producer did not intern.
    MissingType,
    /// `Copy` of a non-Copy value, or `Move` of a non-value.
    OperandClass {
        place: Place,
        class: ValueClass,
    },
    NotDescribable(TyId),
    Aggregate {
        reason: &'static str,
    },
    Arity {
        expected: usize,
        found: usize,
    },
    Operator {
        reason: &'static str,
    },
    /// Moving or dropping storage that is not inline storage of an owned
    /// root (behind an indirection, inside an array element, or a capture
    /// the closure kind does not own).
    MoveFromBorrowed {
        place: Place,
    },
    /// Writing through a shared address or into a capture of an `Fn`.
    WriteThroughShared {
        place: Place,
    },
    /// Initializing storage whose previous value cannot be shown dead and
    /// carries a cleanup obligation; such storage must use `Replace`.
    OverwriteThroughIndirection {
        place: Place,
    },
    /// Moving a part out of a value with a user `SyncDrop`.
    PartialMoveOfDropValue {
        place: Place,
    },
    /// The operation is declared but its contract is not specified yet;
    /// rejected explicitly rather than ignored.
    Unspecified(&'static str),
}

impl From<PlaceTyError> for ConstraintError {
    fn from(e: PlaceTyError) -> Self {
        ConstraintError::Place(e)
    }
}

/// Context for constraint checks: one body and the module signatures.
#[derive(Clone, Copy)]
pub struct ConstraintCx<'a> {
    pub body: BodyCx<'a>,
    pub sigs: Sigs<'a>,
}

impl ConstraintCx<'_> {
    fn place_ty(&self, place: &Place) -> Result<TyId, ConstraintError> {
        Ok(type_place(place, &self.body)?.ty())
    }
    fn lookup(&self, kind: TyKind) -> Result<TyId, ConstraintError> {
        self.body
            .tys
            .lookup_erased(&kind)
            .ok_or(ConstraintError::MissingType)
    }
    fn expect(&self, expected: TyId, found: TyId) -> Result<(), ConstraintError> {
        if expected == found || self.body.tys.same_erased_region(expected, found) {
            Ok(())
        } else {
            Err(ConstraintError::TypeMismatch { expected, found })
        }
    }
}

pub fn operand_ty(operand: &Operand, cx: &ConstraintCx<'_>) -> Result<TyId, ConstraintError> {
    let env = &cx.body.body.param_env;
    match operand {
        Operand::Copy(p) => {
            let ty = cx.place_ty(p)?;
            match cx.body.tys.class(ty, env) {
                ValueClass::Copy => Ok(ty),
                class @ (ValueClass::Affine | ValueClass::NotValue) => {
                    Err(ConstraintError::OperandClass {
                        place: p.clone(),
                        class,
                    })
                }
            }
        }
        Operand::Move(p) => {
            let ty = cx.place_ty(p)?;
            match cx.body.tys.class(ty, env) {
                ValueClass::Copy | ValueClass::Affine => Ok(ty),
                class @ ValueClass::NotValue => Err(ConstraintError::OperandClass {
                    place: p.clone(),
                    class,
                }),
            }
        }
        Operand::Const(c) => cx.lookup(match c {
            ConstValue::Unit => TyKind::Unit,
            ConstValue::Bool(_) => TyKind::Bool,
            ConstValue::Int { ty, .. } => TyKind::Int(*ty),
            ConstValue::Float { ty, .. } => TyKind::Float(*ty),
        }),
        Operand::Pooled(_) => Err(ConstraintError::Unspecified("pooled constants")),
    }
}

/// The single typing rule of every rvalue.
pub fn rvalue_ty(rvalue: &Rvalue, cx: &ConstraintCx<'_>) -> Result<TyId, ConstraintError> {
    let tys = cx.body.tys;
    match rvalue {
        Rvalue::Use(o) => operand_ty(o, cx),
        Rvalue::Ref {
            region,
            mutability,
            place,
        } => {
            let pointee = cx.place_ty(place)?;
            cx.lookup(TyKind::Ref {
                region: *region,
                mutability: *mutability,
                pointee,
            })
        }
        Rvalue::Reserve { region, place } => {
            let pointee = cx.place_ty(place)?;
            cx.lookup(TyKind::Ref {
                region: *region,
                mutability: Mutability::Shared,
                pointee,
            })
        }
        Rvalue::SliceRef {
            region,
            mutability,
            place,
            start,
            end,
        } => {
            for bound in [start.as_ref(), end.as_ref()].into_iter().flatten() {
                let bty = operand_ty(bound, cx)?;
                if !matches!(tys.kind(bty), TyKind::Int(_)) {
                    return Err(ConstraintError::Operator {
                        reason: "slice bound must be an integer",
                    });
                }
            }
            let base_ty = cx.place_ty(place)?;
            let element =
                if let TyKind::Array { element, .. } | TyKind::Slice(element) = tys.kind(base_ty) {
                    *element
                } else {
                    return Err(ConstraintError::Operator {
                        reason: "slice of a non-sequence",
                    });
                };
            let slice_ty = cx.lookup(TyKind::Slice(element))?;
            cx.lookup(TyKind::Ref {
                region: *region,
                mutability: *mutability,
                pointee: slice_ty,
            })
        }
        Rvalue::AddrOf { write, place } => {
            let pointee = cx.place_ty(place)?;
            cx.lookup(TyKind::RawPtr {
                write: *write,
                pointee,
            })
        }
        Rvalue::PtrCast { operand, to } => {
            let from = operand_ty(operand, cx)?;
            if ptr_cast_requires_unsafe(tys, from, *to).is_some() {
                Ok(*to)
            } else {
                Err(ConstraintError::Operator {
                    reason: "invalid raw pointer conversion",
                })
            }
        }
        Rvalue::PtrAdd { ptr, count } => {
            let p_ty = operand_ty(ptr, cx)?;
            let c_ty = operand_ty(count, cx)?;
            if !matches!(tys.get(c_ty), Some(TyKind::Int(IntTy::Usize))) {
                return Err(ConstraintError::Operator {
                    reason: "pointer offset count must be `usize`",
                });
            }
            let Some(TyKind::RawPtr { pointee, .. }) = tys.get(p_ty) else {
                return Err(ConstraintError::Operator {
                    reason: "pointer offset requires a raw pointer",
                });
            };
            if matches!(
                tys.get(*pointee),
                Some(
                    TyKind::Slice(_)
                        | TyKind::Dyn { .. }
                        | TyKind::Opaque(super::ty::OpaqueTy::CVoid)
                )
            ) {
                return Err(ConstraintError::Operator {
                    reason: "pointer offset requires a sized pointee type",
                });
            }
            Ok(p_ty)
        }
        Rvalue::UnsizeDyn { operand, to } => {
            let from = operand_ty(operand, cx)?;
            if unsize_dyn_target(tys, from, *to).is_some() {
                Ok(*to)
            } else {
                Err(ConstraintError::Operator {
                    reason: "invalid dyn unsizing coercion",
                })
            }
        }
        Rvalue::Aggregate { kind, operands } => aggregate_ty(kind, operands, cx),
        Rvalue::ErrorUnion { ok, value, ty } => {
            let found = operand_ty(value, cx)?;
            let Some(TyKind::ErrorUnion { ok: o, err }) = tys.get(*ty) else {
                return Err(ConstraintError::Aggregate {
                    reason: "error union type expected",
                });
            };
            cx.expect(if *ok { *o } else { *err }, found)?;
            Ok(*ty)
        }
        Rvalue::Unary { op, operand } => {
            let ty = operand_ty(operand, cx)?;
            let ok = match (op, tys.kind(ty)) {
                (UnOp::Not, TyKind::Bool | TyKind::Int(_)) => true,
                (UnOp::Neg, TyKind::Int(i)) => i.signed(),
                (UnOp::Neg, TyKind::Float(_)) => true,
                (UnOp::WrappingNeg, TyKind::Int(i)) => i.signed(),
                _ => false,
            };
            if ok {
                Ok(ty)
            } else {
                Err(ConstraintError::Operator {
                    reason: "unary operand type",
                })
            }
        }
        Rvalue::Binary { op, lhs, rhs } => {
            let l = operand_ty(lhs, cx)?;
            let r = operand_ty(rhs, cx)?;
            cx.expect(l, r)?;
            let kind = tys.kind(l);
            let ok = match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                    matches!(kind, TyKind::Int(_) | TyKind::Float(_))
                }
                BinOp::WrappingAdd
                | BinOp::WrappingSub
                | BinOp::WrappingMul
                | BinOp::Shl
                | BinOp::Shr => matches!(kind, TyKind::Int(_)),
                BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                    matches!(kind, TyKind::Int(_) | TyKind::Bool)
                }
                BinOp::Eq | BinOp::Ne => {
                    matches!(
                        kind,
                        TyKind::Int(_)
                            | TyKind::Float(_)
                            | TyKind::Bool
                            | TyKind::Unit
                            | TyKind::ScopePtr { .. }
                            | TyKind::RawPtr { .. }
                            | TyKind::Opaque(
                                super::ty::OpaqueTy::ForeignHandle
                                    | super::ty::OpaqueTy::PoolKey { .. }
                            )
                    )
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    matches!(kind, TyKind::Int(_) | TyKind::Float(_))
                }
            };
            if !ok {
                return Err(ConstraintError::Operator {
                    reason: "binary operand type",
                });
            }
            if op.is_comparison() {
                cx.lookup(TyKind::Bool)
            } else {
                Ok(l)
            }
        }
        Rvalue::Convert { operand, to } => {
            let from = operand_ty(operand, cx)?;
            let numeric = |t: TyId| matches!(tys.get(t), Some(TyKind::Int(_) | TyKind::Float(_)));
            if numeric(from) && numeric(*to) {
                Ok(*to)
            } else {
                Err(ConstraintError::Operator {
                    reason: "conversion between non-numeric types",
                })
            }
        }
        Rvalue::Discriminant(p) => {
            let ty = cx.place_ty(p)?;
            if tys.adt_kind(ty) == Some(AdtKind::Enum) {
                cx.lookup(TyKind::Int(IntTy::I32))
            } else {
                Err(ConstraintError::Operator {
                    reason: "discriminant of a non-enum",
                })
            }
        }
        Rvalue::ErrorArm(p) => {
            if let TyKind::ErrorUnion { .. } = tys.kind(cx.place_ty(p)?) {
                cx.lookup(TyKind::Bool)
            } else {
                Err(ConstraintError::Operator {
                    reason: "error arm of a non-error-union",
                })
            }
        }
        Rvalue::Len(p) => {
            if let TyKind::Array { .. } | TyKind::Slice(_) = tys.kind(cx.place_ty(p)?) {
                cx.lookup(TyKind::Int(IntTy::Usize))
            } else {
                Err(ConstraintError::Operator {
                    reason: "length of a non-sequence",
                })
            }
        }
        Rvalue::FnRef(f) => {
            let sig = callable(cx, f.0)?;
            if sig.type_params != 0 {
                return Err(ConstraintError::Unspecified("generic function values"));
            }
            cx.lookup(TyKind::FnPtr {
                params: sig.params.clone(),
                result: sig.result,
            })
        }
        Rvalue::ForeignFnRef(id) => {
            let decl = cx
                .sigs
                .foreigns
                .get(id.index())
                .ok_or(ConstraintError::Operator {
                    reason: "unknown foreign function",
                })?;
            cx.lookup(TyKind::Opaque(super::ty::OpaqueTy::ForeignCallback {
                params: decl.params.clone(),
                result: decl.result,
            }))
        }
        Rvalue::StaticUtf(id) => {
            if id.index() >= cx.sigs.static_count {
                return Err(ConstraintError::Operator {
                    reason: "unknown static byte literal",
                });
            }
            let u8_ty = cx.lookup(TyKind::Int(IntTy::U8))?;
            let slice_u8 = cx.lookup(TyKind::Slice(u8_ty))?;
            cx.lookup(TyKind::Ref {
                region: super::ty::Region::Static,
                mutability: Mutability::Shared,
                pointee: slice_u8,
            })
        }
    }
}

fn aggregate_ty(
    kind: &AggregateKind,
    operands: &[Operand],
    cx: &ConstraintCx<'_>,
) -> Result<TyId, ConstraintError> {
    let tys = cx.body.tys;
    let found: Vec<TyId> = operands
        .iter()
        .map(|o| operand_ty(o, cx))
        .collect::<Result<_, _>>()?;
    match kind {
        AggregateKind::Tuple => cx.lookup(TyKind::Tuple(found)),
        AggregateKind::Array { element } => {
            for t in &found {
                cx.expect(*element, *t)?;
            }
            let length = u32::try_from(found.len()).map_err(|_| ConstraintError::Aggregate {
                reason: "array too long",
            })?;
            cx.lookup(TyKind::Array {
                element: *element,
                length,
            })
        }
        AggregateKind::Adt { adt, variant, args } => {
            let def = tys.get_adt(*adt).ok_or(ConstraintError::Aggregate {
                reason: "unknown declaration",
            })?;
            let v = def.variant(*variant).ok_or(ConstraintError::Aggregate {
                reason: "unknown variant",
            })?;
            if v.fields.len() != found.len() {
                return Err(ConstraintError::Arity {
                    expected: v.fields.len(),
                    found: found.len(),
                });
            }
            for (i, t) in found.iter().enumerate() {
                let declared = tys
                    .field_ty(*adt, *variant, FieldIdx::from_index(i), *args)
                    .ok_or(ConstraintError::MissingType)?;
                cx.expect(declared, *t)?;
            }
            cx.lookup(TyKind::Adt {
                adt: *adt,
                args: *args,
            })
        }
        AggregateKind::Closure { def, args } => {
            let closure = tys.closure(*def).ok_or(ConstraintError::Aggregate {
                reason: "unknown closure",
            })?;
            if closure.captures.len() != found.len() {
                return Err(ConstraintError::Arity {
                    expected: closure.captures.len(),
                    found: found.len(),
                });
            }
            for (c, t) in closure.captures.iter().zip(&found) {
                let declared = tys
                    .subst_lookup(*c, *args)
                    .ok_or(ConstraintError::MissingType)?;
                cx.expect(declared, *t)?;
            }
            cx.lookup(TyKind::Closure {
                def: *def,
                args: *args,
            })
        }
    }
}

/// Field reference of an Enum/Record aggregate component, for consumers
/// that need the declaration identity of an aggregate operand.
pub fn aggregate_field(kind: &AggregateKind, component: u32) -> Option<FieldRef> {
    match kind {
        AggregateKind::Adt { adt, variant, args } => Some(FieldRef {
            adt: *adt,
            variant: *variant,
            field: FieldIdx(component),
            args: *args,
        }),
        AggregateKind::Tuple | AggregateKind::Array { .. } | AggregateKind::Closure { .. } => None,
    }
}

/// Access permission determined by types alone: what a place may be used
/// for given the indirections it goes through and the closure kind that
/// owns its captures. Exhaustive over [`PlaceAccess`].
pub fn check_access(access: &Access<'_>, cx: &ConstraintCx<'_>) -> Result<(), ConstraintError> {
    use super::place::{DerefBase, PlaceRoot, Projection};
    use super::ty::ClosureKind;
    let place: &Place = &access.place;
    let typing = type_place(place, &cx.body)?;
    let tys = cx.body.tys;
    let env = &cx.body.body.param_env;
    let capture_kind = match place.root {
        PlaceRoot::Capture(_) => {
            let def = cx.body.body.closure.ok_or(ConstraintError::Unspecified(
                "capture outside a closure body",
            ))?;
            Some(
                tys.closure(def)
                    .ok_or(ConstraintError::Aggregate {
                        reason: "unknown closure",
                    })?
                    .kind,
            )
        }
        PlaceRoot::Local(_) => None,
    };
    let indirect = place.projections.iter().any(|p| match p {
        Projection::Deref
        | Projection::CompactDeref(_)
        | Projection::Index(_)
        | Projection::ConstIndex(_) => true,
        Projection::Field(_) | Projection::TupleField(_) | Projection::ErrorArm(_) => false,
    });
    let last_scope_ptr = typing
        .derefs
        .iter()
        .rposition(|d| matches!(d, DerefBase::ScopePtr(_)));
    let through_shared = match last_scope_ptr {
        Some(pos) => typing.derefs[pos + 1..]
            .iter()
            .any(|d| matches!(d, DerefBase::SharedRef | DerefBase::RawRead)),
        None => {
            typing.derefs.contains(&DerefBase::SharedRef)
                || typing.derefs.contains(&DerefBase::RawRead)
                || capture_kind == Some(ClosureKind::Fn)
        }
    };
    let owned_root = matches!(
        capture_kind,
        None | Some(ClosureKind::FnOnce) | Some(ClosureKind::FnMut)
    );
    let moving = |cx_place: &Place| -> Result<(), ConstraintError> {
        if indirect || !owned_root {
            return Err(ConstraintError::MoveFromBorrowed {
                place: cx_place.clone(),
            });
        }
        // Every strict prefix is inline storage; none may have a user drop.
        for len in 0..place.projections.len() {
            if let TyKind::Adt { adt, .. } = tys.kind(typing.ty_at(len))
                && tys.adt(*adt).user_drop
            {
                return Err(ConstraintError::PartialMoveOfDropValue {
                    place: cx_place.clone(),
                });
            }
        }
        Ok(())
    };
    let writing = |cx_place: &Place| -> Result<(), ConstraintError> {
        if through_shared {
            Err(ConstraintError::WriteThroughShared {
                place: cx_place.clone(),
            })
        } else {
            Ok(())
        }
    };
    match access.access {
        PlaceAccess::Copy
        | PlaceAccess::InspectTag
        | PlaceAccess::InspectLen
        | PlaceAccess::Borrow(Mutability::Shared)
        | PlaceAccess::AddrOf { write: false }
        | PlaceAccess::CallClosure(ClosureCallMode::Shared) => Ok(()),
        PlaceAccess::Move | PlaceAccess::Drop | PlaceAccess::CallClosure(ClosureCallMode::Once) => {
            moving(place)
        }
        PlaceAccess::Borrow(Mutability::Exclusive)
        | PlaceAccess::AddrOf { write: true }
        | PlaceAccess::CallClosure(ClosureCallMode::Mut)
        | PlaceAccess::ReplaceInstance => writing(place),
        PlaceAccess::Init => {
            writing(place)?;
            if (indirect || !owned_root) && tys.needs_cleanup(typing.ty(), env) {
                return Err(ConstraintError::OverwriteThroughIndirection {
                    place: place.clone(),
                });
            }
            Ok(())
        }
    }
}

/// Checks whether a `PtrCast` from `from` to `to` is legal, and returns
/// `Some(requires_unsafe)` (`Some(false)` for safe casts, `Some(true)` for
/// unsafe casts, `None` for illegal casts) per `zil_scope.md §4.4`.
pub fn ptr_cast_requires_unsafe(tys: &super::ty::TyTable, from: TyId, to: TyId) -> Option<bool> {
    let (Some(fk), Some(tk)) = (tys.get(from), tys.get(to)) else {
        return None;
    };
    let is_cvoid = |t: TyId| matches!(tys.get(t), Some(TyKind::Opaque(super::ty::OpaqueTy::CVoid)));
    match (fk, tk) {
        // `p.addr()` -> `usize` is safe.
        (TyKind::RawPtr { .. }, TyKind::Int(IntTy::Usize)) => Some(false),
        // `T^` -> `T^&`, `T~` -> `T~&` or `T^&` (same pointee, or to `c_void` ptr) are safe.
        (
            TyKind::Ref {
                mutability,
                pointee: fp,
                ..
            },
            TyKind::RawPtr {
                write: tw,
                pointee: tp,
            },
        ) => {
            let mut_ok = !*tw || *mutability == Mutability::Exclusive;
            let pt_ok = tys.same_erased_region(*fp, *tp) || is_cvoid(*tp);
            if mut_ok && pt_ok { Some(false) } else { None }
        }
        // `RawPtr` -> `RawPtr`:
        (
            TyKind::RawPtr {
                write: fw,
                pointee: fp,
            },
            TyKind::RawPtr {
                write: tw,
                pointee: tp,
            },
        ) => {
            let same_pt = tys.same_erased_region(*fp, *tp);
            if same_pt {
                // `T~&` -> `T^&` and identity are safe; `T^&` -> `T~&` requires unsafe.
                Some(!*fw && *tw)
            } else if is_cvoid(*tp) {
                // Typing erasure to `c_void^&`/`c_void~&`: safe unless gaining write permission.
                Some(!*fw && *tw)
            } else if is_cvoid(*fp) {
                // Re-typing from `c_void` pointer is always unsafe.
                Some(true)
            } else {
                // Other raw pointer pointee casts (e.g. `T^&` -> `U^&`) are unsafe.
                Some(true)
            }
        }
        _ => None,
    }
}

/// Validates a concrete-to-`dyn` unsizing coercion (`T@p -> dyn Trait@p`,
/// `T^ -> dyn Trait^`, `T~ -> dyn Trait~`, `T~ -> dyn Trait^`) and returns
/// `Some((dyn_id, concrete_pointee))` when well-typed.
pub fn unsize_dyn_target(
    tys: &super::ty::TyTable,
    from: TyId,
    to: TyId,
) -> Option<(super::ids::DynId, TyId)> {
    let (Some(fk), Some(tk)) = (tys.get(from), tys.get(to)) else {
        return None;
    };
    let is_concrete_sized = |p: TyId| {
        !matches!(
            tys.get(p),
            None | Some(
                TyKind::Dyn { .. } | TyKind::Slice(_) | TyKind::Opaque(super::ty::OpaqueTy::CVoid)
            )
        )
    };
    match (fk, tk) {
        (
            TyKind::ScopePtr {
                region: fr,
                addr: fa,
                pointee: fp,
            },
            TyKind::ScopePtr {
                region: tr,
                addr: ta,
                pointee: tp,
            },
        ) if fa == ta && fr == tr && is_concrete_sized(*fp) => {
            if let Some(TyKind::Dyn { def, .. }) = tys.get(*tp) {
                Some((*def, *fp))
            } else {
                None
            }
        }
        (
            TyKind::Ref {
                mutability: fm,
                pointee: fp,
                ..
            },
            TyKind::Ref {
                mutability: tm,
                pointee: tp,
                ..
            },
        ) if (*tm == Mutability::Shared || *fm == Mutability::Exclusive)
            && is_concrete_sized(*fp) =>
        {
            if let Some(TyKind::Dyn { def, .. }) = tys.get(*tp) {
                Some((*def, *fp))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn check_instruction(
    kind: &InstructionKind,
    cx: &ConstraintCx<'_>,
) -> Result<(), ConstraintError> {
    for access in kind.accesses() {
        check_access(&access, cx)?;
    }
    let local = |l: Local| {
        cx.body
            .body
            .locals
            .get(l.index())
            .map(|d| d.ty)
            .ok_or(ConstraintError::UnknownLocal(l))
    };
    match kind {
        InstructionKind::Assign { dest, value } => {
            let ty = rvalue_ty(value, cx)?;
            cx.expect(cx.place_ty(dest)?, ty)
        }
        InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
            let ty = cx.place_ty(place)?;
            match cx.body.tys.class(ty, &cx.body.body.param_env) {
                ValueClass::Copy | ValueClass::Affine => Ok(()),
                class @ ValueClass::NotValue => Err(ConstraintError::OperandClass {
                    place: place.clone(),
                    class,
                }),
            }
        }
        InstructionKind::Replace { place, value, old } => {
            let ty = cx.place_ty(place)?;
            cx.expect(ty, operand_ty(value, cx)?)?;
            cx.expect(ty, local(*old)?)
        }
        InstructionKind::Swap { left, right } => {
            let lty = cx.place_ty(left)?;
            let rty = cx.place_ty(right)?;
            cx.expect(lty, rty)
        }
        InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) => local(*l).map(|_| ()),
        InstructionKind::ScopeEnter(_)
        | InstructionKind::ScopeExit { .. }
        | InstructionKind::UnsafeEnter
        | InstructionKind::UnsafeExit
        | InstructionKind::SyncEnter
        | InstructionKind::SyncExit => Ok(()),
        InstructionKind::SerialEnter { exec, scope } => {
            let exec_ty = local(*exec)?;
            if !matches!(
                cx.body.tys.get(exec_ty),
                Some(TyKind::Opaque(super::ty::OpaqueTy::SerialExec))
            ) {
                return Err(ConstraintError::Operator {
                    reason: "SerialEnter exec local must have type SerialExec",
                });
            }
            let scope_ty = local(*scope)?;
            let is_scope_owner = |ty: TyId| -> bool {
                match cx.body.tys.get(ty) {
                    Some(TyKind::Opaque(super::ty::OpaqueTy::ScopeArena { .. })) => true,
                    Some(TyKind::Adt { adt, .. }) => cx
                        .body
                        .tys
                        .get_adt(*adt)
                        .is_some_and(|def| def.scope_addr.is_some()),
                    Some(TyKind::ScopePtr { .. }) => true,
                    _ => false,
                }
            };
            let ok_scope = is_scope_owner(scope_ty)
                || matches!(
                    cx.body.tys.get(scope_ty),
                    Some(TyKind::Ref { pointee, .. }) if is_scope_owner(*pointee)
                );
            if !ok_scope {
                return Err(ConstraintError::Operator {
                    reason: "SerialEnter scope local must own or reference a scope domain",
                });
            }
            Ok(())
        }
        InstructionKind::SerialExit { exec } => {
            let exec_ty = local(*exec)?;
            if !matches!(
                cx.body.tys.get(exec_ty),
                Some(TyKind::Opaque(super::ty::OpaqueTy::SerialExec))
            ) {
                return Err(ConstraintError::Operator {
                    reason: "SerialExit exec local must have type SerialExec",
                });
            }
            Ok(())
        }
        InstructionKind::RegisterDefer { closure, .. } => {
            let ty = operand_ty(closure, cx)?;
            if let TyKind::Closure { .. } = cx.body.tys.kind(ty) {
                Ok(())
            } else {
                Err(ConstraintError::Operator {
                    reason: "defer of a non-closure",
                })
            }
        }
    }
}

pub fn check_terminator(term: &Terminator, cx: &ConstraintCx<'_>) -> Result<(), ConstraintError> {
    let blocks = cx.body.body.blocks.len();
    for (kind, target) in term.edges() {
        if target.index() >= blocks {
            return Err(ConstraintError::UnknownBlock(target));
        }
        for access in term.edge_accesses(kind) {
            check_access(&access, cx)?;
        }
    }
    for access in term.accesses() {
        check_access(&access, cx)?;
    }
    let tys = cx.body.tys;
    match term {
        Terminator::Goto { .. } | Terminator::Unreachable | Terminator::Trap(_) => Ok(()),
        Terminator::Switch { discr, .. } => {
            if let TyKind::Bool | TyKind::Int(_) = tys.kind(operand_ty(discr, cx)?) {
                Ok(())
            } else {
                Err(ConstraintError::Operator {
                    reason: "switch on a non-integer",
                })
            }
        }
        Terminator::Return { value } => cx.expect(cx.body.body.result, operand_ty(value, cx)?),
        Terminator::Assert { cond, .. } => {
            cx.expect(cx.lookup(TyKind::Bool)?, operand_ty(cond, cx)?)
        }
        Terminator::Call {
            callee, args, dest, ..
        } => {
            let found: Vec<TyId> = args
                .iter()
                .map(|a| operand_ty(a, cx))
                .collect::<Result<_, _>>()?;
            let dest_ty = cx.place_ty(dest)?;
            let (params, result) = callee_sig(callee, &found, dest_ty, cx)?;
            if params.len() != found.len() {
                return Err(ConstraintError::Arity {
                    expected: params.len(),
                    found: found.len(),
                });
            }
            for (p, f) in params.iter().zip(&found) {
                cx.expect(*p, *f)?;
            }
            cx.expect(dest_ty, result)
        }
    }
}

/// A function that ordinary code may call or name: not a cleanup entry.
fn callable<'a>(cx: &ConstraintCx<'a>, f: u32) -> Result<&'a FnSig, ConstraintError> {
    let sig = cx
        .sigs
        .functions
        .get(f as usize)
        .ok_or(ConstraintError::UnknownFunction(f))?;
    match sig.role {
        FnRole::Normal | FnRole::LinearMethod(_) => Ok(sig),
        FnRole::Drop(_) => Err(ConstraintError::Operator {
            reason: "a cleanup entry is neither called nor named",
        }),
        FnRole::Abandon(_) => Err(ConstraintError::Operator {
            reason: "a linear abandon entry is neither called nor named",
        }),
        FnRole::DynSlotImpl { .. } => Err(ConstraintError::Operator {
            reason: "a dyn slot implementation entry is neither called nor named directly",
        }),
    }
}

/// C ABI value types of foreign parameters (`_zil_design.md` §12.4, `zil_scope.md` §4.4).
fn c_abi_value(tys: &super::ty::TyTable, ty: TyId) -> bool {
    match tys.get(ty) {
        Some(TyKind::Int(_) | TyKind::Float(_)) => true,
        Some(TyKind::RawPtr { pointee, .. }) => {
            matches!(
                tys.get(*pointee),
                Some(TyKind::Opaque(super::ty::OpaqueTy::CVoid))
            ) || c_abi_pointee(tys, *pointee)
        }
        Some(TyKind::Adt { adt, args }) if tys.is_option_adt(*adt) => tys
            .get_args(*args)
            .and_then(|a| a.tys.first().copied())
            .is_some_and(|inner| {
                matches!(tys.get(inner), Some(TyKind::RawPtr { .. })) && c_abi_value(tys, inner)
            }),
        Some(TyKind::Opaque(o)) => matches!(
            o,
            super::ty::OpaqueTy::ForeignHandle | super::ty::OpaqueTy::ForeignCallback { .. }
        ),
        Some(_) | None => false,
    }
}

/// Pointee types allowed behind a `noescape` C pointer parameter.
fn c_abi_pointee(tys: &super::ty::TyTable, ty: TyId) -> bool {
    let mut seen = Vec::new();
    c_abi_pointee_inner(tys, ty, &mut seen)
}

fn c_abi_pointee_inner(tys: &super::ty::TyTable, ty: TyId, seen: &mut Vec<super::AdtId>) -> bool {
    if c_abi_value(tys, ty) {
        return true;
    }
    match tys.get(ty) {
        Some(TyKind::Array { element, .. }) => c_abi_pointee_inner(tys, *element, seen),
        Some(TyKind::Adt { adt, args }) => {
            if seen.contains(adt) {
                return false;
            }
            let Some(def) = tys.get_adt(*adt) else {
                return false;
            };
            if def.kind != super::ty::AdtKind::Record
                || def.user_drop
                || def.type_params != 0
                || def.region_params != 0
                || def.variants.len() != 1
            {
                return false;
            }
            seen.push(*adt);
            let ok = def.variants[0].fields.iter().all(|f| {
                let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                c_abi_pointee_inner(tys, fty, seen)
            });
            seen.pop();
            ok
        }
        Some(_) | None => false,
    }
}

fn callee_sig(
    callee: &Callee,
    found: &[TyId],
    dest_ty: TyId,
    cx: &ConstraintCx<'_>,
) -> Result<(Vec<TyId>, TyId), ConstraintError> {
    let tys = cx.body.tys;
    match callee {
        Callee::Direct(f) => {
            let sig = callable(cx, f.0)?;
            if sig.type_params != 0 {
                return Err(ConstraintError::Unspecified("generic call instantiation"));
            }
            Ok((sig.params.clone(), sig.result))
        }
        Callee::Indirect(o) => {
            let (TyKind::FnPtr { params, result }
            | TyKind::Opaque(crate::body::OpaqueTy::ForeignCallback { params, result })) =
                tys.kind(operand_ty(o, cx)?)
            else {
                return Err(ConstraintError::Operator {
                    reason: "indirect call of a non-function",
                });
            };
            Ok((params.clone(), *result))
        }
        Callee::Closure { closure, mode } => {
            let ty = cx.place_ty(closure)?;
            let TyKind::Closure { def, args } = tys.kind(ty) else {
                return Err(ConstraintError::Operator {
                    reason: "closure call of a non-closure",
                });
            };
            let c = tys.closure(*def).ok_or(ConstraintError::Aggregate {
                reason: "unknown closure",
            })?;
            let allowed = match (c.kind, mode) {
                (super::ty::ClosureKind::Fn, _) => true,
                (super::ty::ClosureKind::FnMut, ClosureCallMode::Mut | ClosureCallMode::Once) => {
                    true
                }
                (super::ty::ClosureKind::FnOnce, ClosureCallMode::Once) => true,
                (super::ty::ClosureKind::FnMut, ClosureCallMode::Shared)
                | (
                    super::ty::ClosureKind::FnOnce,
                    ClosureCallMode::Shared | ClosureCallMode::Mut,
                ) => false,
            };
            if !allowed {
                return Err(ConstraintError::Operator {
                    reason: "closure call mode exceeds closure kind",
                });
            }
            let params = c
                .params
                .iter()
                .map(|p| {
                    tys.subst_lookup(*p, *args)
                        .ok_or(ConstraintError::MissingType)
                })
                .collect::<Result<_, _>>()?;
            let result = tys
                .subst_lookup(c.result, *args)
                .ok_or(ConstraintError::MissingType)?;
            Ok((params, result))
        }
        Callee::DynSlot { object, slot } => {
            let obj_ty = operand_ty(object, cx)?;
            let (dyn_id, obj_mut) = match tys.get(obj_ty).ok_or(ConstraintError::MissingType)? {
                TyKind::Ref {
                    mutability,
                    pointee,
                    ..
                } => {
                    if let TyKind::Dyn { def: d, .. } | TyKind::BoxDyn { def: d, .. } =
                        *tys.get(*pointee).ok_or(ConstraintError::MissingType)?
                    {
                        (d, Some(*mutability))
                    } else {
                        return Err(ConstraintError::Operator {
                            reason: "dynamic slot receiver must be a dyn or Box<dyn> reference",
                        });
                    }
                }
                TyKind::BoxDyn { def: d, .. } => (*d, None),
                TyKind::Unit
                | TyKind::Bool
                | TyKind::Never
                | TyKind::Int(_)
                | TyKind::Float(_)
                | TyKind::Adt { .. }
                | TyKind::Tuple(_)
                | TyKind::Array { .. }
                | TyKind::Slice(_)
                | TyKind::ScopePtr { .. }
                | TyKind::RawPtr { .. }
                | TyKind::ErrorUnion { .. }
                | TyKind::FnPtr { .. }
                | TyKind::Closure { .. }
                | TyKind::Dyn { .. }
                | TyKind::Param(_)
                | TyKind::Opaque(_) => {
                    return Err(ConstraintError::Operator {
                        reason: "dynamic slot receiver must be a dyn or Box<dyn> value",
                    });
                }
            };
            let def = tys.get_dyn(dyn_id).ok_or(ConstraintError::MissingType)?;
            let sig = def
                .slots
                .get(*slot as usize)
                .ok_or(ConstraintError::Operator {
                    reason: "dynamic interface slot out of range",
                })?;
            let mut_ok = matches!(
                (sig.receiver, obj_mut),
                (Some(Mutability::Exclusive), Some(Mutability::Exclusive))
                    | (
                        Some(Mutability::Shared),
                        Some(Mutability::Shared | Mutability::Exclusive)
                    )
                    | (None, None)
            );
            if !mut_ok {
                return Err(ConstraintError::Operator {
                    reason: "dynamic slot receiver mutability mismatch",
                });
            }
            Ok((sig.params.clone(), sig.result))
        }
        Callee::Foreign(id) => {
            let decl = cx
                .sigs
                .foreigns
                .get(id.index())
                .ok_or(ConstraintError::Operator {
                    reason: "unknown foreign function",
                })?;
            let result_ok =
                matches!(tys.get(decl.result), Some(TyKind::Unit)) || c_abi_value(tys, decl.result);
            let params_ok = decl.params.iter().enumerate().all(|(i, p)| {
                if c_abi_value(tys, *p) {
                    true
                } else if decl.noescape_params.contains(&(i as u32)) {
                    matches!(tys.get(*p), Some(TyKind::Ref { pointee, .. }) if c_abi_pointee(tys, *pointee))
                } else {
                    false
                }
            });
            if !result_ok || !params_ok {
                return Err(ConstraintError::Operator {
                    reason: "foreign signature outside the C value ABI",
                });
            }
            Ok((decl.params.clone(), decl.result))
        }
        Callee::Intrinsic(op) => intrinsic_sig(*op, found, dest_ty, cx),
    }
}

/// Signature of an intrinsic, instantiated from its descriptor argument or
/// its destination. Intrinsics whose protocol is not specified yet are
/// rejected (`spec/semantic-kernel.md` §5: P3 protocols).
fn intrinsic_sig(
    op: IntrinsicOp,
    found: &[TyId],
    dest_ty: TyId,
    cx: &ConstraintCx<'_>,
) -> Result<(Vec<TyId>, TyId), ConstraintError> {
    use super::ty::OpaqueTy;
    let tys = cx.body.tys;
    let bad = |reason| ConstraintError::Operator { reason };
    let i64_ty = || cx.lookup(TyKind::Int(IntTy::I64));
    let bool_ty = || cx.lookup(TyKind::Bool);
    match op {
        IntrinsicOp::BoxDynCreate => {
            let [val_ty] = found else {
                return Err(bad("box_new takes one argument"));
            };
            let Some(TyKind::ErrorUnion { ok, err }) = tys.get(dest_ty) else {
                return Err(bad("box_new requires an error union destination"));
            };
            let Some(TyKind::BoxDyn {
                regions, context, ..
            }) = tys.get(*ok)
            else {
                return Err(bad("box_new ok arm must be Box<dyn Trait>"));
            };
            match context {
                None => {
                    if tys.holds_address(*val_ty) || tys.may_store_address(*val_ty) {
                        return Err(bad(
                            "box_new cannot erase an address-holding value without a Context bound",
                        ));
                    }
                    if regions
                        .iter()
                        .any(|r| matches!(r, super::ty::Region::Param(_)))
                    {
                        return Err(bad(
                            "box_new cannot erase a trait lifetime parameter without a Context bound",
                        ));
                    }
                }
                Some(ctx_ty) => {
                    let val_regions = tys.regions_in(*val_ty);
                    let ctx_regions = tys.regions_in(*ctx_ty);
                    if val_regions.iter().any(|r| !ctx_regions.contains(r)) {
                        return Err(bad(
                            "box_new provider region escapes Box<dyn Trait> Context bound",
                        ));
                    }
                    if regions.iter().any(|r| {
                        matches!(r, super::ty::Region::Param(idx) if !ctx_regions.contains(idx))
                    }) {
                        return Err(bad(
                            "box_new trait region escapes Box<dyn Trait> Context bound",
                        ));
                    }
                    if (tys.holds_address(*val_ty) || tys.may_store_address(*val_ty))
                        && !tys.holds_address(*ctx_ty)
                        && !tys.may_store_address(*ctx_ty)
                    {
                        return Err(bad(
                            "box_new borrowed provider requires address-bearing Context bound",
                        ));
                    }
                    if tys.may_store_address(*val_ty) && !tys.may_store_address(*ctx_ty) {
                        return Err(bad(
                            "box_new writable-address provider requires writable-address Context bound",
                        ));
                    }
                    if tys.holds_exclusive_ref(*val_ty) && !tys.holds_exclusive_ref(*ctx_ty) {
                        return Err(bad(
                            "box_new exclusive-ref provider requires exclusive-ref Context bound",
                        ));
                    }
                }
            }
            let err_is_enum = matches!(
                tys.get(*err),
                Some(TyKind::Adt { adt, .. })
                    if tys.get_adt(*adt).is_some_and(|d| d.kind == AdtKind::Enum)
            );
            if !err_is_enum {
                return Err(bad("box_new error arm must be an enum"));
            }
            Ok((vec![*val_ty], dest_ty))
        }
        IntrinsicOp::MutexCreate => {
            let [init_ty] = found else {
                return Err(bad("mutex.create takes one initial value"));
            };
            if tys.holds_address(*init_ty) || tys.may_store_address(*init_ty) {
                return Err(bad("mutex.create payload cannot hold addresses"));
            }
            let Some(TyKind::ErrorUnion { ok, err }) = tys.get(dest_ty) else {
                return Err(bad("mutex.create requires an error union destination"));
            };
            let ok_matches = matches!(
                tys.get(*ok),
                Some(TyKind::Opaque(OpaqueTy::Mutex { payload })) if *payload == *init_ty
            );
            let err_is_enum = matches!(
                tys.get(*err),
                Some(TyKind::Adt { adt, .. })
                    if tys.get_adt(*adt).is_some_and(|d| d.kind == AdtKind::Enum)
            );
            if !ok_matches || !err_is_enum {
                return Err(bad("mutex.create destination must be Mutex<T>!Error"));
            }
            Ok((vec![*init_ty], dest_ty))
        }
        IntrinsicOp::MutexLock => {
            let [m_ref] = found else {
                return Err(bad("mutex.lock takes Mutex<T>^"));
            };
            let Some(TyKind::Ref { pointee, .. }) = tys.get(*m_ref) else {
                return Err(bad("mutex.lock requires a Mutex<T>^ borrow"));
            };
            let Some(TyKind::Opaque(OpaqueTy::Mutex { payload })) = tys.get(*pointee) else {
                return Err(bad("mutex.lock requires a Mutex<T>^ borrow"));
            };
            let Some(TyKind::Opaque(OpaqueTy::MutexGuard { payload: gp, .. })) = tys.get(dest_ty)
            else {
                return Err(bad("mutex.lock destination must be MutexGuard<T>"));
            };
            if *gp != *payload {
                return Err(bad("mutex.lock guard payload mismatch"));
            }
            Ok((vec![*m_ref], dest_ty))
        }
        IntrinsicOp::MutexValue => {
            let [guard_ref] = found else {
                return Err(bad("mutex.value takes &mut MutexGuard<T>"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee,
                ..
            }) = tys.get(*guard_ref)
            else {
                return Err(bad("mutex.value requires &mut MutexGuard<T>"));
            };
            let Some(TyKind::Opaque(OpaqueTy::MutexGuard { payload, .. })) = tys.get(*pointee)
            else {
                return Err(bad("mutex.value requires &mut MutexGuard<T>"));
            };
            let out_ty = cx.lookup(TyKind::Ref {
                region: super::ty::Region::Static,
                mutability: Mutability::Exclusive,
                pointee: *payload,
            })?;
            Ok((vec![*guard_ref], out_ty))
        }
        IntrinsicOp::MutexUnlock => {
            let [guard_ty] = found else {
                return Err(bad("mutex.unlock takes one MutexGuard<T>"));
            };
            if !matches!(
                tys.get(*guard_ty),
                Some(TyKind::Opaque(OpaqueTy::MutexGuard { .. }))
            ) {
                return Err(bad("mutex.unlock requires MutexGuard<T>"));
            }
            Ok((vec![*guard_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::SyncInit => {
            let [init_ty] = found else {
                return Err(bad("sync.init takes one initial integer value"));
            };
            let Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) = tys.get(dest_ty) else {
                return Err(bad("sync.init destination must be SyncCell"));
            };
            let elem_ty = cx.lookup(TyKind::Int(match kind {
                super::ty::SyncCellKind::I32 => IntTy::I32,
                super::ty::SyncCellKind::I64 => IntTy::I64,
                super::ty::SyncCellKind::Usize => IntTy::Usize,
            }))?;
            if *init_ty != elem_ty {
                return Err(bad("sync.init initial value does not match SyncCell width"));
            }
            Ok((vec![elem_ty], dest_ty))
        }
        IntrinsicOp::SyncLoad | IntrinsicOp::SyncLoadOrdered(_) => {
            if let IntrinsicOp::SyncLoadOrdered(order) = op
                && !order.is_valid_load()
            {
                return Err(bad(
                    "sync.load_ordered forbids Release and AcqRel memory orderings",
                ));
            }
            let [cell_ref] = found else {
                return Err(bad("sync.load takes &Atomic*"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*cell_ref)
            else {
                return Err(bad("sync.load requires &Atomic*"));
            };
            let Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) = tys.get(*pointee) else {
                return Err(bad("sync.load requires &Atomic*"));
            };
            let elem_ty = cx.lookup(TyKind::Int(match kind {
                super::ty::SyncCellKind::I32 => IntTy::I32,
                super::ty::SyncCellKind::I64 => IntTy::I64,
                super::ty::SyncCellKind::Usize => IntTy::Usize,
            }))?;
            Ok((vec![*cell_ref], elem_ty))
        }
        IntrinsicOp::SyncStore | IntrinsicOp::SyncStoreOrdered(_) => {
            if let IntrinsicOp::SyncStoreOrdered(order) = op
                && !order.is_valid_store()
            {
                return Err(bad(
                    "sync.store_ordered forbids Acquire and AcqRel memory orderings",
                ));
            }
            let [cell_ref, val_ty] = found else {
                return Err(bad("sync.store takes (&Atomic*, value)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*cell_ref)
            else {
                return Err(bad("sync.store requires &Atomic*"));
            };
            let Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) = tys.get(*pointee) else {
                return Err(bad("sync.store requires &Atomic*"));
            };
            let elem_ty = cx.lookup(TyKind::Int(match kind {
                super::ty::SyncCellKind::I32 => IntTy::I32,
                super::ty::SyncCellKind::I64 => IntTy::I64,
                super::ty::SyncCellKind::Usize => IntTy::Usize,
            }))?;
            if *val_ty != elem_ty {
                return Err(bad("sync.store value does not match SyncCell width"));
            }
            Ok((vec![*cell_ref, elem_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::SyncFetchAdd
        | IntrinsicOp::SyncFetchAddOrdered(_)
        | IntrinsicOp::SyncExchangeOrdered(_) => {
            let [cell_ref, delta_ty] = found else {
                return Err(bad("sync.fetch_add takes (&Atomic*, delta)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*cell_ref)
            else {
                return Err(bad("sync.fetch_add requires &Atomic*"));
            };
            let Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) = tys.get(*pointee) else {
                return Err(bad("sync.fetch_add requires &Atomic*"));
            };
            let elem_ty = cx.lookup(TyKind::Int(match kind {
                super::ty::SyncCellKind::I32 => IntTy::I32,
                super::ty::SyncCellKind::I64 => IntTy::I64,
                super::ty::SyncCellKind::Usize => IntTy::Usize,
            }))?;
            if *delta_ty != elem_ty {
                return Err(bad("sync.fetch_add delta does not match SyncCell width"));
            }
            Ok((vec![*cell_ref, elem_ty], elem_ty))
        }
        IntrinsicOp::SyncCompareExchange | IntrinsicOp::SyncCompareExchangeOrdered { .. } => {
            if let IntrinsicOp::SyncCompareExchangeOrdered { success, failure } = op
                && !super::inst::MemoryOrder::is_valid_cas(success, failure)
            {
                return Err(bad(
                    "sync.compare_exchange_ordered failure ordering cannot be Release/AcqRel or stronger than success ordering",
                ));
            }
            let [cell_ref, exp_ty, des_ty] = found else {
                return Err(bad(
                    "sync.compare_exchange takes (&Atomic*, expected, desired)",
                ));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*cell_ref)
            else {
                return Err(bad("sync.compare_exchange requires &Atomic*"));
            };
            let Some(TyKind::Opaque(OpaqueTy::SyncCell(kind))) = tys.get(*pointee) else {
                return Err(bad("sync.compare_exchange requires &Atomic*"));
            };
            let elem_ty = cx.lookup(TyKind::Int(match kind {
                super::ty::SyncCellKind::I32 => IntTy::I32,
                super::ty::SyncCellKind::I64 => IntTy::I64,
                super::ty::SyncCellKind::Usize => IntTy::Usize,
            }))?;
            if *exp_ty != elem_ty || *des_ty != elem_ty {
                return Err(bad(
                    "sync.compare_exchange operands do not match SyncCell width",
                ));
            }
            let out_ty = cx.lookup(TyKind::Tuple(vec![elem_ty, bool_ty()?]))?;
            Ok((vec![*cell_ref, elem_ty, elem_ty], out_ty))
        }
        IntrinsicOp::CNull => {
            if !found.is_empty() {
                return Err(bad("c_null takes no arguments"));
            }
            Ok((
                Vec::new(),
                cx.lookup(TyKind::Opaque(OpaqueTy::ForeignHandle))?,
            ))
        }
        IntrinsicOp::CCallback => {
            let [fn_ty] = found else {
                return Err(bad("c_callback takes one function argument"));
            };
            let Some(TyKind::FnPtr { params, result }) = tys.get(*fn_ty).cloned() else {
                return Err(bad("c_callback requires a non-capturing function pointer"));
            };
            let is_c_scalar = |t: TyId| {
                matches!(
                    tys.get(t),
                    Some(
                        TyKind::Int(_)
                            | TyKind::Float(_)
                            | TyKind::Bool
                            | TyKind::Opaque(OpaqueTy::ForeignHandle)
                    )
                )
            };
            if !params.iter().all(|&p| is_c_scalar(p))
                || !(is_c_scalar(result) || matches!(tys.get(result), Some(TyKind::Unit)))
            {
                return Err(bad(
                    "c_callback requires C-ABI scalar parameters and scalar or unit return type",
                ));
            }
            let out_ty = cx.lookup(TyKind::Opaque(OpaqueTy::ForeignCallback { params, result }))?;
            Ok((vec![*fn_ty], out_ty))
        }
        IntrinsicOp::ScopedCallback => {
            let [reg_ty, close_ty, f_ref_ty, body_ty] = found else {
                return Err(bad(
                    "scoped_callback takes (register, close, &mut callback, body)",
                ));
            };
            let i32_ty = cx.lookup(TyKind::Int(IntTy::I32))?;
            let i64_ty = cx.lookup(TyKind::Int(IntTy::I64))?;
            let handle_ty = cx.lookup(TyKind::Opaque(OpaqueTy::ForeignHandle))?;
            let unit_ty = cx.lookup(TyKind::Unit)?;
            let cb_ty = cx.lookup(TyKind::Opaque(OpaqueTy::ForeignCallback {
                params: vec![handle_ty, i32_ty],
                result: i64_ty,
            }))?;
            let expected_reg = cx.lookup(TyKind::Opaque(OpaqueTy::ForeignCallback {
                params: vec![cb_ty, handle_ty],
                result: handle_ty,
            }))?;
            let expected_close = cx.lookup(TyKind::Opaque(OpaqueTy::ForeignCallback {
                params: vec![handle_ty],
                result: unit_ty,
            }))?;
            if *reg_ty != expected_reg {
                return Err(bad(
                    "scoped_callback register must have signature fn(extern \"C\" fn(c_handle, i32)->i64, c_handle)->c_handle",
                ));
            }
            if *close_ty != expected_close {
                return Err(bad(
                    "scoped_callback close must have signature fn(c_handle)->void",
                ));
            }
            let Some(TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee: f_ty,
                ..
            }) = tys.get(*f_ref_ty)
            else {
                return Err(bad("scoped_callback callback must be passed as &mut F"));
            };
            if tys.holds_address(*f_ty) || tys.may_store_address(*f_ty) {
                return Err(bad(
                    "scoped_callback callback environment cannot capture borrowed addresses",
                ));
            }
            let f_ok = match tys.get(*f_ty) {
                Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cdef| {
                    matches!(
                        cdef.kind,
                        super::ty::ClosureKind::Fn | super::ty::ClosureKind::FnMut
                    ) && cdef.params.len() == 1
                        && tys.subst_lookup(cdef.params[0], *args) == Some(i32_ty)
                        && tys.subst_lookup(cdef.result, *args) == Some(i32_ty)
                }),
                Some(TyKind::FnPtr { params, result }) => {
                    params.as_slice() == [i32_ty] && *result == i32_ty
                }
                _ => false,
            };
            if !f_ok {
                return Err(bad(
                    "scoped_callback callback must be Fn(i32)->i32 or FnMut(i32)->i32",
                ));
            }
            let body_ok = match tys.get(*body_ty) {
                Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cdef| {
                    cdef.params.is_empty() && tys.subst_lookup(cdef.result, *args) == Some(i32_ty)
                }),
                Some(TyKind::FnPtr { params, result }) => params.is_empty() && *result == i32_ty,
                _ => false,
            };
            if !body_ok {
                return Err(bad(
                    "scoped_callback body must be a 0-argument callable returning i32",
                ));
            }
            let out_ty = cx.lookup(TyKind::Tuple(vec![bool_ty()?, i32_ty]))?;
            Ok((vec![*reg_ty, *close_ty, *f_ref_ty, *body_ty], out_ty))
        }
        IntrinsicOp::ScopeArenaNew { addr } => {
            let usize_ty = cx.lookup(TyKind::Int(IntTy::Usize))?;
            let [cap_ty] = found else {
                return Err(bad("scope.arena_new takes one capacity (usize) argument"));
            };
            if *cap_ty != usize_ty {
                return Err(bad("scope.arena_new capacity must be usize"));
            }
            let out_ty = cx.lookup(TyKind::Opaque(OpaqueTy::ScopeArena { addr }))?;
            Ok((vec![usize_ty], out_ty))
        }
        IntrinsicOp::ScopeArenaReset => {
            let [arena_ref_ty] = found else {
                return Err(bad("scope.arena_reset takes one &mut ScopeArena argument"));
            };
            let ok = matches!(
                tys.get(*arena_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })))
            );
            if !ok {
                return Err(bad("scope.arena_reset requires &mut ScopeArena"));
            }
            Ok((vec![*arena_ref_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::ScopePlace { addr } => {
            let [arena_ref_ty, val_ty] = found else {
                return Err(bad("scope.place takes (&mut ScopeArena, value)"));
            };
            if tys.is_linear(*val_ty) {
                return Err(bad("linear values cannot be placed into a scope"));
            }
            let arena_ok = matches!(
                tys.get(*arena_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
                )
            );
            if !arena_ok {
                return Err(bad("scope.place arena argument addressing mismatch"));
            }
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::ScopePtr { addr: da, pointee, .. })
                    if *da == addr && tys.same_erased_region(*pointee, *val_ty)
            );
            if !dest_ok {
                return Err(bad(
                    "scope.place destination must be T@p matching value and addressing mode",
                ));
            }
            Ok((vec![*arena_ref_ty, *val_ty], dest_ty))
        }
        IntrinsicOp::ScopeTryPlace { addr } => {
            let [arena_ref_ty, val_ty] = found else {
                return Err(bad("scope.try_place takes (&mut ScopeArena, value)"));
            };
            if tys.is_linear(*val_ty) {
                return Err(bad("linear values cannot be placed into a scope"));
            }
            let arena_ok = matches!(
                tys.get(*arena_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
                )
            );
            if !arena_ok {
                return Err(bad("scope.try_place arena argument addressing mismatch"));
            }
            let dest_ok = match tys.get(dest_ty) {
                Some(TyKind::ErrorUnion { ok, err }) => {
                    let ok_matches = matches!(
                        tys.get(*ok),
                        Some(TyKind::ScopePtr { addr: da, pointee, .. })
                            if *da == addr && tys.same_erased_region(*pointee, *val_ty)
                    );
                    let err_matches = match tys.get(*err) {
                        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
                            def.variants.len() == 1
                                && def.variants[0].fields.len() == 1
                                && tys
                                    .field_ty(*adt, super::VariantIdx(0), super::FieldIdx(0), *args)
                                    .is_some_and(|ft| tys.same_erased_region(ft, *val_ty))
                        }),
                        _ => false,
                    };
                    ok_matches && err_matches
                }
                _ => false,
            };
            if !dest_ok {
                return Err(bad("scope.try_place destination must be T@p!AllocError<T>"));
            }
            Ok((vec![*arena_ref_ty, *val_ty], dest_ty))
        }
        IntrinsicOp::PoolNew => {
            if !found.is_empty() {
                return Err(bad("pool.new takes no arguments"));
            }
            if !matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::Pool { .. }))
            ) {
                return Err(bad("pool.new destination must be Pool<T>"));
            }
            Ok((Vec::new(), dest_ty))
        }
        IntrinsicOp::PoolPut => {
            let [pool_ref_ty, val_ty] = found else {
                return Err(bad("pool.put takes (&mut Pool<T>, value)"));
            };
            let elem = match tys.get(*pool_ref_ty) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Pool { element })) => *element,
                    _ => return Err(bad("pool.put requires &mut Pool<T>")),
                },
                _ => return Err(bad("pool.put requires &mut Pool<T>")),
            };
            if !tys.same_erased_region(elem, *val_ty) {
                return Err(bad("pool.put value type does not match Pool<T> element"));
            }
            if !matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::PoolKey { .. }))
            ) {
                return Err(bad("pool.put destination must be Key<@p>"));
            }
            Ok((vec![*pool_ref_ty, *val_ty], dest_ty))
        }
        IntrinsicOp::PoolGet { mutability } => {
            let [pool_ref_ty, key_ty] = found else {
                return Err(bad("pool.get takes (&Pool<T>, Key<@p>)"));
            };
            let elem = match tys.get(*pool_ref_ty) {
                Some(TyKind::Ref {
                    mutability: m,
                    pointee,
                    ..
                }) if (mutability == Mutability::Shared || *m == Mutability::Exclusive) => {
                    match tys.get(*pointee) {
                        Some(TyKind::Opaque(OpaqueTy::Pool { element })) => *element,
                        _ => return Err(bad("pool.get requires &Pool<T> or &mut Pool<T>")),
                    }
                }
                _ => return Err(bad("pool.get requires &Pool<T> or &mut Pool<T>")),
            };
            if !matches!(
                tys.get(*key_ty),
                Some(TyKind::Opaque(OpaqueTy::PoolKey { .. }))
            ) {
                return Err(bad("pool.get key must be Key<@p>"));
            }
            let dest_ok = match tys.get(dest_ty) {
                Some(TyKind::Adt { adt, args }) if tys.is_option_adt(*adt) => tys
                    .get_args(*args)
                    .and_then(|ga| ga.tys.first().copied())
                    .is_some_and(|inner| {
                        matches!(
                            tys.get(inner),
                            Some(TyKind::Ref {
                                mutability: dm,
                                pointee,
                                ..
                            }) if *dm == mutability && tys.same_erased_region(*pointee, elem)
                        )
                    }),
                _ => false,
            };
            if !dest_ok {
                return Err(bad(
                    "pool.get destination must be Option<&T> / Option<&mut T>",
                ));
            }
            Ok((vec![*pool_ref_ty, *key_ty], dest_ty))
        }
        IntrinsicOp::PoolRemove => {
            let [pool_ref_ty, key_ty] = found else {
                return Err(bad("pool.remove takes (&mut Pool<T>, Key<@p>)"));
            };
            let elem = match tys.get(*pool_ref_ty) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Pool { element })) => *element,
                    _ => return Err(bad("pool.remove requires &mut Pool<T>")),
                },
                _ => return Err(bad("pool.remove requires &mut Pool<T>")),
            };
            if !matches!(
                tys.get(*key_ty),
                Some(TyKind::Opaque(OpaqueTy::PoolKey { .. }))
            ) {
                return Err(bad("pool.remove key must be Key<@p>"));
            }
            let dest_ok = match tys.get(dest_ty) {
                Some(TyKind::Adt { adt, args }) if tys.is_option_adt(*adt) => tys
                    .get_args(*args)
                    .and_then(|ga| ga.tys.first().copied())
                    .is_some_and(|inner| tys.same_erased_region(inner, elem)),
                _ => false,
            };
            if !dest_ok {
                return Err(bad("pool.remove destination must be Option<T>"));
            }
            Ok((vec![*pool_ref_ty, *key_ty], dest_ty))
        }
        IntrinsicOp::PoolLen => {
            let [pool_ref_ty] = found else {
                return Err(bad("pool.len takes (&Pool<T>)"));
            };
            let ok = matches!(
                tys.get(*pool_ref_ty),
                Some(TyKind::Ref { pointee, .. })
                    if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Pool { .. })))
            );
            if !ok {
                return Err(bad("pool.len requires &Pool<T>"));
            }
            let usize_ty = cx.lookup(TyKind::Int(IntTy::Usize))?;
            Ok((vec![*pool_ref_ty], usize_ty))
        }
        IntrinsicOp::ScopeMergeBegin { addr } => {
            let [parent_ref_ty] = found else {
                return Err(bad("scope.merge_begin takes (&mut ScopeArena)"));
            };
            let ok = matches!(
                tys.get(*parent_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
                )
            );
            if !ok {
                return Err(bad(
                    "scope.merge_begin requires &mut ScopeArena matching addressing mode",
                ));
            }
            let lane_ty = cx.lookup(TyKind::Opaque(OpaqueTy::ScopeArena { addr }))?;
            Ok((vec![*parent_ref_ty], lane_ty))
        }
        IntrinsicOp::ScopeMergeCommit { addr } => {
            let [parent_ref_ty, lane_ty, res_ty] = found else {
                return Err(bad(
                    "scope.merge_commit takes (&mut ScopeArena, ScopeArena, result)",
                ));
            };
            let parent_ok = matches!(
                tys.get(*parent_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
                )
            );
            let lane_ok = matches!(
                tys.get(*lane_ty),
                Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
            );
            if !parent_ok || !lane_ok {
                return Err(bad(
                    "scope.merge_commit requires (&mut ScopeArena, ScopeArena) matching addressing mode",
                ));
            }
            if !tys.same_erased_region(dest_ty, *res_ty) {
                return Err(bad(
                    "scope.merge_commit destination type must match result value",
                ));
            }
            Ok((vec![*parent_ref_ty, *lane_ty, *res_ty], dest_ty))
        }
        IntrinsicOp::ScopeMergeRollback { addr } => {
            let [parent_ref_ty, lane_ty] = found else {
                return Err(bad(
                    "scope.merge_rollback takes (&mut ScopeArena, ScopeArena)",
                ));
            };
            let parent_ok = matches!(
                tys.get(*parent_ref_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
                )
            );
            let lane_ok = matches!(
                tys.get(*lane_ty),
                Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr: a })) if *a == addr
            );
            if !parent_ok || !lane_ok {
                return Err(bad(
                    "scope.merge_rollback requires (&mut ScopeArena, ScopeArena) matching addressing mode",
                ));
            }
            Ok((vec![*parent_ref_ty, *lane_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::CellNew => {
            let [val_ty] = found else {
                return Err(bad("cell.new takes (value)"));
            };
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::Cell { inner }))
                    if tys.same_erased_region(*inner, *val_ty)
            );
            if !dest_ok {
                return Err(bad("cell.new destination must be Cell<T>"));
            }
            Ok((vec![*val_ty], dest_ty))
        }
        IntrinsicOp::CellGet => {
            let [cell_ref_ty] = found else {
                return Err(bad("cell.get takes (&Cell<T>)"));
            };
            let inner = match tys.get(*cell_ref_ty) {
                Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Cell { inner })) => *inner,
                    _ => return Err(bad("cell.get requires &Cell<T>")),
                },
                _ => return Err(bad("cell.get requires &Cell<T>")),
            };
            if tys.class(inner, &cx.body.body.param_env) != ValueClass::Copy {
                return Err(bad("cell.get requires Copy element type"));
            }
            Ok((vec![*cell_ref_ty], inner))
        }
        IntrinsicOp::CellSet => {
            let [cell_ref_ty, val_ty] = found else {
                return Err(bad("cell.set takes (&Cell<T>, value)"));
            };
            let inner = match tys.get(*cell_ref_ty) {
                Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Cell { inner })) => *inner,
                    _ => return Err(bad("cell.set requires &Cell<T>")),
                },
                _ => return Err(bad("cell.set requires &Cell<T>")),
            };
            if !tys.same_erased_region(inner, *val_ty) {
                return Err(bad("cell.set value type does not match Cell<T>"));
            }
            Ok((vec![*cell_ref_ty, *val_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::CellReplace => {
            let [cell_ref_ty, val_ty] = found else {
                return Err(bad("cell.replace takes (&Cell<T>, value)"));
            };
            let inner = match tys.get(*cell_ref_ty) {
                Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Cell { inner })) => *inner,
                    _ => return Err(bad("cell.replace requires &Cell<T>")),
                },
                _ => return Err(bad("cell.replace requires &Cell<T>")),
            };
            if !tys.same_erased_region(inner, *val_ty) {
                return Err(bad("cell.replace value type does not match Cell<T>"));
            }
            Ok((vec![*cell_ref_ty, *val_ty], inner))
        }
        IntrinsicOp::YieldNow => {
            if !found.is_empty() {
                return Err(bad("async.yield_now takes no arguments"));
            }
            Ok((Vec::new(), cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::VecNew => {
            if !found.is_empty() {
                return Err(bad("vec.new takes no arguments"));
            }
            let Some(TyKind::Opaque(OpaqueTy::Vec { element })) = tys.get(dest_ty) else {
                return Err(bad("vec.new destination must be Vec<T>"));
            };
            if tys.is_linear(*element) {
                return Err(bad("Vec<T> cannot hold Linear elements"));
            }
            Ok((Vec::new(), dest_ty))
        }
        IntrinsicOp::VecLen | IntrinsicOp::VecCapacity => {
            let [vref] = found else {
                return Err(bad("vec.len/capacity takes (&Vec<T>)"));
            };
            let ok = matches!(
                tys.get(*vref),
                Some(TyKind::Ref { pointee, .. })
                    if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Vec { .. })))
            );
            if !ok {
                return Err(bad("vec.len/capacity requires &Vec<T>"));
            }
            Ok((vec![*vref], i64_ty()?))
        }
        IntrinsicOp::VecReserve | IntrinsicOp::VecTruncate => {
            let [vref, n_ty] = found else {
                return Err(bad("vec.reserve/truncate takes (&mut Vec<T>, i64)"));
            };
            let ok = matches!(
                tys.get(*vref),
                Some(TyKind::Ref { mutability: Mutability::Exclusive, pointee, .. })
                    if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Vec { .. })))
            );
            if !ok {
                return Err(bad("vec.reserve/truncate requires &mut Vec<T>"));
            }
            let i64t = i64_ty()?;
            if *n_ty != i64t {
                return Err(bad("vec.reserve/truncate count must be i64"));
            }
            Ok((vec![*vref, i64t], bool_ty()?))
        }
        IntrinsicOp::VecPush => {
            let [vref, val_ty] = found else {
                return Err(bad("vec.push takes (&mut Vec<T>, value)"));
            };
            let element = match tys.get(*vref) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Vec { element })) => *element,
                    _ => return Err(bad("vec.push requires &mut Vec<T>")),
                },
                _ => return Err(bad("vec.push requires &mut Vec<T>")),
            };
            if !tys.same_erased_region(element, *val_ty) {
                return Err(bad("vec.push value type does not match Vec<T>"));
            }
            Ok((vec![*vref, *val_ty], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::VecTryPush => {
            let [vref, val_ty] = found else {
                return Err(bad("vec.try_push takes (&mut Vec<T>, value)"));
            };
            let element = match tys.get(*vref) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Vec { element })) => *element,
                    _ => return Err(bad("vec.try_push requires &mut Vec<T>")),
                },
                _ => return Err(bad("vec.try_push requires &mut Vec<T>")),
            };
            if !tys.same_erased_region(element, *val_ty) {
                return Err(bad("vec.try_push value type does not match Vec<T>"));
            }
            let unit = cx.lookup(TyKind::Unit)?;
            let out_ty = cx.lookup(TyKind::ErrorUnion {
                ok: unit,
                err: element,
            })?;
            Ok((vec![*vref, *val_ty], out_ty))
        }
        IntrinsicOp::VecPop => {
            let [vref] = found else {
                return Err(bad("vec.pop takes (&mut Vec<T>)"));
            };
            let element = match tys.get(*vref) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Vec { element })) => *element,
                    _ => return Err(bad("vec.pop requires &mut Vec<T>")),
                },
                _ => return Err(bad("vec.pop requires &mut Vec<T>")),
            };
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Adt { adt, args })
                    if tys.is_option_adt(*adt)
                        && tys
                            .get_args(*args)
                            .and_then(|g| g.tys.first().copied())
                            .is_some_and(|inner| tys.same_erased_region(inner, element))
            );
            if !dest_ok {
                return Err(bad("vec.pop destination must be Option<T>"));
            }
            Ok((vec![*vref], dest_ty))
        }
        IntrinsicOp::VecIntoIter => {
            let [vec_ty] = found else {
                return Err(bad("vec.into_iter takes (Vec<T>)"));
            };
            let Some(TyKind::Opaque(OpaqueTy::Vec { element })) = tys.get(*vec_ty) else {
                return Err(bad("vec.into_iter requires owned Vec<T>"));
            };
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::VecIntoIter { element: de }))
                    if tys.same_erased_region(*de, *element)
            );
            if !dest_ok {
                return Err(bad("vec.into_iter destination must be VecIntoIter<T>"));
            }
            Ok((vec![*vec_ty], dest_ty))
        }
        IntrinsicOp::VecIntoIterNext => {
            let [iref] = found else {
                return Err(bad("vec.into_iter_next takes (&mut VecIntoIter<T>)"));
            };
            let element = match tys.get(*iref) {
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::VecIntoIter { element })) => *element,
                    _ => return Err(bad("vec.into_iter_next requires &mut VecIntoIter<T>")),
                },
                _ => return Err(bad("vec.into_iter_next requires &mut VecIntoIter<T>")),
            };
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Adt { adt, args })
                    if tys.is_option_adt(*adt)
                        && tys
                            .get_args(*args)
                            .and_then(|g| g.tys.first().copied())
                            .is_some_and(|inner| tys.same_erased_region(inner, element))
            );
            if !dest_ok {
                return Err(bad("vec.into_iter_next destination must be Option<T>"));
            }
            Ok((vec![*iref], dest_ty))
        }
        IntrinsicOp::VecIntoIterLen => {
            let [iref] = found else {
                return Err(bad("vec.into_iter_len takes (&VecIntoIter<T>)"));
            };
            match tys.get(*iref) {
                Some(TyKind::Ref { pointee, .. })
                    if matches!(
                        tys.get(*pointee),
                        Some(TyKind::Opaque(OpaqueTy::VecIntoIter { .. }))
                    ) => {}
                _ => return Err(bad("vec.into_iter_len requires &VecIntoIter<T>")),
            }
            Ok((vec![*iref], cx.lookup(TyKind::Int(IntTy::I64))?))
        }
        IntrinsicOp::VecBorrow { mutability } => {
            let [vref, idx_ty] = found else {
                return Err(bad("vec.at takes (&Vec<T>, i64)"));
            };
            let (ref_mut, element) = match tys.get(*vref) {
                Some(TyKind::Ref {
                    mutability: m,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Vec { element })) => (*m, *element),
                    _ => return Err(bad("vec.at requires &Vec<T> or &mut Vec<T>")),
                },
                _ => return Err(bad("vec.at requires &Vec<T> or &mut Vec<T>")),
            };
            if mutability == Mutability::Exclusive && ref_mut != Mutability::Exclusive {
                return Err(bad("vec.at_mut requires &mut Vec<T>"));
            }
            let i64t = i64_ty()?;
            if *idx_ty != i64t {
                return Err(bad("vec.at index must be i64"));
            }
            let out_ty = cx.lookup(TyKind::Ref {
                region: super::ty::Region::Static,
                mutability,
                pointee: element,
            })?;
            Ok((vec![*vref, i64t], out_ty))
        }
        IntrinsicOp::VecSlice { mutability } => {
            let [vref] = found else {
                return Err(bad("vec.as_slice takes (&Vec<T>)"));
            };
            let (ref_mut, element) = match tys.get(*vref) {
                Some(TyKind::Ref {
                    mutability: m,
                    pointee,
                    ..
                }) => match tys.get(*pointee) {
                    Some(TyKind::Opaque(OpaqueTy::Vec { element })) => (*m, *element),
                    _ => return Err(bad("vec.as_slice requires &Vec<T> or &mut Vec<T>")),
                },
                _ => return Err(bad("vec.as_slice requires &Vec<T> or &mut Vec<T>")),
            };
            if mutability == Mutability::Exclusive && ref_mut != Mutability::Exclusive {
                return Err(bad("vec.as_mut_slice requires &mut Vec<T>"));
            }
            let slice_ty = cx.lookup(TyKind::Slice(element))?;
            let out_ty = cx.lookup(TyKind::Ref {
                region: super::ty::Region::Static,
                mutability,
                pointee: slice_ty,
            })?;
            Ok((vec![*vref], out_ty))
        }
        IntrinsicOp::TaskScopeNew => {
            if !found.is_empty() {
                return Err(bad("async.task_scope_new takes no arguments"));
            }
            if !matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }))
            ) {
                return Err(bad(
                    "async.task_scope_new destination must be AsyncTaskScope",
                ));
            }
            Ok((Vec::new(), dest_ty))
        }
        IntrinsicOp::TaskScopeWait | IntrinsicOp::TaskScopeCancelWait => {
            let [sref] = found else {
                return Err(bad("async.task_scope_wait takes (&mut AsyncTaskScope)"));
            };
            let ok = matches!(
                tys.get(*sref),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }))
                )
            );
            if !ok {
                return Err(bad("async.task_scope_wait requires &mut AsyncTaskScope"));
            }
            Ok((vec![*sref], cx.lookup(TyKind::Unit)?))
        }
        IntrinsicOp::GoSpawn => {
            let [sref, closure_ty] = found else {
                return Err(bad("async.go_spawn takes (&mut AsyncTaskScope, closure)"));
            };
            let ok_scope = matches!(
                tys.get(*sref),
                Some(TyKind::Ref {
                    mutability: Mutability::Exclusive,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }))
                )
            );
            if !ok_scope {
                return Err(bad("async.go_spawn requires &mut AsyncTaskScope"));
            }
            let Some(TyKind::Closure { def, args }) = tys.get(*closure_ty) else {
                return Err(bad("async.go_spawn requires a zero-argument closure"));
            };
            let Some(cdef) = tys.closure(*def) else {
                return Err(bad("async.go_spawn closure definition missing"));
            };
            if !cdef.params.is_empty() {
                return Err(bad("async.go_spawn closure must take no parameters"));
            }
            let ret_ty = tys.subst_lookup(cdef.result, *args).unwrap_or(cdef.result);
            let Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) = tys.get(dest_ty) else {
                return Err(bad("async.go_spawn destination must be Task<@s, T>"));
            };
            if !tys.same_erased_region(*result, ret_ty) {
                return Err(bad("async.go_spawn result type does not match closure"));
            }
            if tys.is_linear(*result) {
                return Err(bad("Task<@s, T> cannot have a Linear result type"));
            }
            Ok((vec![*sref, *closure_ty], dest_ty))
        }
        IntrinsicOp::TaskWait => {
            let [task_ty] = found else {
                return Err(bad("async.task_wait takes (Task<@s, T>)"));
            };
            let Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) = tys.get(*task_ty) else {
                return Err(bad("async.task_wait requires Task<@s, T>"));
            };
            if !tys.same_erased_region(*result, dest_ty) {
                return Err(bad(
                    "async.task_wait destination does not match task result",
                ));
            }
            Ok((vec![*task_ty], dest_ty))
        }
        IntrinsicOp::TaskCancel => {
            let [task_ty] = found else {
                return Err(bad("async.task_cancel takes (Task<@s, T>)"));
            };
            let Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) = tys.get(*task_ty) else {
                return Err(bad("async.task_cancel requires Task<@s, T>"));
            };
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Adt { adt, args })
                    if tys.is_option_adt(*adt)
                        && tys
                            .get_args(*args)
                            .and_then(|g| g.tys.first().copied())
                            .is_some_and(|inner| tys.same_erased_region(inner, *result))
            );
            if !dest_ok {
                return Err(bad("async.task_cancel destination must be Option<T>"));
            }
            Ok((vec![*task_ty], dest_ty))
        }
        IntrinsicOp::SelectRace => {
            if found.is_empty() {
                return Err(bad("async.select_race requires at least one candidate arm"));
            }
            let Some(TyKind::Adt { adt, args }) = tys.get(dest_ty) else {
                return Err(bad(
                    "async.select_race destination must be a select outcome enum",
                ));
            };
            let Some(adt_def) = tys.get_adt(*adt) else {
                return Err(bad("async.select_race destination enum missing"));
            };
            if adt_def.variants.len() != found.len() {
                return Err(bad(
                    "async.select_race destination enum variant count must match arm count",
                ));
            }
            for (idx, &cand_ty) in found.iter().enumerate() {
                let Some(TyKind::Closure { def, args: cargs }) = tys.get(cand_ty) else {
                    return Err(bad("async.select_race arm must be a zero-argument closure"));
                };
                let Some(cdef) = tys.closure(*def) else {
                    return Err(bad("async.select_race arm closure definition missing"));
                };
                if !cdef.params.is_empty() {
                    return Err(bad("async.select_race arm closure must take no parameters"));
                }
                let arm_ret = tys.subst_lookup(cdef.result, *cargs).unwrap_or(cdef.result);
                let Some(vfield) = tys.field_ty(
                    *adt,
                    super::ids::VariantIdx::from_index(idx),
                    super::ids::FieldIdx::from_index(0),
                    *args,
                ) else {
                    return Err(bad(
                        "async.select_race outcome variant missing payload field",
                    ));
                };
                if !tys.same_erased_region(vfield, arm_ret) {
                    return Err(bad(
                        "async.select_race outcome variant payload type does not match arm",
                    ));
                }
            }
            Ok((found.to_vec(), dest_ty))
        }
        IntrinsicOp::TryJoin => {
            if found.len() != 2 {
                return Err(bad("async.try_join expects exactly 2 closure arguments"));
            }
            let Some(TyKind::ErrorUnion {
                ok: pair_ty,
                err: dest_err,
            }) = tys.get(dest_ty).cloned()
            else {
                return Err(bad("async.try_join destination must be (A, B)!E"));
            };
            let Some(TyKind::Tuple(elems)) = tys.get(pair_ty).cloned() else {
                return Err(bad(
                    "async.try_join destination ok payload must be a 2-tuple (A, B)",
                ));
            };
            if elems.len() != 2 {
                return Err(bad(
                    "async.try_join destination ok payload must have exactly 2 elements",
                ));
            }
            for (idx, &arm_ty) in found.iter().enumerate() {
                let Some(TyKind::Closure { def, args: cargs }) = tys.get(arm_ty) else {
                    return Err(bad("async.try_join arm must be a zero-argument closure"));
                };
                let Some(cdef) = tys.closure(*def) else {
                    return Err(bad("async.try_join arm closure definition missing"));
                };
                if !cdef.params.is_empty() {
                    return Err(bad("async.try_join arm closure must take no parameters"));
                }
                let arm_ret = tys.subst_lookup(cdef.result, *cargs).unwrap_or(cdef.result);
                let Some(TyKind::ErrorUnion {
                    ok: arm_ok,
                    err: arm_err,
                }) = tys.get(arm_ret).cloned()
                else {
                    return Err(bad("async.try_join arm closure must return T!E"));
                };
                if !tys.same_erased_region(arm_ok, elems[idx]) {
                    return Err(bad(
                        "async.try_join arm ok type does not match destination tuple element",
                    ));
                }
                if !tys.same_erased_region(arm_err, dest_err) {
                    return Err(bad(
                        "async.try_join arm error type does not match destination error type",
                    ));
                }
            }
            Ok((found.to_vec(), dest_ty))
        }
        IntrinsicOp::AsyncIsCancelled => {
            if !found.is_empty() {
                return Err(bad("async.is_cancelled takes no arguments"));
            }
            Ok((Vec::new(), bool_ty()?))
        }
        IntrinsicOp::TaskIsReady => {
            let [tref] = found else {
                return Err(bad("async.task_is_ready takes (&Task<@s, T>)"));
            };
            let ok = matches!(
                tys.get(*tref),
                Some(TyKind::Ref {
                    mutability: Mutability::Shared,
                    pointee,
                    ..
                }) if matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(OpaqueTy::AsyncTask { .. }))
                )
            );
            if !ok {
                return Err(bad("async.task_is_ready requires &Task<@s, T>"));
            }
            Ok((vec![*tref], bool_ty()?))
        }
        IntrinsicOp::AsyncBlocking => {
            let [callable_ty] = found else {
                return Err(bad("async.blocking takes (closure_or_fn)"));
            };
            let ret_ty = match tys.get(*callable_ty) {
                Some(TyKind::Closure { def, args }) => {
                    let Some(cdef) = tys.closure(*def) else {
                        return Err(bad("async.blocking closure definition missing"));
                    };
                    if !cdef.params.is_empty() {
                        return Err(bad("async.blocking closure must take no parameters"));
                    }
                    tys.subst_lookup(cdef.result, *args).unwrap_or(cdef.result)
                }
                Some(TyKind::FnPtr { params, result }) => {
                    if !params.is_empty() {
                        return Err(bad(
                            "async.blocking function pointer must take no parameters",
                        ));
                    }
                    *result
                }
                _ => {
                    return Err(bad(
                        "async.blocking requires a zero-argument closure or function pointer",
                    ));
                }
            };
            if !tys.same_erased_region(ret_ty, dest_ty) {
                return Err(bad(
                    "async.blocking destination does not match callable result",
                ));
            }
            Ok((vec![*callable_ty], dest_ty))
        }
        IntrinsicOp::SerialExecNew => {
            if !found.is_empty() {
                return Err(bad("async.serial_exec_new takes no arguments"));
            }
            if !matches!(tys.get(dest_ty), Some(TyKind::Opaque(OpaqueTy::SerialExec))) {
                return Err(bad("async.serial_exec_new destination must be SerialExec"));
            }
            Ok((Vec::new(), dest_ty))
        }
        IntrinsicOp::TaskGroupNew => {
            let [cap_ty] = found else {
                return Err(bad("async.task_group_new takes (i64)"));
            };
            if !matches!(tys.get(*cap_ty), Some(TyKind::Int(IntTy::I64))) {
                return Err(bad("async.task_group_new capacity must be i64"));
            }
            if !matches!(
                tys.get(dest_ty),
                Some(TyKind::Opaque(OpaqueTy::AsyncTaskGroup))
            ) {
                return Err(bad(
                    "async.task_group_new destination must be AsyncTaskGroup",
                ));
            }
            Ok((vec![*cap_ty], dest_ty))
        }
        IntrinsicOp::TaskGroupCapacity | IntrinsicOp::TaskGroupAvailable => {
            let [gref] = found else {
                return Err(bad("async.task_group query takes (&AsyncTaskGroup)"));
            };
            let ok_grp = matches!(
                tys.get(*gref),
                Some(TyKind::Ref { pointee, .. })
                    if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::AsyncTaskGroup)))
            );
            if !ok_grp {
                return Err(bad("async.task_group query requires &AsyncTaskGroup"));
            }
            if !matches!(tys.get(dest_ty), Some(TyKind::Int(IntTy::I64))) {
                return Err(bad("async.task_group query destination must be i64"));
            }
            Ok((vec![*gref], dest_ty))
        }
        IntrinsicOp::TaskTryReserve => {
            if found.is_empty() || found.len() > 2 {
                return Err(bad(
                    "async.task_try_reserve takes (&mut AsyncTaskScope [, &AsyncTaskGroup])",
                ));
            }
            let sref = found[0];
            let Some(TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee: scope_pointee,
                ..
            }) = tys.get(sref)
            else {
                return Err(bad(
                    "async.task_try_reserve arg 0 must be &mut AsyncTaskScope",
                ));
            };
            let Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { region: scope_reg })) =
                tys.get(*scope_pointee)
            else {
                return Err(bad(
                    "async.task_try_reserve arg 0 must point to AsyncTaskScope",
                ));
            };
            if let Some(&gref) = found.get(1) {
                let ok_grp = matches!(
                    tys.get(gref),
                    Some(TyKind::Ref { pointee, .. })
                        if matches!(
                            tys.get(*pointee),
                            Some(TyKind::Opaque(OpaqueTy::AsyncTaskGroup))
                        )
                );
                if !ok_grp {
                    return Err(bad("async.task_try_reserve arg 1 must be &AsyncTaskGroup"));
                }
            }
            let dest_ok = matches!(
                tys.get(dest_ty),
                Some(TyKind::Adt { adt, args })
                    if tys.is_option_adt(*adt)
                        && tys
                            .get_args(*args)
                            .and_then(|g| g.tys.first().copied())
                            .and_then(|inner| tys.get(inner))
                            .is_some_and(|k| matches!(
                                k,
                                TyKind::Opaque(OpaqueTy::AsyncTaskReservation { region, .. })
                                    if *region == *scope_reg
                            ))
            );
            if !dest_ok {
                return Err(bad(
                    "async.task_try_reserve destination must be Option<AsyncTaskReservation<@s, T>> matching scope region",
                ));
            }
            Ok((found.to_vec(), dest_ty))
        }
        IntrinsicOp::TaskReserveStart => {
            let [sref, res_ty, closure_ty] = found else {
                return Err(bad(
                    "async.task_reserve_start takes (&mut AsyncTaskScope, AsyncTaskReservation, closure)",
                ));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee: scope_pointee,
                ..
            }) = tys.get(*sref)
            else {
                return Err(bad(
                    "async.task_reserve_start arg 0 must be &mut AsyncTaskScope",
                ));
            };
            let Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { region: scope_reg })) =
                tys.get(*scope_pointee)
            else {
                return Err(bad(
                    "async.task_reserve_start arg 0 must point to AsyncTaskScope",
                ));
            };
            let Some(TyKind::Opaque(OpaqueTy::AsyncTaskReservation {
                region: res_reg,
                result: res_result,
            })) = tys.get(*res_ty)
            else {
                return Err(bad(
                    "async.task_reserve_start arg 1 must be AsyncTaskReservation",
                ));
            };
            if *res_reg != *scope_reg {
                return Err(bad(
                    "async.task_reserve_start reservation scope region does not match target AsyncTaskScope (`zil_async.md §4.5`)",
                ));
            }
            let Some(TyKind::Closure { def, args }) = tys.get(*closure_ty) else {
                return Err(bad(
                    "async.task_reserve_start requires a zero-argument closure",
                ));
            };
            let Some(cdef) = tys.closure(*def) else {
                return Err(bad("async.task_reserve_start closure definition missing"));
            };
            if !cdef.params.is_empty() {
                return Err(bad(
                    "async.task_reserve_start closure must take no parameters",
                ));
            }
            let ret_ty = tys.subst_lookup(cdef.result, *args).unwrap_or(cdef.result);
            let Some(TyKind::Opaque(OpaqueTy::AsyncTask {
                region: task_reg,
                result: task_res,
            })) = tys.get(dest_ty)
            else {
                return Err(bad(
                    "async.task_reserve_start destination must be Task<@s, T>",
                ));
            };
            if *task_reg != *scope_reg {
                return Err(bad(
                    "async.task_reserve_start destination Task region does not match scope",
                ));
            }
            if !tys.same_erased_region(*task_res, ret_ty)
                || !tys.same_erased_region(*res_result, ret_ty)
            {
                return Err(bad(
                    "async.task_reserve_start result type does not match reservation and closure",
                ));
            }
            if tys.is_linear(*task_res) {
                return Err(bad("Task<@s, T> cannot have a Linear result type"));
            }
            Ok((vec![*sref, *res_ty, *closure_ty], dest_ty))
        }
        IntrinsicOp::AsyncSleepUntil => {
            let [deadline_ty] = found else {
                return Err(bad(
                    "async.sleep_until expects 1 argument (deadline_ns: u64)",
                ));
            };
            if *tys.kind(*deadline_ty) != TyKind::Int(IntTy::U64) {
                return Err(bad("async.sleep_until deadline_ns must be u64"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.sleep_until destination must be unit"));
            }
            Ok((vec![*deadline_ty], dest_ty))
        }
        IntrinsicOp::AsyncWaitI32 => {
            let [atom_ref, exp_ty] = found else {
                return Err(bad("async.wait_i32 expects 2 arguments (AtomicI32^, i32)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*atom_ref)
            else {
                return Err(bad("async.wait_i32 arg 0 must be AtomicI32^"));
            };
            if *tys.kind(*pointee)
                != TyKind::Opaque(OpaqueTy::SyncCell(super::ty::SyncCellKind::I32))
            {
                return Err(bad("async.wait_i32 arg 0 must point to AtomicI32"));
            }
            if *tys.kind(*exp_ty) != TyKind::Int(IntTy::I32) {
                return Err(bad("async.wait_i32 arg 1 must be i32"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.wait_i32 destination must be unit"));
            }
            Ok((vec![*atom_ref, *exp_ty], dest_ty))
        }
        IntrinsicOp::AsyncWakeI32 => {
            let [atom_ref, all_ty] = found else {
                return Err(bad("async.wake_i32 expects 2 arguments (AtomicI32^, bool)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*atom_ref)
            else {
                return Err(bad("async.wake_i32 arg 0 must be AtomicI32^"));
            };
            if *tys.kind(*pointee)
                != TyKind::Opaque(OpaqueTy::SyncCell(super::ty::SyncCellKind::I32))
            {
                return Err(bad("async.wake_i32 arg 0 must point to AtomicI32"));
            }
            if *tys.kind(*all_ty) != TyKind::Bool {
                return Err(bad("async.wake_i32 arg 1 must be bool"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.wake_i32 destination must be unit"));
            }
            Ok((vec![*atom_ref, *all_ty], dest_ty))
        }
        IntrinsicOp::AsyncWaitI64 => {
            let [atom_ref, exp_ty] = found else {
                return Err(bad("async.wait_i64 expects 2 arguments (AtomicI64^, i64)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*atom_ref)
            else {
                return Err(bad("async.wait_i64 arg 0 must be AtomicI64^"));
            };
            if *tys.kind(*pointee)
                != TyKind::Opaque(OpaqueTy::SyncCell(super::ty::SyncCellKind::I64))
            {
                return Err(bad("async.wait_i64 arg 0 must point to AtomicI64"));
            }
            if *tys.kind(*exp_ty) != TyKind::Int(IntTy::I64) {
                return Err(bad("async.wait_i64 arg 1 must be i64"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.wait_i64 destination must be unit"));
            }
            Ok((vec![*atom_ref, *exp_ty], dest_ty))
        }
        IntrinsicOp::AsyncWakeI64 => {
            let [atom_ref, all_ty] = found else {
                return Err(bad("async.wake_i64 expects 2 arguments (AtomicI64^, bool)"));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*atom_ref)
            else {
                return Err(bad("async.wake_i64 arg 0 must be AtomicI64^"));
            };
            if *tys.kind(*pointee)
                != TyKind::Opaque(OpaqueTy::SyncCell(super::ty::SyncCellKind::I64))
            {
                return Err(bad("async.wake_i64 arg 0 must point to AtomicI64"));
            }
            if *tys.kind(*all_ty) != TyKind::Bool {
                return Err(bad("async.wake_i64 arg 1 must be bool"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.wake_i64 destination must be unit"));
            }
            Ok((vec![*atom_ref, *all_ty], dest_ty))
        }
        IntrinsicOp::AsyncTaskScopeEpoch => {
            let [tref] = found else {
                return Err(bad(
                    "async.task_scope_epoch expects 1 argument (Task<@s, T>^)",
                ));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*tref)
            else {
                return Err(bad("async.task_scope_epoch arg 0 must be Task<@s, T>^"));
            };
            if !matches!(
                tys.get(*pointee),
                Some(TyKind::Opaque(OpaqueTy::AsyncTask { .. }))
            ) {
                return Err(bad(
                    "async.task_scope_epoch arg 0 must point to Task<@s, T>",
                ));
            }
            if *tys.kind(dest_ty) != TyKind::Int(IntTy::I32) {
                return Err(bad("async.task_scope_epoch destination must be i32"));
            }
            Ok((vec![*tref], dest_ty))
        }
        IntrinsicOp::AsyncWaitTaskScope => {
            let [tref, ep_ty] = found else {
                return Err(bad(
                    "async.wait_task_scope expects 2 arguments (Task<@s, T>^, i32)",
                ));
            };
            let Some(TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            }) = tys.get(*tref)
            else {
                return Err(bad("async.wait_task_scope arg 0 must be Task<@s, T>^"));
            };
            if !matches!(
                tys.get(*pointee),
                Some(TyKind::Opaque(OpaqueTy::AsyncTask { .. }))
            ) {
                return Err(bad("async.wait_task_scope arg 0 must point to Task<@s, T>"));
            }
            if *tys.kind(*ep_ty) != TyKind::Int(IntTy::I32) {
                return Err(bad("async.wait_task_scope arg 1 must be i32"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.wait_task_scope destination must be unit"));
            }
            Ok((vec![*tref, *ep_ty], dest_ty))
        }
        IntrinsicOp::AsyncIoWait => {
            let [fd_ty, ev_ty] = found else {
                return Err(bad(
                    "async.io_wait expects 2 arguments (fd: i64, events: i32)",
                ));
            };
            if *tys.kind(*fd_ty) != TyKind::Int(IntTy::I64) {
                return Err(bad("async.io_wait arg 0 (fd) must be i64"));
            }
            if *tys.kind(*ev_ty) != TyKind::Int(IntTy::I32) {
                return Err(bad("async.io_wait arg 1 (events) must be i32"));
            }
            if *tys.kind(dest_ty) != TyKind::Int(IntTy::I32) {
                return Err(bad("async.io_wait destination must be i32"));
            }
            Ok((vec![*fd_ty, *ev_ty], dest_ty))
        }
        IntrinsicOp::AsyncIoClose => {
            let [fd_ty] = found else {
                return Err(bad("async.io_close expects 1 argument (fd: i64)"));
            };
            if *tys.kind(*fd_ty) != TyKind::Int(IntTy::I64) {
                return Err(bad("async.io_close arg 0 (fd) must be i64"));
            }
            if *tys.kind(dest_ty) != TyKind::Unit {
                return Err(bad("async.io_close destination must be unit"));
            }
            Ok((vec![*fd_ty], dest_ty))
        }
    }
}

/// Stable diagnostic name of each intrinsic. Exhaustive.
pub const fn intrinsic_name(op: IntrinsicOp) -> &'static str {
    match op {
        IntrinsicOp::MutexCreate => "mutex.create",
        IntrinsicOp::MutexLock => "mutex.lock",
        IntrinsicOp::MutexValue => "mutex.value",
        IntrinsicOp::MutexUnlock => "mutex.unlock",
        IntrinsicOp::SyncInit => "sync.init",
        IntrinsicOp::SyncLoad => "sync.load",
        IntrinsicOp::SyncStore => "sync.store",
        IntrinsicOp::SyncFetchAdd => "sync.fetch_add",
        IntrinsicOp::SyncCompareExchange => "sync.compare_exchange",
        IntrinsicOp::BoxDynCreate => "box_new",
        IntrinsicOp::ScopedCallback => "scoped_callback",
        IntrinsicOp::SyncLoadOrdered(_) => "sync.load_ordered",
        IntrinsicOp::SyncStoreOrdered(_) => "sync.store_ordered",
        IntrinsicOp::SyncFetchAddOrdered(_) => "sync.fetch_add_ordered",
        IntrinsicOp::SyncExchangeOrdered(_) => "sync.exchange_ordered",
        IntrinsicOp::SyncCompareExchangeOrdered { .. } => "sync.compare_exchange_ordered",
        IntrinsicOp::CNull => "c_null",
        IntrinsicOp::CCallback => "c_callback",
        IntrinsicOp::ScopeArenaNew { .. } => "scope.arena_new",
        IntrinsicOp::ScopeArenaReset => "scope.arena_reset",
        IntrinsicOp::ScopePlace { .. } => "scope.place",
        IntrinsicOp::ScopeTryPlace { .. } => "scope.try_place",
        IntrinsicOp::PoolNew => "pool.new",
        IntrinsicOp::PoolPut => "pool.put",
        IntrinsicOp::PoolGet {
            mutability: Mutability::Shared,
        } => "pool.get",
        IntrinsicOp::PoolGet {
            mutability: Mutability::Exclusive,
        } => "pool.get_mut",
        IntrinsicOp::PoolRemove => "pool.remove",
        IntrinsicOp::PoolLen => "pool.len",
        IntrinsicOp::ScopeMergeBegin { .. } => "scope.merge_begin",
        IntrinsicOp::ScopeMergeCommit { .. } => "scope.merge_commit",
        IntrinsicOp::ScopeMergeRollback { .. } => "scope.merge_rollback",
        IntrinsicOp::CellNew => "cell.new",
        IntrinsicOp::CellGet => "cell.get",
        IntrinsicOp::CellSet => "cell.set",
        IntrinsicOp::CellReplace => "cell.replace",
        IntrinsicOp::YieldNow => "async.yield_now",
        IntrinsicOp::VecNew => "vec.new",
        IntrinsicOp::VecLen => "vec.len",
        IntrinsicOp::VecCapacity => "vec.capacity",
        IntrinsicOp::VecReserve => "vec.reserve",
        IntrinsicOp::VecPush => "vec.push",
        IntrinsicOp::VecTryPush => "vec.try_push",
        IntrinsicOp::VecPop => "vec.pop",
        IntrinsicOp::VecTruncate => "vec.truncate",
        IntrinsicOp::VecBorrow {
            mutability: Mutability::Shared,
        } => "vec.at",
        IntrinsicOp::VecBorrow {
            mutability: Mutability::Exclusive,
        } => "vec.at_mut",
        IntrinsicOp::VecSlice {
            mutability: Mutability::Shared,
        } => "vec.as_slice",
        IntrinsicOp::VecSlice {
            mutability: Mutability::Exclusive,
        } => "vec.as_mut_slice",
        IntrinsicOp::VecIntoIter => "vec.into_iter",
        IntrinsicOp::VecIntoIterNext => "vec.into_iter_next",
        IntrinsicOp::VecIntoIterLen => "vec.into_iter_len",
        IntrinsicOp::TaskScopeNew => "async.task_scope_new",
        IntrinsicOp::TaskScopeWait => "async.task_scope_wait",
        IntrinsicOp::TaskScopeCancelWait => "async.task_scope_cancel_wait",
        IntrinsicOp::GoSpawn => "async.go_spawn",
        IntrinsicOp::TaskWait => "async.task_wait",
        IntrinsicOp::TaskCancel => "async.task_cancel",
        IntrinsicOp::SelectRace => "async.select_race",
        IntrinsicOp::AsyncIsCancelled => "async.is_cancelled",
        IntrinsicOp::TaskIsReady => "async.task_is_ready",
        IntrinsicOp::AsyncBlocking => "async.blocking",
        IntrinsicOp::TaskGroupNew => "async.task_group_new",
        IntrinsicOp::TaskGroupCapacity => "async.task_group_capacity",
        IntrinsicOp::TaskGroupAvailable => "async.task_group_available",
        IntrinsicOp::TaskTryReserve => "async.task_try_reserve",
        IntrinsicOp::TaskReserveStart => "async.task_reserve_start",
        IntrinsicOp::AsyncSleepUntil => "async.sleep_until",
        IntrinsicOp::AsyncWaitI32 => "async.wait_i32",
        IntrinsicOp::AsyncWakeI32 => "async.wake_i32",
        IntrinsicOp::AsyncWaitI64 => "async.wait_i64",
        IntrinsicOp::AsyncWakeI64 => "async.wake_i64",
        IntrinsicOp::AsyncTaskScopeEpoch => "async.task_scope_epoch",
        IntrinsicOp::AsyncWaitTaskScope => "async.wait_task_scope",
        IntrinsicOp::AsyncIoWait => "async.io_wait",
        IntrinsicOp::AsyncIoClose => "async.io_close",
        IntrinsicOp::TryJoin => "async.try_join",
        IntrinsicOp::SerialExecNew => "async.serial_exec_new",
    }
}
