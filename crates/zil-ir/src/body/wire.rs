//! Canonical binary wire codec for Body IR [`Module`] and [`Certificate`].
//!
//! Every enum tag is encoded and decoded exhaustively (no wildcard arms).
//! Decoding enforces strict size limits and rejects truncated, malformed, or
//! trailing-byte inputs without panicking (`SafeReject`).

use super::cert::{
    ArithGoal, ArithTerm, BlockArithCert, BlockInvariant, Certificate, FlagClaim,
    FunctionCertificate, InitClaim, LinearIneqClaim, LoanClaim, LoanIdxFreshClaim, LoanOrigin,
    MergeParentClaim, NeqClaim, PlaceInit, PtrScopeClaim, ScopeIdentity, ScopeOwnerClaim, TagClaim,
    VariantClaim,
};
use super::ids::{
    AdtId, ArgsId, BlockId, ClosureId, ConstId, DynId, FieldIdx, FnId, ForeignId, Local, RegionVid,
    ScopeId, StaticId, TyId, VariantIdx,
};
use super::inst::{
    AggregateKind, BinOp, Block, Body, Callee, ClosureCallMode, ConstValue, ContractFieldPath,
    DropFlag, DynImpl, FnRole, FnSig, ForeignAbi, ForeignCallbackRole, ForeignDecl, Function,
    Instruction, InstructionKind, IntrinsicOp, LocalDecl, Module, ModuleTargetHeader, Operand,
    ProtocolStateSet, ResumeMode, Rvalue, ScopeExit, StateContractClause, Terminator, TrapKind,
    UnOp,
};
use super::place::{FieldRef, Place, PlaceRoot, Projection};
use super::source_map::{FunctionOrigin, FunctionSourceMap, OpLocation, SourceMap, SourceRelation};
use super::ty::{
    AdtDef, AdtKind, ClosureDef, ClosureKind, DynDef, DynSlotSig, FieldDef, FloatTy, GenericArgs,
    IntTy, Mutability, OpaqueTy, ParamEnv, Region, ScopeAccessContract, ScopeAddr, SyncCellKind,
    TyKind, TyTable, VariantDef,
};
use zil_base::{FileId, Fingerprint, NodeId, PointerWidth, ResolvedTarget, Span};

const MODULE_MAGIC: &[u8; 4] = b"ZIRB";
const CERT_MAGIC: &[u8; 4] = b"ZIRC";
const SEM_MAGIC: &[u8; 4] = b"ZSEM";
const FN_CERT_MAGIC: &[u8; 4] = b"ZIFC";
pub const WIRE_VERSION: u32 = 11;
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_SEQ_LEN: usize = 65_536;
const MAX_STRING_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    InputTooLarge,
    BadMagic,
    UnsupportedVersion(u32),
    UnexpectedEof,
    InvalidTag(&'static str, u8),
    InvalidBool(u8),
    InvalidTarget,
    InvalidPointerWidth(u32),
    InvalidUtf8,
    SequenceTooLong(usize),
    TrailingBytes(usize),
}

fn encode_target_header(w: &mut Writer, header: &ModuleTargetHeader) {
    w.u32(u32::from(header.target.wire_id()));
    w.u32(header.layout_rule_version);
    w.u32(header.pointer_width.bits());
}

fn decode_target_header(r: &mut Reader<'_>) -> Result<ModuleTargetHeader, WireError> {
    let raw_target = r.u32()?;
    let target = u16::try_from(raw_target)
        .ok()
        .and_then(ResolvedTarget::from_wire_id)
        .ok_or(WireError::InvalidTarget)?;
    let layout_rule_version = r.u32()?;
    let raw_pw = r.u32()?;
    let pointer_width =
        PointerWidth::from_u32(raw_pw).ok_or(WireError::InvalidPointerWidth(raw_pw))?;
    if pointer_width != target.pointer_width()
        || layout_rule_version != target.layout().layout_rule_version
    {
        return Err(WireError::InvalidTarget);
    }
    Ok(ModuleTargetHeader {
        target,
        layout_rule_version,
        pointer_width,
    })
}

pub fn encode_module(module: &Module) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(MODULE_MAGIC);
    w.u32(WIRE_VERSION);
    encode_target_header(&mut w, &module.target);
    let parts = module.tys.raw_parts();
    w.vec(parts.kinds, encode_ty_kind);
    w.vec(parts.args, encode_generic_args);
    w.vec(parts.adts, encode_adt_def);
    w.vec(parts.closures, encode_closure_def);
    w.vec(parts.dyns, encode_dyn_def);
    w.vec(&module.functions, encode_function);
    w.vec(&module.foreigns, encode_foreign_decl);
    w.vec(&module.statics, |w, b| w.byte_vec(b));
    w.vec(&module.dyn_impls, encode_dyn_impl);
    w.out
}

fn encode_dyn_impl(w: &mut Writer, d: &DynImpl) {
    w.u32(d.dyn_id.0);
    w.u32(d.concrete_ty.0);
    w.vec(&d.methods, |w, f| w.u32(f.0));
}

fn decode_dyn_impl(r: &mut Reader<'_>) -> Result<DynImpl, WireError> {
    let dyn_id = DynId(r.u32()?);
    let concrete_ty = TyId(r.u32()?);
    let methods = r.vec(|r| Ok(FnId(r.u32()?)))?;
    Ok(DynImpl {
        dyn_id,
        concrete_ty,
        methods,
    })
}

pub fn decode_module(bytes: &[u8]) -> Result<Module, WireError> {
    let mut r = Reader::new(bytes)?;
    r.expect_magic(MODULE_MAGIC)?;
    r.expect_version()?;
    let target = decode_target_header(&mut r)?;
    let kinds = r.vec(decode_ty_kind)?;
    let args = r.vec(decode_generic_args)?;
    let adts = r.vec(decode_adt_def)?;
    let closures = r.vec(decode_closure_def)?;
    let dyns = r.vec(decode_dyn_def)?;
    let functions = r.vec(decode_function)?;
    let foreigns = r.vec(decode_foreign_decl)?;
    let statics = r.vec(|r| r.byte_vec())?;
    let dyn_impls = r.vec(decode_dyn_impl)?;
    r.finish()?;
    Ok(Module {
        target,
        tys: TyTable::from_raw_parts(kinds, args, adts, closures, dyns),
        functions,
        foreigns,
        statics,
        dyn_impls,
    })
}

pub fn encode_certificate(cert: &Certificate) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(CERT_MAGIC);
    w.u32(WIRE_VERSION);
    w.vec(&cert.functions, encode_fn_cert);
    w.out
}

pub fn decode_certificate(bytes: &[u8]) -> Result<Certificate, WireError> {
    let mut r = Reader::new(bytes)?;
    r.expect_magic(CERT_MAGIC)?;
    r.expect_version()?;
    let functions = r.vec(decode_fn_cert)?;
    r.finish()?;
    Ok(Certificate { functions })
}

// ---- primitive writer / reader ---------------------------------------------

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn bytes(&mut self, b: &[u8]) {
        self.out.extend_from_slice(b);
    }
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u128(&mut self, v: u128) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.byte_vec(s.as_bytes());
    }
    fn byte_vec(&mut self, b: &[u8]) {
        self.u32(u32::try_from(b.len()).expect("wire byte_vec len"));
        self.bytes(b);
    }
    fn vec<T>(&mut self, items: &[T], f: impl Fn(&mut Self, &T)) {
        self.u32(u32::try_from(items.len()).expect("wire seq len"));
        for item in items {
            f(self, item);
        }
    }
    fn opt<T>(&mut self, item: Option<&T>, f: impl Fn(&mut Self, &T)) {
        match item {
            None => self.u8(0),
            Some(v) => {
                self.u8(1);
                f(self, v);
            }
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Result<Self, WireError> {
        if data.len() > MAX_INPUT_BYTES {
            return Err(WireError::InputTooLarge);
        }
        Ok(Self { data, pos: 0 })
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(WireError::UnexpectedEof);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn expect_magic(&mut self, magic: &[u8; 4]) -> Result<(), WireError> {
        let got = self.take(4)?;
        if got != magic {
            return Err(WireError::BadMagic);
        }
        Ok(())
    }
    fn expect_version(&mut self) -> Result<(), WireError> {
        let v = self.u32()?;
        if v != WIRE_VERSION {
            return Err(WireError::UnsupportedVersion(v));
        }
        Ok(())
    }
    fn finish(&self) -> Result<(), WireError> {
        let rem = self.data.len().saturating_sub(self.pos);
        if rem != 0 {
            return Err(WireError::TrailingBytes(rem));
        }
        Ok(())
    }
    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, WireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(WireError::InvalidBool(b)),
        }
    }
    fn u32(&mut self) -> Result<u32, WireError> {
        let b: [u8; 4] = self.take(4)?.try_into().expect("4 bytes");
        Ok(u32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, WireError> {
        let b: [u8; 8] = self.take(8)?.try_into().expect("8 bytes");
        Ok(u64::from_le_bytes(b))
    }
    fn u128(&mut self) -> Result<u128, WireError> {
        let b: [u8; 16] = self.take(16)?.try_into().expect("16 bytes");
        Ok(u128::from_le_bytes(b))
    }
    fn byte_vec(&mut self) -> Result<Vec<u8>, WireError> {
        let len = self.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(WireError::SequenceTooLong(len));
        }
        Ok(self.take(len)?.to_vec())
    }
    fn blob_slice(&mut self) -> Result<&'a [u8], WireError> {
        let len = self.u32()? as usize;
        if len > MAX_INPUT_BYTES {
            return Err(WireError::SequenceTooLong(len));
        }
        self.take(len)
    }
    fn string(&mut self) -> Result<String, WireError> {
        let bytes = self.byte_vec()?;
        String::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)
    }
    fn vec<T>(
        &mut self,
        f: impl Fn(&mut Self) -> Result<T, WireError>,
    ) -> Result<Vec<T>, WireError> {
        let len = self.u32()? as usize;
        if len > MAX_SEQ_LEN {
            return Err(WireError::SequenceTooLong(len));
        }
        let mut out = Vec::with_capacity(len.min(256));
        for _ in 0..len {
            out.push(f(self)?);
        }
        Ok(out)
    }
    fn opt<T>(
        &mut self,
        f: impl Fn(&mut Self) -> Result<T, WireError>,
    ) -> Result<Option<T>, WireError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(f(self)?)),
            b => Err(WireError::InvalidTag("Option", b)),
        }
    }
}

// ---- types -----------------------------------------------------------------

fn encode_int_ty(w: &mut Writer, t: IntTy) {
    w.u8(match t {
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
    });
}
fn decode_int_ty(r: &mut Reader<'_>) -> Result<IntTy, WireError> {
    match r.u8()? {
        0 => Ok(IntTy::I8),
        1 => Ok(IntTy::I16),
        2 => Ok(IntTy::I32),
        3 => Ok(IntTy::I64),
        4 => Ok(IntTy::Isize),
        5 => Ok(IntTy::U8),
        6 => Ok(IntTy::U16),
        7 => Ok(IntTy::U32),
        8 => Ok(IntTy::U64),
        9 => Ok(IntTy::Usize),
        t => Err(WireError::InvalidTag("IntTy", t)),
    }
}

fn encode_float_ty(w: &mut Writer, t: FloatTy) {
    w.u8(match t {
        FloatTy::F32 => 0,
        FloatTy::F64 => 1,
    });
}
fn decode_float_ty(r: &mut Reader<'_>) -> Result<FloatTy, WireError> {
    match r.u8()? {
        0 => Ok(FloatTy::F32),
        1 => Ok(FloatTy::F64),
        t => Err(WireError::InvalidTag("FloatTy", t)),
    }
}

fn encode_mutability(w: &mut Writer, m: Mutability) {
    w.u8(match m {
        Mutability::Shared => 0,
        Mutability::Exclusive => 1,
    });
}
fn decode_mutability(r: &mut Reader<'_>) -> Result<Mutability, WireError> {
    match r.u8()? {
        0 => Ok(Mutability::Shared),
        1 => Ok(Mutability::Exclusive),
        t => Err(WireError::InvalidTag("Mutability", t)),
    }
}

fn encode_region(w: &mut Writer, reg: &Region) {
    match reg {
        Region::Static => w.u8(0),
        Region::Param(i) => {
            w.u8(1);
            w.u32(*i);
        }
        Region::Var(v) => {
            w.u8(2);
            w.u32(v.0);
        }
    }
}
fn decode_region(r: &mut Reader<'_>) -> Result<Region, WireError> {
    match r.u8()? {
        0 => Ok(Region::Static),
        1 => Ok(Region::Param(r.u32()?)),
        2 => Ok(Region::Var(RegionVid(r.u32()?))),
        t => Err(WireError::InvalidTag("Region", t)),
    }
}

fn encode_sync_cell(w: &mut Writer, k: SyncCellKind) {
    w.u8(match k {
        SyncCellKind::I32 => 0,
        SyncCellKind::I64 => 1,
        SyncCellKind::Usize => 2,
    });
}
fn decode_sync_cell(r: &mut Reader<'_>) -> Result<SyncCellKind, WireError> {
    match r.u8()? {
        0 => Ok(SyncCellKind::I32),
        1 => Ok(SyncCellKind::I64),
        2 => Ok(SyncCellKind::Usize),
        t => Err(WireError::InvalidTag("SyncCellKind", t)),
    }
}

fn encode_scope_addr(w: &mut Writer, a: ScopeAddr) {
    w.u8(match a {
        ScopeAddr::Native => 0,
        ScopeAddr::U32 => 1,
        ScopeAddr::U16 => 2,
    });
}
fn decode_scope_addr(r: &mut Reader<'_>) -> Result<ScopeAddr, WireError> {
    match r.u8()? {
        0 => Ok(ScopeAddr::Native),
        1 => Ok(ScopeAddr::U32),
        2 => Ok(ScopeAddr::U16),
        t => Err(WireError::InvalidTag("ScopeAddr", t)),
    }
}

fn encode_opaque(w: &mut Writer, o: &OpaqueTy) {
    match o {
        // Wire tags 0..=1 were retired with legacy ByteBuffer/OwnedStore.
        OpaqueTy::Mutex { payload } => {
            w.u8(2);
            w.u32(payload.0);
        }
        OpaqueTy::MutexGuard { payload, region } => {
            w.u8(3);
            w.u32(payload.0);
            encode_region(w, region);
        }
        // Wire tags 4..=6 were retired with legacy Registration/AsyncRegistration/Task.
        OpaqueTy::ForeignHandle => w.u8(7),
        OpaqueTy::CWideString => w.u8(8),
        OpaqueTy::ForeignCallback { params, result } => {
            w.u8(9);
            w.vec(params, |w, t| w.u32(t.0));
            w.u32(result.0);
        }
        OpaqueTy::SyncCell(k) => {
            w.u8(10);
            encode_sync_cell(w, *k);
        }
        OpaqueTy::CVoid => w.u8(11),
        OpaqueTy::ScopeArena { addr } => {
            w.u8(12);
            encode_scope_addr(w, *addr);
        }
        OpaqueTy::Pool { element } => {
            w.u8(13);
            w.u32(element.0);
        }
        OpaqueTy::PoolKey { region } => {
            w.u8(14);
            encode_region(w, region);
        }
        OpaqueTy::Cell { inner } => {
            w.u8(15);
            w.u32(inner.0);
        }
        OpaqueTy::Vec { element } => {
            w.u8(16);
            w.u32(element.0);
        }
        OpaqueTy::AsyncTaskScope { region } => {
            w.u8(17);
            encode_region(w, region);
        }
        OpaqueTy::AsyncTask { region, result } => {
            w.u8(18);
            encode_region(w, region);
            w.u32(result.0);
        }
        OpaqueTy::AsyncTaskGroup => w.u8(19),
        OpaqueTy::AsyncTaskReservation { region, result } => {
            w.u8(20);
            encode_region(w, region);
            w.u32(result.0);
        }
        OpaqueTy::VecIntoIter { element } => {
            w.u8(21);
            w.u32(element.0);
        }
        OpaqueTy::SerialExec => w.u8(22),
    }
}
fn decode_opaque(r: &mut Reader<'_>) -> Result<OpaqueTy, WireError> {
    match r.u8()? {
        // Tags 0..=1 retired with legacy ByteBuffer/OwnedStore.
        2 => Ok(OpaqueTy::Mutex {
            payload: TyId(r.u32()?),
        }),
        3 => Ok(OpaqueTy::MutexGuard {
            payload: TyId(r.u32()?),
            region: decode_region(r)?,
        }),
        // Tags 4..=6 retired with legacy Registration/AsyncRegistration/Task.
        7 => Ok(OpaqueTy::ForeignHandle),
        8 => Ok(OpaqueTy::CWideString),
        9 => Ok(OpaqueTy::ForeignCallback {
            params: r.vec(|r| Ok(TyId(r.u32()?)))?,
            result: TyId(r.u32()?),
        }),
        10 => Ok(OpaqueTy::SyncCell(decode_sync_cell(r)?)),
        11 => Ok(OpaqueTy::CVoid),
        12 => Ok(OpaqueTy::ScopeArena {
            addr: decode_scope_addr(r)?,
        }),
        13 => Ok(OpaqueTy::Pool {
            element: TyId(r.u32()?),
        }),
        14 => Ok(OpaqueTy::PoolKey {
            region: decode_region(r)?,
        }),
        15 => Ok(OpaqueTy::Cell {
            inner: TyId(r.u32()?),
        }),
        16 => Ok(OpaqueTy::Vec {
            element: TyId(r.u32()?),
        }),
        17 => Ok(OpaqueTy::AsyncTaskScope {
            region: decode_region(r)?,
        }),
        18 => Ok(OpaqueTy::AsyncTask {
            region: decode_region(r)?,
            result: TyId(r.u32()?),
        }),
        19 => Ok(OpaqueTy::AsyncTaskGroup),
        20 => Ok(OpaqueTy::AsyncTaskReservation {
            region: decode_region(r)?,
            result: TyId(r.u32()?),
        }),
        21 => Ok(OpaqueTy::VecIntoIter {
            element: TyId(r.u32()?),
        }),
        22 => Ok(OpaqueTy::SerialExec),
        t => Err(WireError::InvalidTag("OpaqueTy", t)),
    }
}

fn encode_ty_kind(w: &mut Writer, k: &TyKind) {
    match k {
        TyKind::Unit => w.u8(0),
        TyKind::Bool => w.u8(1),
        TyKind::Never => w.u8(2),
        TyKind::Int(i) => {
            w.u8(3);
            encode_int_ty(w, *i);
        }
        TyKind::Float(f) => {
            w.u8(4);
            encode_float_ty(w, *f);
        }
        TyKind::Adt { adt, args } => {
            w.u8(5);
            w.u32(adt.0);
            w.u32(args.0);
        }
        TyKind::Tuple(items) => {
            w.u8(6);
            w.vec(items, |w, t| w.u32(t.0));
        }
        TyKind::Array { element, length } => {
            w.u8(7);
            w.u32(element.0);
            w.u32(*length);
        }
        TyKind::Slice(e) => {
            w.u8(8);
            w.u32(e.0);
        }
        TyKind::Ref {
            region,
            mutability,
            pointee,
        } => {
            w.u8(9);
            encode_region(w, region);
            encode_mutability(w, *mutability);
            w.u32(pointee.0);
        }
        // Wire tags 10..=11 retired with legacy Managed/Desc.
        TyKind::ErrorUnion { ok, err } => {
            w.u8(12);
            w.u32(ok.0);
            w.u32(err.0);
        }
        TyKind::FnPtr { params, result } => {
            w.u8(13);
            w.vec(params, |w, t| w.u32(t.0));
            w.u32(result.0);
        }
        TyKind::Closure { def, args } => {
            w.u8(14);
            w.u32(def.0);
            w.u32(args.0);
        }
        TyKind::Dyn { def, regions } => {
            w.u8(15);
            w.u32(def.0);
            w.vec(regions, encode_region);
        }
        TyKind::BoxDyn {
            def,
            regions,
            context,
        } => {
            w.u8(16);
            w.u32(def.0);
            w.vec(regions, encode_region);
            match context {
                None => w.u8(0),
                Some(ctx) => {
                    w.u8(1);
                    w.u32(ctx.0);
                }
            }
        }
        TyKind::Param(p) => {
            w.u8(17);
            w.u32(*p);
        }
        TyKind::Opaque(o) => {
            w.u8(18);
            encode_opaque(w, o);
        }
        TyKind::RawPtr { write, pointee } => {
            w.u8(19);
            w.bool(*write);
            w.u32(pointee.0);
        }
        TyKind::ScopePtr {
            region,
            addr,
            pointee,
        } => {
            w.u8(20);
            encode_region(w, region);
            encode_scope_addr(w, *addr);
            w.u32(pointee.0);
        }
    }
}
fn decode_ty_kind(r: &mut Reader<'_>) -> Result<TyKind, WireError> {
    match r.u8()? {
        0 => Ok(TyKind::Unit),
        1 => Ok(TyKind::Bool),
        2 => Ok(TyKind::Never),
        3 => Ok(TyKind::Int(decode_int_ty(r)?)),
        4 => Ok(TyKind::Float(decode_float_ty(r)?)),
        5 => Ok(TyKind::Adt {
            adt: AdtId(r.u32()?),
            args: ArgsId(r.u32()?),
        }),
        6 => Ok(TyKind::Tuple(r.vec(|r| Ok(TyId(r.u32()?)))?)),
        7 => Ok(TyKind::Array {
            element: TyId(r.u32()?),
            length: r.u32()?,
        }),
        8 => Ok(TyKind::Slice(TyId(r.u32()?))),
        9 => Ok(TyKind::Ref {
            region: decode_region(r)?,
            mutability: decode_mutability(r)?,
            pointee: TyId(r.u32()?),
        }),
        // Tags 10..=11 retired with legacy Managed/Desc.
        12 => Ok(TyKind::ErrorUnion {
            ok: TyId(r.u32()?),
            err: TyId(r.u32()?),
        }),
        13 => Ok(TyKind::FnPtr {
            params: r.vec(|r| Ok(TyId(r.u32()?)))?,
            result: TyId(r.u32()?),
        }),
        14 => Ok(TyKind::Closure {
            def: ClosureId(r.u32()?),
            args: ArgsId(r.u32()?),
        }),
        15 => Ok(TyKind::Dyn {
            def: DynId(r.u32()?),
            regions: r.vec(decode_region)?,
        }),
        16 => {
            let def = DynId(r.u32()?);
            let regions = r.vec(decode_region)?;
            let context = match r.u8()? {
                0 => None,
                1 => Some(TyId(r.u32()?)),
                t => return Err(WireError::InvalidTag("BoxDynContext", t)),
            };
            Ok(TyKind::BoxDyn {
                def,
                regions,
                context,
            })
        }
        17 => Ok(TyKind::Param(r.u32()?)),
        18 => Ok(TyKind::Opaque(decode_opaque(r)?)),
        19 => Ok(TyKind::RawPtr {
            write: r.bool()?,
            pointee: TyId(r.u32()?),
        }),
        20 => Ok(TyKind::ScopePtr {
            region: decode_region(r)?,
            addr: decode_scope_addr(r)?,
            pointee: TyId(r.u32()?),
        }),
        t => Err(WireError::InvalidTag("TyKind", t)),
    }
}

fn encode_generic_args(w: &mut Writer, a: &GenericArgs) {
    w.vec(&a.tys, |w, t| w.u32(t.0));
    w.vec(&a.regions, encode_region);
}
fn decode_generic_args(r: &mut Reader<'_>) -> Result<GenericArgs, WireError> {
    Ok(GenericArgs {
        tys: r.vec(|r| Ok(TyId(r.u32()?)))?,
        regions: r.vec(decode_region)?,
    })
}

fn encode_adt_def(w: &mut Writer, d: &AdtDef) {
    w.str(&d.name);
    w.u8(match d.kind {
        AdtKind::Record => 0,
        // Tags 1..=2 retired with legacy Package/Resource.
        AdtKind::Enum => 3,
    });
    w.u32(d.type_params);
    w.u32(d.region_params);
    w.vec(&d.variants, |w, v| {
        w.str(&v.name);
        w.vec(&v.fields, |w, f| {
            w.str(&f.name);
            w.u32(f.ty.0);
            w.opt(f.self_pool_field.as_ref(), |w, fi| w.u32(fi.0));
        });
    });
    w.bool(d.user_drop);
    w.opt(d.scope_addr.as_ref(), |w, a| encode_scope_addr(w, *a));
    w.bool(d.is_linear);
    w.bool(d.not_send);
    w.bool(d.not_share);
    w.opt(d.min_align.as_ref(), |w, &a| w.u32(a));
}
fn decode_adt_def(r: &mut Reader<'_>) -> Result<AdtDef, WireError> {
    let name = r.string()?;
    let kind = match r.u8()? {
        0 => AdtKind::Record,
        // Tags 1..=2 retired with legacy Package/Resource.
        3 => AdtKind::Enum,
        t => return Err(WireError::InvalidTag("AdtKind", t)),
    };
    let type_params = r.u32()?;
    let region_params = r.u32()?;
    let variants = r.vec(|r| {
        let name = r.string()?;
        let fields = r.vec(|r| {
            Ok(FieldDef {
                name: r.string()?,
                ty: TyId(r.u32()?),
                self_pool_field: r.opt(|r| Ok(FieldIdx(r.u32()?)))?,
            })
        })?;
        Ok(VariantDef { name, fields })
    })?;
    let user_drop = r.bool()?;
    let scope_addr = r.opt(decode_scope_addr)?;
    let is_linear = r.bool()?;
    let not_send = r.bool()?;
    let not_share = r.bool()?;
    let min_align = r.opt(|r| r.u32())?;
    Ok(AdtDef {
        name,
        kind,
        type_params,
        region_params,
        variants,
        user_drop,
        scope_addr,
        is_linear,
        not_send,
        not_share,
        min_align,
    })
}

fn encode_closure_def(w: &mut Writer, d: &ClosureDef) {
    w.u8(match d.kind {
        ClosureKind::Fn => 0,
        ClosureKind::FnMut => 1,
        ClosureKind::FnOnce => 2,
    });
    w.u32(d.type_params);
    w.vec(&d.captures, |w, t| w.u32(t.0));
    w.vec(&d.params, |w, t| w.u32(t.0));
    w.u32(d.result.0);
}
fn decode_closure_def(r: &mut Reader<'_>) -> Result<ClosureDef, WireError> {
    let kind = match r.u8()? {
        0 => ClosureKind::Fn,
        1 => ClosureKind::FnMut,
        2 => ClosureKind::FnOnce,
        t => return Err(WireError::InvalidTag("ClosureKind", t)),
    };
    Ok(ClosureDef {
        kind,
        type_params: r.u32()?,
        captures: r.vec(|r| Ok(TyId(r.u32()?)))?,
        params: r.vec(|r| Ok(TyId(r.u32()?)))?,
        result: TyId(r.u32()?),
    })
}

fn encode_scope_access_contract(w: &mut Writer, c: &ScopeAccessContract) {
    w.u32(c.scope_region);
    w.bool(c.read_all);
    w.bool(c.write_all);
    w.bool(c.place);
    w.vec(&c.read_fields, |w, path| {
        w.vec(path, |w, seg| w.str(seg));
    });
    w.vec(&c.write_fields, |w, path| {
        w.vec(path, |w, seg| w.str(seg));
    });
}
fn decode_scope_access_contract(r: &mut Reader<'_>) -> Result<ScopeAccessContract, WireError> {
    Ok(ScopeAccessContract {
        scope_region: r.u32()?,
        read_all: r.bool()?,
        write_all: r.bool()?,
        place: r.bool()?,
        read_fields: r.vec(|r| r.vec(|r| r.string()))?,
        write_fields: r.vec(|r| r.vec(|r| r.string()))?,
    })
}

fn encode_dyn_def(w: &mut Writer, d: &DynDef) {
    w.str(&d.name);
    w.vec(&d.trait_args, |w, t| w.u32(t.0));
    w.vec(&d.slots, |w, s| {
        w.str(&s.name);
        w.opt(s.receiver.as_ref(), |w, m| encode_mutability(w, *m));
        w.vec(&s.params, |w, t| w.u32(t.0));
        w.u32(s.result.0);
        w.bool(s.sync_only);
        w.vec(&s.scope_contracts, encode_scope_access_contract);
    });
}
fn decode_dyn_def(r: &mut Reader<'_>) -> Result<DynDef, WireError> {
    let name = r.string()?;
    let trait_args = r.vec(|r| Ok(TyId(r.u32()?)))?;
    let slots = r.vec(|r| {
        Ok(DynSlotSig {
            name: r.string()?,
            receiver: r.opt(decode_mutability)?,
            params: r.vec(|r| Ok(TyId(r.u32()?)))?,
            result: TyId(r.u32()?),
            sync_only: r.bool()?,
            scope_contracts: r.vec(decode_scope_access_contract)?,
        })
    })?;
    Ok(DynDef {
        name,
        trait_args,
        slots,
    })
}

// ---- places, instructions, bodies ------------------------------------------

fn encode_span(w: &mut Writer, s: Span) {
    w.u32(s.file.0);
    w.u32(u32::try_from(s.start).unwrap_or(u32::MAX));
    w.u32(u32::try_from(s.end).unwrap_or(u32::MAX));
}
fn decode_span(r: &mut Reader<'_>) -> Result<Span, WireError> {
    Ok(Span {
        file: FileId(r.u32()?),
        start: r.u32()? as usize,
        end: r.u32()? as usize,
    })
}

fn encode_place(w: &mut Writer, p: &Place) {
    match p.root {
        PlaceRoot::Local(l) => {
            w.u8(0);
            w.u32(l.0);
        }
        PlaceRoot::Capture(c) => {
            w.u8(1);
            w.u32(c);
        }
    }
    w.vec(&p.projections, |w, step| match step {
        Projection::Field(f) => {
            w.u8(0);
            w.u32(f.adt.0);
            w.u32(f.variant.0);
            w.u32(f.field.0);
            w.u32(f.args.0);
        }
        Projection::TupleField(i) => {
            w.u8(1);
            w.u32(*i);
        }
        Projection::ErrorArm(ok) => {
            w.u8(2);
            w.bool(*ok);
        }
        Projection::Index(l) => {
            w.u8(3);
            w.u32(l.0);
        }
        Projection::ConstIndex(i) => {
            w.u8(4);
            w.u32(*i);
        }
        Projection::Deref => w.u8(5),
        Projection::CompactDeref(l) => {
            w.u8(6);
            w.u32(l.0);
        }
    });
}
fn decode_place(r: &mut Reader<'_>) -> Result<Place, WireError> {
    let root = match r.u8()? {
        0 => PlaceRoot::Local(Local(r.u32()?)),
        1 => PlaceRoot::Capture(r.u32()?),
        t => return Err(WireError::InvalidTag("PlaceRoot", t)),
    };
    let projections = r.vec(|r| match r.u8()? {
        0 => Ok(Projection::Field(FieldRef {
            adt: AdtId(r.u32()?),
            variant: VariantIdx(r.u32()?),
            field: FieldIdx(r.u32()?),
            args: ArgsId(r.u32()?),
        })),
        1 => Ok(Projection::TupleField(r.u32()?)),
        2 => Ok(Projection::ErrorArm(r.bool()?)),
        3 => Ok(Projection::Index(Local(r.u32()?))),
        4 => Ok(Projection::ConstIndex(r.u32()?)),
        5 => Ok(Projection::Deref),
        6 => Ok(Projection::CompactDeref(Local(r.u32()?))),
        t => Err(WireError::InvalidTag("Projection", t)),
    })?;
    Ok(Place { root, projections })
}

fn encode_const(w: &mut Writer, c: &ConstValue) {
    match c {
        ConstValue::Unit => w.u8(0),
        ConstValue::Bool(b) => {
            w.u8(1);
            w.bool(*b);
        }
        ConstValue::Int { ty, bits } => {
            w.u8(2);
            encode_int_ty(w, *ty);
            w.u128(*bits);
        }
        ConstValue::Float { ty, bits } => {
            w.u8(3);
            encode_float_ty(w, *ty);
            w.u64(*bits);
        }
    }
}
fn decode_const(r: &mut Reader<'_>) -> Result<ConstValue, WireError> {
    match r.u8()? {
        0 => Ok(ConstValue::Unit),
        1 => Ok(ConstValue::Bool(r.bool()?)),
        2 => Ok(ConstValue::Int {
            ty: decode_int_ty(r)?,
            bits: r.u128()?,
        }),
        3 => Ok(ConstValue::Float {
            ty: decode_float_ty(r)?,
            bits: r.u64()?,
        }),
        t => Err(WireError::InvalidTag("ConstValue", t)),
    }
}

fn encode_operand(w: &mut Writer, o: &Operand) {
    match o {
        Operand::Copy(p) => {
            w.u8(0);
            encode_place(w, p);
        }
        Operand::Move(p) => {
            w.u8(1);
            encode_place(w, p);
        }
        Operand::Const(c) => {
            w.u8(2);
            encode_const(w, c);
        }
        Operand::Pooled(id) => {
            w.u8(3);
            w.u32(id.0);
        }
    }
}
fn decode_operand(r: &mut Reader<'_>) -> Result<Operand, WireError> {
    match r.u8()? {
        0 => Ok(Operand::Copy(decode_place(r)?)),
        1 => Ok(Operand::Move(decode_place(r)?)),
        2 => Ok(Operand::Const(decode_const(r)?)),
        3 => Ok(Operand::Pooled(ConstId(r.u32()?))),
        t => Err(WireError::InvalidTag("Operand", t)),
    }
}

fn encode_rvalue(w: &mut Writer, rv: &Rvalue) {
    match rv {
        Rvalue::Use(o) => {
            w.u8(0);
            encode_operand(w, o);
        }
        Rvalue::Ref {
            region,
            mutability,
            place,
        } => {
            w.u8(1);
            encode_region(w, region);
            encode_mutability(w, *mutability);
            encode_place(w, place);
        }
        Rvalue::SliceRef {
            region,
            mutability,
            place,
            start,
            end,
        } => {
            w.u8(2);
            encode_region(w, region);
            encode_mutability(w, *mutability);
            encode_place(w, place);
            w.opt(start.as_ref(), encode_operand);
            w.opt(end.as_ref(), encode_operand);
        }
        // Wire tag 3 retired with legacy Rvalue::Describe.
        Rvalue::Aggregate { kind, operands } => {
            w.u8(4);
            match kind {
                AggregateKind::Tuple => w.u8(0),
                AggregateKind::Adt { adt, variant, args } => {
                    w.u8(1);
                    w.u32(adt.0);
                    w.u32(variant.0);
                    w.u32(args.0);
                }
                AggregateKind::Array { element } => {
                    w.u8(2);
                    w.u32(element.0);
                }
                AggregateKind::Closure { def, args } => {
                    w.u8(3);
                    w.u32(def.0);
                    w.u32(args.0);
                }
            }
            w.vec(operands, encode_operand);
        }
        Rvalue::ErrorUnion { ok, value, ty } => {
            w.u8(5);
            w.bool(*ok);
            encode_operand(w, value);
            w.u32(ty.0);
        }
        Rvalue::Unary { op, operand } => {
            w.u8(6);
            w.u8(match op {
                UnOp::Not => 0,
                UnOp::Neg => 1,
                UnOp::WrappingNeg => 2,
            });
            encode_operand(w, operand);
        }
        Rvalue::Binary { op, lhs, rhs } => {
            w.u8(7);
            w.u8(match op {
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
            });
            encode_operand(w, lhs);
            encode_operand(w, rhs);
        }
        Rvalue::Convert { operand, to } => {
            w.u8(8);
            encode_operand(w, operand);
            w.u32(to.0);
        }
        Rvalue::Discriminant(p) => {
            w.u8(9);
            encode_place(w, p);
        }
        Rvalue::ErrorArm(p) => {
            w.u8(10);
            encode_place(w, p);
        }
        Rvalue::Len(p) => {
            w.u8(11);
            encode_place(w, p);
        }
        Rvalue::FnRef(id) => {
            w.u8(12);
            w.u32(id.0);
        }
        Rvalue::ForeignFnRef(id) => {
            w.u8(13);
            w.u32(id.0);
        }
        Rvalue::StaticUtf(id) => {
            w.u8(14);
            w.u32(id.0);
        }
        Rvalue::AddrOf { write, place } => {
            w.u8(15);
            w.bool(*write);
            encode_place(w, place);
        }
        Rvalue::PtrCast { operand, to } => {
            w.u8(16);
            encode_operand(w, operand);
            w.u32(to.0);
        }
        Rvalue::PtrAdd { ptr, count } => {
            w.u8(17);
            encode_operand(w, ptr);
            encode_operand(w, count);
        }
        Rvalue::UnsizeDyn { operand, to } => {
            w.u8(18);
            encode_operand(w, operand);
            w.u32(to.0);
        }
        Rvalue::Reserve { region, place } => {
            w.u8(19);
            encode_region(w, region);
            encode_place(w, place);
        }
    }
}
fn decode_rvalue(r: &mut Reader<'_>) -> Result<Rvalue, WireError> {
    match r.u8()? {
        0 => Ok(Rvalue::Use(decode_operand(r)?)),
        1 => Ok(Rvalue::Ref {
            region: decode_region(r)?,
            mutability: decode_mutability(r)?,
            place: decode_place(r)?,
        }),
        2 => Ok(Rvalue::SliceRef {
            region: decode_region(r)?,
            mutability: decode_mutability(r)?,
            place: decode_place(r)?,
            start: r.opt(decode_operand)?,
            end: r.opt(decode_operand)?,
        }),
        // Tag 3 retired with legacy Rvalue::Describe.
        4 => {
            let kind = match r.u8()? {
                0 => AggregateKind::Tuple,
                1 => AggregateKind::Adt {
                    adt: AdtId(r.u32()?),
                    variant: VariantIdx(r.u32()?),
                    args: ArgsId(r.u32()?),
                },
                2 => AggregateKind::Array {
                    element: TyId(r.u32()?),
                },
                3 => AggregateKind::Closure {
                    def: ClosureId(r.u32()?),
                    args: ArgsId(r.u32()?),
                },
                t => return Err(WireError::InvalidTag("AggregateKind", t)),
            };
            let operands = r.vec(decode_operand)?;
            Ok(Rvalue::Aggregate { kind, operands })
        }
        5 => Ok(Rvalue::ErrorUnion {
            ok: r.bool()?,
            value: decode_operand(r)?,
            ty: TyId(r.u32()?),
        }),
        6 => {
            let op = match r.u8()? {
                0 => UnOp::Not,
                1 => UnOp::Neg,
                2 => UnOp::WrappingNeg,
                t => return Err(WireError::InvalidTag("UnOp", t)),
            };
            Ok(Rvalue::Unary {
                op,
                operand: decode_operand(r)?,
            })
        }
        7 => {
            let op = match r.u8()? {
                0 => BinOp::Add,
                1 => BinOp::Sub,
                2 => BinOp::Mul,
                3 => BinOp::Div,
                4 => BinOp::Rem,
                5 => BinOp::WrappingAdd,
                6 => BinOp::WrappingSub,
                7 => BinOp::WrappingMul,
                8 => BinOp::BitAnd,
                9 => BinOp::BitOr,
                10 => BinOp::BitXor,
                11 => BinOp::Shl,
                12 => BinOp::Shr,
                13 => BinOp::Eq,
                14 => BinOp::Ne,
                15 => BinOp::Lt,
                16 => BinOp::Le,
                17 => BinOp::Gt,
                18 => BinOp::Ge,
                t => return Err(WireError::InvalidTag("BinOp", t)),
            };
            Ok(Rvalue::Binary {
                op,
                lhs: decode_operand(r)?,
                rhs: decode_operand(r)?,
            })
        }
        8 => Ok(Rvalue::Convert {
            operand: decode_operand(r)?,
            to: TyId(r.u32()?),
        }),
        9 => Ok(Rvalue::Discriminant(decode_place(r)?)),
        10 => Ok(Rvalue::ErrorArm(decode_place(r)?)),
        11 => Ok(Rvalue::Len(decode_place(r)?)),
        12 => Ok(Rvalue::FnRef(FnId(r.u32()?))),
        13 => Ok(Rvalue::ForeignFnRef(ForeignId(r.u32()?))),
        14 => Ok(Rvalue::StaticUtf(StaticId(r.u32()?))),
        15 => Ok(Rvalue::AddrOf {
            write: r.bool()?,
            place: decode_place(r)?,
        }),
        16 => Ok(Rvalue::PtrCast {
            operand: decode_operand(r)?,
            to: TyId(r.u32()?),
        }),
        17 => Ok(Rvalue::PtrAdd {
            ptr: decode_operand(r)?,
            count: decode_operand(r)?,
        }),
        18 => Ok(Rvalue::UnsizeDyn {
            operand: decode_operand(r)?,
            to: TyId(r.u32()?),
        }),
        19 => Ok(Rvalue::Reserve {
            region: decode_region(r)?,
            place: decode_place(r)?,
        }),
        t => Err(WireError::InvalidTag("Rvalue", t)),
    }
}

fn encode_inst(w: &mut Writer, i: &Instruction) {
    match &i.kind {
        InstructionKind::Assign { dest, value } => {
            w.u8(0);
            encode_place(w, dest);
            encode_rvalue(w, value);
        }
        InstructionKind::Drop { place } => {
            w.u8(1);
            encode_place(w, place);
        }
        InstructionKind::Replace { place, value, old } => {
            w.u8(2);
            encode_place(w, place);
            encode_operand(w, value);
            w.u32(old.0);
        }
        InstructionKind::StorageLive(l) => {
            w.u8(3);
            w.u32(l.0);
        }
        InstructionKind::StorageDead(l) => {
            w.u8(4);
            w.u32(l.0);
        }
        InstructionKind::ScopeEnter(s) => {
            w.u8(5);
            w.u32(s.0);
        }
        InstructionKind::ScopeExit { scope, exit } => {
            w.u8(6);
            w.u32(scope.0);
            w.u8(match exit {
                ScopeExit::Fallthrough => 0,
                ScopeExit::Return => 1,
                ScopeExit::Error => 2,
                ScopeExit::Break => 3,
                ScopeExit::Continue => 4,
            });
        }
        InstructionKind::RegisterDefer { scope, closure } => {
            w.u8(7);
            w.u32(scope.0);
            encode_operand(w, closure);
        }
        InstructionKind::UnsafeEnter => w.u8(8),
        InstructionKind::UnsafeExit => w.u8(9),
        InstructionKind::Swap { left, right } => {
            w.u8(10);
            encode_place(w, left);
            encode_place(w, right);
        }
        InstructionKind::Abandon { place } => {
            w.u8(11);
            encode_place(w, place);
        }
        InstructionKind::SyncEnter => w.u8(12),
        InstructionKind::SyncExit => w.u8(13),
        InstructionKind::SerialEnter { exec, scope } => {
            w.u8(14);
            w.u32(exec.0);
            w.u32(scope.0);
        }
        InstructionKind::SerialExit { exec } => {
            w.u8(15);
            w.u32(exec.0);
        }
    }
    encode_span(w, i.span);
}
fn decode_inst(r: &mut Reader<'_>) -> Result<Instruction, WireError> {
    let kind = match r.u8()? {
        0 => InstructionKind::Assign {
            dest: decode_place(r)?,
            value: decode_rvalue(r)?,
        },
        1 => InstructionKind::Drop {
            place: decode_place(r)?,
        },
        2 => InstructionKind::Replace {
            place: decode_place(r)?,
            value: decode_operand(r)?,
            old: Local(r.u32()?),
        },
        3 => InstructionKind::StorageLive(Local(r.u32()?)),
        4 => InstructionKind::StorageDead(Local(r.u32()?)),
        5 => InstructionKind::ScopeEnter(ScopeId(r.u32()?)),
        6 => {
            let scope = ScopeId(r.u32()?);
            let exit = match r.u8()? {
                0 => ScopeExit::Fallthrough,
                1 => ScopeExit::Return,
                2 => ScopeExit::Error,
                3 => ScopeExit::Break,
                4 => ScopeExit::Continue,
                t => return Err(WireError::InvalidTag("ScopeExit", t)),
            };
            InstructionKind::ScopeExit { scope, exit }
        }
        7 => InstructionKind::RegisterDefer {
            scope: ScopeId(r.u32()?),
            closure: decode_operand(r)?,
        },
        8 => InstructionKind::UnsafeEnter,
        9 => InstructionKind::UnsafeExit,
        10 => InstructionKind::Swap {
            left: decode_place(r)?,
            right: decode_place(r)?,
        },
        11 => InstructionKind::Abandon {
            place: decode_place(r)?,
        },
        12 => InstructionKind::SyncEnter,
        13 => InstructionKind::SyncExit,
        14 => InstructionKind::SerialEnter {
            exec: Local(r.u32()?),
            scope: Local(r.u32()?),
        },
        15 => InstructionKind::SerialExit {
            exec: Local(r.u32()?),
        },
        t => return Err(WireError::InvalidTag("InstructionKind", t)),
    };
    let span = decode_span(r)?;
    Ok(Instruction { kind, span })
}

fn encode_intrinsic(w: &mut Writer, op: IntrinsicOp) {
    match op {
        // Wire tags 0..=13 retired with legacy Store/ByteBuffer.
        IntrinsicOp::MutexCreate => w.u8(14),
        IntrinsicOp::MutexLock => w.u8(15),
        IntrinsicOp::MutexValue => w.u8(16),
        IntrinsicOp::MutexUnlock => w.u8(17),
        IntrinsicOp::SyncLoad => w.u8(18),
        IntrinsicOp::SyncStore => w.u8(19),
        IntrinsicOp::SyncFetchAdd => w.u8(20),
        IntrinsicOp::SyncCompareExchange => w.u8(21),
        // Wire tags 22..=38 and 40 retired with legacy Task/Registration/ThreadScope/ManagedCreate.
        IntrinsicOp::BoxDynCreate => w.u8(39),
        IntrinsicOp::SyncInit => w.u8(41),
        IntrinsicOp::ScopedCallback => w.u8(42),
        IntrinsicOp::SyncLoadOrdered(o) => {
            w.u8(43);
            encode_memory_order(w, o);
        }
        IntrinsicOp::SyncStoreOrdered(o) => {
            w.u8(44);
            encode_memory_order(w, o);
        }
        IntrinsicOp::SyncFetchAddOrdered(o) => {
            w.u8(45);
            encode_memory_order(w, o);
        }
        IntrinsicOp::SyncExchangeOrdered(o) => {
            w.u8(46);
            encode_memory_order(w, o);
        }
        IntrinsicOp::SyncCompareExchangeOrdered { success, failure } => {
            w.u8(47);
            encode_memory_order(w, success);
            encode_memory_order(w, failure);
        }
        IntrinsicOp::CNull => w.u8(48),
        IntrinsicOp::CCallback => w.u8(49),
        // Wire tag 50 retired with legacy StoreSliceBorrow.
        IntrinsicOp::ScopeArenaNew { addr } => {
            w.u8(51);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::ScopeArenaReset => w.u8(52),
        IntrinsicOp::ScopePlace { addr } => {
            w.u8(53);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::ScopeTryPlace { addr } => {
            w.u8(54);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::PoolNew => w.u8(55),
        IntrinsicOp::PoolPut => w.u8(56),
        IntrinsicOp::PoolGet { mutability } => {
            w.u8(57);
            encode_mutability(w, mutability);
        }
        IntrinsicOp::PoolRemove => w.u8(58),
        IntrinsicOp::PoolLen => w.u8(59),
        IntrinsicOp::ScopeMergeBegin { addr } => {
            w.u8(60);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::ScopeMergeCommit { addr } => {
            w.u8(61);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::ScopeMergeRollback { addr } => {
            w.u8(62);
            encode_scope_addr(w, addr);
        }
        IntrinsicOp::CellNew => w.u8(63),
        IntrinsicOp::CellGet => w.u8(64),
        IntrinsicOp::CellSet => w.u8(65),
        IntrinsicOp::CellReplace => w.u8(66),
        IntrinsicOp::YieldNow => w.u8(67),
        IntrinsicOp::VecNew => w.u8(68),
        IntrinsicOp::VecLen => w.u8(69),
        IntrinsicOp::VecCapacity => w.u8(70),
        IntrinsicOp::VecReserve => w.u8(71),
        IntrinsicOp::VecPush => w.u8(72),
        IntrinsicOp::VecTryPush => w.u8(73),
        IntrinsicOp::VecPop => w.u8(74),
        IntrinsicOp::VecTruncate => w.u8(75),
        IntrinsicOp::VecBorrow { mutability } => {
            w.u8(76);
            encode_mutability(w, mutability);
        }
        IntrinsicOp::VecSlice { mutability } => {
            w.u8(77);
            encode_mutability(w, mutability);
        }
        IntrinsicOp::TaskScopeNew => w.u8(78),
        IntrinsicOp::TaskScopeWait => w.u8(79),
        IntrinsicOp::TaskScopeCancelWait => w.u8(80),
        IntrinsicOp::GoSpawn => w.u8(81),
        IntrinsicOp::TaskWait => w.u8(82),
        IntrinsicOp::TaskCancel => w.u8(83),
        IntrinsicOp::SelectRace => w.u8(84),
        IntrinsicOp::AsyncIsCancelled => w.u8(85),
        IntrinsicOp::TaskIsReady => w.u8(86),
        IntrinsicOp::AsyncBlocking => w.u8(87),
        IntrinsicOp::TaskGroupNew => w.u8(88),
        IntrinsicOp::TaskGroupCapacity => w.u8(89),
        IntrinsicOp::TaskGroupAvailable => w.u8(90),
        IntrinsicOp::TaskTryReserve => w.u8(91),
        IntrinsicOp::TaskReserveStart => w.u8(92),
        IntrinsicOp::AsyncSleepUntil => w.u8(93),
        IntrinsicOp::AsyncWaitI32 => w.u8(94),
        IntrinsicOp::AsyncWakeI32 => w.u8(95),
        IntrinsicOp::AsyncWaitI64 => w.u8(96),
        IntrinsicOp::AsyncWakeI64 => w.u8(97),
        IntrinsicOp::AsyncTaskScopeEpoch => w.u8(98),
        IntrinsicOp::AsyncWaitTaskScope => w.u8(99),
        IntrinsicOp::AsyncIoWait => w.u8(100),
        IntrinsicOp::AsyncIoClose => w.u8(101),
        IntrinsicOp::TryJoin => w.u8(102),
        IntrinsicOp::VecIntoIter => w.u8(103),
        IntrinsicOp::VecIntoIterNext => w.u8(104),
        IntrinsicOp::VecIntoIterLen => w.u8(105),
        IntrinsicOp::SerialExecNew => w.u8(106),
    }
}
fn encode_memory_order(w: &mut Writer, o: super::inst::MemoryOrder) {
    use super::inst::MemoryOrder;
    w.u8(match o {
        MemoryOrder::Relaxed => 0,
        MemoryOrder::Acquire => 1,
        MemoryOrder::Release => 2,
        MemoryOrder::AcqRel => 3,
        MemoryOrder::SeqCst => 4,
    });
}
fn decode_memory_order(r: &mut Reader<'_>) -> Result<super::inst::MemoryOrder, WireError> {
    use super::inst::MemoryOrder;
    match r.u8()? {
        0 => Ok(MemoryOrder::Relaxed),
        1 => Ok(MemoryOrder::Acquire),
        2 => Ok(MemoryOrder::Release),
        3 => Ok(MemoryOrder::AcqRel),
        4 => Ok(MemoryOrder::SeqCst),
        t => Err(WireError::InvalidTag("MemoryOrder", t)),
    }
}
fn decode_intrinsic(r: &mut Reader<'_>) -> Result<IntrinsicOp, WireError> {
    match r.u8()? {
        // Tags 0..=13 retired with legacy Store/ByteBuffer.
        14 => Ok(IntrinsicOp::MutexCreate),
        15 => Ok(IntrinsicOp::MutexLock),
        16 => Ok(IntrinsicOp::MutexValue),
        17 => Ok(IntrinsicOp::MutexUnlock),
        18 => Ok(IntrinsicOp::SyncLoad),
        19 => Ok(IntrinsicOp::SyncStore),
        20 => Ok(IntrinsicOp::SyncFetchAdd),
        21 => Ok(IntrinsicOp::SyncCompareExchange),
        // Tags 22..=38 and 40 retired with legacy Task/Registration/ThreadScope/ManagedCreate.
        39 => Ok(IntrinsicOp::BoxDynCreate),
        41 => Ok(IntrinsicOp::SyncInit),
        42 => Ok(IntrinsicOp::ScopedCallback),
        43 => Ok(IntrinsicOp::SyncLoadOrdered(decode_memory_order(r)?)),
        44 => Ok(IntrinsicOp::SyncStoreOrdered(decode_memory_order(r)?)),
        45 => Ok(IntrinsicOp::SyncFetchAddOrdered(decode_memory_order(r)?)),
        46 => Ok(IntrinsicOp::SyncExchangeOrdered(decode_memory_order(r)?)),
        47 => Ok(IntrinsicOp::SyncCompareExchangeOrdered {
            success: decode_memory_order(r)?,
            failure: decode_memory_order(r)?,
        }),
        48 => Ok(IntrinsicOp::CNull),
        49 => Ok(IntrinsicOp::CCallback),
        // Tag 50 retired with legacy StoreSliceBorrow.
        51 => Ok(IntrinsicOp::ScopeArenaNew {
            addr: decode_scope_addr(r)?,
        }),
        52 => Ok(IntrinsicOp::ScopeArenaReset),
        53 => Ok(IntrinsicOp::ScopePlace {
            addr: decode_scope_addr(r)?,
        }),
        54 => Ok(IntrinsicOp::ScopeTryPlace {
            addr: decode_scope_addr(r)?,
        }),
        55 => Ok(IntrinsicOp::PoolNew),
        56 => Ok(IntrinsicOp::PoolPut),
        57 => Ok(IntrinsicOp::PoolGet {
            mutability: decode_mutability(r)?,
        }),
        58 => Ok(IntrinsicOp::PoolRemove),
        59 => Ok(IntrinsicOp::PoolLen),
        60 => Ok(IntrinsicOp::ScopeMergeBegin {
            addr: decode_scope_addr(r)?,
        }),
        61 => Ok(IntrinsicOp::ScopeMergeCommit {
            addr: decode_scope_addr(r)?,
        }),
        62 => Ok(IntrinsicOp::ScopeMergeRollback {
            addr: decode_scope_addr(r)?,
        }),
        63 => Ok(IntrinsicOp::CellNew),
        64 => Ok(IntrinsicOp::CellGet),
        65 => Ok(IntrinsicOp::CellSet),
        66 => Ok(IntrinsicOp::CellReplace),
        67 => Ok(IntrinsicOp::YieldNow),
        68 => Ok(IntrinsicOp::VecNew),
        69 => Ok(IntrinsicOp::VecLen),
        70 => Ok(IntrinsicOp::VecCapacity),
        71 => Ok(IntrinsicOp::VecReserve),
        72 => Ok(IntrinsicOp::VecPush),
        73 => Ok(IntrinsicOp::VecTryPush),
        74 => Ok(IntrinsicOp::VecPop),
        75 => Ok(IntrinsicOp::VecTruncate),
        76 => Ok(IntrinsicOp::VecBorrow {
            mutability: decode_mutability(r)?,
        }),
        77 => Ok(IntrinsicOp::VecSlice {
            mutability: decode_mutability(r)?,
        }),
        78 => Ok(IntrinsicOp::TaskScopeNew),
        79 => Ok(IntrinsicOp::TaskScopeWait),
        80 => Ok(IntrinsicOp::TaskScopeCancelWait),
        81 => Ok(IntrinsicOp::GoSpawn),
        82 => Ok(IntrinsicOp::TaskWait),
        83 => Ok(IntrinsicOp::TaskCancel),
        84 => Ok(IntrinsicOp::SelectRace),
        85 => Ok(IntrinsicOp::AsyncIsCancelled),
        86 => Ok(IntrinsicOp::TaskIsReady),
        87 => Ok(IntrinsicOp::AsyncBlocking),
        88 => Ok(IntrinsicOp::TaskGroupNew),
        89 => Ok(IntrinsicOp::TaskGroupCapacity),
        90 => Ok(IntrinsicOp::TaskGroupAvailable),
        91 => Ok(IntrinsicOp::TaskTryReserve),
        92 => Ok(IntrinsicOp::TaskReserveStart),
        93 => Ok(IntrinsicOp::AsyncSleepUntil),
        94 => Ok(IntrinsicOp::AsyncWaitI32),
        95 => Ok(IntrinsicOp::AsyncWakeI32),
        96 => Ok(IntrinsicOp::AsyncWaitI64),
        97 => Ok(IntrinsicOp::AsyncWakeI64),
        98 => Ok(IntrinsicOp::AsyncTaskScopeEpoch),
        99 => Ok(IntrinsicOp::AsyncWaitTaskScope),
        100 => Ok(IntrinsicOp::AsyncIoWait),
        101 => Ok(IntrinsicOp::AsyncIoClose),
        102 => Ok(IntrinsicOp::TryJoin),
        103 => Ok(IntrinsicOp::VecIntoIter),
        104 => Ok(IntrinsicOp::VecIntoIterNext),
        105 => Ok(IntrinsicOp::VecIntoIterLen),
        106 => Ok(IntrinsicOp::SerialExecNew),
        t => Err(WireError::InvalidTag("IntrinsicOp", t)),
    }
}

fn encode_trap(w: &mut Writer, t: TrapKind) {
    w.u8(match t {
        TrapKind::Bounds => 0,
        TrapKind::Overflow => 1,
        TrapKind::DivideByZero => 2,
        TrapKind::Conversion => 3,
        TrapKind::Explicit => 4,
        TrapKind::Cancel => 5,
    });
}
fn decode_trap(r: &mut Reader<'_>) -> Result<TrapKind, WireError> {
    match r.u8()? {
        0 => Ok(TrapKind::Bounds),
        1 => Ok(TrapKind::Overflow),
        2 => Ok(TrapKind::DivideByZero),
        3 => Ok(TrapKind::Conversion),
        4 => Ok(TrapKind::Explicit),
        5 => Ok(TrapKind::Cancel),
        t => Err(WireError::InvalidTag("TrapKind", t)),
    }
}

fn encode_terminator(w: &mut Writer, t: &Terminator) {
    match t {
        Terminator::Goto { target } => {
            w.u8(0);
            w.u32(target.0);
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            w.u8(1);
            encode_operand(w, discr);
            w.vec(arms, |w, (v, b)| {
                w.u128(*v);
                w.u32(b.0);
            });
            w.u32(otherwise.0);
        }
        Terminator::Return { value } => {
            w.u8(2);
            encode_operand(w, value);
        }
        Terminator::Call {
            callee,
            args,
            dest,
            target,
            cancel,
        } => {
            w.u8(3);
            match callee {
                Callee::Direct(id) => {
                    w.u8(0);
                    w.u32(id.0);
                }
                Callee::Indirect(o) => {
                    w.u8(1);
                    encode_operand(w, o);
                }
                Callee::Closure { closure, mode } => {
                    w.u8(2);
                    encode_place(w, closure);
                    w.u8(match mode {
                        ClosureCallMode::Shared => 0,
                        ClosureCallMode::Mut => 1,
                        ClosureCallMode::Once => 2,
                    });
                }
                Callee::DynSlot { object, slot } => {
                    w.u8(3);
                    encode_operand(w, object);
                    w.u32(*slot);
                }
                Callee::Foreign(id) => {
                    w.u8(4);
                    w.u32(id.0);
                }
                Callee::Intrinsic(op) => {
                    w.u8(5);
                    encode_intrinsic(w, *op);
                }
            }
            w.vec(args, encode_operand);
            encode_place(w, dest);
            w.u32(target.0);
            w.opt(cancel.as_ref(), |w, b| w.u32(b.0));
        }
        Terminator::Assert {
            cond,
            expected,
            target,
            trap,
        } => {
            w.u8(4);
            encode_operand(w, cond);
            w.bool(*expected);
            w.u32(target.0);
            encode_trap(w, *trap);
        }
        Terminator::Unreachable => w.u8(5),
        Terminator::Trap(k) => {
            w.u8(6);
            encode_trap(w, *k);
        }
    }
}
fn decode_terminator(r: &mut Reader<'_>) -> Result<Terminator, WireError> {
    match r.u8()? {
        0 => Ok(Terminator::Goto {
            target: BlockId(r.u32()?),
        }),
        1 => Ok(Terminator::Switch {
            discr: decode_operand(r)?,
            arms: r.vec(|r| Ok((r.u128()?, BlockId(r.u32()?))))?,
            otherwise: BlockId(r.u32()?),
        }),
        2 => Ok(Terminator::Return {
            value: decode_operand(r)?,
        }),
        3 => {
            let callee = match r.u8()? {
                0 => Callee::Direct(FnId(r.u32()?)),
                1 => Callee::Indirect(decode_operand(r)?),
                2 => {
                    let closure = decode_place(r)?;
                    let mode = match r.u8()? {
                        0 => ClosureCallMode::Shared,
                        1 => ClosureCallMode::Mut,
                        2 => ClosureCallMode::Once,
                        t => return Err(WireError::InvalidTag("ClosureCallMode", t)),
                    };
                    Callee::Closure { closure, mode }
                }
                3 => Callee::DynSlot {
                    object: decode_operand(r)?,
                    slot: r.u32()?,
                },
                4 => Callee::Foreign(ForeignId(r.u32()?)),
                5 => Callee::Intrinsic(decode_intrinsic(r)?),
                t => return Err(WireError::InvalidTag("Callee", t)),
            };
            Ok(Terminator::Call {
                callee,
                args: r.vec(decode_operand)?,
                dest: decode_place(r)?,
                target: BlockId(r.u32()?),
                cancel: r.opt(|r| Ok(BlockId(r.u32()?)))?,
            })
        }
        4 => Ok(Terminator::Assert {
            cond: decode_operand(r)?,
            expected: r.bool()?,
            target: BlockId(r.u32()?),
            trap: decode_trap(r)?,
        }),
        5 => Ok(Terminator::Unreachable),
        6 => Ok(Terminator::Trap(decode_trap(r)?)),
        t => Err(WireError::InvalidTag("Terminator", t)),
    }
}

fn encode_function(w: &mut Writer, f: &Function) {
    w.str(&f.name);
    w.vec(&f.sig.params, |w, t| w.u32(t.0));
    w.u32(f.sig.result.0);
    w.u32(f.sig.type_params);
    w.u32(f.sig.region_params);
    match f.sig.role {
        FnRole::Normal => w.u8(0),
        FnRole::Drop(adt) => {
            w.u8(1);
            w.u32(adt.0);
        }
        FnRole::DynSlotImpl {
            dyn_id,
            concrete_ty,
            slot,
        } => {
            w.u8(2);
            w.u32(dyn_id.0);
            w.u32(concrete_ty.0);
            w.u32(slot);
        }
        FnRole::Abandon(adt) => {
            w.u8(3);
            w.u32(adt.0);
        }
        FnRole::LinearMethod(adt) => {
            w.u8(4);
            w.u32(adt.0);
        }
    }
    w.u8(match f.sig.resume_mode {
        ResumeMode::Local => 0,
        ResumeMode::Transfer => 1,
    });
    w.vec(&f.sig.state_contracts, encode_state_contract_clause);
    w.u32(f.body.param_count);
    w.vec(&f.body.locals, |w, l| {
        w.u32(l.ty.0);
        w.opt(l.name.as_ref(), |w, s| w.str(s));
    });
    w.vec(&f.body.captures, |w, t| w.u32(t.0));
    w.opt(f.body.closure.as_ref(), |w, c| w.u32(c.0));
    w.u32(f.body.result.0);
    w.vec(&f.body.param_env.copy_params, |w, b| w.bool(*b));
    w.vec(&f.body.drop_flags, |w, df| {
        w.u32(df.flag.0);
        encode_place(w, &df.place);
    });
    w.vec(&f.body.blocks, |w, b| {
        w.vec(&b.instructions, encode_inst);
        encode_terminator(w, &b.terminator);
        encode_span(w, b.terminator_span);
    });
}
fn decode_function(r: &mut Reader<'_>) -> Result<Function, WireError> {
    let name = r.string()?;
    let params = r.vec(|r| Ok(TyId(r.u32()?)))?;
    let sig_result = TyId(r.u32()?);
    let type_params = r.u32()?;
    let region_params = r.u32()?;
    let role = match r.u8()? {
        0 => FnRole::Normal,
        1 => FnRole::Drop(AdtId(r.u32()?)),
        2 => FnRole::DynSlotImpl {
            dyn_id: DynId(r.u32()?),
            concrete_ty: TyId(r.u32()?),
            slot: r.u32()?,
        },
        3 => FnRole::Abandon(AdtId(r.u32()?)),
        4 => FnRole::LinearMethod(AdtId(r.u32()?)),
        t => return Err(WireError::InvalidTag("FnRole", t)),
    };
    let resume_mode = match r.u8()? {
        0 => ResumeMode::Local,
        1 => ResumeMode::Transfer,
        t => return Err(WireError::InvalidTag("ResumeMode", t)),
    };
    let state_contracts = r.vec(|r| match r.u8()? {
        0 => Ok(StateContractClause::RequiresState {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        1 => Ok(StateContractClause::ProvidesRetired { param: r.u32()? }),
        2 => Ok(StateContractClause::ProvidesOnPending {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        3 => Ok(StateContractClause::ProvidesOnReady {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        4 => Ok(StateContractClause::ProvidesState {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        5 => Ok(StateContractClause::ProvidesOnOk {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        6 => Ok(StateContractClause::ProvidesOnErr {
            param: r.u32()?,
            states: ProtocolStateSet(r.u64()?),
        }),
        7 => Ok(StateContractClause::RequiresApart {
            param_a: r.u32()?,
            param_b: r.u32()?,
        }),
        8 => Ok(StateContractClause::InvalidationUpperBound),
        9 => {
            let param = r.u32()?;
            let len = r.u8()? as usize;
            if len > ContractFieldPath::MAX_DEPTH {
                return Err(WireError::InvalidTag("ContractFieldPath", len as u8));
            }
            let mut fields = [FieldIdx(0); 4];
            for slot in fields.iter_mut().take(len) {
                *slot = FieldIdx(r.u32()?);
            }
            Ok(StateContractClause::Invalidates {
                param,
                path: ContractFieldPath {
                    len: len as u8,
                    fields,
                },
            })
        }
        10 => Ok(StateContractClause::AllowsRollback { param: r.u32()? }),
        11 => Ok(StateContractClause::ReceiverFieldsBounded),
        12 => Ok(StateContractClause::ReceiverFieldAccess {
            field: FieldIdx(r.u32()?),
            write: r.bool()?,
        }),
        13 => Ok(StateContractClause::ExportedReceiverWhole),
        14 => Ok(StateContractClause::ScopeAccess(Box::new(
            decode_scope_access_contract(r)?,
        ))),
        15 => Ok(StateContractClause::SyncOnly),
        t => Err(WireError::InvalidTag("StateContractClause", t)),
    })?;
    let param_count = r.u32()?;
    let locals = r.vec(|r| {
        Ok(LocalDecl {
            ty: TyId(r.u32()?),
            name: r.opt(Reader::string)?,
        })
    })?;
    let captures = r.vec(|r| Ok(TyId(r.u32()?)))?;
    let closure = r.opt(|r| Ok(ClosureId(r.u32()?)))?;
    let result = TyId(r.u32()?);
    let copy_params = r.vec(Reader::bool)?;
    let drop_flags = r.vec(|r| {
        Ok(DropFlag {
            flag: Local(r.u32()?),
            place: decode_place(r)?,
        })
    })?;
    let blocks = r.vec(|r| {
        Ok(Block {
            instructions: r.vec(decode_inst)?,
            terminator: decode_terminator(r)?,
            terminator_span: decode_span(r)?,
        })
    })?;
    Ok(Function {
        name,
        sig: FnSig {
            params,
            result: sig_result,
            type_params,
            region_params,
            role,
            resume_mode,
            state_contracts,
        },
        body: Body {
            param_count,
            locals,
            captures,
            closure,
            result,
            param_env: ParamEnv { copy_params },
            drop_flags,
            blocks,
        },
    })
}

fn encode_foreign_decl(w: &mut Writer, f: &ForeignDecl) {
    w.str(&f.symbol);
    w.u8(match f.abi {
        ForeignAbi::C => 0,
    });
    w.vec(&f.params, |w, t| w.u32(t.0));
    w.u32(f.result.0);
    w.vec(&f.noescape_params, |w, i| w.u32(*i));
    w.u8(match f.callback_role {
        None => 0,
        Some(ForeignCallbackRole::AsyncRegister) => 1,
        Some(ForeignCallbackRole::AsyncRequestClose) => 2,
        Some(ForeignCallbackRole::AsyncPollDrain) => 3,
        Some(ForeignCallbackRole::ThreadAsyncRegister) => 4,
        Some(ForeignCallbackRole::ThreadAsyncRequestClose) => 5,
        Some(ForeignCallbackRole::ThreadAsyncPollDrain) => 6,
        Some(ForeignCallbackRole::ScopedRegister) => 7,
        Some(ForeignCallbackRole::ScopedClose) => 8,
    });
    w.bool(f.thread_async_driver_transfer);
}
fn decode_foreign_decl(r: &mut Reader<'_>) -> Result<ForeignDecl, WireError> {
    let symbol = r.string()?;
    let abi = match r.u8()? {
        0 => ForeignAbi::C,
        t => return Err(WireError::InvalidTag("ForeignAbi", t)),
    };
    let params = r.vec(|r| Ok(TyId(r.u32()?)))?;
    let result = TyId(r.u32()?);
    let noescape_params = r.vec(Reader::u32)?;
    let callback_role = match r.u8()? {
        0 => None,
        1 => Some(ForeignCallbackRole::AsyncRegister),
        2 => Some(ForeignCallbackRole::AsyncRequestClose),
        3 => Some(ForeignCallbackRole::AsyncPollDrain),
        4 => Some(ForeignCallbackRole::ThreadAsyncRegister),
        5 => Some(ForeignCallbackRole::ThreadAsyncRequestClose),
        6 => Some(ForeignCallbackRole::ThreadAsyncPollDrain),
        7 => Some(ForeignCallbackRole::ScopedRegister),
        8 => Some(ForeignCallbackRole::ScopedClose),
        t => return Err(WireError::InvalidTag("ForeignCallbackRole", t)),
    };
    let thread_async_driver_transfer = r.bool()?;
    Ok(ForeignDecl {
        symbol,
        abi,
        params,
        result,
        noescape_params,
        callback_role,
        thread_async_driver_transfer,
    })
}

// ---- certificate -----------------------------------------------------------

fn encode_scope_identity(w: &mut Writer, id: &ScopeIdentity) {
    match id {
        ScopeIdentity::Param(p) => {
            w.u8(0);
            w.u32(*p);
        }
        ScopeIdentity::Lexical(s) => {
            w.u8(1);
            w.u32(s.0);
        }
        ScopeIdentity::Instance(loc) => {
            w.u8(2);
            w.u32(loc.block.0);
            w.opt(loc.instruction.as_ref(), |w, i| w.u32(*i));
        }
    }
}
fn decode_scope_identity(r: &mut Reader<'_>) -> Result<ScopeIdentity, WireError> {
    match r.u8()? {
        0 => Ok(ScopeIdentity::Param(r.u32()?)),
        1 => Ok(ScopeIdentity::Lexical(ScopeId(r.u32()?))),
        2 => Ok(ScopeIdentity::Instance(OpLocation {
            block: BlockId(r.u32()?),
            instruction: r.opt(Reader::u32)?,
        })),
        t => Err(WireError::InvalidTag("ScopeIdentity", t)),
    }
}

fn encode_fn_cert(w: &mut Writer, c: &FunctionCertificate) {
    w.u32(c.function.0);
    w.vec(&c.invariants, |w, inv| {
        w.u32(inv.block.0);
        w.vec(&inv.init, |w, p| {
            encode_place(w, &p.place);
            w.u8(match p.state {
                InitClaim::Init => 0,
                InitClaim::Uninit => 1,
                InitClaim::Maybe => 2,
            });
        });
        w.vec(&inv.variants, |w, v| {
            encode_place(w, &v.place);
            w.u32(v.variant);
        });
        w.vec(&inv.tags, |w, t| {
            w.u32(t.local.0);
            encode_place(w, &t.place);
        });
        w.vec(&inv.flags, |w, f| {
            w.u32(f.flag.0);
            encode_place(w, &f.place);
        });
        w.vec(&inv.loans, |w, l| {
            w.u32(l.holder.0);
            match l.origin {
                LoanOrigin::External => w.u8(0),
                LoanOrigin::Region(reg) => {
                    w.u8(1);
                    w.u32(reg);
                }
                LoanOrigin::At(loc) => {
                    w.u8(2);
                    w.u32(loc.block.0);
                    w.opt(loc.instruction.as_ref(), |w, i| w.u32(*i));
                }
            }
        });
        w.vec(&inv.neq, |w, n| {
            w.u32(n.left.0);
            w.u32(n.right.0);
        });
        w.vec(&inv.lin_facts, |w, lf| {
            w.vec(&lf.terms, |w, t| {
                w.u32(t.local.0);
                w.u64(t.coeff as u64);
            });
            w.u64(lf.rhs as u64);
        });
        w.vec(&inv.loan_idx_fresh, |w, f| {
            match f.loan {
                LoanOrigin::External => w.u8(0),
                LoanOrigin::Region(reg) => {
                    w.u8(1);
                    w.u32(reg);
                }
                LoanOrigin::At(loc) => {
                    w.u8(2);
                    w.u32(loc.block.0);
                    w.opt(loc.instruction.as_ref(), |w, i| w.u32(*i));
                }
            }
            w.u32(f.index.0);
        });
        w.vec(&inv.scope_owners, |w, o| {
            encode_place(w, &o.place);
            encode_scope_identity(w, &o.identity);
        });
        w.vec(&inv.ptr_scopes, |w, p| {
            w.u32(p.holder.0);
            encode_scope_identity(w, &p.identity);
        });
        w.vec(&inv.field_ptr_scopes, |w, o| {
            encode_place(w, &o.place);
            encode_scope_identity(w, &o.identity);
        });
        w.vec(&inv.empty_containers, |w, l| w.u32(l.0));
        w.vec(&inv.live_scopes, encode_scope_identity);
        w.vec(&inv.merge_parents, |w, m| {
            encode_scope_identity(w, &m.lane);
            encode_scope_identity(w, &m.parent);
        });
    });
    w.vec(&c.arith_certs, |w, ac| {
        w.u32(ac.block.0);
        w.u32(ac.instruction);
        match ac.goal {
            ArithGoal::Lt { left, right } => {
                w.u8(0);
                w.u32(left.0);
                w.u32(right.0);
            }
            ArithGoal::Neq { left, right } => {
                w.u8(1);
                w.u32(left.0);
                w.u32(right.0);
            }
            ArithGoal::Le { left, right } => {
                w.u8(2);
                w.u32(left.0);
                w.u32(right.0);
            }
            ArithGoal::NonNeg { value } => {
                w.u8(3);
                w.u32(value.0);
            }
            ArithGoal::Unreachable => w.u8(4),
        }
        w.vec(&ac.weights, |w, &wt| w.u32(wt));
    });
}
fn decode_fn_cert(r: &mut Reader<'_>) -> Result<FunctionCertificate, WireError> {
    let function = FnId(r.u32()?);
    let invariants = r.vec(|r| {
        let block = BlockId(r.u32()?);
        let init = r.vec(|r| {
            let place = decode_place(r)?;
            let state = match r.u8()? {
                0 => InitClaim::Init,
                1 => InitClaim::Uninit,
                2 => InitClaim::Maybe,
                t => return Err(WireError::InvalidTag("InitClaim", t)),
            };
            Ok(PlaceInit { place, state })
        })?;
        let variants = r.vec(|r| {
            Ok(VariantClaim {
                place: decode_place(r)?,
                variant: r.u32()?,
            })
        })?;
        let tags = r.vec(|r| {
            Ok(TagClaim {
                local: Local(r.u32()?),
                place: decode_place(r)?,
            })
        })?;
        let flags = r.vec(|r| {
            Ok(FlagClaim {
                flag: Local(r.u32()?),
                place: decode_place(r)?,
            })
        })?;
        let loans = r.vec(|r| {
            let holder = Local(r.u32()?);
            let origin = match r.u8()? {
                0 => LoanOrigin::External,
                1 => LoanOrigin::Region(r.u32()?),
                2 => LoanOrigin::At(OpLocation {
                    block: BlockId(r.u32()?),
                    instruction: r.opt(Reader::u32)?,
                }),
                t => return Err(WireError::InvalidTag("LoanOrigin", t)),
            };
            Ok(LoanClaim { holder, origin })
        })?;
        let neq = r.vec(|r| {
            Ok(NeqClaim {
                left: Local(r.u32()?),
                right: Local(r.u32()?),
            })
        })?;
        let lin_facts = r.vec(|r| {
            let terms = r.vec(|r| {
                Ok(ArithTerm {
                    local: Local(r.u32()?),
                    coeff: r.u64()? as i64,
                })
            })?;
            let rhs = r.u64()? as i64;
            Ok(LinearIneqClaim { terms, rhs })
        })?;
        let loan_idx_fresh = r.vec(|r| {
            let loan = match r.u8()? {
                0 => LoanOrigin::External,
                1 => LoanOrigin::Region(r.u32()?),
                2 => LoanOrigin::At(OpLocation {
                    block: BlockId(r.u32()?),
                    instruction: r.opt(Reader::u32)?,
                }),
                t => return Err(WireError::InvalidTag("LoanOrigin", t)),
            };
            let index = Local(r.u32()?);
            Ok(LoanIdxFreshClaim { loan, index })
        })?;
        let scope_owners = r.vec(|r| {
            Ok(ScopeOwnerClaim {
                place: decode_place(r)?,
                identity: decode_scope_identity(r)?,
            })
        })?;
        let ptr_scopes = r.vec(|r| {
            Ok(PtrScopeClaim {
                holder: Local(r.u32()?),
                identity: decode_scope_identity(r)?,
            })
        })?;
        let field_ptr_scopes = r.vec(|r| {
            Ok(ScopeOwnerClaim {
                place: decode_place(r)?,
                identity: decode_scope_identity(r)?,
            })
        })?;
        let empty_containers = r.vec(|r| Ok(Local(r.u32()?)))?;
        let live_scopes = r.vec(decode_scope_identity)?;
        let merge_parents = r.vec(|r| {
            Ok(MergeParentClaim {
                lane: decode_scope_identity(r)?,
                parent: decode_scope_identity(r)?,
            })
        })?;
        Ok(BlockInvariant {
            block,
            init,
            variants,
            tags,
            flags,
            loans,
            neq,
            lin_facts,
            loan_idx_fresh,
            scope_owners,
            ptr_scopes,
            field_ptr_scopes,
            empty_containers,
            live_scopes,
            merge_parents,
        })
    })?;
    let arith_certs = r.vec(|r| {
        let block = BlockId(r.u32()?);
        let instruction = r.u32()?;
        let goal = match r.u8()? {
            0 => ArithGoal::Lt {
                left: Local(r.u32()?),
                right: Local(r.u32()?),
            },
            1 => ArithGoal::Neq {
                left: Local(r.u32()?),
                right: Local(r.u32()?),
            },
            2 => ArithGoal::Le {
                left: Local(r.u32()?),
                right: Local(r.u32()?),
            },
            3 => ArithGoal::NonNeg {
                value: Local(r.u32()?),
            },
            4 => ArithGoal::Unreachable,
            t => return Err(WireError::InvalidTag("ArithGoal", t)),
        };
        let weights = r.vec(Reader::u32)?;
        Ok(BlockArithCert {
            block,
            instruction,
            goal,
            weights,
        })
    })?;
    Ok(FunctionCertificate {
        function,
        invariants,
        arith_certs,
    })
}

// ---- source map & semantic candidate bundle --------------------------------

fn encode_op_loc(w: &mut Writer, loc: OpLocation) {
    w.u32(loc.block.0);
    w.opt(loc.instruction.as_ref(), |w, i| w.u32(*i));
}

fn decode_op_loc(r: &mut Reader<'_>) -> Result<OpLocation, WireError> {
    Ok(OpLocation {
        block: BlockId(r.u32()?),
        instruction: r.opt(Reader::u32)?,
    })
}

fn encode_source_relation(w: &mut Writer, rel: &SourceRelation) {
    match rel {
        SourceRelation::Binding { node, local } => {
            w.u8(0);
            w.u32(node.0);
            w.u32(local.0);
        }
        SourceRelation::FieldSelect { node, field, at } => {
            w.u8(1);
            w.u32(node.0);
            w.u32(field.adt.0);
            w.u32(field.variant.0);
            w.u32(field.field.0);
            w.u32(field.args.0);
            encode_op_loc(w, *at);
        }
        SourceRelation::Evaluation { node, ordinal, at } => {
            w.u8(2);
            w.u32(node.0);
            w.u32(*ordinal);
            encode_op_loc(w, *at);
        }
        SourceRelation::ResourceOp { node, at } => {
            w.u8(3);
            w.u32(node.0);
            encode_op_loc(w, *at);
        }
    }
}

fn decode_source_relation(r: &mut Reader<'_>) -> Result<SourceRelation, WireError> {
    match r.u8()? {
        0 => Ok(SourceRelation::Binding {
            node: NodeId(r.u32()?),
            local: Local(r.u32()?),
        }),
        1 => Ok(SourceRelation::FieldSelect {
            node: NodeId(r.u32()?),
            field: FieldRef {
                adt: AdtId(r.u32()?),
                variant: VariantIdx(r.u32()?),
                field: FieldIdx(r.u32()?),
                args: ArgsId(r.u32()?),
            },
            at: decode_op_loc(r)?,
        }),
        2 => Ok(SourceRelation::Evaluation {
            node: NodeId(r.u32()?),
            ordinal: r.u32()?,
            at: decode_op_loc(r)?,
        }),
        3 => Ok(SourceRelation::ResourceOp {
            node: NodeId(r.u32()?),
            at: decode_op_loc(r)?,
        }),
        t => Err(WireError::InvalidTag("SourceRelation", t)),
    }
}

fn encode_fn_source_map(w: &mut Writer, f: &FunctionSourceMap) {
    w.u32(f.function.0);
    w.str(&f.module_path);
    w.u32(f.declaration.0);
    encode_span(w, f.declaration_span);
    w.u8(match f.origin {
        FunctionOrigin::TopLevel => 0,
        FunctionOrigin::Method => 1,
        FunctionOrigin::Specialized => 2,
        FunctionOrigin::Synthesized => 3,
    });
    w.vec(&f.relations, encode_source_relation);
    w.vec(&f.spans, |w, (loc, sp)| {
        encode_op_loc(w, *loc);
        encode_span(w, *sp);
    });
}

fn decode_fn_source_map(r: &mut Reader<'_>) -> Result<FunctionSourceMap, WireError> {
    let function = FnId(r.u32()?);
    let module_path = r.string()?;
    let declaration = NodeId(r.u32()?);
    let declaration_span = decode_span(r)?;
    let origin = match r.u8()? {
        0 => FunctionOrigin::TopLevel,
        1 => FunctionOrigin::Method,
        2 => FunctionOrigin::Specialized,
        3 => FunctionOrigin::Synthesized,
        t => return Err(WireError::InvalidTag("FunctionOrigin", t)),
    };
    Ok(FunctionSourceMap {
        function,
        module_path,
        declaration,
        declaration_span,
        origin,
        relations: r.vec(decode_source_relation)?,
        spans: r.vec(|r| Ok((decode_op_loc(r)?, decode_span(r)?)))?,
    })
}

/// Encodes an untrusted semantic candidate `(Module, SourceMap, Certificate)`
/// with a leading SHA-256 integrity envelope. Decoding never grants safety
/// authority; the caller must still execute fresh `zil-check` verification.
pub fn encode_semantic_candidate(
    module: &Module,
    source_map: &SourceMap,
    cert: &Certificate,
) -> Vec<u8> {
    let mod_bytes = encode_module(module);
    let cert_bytes = encode_certificate(cert);
    let mut out = Writer::default();
    out.bytes(SEM_MAGIC);
    out.u32(WIRE_VERSION);
    let hash_pos = out.out.len();
    out.bytes(&[0u8; 32]);
    let payload_start = out.out.len();
    out.byte_vec(&mod_bytes);
    out.vec(&source_map.functions, encode_fn_source_map);
    out.byte_vec(&cert_bytes);
    let fp = Fingerprint::of(&out.out[payload_start..]);
    out.out[hash_pos..hash_pos + 32].copy_from_slice(&fp.0);
    out.out
}

/// Decodes and integrity-checks a semantic candidate bundle.
pub fn decode_semantic_candidate(
    bytes: &[u8],
) -> Result<(Module, SourceMap, Certificate), WireError> {
    let mut r = Reader::new(bytes)?;
    r.expect_magic(SEM_MAGIC)?;
    r.expect_version()?;
    if r.data.len().saturating_sub(r.pos) < 32 {
        return Err(WireError::UnexpectedEof);
    }
    let mut expected = [0u8; 32];
    expected.copy_from_slice(&r.data[r.pos..r.pos + 32]);
    r.pos += 32;
    let payload_slice = &r.data[r.pos..];
    if Fingerprint::of(payload_slice).0 != expected {
        return Err(WireError::BadMagic);
    }
    let mod_bytes = r.blob_slice()?;
    let module = decode_module(mod_bytes)?;
    let functions = r.vec(decode_fn_source_map)?;
    let cert_bytes = r.blob_slice()?;
    let cert = decode_certificate(cert_bytes)?;
    r.finish()?;
    Ok((module, SourceMap { functions }, cert))
}

/// Encodes one untrusted candidate [`FunctionCertificate`] with SHA-256 envelope.
pub fn encode_function_certificate(cert: &FunctionCertificate) -> Vec<u8> {
    let mut payload = Writer::default();
    encode_fn_cert(&mut payload, cert);
    let fp = Fingerprint::of(&payload.out);
    let mut out = Writer::default();
    out.bytes(FN_CERT_MAGIC);
    out.u32(WIRE_VERSION);
    out.bytes(&fp.0);
    out.bytes(&payload.out);
    out.out
}

/// Decodes and integrity-checks one candidate [`FunctionCertificate`].
pub fn decode_function_certificate(bytes: &[u8]) -> Result<FunctionCertificate, WireError> {
    let mut r = Reader::new(bytes)?;
    r.expect_magic(FN_CERT_MAGIC)?;
    r.expect_version()?;
    if r.data.len().saturating_sub(r.pos) < 32 {
        return Err(WireError::UnexpectedEof);
    }
    let mut expected = [0u8; 32];
    expected.copy_from_slice(&r.data[r.pos..r.pos + 32]);
    r.pos += 32;
    if Fingerprint::of(&r.data[r.pos..]).0 != expected {
        return Err(WireError::BadMagic);
    }
    let cert = decode_fn_cert(&mut r)?;
    r.finish()?;
    Ok(cert)
}

fn encode_state_contract_clause(w: &mut Writer, c: &StateContractClause) {
    match *c {
        StateContractClause::RequiresState { param, states } => {
            w.u8(0);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::ProvidesRetired { param } => {
            w.u8(1);
            w.u32(param);
        }
        StateContractClause::ProvidesOnPending { param, states } => {
            w.u8(2);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::ProvidesOnReady { param, states } => {
            w.u8(3);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::ProvidesState { param, states } => {
            w.u8(4);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::ProvidesOnOk { param, states } => {
            w.u8(5);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::ProvidesOnErr { param, states } => {
            w.u8(6);
            w.u32(param);
            w.u64(states.0);
        }
        StateContractClause::RequiresApart { param_a, param_b } => {
            w.u8(7);
            w.u32(param_a);
            w.u32(param_b);
        }
        StateContractClause::InvalidationUpperBound => {
            w.u8(8);
        }
        StateContractClause::Invalidates { param, path } => {
            w.u8(9);
            w.u32(param);
            w.u8(path.len);
            for f in path.as_slice() {
                w.u32(f.0);
            }
        }
        StateContractClause::AllowsRollback { param } => {
            w.u8(10);
            w.u32(param);
        }
        StateContractClause::ReceiverFieldsBounded => {
            w.u8(11);
        }
        StateContractClause::ReceiverFieldAccess { field, write } => {
            w.u8(12);
            w.u32(field.0);
            w.bool(write);
        }
        StateContractClause::ExportedReceiverWhole => {
            w.u8(13);
        }
        StateContractClause::ScopeAccess(ref sc) => {
            w.u8(14);
            encode_scope_access_contract(w, sc.as_ref());
        }
        StateContractClause::SyncOnly => {
            w.u8(15);
        }
    }
}

/// Canonical SHA-256 fingerprint of a [`TyTable`].
pub fn ty_table_fingerprint(tys: &TyTable) -> Fingerprint {
    let mut w = Writer::default();
    let parts = tys.raw_parts();
    w.vec(parts.kinds, encode_ty_kind);
    w.vec(parts.args, encode_generic_args);
    w.vec(parts.adts, encode_adt_def);
    w.vec(parts.closures, encode_closure_def);
    w.vec(parts.dyns, encode_dyn_def);
    Fingerprint::of(&w.out)
}

/// Canonical SHA-256 fingerprint of one [`Function`] (signature + body).
pub fn function_fingerprint(func: &Function) -> Fingerprint {
    let mut w = Writer::default();
    encode_function(&mut w, func);
    Fingerprint::of(&w.out)
}

/// Canonical SHA-256 fingerprint of one [`ForeignDecl`].
pub fn foreign_decl_fingerprint(foreign: &ForeignDecl) -> Fingerprint {
    let mut w = Writer::default();
    encode_foreign_decl(&mut w, foreign);
    Fingerprint::of(&w.out)
}

/// Canonical SHA-256 fingerprint of one [`FnSig`].
pub fn fn_sig_fingerprint(sig: &FnSig) -> Fingerprint {
    let mut w = Writer::default();
    w.vec(&sig.params, |w, t| w.u32(t.0));
    w.u32(sig.result.0);
    w.u32(sig.type_params);
    w.u32(sig.region_params);
    match sig.role {
        FnRole::Normal => w.u8(0),
        FnRole::Drop(adt) => {
            w.u8(1);
            w.u32(adt.0);
        }
        FnRole::DynSlotImpl {
            dyn_id,
            concrete_ty,
            slot,
        } => {
            w.u8(2);
            w.u32(dyn_id.0);
            w.u32(concrete_ty.0);
            w.u32(slot);
        }
        FnRole::Abandon(adt) => {
            w.u8(3);
            w.u32(adt.0);
        }
        FnRole::LinearMethod(adt) => {
            w.u8(4);
            w.u32(adt.0);
        }
    }
    w.u8(match sig.resume_mode {
        ResumeMode::Local => 0,
        ResumeMode::Transfer => 1,
    });
    w.vec(&sig.state_contracts, encode_state_contract_clause);
    Fingerprint::of(&w.out)
}

/// Computes a canonical 32-byte cache key for solving `module.functions[fn_idx]`
/// given the precomputed `TyTable` fingerprint `ty_fp` and `return_summaries`.
/// Captures the function's own body/signature, `module.statics.len()`, and the
/// exact signatures and return summaries of every direct/foreign callee it invokes.
pub fn function_solve_cache_key(
    module: &Module,
    fn_idx: usize,
    ty_fp: &[u8; 32],
    return_summaries: &[super::inst::ReturnSummary],
) -> [u8; 32] {
    let func = &module.functions[fn_idx];
    let mut w = Writer::default();
    w.bytes(b"ZFNK");
    w.u32(WIRE_VERSION);
    encode_target_header(&mut w, &module.target);
    w.bytes(ty_fp);
    w.u32(module.statics.len() as u32);
    encode_function(&mut w, func);
    for block in &func.body.blocks {
        if let Terminator::Call { callee, .. } = &block.terminator {
            match callee {
                Callee::Direct(cid) => {
                    w.u8(1);
                    w.u32(cid.0);
                    if let Some(callee_fn) = module.functions.get(cid.index()) {
                        w.bytes(&fn_sig_fingerprint(&callee_fn.sig).0);
                    }
                    if let Some(rs) = return_summaries.get(cid.index()) {
                        w.opt(rs.closure.as_ref(), |w, c| w.u32(c.0));
                        w.opt(rs.forwarded_receiver.as_ref(), |w, &(cap, fid)| {
                            w.u32(cap);
                            w.u32(fid.0);
                        });
                        w.u64(rs.param_mask);
                        w.u64(rs.capture_mask);
                        w.vec(&rs.pool_capture_pairs, |w, &(a, b)| {
                            w.u32(a);
                            w.u32(b);
                        });
                        w.vec(&rs.ret_field_param_masks, |w, m| w.u64(*m));
                        w.u64(rs.mutating_params);
                        w.u64(rs.mutating_captures);
                        w.u64(rs.addr_store_params);
                        w.u64(rs.addr_store_captures);
                        w.opt(rs.receiver_fields.as_ref(), |w, fields| {
                            w.vec(fields, |w, f| {
                                w.u32(f.field.0);
                                w.bool(f.write);
                            });
                        });
                    }
                }
                Callee::Foreign(fid) => {
                    w.u8(2);
                    w.u32(fid.0);
                    if let Some(fdecl) = module.foreigns.get(fid.index()) {
                        w.bytes(&foreign_decl_fingerprint(fdecl).0);
                    }
                }
                Callee::Closure { .. } => {
                    // Closure bodies are referenced via ClosureId in return_summaries;
                    // hash all closure summaries compactly when a closure call is present.
                    w.u8(3);
                    for rs in return_summaries {
                        if let Some(cid) = rs.closure {
                            w.u32(cid.0);
                            w.opt(rs.forwarded_receiver.as_ref(), |w, &(cap, fid)| {
                                w.u32(cap);
                                w.u32(fid.0);
                            });
                            w.u64(rs.param_mask);
                            w.u64(rs.capture_mask);
                            w.vec(&rs.pool_capture_pairs, |w, &(a, b)| {
                                w.u32(a);
                                w.u32(b);
                            });
                            w.vec(&rs.ret_field_param_masks, |w, m| w.u64(*m));
                            w.u64(rs.mutating_params);
                            w.u64(rs.mutating_captures);
                            w.u64(rs.addr_store_params);
                            w.u64(rs.addr_store_captures);
                            w.opt(rs.receiver_fields.as_ref(), |w, fields| {
                                w.vec(fields, |w, f| {
                                    w.u32(f.field.0);
                                    w.bool(f.write);
                                });
                            });
                        }
                    }
                }
                Callee::Indirect(_) | Callee::DynSlot { .. } | Callee::Intrinsic(_) => {}
            }
        }
    }
    Fingerprint::of(&w.out).0
}
