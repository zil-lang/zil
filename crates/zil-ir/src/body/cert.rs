//! Certificate schema. Produced by the solver, always untrusted.
//!
//! Claims are stated over IR places, not over any kernel-internal numbering,
//! so the checker builds its own tracking table and rejects unknown places.
//! A place the certificate does not mention is read as the weakest state;
//! that is sound, never more permissive.

use super::ids::{BlockId, FnId, Local, ScopeId};
use super::place::Place;
use super::source_map::OpLocation;

/// Initialization claim of one place at a block entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InitClaim {
    Init,
    Uninit,
    /// Initialized on some paths only. Any use requiring either state fails.
    Maybe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceInit {
    pub place: Place,
    pub state: InitClaim,
}

/// The creation site of a loan. Loan places and kinds are derived by the
/// checker from the IR at the site; a claim cannot restate them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoanOrigin {
    /// Storage outside this body (parameters, captures, their pointees).
    External,
    /// External storage parameterized by the n-th region parameter of this body.
    Region(u32),
    /// The `Ref`/`Describe` assignment at this location.
    At(OpLocation),
}

/// `holder` may carry the loan created at `origin` (a may-fact: the checker
/// requires every carried loan to be claimed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoanClaim {
    pub holder: Local,
    pub origin: LoanOrigin,
}

/// The active variant (Enum) or arm (error union: 1 = success) of a place
/// is known on every path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantClaim {
    pub place: Place,
    pub variant: u32,
}

/// `local` holds the tag of `place` and neither changed since it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagClaim {
    pub local: Local,
    pub place: Place,
}

/// The declared drop flag `flag` equals "`place` is fully initialized" on
/// every path. Must name a declaration of the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlagClaim {
    pub flag: Local,
    pub place: Place,
}

/// Locals `left` and `right` are proven unequal (`left != right`) on every path
/// reaching this block entry (`zil_scope.md §4.2, §4.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NeqClaim {
    pub left: Local,
    pub right: Local,
}

/// Flow-sensitive compile-time scope identity (`zil_scope.md §3.4`, `zil-check.md` B1–B2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeIdentity {
    /// External scope parameter `@s` from the enclosing function signature.
    Param(u32),
    /// Lexical or iteration scope entered via `ScopeEnter(scope)`.
    Lexical(ScopeId),
    /// Fresh scope instance created at `loc` (`ScopeArenaNew`, `PoolNew`, or call returning `struct @S` / `Pool`).
    Instance(OpLocation),
}

/// `place` owns scope identity `identity` on every path reaching this block entry (`zil_scope.md §3.4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeOwnerClaim {
    pub place: Place,
    pub identity: ScopeIdentity,
}

/// `holder` carries a scope pointer or key bound to `identity` on every path reaching this block entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PtrScopeClaim {
    pub holder: Local,
    pub identity: ScopeIdentity,
}

/// `lane` is an active merge-block sub-scope whose direct parent is `parent` (`zil_scope.md §8.2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MergeParentClaim {
    pub lane: ScopeIdentity,
    pub parent: ScopeIdentity,
}

/// Entry invariant of one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockInvariant {
    pub block: BlockId,
    pub init: Vec<PlaceInit>,
    pub variants: Vec<VariantClaim>,
    pub tags: Vec<TagClaim>,
    pub flags: Vec<FlagClaim>,
    pub loans: Vec<LoanClaim>,
    pub neq: Vec<NeqClaim>,
    pub scope_owners: Vec<ScopeOwnerClaim>,
    pub ptr_scopes: Vec<PtrScopeClaim>,
    pub live_scopes: Vec<ScopeIdentity>,
    pub merge_parents: Vec<MergeParentClaim>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionCertificate {
    pub function: FnId,
    /// By default join points and loop heads; any block may be listed.
    /// Blocks without an invariant derive their state from their unique
    /// predecessor; a join block without one is a missing claim.
    pub invariants: Vec<BlockInvariant>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Certificate {
    pub functions: Vec<FunctionCertificate>,
}
