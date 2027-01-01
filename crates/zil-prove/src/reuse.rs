//! Incremental Proof Reuse Engine: Goal Identity, Per-Owner Dependency Slicing,
//! Replayable Evidence Wire Codec, and Trust-Isolated Proof Caches.
//!
//! Core soundness invariants:
//! 1. **Goal + Context Keying (NEVER raw SMT text or top-level `Proved`)**:
//!    Every cached proof artifact is keyed by a domain-separated [`ProofCacheKey`]
//!    combining [`ProofGoalKey`] `(owner_def, program_point, obligation_kind, path_id, exit_phase)`
//!    with [`ProofValueContext`] `(canonical_vc_fp, premise_fp, pointer_width, kernel_version,
//!    encoder_version, dependency_slice_fp)`.
//! 2. **Strict Trust Isolation**:
//!    - `--strict` requests NEVER accept cached [`CachedProofArtifact::SmtTrusted`] verdicts;
//!      they count a strict trust rejection (`vc_strict_trust_rejections`) and re-prove fresh
//!      via `cvc5 --produce-proofs`.
//!    - Replaying [`CachedProofArtifact::AletheProof`] ALWAYS checks `expected_asserts_fp`
//!      AND re-runs full semantic [`crate::alethe::verify_alethe_proof`] against live `vc`
//!      assertions (evicting & re-solving on any mismatch).
//!    - Cross-process persistence (`encode_replayable_artifact` / `decode_replayable_artifact`)
//!      ONLY permits independently checkable artifacts (`AletheProof`, `LeanExternal`) and
//!      UNCONDITIONALLY REFUSES `SmtTrusted` and serialized `SAT(H)` flags.
//! 3. **Per-Owner Dependency Slicing & Cutoff**:
//!    - Contract-only edges (`is_contract_only = true`) bind ONLY public statements/contracts
//!      (`#lemma` signatures/requires/ensures, callee `#spec` contracts, `#axiom`, `#inv`,
//!      `#protocol`), EXCLUDING private `#proof` bodies and private non-inlined implementations.
//!    - Implementation edges (`is_contract_only = false`) bind unfolded `#model` transitive
//!      closures, owner's own Body IR, pure-inlined callees, owner's private `#proof`/`#invariant`/
//!      `#assert`, `stable` scopes, domain host writers, reachable `dyn` trait impls, and
//!      target `pointer_width`.

use crate::lean_comparator::{LeanProofReceipt, live_lean_version};
use crate::ledger::{ObligationStatus, ProofPolicy};
use crate::protocol::{
    collect_host_written_scopes, compute_may_suspend_fns, extract_domain_read_footprint,
};
use crate::smt::{SmtSolver, SmtVc, VacuityStatus};
use crate::spec_ir::{
    AstControlStep, AstNeighborHint, FnFormalStmtRecord, SpecModule, TraitContract,
};
use crate::sym_exec::{
    callee_param_is_readonly_shared, callee_param_written_fields, find_closure_ir_fn,
};
use crate::verify::{resolve_ir_function, split_path_segments};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;
use zil_base::{Fingerprint, FingerprintBuilder};
use zil_ir::body::{
    AdtDef, AdtId, AdtKind, AggregateKind, ArgsId, BinOp, Callee, ClosureCallMode, ClosureId,
    ClosureKind, ConstValue, DynId, DynImpl, FloatTy, FnId, FnRole, FnSig, ForeignAbi,
    ForeignCallbackRole, ForeignDecl, Function, InstructionKind, IntTy, IntrinsicOp, MemoryOrder,
    Module as IrModule, Mutability, OpaqueTy, Operand, Place, PlaceRoot, Projection, Region,
    ResumeMode, Rvalue, ScopeAccessContract, ScopeAddr, ScopeExit, StateContractClause,
    SyncCellKind, Terminator, TrapKind, TyId, TyKind, UnOp,
};
use zil_syntax::formal::{
    AfterClause, AfterPhase, AxiomDecl, FormalBinOp, FormalClause, FormalExpr, FormalQuant,
    FormalStmtNode, FormalUnOp, GhostStmt, InvDecl, LawDecl, LemmaDecl, ModelFnDecl, ProofDecl,
    ProofStep, ProtocolDecl, SpecDecl,
};

/// Wire & cache ABI version; bumped whenever key layout or wire schema changes.
pub const PROOF_CACHE_ABI_VERSION: u32 = 1;
/// Proof kernel & semantic Alethe/Lean checker version; bumped when verification rules change.
pub const PROOF_KERNEL_VERSION: u32 = 1;
/// SMT / Typed Logic IR encoder version; bumped when VC encoding semantics change.
pub const PROOF_ENCODER_VERSION: u32 = 6;
/// Formal language / specification semantic version; bumped whenever proof semantics change.
pub const PROOF_SEMANTIC_VERSION: u32 = 6;

const WIRE_MAGIC: &[u8; 12] = b"ZILP_CACHE\0\0";
const WIRE_TAG_ALETHE: u8 = 1;
const WIRE_TAG_LEAN: u8 = 2;
const WIRE_TAG_SMT_TRUSTED_FORBIDDEN: u8 = 3;

/// Provenance of a proof obligation result in the current verification run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProofOrigin {
    /// Freshly discharged by solver / kernel / external Lean in this run.
    #[default]
    Fresh,
    /// Discharged by re-verifying cached replayable evidence (or trusted in-memory session hit).
    Replayed,
    /// Obligation ended in an uncovered state (`Unproved`/`Unsupported`/`Unknown`/`Truncated`).
    Uncovered,
}

impl ProofOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "Fresh",
            Self::Replayed => "Replayed",
            Self::Uncovered => "Uncovered",
        }
    }
}

/// Honest, auditable accounting of fresh solves, replayed evidence, rejections, and revocations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProofReuseStats {
    pub vc_fresh_solves: usize,
    pub vc_replayed_alethe: usize,
    pub vc_replayed_smt_trusted: usize,
    pub vc_uncovered: usize,
    pub vc_replay_rejections: usize,
    pub vc_strict_trust_rejections: usize,
    pub lean_fresh_runs: usize,
    pub lean_replayed_receipts: usize,
    pub lean_replay_rejections: usize,
    pub revoked_obligations: usize,
}

impl ProofReuseStats {
    pub fn merge(&mut self, other: &Self) {
        self.vc_fresh_solves += other.vc_fresh_solves;
        self.vc_replayed_alethe += other.vc_replayed_alethe;
        self.vc_replayed_smt_trusted += other.vc_replayed_smt_trusted;
        self.vc_uncovered += other.vc_uncovered;
        self.vc_replay_rejections += other.vc_replay_rejections;
        self.vc_strict_trust_rejections += other.vc_strict_trust_rejections;
        self.lean_fresh_runs += other.lean_fresh_runs;
        self.lean_replayed_receipts += other.lean_replayed_receipts;
        self.lean_replay_rejections += other.lean_replay_rejections;
        self.revoked_obligations += other.revoked_obligations;
    }
}

/// Semantic identity of a single proof obligation goal (never a raw SMT text snippet).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProofGoalKey {
    pub owner_def: String,
    pub program_point: String,
    pub obligation_kind: String,
    pub path_id: String,
    pub exit_phase: String,
}

/// Full semantic value context for a proof goal, including target width, policy, versions,
/// and the owner's dependency slice fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProofValueContext {
    pub canonical_vc_fp: Fingerprint,
    pub premise_fp: Fingerprint,
    pub pointer_width: u32,
    pub solver: SmtSolver,
    pub strict: bool,
    pub kernel_version: u32,
    pub encoder_version: u32,
    pub dependency_slice_fp: Fingerprint,
}

/// Domain-separated cache key for a single proof obligation evidence slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProofCacheKey(pub Fingerprint);

impl ProofCacheKey {
    /// Derives the domain-separated evidence-slot key from `goal` and `ctx`.
    ///
    /// Notice: `strict` and `solver` are enforced as *trust-policy admission checks* on the
    /// retrieved [`CachedProofArtifact`] rather than partitioning the slot key. This ensures:
    /// - A `--strict` request hitting a prior non-strict `SmtTrusted` entry explicitly rejects
    ///   it (`vc_strict_trust_rejections += 1`) and upgrades the slot to a checked `AletheProof`.
    /// - A non-strict request can safely replay a stronger independently checked `AletheProof`.
    /// - A non-strict request with a different solver or solver version rejects mismatched
    ///   `SmtTrusted` and solves fresh.
    pub fn from_goal_and_context(goal: &ProofGoalKey, ctx: &ProofValueContext) -> Self {
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.prove.cache_key.v1");
        fp_write_u32(&mut b, PROOF_CACHE_ABI_VERSION);
        fp_write_u32(&mut b, PROOF_SEMANTIC_VERSION);
        fp_write_str(&mut b, &goal.owner_def);
        fp_write_str(&mut b, &goal.program_point);
        fp_write_str(&mut b, &goal.obligation_kind);
        fp_write_str(&mut b, &goal.path_id);
        fp_write_str(&mut b, &goal.exit_phase);
        fp_write_fp(&mut b, ctx.canonical_vc_fp);
        fp_write_fp(&mut b, ctx.premise_fp);
        fp_write_u32(&mut b, normalize_pointer_width(ctx.pointer_width));
        fp_write_u32(&mut b, ctx.kernel_version);
        fp_write_u32(&mut b, ctx.encoder_version);
        fp_write_fp(&mut b, ctx.dependency_slice_fp);
        Self(b.digest())
    }

    /// Derives a policy-qualified key additionally binding `ctx.solver` and `ctx.strict`.
    pub fn with_policy(goal: &ProofGoalKey, ctx: &ProofValueContext) -> Self {
        let base = Self::from_goal_and_context(goal, ctx);
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.prove.cache_key.policy.v1");
        fp_write_fp(&mut b, base.0);
        fp_write_str(&mut b, ctx.solver.name());
        fp_write_bool(&mut b, ctx.strict);
        Self(b.digest())
    }

    /// Derives a complete v3 content key binding [`ProofPolicy`], optional `#spec` `block_id`,
    /// pointer width, bound proposition + dependency slice fingerprint, kernel/encoder/semantic
    /// versions, and strictness — NEVER packing unrelated workspace files into the key.
    pub fn from_goal_context_and_policy(
        goal: &ProofGoalKey,
        ctx: &ProofValueContext,
        policy: ProofPolicy,
        block_id: Option<usize>,
    ) -> Self {
        let base = Self::from_goal_and_context(goal, ctx);
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.prove.cache_key.v3");
        fp_write_fp(&mut b, base.0);
        fp_write_str(&mut b, policy.as_str());
        fp_write_bool(&mut b, ctx.strict || policy.is_strict());
        match block_id {
            Some(id) => {
                b.update(&[1]);
                b.update(&(id as u64).to_le_bytes());
            }
            None => b.update(&[0]),
        }
        Self(b.digest())
    }
}

/// One observed dependency edge recorded for a proof owner.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ObservedProofDep {
    pub producer_name: String,
    pub is_contract_only: bool,
    pub observed_fp: Fingerprint,
}

/// Complete observed proof goal record emitted with every `ProvedModule`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedProofGoal {
    pub owner_def: String,
    pub goal_key: ProofGoalKey,
    pub contract_fp: Fingerprint,
    pub result_fp: Fingerprint,
    pub dependency_slice_fp: Fingerprint,
    pub deps: Vec<ObservedProofDep>,
    pub status: ObligationStatus,
    pub origin: ProofOrigin,
}

/// Cached proof artifact stored in a [`ProofReuseCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CachedProofArtifact {
    /// Independently re-verifiable Alethe proof script produced by `cvc5 --produce-proofs`.
    AletheProof {
        proof_text: String,
        expected_asserts_fp: Fingerprint,
        retried_no_arith_rewrite: bool,
    },
    /// Session-local unchecked SMT solver verdict (NEVER persisted across processes and
    /// NEVER accepted by `--strict` requests).
    SmtTrusted {
        solver: SmtSolver,
        solver_version: String,
        vacuity: VacuityStatus,
    },
    /// External Lean 4 proof receipt.
    ///
    /// Soundness rule: same-process [`SessionProofCache`] may replay receipts produced by this
    /// process's own live `lean` execution, whereas untrusted cross-process disk caches MUST
    /// NEVER trust a persisted receipt's `exit_code` / `used_axioms` without re-invoking the
    /// live `lean` binary.
    LeanExternal {
        receipt: LeanProofReceipt,
        lean_version: String,
    },
}

impl CachedProofArtifact {
    /// Returns `true` ONLY for artifacts that contain a self-contained proof object checked
    /// step-by-step in-process against the live VC (i.e. `AletheProof`).
    ///
    /// Returns `false` for `SmtTrusted` (never persisted) AND `LeanExternal` (cross-process
    /// disk receipts cannot be trusted on `exit_code`/digest alone without re-running `lean`).
    pub const fn is_disk_replayable_without_live_recheck(&self) -> bool {
        matches!(self, Self::AletheProof { .. })
    }
}

/// Error returned by the deterministic cross-process replay wire codec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofWireError {
    /// Attempted to encode or decode a non-replayable artifact (e.g., `SmtTrusted`).
    NonReplayableArtifact(&'static str),
    BadMagic,
    UnsupportedAbiVersion {
        expected: u32,
        actual: u32,
    },
    UnsupportedKernelVersion {
        expected: u32,
        actual: u32,
    },
    UnsupportedEncoderVersion {
        expected: u32,
        actual: u32,
    },
    ChecksumMismatch,
    UnexpectedEof,
    InvalidTag(u8),
    InvalidBool(u8),
    InvalidUtf8,
    TrailingBytes,
}

impl std::fmt::Display for ProofWireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonReplayableArtifact(msg) => write!(f, "non-replayable proof artifact: {msg}"),
            Self::BadMagic => write!(f, "invalid proof cache wire magic"),
            Self::UnsupportedAbiVersion { expected, actual } => write!(
                f,
                "proof cache ABI version mismatch: expected {expected}, got {actual}"
            ),
            Self::UnsupportedKernelVersion { expected, actual } => write!(
                f,
                "proof cache kernel version mismatch: expected {expected}, got {actual}"
            ),
            Self::UnsupportedEncoderVersion { expected, actual } => write!(
                f,
                "proof cache encoder version mismatch: expected {expected}, got {actual}"
            ),
            Self::ChecksumMismatch => write!(f, "proof cache wire SHA-256 checksum mismatch"),
            Self::UnexpectedEof => write!(f, "unexpected end of proof cache wire payload"),
            Self::InvalidTag(tag) => write!(f, "invalid proof cache artifact tag {tag}"),
            Self::InvalidBool(v) => write!(f, "invalid boolean byte {v} in proof cache wire"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in proof cache wire"),
            Self::TrailingBytes => write!(f, "unexpected trailing bytes in proof cache wire"),
        }
    }
}

/// Deterministically serializes ONLY independently replayable artifacts (`AletheProof` and
/// `LeanExternal`) into a self-checksummed binary wire blob.
///
/// Unconditionally refuses [`CachedProofArtifact::SmtTrusted`].
pub fn encode_replayable_artifact(
    artifact: &CachedProofArtifact,
) -> Result<Vec<u8>, ProofWireError> {
    let mut out = Vec::new();
    out.extend_from_slice(WIRE_MAGIC);
    wire_write_u32(&mut out, PROOF_CACHE_ABI_VERSION);
    wire_write_u32(&mut out, PROOF_KERNEL_VERSION);
    wire_write_u32(&mut out, PROOF_ENCODER_VERSION);

    match artifact {
        CachedProofArtifact::SmtTrusted { .. } => {
            return Err(ProofWireError::NonReplayableArtifact(
                "SmtTrusted verdicts are session-local only and cannot be serialized across processes",
            ));
        }
        CachedProofArtifact::AletheProof {
            proof_text,
            expected_asserts_fp,
            retried_no_arith_rewrite,
        } => {
            out.push(WIRE_TAG_ALETHE);
            wire_write_str(&mut out, proof_text);
            out.extend_from_slice(&expected_asserts_fp.0);
            out.push(u8::from(*retried_no_arith_rewrite));
        }
        CachedProofArtifact::LeanExternal {
            receipt,
            lean_version,
        } => {
            out.push(WIRE_TAG_LEAN);
            wire_write_str(&mut out, lean_version);
            wire_write_str(&mut out, &receipt.theorem_name);
            wire_write_str(&mut out, &receipt.checked_statement);
            wire_write_str(&mut out, &receipt.checked_defs_fp);
            wire_write_str(&mut out, &receipt.checked_file_sha256);
            wire_write_u64(&mut out, receipt.used_axioms.len() as u64);
            for ax in &receipt.used_axioms {
                wire_write_str(&mut out, ax);
            }
            out.extend_from_slice(&receipt.exit_code.to_le_bytes());
            out.push(u8::from(receipt.executed_lean_binary));
        }
    }

    let checksum = Fingerprint::of(&out);
    out.extend_from_slice(&checksum.0);
    Ok(out)
}

/// Decodes and integrity-checks a cross-process replayable artifact wire blob.
///
/// Rejects corrupted checksums, version mismatches, truncated/trailing data, and any
/// non-replayable `SmtTrusted` tag.
pub fn decode_replayable_artifact(bytes: &[u8]) -> Result<CachedProofArtifact, ProofWireError> {
    if bytes.len() < WIRE_MAGIC.len() + 12 + 1 + 32 {
        return Err(ProofWireError::UnexpectedEof);
    }
    let payload_len = bytes.len() - 32;
    let (payload, trailer) = bytes.split_at(payload_len);
    let expected_sum = Fingerprint::of(payload);
    if trailer != expected_sum.0 {
        return Err(ProofWireError::ChecksumMismatch);
    }

    let mut cursor = payload;
    let magic = wire_read_exact(&mut cursor, WIRE_MAGIC.len())?;
    if magic != WIRE_MAGIC {
        return Err(ProofWireError::BadMagic);
    }
    let abi_ver = wire_read_u32(&mut cursor)?;
    if abi_ver != PROOF_CACHE_ABI_VERSION {
        return Err(ProofWireError::UnsupportedAbiVersion {
            expected: PROOF_CACHE_ABI_VERSION,
            actual: abi_ver,
        });
    }
    let kernel_ver = wire_read_u32(&mut cursor)?;
    if kernel_ver != PROOF_KERNEL_VERSION {
        return Err(ProofWireError::UnsupportedKernelVersion {
            expected: PROOF_KERNEL_VERSION,
            actual: kernel_ver,
        });
    }
    let encoder_ver = wire_read_u32(&mut cursor)?;
    if encoder_ver != PROOF_ENCODER_VERSION {
        return Err(ProofWireError::UnsupportedEncoderVersion {
            expected: PROOF_ENCODER_VERSION,
            actual: encoder_ver,
        });
    }

    let tag = wire_read_u8(&mut cursor)?;
    let artifact = match tag {
        WIRE_TAG_ALETHE => {
            let proof_text = wire_read_str(&mut cursor)?;
            let fp_bytes = wire_read_exact(&mut cursor, 32)?;
            let mut arr = [0u8; 32];
            arr.copy_from_slice(fp_bytes);
            let retried_no_arith_rewrite = wire_read_bool(&mut cursor)?;
            CachedProofArtifact::AletheProof {
                proof_text,
                expected_asserts_fp: Fingerprint(arr),
                retried_no_arith_rewrite,
            }
        }
        WIRE_TAG_LEAN => {
            let lean_version = wire_read_str(&mut cursor)?;
            let theorem_name = wire_read_str(&mut cursor)?;
            let checked_statement = wire_read_str(&mut cursor)?;
            let checked_defs_fp = wire_read_str(&mut cursor)?;
            let checked_file_sha256 = wire_read_str(&mut cursor)?;
            let axiom_count = wire_read_u64(&mut cursor)?;
            let axiom_count_usize =
                usize::try_from(axiom_count).map_err(|_| ProofWireError::UnexpectedEof)?;
            if axiom_count_usize > cursor.len() {
                return Err(ProofWireError::UnexpectedEof);
            }
            let mut used_axioms = Vec::with_capacity(axiom_count_usize);
            for _ in 0..axiom_count_usize {
                used_axioms.push(wire_read_str(&mut cursor)?);
            }
            let exit_code = wire_read_i32(&mut cursor)?;
            let executed_lean_binary = wire_read_bool(&mut cursor)?;
            CachedProofArtifact::LeanExternal {
                receipt: LeanProofReceipt {
                    theorem_name,
                    checked_statement,
                    checked_defs_fp,
                    checked_file_sha256,
                    used_axioms,
                    exit_code,
                    executed_lean_binary,
                },
                lean_version,
            }
        }
        WIRE_TAG_SMT_TRUSTED_FORBIDDEN => {
            return Err(ProofWireError::NonReplayableArtifact(
                "SmtTrusted artifacts cannot be accepted across processes",
            ));
        }
        other => return Err(ProofWireError::InvalidTag(other)),
    };

    if !cursor.is_empty() {
        return Err(ProofWireError::TrailingBytes);
    }
    Ok(artifact)
}

/// Abstract proof reuse cache interface usable by both in-memory sessions and future
/// disk-backed `zil-driver` integrations without depending on `zil-db`.
pub trait ProofReuseCache: Sync {
    /// Returns `true` ONLY for trusted same-process in-memory session caches (e.g.
    /// [`SessionProofCache`]). Untrusted, cross-process, or disk-backed caches MUST return
    /// `false` (the default) so neither `get_premise_sat` nor `SmtTrusted` can ever bypass
    /// live verification on cache hits OR cache misses.
    fn is_in_memory_trusted(&self) -> bool {
        false
    }

    /// Looks up a cached VC artifact. The second tuple element (`in_memory_trusted`) is `true`
    /// ONLY for same-process in-memory trusted sessions and MUST be `false` for cross-process
    /// / disk-deserialized entries.
    fn get_vc(&self, key: ProofCacheKey) -> Option<(CachedProofArtifact, bool)>;
    fn put_vc(&self, key: ProofCacheKey, artifact: CachedProofArtifact);
    fn evict_vc(&self, key: ProofCacheKey);

    /// Looks up a previously confirmed `SAT(H)` premise check.
    /// ONLY trusted in-memory caches (`is_in_memory_trusted() == true`) may be consulted;
    /// cross-process caches MUST return `None`.
    fn get_premise_sat(&self, premise_key: Fingerprint) -> Option<VacuityStatus>;
    fn put_premise_sat(&self, premise_key: Fingerprint, status: VacuityStatus);

    fn get_lean(&self, key: Fingerprint) -> Option<LeanProofReceipt>;
    fn put_lean(&self, key: Fingerprint, receipt: LeanProofReceipt);
    fn evict_lean(&self, key: Fingerprint);

    /// Looks up a cached Lean receipt bound to an explicit live `lean_version` string
    /// (ensuring custom binary overrides check against the overridden binary's version).
    fn get_lean_for_version(
        &self,
        key: Fingerprint,
        _lean_version: &str,
    ) -> Option<LeanProofReceipt> {
        self.get_lean(key)
    }

    /// Stores a cached Lean receipt bound to an explicit live `lean_version` string.
    fn put_lean_for_version(
        &self,
        key: Fingerprint,
        receipt: LeanProofReceipt,
        _lean_version: &str,
    ) {
        self.put_lean(key, receipt);
    }

    /// Drains and returns the number of corrupted VC wire blobs evicted during `get_vc`
    /// since the last drain, so callers record them in `ProofReuseStats::vc_replay_rejections`.
    fn take_corrupt_vc_rejections(&self) -> usize {
        0
    }

    /// Drains and returns the number of corrupted Lean wire blobs evicted during `get_lean`
    /// since the last drain, so callers record them in `ProofReuseStats::lean_replay_rejections`.
    fn take_corrupt_lean_rejections(&self) -> usize {
        0
    }

    /// Optional previously proved goal snapshot for a module (used for honest `revoked_obligations`
    /// accounting across incremental edits within a session).
    fn get_module_goals(&self, _module_name: &str) -> Option<Vec<ObservedProofGoal>> {
        None
    }

    fn put_module_goals(&self, _module_name: &str, _goals: Vec<ObservedProofGoal>) {}
}

#[derive(Default)]
struct SessionCacheInner {
    vcs: BTreeMap<ProofCacheKey, CachedProofArtifact>,
    premises: BTreeMap<Fingerprint, VacuityStatus>,
    leans: BTreeMap<Fingerprint, LeanProofReceipt>,
    module_goals: BTreeMap<String, Vec<ObservedProofGoal>>,
}

/// Thread-safe in-memory session proof reuse cache (`in_memory_trusted = true`).
#[derive(Default)]
pub struct SessionProofCache {
    inner: RwLock<SessionCacheInner>,
}

impl SessionProofCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn vc_count(&self) -> usize {
        self.inner.read().map(|g| g.vcs.len()).unwrap_or(0)
    }

    pub fn premise_count(&self) -> usize {
        self.inner.read().map(|g| g.premises.len()).unwrap_or(0)
    }

    pub fn lean_count(&self) -> usize {
        self.inner.read().map(|g| g.leans.len()).unwrap_or(0)
    }

    pub fn vc_keys(&self) -> Vec<ProofCacheKey> {
        self.inner
            .read()
            .map(|g| g.vcs.keys().copied().collect())
            .unwrap_or_default()
    }

    pub fn lean_keys(&self) -> Vec<Fingerprint> {
        self.inner
            .read()
            .map(|g| g.leans.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Replaces an existing VC entry (useful for adversarial tampering tests).
    pub fn replace_vc_artifact(&self, key: ProofCacheKey, artifact: CachedProofArtifact) {
        if let Ok(mut g) = self.inner.write() {
            g.vcs.insert(key, artifact);
        }
    }

    /// Replaces an existing Lean receipt entry (useful for adversarial tampering tests).
    pub fn replace_lean_receipt(&self, key: Fingerprint, receipt: LeanProofReceipt) {
        if let Ok(mut g) = self.inner.write() {
            g.leans.insert(key, receipt);
        }
    }

    /// Exports all replayable artifacts (`AletheProof` and `LeanExternal`) through the binary
    /// cross-process wire codec into a fresh [`CrossProcessReplayCache`], intentionally dropping
    /// all session-only `SmtTrusted` entries and `SAT(H)` premise entries.
    pub fn export_cross_process_replay(&self) -> CrossProcessReplayCache {
        let replay = CrossProcessReplayCache::new();
        if let Ok(g) = self.inner.read() {
            for (&k, art) in &g.vcs {
                replay.put_vc(k, art.clone());
            }
            for (&k, rec) in &g.leans {
                replay.put_lean(k, rec.clone());
            }
        }
        replay
    }
}

impl ProofReuseCache for SessionProofCache {
    fn is_in_memory_trusted(&self) -> bool {
        true
    }

    fn get_vc(&self, key: ProofCacheKey) -> Option<(CachedProofArtifact, bool)> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.vcs.get(&key).cloned().map(|a| (a, true)))
    }

    fn put_vc(&self, key: ProofCacheKey, artifact: CachedProofArtifact) {
        if let Ok(mut g) = self.inner.write() {
            // Monotonic trust preservation: never downgrade a verified AletheProof to SmtTrusted.
            if matches!(artifact, CachedProofArtifact::SmtTrusted { .. })
                && matches!(
                    g.vcs.get(&key),
                    Some(CachedProofArtifact::AletheProof { .. })
                )
            {
                return;
            }
            g.vcs.insert(key, artifact);
        }
    }

    fn evict_vc(&self, key: ProofCacheKey) {
        if let Ok(mut g) = self.inner.write() {
            g.vcs.remove(&key);
        }
    }

    fn get_premise_sat(&self, premise_key: Fingerprint) -> Option<VacuityStatus> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.premises.get(&premise_key).copied())
    }

    fn put_premise_sat(&self, premise_key: Fingerprint, status: VacuityStatus) {
        // Never cache Vacuous or Unknown premise results.
        if status != VacuityStatus::Satisfiable {
            return;
        }
        if let Ok(mut g) = self.inner.write() {
            g.premises.insert(premise_key, status);
        }
    }

    fn get_lean(&self, key: Fingerprint) -> Option<LeanProofReceipt> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.leans.get(&key).cloned())
    }

    fn put_lean(&self, key: Fingerprint, receipt: LeanProofReceipt) {
        if let Ok(mut g) = self.inner.write() {
            g.leans.insert(key, receipt);
        }
    }

    fn evict_lean(&self, key: Fingerprint) {
        if let Ok(mut g) = self.inner.write() {
            g.leans.remove(&key);
        }
    }

    fn get_module_goals(&self, module_name: &str) -> Option<Vec<ObservedProofGoal>> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.module_goals.get(module_name).cloned())
    }

    fn put_module_goals(&self, module_name: &str, goals: Vec<ObservedProofGoal>) {
        if let Ok(mut g) = self.inner.write() {
            g.module_goals.insert(module_name.to_owned(), goals);
        }
    }
}

#[derive(Default)]
struct CrossProcessInner {
    vc_blobs: BTreeMap<ProofCacheKey, Vec<u8>>,
    lean_blobs: BTreeMap<Fingerprint, Vec<u8>>,
    rejected_non_replayable_puts: usize,
    corrupt_vc_rejections: usize,
    corrupt_lean_rejections: usize,
}

/// Cross-process wire-backed proof replay cache (`is_in_memory_trusted() == false`).
///
/// Every stored entry passes through [`encode_replayable_artifact`] / [`decode_replayable_artifact`]:
/// - `SmtTrusted` artifacts are refused on write and never returned on read.
/// - `get_premise_sat` ALWAYS returns `None`, forcing live anti-vacuity `SAT(H)` checking!
/// - Corrupted wire blobs are automatically evicted and reported via
///   [`ProofReuseCache::take_corrupt_vc_rejections`] / [`ProofReuseCache::take_corrupt_lean_rejections`].
#[derive(Default)]
pub struct CrossProcessReplayCache {
    inner: RwLock<CrossProcessInner>,
}

impl CrossProcessReplayCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn vc_blob_count(&self) -> usize {
        self.inner.read().map(|g| g.vc_blobs.len()).unwrap_or(0)
    }

    pub fn lean_blob_count(&self) -> usize {
        self.inner.read().map(|g| g.lean_blobs.len()).unwrap_or(0)
    }

    pub fn rejected_non_replayable_puts(&self) -> usize {
        self.inner
            .read()
            .map(|g| g.rejected_non_replayable_puts)
            .unwrap_or(0)
    }

    pub fn insert_raw_vc_blob(&self, key: ProofCacheKey, bytes: Vec<u8>) {
        if let Ok(mut g) = self.inner.write() {
            g.vc_blobs.insert(key, bytes);
        }
    }

    pub fn insert_raw_lean_blob(&self, key: Fingerprint, bytes: Vec<u8>) {
        if let Ok(mut g) = self.inner.write() {
            g.lean_blobs.insert(key, bytes);
        }
    }
}

impl ProofReuseCache for CrossProcessReplayCache {
    fn get_vc(&self, key: ProofCacheKey) -> Option<(CachedProofArtifact, bool)> {
        let bytes = self.inner.read().ok()?.vc_blobs.get(&key)?.clone();
        match decode_replayable_artifact(&bytes) {
            Ok(artifact) => Some((artifact, false)),
            Err(_) => {
                if let Ok(mut g) = self.inner.write() {
                    g.vc_blobs.remove(&key);
                    g.corrupt_vc_rejections += 1;
                }
                None
            }
        }
    }

    fn put_vc(&self, key: ProofCacheKey, artifact: CachedProofArtifact) {
        match encode_replayable_artifact(&artifact) {
            Ok(bytes) => {
                if let Ok(mut g) = self.inner.write() {
                    g.vc_blobs.insert(key, bytes);
                }
            }
            Err(_) => {
                if let Ok(mut g) = self.inner.write() {
                    g.rejected_non_replayable_puts += 1;
                }
            }
        }
    }

    fn evict_vc(&self, key: ProofCacheKey) {
        if let Ok(mut g) = self.inner.write() {
            g.vc_blobs.remove(&key);
        }
    }

    fn get_premise_sat(&self, _premise_key: Fingerprint) -> Option<VacuityStatus> {
        // Cross-process caches NEVER trust serialized `SAT(H)` flags!
        None
    }

    fn put_premise_sat(&self, _premise_key: Fingerprint, _status: VacuityStatus) {}

    fn get_lean(&self, key: Fingerprint) -> Option<LeanProofReceipt> {
        self.get_lean_for_version(key, live_lean_version())
    }

    fn put_lean(&self, key: Fingerprint, receipt: LeanProofReceipt) {
        self.put_lean_for_version(key, receipt, live_lean_version());
    }

    fn get_lean_for_version(
        &self,
        key: Fingerprint,
        lean_version: &str,
    ) -> Option<LeanProofReceipt> {
        let bytes = self.inner.read().ok()?.lean_blobs.get(&key)?.clone();
        match decode_replayable_artifact(&bytes) {
            Ok(CachedProofArtifact::LeanExternal {
                receipt,
                lean_version: cached_ver,
            }) => {
                if cached_ver == lean_version {
                    Some(receipt)
                } else {
                    if let Ok(mut g) = self.inner.write() {
                        g.lean_blobs.remove(&key);
                    }
                    None
                }
            }
            Ok(_) | Err(_) => {
                if let Ok(mut g) = self.inner.write() {
                    g.lean_blobs.remove(&key);
                    g.corrupt_lean_rejections += 1;
                }
                None
            }
        }
    }

    fn put_lean_for_version(
        &self,
        key: Fingerprint,
        receipt: LeanProofReceipt,
        lean_version: &str,
    ) {
        let artifact = CachedProofArtifact::LeanExternal {
            receipt,
            lean_version: lean_version.to_owned(),
        };
        if let Ok(bytes) = encode_replayable_artifact(&artifact)
            && let Ok(mut g) = self.inner.write()
        {
            g.lean_blobs.insert(key, bytes);
        }
    }

    fn evict_lean(&self, key: Fingerprint) {
        if let Ok(mut g) = self.inner.write() {
            g.lean_blobs.remove(&key);
        }
    }

    fn take_corrupt_vc_rejections(&self) -> usize {
        self.inner
            .write()
            .map(|mut g| std::mem::take(&mut g.corrupt_vc_rejections))
            .unwrap_or(0)
    }

    fn take_corrupt_lean_rejections(&self) -> usize {
        self.inner
            .write()
            .map(|mut g| std::mem::take(&mut g.corrupt_lean_rejections))
            .unwrap_or(0)
    }
}

// ============================================================================
// Canonical VC, Premise, and Result Fingerprinting
// ============================================================================

pub fn normalize_pointer_width(pointer_width: u32) -> u32 {
    if pointer_width == 0 {
        64
    } else {
        pointer_width.clamp(8, 64)
    }
}

/// Canonical domain-separated fingerprint of VC premises (`declarations` + `hypotheses` + `logic`).
pub fn canonical_premise_fp(vc: &SmtVc) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.prove.premise.v1");
    fp_write_u32(&mut b, PROOF_ENCODER_VERSION);
    fp_write_str(&mut b, vc.effective_logic());
    let mut decls = vc.declarations.clone();
    decls.sort();
    decls.dedup();
    fp_write_u64(&mut b, decls.len() as u64);
    for d in &decls {
        fp_write_str(&mut b, d);
    }
    fp_write_u64(&mut b, vc.hypotheses.len() as u64);
    for h in &vc.hypotheses {
        fp_write_str(&mut b, h);
    }
    b.digest()
}

/// Canonical domain-separated fingerprint of a full VC
/// (`declarations` + `hypotheses` + `conclusion` + `allow_vacuous` + `logic`).
pub fn canonical_vc_fp(vc: &SmtVc) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.prove.vc.v1");
    fp_write_u32(&mut b, PROOF_ENCODER_VERSION);
    fp_write_str(&mut b, vc.effective_logic());
    fp_write_bool(&mut b, vc.allow_vacuous);
    let mut decls = vc.declarations.clone();
    decls.sort();
    decls.dedup();
    fp_write_u64(&mut b, decls.len() as u64);
    for d in &decls {
        fp_write_str(&mut b, d);
    }
    fp_write_u64(&mut b, vc.hypotheses.len() as u64);
    for h in &vc.hypotheses {
        fp_write_str(&mut b, h);
    }
    fp_write_str(&mut b, &vc.conclusion);
    b.digest()
}

/// Domain-separated fingerprint of the exact ordered assertion list expected by Alethe verification.
pub fn expected_asserts_fp(expected_asserts: &[String]) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.prove.expected_asserts.v1");
    fp_write_u64(&mut b, expected_asserts.len() as u64);
    for a in expected_asserts {
        fp_write_str(&mut b, a);
    }
    b.digest()
}

/// Domain-separated session cache key for in-memory `SAT(H)` premise reuse.
pub fn premise_cache_key(
    premise_fp: Fingerprint,
    solver: SmtSolver,
    solver_version: &str,
    pointer_width: u32,
) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.prove.premise_sat.v1");
    fp_write_u32(&mut b, PROOF_CACHE_ABI_VERSION);
    fp_write_u32(&mut b, PROOF_ENCODER_VERSION);
    fp_write_fp(&mut b, premise_fp);
    fp_write_str(&mut b, solver.name());
    fp_write_str(&mut b, solver_version);
    fp_write_u32(&mut b, normalize_pointer_width(pointer_width));
    b.digest()
}

/// Domain-separated fingerprint of an obligation's outcome status (used for `ObservedProofGoal.result_fp`).
pub fn goal_result_fp(status: ObligationStatus, proved_strict: bool, steps: usize) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.prove.goal_result.v1");
    fp_write_str(&mut b, status.as_str());
    fp_write_bool(&mut b, proved_strict);
    fp_write_u64(&mut b, steps as u64);
    b.digest()
}

/// Returns `true` iff `status` represents a genuine unbounded proof (NEVER `BoundedOnly`,
/// `TrustedAxiom`, `Failed`, `Unknown`, `Unsupported`, `Unproved`, or `Truncated`).
pub const fn status_is_unbounded_proved(status: ObligationStatus) -> bool {
    status.satisfies_unbounded(false)
}

/// Aggregates `goals` by [`ProofGoalKey`] using worst-status semantics and returns ONLY
/// those goals where **every** observed entry sharing that `ProofGoalKey` is unbounded-proved
/// (`status_is_unbounded_proved(g.status) && g.origin != ProofOrigin::Uncovered`).
pub fn aggregate_unbounded_proved_goals(goals: &[ObservedProofGoal]) -> Vec<ObservedProofGoal> {
    let mut all_ok_by_key: BTreeMap<&ProofGoalKey, bool> = BTreeMap::new();
    let mut rep_by_key: BTreeMap<&ProofGoalKey, &ObservedProofGoal> = BTreeMap::new();
    for g in goals {
        let ok = status_is_unbounded_proved(g.status) && g.origin != ProofOrigin::Uncovered;
        all_ok_by_key
            .entry(&g.goal_key)
            .and_modify(|cur| *cur = *cur && ok)
            .or_insert(ok);
        rep_by_key.entry(&g.goal_key).or_insert(g);
    }
    all_ok_by_key
        .into_iter()
        .filter(|&(_, all_ok)| all_ok)
        .map(|(k, _)| rep_by_key[k].clone())
        .collect()
}

/// Counts how many distinct previously unbounded-proved obligations were revoked (removed
/// or downgraded to any non-unbounded-proved status on ANY entry sharing that `ProofGoalKey`)
/// in `current`.
pub fn count_revoked_goals(
    previous_proved: &[ObservedProofGoal],
    current: &[ObservedProofGoal],
) -> usize {
    let mut current_ok_by_key: BTreeMap<&ProofGoalKey, bool> = BTreeMap::new();
    for g in current {
        let ok = status_is_unbounded_proved(g.status) && g.origin != ProofOrigin::Uncovered;
        current_ok_by_key
            .entry(&g.goal_key)
            .and_modify(|cur| *cur = *cur && ok)
            .or_insert(ok);
    }
    let prev_keys: BTreeSet<&ProofGoalKey> = previous_proved
        .iter()
        .filter(|g| status_is_unbounded_proved(g.status) && g.origin != ProofOrigin::Uncovered)
        .map(|g| &g.goal_key)
        .collect();
    let mut revoked = 0usize;
    for pk in prev_keys {
        if current_ok_by_key.get(pk).copied() != Some(true) {
            revoked += 1;
        }
    }
    revoked
}

// ============================================================================
// Per-Owner Dependency Slice Fingerprinting & Contract/Impl Cutoff
// ============================================================================

/// Contract-only verification summary for a `#lemma` or `#law` producer.
/// Deliberately EXCLUDES private `#proof` bodies so consumers only depend on
/// `(statement_contract_fp, proved, satisfies_strict)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LemmaDepSummary {
    pub contract_fp: Fingerprint,
    pub proved: bool,
    pub satisfies_strict: bool,
}

/// Exact dependency slice for one proof owner (function, lemma, law, protocol, or FFI boundary).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerDependencySlice {
    pub owner_def: String,
    pub contract_fp: Fingerprint,
    pub dependency_slice_fp: Fingerprint,
    pub deps: Vec<ObservedProofDep>,
}

impl OwnerDependencySlice {
    pub fn finalize(
        owner_def: impl Into<String>,
        contract_fp: Fingerprint,
        mut deps: Vec<ObservedProofDep>,
        pointer_width: u32,
    ) -> Self {
        let owner_def = owner_def.into();
        deps.sort();
        deps.dedup();
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.prove.dep_slice.v1");
        fp_write_u32(&mut b, PROOF_CACHE_ABI_VERSION);
        fp_write_u32(&mut b, PROOF_KERNEL_VERSION);
        fp_write_u32(&mut b, PROOF_ENCODER_VERSION);
        fp_write_u32(&mut b, normalize_pointer_width(pointer_width));
        fp_write_str(&mut b, &owner_def);
        fp_write_fp(&mut b, contract_fp);
        fp_write_u64(&mut b, deps.len() as u64);
        for d in &deps {
            fp_write_str(&mut b, &d.producer_name);
            fp_write_bool(&mut b, d.is_contract_only);
            fp_write_fp(&mut b, d.observed_fp);
        }
        Self {
            owner_def,
            contract_fp,
            dependency_slice_fp: b.digest(),
            deps,
        }
    }
}

/// Computes contract-only fingerprint of a `#lemma` (EXCLUDES `lemma.proof`, `body_expr`, `span`).
pub fn fp_lemma_contract(lemma: &LemmaDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.lemma.contract.v1");
    fp_write_str(&mut b, &lemma.name);
    fp_write_str_slice(&mut b, &lemma.generics);
    fp_write_str_pairs(&mut b, &lemma.params);
    fp_write_opt_str(&mut b, lemma.return_ty.as_deref());
    fp_write_opt_expr(&mut b, lemma.decreases.as_ref());
    fp_write_expr_slice(&mut b, &lemma.requires);
    fp_write_expr_slice(&mut b, &lemma.ensures);
    b.digest()
}

/// Computes private proof fingerprint of a `#lemma` (`lemma.proof` + `lemma.body_expr`).
pub fn fp_lemma_private_proof(lemma: &LemmaDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.lemma.proof.v1");
    fp_write_proof_steps(&mut b, &lemma.proof);
    fp_write_opt_expr(&mut b, lemma.body_expr.as_ref());
    b.digest()
}

/// Computes contract-only fingerprint of a `#law` (EXCLUDES `law.proof` and `span`).
pub fn fp_law_contract(law: &LawDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.law.contract.v1");
    fp_write_str(&mut b, &law.name);
    fp_write_str_pairs(&mut b, &law.params);
    encode_formal_expr(&mut b, &law.prop);
    b.digest()
}

/// Computes private proof fingerprint of a `#law` (`law.proof`).
pub fn fp_law_private_proof(law: &LawDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.law.proof.v1");
    fp_write_proof_steps(&mut b, &law.proof);
    b.digest()
}

/// Computes full implementation fingerprint of a `#model fn` (including its body!).
pub fn fp_model_full(m: &ModelFnDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.model.body.v1");
    fp_write_str(&mut b, &m.name);
    fp_write_str_slice(&mut b, &m.generics);
    fp_write_str_pairs(&mut b, &m.params);
    fp_write_opt_str(&mut b, m.return_ty.as_deref());
    fp_write_opt_expr(&mut b, m.body.as_ref());
    b.digest()
}

/// Computes fingerprint of an `#axiom` declaration.
pub fn fp_axiom(ax: &AxiomDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.axiom.v1");
    fp_write_str(&mut b, &ax.name);
    fp_write_str(&mut b, &ax.reason);
    fp_write_str_pairs(&mut b, &ax.params);
    encode_formal_expr(&mut b, &ax.prop);
    b.digest()
}

/// Computes fingerprint of an `#inv` declaration.
pub fn fp_inv(inv: &InvDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.inv.v1");
    fp_write_str_slice(&mut b, &inv.target);
    fp_write_clauses_contract_only(&mut b, &inv.clauses);
    b.digest()
}

/// Computes contract fingerprint of a `#protocol` declaration (EXCLUDES private proof blocks/reasons).
pub fn fp_protocol(proto: &ProtocolDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.protocol.v1");
    fp_write_str(&mut b, &proto.name);
    fp_write_str_pairs(&mut b, &proto.params);
    fp_write_clauses_contract_only(&mut b, &proto.clauses);
    b.digest()
}

/// Computes contract-only fingerprint of a `#spec` declaration (EXCLUDES `ProofBlock` and `Reason`).
pub fn fp_spec_contract(sp: &SpecDecl) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.spec.contract.v1");
    fp_write_str_slice(&mut b, &sp.target);
    fp_write_clauses_contract_only(&mut b, &sp.clauses);
    b.digest()
}

/// Computes private proof fingerprint of `#spec` `ProofBlock`s + standalone `#proof` decls.
pub fn fp_spec_private_proofs(specs: &[&SpecDecl], proofs: &[&ProofDecl]) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.spec.private_proofs.v1");
    fp_write_u64(&mut b, specs.len() as u64);
    for sp in specs {
        let blocks: Vec<&Vec<ProofStep>> = sp
            .clauses
            .iter()
            .filter_map(|cl| match cl {
                FormalClause::ProofBlock(steps) => Some(steps),
                _ => None,
            })
            .collect();
        fp_write_u64(&mut b, blocks.len() as u64);
        for steps in blocks {
            fp_write_proof_steps(&mut b, steps);
        }
    }
    fp_write_u64(&mut b, proofs.len() as u64);
    for pf in proofs {
        fp_write_str_slice(&mut b, &pf.target);
        fp_write_clauses_all(&mut b, &pf.clauses);
        fp_write_proof_steps(&mut b, &pf.steps);
    }
    b.digest()
}

fn fp_lemma_dep_summary(summary: LemmaDepSummary) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.lemma.summary.v1");
    fp_write_fp(&mut b, summary.contract_fp);
    fp_write_bool(&mut b, summary.proved);
    fp_write_bool(&mut b, summary.satisfies_strict);
    b.digest()
}

fn fp_missing_producer(kind: &str, name: &str) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.missing.v1");
    fp_write_str(&mut b, kind);
    fp_write_str(&mut b, name);
    b.digest()
}

/// Computes the exact dependency slice for a `#lemma` owner.
pub fn compute_lemma_dependency_slice(
    lemma: &LemmaDecl,
    spec: &SpecModule,
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let owner = format!("lemma::{}", lemma.name);
    let contract_fp = fp_lemma_contract(lemma);
    let mut deps = Vec::new();

    // 1. Own private proof body (implementation dep — editing it forces re-proving this lemma!).
    deps.push(ObservedProofDep {
        producer_name: format!("lemma_proof::{}", lemma.name),
        is_contract_only: false,
        observed_fp: fp_lemma_private_proof(lemma),
    });

    // 2. Collect referenced identifiers, lemma applications, and models.
    let mut refs = BTreeSet::new();
    let mut step_lemmas = BTreeSet::new();
    for r in &lemma.requires {
        collect_expr_names(r, &mut refs);
    }
    for e in &lemma.ensures {
        collect_expr_names(e, &mut refs);
    }
    if let Some(d) = &lemma.decreases {
        collect_expr_names(d, &mut refs);
    }
    if let Some(body) = &lemma.body_expr {
        collect_expr_names(body, &mut refs);
    }
    collect_proof_step_refs(&lemma.proof, &mut step_lemmas, &mut refs);

    // 3. Referenced `#lemma` / `#law` / `#axiom` dependencies (contract-only!).
    let mut consumed_lemmas = step_lemmas;
    for name in &refs {
        if name != &lemma.name
            && (lemma_summaries.contains_key(name)
                || spec.lemmas.iter().any(|l| &l.name == name)
                || spec.laws.iter().any(|l| &l.name == name))
        {
            consumed_lemmas.insert(name.clone());
        }
    }
    consumed_lemmas.remove(&lemma.name);
    for dep_name in &consumed_lemmas {
        if let Some(&summary) = lemma_summaries.get(dep_name) {
            deps.push(ObservedProofDep {
                producer_name: format!("lemma::{dep_name}"),
                is_contract_only: true,
                observed_fp: fp_lemma_dep_summary(summary),
            });
        } else if let Some(ax) = spec.axioms.iter().find(|a| &a.name == dep_name) {
            deps.push(ObservedProofDep {
                producer_name: format!("axiom::{dep_name}"),
                is_contract_only: true,
                observed_fp: fp_axiom(ax),
            });
        } else {
            deps.push(ObservedProofDep {
                producer_name: format!("lemma::{dep_name}"),
                is_contract_only: true,
                observed_fp: fp_missing_producer("lemma", dep_name),
            });
        }
    }
    for ax in &spec.axioms {
        if refs.contains(&ax.name) {
            deps.push(ObservedProofDep {
                producer_name: format!("axiom::{}", ax.name),
                is_contract_only: true,
                observed_fp: fp_axiom(ax),
            });
        }
    }

    // 4. Transitive closure of unfolded `#model` bodies (implementation deps!).
    add_transitive_model_deps(spec, None, &refs, &mut deps);

    OwnerDependencySlice::finalize(owner, contract_fp, deps, pointer_width)
}

/// Computes the exact dependency slice for a `#law` owner.
pub fn compute_law_dependency_slice(
    law: &LawDecl,
    spec: &SpecModule,
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let synthetic = LemmaDecl {
        name: format!("law::{}", law.name),
        generics: Vec::new(),
        params: law.params.clone(),
        return_ty: None,
        decreases: None,
        requires: Vec::new(),
        ensures: vec![law.prop.clone()],
        proof: if law.proof.is_empty() {
            vec![ProofStep::Smt]
        } else {
            law.proof.clone()
        },
        body_expr: None,
        is_public: law.is_public,
        origin: law.origin.clone(),
        span: law.span,
    };
    let mut slice =
        compute_lemma_dependency_slice(&synthetic, spec, lemma_summaries, pointer_width);
    slice.owner_def = format!("law::{}", law.name);
    slice.contract_fp = fp_law_contract(law);
    OwnerDependencySlice::finalize(
        slice.owner_def,
        slice.contract_fp,
        slice.deps,
        pointer_width,
    )
}

/// Computes the exact dependency slice for a `#protocol` audit owner.
pub fn compute_protocol_dependency_slice(
    proto: &ProtocolDecl,
    spec: &SpecModule,
    ir: Option<&IrModule>,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let owner = format!("protocol::{}", proto.name);
    let contract_fp = fp_protocol(proto);
    let mut deps = vec![ObservedProofDep {
        producer_name: owner.clone(),
        is_contract_only: false,
        observed_fp: contract_fp,
    }];
    let mut refs = BTreeSet::new();
    for cl in &proto.clauses {
        collect_clause_names(cl, &mut BTreeSet::new(), &mut refs);
    }
    add_transitive_model_deps(spec, ir, &refs, &mut deps);
    if let Some(ir_mod) = ir {
        for (_, ty_str) in &proto.params {
            add_named_adt_dep_from_ty_str(ty_str, ir_mod, &mut deps);
        }
    }
    OwnerDependencySlice::finalize(owner, contract_fp, deps, pointer_width)
}

/// Computes the exact per-function dependency slice for unified symbolic verification.
pub fn compute_fn_dependency_slice(
    func: &Function,
    ir: &IrModule,
    spec: &SpecModule,
    explicit_stables: &[String],
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let matching_specs = collect_specs_for_fn(func, ir, spec);
    let matching_proofs = collect_proofs_for_fn(func, ir, spec);

    // Contract-only fingerprint for this function (signature + public `#spec` clauses).
    let contract_fp = fp_fn_contract(func, ir, &matching_specs);

    let mut deps: Vec<ObservedProofDep> = Vec::new();

    // 1. Owner's own Body IR (implementation dep).
    deps.push(ObservedProofDep {
        producer_name: format!("fn_body::{}", func.name),
        is_contract_only: false,
        observed_fp: fp_ir_fn_body(func, ir),
    });

    // 2. Owner's own private `#proof` blocks (in `#spec` and standalone `#proof` decls).
    let priv_proof_fp = fp_spec_private_proofs(&matching_specs, &matching_proofs);
    deps.push(ObservedProofDep {
        producer_name: format!("fn_private_proof::{}", func.name),
        is_contract_only: false,
        observed_fp: priv_proof_fp,
    });

    // 3. Owner's own inline `#assert`/`#invariant`/`#proof`/`#ghost`/`#decreases` statements
    //    (including closure-routed statements and span-free anchor positions) & `defer` info.
    let func_idx = ir
        .functions
        .iter()
        .position(|f| std::ptr::eq(f, func))
        .or_else(|| ir.functions.iter().position(|f| f.name == func.name));
    let mut own_stmt_records: Vec<(&str, Vec<&FnFormalStmtRecord>)> = Vec::new();
    for (k, recs) in &spec.fn_stmt_records {
        let direct_owner = fn_name_matches_key(func, ir, k);
        let mut matched: Vec<&FnFormalStmtRecord> = Vec::new();
        for rec in recs {
            let closure_step = rec.control_path.iter().rev().find_map(|step| match step {
                AstControlStep::Closure {
                    closure_span,
                    closure_ord,
                } => Some((*closure_span, *closure_ord)),
                _ => None,
            });
            let belongs = if let Some((cspan, cord)) = closure_step {
                if let Some(target_fi) = find_closure_ir_fn(ir, cspan, cord) {
                    func_idx == Some(target_fi)
                } else {
                    direct_owner
                }
            } else {
                direct_owner
            };
            if belongs {
                matched.push(rec);
            }
        }
        if !matched.is_empty() {
            own_stmt_records.push((k.as_str(), matched));
        }
    }
    if !own_stmt_records.is_empty() {
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.dep.fn_inline_stmts.v2");
        fp_write_u64(&mut b, own_stmt_records.len() as u64);
        for (k, recs) in &own_stmt_records {
            fp_write_str(&mut b, k);
            fp_write_u64(&mut b, recs.len() as u64);
            for rec in recs {
                encode_formal_stmt_node(&mut b, &rec.node);
                fp_write_bool(&mut b, rec.inside_loop);
                encode_stmt_anchor_span_free(&mut b, rec);
            }
        }
        deps.push(ObservedProofDep {
            producer_name: format!("fn_inline_stmts::{}", func.name),
            is_contract_only: false,
            observed_fp: b.digest(),
        });
    }

    // 3b. Owner's own `defer` cleanup metadata (span-free: `defer_only_callees` + `defer_callees`).
    let mut own_defer_entries: Vec<(&str, &crate::spec_ir::FnDeferInfo)> = Vec::new();
    for (k, info) in &spec.fn_defer_info {
        if fn_name_matches_key(func, ir, k) {
            own_defer_entries.push((k.as_str(), info));
        }
    }
    if !own_defer_entries.is_empty() {
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.dep.fn_defer_info.v1");
        fp_write_u64(&mut b, own_defer_entries.len() as u64);
        for (k, info) in &own_defer_entries {
            fp_write_str(&mut b, k);
            fp_write_u64(&mut b, info.defer_only_callees.len() as u64);
            for c in &info.defer_only_callees {
                fp_write_str(&mut b, c);
            }
            fp_write_u64(&mut b, info.defer_callees.len() as u64);
            for c in &info.defer_callees {
                fp_write_str(&mut b, c);
            }
        }
        deps.push(ObservedProofDep {
            producer_name: format!("fn_defer_info::{}", func.name),
            is_contract_only: false,
            observed_fp: b.digest(),
        });
    }

    // 4. Owner's own explicit `stable` scopes.
    {
        let mut sorted_stables = explicit_stables.to_vec();
        sorted_stables.sort();
        sorted_stables.dedup();
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.dep.fn_stables.v1");
        fp_write_str_slice(&mut b, &sorted_stables);
        deps.push(ObservedProofDep {
            producer_name: format!("stable_scopes::{}", func.name),
            is_contract_only: false,
            observed_fp: b.digest(),
        });
    }

    // 5. Collect formal references (models, lemmas, axioms, protocols) from this function's
    //    specs, standalone proofs, and inline formal statements.
    let mut expr_refs = BTreeSet::new();
    let mut step_lemmas = BTreeSet::new();
    let mut attached_protocols = BTreeSet::new();

    for sp in &matching_specs {
        for cl in &sp.clauses {
            collect_clause_names(cl, &mut step_lemmas, &mut expr_refs);
            if let FormalClause::Satisfies { protocol, .. } = cl {
                attached_protocols.insert(protocol.clone());
            }
        }
    }
    for pf in &matching_proofs {
        for cl in &pf.clauses {
            collect_clause_names(cl, &mut step_lemmas, &mut expr_refs);
        }
        collect_proof_step_refs(&pf.steps, &mut step_lemmas, &mut expr_refs);
    }
    for (_, recs) in &own_stmt_records {
        for rec in recs {
            match &rec.node {
                FormalStmtNode::Proof(steps) => {
                    collect_proof_step_refs(steps, &mut step_lemmas, &mut expr_refs);
                }
                FormalStmtNode::Invariant(e)
                | FormalStmtNode::Assert(e)
                | FormalStmtNode::Decreases(e) => collect_expr_names(e, &mut expr_refs),
                FormalStmtNode::Ghost(gs) => {
                    for g in gs {
                        collect_ghost_stmt_names(g, &mut expr_refs);
                    }
                }
                FormalStmtNode::Reason(_) => {}
            }
        }
    }

    // 6. Attached `#protocol` contracts (contract-only) + their transitive `#model` bodies.
    for pname in &attached_protocols {
        if let Some(proto) = spec.protocols.iter().find(|p| &p.name == pname) {
            deps.push(ObservedProofDep {
                producer_name: format!("protocol::{pname}"),
                is_contract_only: true,
                observed_fp: fp_protocol(proto),
            });
            for cl in &proto.clauses {
                collect_clause_names(cl, &mut step_lemmas, &mut expr_refs);
            }
        } else {
            deps.push(ObservedProofDep {
                producer_name: format!("protocol::{pname}"),
                is_contract_only: true,
                observed_fp: fp_missing_producer("protocol", pname),
            });
        }
    }

    // 7. Transitive closure of unfolded `#model` bodies + pure IR helpers referenced by them!
    let used_models = add_transitive_model_deps(spec, Some(ir), &expr_refs, &mut deps);

    // 8. Referenced `#lemma`s & model-associated split lemmas (contract-only: EXCLUDES private `#proof`!).
    let mut consumed_lemmas = step_lemmas;
    for r in &expr_refs {
        if lemma_summaries.contains_key(r)
            || spec.lemmas.iter().any(|l| &l.name == r)
            || spec.laws.iter().any(|l| &l.name == r)
        {
            consumed_lemmas.insert(r.clone());
        }
    }
    // Also attach lemmas whose statement mentions any `#model` unfolded by this function
    // (e.g. `wanted_split` for `#model fn wanted`), contract-only so editing the lemma's
    // private `#proof` replays while deleting/revoking the lemma invalidates!
    if !used_models.is_empty() {
        for lem in &spec.lemmas {
            let mut lem_stmt_refs = BTreeSet::new();
            for r in &lem.requires {
                collect_expr_names(r, &mut lem_stmt_refs);
            }
            for e in &lem.ensures {
                collect_expr_names(e, &mut lem_stmt_refs);
            }
            if lem_stmt_refs.iter().any(|n| used_models.contains(n)) {
                consumed_lemmas.insert(lem.name.clone());
            }
        }
    }
    for lname in &consumed_lemmas {
        if let Some(&summary) = lemma_summaries.get(lname) {
            deps.push(ObservedProofDep {
                producer_name: format!("lemma::{lname}"),
                is_contract_only: true,
                observed_fp: fp_lemma_dep_summary(summary),
            });
        } else if let Some(ax) = spec.axioms.iter().find(|a| &a.name == lname) {
            deps.push(ObservedProofDep {
                producer_name: format!("axiom::{lname}"),
                is_contract_only: true,
                observed_fp: fp_axiom(ax),
            });
        } else {
            deps.push(ObservedProofDep {
                producer_name: format!("lemma::{lname}"),
                is_contract_only: true,
                observed_fp: fp_missing_producer("lemma", lname),
            });
        }
    }
    for ax in &spec.axioms {
        if expr_refs.contains(&ax.name) {
            deps.push(ObservedProofDep {
                producer_name: format!("axiom::{}", ax.name),
                is_contract_only: true,
                observed_fp: fp_axiom(ax),
            });
        }
    }

    // 9. Callee dependencies: pure-inlinable callees depend on implementation (`is_contract_only = false`);
    //    non-inlined callees depend ONLY on signature + `#spec` contract (`is_contract_only = true`,
    //    EXCLUDING callee private body & private `#proof`!).
    let mut called_fns = BTreeSet::new();
    let mut called_foreigns = BTreeSet::new();
    for blk in &func.body.blocks {
        if let Terminator::Call { callee, .. } = &blk.terminator {
            match callee {
                Callee::Direct(fid) => {
                    called_fns.insert(fid.index());
                }
                Callee::Foreign(fid) => {
                    called_foreigns.insert(fid.index());
                }
                _ => {}
            }
        }
    }
    // Also check pure functions & methods named directly inside `#spec` / `#assert` expressions.
    for r in &expr_refs {
        let segs: Vec<String> = split_path_segments(r)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        if let Ok((cfi, _)) = resolve_ir_function(ir, &segs) {
            called_fns.insert(cfi);
        }
        // Match unique or method-qualified pure IR helpers (`Type::method`, `mod.helper`).
        for (cfi, f) in ir.functions.iter().enumerate() {
            if is_pure_inlinable_ir_fn(f)
                && (f.name == *r
                    || f.name
                        .split(['.', ':'])
                        .next_back()
                        .is_some_and(|tail| tail == r.as_str()))
            {
                called_fns.insert(cfi);
            }
        }
    }
    let may_suspend_fns = compute_may_suspend_fns(ir);
    for cfi in called_fns {
        let Some(cf) = ir.functions.get(cfi) else {
            continue;
        };
        if cf.name == func.name {
            continue;
        }
        let callee_specs = collect_specs_for_fn(cf, ir, spec);
        if is_pure_inlinable_ir_fn(cf) {
            // `sym_exec` / `expr.rs` unfolds pure IR helper bodies directly into SMT!
            deps.push(ObservedProofDep {
                producer_name: format!("fn_inline_body::{}", cf.name),
                is_contract_only: false,
                observed_fp: fp_ir_fn_body(cf, ir),
            });
        } else {
            // Non-inlined callee: contract-only cutoff PLUS compact semantic framing/suspend
            // summary `(may_suspend, param_written_fields, param_readonly_shared)` so
            // effect-preserving body edits still replay while framing/suspend changes invalidate!
            deps.push(ObservedProofDep {
                producer_name: format!("fn_contract::{}", cf.name),
                is_contract_only: true,
                observed_fp: fp_fn_contract_with_framing(
                    cf,
                    cfi,
                    ir,
                    &callee_specs,
                    &may_suspend_fns,
                ),
            });
        }
    }
    for fid in called_foreigns {
        if let Some(fdecl) = ir.foreigns.get(fid) {
            deps.push(ObservedProofDep {
                producer_name: format!("extern_contract::{}", fdecl.symbol),
                is_contract_only: true,
                observed_fp: fp_foreign_contract(fdecl, ir, spec),
            });
        }
    }

    // 10. `#inv` type invariants for any ADT referenced in this function's locals/signature.
    let mut fn_adts = BTreeSet::new();
    for ld in &func.body.locals {
        collect_adts_in_ty(ld.ty, ir, &mut fn_adts, &mut BTreeSet::new());
    }
    collect_adts_in_ty(func.sig.result, ir, &mut fn_adts, &mut BTreeSet::new());
    for inv in &spec.invs {
        let inv_target = inv.target.join(".");
        let inv_short = inv
            .target
            .last()
            .map(String::as_str)
            .unwrap_or(inv_target.as_str());
        let relevant = fn_adts.iter().any(|&aid| {
            let adt_name = &ir.tys.adt(aid).name;
            let adt_short = adt_name.rsplit(['.', ':']).next().unwrap_or(adt_name);
            adt_name == &inv_target || adt_short == inv_short
        });
        if relevant {
            deps.push(ObservedProofDep {
                producer_name: format!("inv::{inv_target}"),
                is_contract_only: true,
                observed_fp: fp_inv(inv),
            });
        }
    }

    // 11. Domain host writers: every function writing to a domain scope/type-field read by `func`
    //     (so adding a new writer to a shared domain invalidates affected readers!).
    add_domain_writer_deps(func, ir, explicit_stables, &mut deps);

    // 12. Reachable `dyn` trait impls / vtables (so adding/editing a concrete `dyn` impl
    //     invalidates every function dispatching on or holding that `dyn` trait!).
    add_reachable_dyn_impl_deps(func, ir, spec, &mut deps);

    OwnerDependencySlice::finalize(func.name.clone(), contract_fp, deps, pointer_width)
}

/// Computes dependency slice for an `extern "C"` FFI assumption audit.
pub fn compute_ffi_extern_dependency_slice(
    target: &str,
    sp: &SpecDecl,
    spec: &SpecModule,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let owner = format!("ffi_assumption::{target}");
    let contract_fp = fp_spec_contract(sp);
    let mut deps = vec![ObservedProofDep {
        producer_name: owner.clone(),
        is_contract_only: true,
        observed_fp: contract_fp,
    }];
    let short = target.rsplit('.').next().unwrap_or(target);
    if let Some(params) = spec
        .extern_fn_params
        .get(target)
        .or_else(|| spec.extern_fn_params.get(short))
    {
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.dep.extern_params.v1");
        fp_write_str_slice(&mut b, params);
        deps.push(ObservedProofDep {
            producer_name: format!("extern_params::{target}"),
            is_contract_only: true,
            observed_fp: b.digest(),
        });
    }
    OwnerDependencySlice::finalize(owner, contract_fp, deps, pointer_width)
}

/// Computes dependency slice for a Lean L4 exported theorem.
pub fn compute_lean_dependency_slice(
    exported: &crate::lean_comparator::ExportedLeanTheorem,
    spec: &SpecModule,
    lean_version: &str,
    pointer_width: u32,
) -> OwnerDependencySlice {
    let owner = format!("lean::{}", exported.name);
    let contract_fp = Fingerprint::of(exported.canonical_statement.as_bytes());
    let mut deps = vec![
        ObservedProofDep {
            producer_name: format!("lean_stmt::{}", exported.name),
            is_contract_only: true,
            observed_fp: contract_fp,
        },
        ObservedProofDep {
            producer_name: "lean_transitive_defs".to_owned(),
            is_contract_only: false,
            observed_fp: Fingerprint::of(exported.transitive_defs_fp.as_bytes()),
        },
        ObservedProofDep {
            producer_name: "lean_toolchain".to_owned(),
            is_contract_only: false,
            observed_fp: Fingerprint::of(lean_version.as_bytes()),
        },
    ];
    for m in &spec.models {
        deps.push(ObservedProofDep {
            producer_name: format!("model::{}", m.name),
            is_contract_only: false,
            observed_fp: fp_model_full(m),
        });
    }
    OwnerDependencySlice::finalize(owner, contract_fp, deps, pointer_width)
}

// ============================================================================
// Helper Collectors: Models, Specs, Domain Writers, Dyn Impls, Pure Inlining
// ============================================================================

fn collect_specs_for_fn<'a>(
    func: &Function,
    ir: &IrModule,
    spec: &'a SpecModule,
) -> Vec<&'a SpecDecl> {
    let mut out = Vec::new();
    for sp in &spec.specs {
        let unqualified_mod = spec
            .spec_unqualified_module
            .get(&sp.target)
            .map(Vec::as_slice);
        if let Ok((_, resolved)) =
            crate::verify::resolve_ir_function_in_module(ir, &sp.target, unqualified_mod)
            && resolved.name == func.name
        {
            out.push(sp);
        }
    }
    out
}

fn collect_proofs_for_fn<'a>(
    func: &Function,
    ir: &IrModule,
    spec: &'a SpecModule,
) -> Vec<&'a ProofDecl> {
    let mut out = Vec::new();
    for pf in &spec.proofs {
        if let Ok((_, resolved)) = resolve_ir_function(ir, &pf.target)
            && resolved.name == func.name
        {
            out.push(pf);
        } else {
            let joined = pf.target.join(".");
            if fn_name_matches_key(func, ir, &joined) {
                out.push(pf);
            }
        }
    }
    out
}

fn fn_name_matches_key(func: &Function, ir: &IrModule, key: &str) -> bool {
    if func.name == key {
        return true;
    }
    let segs: Vec<String> = split_path_segments(key)
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    resolve_ir_function(ir, &segs).is_ok_and(|(_, f)| f.name == func.name)
}

/// Checks whether `func` can be pure-inlined by `crate::expr::eval_pure_ir_block`:
/// explores ONLY reachable CFG paths from block 0 with path depth <= 16 and no cycles,
/// rejecting reachable field/projection writes, `Call`, `Unreachable`, and `Trap` terminators
/// while permitting diamond/branching pure functions with >16 total blocks and ignoring
/// unreachable blocks.
pub fn is_pure_inlinable_ir_fn(func: &Function) -> bool {
    fn dfs(func: &Function, bi: usize, depth: usize, visiting: &mut BTreeSet<usize>) -> bool {
        if depth > 16 || !visiting.insert(bi) {
            return false;
        }
        let Some(blk) = func.body.blocks.get(bi) else {
            visiting.remove(&bi);
            return false;
        };
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, .. } => {
                    if dest.as_local().is_none() {
                        visiting.remove(&bi);
                        return false;
                    }
                }
                InstructionKind::Replace { .. } | InstructionKind::Swap { .. } => {
                    visiting.remove(&bi);
                    return false;
                }
                _ => {}
            }
        }
        let ok = match &blk.terminator {
            Terminator::Return { .. } => true,
            Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                dfs(func, target.index(), depth + 1, visiting)
            }
            Terminator::Switch {
                arms, otherwise, ..
            } => {
                dfs(func, otherwise.index(), depth + 1, visiting)
                    && arms
                        .iter()
                        .all(|(_, tgt)| dfs(func, tgt.index(), depth + 1, visiting))
            }
            Terminator::Call { .. } | Terminator::Unreachable | Terminator::Trap(_) => false,
        };
        visiting.remove(&bi);
        ok
    }

    if func.body.blocks.is_empty() {
        return false;
    }
    dfs(func, 0, 0, &mut BTreeSet::new())
}

fn add_transitive_model_deps(
    spec: &SpecModule,
    ir: Option<&IrModule>,
    initial_refs: &BTreeSet<String>,
    deps: &mut Vec<ObservedProofDep>,
) -> BTreeSet<String> {
    let mut all_models: BTreeMap<&str, &ModelFnDecl> = BTreeMap::new();
    for m in &spec.models {
        all_models.insert(m.name.as_str(), m);
    }
    for tc in &spec.trait_contracts {
        for m in &tc.models {
            all_models.entry(m.name.as_str()).or_insert(m);
        }
    }

    let mut visited = BTreeSet::new();
    let mut attached_inline_fns = BTreeSet::new();
    let mut queue: Vec<String> = initial_refs
        .iter()
        .filter(|n| all_models.contains_key(n.as_str()))
        .cloned()
        .collect();

    while let Some(mname) = queue.pop() {
        if !visited.insert(mname.clone()) {
            continue;
        }
        if let Some(&md) = all_models.get(mname.as_str()) {
            deps.push(ObservedProofDep {
                producer_name: format!("model::{mname}"),
                is_contract_only: false,
                observed_fp: fp_model_full(md),
            });
            if let Some(body) = &md.body {
                let mut body_refs = BTreeSet::new();
                collect_expr_names(body, &mut body_refs);
                for br in body_refs {
                    if all_models.contains_key(br.as_str()) {
                        if !visited.contains(&br) {
                            queue.push(br);
                        }
                    } else if let Some(ir_mod) = ir {
                        // Also capture any pure-inlinable IR helper/method referenced inside
                        // an unfolded `#model` body (e.g. `pick_row(r, tag)` in `model_equiv.rs`)!
                        for f in &ir_mod.functions {
                            if is_pure_inlinable_ir_fn(f)
                                && (f.name == br
                                    || f.name
                                        .split(['.', ':'])
                                        .next_back()
                                        .is_some_and(|tail| tail == br.as_str()))
                                && attached_inline_fns.insert(f.name.clone())
                            {
                                deps.push(ObservedProofDep {
                                    producer_name: format!("fn_inline_body::{}", f.name),
                                    is_contract_only: false,
                                    observed_fp: fp_ir_fn_body(f, ir_mod),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    visited
}

fn add_domain_writer_deps(
    func: &Function,
    ir: &IrModule,
    explicit_stables: &[String],
    deps: &mut Vec<ObservedProofDep>,
) {
    let fp = extract_domain_read_footprint(func, ir, explicit_stables.to_vec());
    // Collect ADT names & field names accessed through ScopePtr locals in `func`.
    let mut read_adt_fields: BTreeSet<(String, String)> = BTreeSet::new();
    let mut read_adts: BTreeSet<String> = BTreeSet::new();
    for ld in &func.body.locals {
        if let Some(TyKind::ScopePtr { pointee, .. }) = ir.tys.get(ld.ty)
            && let Some(adt_id) = crate::verify::peel_adt_id(&ir.tys, *pointee)
        {
            let adt_name = ir.tys.adt(adt_id).name.clone();
            read_adts.insert(adt_name);
        }
    }
    for blk in &func.body.blocks {
        for inst in &blk.instructions {
            if let InstructionKind::Assign { value, .. } = &inst.kind {
                let place_opt = match value {
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                    | Rvalue::Ref { place: p, .. }
                    | Rvalue::SliceRef { place: p, .. } => Some(p),
                    _ => None,
                };
                if let Some(p) = place_opt
                    && let PlaceRoot::Local(base) = p.root
                    && let Some(ld) = func.body.locals.get(base.index())
                    && matches!(ir.tys.get(ld.ty), Some(TyKind::ScopePtr { .. }))
                {
                    for proj in &p.projections {
                        if let Projection::Field(fref) = proj {
                            let adt = ir.tys.adt(fref.adt);
                            if let Some(fdef) = adt.field(fref.variant, fref.field) {
                                read_adt_fields.insert((adt.name.clone(), fdef.name.clone()));
                            }
                        }
                    }
                }
            }
        }
    }

    if fp.read_scopes.is_empty() && read_adts.is_empty() {
        return;
    }

    // Include global written scopes relevant to this function's read scopes / ScopePtr ADTs.
    let (host_written_named, host_written_typed) = collect_host_written_scopes(ir);
    let mut relevant_named = Vec::new();
    for w in &host_written_named {
        if fp.read_scopes.contains(w)
            || fp.read_scopes.iter().any(|r| {
                let r_tail = r.split_once('.').map(|(_, t)| t).unwrap_or(r);
                let w_tail = w.split_once('.').map(|(_, t)| t).unwrap_or(w);
                r_tail == w_tail
            })
        {
            relevant_named.push(w.clone());
        }
    }
    let mut relevant_typed: Vec<(String, String)> = Vec::new();
    for (adt_name, field_name) in &host_written_typed {
        let matches_adt = read_adts.contains(adt_name)
            || read_adt_fields.contains(&(adt_name.clone(), field_name.clone()));
        if matches_adt {
            relevant_typed.push((adt_name.clone(), field_name.clone()));
        }
    }
    if !relevant_named.is_empty() || !relevant_typed.is_empty() {
        let mut b = FingerprintBuilder::new();
        fp_write_str(&mut b, "zil.dep.domain_written_scopes.v1");
        fp_write_str_slice(&mut b, &relevant_named);
        fp_write_str_pairs(&mut b, &relevant_typed);
        deps.push(ObservedProofDep {
            producer_name: format!("domain_written_scopes::{}", func.name),
            is_contract_only: false,
            observed_fp: b.digest(),
        });
    }

    // Also identify exact writer functions writing to any ADT/field in `read_adts` / `read_adt_fields`.
    for writer in &ir.functions {
        if writer.name == func.name || writer.name.starts_with("std.") {
            continue;
        }
        let writer_writes = collect_fn_scope_writes(writer, ir);
        let overlaps = writer_writes.iter().any(|(adt_name, field_name)| {
            read_adt_fields.contains(&(adt_name.clone(), field_name.clone()))
                || (read_adt_fields.is_empty() && read_adts.contains(adt_name))
                || read_adts.contains(adt_name)
        });
        if overlaps {
            let mut b = FingerprintBuilder::new();
            fp_write_str(&mut b, "zil.dep.domain_writer.v1");
            fp_write_str(&mut b, &writer.name);
            fp_write_u64(&mut b, writer_writes.len() as u64);
            for (a, f) in &writer_writes {
                fp_write_str(&mut b, a);
                fp_write_str(&mut b, f);
            }
            deps.push(ObservedProofDep {
                producer_name: format!("domain_writer::{}", writer.name),
                is_contract_only: false,
                observed_fp: b.digest(),
            });
        }
    }
}

/// Returns sorted `(adt_name, field_name)` pairs written through a `ScopePtr` inside `func`.
fn collect_fn_scope_writes(func: &Function, ir: &IrModule) -> BTreeSet<(String, String)> {
    let mut writes = BTreeSet::new();
    let mut record_place = |p: &Place| {
        let PlaceRoot::Local(base) = p.root else {
            return;
        };
        let Some(ld) = func.body.locals.get(base.index()) else {
            return;
        };
        let is_scope = matches!(ir.tys.get(ld.ty), Some(TyKind::ScopePtr { .. }));
        if !is_scope {
            return;
        }
        let mut saw_field = false;
        for proj in &p.projections {
            if let Projection::Field(fref) = proj {
                let adt = ir.tys.adt(fref.adt);
                if let Some(fdef) = adt.field(fref.variant, fref.field) {
                    writes.insert((adt.name.clone(), fdef.name.clone()));
                    saw_field = true;
                }
            }
        }
        if !saw_field && let Some(adt_id) = crate::verify::peel_adt_id(&ir.tys, ld.ty) {
            writes.insert((ir.tys.adt(adt_id).name.clone(), "*".to_owned()));
        }
    };

    for blk in &func.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if !dest.projections.is_empty() {
                        record_place(dest);
                    }
                    if let Rvalue::Ref {
                        mutability: Mutability::Exclusive,
                        place,
                        ..
                    }
                    | Rvalue::SliceRef {
                        mutability: Mutability::Exclusive,
                        place,
                        ..
                    }
                    | Rvalue::AddrOf {
                        write: true, place, ..
                    } = value
                    {
                        record_place(place);
                    }
                }
                InstructionKind::Replace { place, .. } => record_place(place),
                InstructionKind::Swap { left, right } => {
                    record_place(left);
                    record_place(right);
                }
                _ => {}
            }
        }
    }
    writes
}

fn add_reachable_dyn_impl_deps(
    func: &Function,
    ir: &IrModule,
    spec: &SpecModule,
    deps: &mut Vec<ObservedProofDep>,
) {
    let mut reachable_dyns: BTreeSet<DynId> = BTreeSet::new();
    for ld in &func.body.locals {
        collect_dyns_in_ty(ld.ty, ir, &mut reachable_dyns, &mut BTreeSet::new());
    }
    collect_dyns_in_ty(
        func.sig.result,
        ir,
        &mut reachable_dyns,
        &mut BTreeSet::new(),
    );
    for blk in &func.body.blocks {
        for inst in &blk.instructions {
            if let InstructionKind::Assign {
                value: Rvalue::UnsizeDyn { to, .. } | Rvalue::PtrCast { to, .. },
                ..
            } = &inst.kind
            {
                collect_dyns_in_ty(*to, ir, &mut reachable_dyns, &mut BTreeSet::new());
            }
        }
        if let Terminator::Call {
            callee: Callee::DynSlot { object, .. },
            ..
        } = &blk.terminator
            && let Operand::Copy(p) | Operand::Move(p) = object
            && let PlaceRoot::Local(loc) = p.root
            && let Some(ld) = func.body.locals.get(loc.index())
        {
            collect_dyns_in_ty(ld.ty, ir, &mut reachable_dyns, &mut BTreeSet::new());
        }
    }

    if reachable_dyns.is_empty() {
        return;
    }

    let mut dyn_names: BTreeSet<String> = BTreeSet::new();
    for &did in &reachable_dyns {
        if let Some(ddef) = ir.tys.get_dyn(did) {
            dyn_names.insert(ddef.name.clone());
        }
    }

    // Hash every concrete `DynImpl` for every reachable `DynId`!
    let mut matching_impls: Vec<(String, Fingerprint)> = Vec::new();
    for di in &ir.dyn_impls {
        if !reachable_dyns.contains(&di.dyn_id) {
            continue;
        }
        let dname = ir
            .tys
            .get_dyn(di.dyn_id)
            .map(|d| d.name.as_str())
            .unwrap_or("dyn");
        let concrete_fp = fp_ty_structural(di.concrete_ty, ir);
        let impl_fp = fp_dyn_impl(di, ir);
        let label = format!("dyn_impl::{dname}::{}", &concrete_fp.to_hex()[..16]);
        matching_impls.push((label, impl_fp));
    }
    matching_impls.sort();
    for (label, fp) in matching_impls {
        deps.push(ObservedProofDep {
            producer_name: label,
            is_contract_only: false,
            observed_fp: fp,
        });
    }

    // Also include matching `SpecModule.trait_contracts` and `impl_bindings` for reachable traits.
    let matches_dyn_trait = |trait_name: &str| {
        dyn_names.iter().any(|dn| {
            dn == trait_name
                || dn
                    .rsplit(['.', ':'])
                    .next()
                    .is_some_and(|short| short == trait_name)
        })
    };
    for tc in &spec.trait_contracts {
        if matches_dyn_trait(&tc.trait_name) {
            deps.push(ObservedProofDep {
                producer_name: format!("trait_contract::{}", tc.trait_name),
                is_contract_only: true,
                observed_fp: fp_trait_contract(tc),
            });
        }
    }
    for ib in &spec.impl_bindings {
        if matches_dyn_trait(&ib.trait_name) {
            let mut b = FingerprintBuilder::new();
            fp_write_str(&mut b, "zil.dep.spec_impl_binding.v1");
            fp_write_str(&mut b, &ib.trait_name);
            fp_write_str(&mut b, &ib.target_type);
            fp_write_str_slice(&mut b, &ib.method_names);
            fp_write_u64(&mut b, ib.models.len() as u64);
            for m in &ib.models {
                fp_write_fp(&mut b, fp_model_full(m));
            }
            deps.push(ObservedProofDep {
                producer_name: format!("spec_impl_binding::{}::{}", ib.trait_name, ib.target_type),
                is_contract_only: false,
                observed_fp: b.digest(),
            });
        }
    }
}

fn add_named_adt_dep_from_ty_str(ty_str: &str, ir: &IrModule, deps: &mut Vec<ObservedProofDep>) {
    let trimmed = ty_str
        .trim()
        .trim_end_matches(['^', '~'])
        .split('@')
        .next()
        .unwrap_or("")
        .trim();
    let short = trimmed.rsplit(['.', ':']).next().unwrap_or(trimmed);
    for idx in 0..ir.tys.adt_count() {
        let aid = AdtId::from_index(idx);
        let adt = ir.tys.adt(aid);
        let adt_short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
        if adt.name == trimmed || adt_short == short {
            let mut b = FingerprintBuilder::new();
            fp_write_str(&mut b, "zil.dep.adt_def.v1");
            encode_adt_def(
                &mut b,
                aid,
                adt,
                ir,
                &mut BTreeSet::new(),
                &mut BTreeSet::new(),
            );
            deps.push(ObservedProofDep {
                producer_name: format!("adt::{}", adt.name),
                is_contract_only: true,
                observed_fp: b.digest(),
            });
        }
    }
}

fn collect_adts_in_ty(
    ty: TyId,
    ir: &IrModule,
    out: &mut BTreeSet<AdtId>,
    seen: &mut BTreeSet<TyId>,
) {
    if !seen.insert(ty) {
        return;
    }
    let Some(kind) = ir.tys.get(ty) else {
        return;
    };
    match kind {
        TyKind::Adt { adt, args } => {
            if out.insert(*adt) {
                for v in &ir.tys.adt(*adt).variants {
                    for f in &v.fields {
                        collect_adts_in_ty(f.ty, ir, out, seen);
                    }
                }
            }
            for &t in &ir.tys.args(*args).tys {
                collect_adts_in_ty(t, ir, out, seen);
            }
        }
        TyKind::Tuple(ts) => {
            for &t in ts {
                collect_adts_in_ty(t, ir, out, seen);
            }
        }
        TyKind::Array { element, .. }
        | TyKind::Slice(element)
        | TyKind::Ref {
            pointee: element, ..
        }
        | TyKind::ScopePtr {
            pointee: element, ..
        }
        | TyKind::RawPtr {
            pointee: element, ..
        } => collect_adts_in_ty(*element, ir, out, seen),
        TyKind::ErrorUnion { ok, err } => {
            collect_adts_in_ty(*ok, ir, out, seen);
            collect_adts_in_ty(*err, ir, out, seen);
        }
        TyKind::FnPtr { params, result } => {
            for &p in params {
                collect_adts_in_ty(p, ir, out, seen);
            }
            collect_adts_in_ty(*result, ir, out, seen);
        }
        TyKind::Closure { def, args } => {
            if let Some(cdef) = ir.tys.closure(*def) {
                for &t in &cdef.captures {
                    collect_adts_in_ty(t, ir, out, seen);
                }
                for &t in &cdef.params {
                    collect_adts_in_ty(t, ir, out, seen);
                }
                collect_adts_in_ty(cdef.result, ir, out, seen);
            }
            for &t in &ir.tys.args(*args).tys {
                collect_adts_in_ty(t, ir, out, seen);
            }
        }
        TyKind::BoxDyn {
            context: Some(ctx), ..
        } => collect_adts_in_ty(*ctx, ir, out, seen),
        TyKind::Opaque(op) => match op {
            OpaqueTy::Mutex { payload }
            | OpaqueTy::MutexGuard { payload, .. }
            | OpaqueTy::Pool { element: payload }
            | OpaqueTy::Cell { inner: payload }
            | OpaqueTy::Vec { element: payload }
            | OpaqueTy::VecIntoIter { element: payload }
            | OpaqueTy::AsyncTask {
                result: payload, ..
            }
            | OpaqueTy::AsyncTaskReservation {
                result: payload, ..
            } => collect_adts_in_ty(*payload, ir, out, seen),
            OpaqueTy::ForeignCallback { params, result } => {
                for &p in params {
                    collect_adts_in_ty(p, ir, out, seen);
                }
                collect_adts_in_ty(*result, ir, out, seen);
            }
            _ => {}
        },
        _ => {}
    }
}

fn collect_dyns_in_ty(
    ty: TyId,
    ir: &IrModule,
    out: &mut BTreeSet<DynId>,
    seen: &mut BTreeSet<TyId>,
) {
    if !seen.insert(ty) {
        return;
    }
    let Some(kind) = ir.tys.get(ty) else {
        return;
    };
    match kind {
        TyKind::Dyn { def, .. } => {
            out.insert(*def);
        }
        TyKind::BoxDyn { def, context, .. } => {
            out.insert(*def);
            if let Some(ctx) = context {
                collect_dyns_in_ty(*ctx, ir, out, seen);
            }
        }
        TyKind::Adt { adt, args } => {
            for v in &ir.tys.adt(*adt).variants {
                for f in &v.fields {
                    collect_dyns_in_ty(f.ty, ir, out, seen);
                }
            }
            for &t in &ir.tys.args(*args).tys {
                collect_dyns_in_ty(t, ir, out, seen);
            }
        }
        TyKind::Tuple(ts) => {
            for &t in ts {
                collect_dyns_in_ty(t, ir, out, seen);
            }
        }
        TyKind::Array { element, .. }
        | TyKind::Slice(element)
        | TyKind::Ref {
            pointee: element, ..
        }
        | TyKind::ScopePtr {
            pointee: element, ..
        }
        | TyKind::RawPtr {
            pointee: element, ..
        } => collect_dyns_in_ty(*element, ir, out, seen),
        TyKind::ErrorUnion { ok, err } => {
            collect_dyns_in_ty(*ok, ir, out, seen);
            collect_dyns_in_ty(*err, ir, out, seen);
        }
        TyKind::FnPtr { params, result } => {
            for &p in params {
                collect_dyns_in_ty(p, ir, out, seen);
            }
            collect_dyns_in_ty(*result, ir, out, seen);
        }
        TyKind::Closure { def, args } => {
            if let Some(cdef) = ir.tys.closure(*def) {
                for &t in &cdef.captures {
                    collect_dyns_in_ty(t, ir, out, seen);
                }
                for &t in &cdef.params {
                    collect_dyns_in_ty(t, ir, out, seen);
                }
                collect_dyns_in_ty(cdef.result, ir, out, seen);
            }
            for &t in &ir.tys.args(*args).tys {
                collect_dyns_in_ty(t, ir, out, seen);
            }
        }
        TyKind::Opaque(op) => match op {
            OpaqueTy::Mutex { payload }
            | OpaqueTy::MutexGuard { payload, .. }
            | OpaqueTy::Pool { element: payload }
            | OpaqueTy::Cell { inner: payload }
            | OpaqueTy::Vec { element: payload }
            | OpaqueTy::VecIntoIter { element: payload }
            | OpaqueTy::AsyncTask {
                result: payload, ..
            }
            | OpaqueTy::AsyncTaskReservation {
                result: payload, ..
            } => collect_dyns_in_ty(*payload, ir, out, seen),
            OpaqueTy::ForeignCallback { params, result } => {
                for &p in params {
                    collect_dyns_in_ty(p, ir, out, seen);
                }
                collect_dyns_in_ty(*result, ir, out, seen);
            }
            _ => {}
        },
        _ => {}
    }
}

// ============================================================================
// Deterministic Span-Free Structural Encoders (Formal AST + Body IR)
// ============================================================================

fn fp_trait_contract(tc: &TraitContract) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.trait_contract.v1");
    fp_write_str(&mut b, &tc.trait_name);
    fp_write_u64(&mut b, tc.models.len() as u64);
    for m in &tc.models {
        fp_write_fp(&mut b, fp_model_full(m));
    }
    let mut spec_fps: Vec<Fingerprint> = tc.method_specs.iter().map(fp_spec_contract).collect();
    spec_fps.sort();
    fp_write_u64(&mut b, spec_fps.len() as u64);
    for sfp in spec_fps {
        fp_write_fp(&mut b, sfp);
    }
    let mut law_fps: Vec<Fingerprint> = tc.laws.iter().map(fp_law_contract).collect();
    law_fps.sort();
    fp_write_u64(&mut b, law_fps.len() as u64);
    for lfp in law_fps {
        fp_write_fp(&mut b, lfp);
    }
    b.digest()
}

fn encode_stmt_anchor_span_free(b: &mut FingerprintBuilder, rec: &FnFormalStmtRecord) {
    fp_write_bool(b, rec.enclosing_loop.is_some());
    if let Some((_, loop_ord)) = rec.enclosing_loop {
        fp_write_u64(b, loop_ord as u64);
    }
    fp_write_u64(b, rec.control_path.len() as u64);
    for step in &rec.control_path {
        match step {
            AstControlStep::IfThen { if_ord, .. } => {
                fp_write_u32(b, 0);
                fp_write_u64(b, *if_ord as u64);
            }
            AstControlStep::IfElse { if_ord, .. } => {
                fp_write_u32(b, 1);
                fp_write_u64(b, *if_ord as u64);
            }
            AstControlStep::MatchArm {
                match_ord,
                arm_idx,
                lit_val,
                ..
            } => {
                fp_write_u32(b, 2);
                fp_write_u64(b, *match_ord as u64);
                fp_write_u64(b, *arm_idx as u64);
                fp_write_bool(b, lit_val.is_some());
                if let Some(v) = lit_val {
                    b.update(&v.to_le_bytes());
                }
            }
            AstControlStep::WhileBody { loop_ord, .. } => {
                fp_write_u32(b, 3);
                fp_write_u64(b, *loop_ord as u64);
            }
            AstControlStep::Closure { closure_ord, .. } => {
                fp_write_u32(b, 4);
                fp_write_u64(b, *closure_ord as u64);
            }
        }
    }
    let encode_neighbor = |b: &mut FingerprintBuilder, n: Option<&AstNeighborHint>| {
        fp_write_bool(b, n.is_some());
        if let Some(h) = n {
            match h {
                AstNeighborHint::AssignLocal(name) => {
                    fp_write_u32(b, 0);
                    fp_write_str(b, name);
                }
                AstNeighborHint::AssignField { base, field } => {
                    fp_write_u32(b, 1);
                    fp_write_str(b, base);
                    fp_write_str(b, field);
                }
                AstNeighborHint::CallIdent(name) => {
                    fp_write_u32(b, 2);
                    fp_write_str(b, name);
                }
                AstNeighborHint::WhileLoop { loop_ord, .. } => {
                    fp_write_u32(b, 3);
                    fp_write_u64(b, *loop_ord as u64);
                }
                AstNeighborHint::IfStmt { .. } => fp_write_u32(b, 4),
                AstNeighborHint::Return => fp_write_u32(b, 5),
                AstNeighborHint::Other => fp_write_u32(b, 6),
            }
        }
    };
    encode_neighbor(b, rec.prev_stmt.as_ref().map(|(_, h)| h));
    encode_neighbor(b, rec.next_stmt.as_ref().map(|(_, h)| h));
}

fn fp_fn_contract(func: &Function, ir: &IrModule, specs: &[&SpecDecl]) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.fn.contract.v1");
    fp_write_fp(&mut b, fp_ir_fn_sig(func, ir));
    let mut spec_fps: Vec<Fingerprint> = specs.iter().map(|sp| fp_spec_contract(sp)).collect();
    spec_fps.sort();
    fp_write_u64(&mut b, spec_fps.len() as u64);
    for sfp in spec_fps {
        fp_write_fp(&mut b, sfp);
    }
    b.digest()
}

fn fp_fn_contract_with_framing(
    func: &Function,
    fn_idx: usize,
    ir: &IrModule,
    specs: &[&SpecDecl],
    may_suspend_fns: &BTreeSet<usize>,
) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.fn.contract_framing.v1");
    fp_write_fp(&mut b, fp_fn_contract(func, ir, specs));
    fp_write_bool(&mut b, may_suspend_fns.contains(&fn_idx));
    let fid = FnId::from_index(fn_idx);
    let pcount = func.body.param_count as usize;
    fp_write_u64(&mut b, pcount as u64);
    for pi in 0..pcount {
        fp_write_bool(&mut b, callee_param_is_readonly_shared(ir, fid, pi, 0));
        match callee_param_written_fields(ir, fid, pi, 0) {
            None => fp_write_bool(&mut b, false),
            Some(fields) => {
                fp_write_bool(&mut b, true);
                fp_write_u64(&mut b, fields.len() as u64);
                for f in fields {
                    fp_write_u32(&mut b, f.0);
                }
            }
        }
    }
    b.digest()
}

fn fp_foreign_contract(fdecl: &ForeignDecl, ir: &IrModule, spec: &SpecModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.foreign.contract.v2");
    encode_foreign_decl(&mut b, fdecl, ir);
    // Hash ordered `extern "C"` parameter names used to bind call-site arguments in `unsafe_drop.rs`!
    let suffix = format!(".{}", fdecl.symbol);
    let ext_params = spec.extern_fn_params.get(&fdecl.symbol).or_else(|| {
        spec.extern_fn_params
            .iter()
            .find(|(k, _)| k.ends_with(&suffix))
            .map(|(_, v)| v)
    });
    fp_write_bool(&mut b, ext_params.is_some());
    if let Some(params) = ext_params {
        fp_write_str_slice(&mut b, params);
    }
    let mut spec_fps: Vec<Fingerprint> = spec
        .specs
        .iter()
        .filter(|sp| {
            let joined = sp.target.join(".");
            let short = sp.target.last().map(String::as_str).unwrap_or("");
            joined == fdecl.symbol || short == fdecl.symbol
        })
        .map(fp_spec_contract)
        .collect();
    spec_fps.sort();
    fp_write_u64(&mut b, spec_fps.len() as u64);
    for sfp in spec_fps {
        fp_write_fp(&mut b, sfp);
    }
    b.digest()
}

pub fn fp_ir_fn_sig(func: &Function, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.fn_sig.v1");
    fp_write_str(&mut b, &func.name);
    encode_fn_sig(&mut b, &func.sig, ir);
    b.digest()
}

/// Deterministic structural Body IR fingerprint (span-free, nominal-id-independent).
pub fn fp_ir_fn_body(func: &Function, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.fn_body.v1");
    fp_write_fp(&mut b, fp_ir_fn_sig(func, ir));
    fp_write_u32(&mut b, func.body.param_count);
    fp_write_u64(&mut b, func.body.locals.len() as u64);
    for ld in &func.body.locals {
        encode_ty(
            &mut b,
            ld.ty,
            ir,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
        );
        fp_write_opt_str(&mut b, ld.name.as_deref());
    }
    fp_write_u64(&mut b, func.body.captures.len() as u64);
    for &c in &func.body.captures {
        encode_ty(&mut b, c, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    fp_write_bool(&mut b, func.body.closure.is_some());
    if let Some(cid) = func.body.closure {
        encode_closure_id(&mut b, cid, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    encode_ty(
        &mut b,
        func.body.result,
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    fp_write_u64(&mut b, func.body.param_env.copy_params.len() as u64);
    for &cp in &func.body.param_env.copy_params {
        fp_write_bool(&mut b, cp);
    }
    fp_write_u64(&mut b, func.body.drop_flags.len() as u64);
    for df in &func.body.drop_flags {
        fp_write_u32(&mut b, df.flag.0);
        encode_place(&mut b, &df.place, ir);
    }
    fp_write_u64(&mut b, func.body.blocks.len() as u64);
    for blk in &func.body.blocks {
        fp_write_u64(&mut b, blk.instructions.len() as u64);
        for inst in &blk.instructions {
            encode_inst_kind(&mut b, &inst.kind, ir);
        }
        encode_terminator(&mut b, &blk.terminator, ir);
    }
    b.digest()
}

/// Deterministic, span-free, nominal-id-independent, and **alpha-invariant** structural Body IR
/// fingerprint for contract semantic dependency closure.
///
/// Identical to [`fp_ir_fn_body`] except local/parameter source names (`ld.name`) are omitted so
/// benign parameter or local variable renaming inside a helper preserves the exact same
/// fingerprint while ANY change to signature, concrete type instantiations, checked operations,
/// conversions, traps, assertions, constants, control flow, or callee identities alters it.
pub fn fp_ir_fn_semantics_alpha_free(func: &Function, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.fn_semantics_alpha_free.v1");
    fp_write_fp(&mut b, fp_ir_fn_sig(func, ir));
    fp_write_u32(&mut b, func.body.param_count);
    fp_write_u64(&mut b, func.body.locals.len() as u64);
    for ld in &func.body.locals {
        encode_ty(
            &mut b,
            ld.ty,
            ir,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
        );
    }
    fp_write_u64(&mut b, func.body.captures.len() as u64);
    for &c in &func.body.captures {
        encode_ty(&mut b, c, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    fp_write_bool(&mut b, func.body.closure.is_some());
    if let Some(cid) = func.body.closure {
        encode_closure_id(&mut b, cid, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    encode_ty(
        &mut b,
        func.body.result,
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    fp_write_u64(&mut b, func.body.param_env.copy_params.len() as u64);
    for &cp in &func.body.param_env.copy_params {
        fp_write_bool(&mut b, cp);
    }
    fp_write_u64(&mut b, func.body.drop_flags.len() as u64);
    for df in &func.body.drop_flags {
        fp_write_u32(&mut b, df.flag.0);
        encode_place(&mut b, &df.place, ir);
    }
    fp_write_u64(&mut b, func.body.blocks.len() as u64);
    for blk in &func.body.blocks {
        fp_write_u64(&mut b, blk.instructions.len() as u64);
        for inst in &blk.instructions {
            encode_inst_kind(&mut b, &inst.kind, ir);
        }
        encode_terminator(&mut b, &blk.terminator, ir);
    }
    b.digest()
}

pub(crate) fn fp_adt_def_structural(adt_id: AdtId, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.adt_def.v1");
    encode_adt_def(
        &mut b,
        adt_id,
        ir.tys.adt(adt_id),
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    b.digest()
}

pub(crate) fn fp_foreign_decl_structural(fd: &ForeignDecl, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.foreign_decl.v1");
    encode_foreign_decl(&mut b, fd, ir);
    b.digest()
}

pub(crate) fn fp_dyn_def_structural(did: DynId, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.dyn_def.v1");
    encode_dyn_id(&mut b, did, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    b.digest()
}

pub(crate) fn fp_ty_structural_pub(ty: TyId, ir: &IrModule) -> Fingerprint {
    fp_ty_structural(ty, ir)
}

pub(crate) fn collect_adts_in_ty_pub(ty: TyId, ir: &IrModule, out: &mut BTreeSet<AdtId>) {
    collect_adts_in_ty(ty, ir, out, &mut BTreeSet::new());
}

pub(crate) fn collect_dyns_in_ty_pub(ty: TyId, ir: &IrModule, out: &mut BTreeSet<DynId>) {
    collect_dyns_in_ty(ty, ir, out, &mut BTreeSet::new());
}

fn fp_dyn_impl(di: &DynImpl, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.dyn_impl.v1");
    encode_dyn_id(
        &mut b,
        di.dyn_id,
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    encode_ty(
        &mut b,
        di.concrete_ty,
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    fp_write_u64(&mut b, di.methods.len() as u64);
    for fid in &di.methods {
        if let Some(mf) = ir.functions.get(fid.index()) {
            fp_write_bool(&mut b, true);
            fp_write_fp(&mut b, fp_ir_fn_body(mf, ir));
        } else {
            fp_write_bool(&mut b, false);
            fp_write_u32(&mut b, fid.0);
        }
    }
    b.digest()
}

fn fp_ty_structural(ty: TyId, ir: &IrModule) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    fp_write_str(&mut b, "zil.dep.ir.ty.v1");
    encode_ty(&mut b, ty, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    b.digest()
}

fn encode_fn_sig(b: &mut FingerprintBuilder, sig: &FnSig, ir: &IrModule) {
    fp_write_u64(b, sig.params.len() as u64);
    for &p in &sig.params {
        encode_ty(b, p, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    encode_ty(
        b,
        sig.result,
        ir,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
    );
    fp_write_u32(b, sig.type_params);
    fp_write_u32(b, sig.region_params);
    match sig.role {
        FnRole::Normal => fp_write_u32(b, 0),
        FnRole::Drop(adt) => {
            fp_write_u32(b, 1);
            fp_write_str(b, &ir.tys.adt(adt).name);
        }
        FnRole::Abandon(adt) => {
            fp_write_u32(b, 2);
            fp_write_str(b, &ir.tys.adt(adt).name);
        }
        FnRole::LinearMethod(adt) => {
            fp_write_u32(b, 3);
            fp_write_str(b, &ir.tys.adt(adt).name);
        }
        FnRole::DynSlotImpl {
            dyn_id,
            concrete_ty,
            slot,
        } => {
            fp_write_u32(b, 4);
            encode_dyn_id(b, dyn_id, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
            encode_ty(
                b,
                concrete_ty,
                ir,
                &mut BTreeSet::new(),
                &mut BTreeSet::new(),
            );
            fp_write_u32(b, slot);
        }
    }
    fp_write_u32(
        b,
        match sig.resume_mode {
            ResumeMode::Local => 0,
            ResumeMode::Transfer => 1,
        },
    );
    fp_write_u64(b, sig.state_contracts.len() as u64);
    for sc in &sig.state_contracts {
        encode_state_contract(b, sc);
    }
}

fn encode_state_contract(b: &mut FingerprintBuilder, sc: &StateContractClause) {
    match sc {
        StateContractClause::RequiresState { param, states } => {
            fp_write_u32(b, 0);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::ProvidesRetired { param } => {
            fp_write_u32(b, 1);
            fp_write_u32(b, *param);
        }
        StateContractClause::ProvidesOnPending { param, states } => {
            fp_write_u32(b, 2);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::ProvidesOnReady { param, states } => {
            fp_write_u32(b, 3);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::ProvidesState { param, states } => {
            fp_write_u32(b, 4);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::ProvidesOnOk { param, states } => {
            fp_write_u32(b, 5);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::ProvidesOnErr { param, states } => {
            fp_write_u32(b, 6);
            fp_write_u32(b, *param);
            fp_write_u64(b, states.0);
        }
        StateContractClause::RequiresApart { param_a, param_b } => {
            fp_write_u32(b, 7);
            fp_write_u32(b, *param_a);
            fp_write_u32(b, *param_b);
        }
        StateContractClause::InvalidationUpperBound => fp_write_u32(b, 8),
        StateContractClause::Invalidates { param, path } => {
            fp_write_u32(b, 9);
            fp_write_u32(b, *param);
            let s = path.as_slice();
            fp_write_u64(b, s.len() as u64);
            for f in s {
                fp_write_u32(b, f.0);
            }
        }
        StateContractClause::AllowsRollback { param } => {
            fp_write_u32(b, 10);
            fp_write_u32(b, *param);
        }
        StateContractClause::ReceiverFieldsBounded => fp_write_u32(b, 11),
        StateContractClause::ReceiverFieldAccess { field, write } => {
            fp_write_u32(b, 12);
            fp_write_u32(b, field.0);
            fp_write_bool(b, *write);
        }
        StateContractClause::ExportedReceiverWhole => fp_write_u32(b, 13),
        StateContractClause::ScopeAccess(sac) => {
            fp_write_u32(b, 14);
            encode_scope_access_contract(b, sac);
        }
        StateContractClause::SyncOnly => fp_write_u32(b, 15),
    }
}

fn encode_scope_access_contract(b: &mut FingerprintBuilder, sac: &ScopeAccessContract) {
    fp_write_u32(b, sac.scope_region);
    fp_write_bool(b, sac.read_all);
    fp_write_bool(b, sac.write_all);
    fp_write_bool(b, sac.place);
    fp_write_u64(b, sac.read_fields.len() as u64);
    for p in &sac.read_fields {
        fp_write_str_slice(b, p);
    }
    fp_write_u64(b, sac.write_fields.len() as u64);
    for p in &sac.write_fields {
        fp_write_str_slice(b, p);
    }
}

fn encode_foreign_decl(b: &mut FingerprintBuilder, fd: &ForeignDecl, ir: &IrModule) {
    fp_write_str(b, &fd.symbol);
    fp_write_u32(
        b,
        match fd.abi {
            ForeignAbi::C => 0,
        },
    );
    fp_write_u64(b, fd.params.len() as u64);
    for &p in &fd.params {
        encode_ty(b, p, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    }
    encode_ty(b, fd.result, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
    fp_write_u64(b, fd.noescape_params.len() as u64);
    for &n in &fd.noescape_params {
        fp_write_u32(b, n);
    }
    fp_write_u32(
        b,
        match fd.callback_role {
            None => 0,
            Some(ForeignCallbackRole::AsyncRegister) => 1,
            Some(ForeignCallbackRole::AsyncRequestClose) => 2,
            Some(ForeignCallbackRole::AsyncPollDrain) => 3,
            Some(ForeignCallbackRole::ThreadAsyncRegister) => 4,
            Some(ForeignCallbackRole::ThreadAsyncRequestClose) => 5,
            Some(ForeignCallbackRole::ThreadAsyncPollDrain) => 6,
            Some(ForeignCallbackRole::ScopedRegister) => 7,
            Some(ForeignCallbackRole::ScopedClose) => 8,
        },
    );
    fp_write_bool(b, fd.thread_async_driver_transfer);
}

fn encode_region(b: &mut FingerprintBuilder, r: Region) {
    match r {
        Region::Static => fp_write_u32(b, 0),
        Region::Param(i) => {
            fp_write_u32(b, 1);
            fp_write_u32(b, i);
        }
        Region::Var(v) => {
            fp_write_u32(b, 2);
            fp_write_u32(b, v.0);
        }
    }
}

fn encode_scope_addr(b: &mut FingerprintBuilder, a: ScopeAddr) {
    fp_write_u32(
        b,
        match a {
            ScopeAddr::Native => 0,
            ScopeAddr::U32 => 1,
            ScopeAddr::U16 => 2,
        },
    );
}

fn encode_mutability(b: &mut FingerprintBuilder, m: Mutability) {
    fp_write_u32(
        b,
        match m {
            Mutability::Shared => 0,
            Mutability::Exclusive => 1,
        },
    );
}

fn encode_int_ty(b: &mut FingerprintBuilder, t: IntTy) {
    fp_write_u32(
        b,
        match t {
            IntTy::I8 => 0,
            IntTy::I16 => 1,
            IntTy::I32 => 2,
            IntTy::I64 => 3,
            IntTy::Isize => 4,
            IntTy::U8 => 5,
            IntTy::U16 => 6,
            IntTy::U32 => 7,
            IntTy::U64 => 8,
            IntTy::Usize => 9,
        },
    );
}

fn encode_float_ty(b: &mut FingerprintBuilder, t: FloatTy) {
    fp_write_u32(
        b,
        match t {
            FloatTy::F32 => 0,
            FloatTy::F64 => 1,
        },
    );
}

fn encode_args(
    b: &mut FingerprintBuilder,
    args_id: ArgsId,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    let args = ir.tys.args(args_id);
    fp_write_u64(b, args.tys.len() as u64);
    for &t in &args.tys {
        encode_ty(b, t, ir, visiting_adts, visiting_dyns);
    }
    fp_write_u64(b, args.regions.len() as u64);
    for &r in &args.regions {
        encode_region(b, r);
    }
}

fn encode_adt_def(
    b: &mut FingerprintBuilder,
    adt_id: AdtId,
    adt: &AdtDef,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    fp_write_str(b, &adt.name);
    if !visiting_adts.insert(adt_id) {
        fp_write_u32(b, 0xFFFF_FFFF);
        return;
    }
    fp_write_u32(
        b,
        match adt.kind {
            AdtKind::Record => 0,
            AdtKind::Enum => 1,
        },
    );
    fp_write_u32(b, adt.type_params);
    fp_write_u32(b, adt.region_params);
    fp_write_bool(b, adt.user_drop);
    fp_write_bool(b, adt.scope_addr.is_some());
    if let Some(sa) = adt.scope_addr {
        encode_scope_addr(b, sa);
    }
    fp_write_bool(b, adt.is_linear);
    fp_write_bool(b, adt.not_send);
    fp_write_bool(b, adt.not_share);
    fp_write_u32(b, adt.min_align.unwrap_or(0));
    fp_write_u64(b, adt.variants.len() as u64);
    for v in &adt.variants {
        fp_write_str(b, &v.name);
        fp_write_u64(b, v.fields.len() as u64);
        for f in &v.fields {
            fp_write_str(b, &f.name);
            encode_ty(b, f.ty, ir, visiting_adts, visiting_dyns);
        }
    }
    visiting_adts.remove(&adt_id);
}

fn encode_closure_id(
    b: &mut FingerprintBuilder,
    cid: ClosureId,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    if let Some(cdef) = ir.tys.closure(cid) {
        fp_write_bool(b, true);
        fp_write_u32(
            b,
            match cdef.kind {
                ClosureKind::Fn => 0,
                ClosureKind::FnMut => 1,
                ClosureKind::FnOnce => 2,
            },
        );
        fp_write_u32(b, cdef.type_params);
        fp_write_u64(b, cdef.captures.len() as u64);
        for &t in &cdef.captures {
            encode_ty(b, t, ir, visiting_adts, visiting_dyns);
        }
        fp_write_u64(b, cdef.params.len() as u64);
        for &t in &cdef.params {
            encode_ty(b, t, ir, visiting_adts, visiting_dyns);
        }
        encode_ty(b, cdef.result, ir, visiting_adts, visiting_dyns);
    } else {
        fp_write_bool(b, false);
        fp_write_u32(b, cid.0);
    }
}

fn encode_dyn_id(
    b: &mut FingerprintBuilder,
    did: DynId,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    let Some(ddef) = ir.tys.get_dyn(did) else {
        fp_write_bool(b, false);
        fp_write_u32(b, did.0);
        return;
    };
    fp_write_bool(b, true);
    fp_write_str(b, &ddef.name);
    if !visiting_dyns.insert(did) {
        fp_write_u32(b, 0xFFFF_FFFF);
        return;
    }
    fp_write_u64(b, ddef.trait_args.len() as u64);
    for &t in &ddef.trait_args {
        encode_ty(b, t, ir, visiting_adts, visiting_dyns);
    }
    fp_write_u64(b, ddef.slots.len() as u64);
    for slot in &ddef.slots {
        fp_write_str(b, &slot.name);
        fp_write_bool(b, slot.receiver.is_some());
        if let Some(m) = slot.receiver {
            encode_mutability(b, m);
        }
        fp_write_u64(b, slot.params.len() as u64);
        for &t in &slot.params {
            encode_ty(b, t, ir, visiting_adts, visiting_dyns);
        }
        encode_ty(b, slot.result, ir, visiting_adts, visiting_dyns);
        fp_write_bool(b, slot.sync_only);
        fp_write_u64(b, slot.scope_contracts.len() as u64);
        for sc in &slot.scope_contracts {
            encode_scope_access_contract(b, sc);
        }
    }
    visiting_dyns.remove(&did);
}

fn encode_ty(
    b: &mut FingerprintBuilder,
    ty: TyId,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    let Some(kind) = ir.tys.get(ty) else {
        fp_write_u32(b, 0xDEAD_0000);
        fp_write_u32(b, ty.0);
        return;
    };
    match kind {
        TyKind::Unit => fp_write_u32(b, 0),
        TyKind::Bool => fp_write_u32(b, 1),
        TyKind::Never => fp_write_u32(b, 2),
        TyKind::Int(i) => {
            fp_write_u32(b, 3);
            encode_int_ty(b, *i);
        }
        TyKind::Float(f) => {
            fp_write_u32(b, 4);
            encode_float_ty(b, *f);
        }
        TyKind::Adt { adt, args } => {
            fp_write_u32(b, 5);
            encode_adt_def(b, *adt, ir.tys.adt(*adt), ir, visiting_adts, visiting_dyns);
            encode_args(b, *args, ir, visiting_adts, visiting_dyns);
        }
        TyKind::Tuple(ts) => {
            fp_write_u32(b, 6);
            fp_write_u64(b, ts.len() as u64);
            for &t in ts {
                encode_ty(b, t, ir, visiting_adts, visiting_dyns);
            }
        }
        TyKind::Array { element, length } => {
            fp_write_u32(b, 7);
            encode_ty(b, *element, ir, visiting_adts, visiting_dyns);
            fp_write_u32(b, *length);
        }
        TyKind::Slice(element) => {
            fp_write_u32(b, 8);
            encode_ty(b, *element, ir, visiting_adts, visiting_dyns);
        }
        TyKind::Ref {
            region,
            mutability,
            pointee,
        } => {
            fp_write_u32(b, 9);
            encode_region(b, *region);
            encode_mutability(b, *mutability);
            encode_ty(b, *pointee, ir, visiting_adts, visiting_dyns);
        }
        TyKind::ScopePtr {
            region,
            addr,
            pointee,
        } => {
            fp_write_u32(b, 10);
            encode_region(b, *region);
            encode_scope_addr(b, *addr);
            encode_ty(b, *pointee, ir, visiting_adts, visiting_dyns);
        }
        TyKind::RawPtr { write, pointee } => {
            fp_write_u32(b, 11);
            fp_write_bool(b, *write);
            encode_ty(b, *pointee, ir, visiting_adts, visiting_dyns);
        }
        TyKind::ErrorUnion { ok, err } => {
            fp_write_u32(b, 12);
            encode_ty(b, *ok, ir, visiting_adts, visiting_dyns);
            encode_ty(b, *err, ir, visiting_adts, visiting_dyns);
        }
        TyKind::FnPtr { params, result } => {
            fp_write_u32(b, 13);
            fp_write_u64(b, params.len() as u64);
            for &p in params {
                encode_ty(b, p, ir, visiting_adts, visiting_dyns);
            }
            encode_ty(b, *result, ir, visiting_adts, visiting_dyns);
        }
        TyKind::Closure { def, args } => {
            fp_write_u32(b, 14);
            encode_closure_id(b, *def, ir, visiting_adts, visiting_dyns);
            encode_args(b, *args, ir, visiting_adts, visiting_dyns);
        }
        TyKind::Dyn { def, regions } => {
            fp_write_u32(b, 15);
            encode_dyn_id(b, *def, ir, visiting_adts, visiting_dyns);
            fp_write_u64(b, regions.len() as u64);
            for &r in regions {
                encode_region(b, r);
            }
        }
        TyKind::BoxDyn {
            def,
            regions,
            context,
        } => {
            fp_write_u32(b, 16);
            encode_dyn_id(b, *def, ir, visiting_adts, visiting_dyns);
            fp_write_u64(b, regions.len() as u64);
            for &r in regions {
                encode_region(b, r);
            }
            fp_write_bool(b, context.is_some());
            if let Some(ctx) = context {
                encode_ty(b, *ctx, ir, visiting_adts, visiting_dyns);
            }
        }
        TyKind::Param(idx) => {
            fp_write_u32(b, 17);
            fp_write_u32(b, *idx);
        }
        TyKind::Opaque(op) => {
            fp_write_u32(b, 18);
            encode_opaque_ty(b, op, ir, visiting_adts, visiting_dyns);
        }
    }
}

fn encode_opaque_ty(
    b: &mut FingerprintBuilder,
    op: &OpaqueTy,
    ir: &IrModule,
    visiting_adts: &mut BTreeSet<AdtId>,
    visiting_dyns: &mut BTreeSet<DynId>,
) {
    match op {
        OpaqueTy::Mutex { payload } => {
            fp_write_u32(b, 0);
            encode_ty(b, *payload, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::MutexGuard { payload, region } => {
            fp_write_u32(b, 1);
            encode_ty(b, *payload, ir, visiting_adts, visiting_dyns);
            encode_region(b, *region);
        }
        OpaqueTy::ForeignHandle => fp_write_u32(b, 2),
        OpaqueTy::CWideString => fp_write_u32(b, 3),
        OpaqueTy::CVoid => fp_write_u32(b, 4),
        OpaqueTy::ForeignCallback { params, result } => {
            fp_write_u32(b, 5);
            fp_write_u64(b, params.len() as u64);
            for &p in params {
                encode_ty(b, p, ir, visiting_adts, visiting_dyns);
            }
            encode_ty(b, *result, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::SyncCell(k) => {
            fp_write_u32(b, 6);
            fp_write_u32(
                b,
                match k {
                    SyncCellKind::I32 => 0,
                    SyncCellKind::I64 => 1,
                    SyncCellKind::Usize => 2,
                },
            );
        }
        OpaqueTy::ScopeArena { addr } => {
            fp_write_u32(b, 7);
            encode_scope_addr(b, *addr);
        }
        OpaqueTy::Pool { element } => {
            fp_write_u32(b, 8);
            encode_ty(b, *element, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::PoolKey { region } => {
            fp_write_u32(b, 9);
            encode_region(b, *region);
        }
        OpaqueTy::Cell { inner } => {
            fp_write_u32(b, 10);
            encode_ty(b, *inner, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::Vec { element } => {
            fp_write_u32(b, 11);
            encode_ty(b, *element, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::VecIntoIter { element } => {
            fp_write_u32(b, 12);
            encode_ty(b, *element, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::AsyncTaskScope { region } => {
            fp_write_u32(b, 13);
            encode_region(b, *region);
        }
        OpaqueTy::AsyncTask { region, result } => {
            fp_write_u32(b, 14);
            encode_region(b, *region);
            encode_ty(b, *result, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::AsyncTaskGroup => fp_write_u32(b, 15),
        OpaqueTy::AsyncTaskReservation { region, result } => {
            fp_write_u32(b, 16);
            encode_region(b, *region);
            encode_ty(b, *result, ir, visiting_adts, visiting_dyns);
        }
        OpaqueTy::SerialExec => fp_write_u32(b, 17),
    }
}

fn encode_place(b: &mut FingerprintBuilder, place: &Place, ir: &IrModule) {
    match place.root {
        PlaceRoot::Local(loc) => {
            fp_write_u32(b, 0);
            fp_write_u32(b, loc.0);
        }
        PlaceRoot::Capture(idx) => {
            fp_write_u32(b, 1);
            fp_write_u32(b, idx);
        }
    }
    fp_write_u64(b, place.projections.len() as u64);
    for proj in &place.projections {
        match proj {
            Projection::Field(fr) => {
                fp_write_u32(b, 0);
                fp_write_str(b, &ir.tys.adt(fr.adt).name);
                fp_write_u32(b, fr.variant.0);
                fp_write_u32(b, fr.field.0);
                encode_args(b, fr.args, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
            }
            Projection::TupleField(idx) => {
                fp_write_u32(b, 1);
                fp_write_u32(b, *idx);
            }
            Projection::ErrorArm(ok) => {
                fp_write_u32(b, 2);
                fp_write_bool(b, *ok);
            }
            Projection::Index(loc) => {
                fp_write_u32(b, 3);
                fp_write_u32(b, loc.0);
            }
            Projection::ConstIndex(c) => {
                fp_write_u32(b, 4);
                fp_write_u32(b, *c);
            }
            Projection::Deref => fp_write_u32(b, 5),
            Projection::CompactDeref(loc) => {
                fp_write_u32(b, 6);
                fp_write_u32(b, loc.0);
            }
        }
    }
}

fn encode_operand(b: &mut FingerprintBuilder, op: &Operand, ir: &IrModule) {
    match op {
        Operand::Copy(p) => {
            fp_write_u32(b, 0);
            encode_place(b, p, ir);
        }
        Operand::Move(p) => {
            fp_write_u32(b, 1);
            encode_place(b, p, ir);
        }
        Operand::Const(cv) => {
            fp_write_u32(b, 2);
            match cv {
                ConstValue::Unit => fp_write_u32(b, 0),
                ConstValue::Bool(v) => {
                    fp_write_u32(b, 1);
                    fp_write_bool(b, *v);
                }
                ConstValue::Int { ty, bits } => {
                    fp_write_u32(b, 2);
                    encode_int_ty(b, *ty);
                    b.update(&bits.to_le_bytes());
                }
                ConstValue::Float { ty, bits } => {
                    fp_write_u32(b, 3);
                    encode_float_ty(b, *ty);
                    fp_write_u64(b, *bits);
                }
            }
        }
        Operand::Pooled(cid) => {
            fp_write_u32(b, 3);
            fp_write_u32(b, cid.0);
        }
    }
}

fn encode_rvalue(b: &mut FingerprintBuilder, rv: &Rvalue, ir: &IrModule) {
    match rv {
        Rvalue::Use(op) => {
            fp_write_u32(b, 0);
            encode_operand(b, op, ir);
        }
        Rvalue::Ref {
            region,
            mutability,
            place,
        } => {
            fp_write_u32(b, 1);
            encode_region(b, *region);
            encode_mutability(b, *mutability);
            encode_place(b, place, ir);
        }
        Rvalue::Reserve { region, place } => {
            fp_write_u32(b, 2);
            encode_region(b, *region);
            encode_place(b, place, ir);
        }
        Rvalue::SliceRef {
            region,
            mutability,
            place,
            start,
            end,
        } => {
            fp_write_u32(b, 3);
            encode_region(b, *region);
            encode_mutability(b, *mutability);
            encode_place(b, place, ir);
            fp_write_bool(b, start.is_some());
            if let Some(s) = start {
                encode_operand(b, s, ir);
            }
            fp_write_bool(b, end.is_some());
            if let Some(e) = end {
                encode_operand(b, e, ir);
            }
        }
        Rvalue::AddrOf { write, place } => {
            fp_write_u32(b, 4);
            fp_write_bool(b, *write);
            encode_place(b, place, ir);
        }
        Rvalue::PtrCast { operand, to } => {
            fp_write_u32(b, 5);
            encode_operand(b, operand, ir);
            encode_ty(b, *to, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
        }
        Rvalue::PtrAdd { ptr, count } => {
            fp_write_u32(b, 6);
            encode_operand(b, ptr, ir);
            encode_operand(b, count, ir);
        }
        Rvalue::UnsizeDyn { operand, to } => {
            fp_write_u32(b, 7);
            encode_operand(b, operand, ir);
            encode_ty(b, *to, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
        }
        Rvalue::Aggregate { kind, operands } => {
            fp_write_u32(b, 8);
            match kind {
                AggregateKind::Tuple => fp_write_u32(b, 0),
                AggregateKind::Adt { adt, variant, args } => {
                    fp_write_u32(b, 1);
                    fp_write_str(b, &ir.tys.adt(*adt).name);
                    fp_write_u32(b, variant.0);
                    encode_args(b, *args, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
                }
                AggregateKind::Array { element } => {
                    fp_write_u32(b, 2);
                    encode_ty(b, *element, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
                }
                AggregateKind::Closure { def, args } => {
                    fp_write_u32(b, 3);
                    encode_closure_id(b, *def, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
                    encode_args(b, *args, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
                }
            }
            fp_write_u64(b, operands.len() as u64);
            for op in operands {
                encode_operand(b, op, ir);
            }
        }
        Rvalue::ErrorUnion { ok, value, ty } => {
            fp_write_u32(b, 9);
            fp_write_bool(b, *ok);
            encode_operand(b, value, ir);
            encode_ty(b, *ty, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
        }
        Rvalue::Unary { op, operand } => {
            fp_write_u32(b, 10);
            fp_write_u32(
                b,
                match op {
                    UnOp::Not => 0,
                    UnOp::Neg => 1,
                    UnOp::WrappingNeg => 2,
                },
            );
            encode_operand(b, operand, ir);
        }
        Rvalue::Binary { op, lhs, rhs } => {
            fp_write_u32(b, 11);
            fp_write_u32(
                b,
                match op {
                    BinOp::Add => 0,
                    BinOp::Sub => 1,
                    BinOp::Mul => 2,
                    BinOp::Div => 3,
                    BinOp::Rem => 4,
                    BinOp::WrappingAdd => 5,
                    BinOp::WrappingSub => 6,
                    BinOp::WrappingMul => 7,
                    BinOp::BitAnd => 8,
                    BinOp::BitOr => 9,
                    BinOp::BitXor => 10,
                    BinOp::Shl => 11,
                    BinOp::Shr => 12,
                    BinOp::Eq => 13,
                    BinOp::Ne => 14,
                    BinOp::Lt => 15,
                    BinOp::Le => 16,
                    BinOp::Gt => 17,
                    BinOp::Ge => 18,
                },
            );
            encode_operand(b, lhs, ir);
            encode_operand(b, rhs, ir);
        }
        Rvalue::Convert { operand, to } => {
            fp_write_u32(b, 12);
            encode_operand(b, operand, ir);
            encode_ty(b, *to, ir, &mut BTreeSet::new(), &mut BTreeSet::new());
        }
        Rvalue::Discriminant(p) => {
            fp_write_u32(b, 13);
            encode_place(b, p, ir);
        }
        Rvalue::ErrorArm(p) => {
            fp_write_u32(b, 14);
            encode_place(b, p, ir);
        }
        Rvalue::Len(p) => {
            fp_write_u32(b, 15);
            encode_place(b, p, ir);
        }
        Rvalue::FnRef(fid) => {
            fp_write_u32(b, 16);
            if let Some(f) = ir.functions.get(fid.index()) {
                fp_write_str(b, &f.name);
            } else {
                fp_write_u32(b, fid.0);
            }
        }
        Rvalue::ForeignFnRef(fid) => {
            fp_write_u32(b, 17);
            if let Some(fd) = ir.foreigns.get(fid.index()) {
                fp_write_str(b, &fd.symbol);
            } else {
                fp_write_u32(b, fid.0);
            }
        }
        Rvalue::StaticUtf(sid) => {
            fp_write_u32(b, 18);
            if let Some(bytes) = ir.statics.get(sid.index()) {
                fp_write_bytes(b, bytes);
            } else {
                fp_write_u32(b, sid.0);
            }
        }
    }
}

fn encode_inst_kind(b: &mut FingerprintBuilder, kind: &InstructionKind, ir: &IrModule) {
    match kind {
        InstructionKind::Assign { dest, value } => {
            fp_write_u32(b, 0);
            encode_place(b, dest, ir);
            encode_rvalue(b, value, ir);
        }
        InstructionKind::Drop { place } => {
            fp_write_u32(b, 1);
            encode_place(b, place, ir);
        }
        InstructionKind::Abandon { place } => {
            fp_write_u32(b, 2);
            encode_place(b, place, ir);
        }
        InstructionKind::Replace { place, value, old } => {
            fp_write_u32(b, 3);
            encode_place(b, place, ir);
            encode_operand(b, value, ir);
            fp_write_u32(b, old.0);
        }
        InstructionKind::Swap { left, right } => {
            fp_write_u32(b, 4);
            encode_place(b, left, ir);
            encode_place(b, right, ir);
        }
        InstructionKind::StorageLive(l) => {
            fp_write_u32(b, 5);
            fp_write_u32(b, l.0);
        }
        InstructionKind::StorageDead(l) => {
            fp_write_u32(b, 6);
            fp_write_u32(b, l.0);
        }
        InstructionKind::ScopeEnter(s) => {
            fp_write_u32(b, 7);
            fp_write_u32(b, s.0);
        }
        InstructionKind::ScopeExit { scope, exit } => {
            fp_write_u32(b, 8);
            fp_write_u32(b, scope.0);
            fp_write_u32(
                b,
                match exit {
                    ScopeExit::Fallthrough => 0,
                    ScopeExit::Return => 1,
                    ScopeExit::Error => 2,
                    ScopeExit::Break => 3,
                    ScopeExit::Continue => 4,
                },
            );
        }
        InstructionKind::UnsafeEnter => fp_write_u32(b, 9),
        InstructionKind::UnsafeExit => fp_write_u32(b, 10),
        InstructionKind::SyncEnter => fp_write_u32(b, 11),
        InstructionKind::SyncExit => fp_write_u32(b, 12),
        InstructionKind::SerialEnter { exec, scope } => {
            fp_write_u32(b, 13);
            fp_write_u32(b, exec.0);
            fp_write_u32(b, scope.0);
        }
        InstructionKind::SerialExit { exec } => {
            fp_write_u32(b, 14);
            fp_write_u32(b, exec.0);
        }
        InstructionKind::RegisterDefer { scope, closure } => {
            fp_write_u32(b, 15);
            fp_write_u32(b, scope.0);
            encode_operand(b, closure, ir);
        }
    }
}

fn encode_memory_order(b: &mut FingerprintBuilder, o: MemoryOrder) {
    fp_write_u32(
        b,
        match o {
            MemoryOrder::Relaxed => 0,
            MemoryOrder::Acquire => 1,
            MemoryOrder::Release => 2,
            MemoryOrder::AcqRel => 3,
            MemoryOrder::SeqCst => 4,
        },
    );
}

fn encode_intrinsic(b: &mut FingerprintBuilder, op: IntrinsicOp) {
    match op {
        IntrinsicOp::MutexCreate => fp_write_u32(b, 0),
        IntrinsicOp::MutexLock => fp_write_u32(b, 1),
        IntrinsicOp::MutexValue => fp_write_u32(b, 2),
        IntrinsicOp::MutexUnlock => fp_write_u32(b, 3),
        IntrinsicOp::SyncLoad => fp_write_u32(b, 4),
        IntrinsicOp::SyncStore => fp_write_u32(b, 5),
        IntrinsicOp::SyncFetchAdd => fp_write_u32(b, 6),
        IntrinsicOp::SyncCompareExchange => fp_write_u32(b, 7),
        IntrinsicOp::BoxDynCreate => fp_write_u32(b, 8),
        IntrinsicOp::SyncInit => fp_write_u32(b, 9),
        IntrinsicOp::ScopedCallback => fp_write_u32(b, 10),
        IntrinsicOp::SyncLoadOrdered(o) => {
            fp_write_u32(b, 11);
            encode_memory_order(b, o);
        }
        IntrinsicOp::SyncStoreOrdered(o) => {
            fp_write_u32(b, 12);
            encode_memory_order(b, o);
        }
        IntrinsicOp::SyncFetchAddOrdered(o) => {
            fp_write_u32(b, 13);
            encode_memory_order(b, o);
        }
        IntrinsicOp::SyncExchangeOrdered(o) => {
            fp_write_u32(b, 14);
            encode_memory_order(b, o);
        }
        IntrinsicOp::SyncCompareExchangeOrdered { success, failure } => {
            fp_write_u32(b, 15);
            encode_memory_order(b, success);
            encode_memory_order(b, failure);
        }
        IntrinsicOp::CNull => fp_write_u32(b, 16),
        IntrinsicOp::CCallback => fp_write_u32(b, 17),
        IntrinsicOp::ScopeArenaNew { addr } => {
            fp_write_u32(b, 18);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::ScopeArenaReset => fp_write_u32(b, 19),
        IntrinsicOp::ScopePlace { addr } => {
            fp_write_u32(b, 20);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::ScopeTryPlace { addr } => {
            fp_write_u32(b, 21);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::PoolNew => fp_write_u32(b, 22),
        IntrinsicOp::PoolPut => fp_write_u32(b, 23),
        IntrinsicOp::PoolGet { mutability } => {
            fp_write_u32(b, 24);
            encode_mutability(b, mutability);
        }
        IntrinsicOp::PoolRemove => fp_write_u32(b, 25),
        IntrinsicOp::PoolLen => fp_write_u32(b, 26),
        IntrinsicOp::ScopeMergeBegin { addr } => {
            fp_write_u32(b, 27);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::ScopeMergeCommit { addr } => {
            fp_write_u32(b, 28);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::ScopeMergeRollback { addr } => {
            fp_write_u32(b, 29);
            encode_scope_addr(b, addr);
        }
        IntrinsicOp::CellNew => fp_write_u32(b, 30),
        IntrinsicOp::CellGet => fp_write_u32(b, 31),
        IntrinsicOp::CellSet => fp_write_u32(b, 32),
        IntrinsicOp::CellReplace => fp_write_u32(b, 33),
        IntrinsicOp::YieldNow => fp_write_u32(b, 34),
        IntrinsicOp::VecNew => fp_write_u32(b, 35),
        IntrinsicOp::VecLen => fp_write_u32(b, 36),
        IntrinsicOp::VecCapacity => fp_write_u32(b, 37),
        IntrinsicOp::VecReserve => fp_write_u32(b, 38),
        IntrinsicOp::VecPush => fp_write_u32(b, 39),
        IntrinsicOp::VecTryPush => fp_write_u32(b, 40),
        IntrinsicOp::VecPop => fp_write_u32(b, 41),
        IntrinsicOp::VecTruncate => fp_write_u32(b, 42),
        IntrinsicOp::VecBorrow { mutability } => {
            fp_write_u32(b, 43);
            encode_mutability(b, mutability);
        }
        IntrinsicOp::VecSlice { mutability } => {
            fp_write_u32(b, 44);
            encode_mutability(b, mutability);
        }
        IntrinsicOp::VecIntoIter => fp_write_u32(b, 45),
        IntrinsicOp::VecIntoIterNext => fp_write_u32(b, 46),
        IntrinsicOp::VecIntoIterLen => fp_write_u32(b, 47),
        IntrinsicOp::TaskScopeNew => fp_write_u32(b, 48),
        IntrinsicOp::TaskScopeWait => fp_write_u32(b, 49),
        IntrinsicOp::TaskScopeCancelWait => fp_write_u32(b, 50),
        IntrinsicOp::GoSpawn => fp_write_u32(b, 51),
        IntrinsicOp::TaskWait => fp_write_u32(b, 52),
        IntrinsicOp::TaskCancel => fp_write_u32(b, 53),
        IntrinsicOp::SelectRace => fp_write_u32(b, 54),
        IntrinsicOp::AsyncIsCancelled => fp_write_u32(b, 55),
        IntrinsicOp::TaskIsReady => fp_write_u32(b, 56),
        IntrinsicOp::AsyncBlocking => fp_write_u32(b, 57),
        IntrinsicOp::TaskGroupNew => fp_write_u32(b, 58),
        IntrinsicOp::TaskGroupCapacity => fp_write_u32(b, 59),
        IntrinsicOp::TaskGroupAvailable => fp_write_u32(b, 60),
        IntrinsicOp::TaskTryReserve => fp_write_u32(b, 61),
        IntrinsicOp::TaskReserveStart => fp_write_u32(b, 62),
        IntrinsicOp::AsyncSleepUntil => fp_write_u32(b, 63),
        IntrinsicOp::AsyncWaitI32 => fp_write_u32(b, 64),
        IntrinsicOp::AsyncWakeI32 => fp_write_u32(b, 65),
        IntrinsicOp::AsyncWaitI64 => fp_write_u32(b, 66),
        IntrinsicOp::AsyncWakeI64 => fp_write_u32(b, 67),
        IntrinsicOp::AsyncTaskScopeEpoch => fp_write_u32(b, 68),
        IntrinsicOp::AsyncWaitTaskScope => fp_write_u32(b, 69),
        IntrinsicOp::AsyncIoWait => fp_write_u32(b, 70),
        IntrinsicOp::AsyncIoClose => fp_write_u32(b, 71),
        IntrinsicOp::TryJoin => fp_write_u32(b, 72),
        IntrinsicOp::SerialExecNew => fp_write_u32(b, 73),
    }
}

fn encode_trap_kind(b: &mut FingerprintBuilder, t: TrapKind) {
    fp_write_u32(
        b,
        match t {
            TrapKind::Bounds => 0,
            TrapKind::Overflow => 1,
            TrapKind::DivideByZero => 2,
            TrapKind::Conversion => 3,
            TrapKind::Explicit => 4,
            TrapKind::Cancel => 5,
        },
    );
}

fn encode_terminator(b: &mut FingerprintBuilder, term: &Terminator, ir: &IrModule) {
    match term {
        Terminator::Goto { target } => {
            fp_write_u32(b, 0);
            fp_write_u32(b, target.0);
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            fp_write_u32(b, 1);
            encode_operand(b, discr, ir);
            fp_write_u64(b, arms.len() as u64);
            for &(val, tgt) in arms {
                b.update(&val.to_le_bytes());
                fp_write_u32(b, tgt.0);
            }
            fp_write_u32(b, otherwise.0);
        }
        Terminator::Return { value } => {
            fp_write_u32(b, 2);
            encode_operand(b, value, ir);
        }
        Terminator::Call {
            callee,
            args,
            dest,
            target,
            cancel,
        } => {
            fp_write_u32(b, 3);
            match callee {
                Callee::Direct(fid) => {
                    fp_write_u32(b, 0);
                    if let Some(f) = ir.functions.get(fid.index()) {
                        fp_write_str(b, &f.name);
                    } else {
                        fp_write_u32(b, fid.0);
                    }
                }
                Callee::Indirect(op) => {
                    fp_write_u32(b, 1);
                    encode_operand(b, op, ir);
                }
                Callee::Closure { closure, mode } => {
                    fp_write_u32(b, 2);
                    encode_place(b, closure, ir);
                    fp_write_u32(
                        b,
                        match mode {
                            ClosureCallMode::Shared => 0,
                            ClosureCallMode::Mut => 1,
                            ClosureCallMode::Once => 2,
                        },
                    );
                }
                Callee::DynSlot { object, slot } => {
                    fp_write_u32(b, 3);
                    encode_operand(b, object, ir);
                    fp_write_u32(b, *slot);
                }
                Callee::Foreign(fid) => {
                    fp_write_u32(b, 4);
                    if let Some(fd) = ir.foreigns.get(fid.index()) {
                        fp_write_str(b, &fd.symbol);
                    } else {
                        fp_write_u32(b, fid.0);
                    }
                }
                Callee::Intrinsic(op) => {
                    fp_write_u32(b, 5);
                    encode_intrinsic(b, *op);
                }
            }
            fp_write_u64(b, args.len() as u64);
            for a in args {
                encode_operand(b, a, ir);
            }
            encode_place(b, dest, ir);
            fp_write_u32(b, target.0);
            fp_write_bool(b, cancel.is_some());
            if let Some(c) = cancel {
                fp_write_u32(b, c.0);
            }
        }
        Terminator::Assert {
            cond,
            expected,
            target,
            trap,
        } => {
            fp_write_u32(b, 4);
            encode_operand(b, cond, ir);
            fp_write_bool(b, *expected);
            fp_write_u32(b, target.0);
            encode_trap_kind(b, *trap);
        }
        Terminator::Unreachable => fp_write_u32(b, 5),
        Terminator::Trap(t) => {
            fp_write_u32(b, 6);
            encode_trap_kind(b, *t);
        }
    }
}

// ============================================================================
// Formal AST Deterministic Encoders & Name Collectors
// ============================================================================

fn encode_formal_expr(b: &mut FingerprintBuilder, e: &FormalExpr) {
    match e {
        FormalExpr::Bool(v) => {
            fp_write_u32(b, 0);
            fp_write_bool(b, *v);
        }
        FormalExpr::Int(v) => {
            fp_write_u32(b, 1);
            fp_write_str(b, &v.to_string());
        }
        FormalExpr::Str(s) => {
            fp_write_u32(b, 2);
            fp_write_str(b, s);
        }
        FormalExpr::Ident(id) => {
            fp_write_u32(b, 3);
            fp_write_str(b, id);
        }
        FormalExpr::EmptySeq => fp_write_u32(b, 4),
        FormalExpr::ListLit(xs) => {
            fp_write_u32(b, 5);
            fp_write_expr_slice(b, xs);
        }
        FormalExpr::Unary { op, expr } => {
            fp_write_u32(b, 6);
            fp_write_u32(
                b,
                match op {
                    FormalUnOp::Not => 0,
                    FormalUnOp::Neg => 1,
                    FormalUnOp::WrappingNeg => 2,
                    FormalUnOp::BitNot => 3,
                },
            );
            encode_formal_expr(b, expr);
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            fp_write_u32(b, 7);
            fp_write_u32(
                b,
                match op {
                    FormalBinOp::Add => 0,
                    FormalBinOp::Sub => 1,
                    FormalBinOp::Mul => 2,
                    FormalBinOp::Div => 3,
                    FormalBinOp::Mod => 4,
                    FormalBinOp::Concat => 5,
                    FormalBinOp::Eq => 6,
                    FormalBinOp::Ne => 7,
                    FormalBinOp::Lt => 8,
                    FormalBinOp::Le => 9,
                    FormalBinOp::Gt => 10,
                    FormalBinOp::Ge => 11,
                    FormalBinOp::And => 12,
                    FormalBinOp::Or => 13,
                    FormalBinOp::Implies => 14,
                    FormalBinOp::Iff => 15,
                    FormalBinOp::WrappingAdd => 16,
                    FormalBinOp::WrappingSub => 17,
                    FormalBinOp::WrappingMul => 18,
                    FormalBinOp::BitAnd => 19,
                    FormalBinOp::BitOr => 20,
                    FormalBinOp::BitXor => 21,
                    FormalBinOp::Shl => 22,
                    FormalBinOp::Shr => 23,
                },
            );
            encode_formal_expr(b, lhs);
            encode_formal_expr(b, rhs);
        }
        FormalExpr::Cast { expr, ty } => {
            fp_write_u32(b, 20);
            encode_formal_expr(b, expr);
            fp_write_str(b, ty);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            fp_write_u32(b, 8);
            encode_formal_expr(b, cond);
            encode_formal_expr(b, then_br);
            encode_formal_expr(b, else_br);
        }
        FormalExpr::Field { base, name } => {
            fp_write_u32(b, 9);
            encode_formal_expr(b, base);
            fp_write_str(b, name);
        }
        FormalExpr::Deref(inner) => {
            fp_write_u32(b, 10);
            encode_formal_expr(b, inner);
        }
        FormalExpr::Index { base, index } => {
            fp_write_u32(b, 11);
            encode_formal_expr(b, base);
            encode_formal_expr(b, index);
        }
        FormalExpr::Slice { base, start, end } => {
            fp_write_u32(b, 12);
            encode_formal_expr(b, base);
            fp_write_opt_expr(b, start.as_deref());
            fp_write_opt_expr(b, end.as_deref());
        }
        FormalExpr::Call { callee, args } => {
            fp_write_u32(b, 13);
            fp_write_str(b, callee);
            fp_write_expr_slice(b, args);
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            fp_write_u32(b, 14);
            encode_formal_expr(b, receiver);
            fp_write_str(b, method);
            fp_write_expr_slice(b, args);
        }
        FormalExpr::Lambda { params, body } => {
            fp_write_u32(b, 15);
            fp_write_str_slice(b, params);
            encode_formal_expr(b, body);
        }
        FormalExpr::Old(inner) => {
            fp_write_u32(b, 16);
            encode_formal_expr(b, inner);
        }
        FormalExpr::Final(inner) => {
            fp_write_u32(b, 17);
            encode_formal_expr(b, inner);
        }
        FormalExpr::Contribution(inner) => {
            fp_write_u32(b, 18);
            encode_formal_expr(b, inner);
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            fp_write_u32(b, 19);
            fp_write_u32(
                b,
                match kind {
                    FormalQuant::Forall => 0,
                    FormalQuant::Exists => 1,
                },
            );
            fp_write_str(b, var);
            fp_write_str(b, ty);
            encode_formal_expr(b, body);
        }
    }
}

fn encode_ghost_stmt(b: &mut FingerprintBuilder, g: &GhostStmt) {
    match g {
        GhostStmt::Assign { target, value } => {
            fp_write_u32(b, 0);
            fp_write_str(b, target);
            encode_formal_expr(b, value);
        }
        GhostStmt::OrAssign { target, value } => {
            fp_write_u32(b, 1);
            fp_write_str(b, target);
            encode_formal_expr(b, value);
        }
        GhostStmt::AddAssign { target, value } => {
            fp_write_u32(b, 2);
            fp_write_str(b, target);
            encode_formal_expr(b, value);
        }
        GhostStmt::Assert(e) => {
            fp_write_u32(b, 3);
            encode_formal_expr(b, e);
        }
        GhostStmt::Consume(e) => {
            fp_write_u32(b, 4);
            encode_formal_expr(b, e);
        }
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            fp_write_u32(b, 5);
            encode_formal_expr(b, cond);
            fp_write_u64(b, then_stmts.len() as u64);
            for s in then_stmts {
                encode_ghost_stmt(b, s);
            }
            fp_write_u64(b, else_stmts.len() as u64);
            for s in else_stmts {
                encode_ghost_stmt(b, s);
            }
        }
    }
}

fn encode_after_clause(b: &mut FingerprintBuilder, a: &AfterClause) {
    fp_write_u32(
        b,
        match a.phase {
            AfterPhase::Body => 0,
            AfterPhase::Cleanup => 1,
            AfterPhase::All => 2,
        },
    );
    fp_write_str(b, &a.callee);
    fp_write_str_slice(b, &a.args);
    fp_write_opt_str(b, a.ret.as_deref());
    fp_write_u64(b, a.stmts.len() as u64);
    for s in &a.stmts {
        encode_ghost_stmt(b, s);
    }
}

fn encode_proof_step(b: &mut FingerprintBuilder, step: &ProofStep) {
    match step {
        ProofStep::Refl => fp_write_u32(b, 0),
        ProofStep::Smt => fp_write_u32(b, 1),
        ProofStep::Induct { var, base, step } => {
            fp_write_u32(b, 2);
            fp_write_str(b, var);
            fp_write_proof_steps(b, base);
            fp_write_proof_steps(b, step);
        }
        ProofStep::Cases { expr, branches } => {
            fp_write_u32(b, 3);
            encode_formal_expr(b, expr);
            fp_write_u64(b, branches.len() as u64);
            for (tag, steps) in branches {
                fp_write_str(b, tag);
                fp_write_proof_steps(b, steps);
            }
        }
        ProofStep::Rw { lemma, reverse } => {
            fp_write_u32(b, 4);
            fp_write_str(b, lemma);
            fp_write_bool(b, *reverse);
        }
        ProofStep::Apply { lemma, args } => {
            fp_write_u32(b, 5);
            fp_write_str(b, lemma);
            fp_write_expr_slice(b, args);
        }
        ProofStep::UseIh { args } => {
            fp_write_u32(b, 6);
            fp_write_expr_slice(b, args);
        }
        ProofStep::Have { name, prop, by } => {
            fp_write_u32(b, 7);
            fp_write_str(b, name);
            encode_formal_expr(b, prop);
            fp_write_proof_steps(b, by);
        }
        ProofStep::Calc(xs) => {
            fp_write_u32(b, 8);
            fp_write_expr_slice(b, xs);
        }
        ProofStep::Consume(e) => {
            fp_write_u32(b, 9);
            encode_formal_expr(b, e);
        }
        ProofStep::Assert(e) => {
            fp_write_u32(b, 10);
            encode_formal_expr(b, e);
        }
    }
}

fn encode_formal_clause(b: &mut FingerprintBuilder, cl: &FormalClause) {
    match cl {
        FormalClause::Requires(e) => {
            fp_write_u32(b, 0);
            encode_formal_expr(b, e);
        }
        FormalClause::Ensures(e) => {
            fp_write_u32(b, 1);
            encode_formal_expr(b, e);
        }
        FormalClause::EnsuresCancel(e) => {
            fp_write_u32(b, 2);
            encode_formal_expr(b, e);
        }
        FormalClause::Invariant(e) => {
            fp_write_u32(b, 3);
            encode_formal_expr(b, e);
        }
        FormalClause::Decreases(e) => {
            fp_write_u32(b, 4);
            encode_formal_expr(b, e);
        }
        FormalClause::NoTrap => fp_write_u32(b, 5),
        FormalClause::NoAlloc => fp_write_u32(b, 6),
        FormalClause::NoOom => fp_write_u32(b, 7),
        FormalClause::Stable(e) => {
            fp_write_u32(b, 8);
            encode_formal_expr(b, e);
        }
        FormalClause::Reason(r) => {
            fp_write_u32(b, 9);
            fp_write_str(b, r);
        }
        FormalClause::GhostLet { name, value } => {
            fp_write_u32(b, 10);
            fp_write_str(b, name);
            encode_formal_expr(b, value);
        }
        FormalClause::GhostVar { name, value } => {
            fp_write_u32(b, 11);
            fp_write_str(b, name);
            encode_formal_expr(b, value);
        }
        FormalClause::After(a) => {
            fp_write_u32(b, 12);
            encode_after_clause(b, a);
        }
        FormalClause::Satisfies {
            target,
            protocol,
            args,
        } => {
            fp_write_u32(b, 13);
            fp_write_str(b, target);
            fp_write_str(b, protocol);
            fp_write_u64(b, args.len() as u64);
            for (k, v) in args {
                fp_write_str(b, k);
                encode_formal_expr(b, v);
            }
        }
        FormalClause::ProofBlock(steps) => {
            fp_write_u32(b, 14);
            fp_write_proof_steps(b, steps);
        }
        FormalClause::Terminates => fp_write_u32(b, 15),
        FormalClause::Modifies(e) => {
            fp_write_u32(b, 16);
            encode_formal_expr(b, e);
        }
    }
}

fn encode_formal_stmt_node(b: &mut FingerprintBuilder, node: &FormalStmtNode) {
    match node {
        FormalStmtNode::Proof(steps) => {
            fp_write_u32(b, 0);
            fp_write_proof_steps(b, steps);
        }
        FormalStmtNode::Invariant(e) => {
            fp_write_u32(b, 1);
            encode_formal_expr(b, e);
        }
        FormalStmtNode::Assert(e) => {
            fp_write_u32(b, 2);
            encode_formal_expr(b, e);
        }
        FormalStmtNode::Reason(s) => {
            fp_write_u32(b, 3);
            fp_write_str(b, s);
        }
        FormalStmtNode::Decreases(e) => {
            fp_write_u32(b, 4);
            encode_formal_expr(b, e);
        }
        FormalStmtNode::Ghost(gs) => {
            fp_write_u32(b, 5);
            fp_write_u64(b, gs.len() as u64);
            for g in gs {
                encode_ghost_stmt(b, g);
            }
        }
    }
}

fn fp_write_clauses_contract_only(b: &mut FingerprintBuilder, clauses: &[FormalClause]) {
    let contract_clauses: Vec<&FormalClause> = clauses
        .iter()
        .filter(|cl| !matches!(cl, FormalClause::ProofBlock(_) | FormalClause::Reason(_)))
        .collect();
    fp_write_u64(b, contract_clauses.len() as u64);
    for cl in contract_clauses {
        encode_formal_clause(b, cl);
    }
}

fn fp_write_clauses_all(b: &mut FingerprintBuilder, clauses: &[FormalClause]) {
    fp_write_u64(b, clauses.len() as u64);
    for cl in clauses {
        encode_formal_clause(b, cl);
    }
}

fn fp_write_proof_steps(b: &mut FingerprintBuilder, steps: &[ProofStep]) {
    fp_write_u64(b, steps.len() as u64);
    for s in steps {
        encode_proof_step(b, s);
    }
}

fn fp_write_expr_slice(b: &mut FingerprintBuilder, exprs: &[FormalExpr]) {
    fp_write_u64(b, exprs.len() as u64);
    for e in exprs {
        encode_formal_expr(b, e);
    }
}

fn fp_write_opt_expr(b: &mut FingerprintBuilder, expr: Option<&FormalExpr>) {
    fp_write_bool(b, expr.is_some());
    if let Some(e) = expr {
        encode_formal_expr(b, e);
    }
}

fn collect_expr_names(e: &FormalExpr, out: &mut BTreeSet<String>) {
    match e {
        FormalExpr::Ident(id) => {
            out.insert(id.clone());
        }
        FormalExpr::Call { callee, args } => {
            out.insert(callee.clone());
            for a in args {
                collect_expr_names(a, out);
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            out.insert(method.clone());
            collect_expr_names(receiver, out);
            for a in args {
                collect_expr_names(a, out);
            }
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_expr_names(x, out);
            }
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Quant { body: expr, .. } => collect_expr_names(expr, out),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_expr_names(lhs, out);
            collect_expr_names(rhs, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_expr_names(cond, out);
            collect_expr_names(then_br, out);
            collect_expr_names(else_br, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_expr_names(base, out);
            if let Some(s) = start {
                collect_expr_names(s, out);
            }
            if let Some(en) = end {
                collect_expr_names(en, out);
            }
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {}
    }
}

fn collect_ghost_stmt_names(g: &GhostStmt, out: &mut BTreeSet<String>) {
    match g {
        GhostStmt::Assign { value, .. }
        | GhostStmt::OrAssign { value, .. }
        | GhostStmt::AddAssign { value, .. }
        | GhostStmt::Assert(value)
        | GhostStmt::Consume(value) => collect_expr_names(value, out),
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            collect_expr_names(cond, out);
            for s in then_stmts {
                collect_ghost_stmt_names(s, out);
            }
            for s in else_stmts {
                collect_ghost_stmt_names(s, out);
            }
        }
    }
}

pub(crate) fn collect_proof_step_refs(
    steps: &[ProofStep],
    lemmas: &mut BTreeSet<String>,
    expr_refs: &mut BTreeSet<String>,
) {
    for step in steps {
        match step {
            ProofStep::Rw { lemma, .. } => {
                lemmas.insert(lemma.clone());
            }
            ProofStep::Apply { lemma, args } => {
                lemmas.insert(lemma.clone());
                for a in args {
                    collect_expr_names(a, expr_refs);
                }
            }
            ProofStep::Induct { base, step, .. } => {
                collect_proof_step_refs(base, lemmas, expr_refs);
                collect_proof_step_refs(step, lemmas, expr_refs);
            }
            ProofStep::Cases { expr, branches } => {
                collect_expr_names(expr, expr_refs);
                for (_, bsteps) in branches {
                    collect_proof_step_refs(bsteps, lemmas, expr_refs);
                }
            }
            ProofStep::UseIh { args } | ProofStep::Calc(args) => {
                for a in args {
                    collect_expr_names(a, expr_refs);
                }
            }
            ProofStep::Have { prop, by, .. } => {
                collect_expr_names(prop, expr_refs);
                collect_proof_step_refs(by, lemmas, expr_refs);
            }
            ProofStep::Consume(e) | ProofStep::Assert(e) => collect_expr_names(e, expr_refs),
            ProofStep::Refl | ProofStep::Smt => {}
        }
    }
}

fn collect_clause_names(
    cl: &FormalClause,
    lemmas: &mut BTreeSet<String>,
    expr_refs: &mut BTreeSet<String>,
) {
    match cl {
        FormalClause::Requires(e)
        | FormalClause::Ensures(e)
        | FormalClause::EnsuresCancel(e)
        | FormalClause::Invariant(e)
        | FormalClause::Decreases(e)
        | FormalClause::Stable(e)
        | FormalClause::Modifies(e)
        | FormalClause::GhostLet { value: e, .. }
        | FormalClause::GhostVar { value: e, .. } => collect_expr_names(e, expr_refs),
        FormalClause::After(a) => {
            for s in &a.stmts {
                collect_ghost_stmt_names(s, expr_refs);
            }
        }
        FormalClause::Satisfies { args, .. } => {
            for (_, v) in args {
                collect_expr_names(v, expr_refs);
            }
        }
        FormalClause::ProofBlock(steps) => collect_proof_step_refs(steps, lemmas, expr_refs),
        FormalClause::NoTrap
        | FormalClause::NoAlloc
        | FormalClause::NoOom
        | FormalClause::Terminates
        | FormalClause::Reason(_) => {}
    }
}

// ============================================================================
// Low-Level Deterministic Primitives (Fingerprint & Binary Wire Helpers)
// ============================================================================

fn fp_write_u32(b: &mut FingerprintBuilder, v: u32) {
    b.update(&v.to_le_bytes());
}

fn fp_write_u64(b: &mut FingerprintBuilder, v: u64) {
    b.update(&v.to_le_bytes());
}

fn fp_write_bool(b: &mut FingerprintBuilder, v: bool) {
    b.update(&[u8::from(v)]);
}

fn fp_write_str(b: &mut FingerprintBuilder, s: &str) {
    fp_write_u64(b, s.len() as u64);
    b.update(s.as_bytes());
}

fn fp_write_bytes(b: &mut FingerprintBuilder, bytes: &[u8]) {
    fp_write_u64(b, bytes.len() as u64);
    b.update(bytes);
}

fn fp_write_fp(b: &mut FingerprintBuilder, fp: Fingerprint) {
    b.update(&fp.0);
}

fn fp_write_opt_str(b: &mut FingerprintBuilder, s: Option<&str>) {
    fp_write_bool(b, s.is_some());
    if let Some(v) = s {
        fp_write_str(b, v);
    }
}

fn fp_write_str_slice(b: &mut FingerprintBuilder, items: &[String]) {
    fp_write_u64(b, items.len() as u64);
    for s in items {
        fp_write_str(b, s);
    }
}

fn fp_write_str_pairs(b: &mut FingerprintBuilder, pairs: &[(String, String)]) {
    fp_write_u64(b, pairs.len() as u64);
    for (k, v) in pairs {
        fp_write_str(b, k);
        fp_write_str(b, v);
    }
}

fn wire_write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn wire_write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn wire_write_str(out: &mut Vec<u8>, s: &str) {
    wire_write_u64(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn wire_read_exact<'a>(cursor: &mut &'a [u8], n: usize) -> Result<&'a [u8], ProofWireError> {
    if cursor.len() < n {
        return Err(ProofWireError::UnexpectedEof);
    }
    let (head, rest) = cursor.split_at(n);
    *cursor = rest;
    Ok(head)
}

fn wire_read_u8(cursor: &mut &[u8]) -> Result<u8, ProofWireError> {
    Ok(wire_read_exact(cursor, 1)?[0])
}

fn wire_read_bool(cursor: &mut &[u8]) -> Result<bool, ProofWireError> {
    match wire_read_u8(cursor)? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(ProofWireError::InvalidBool(other)),
    }
}

fn wire_read_u32(cursor: &mut &[u8]) -> Result<u32, ProofWireError> {
    let b = wire_read_exact(cursor, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn wire_read_i32(cursor: &mut &[u8]) -> Result<i32, ProofWireError> {
    let b = wire_read_exact(cursor, 4)?;
    Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn wire_read_u64(cursor: &mut &[u8]) -> Result<u64, ProofWireError> {
    let b = wire_read_exact(cursor, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn wire_read_str(cursor: &mut &[u8]) -> Result<String, ProofWireError> {
    let len = wire_read_u64(cursor)?;
    let len_usize = usize::try_from(len).map_err(|_| ProofWireError::UnexpectedEof)?;
    let bytes = wire_read_exact(cursor, len_usize)?;
    String::from_utf8(bytes.to_vec()).map_err(|_| ProofWireError::InvalidUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_goal(owner: &str, point: &str) -> ProofGoalKey {
        ProofGoalKey {
            owner_def: owner.to_owned(),
            program_point: point.to_owned(),
            obligation_kind: "ensures_0".to_owned(),
            path_id: "vc_0".to_owned(),
            exit_phase: "body".to_owned(),
        }
    }

    #[test]
    fn wire_codec_roundtrips_replayable_and_refuses_smt_trusted() {
        let alethe = CachedProofArtifact::AletheProof {
            proof_text: "unsat\n((assume a0 (= 1 1)))\n".to_owned(),
            expected_asserts_fp: Fingerprint::of(b"asserts"),
            retried_no_arith_rewrite: true,
        };
        let encoded = encode_replayable_artifact(&alethe).expect("alethe encodes");
        let decoded = decode_replayable_artifact(&encoded).expect("alethe decodes");
        assert_eq!(decoded, alethe);

        // Corrupting any byte MUST fail checksum!
        let mut corrupted = encoded.clone();
        corrupted[20] ^= 0x55;
        assert_eq!(
            decode_replayable_artifact(&corrupted),
            Err(ProofWireError::ChecksumMismatch)
        );

        // Truncation MUST fail!
        assert_eq!(
            decode_replayable_artifact(&encoded[..encoded.len() - 5]),
            Err(ProofWireError::ChecksumMismatch)
        );

        let lean = CachedProofArtifact::LeanExternal {
            receipt: LeanProofReceipt {
                theorem_name: "demo".to_owned(),
                checked_statement: "theorem demo : True".to_owned(),
                checked_defs_fp: "abc".to_owned(),
                checked_file_sha256: "def".to_owned(),
                used_axioms: vec!["propext".to_owned()],
                exit_code: 0,
                executed_lean_binary: true,
            },
            lean_version: "Lean 4.37.1".to_owned(),
        };
        let l_enc = encode_replayable_artifact(&lean).expect("lean encodes");
        assert_eq!(
            decode_replayable_artifact(&l_enc).expect("lean decodes"),
            lean
        );

        // SmtTrusted MUST be refused on encode!
        let smt_trusted = CachedProofArtifact::SmtTrusted {
            solver: SmtSolver::Z3,
            solver_version: "Z3 version 4.8.12".to_owned(),
            vacuity: VacuityStatus::Satisfiable,
        };
        assert!(matches!(
            encode_replayable_artifact(&smt_trusted),
            Err(ProofWireError::NonReplayableArtifact(_))
        ));

        // Forged SmtTrusted tag on decode MUST ALSO be refused even with valid checksum!
        let mut forged = Vec::new();
        forged.extend_from_slice(WIRE_MAGIC);
        wire_write_u32(&mut forged, PROOF_CACHE_ABI_VERSION);
        wire_write_u32(&mut forged, PROOF_KERNEL_VERSION);
        wire_write_u32(&mut forged, PROOF_ENCODER_VERSION);
        forged.push(WIRE_TAG_SMT_TRUSTED_FORBIDDEN);
        let sum = Fingerprint::of(&forged);
        forged.extend_from_slice(&sum.0);
        assert!(matches!(
            decode_replayable_artifact(&forged),
            Err(ProofWireError::NonReplayableArtifact(_))
        ));
    }

    #[test]
    fn cache_key_domain_separates_goal_width_versions_and_dep_slice() {
        let vc = SmtVc {
            name: "same_text".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec!["(declare-const x Int)".to_owned()],
            hypotheses: vec!["(>= x 0)".to_owned()],
            conclusion: "(> (+ x 1) 0)".to_owned(),
            allow_vacuous: false,
        };
        let base_ctx = ProofValueContext {
            canonical_vc_fp: canonical_vc_fp(&vc),
            premise_fp: canonical_premise_fp(&vc),
            pointer_width: 64,
            solver: SmtSolver::Cvc5,
            strict: true,
            kernel_version: PROOF_KERNEL_VERSION,
            encoder_version: PROOF_ENCODER_VERSION,
            dependency_slice_fp: Fingerprint::of(b"slice_a"),
        };
        let k_a = ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "ret"), &base_ctx);
        let k_b = ProofCacheKey::from_goal_and_context(&sample_goal("fn_b", "ret"), &base_ctx);
        assert_ne!(
            k_a, k_b,
            "distinct owners MUST NOT collide even on identical SMT text"
        );

        let k_pt =
            ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "assert_0"), &base_ctx);
        assert_ne!(k_a, k_pt, "distinct program points MUST NOT collide");

        let mut ctx_32 = base_ctx;
        ctx_32.pointer_width = 32;
        assert_ne!(
            k_a,
            ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "ret"), &ctx_32),
            "changing pointer_width MUST invalidate key"
        );

        let mut ctx_dep = base_ctx;
        ctx_dep.dependency_slice_fp = Fingerprint::of(b"slice_b");
        assert_ne!(
            k_a,
            ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "ret"), &ctx_dep),
            "changing dependency_slice_fp MUST invalidate key"
        );

        let mut ctx_kv = base_ctx;
        ctx_kv.kernel_version += 1;
        assert_ne!(
            k_a,
            ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "ret"), &ctx_kv),
            "changing kernel_version MUST invalidate key"
        );

        let mut ctx_ev = base_ctx;
        ctx_ev.encoder_version += 1;
        assert_ne!(
            k_a,
            ProofCacheKey::from_goal_and_context(&sample_goal("fn_a", "ret"), &ctx_ev),
            "changing encoder_version MUST invalidate key"
        );
    }

    #[test]
    fn cross_process_cache_refuses_smt_trusted_and_premise_sat() {
        let session = SessionProofCache::new();
        let key_trusted = ProofCacheKey(Fingerprint::of(b"k1"));
        let key_alethe = ProofCacheKey(Fingerprint::of(b"k2"));
        let prem_key = Fingerprint::of(b"p1");

        session.put_vc(
            key_trusted,
            CachedProofArtifact::SmtTrusted {
                solver: SmtSolver::Z3,
                solver_version: "Z3".to_owned(),
                vacuity: VacuityStatus::Satisfiable,
            },
        );
        session.put_vc(
            key_alethe,
            CachedProofArtifact::AletheProof {
                proof_text: "unsat\n()".to_owned(),
                expected_asserts_fp: Fingerprint::of(b"ea"),
                retried_no_arith_rewrite: false,
            },
        );
        session.put_premise_sat(prem_key, VacuityStatus::Satisfiable);

        assert_eq!(
            session.get_premise_sat(prem_key),
            Some(VacuityStatus::Satisfiable)
        );
        let (_, trusted_flag) = session.get_vc(key_alethe).expect("session hit");
        assert!(trusted_flag);

        let xproc = session.export_cross_process_replay();
        assert_eq!(xproc.rejected_non_replayable_puts(), 1);
        assert!(xproc.get_vc(key_trusted).is_none());
        assert!(xproc.get_premise_sat(prem_key).is_none());
        let (art, xproc_trusted) = xproc.get_vc(key_alethe).expect("alethe survives wire");
        assert!(
            !xproc_trusted,
            "cross-process hits MUST set in_memory_trusted = false"
        );
        assert!(matches!(art, CachedProofArtifact::AletheProof { .. }));
    }

    #[test]
    fn v3_cache_key_binds_policy_block_id_and_rejects_unverified_disk_lean() {
        let base_ctx = ProofValueContext {
            canonical_vc_fp: Fingerprint::of(b"vc_v3"),
            premise_fp: Fingerprint::of(b"prem_v3"),
            pointer_width: 64,
            solver: SmtSolver::Cvc5,
            strict: true,
            kernel_version: PROOF_KERNEL_VERSION,
            encoder_version: PROOF_ENCODER_VERSION,
            dependency_slice_fp: Fingerprint::of(b"slice_v3"),
        };
        let goal = sample_goal("fn_math", "ensures_0");
        let k_smt_b0 = ProofCacheKey::from_goal_context_and_policy(
            &goal,
            &base_ctx,
            ProofPolicy::Smt,
            Some(0),
        );
        let k_strict_b0 = ProofCacheKey::from_goal_context_and_policy(
            &goal,
            &base_ctx,
            ProofPolicy::StrictHybrid,
            Some(0),
        );
        let k_lean_b0 = ProofCacheKey::from_goal_context_and_policy(
            &goal,
            &base_ctx,
            ProofPolicy::StrictLean,
            Some(0),
        );
        let k_strict_b1 = ProofCacheKey::from_goal_context_and_policy(
            &goal,
            &base_ctx,
            ProofPolicy::StrictHybrid,
            Some(1),
        );
        let k_strict_none = ProofCacheKey::from_goal_context_and_policy(
            &goal,
            &base_ctx,
            ProofPolicy::StrictHybrid,
            None,
        );
        assert_ne!(k_smt_b0, k_strict_b0, "policy change must invalidate key");
        assert_ne!(
            k_strict_b0, k_lean_b0,
            "StrictHybrid vs StrictLean must differ"
        );
        assert_ne!(
            k_strict_b0, k_strict_b1,
            "block_id change must invalidate key"
        );
        assert_ne!(
            k_strict_b0, k_strict_none,
            "Some(0) vs None block_id must differ"
        );

        let alethe = CachedProofArtifact::AletheProof {
            proof_text: "unsat".to_owned(),
            expected_asserts_fp: Fingerprint::of(b"a"),
            retried_no_arith_rewrite: false,
        };
        let smt_trusted = CachedProofArtifact::SmtTrusted {
            solver: SmtSolver::Z3,
            solver_version: "Z3".to_owned(),
            vacuity: VacuityStatus::Satisfiable,
        };
        let lean_ext = CachedProofArtifact::LeanExternal {
            receipt: LeanProofReceipt {
                theorem_name: "t".to_owned(),
                checked_statement: "theorem t : True".to_owned(),
                checked_defs_fp: "00".to_owned(),
                checked_file_sha256: "11".to_owned(),
                used_axioms: Vec::new(),
                exit_code: 0,
                executed_lean_binary: true,
            },
            lean_version: "Lean 4".to_owned(),
        };
        assert!(alethe.is_disk_replayable_without_live_recheck());
        assert!(!smt_trusted.is_disk_replayable_without_live_recheck());
        assert!(!lean_ext.is_disk_replayable_without_live_recheck());
    }
}
