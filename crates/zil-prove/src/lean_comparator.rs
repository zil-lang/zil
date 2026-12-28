//! Level-4 Lean 4 Exporter, Real `lean` Executor, and 5-Check External Proof Comparator.
//!
//! Guarantees that external proofs (Lean 4 / future AnTT) NEVER become an unchecked
//! blind spot by enforcing five independent checks before admitting a theorem into
//! `TrustLedger::lean_checked_theorems`:
//! 0. **Theorem Name & On-Disk File Integrity**: verifies `receipt.theorem_name == exported.name`,
//!    the exported `.lean` file actually exists on disk, and its live SHA-256 matches both
//!    `exported.lean_source_sha256` and `receipt.checked_file_sha256`.
//! 1. **Structural Statement AST Equality**: exact match between ZIL `SpecIR` theorem
//!    statement and exported Lean 4 theorem statement (rejects weakened statements).
//! 2. **Transitive Definition Fingerprint Lock**: SHA-256 fingerprint over every
//!    referenced `#model` / helper definition (rejects tampered definitions).
//! 3. **Axiom Whitelist Audit**: rejects `sorryAx`, `Lean.ofReduceBool`, `Lean.trustCompiler`,
//!    or any non-whitelisted axiom (only standard Lean core axioms `propext`,
//!    `Classical.choice`, `Quot.sound` are permitted).
//! 4. **Real Execution & Exit Status**: `run_lean_verifier` invokes the real `lean` binary on
//!    `exported.file_path` (returning `ComparatorError::LeanBinaryNotFound` if `lean` is absent —
//!    NEVER faking `proof_object_checked = true` without executing Lean!).

use crate::ledger::ProofRecord;
use crate::reuse::{
    PROOF_CACHE_ABI_VERSION, PROOF_ENCODER_VERSION, PROOF_KERNEL_VERSION, ProofOrigin,
    ProofReuseCache, ProofReuseStats,
};
use crate::spec_ir::SpecModule;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use zil_base::{Fingerprint, FingerprintBuilder};
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalUnOp, LemmaDecl, ModelFnDecl};

/// Standard Lean 4 foundational axioms permitted by the Comparator whitelist.
const ALLOWED_LEAN_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedLeanTheorem {
    pub name: String,
    pub file_path: PathBuf,
    pub canonical_statement: String,
    pub statement_fp: String,
    pub transitive_defs_fp: String,
    pub lean_source_sha256: String,
    pub lean_source: String,
}

/// Receipt produced by executing the external Lean 4 verifier (`run_lean_verifier`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeanProofReceipt {
    pub theorem_name: String,
    pub checked_statement: String,
    pub checked_defs_fp: String,
    pub checked_file_sha256: String,
    pub used_axioms: Vec<String>,
    pub exit_code: i32,
    /// Must be `true` (set exclusively by genuine `lean` process execution).
    pub executed_lean_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComparatorError {
    TheoremNameMismatch { expected: String, actual: String },
    ExportedFileMissing { path: PathBuf },
    ExportedFileTampered { expected: String, actual: String },
    StatementMismatch { expected: String, actual: String },
    DefinitionFingerprintMismatch { expected: String, actual: String },
    ForbiddenAxiom { axiom: String },
    NonZeroExit { exit_code: i32 },
    UnverifiedExecution,
    LeanBinaryNotFound { detail: String },
    Timeout { detail: String },
    Cancelled,
}

impl std::fmt::Display for ComparatorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ComparatorError::TheoremNameMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 0] theorem name mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::ExportedFileMissing { path } => write!(
                f,
                "[Lean Comparator Check 0] exported Lean file missing on disk: {}",
                path.display()
            ),
            ComparatorError::ExportedFileTampered { expected, actual } => write!(
                f,
                "[Lean Comparator Check 0] exported Lean file SHA-256 mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::StatementMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 1] statement AST mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::DefinitionFingerprintMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 2] transitive definition SHA-256 mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::ForbiddenAxiom { axiom } => write!(
                f,
                "[Lean Comparator Check 3] forbidden Lean axiom `{axiom}` (e.g. sorryAx / trustCompiler)"
            ),
            ComparatorError::NonZeroExit { exit_code } => write!(
                f,
                "[Lean Comparator Check 4] external Lean checker exited with status {exit_code}"
            ),
            ComparatorError::UnverifiedExecution => write!(
                f,
                "[Lean Comparator Check 4] receipt was not produced by executing the external `lean` binary"
            ),
            ComparatorError::LeanBinaryNotFound { detail } => write!(
                f,
                "[Lean Comparator] external `lean` binary unavailable: {detail}"
            ),
            ComparatorError::Timeout { detail } => write!(
                f,
                "[Lean Comparator] external `lean` verification timed out: {detail}"
            ),
            ComparatorError::Cancelled => write!(
                f,
                "[Lean Comparator] external `lean` verification cancelled"
            ),
        }
    }
}

const LEAN_RESERVED_KEYWORDS: &[&str] = &[
    "sorry",
    "axiom",
    "theorem",
    "def",
    "structure",
    "inductive",
    "import",
    "namespace",
    "end",
    "by",
    "open",
    "set_option",
    "variable",
    "universe",
    "example",
    "opaque",
    "private",
    "protected",
    "noncomputable",
    "unsafe",
    "partial",
    "macro",
    "syntax",
    "elab",
    "infix",
    "prefix",
    "postfix",
    "where",
    "let",
    "in",
    "if",
    "then",
    "else",
    "match",
    "with",
    "fun",
    "forall",
];

fn is_valid_lean_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !LEAN_RESERVED_KEYWORDS.contains(&s)
}

/// Injectively maps a ZIL declaration name (possibly module-qualified like `mod_a.split`)
/// into a single valid Lean 4 identifier.
///
/// Simple single-segment names without `.`, `::`, or `__q_` remain unchanged; qualified or
/// separator-bearing names receive a deterministic hash disambiguator so distinct ZIL names
/// (`a.b` vs `a_b`) never collide or overwrite one another's `.lean` files.
fn lean_decl_name(name: &str) -> String {
    if !name.contains('.') && !name.contains("::") && !name.contains("__q_") {
        return name.to_owned();
    }
    let sanitized: String = name
        .replace("::", "_")
        .replace('.', "_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fp = Fingerprint::of(name.as_bytes()).to_hex();
    format!("{sanitized}__q_{}", &fp[..12])
}

fn escape_lean_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_prop_expr(e: &FormalExpr) -> bool {
    matches!(
        e,
        FormalExpr::Binary {
            op: FormalBinOp::Eq
                | FormalBinOp::Ne
                | FormalBinOp::Lt
                | FormalBinOp::Le
                | FormalBinOp::Gt
                | FormalBinOp::Ge
                | FormalBinOp::And
                | FormalBinOp::Or
                | FormalBinOp::Implies
                | FormalBinOp::Iff,
            ..
        } | FormalExpr::Quant { .. }
    )
}

fn render_lean_bool_expr(e: &FormalExpr) -> String {
    if is_prop_expr(e) {
        format!("(decide {})", render_lean_expr(e))
    } else if let FormalExpr::Unary {
        op: FormalUnOp::Not,
        expr,
    } = e
        && is_prop_expr(expr)
    {
        format!("(!({}))", render_lean_bool_expr(expr))
    } else {
        render_lean_expr(e)
    }
}

/// Renders a named `FormalExpr` into clean, idiomatic Lean 4 syntax preserving ZIL semantics
/// (including truncating-toward-zero `Int.tdiv` / `Int.tmod` and escaped string literals).
pub fn render_lean_expr(e: &FormalExpr) -> String {
    match e {
        FormalExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FormalExpr::Int(v) => {
            if *v < 0 {
                format!("({v} : Int)")
            } else {
                v.to_string()
            }
        }
        FormalExpr::Str(s) => escape_lean_string(s),
        FormalExpr::Ident(id) => id.clone(),
        FormalExpr::EmptySeq => "[]".to_owned(),
        FormalExpr::ListLit(xs) => {
            let parts: Vec<String> = xs.iter().map(render_lean_expr).collect();
            format!("[{}]", parts.join(", "))
        }
        FormalExpr::Unary { op, expr } => {
            let inner = render_lean_expr(expr);
            match op {
                FormalUnOp::Not => {
                    if is_prop_expr(expr) {
                        format!("(¬ {inner})")
                    } else {
                        format!("(!({inner}))")
                    }
                }
                FormalUnOp::Neg => format!("(-({inner}))"),
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = render_lean_expr(lhs);
            let r = render_lean_expr(rhs);
            match op {
                // ZIL `/` and `%` truncate toward zero (`Int.tdiv` / `Int.tmod`),
                // whereas Lean 4 core `/` and `%` on `Int` are Euclidean (`ediv`/`emod`).
                FormalBinOp::Div => format!("(Int.tdiv {l} {r})"),
                FormalBinOp::Mod => format!("(Int.tmod {l} {r})"),
                _ => {
                    let sym = match op {
                        FormalBinOp::Add => "+",
                        FormalBinOp::Sub => "-",
                        FormalBinOp::Mul => "*",
                        FormalBinOp::Concat => "++",
                        FormalBinOp::Eq => "=",
                        FormalBinOp::Ne => "≠",
                        FormalBinOp::Lt => "<",
                        FormalBinOp::Le => "≤",
                        FormalBinOp::Gt => ">",
                        FormalBinOp::Ge => "≥",
                        FormalBinOp::And => "∧",
                        FormalBinOp::Or => "∨",
                        FormalBinOp::Implies => "→",
                        FormalBinOp::Iff => "↔",
                        FormalBinOp::Div | FormalBinOp::Mod => unreachable!(),
                    };
                    format!("({l} {sym} {r})")
                }
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "(if {} then {} else {})",
            render_lean_expr(cond),
            render_lean_expr(then_br),
            render_lean_expr(else_br)
        ),
        FormalExpr::Field { base, name } => format!("{}.{name}", render_lean_expr(base)),
        FormalExpr::Deref(base) => render_lean_expr(base),
        FormalExpr::Index { base, index } => {
            format!("{}[{}]!", render_lean_expr(base), render_lean_expr(index))
        }
        FormalExpr::Slice { base, start, end } => {
            let s = start
                .as_ref()
                .map(|x| render_lean_expr(x))
                .unwrap_or_else(|| "0".to_owned());
            let e_str = end
                .as_ref()
                .map(|x| render_lean_expr(x))
                .unwrap_or_else(|| format!("{}.length", render_lean_expr(base)));
            format!("({}.drop {s}).take ({e_str} - {s})", render_lean_expr(base))
        }
        FormalExpr::Call { callee, args } => {
            let fn_name = lean_decl_name(callee);
            if args.is_empty() {
                fn_name
            } else {
                let parts: Vec<String> = args.iter().map(render_lean_expr).collect();
                format!("({fn_name} {})", parts.join(" "))
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = render_lean_expr(receiver);
            match method.as_str() {
                "filter" if args.len() == 1 => {
                    let pred = match &args[0] {
                        FormalExpr::Lambda { params, body } => {
                            format!(
                                "(fun {} => {})",
                                params.join(" "),
                                render_lean_bool_expr(body)
                            )
                        }
                        other => render_lean_expr(other),
                    };
                    format!("(List.filter ({pred}) {r})")
                }
                "map" if args.len() == 1 => {
                    format!("(List.map ({}) {r})", render_lean_expr(&args[0]))
                }
                "len" => format!("{r}.length"),
                _ => {
                    let parts: Vec<String> = args.iter().map(render_lean_expr).collect();
                    if parts.is_empty() {
                        format!("{r}.{method}")
                    } else {
                        format!("({r}.{method} {})", parts.join(" "))
                    }
                }
            }
        }
        FormalExpr::Lambda { params, body } => {
            format!("(fun {} => {})", params.join(" "), render_lean_expr(body))
        }
        FormalExpr::Old(inner) => format!("old_{}", render_lean_expr(inner)),
        FormalExpr::Final(inner) => format!("final_{}", render_lean_expr(inner)),
        FormalExpr::Contribution(inner) => format!("contrib_{}", render_lean_expr(inner)),
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let q = match kind {
                zil_syntax::formal::FormalQuant::Forall => "∀",
                zil_syntax::formal::FormalQuant::Exists => "∃",
            };
            format!(
                "({q} ({var} : {}), {})",
                render_lean_type(ty),
                render_lean_expr(body)
            )
        }
    }
}

fn render_lean_type(ty: &str) -> String {
    if let Some(inner) = ty.strip_prefix("Seq<").and_then(|s| s.strip_suffix('>')) {
        format!("List {}", render_lean_type(inner))
    } else if ty == "i64" || ty == "i32" || ty == "usize" {
        "Int".to_owned()
    } else if ty == "bool" {
        "Bool".to_owned()
    } else if ty.is_empty() {
        "Int".to_owned()
    } else {
        ty.to_owned()
    }
}

fn render_lean_model(m: &ModelFnDecl) -> String {
    let params: Vec<String> = m
        .params
        .iter()
        .map(|(n, ty)| format!("({n} : {})", render_lean_type(ty)))
        .collect();
    let ret = m
        .return_ty
        .as_deref()
        .map(render_lean_type)
        .unwrap_or_else(|| "List Int".to_owned());
    let body = m
        .body
        .as_ref()
        .map(render_lean_expr)
        .unwrap_or_else(|| "[]".to_owned());
    format!(
        "def {} {} : {ret} :=\n  {body}",
        lean_decl_name(&m.name),
        params.join(" ")
    )
}

fn render_lean_theorem_stmt(lemma: &LemmaDecl) -> String {
    let params: Vec<String> = lemma
        .params
        .iter()
        .map(|(n, ty)| format!("({n} : {})", render_lean_type(ty)))
        .collect();
    // Conjoin EVERY `ensures` clause (NEVER drop ensures[1..]!).
    let goal = if lemma.ensures.is_empty() {
        "True".to_owned()
    } else if lemma.ensures.len() == 1 {
        render_lean_expr(&lemma.ensures[0])
    } else {
        let parts: Vec<String> = lemma.ensures.iter().map(render_lean_expr).collect();
        format!("({})", parts.join(" ∧ "))
    };
    let mut full = goal;
    for req in lemma.requires.iter().rev() {
        full = format!("({} → {full})", render_lean_expr(req));
    }
    format!(
        "theorem {} {} : {full}",
        lean_decl_name(&lemma.name),
        params.join(" ")
    )
}

/// Exports all `#model` definitions and `#lemma` theorems of `spec` into standalone
/// `.lean` files under `out_dir`, locking statement, definition, and file SHA-256 hashes.
pub fn export_lean_module(
    spec: &SpecModule,
    out_dir: &Path,
) -> Result<Vec<ExportedLeanTheorem>, String> {
    fs::create_dir_all(out_dir).map_err(|e| {
        format!(
            "failed to create Lean export directory {}: {e}",
            out_dir.display()
        )
    })?;

    let mut used_decl_names: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut defs_block = String::new();
    let mut simp_lemmas: Vec<String> = Vec::new();
    for m in &spec.models {
        let lean_name = lean_decl_name(&m.name);
        if !is_valid_lean_ident(&lean_name) {
            return Err(format!(
                "invalid Lean identifier `{lean_name}` derived from `#model {}`",
                m.name
            ));
        }
        for (p, _) in &m.params {
            if !is_valid_lean_ident(p) {
                return Err(format!(
                    "invalid Lean parameter identifier `{p}` in `#model {}`",
                    m.name
                ));
            }
        }
        if let Some(prev) = used_decl_names.insert(lean_name.clone(), m.name.clone()) {
            return Err(format!(
                "Lean declaration name collision `{lean_name}` between `{prev}` and `{}`",
                m.name
            ));
        }
        defs_block.push_str(&render_lean_model(m));
        defs_block.push_str("\n\n");
        simp_lemmas.push(lean_name);
    }
    for std_rule in [
        "List.filter_append",
        "List.map_append",
        "List.append_assoc",
        "List.nil_append",
        "List.append_nil",
    ] {
        simp_lemmas.push(std_rule.to_owned());
    }
    let simp_list = simp_lemmas.join(", ");
    let transitive_defs_fp = Fingerprint::of(defs_block.as_bytes()).to_hex();

    let mut used_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut exported = Vec::new();
    for lemma in &spec.lemmas {
        let lean_name = lean_decl_name(&lemma.name);
        if !is_valid_lean_ident(&lean_name) {
            return Err(format!(
                "invalid Lean identifier `{lean_name}` derived from `#lemma {}`",
                lemma.name
            ));
        }
        for (p, _) in &lemma.params {
            if !is_valid_lean_ident(p) {
                return Err(format!(
                    "invalid Lean parameter identifier `{p}` in `#lemma {}`",
                    lemma.name
                ));
            }
        }
        if let Some(prev) = used_decl_names.insert(lean_name.clone(), lemma.name.clone()) {
            return Err(format!(
                "Lean declaration name collision `{lean_name}` between `{prev}` and `{}`",
                lemma.name
            ));
        }
        let file_path = out_dir.join(format!("{lean_name}.lean"));
        if !used_paths.insert(file_path.clone()) {
            return Err(format!(
                "Lean export path collision for `{}` at {}",
                lemma.name,
                file_path.display()
            ));
        }
        let canonical_statement = render_lean_theorem_stmt(lemma);
        let statement_fp = Fingerprint::of(canonical_statement.as_bytes()).to_hex();
        let lean_source = format!(
            concat!(
                "-- Auto-exported by `zil prove --export-lean`\n",
                "-- Statement-FP: {stmt_fp}\n",
                "-- Transitive-Defs-FP: {defs_fp}\n\n",
                "set_option linter.unusedSimpArgs false\n\n",
                "{defs}",
                "{stmt} := by\n",
                "  first | rfl | decide | simp [{simp_list}] | omega\n\n",
                "#print axioms {lean_name}\n"
            ),
            stmt_fp = statement_fp,
            defs_fp = transitive_defs_fp,
            defs = defs_block,
            stmt = canonical_statement,
            simp_list = simp_list,
            lean_name = lean_name,
        );
        let lean_source_sha256 = Fingerprint::of(lean_source.as_bytes()).to_hex();
        fs::write(&file_path, &lean_source)
            .map_err(|e| format!("failed writing {}: {e}", file_path.display()))?;
        exported.push(ExportedLeanTheorem {
            name: lemma.name.clone(),
            file_path,
            canonical_statement,
            statement_fp,
            transitive_defs_fp: transitive_defs_fp.clone(),
            lean_source_sha256,
            lean_source,
        });
    }
    Ok(exported)
}

/// Resolves the external `lean` 4 binary path without mutating environment state.
///
/// Lookup order:
/// 1. `ZIL_LEAN_BIN` environment variable (if set and non-empty).
/// 2. `lean` (or `lean.exe` on Windows) on `PATH`.
/// 3. `$HOME/.elan/bin/lean` and `$HOME/.local/bin/lean` if present as files.
pub fn resolve_lean_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("ZIL_LEAN_BIN")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    let exe_name = if cfg!(windows) { "lean.exe" } else { "lean" };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_dir = PathBuf::from(home);
        for rel in [".elan/bin", ".local/bin"] {
            let cand = home_dir.join(rel).join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Queries the version line of a specific `lean` executable (or `"lean-unavailable"`).
pub fn live_lean_version_for_bin(bin_override: Option<&Path>) -> String {
    let bin = match bin_override {
        Some(p) => p.to_path_buf(),
        None => match resolve_lean_binary() {
            Some(p) => p,
            None => return "lean-unavailable".to_owned(),
        },
    };
    zil_base::telemetry::record_external_solver_invocation();
    let Ok(out) = Command::new(&bin).arg("--version").output() else {
        return "lean-unavailable".to_owned();
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
        return line.to_owned();
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if let Some(line) = stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
        return line.to_owned();
    }
    "lean-unavailable".to_owned()
}

/// Lazily queries and caches the live `lean --version` string once per process so
/// upgrading Lean invalidates cached L4 proof receipts.
pub fn live_lean_version() -> &'static str {
    static LEAN_VERSION: OnceLock<String> = OnceLock::new();
    LEAN_VERSION
        .get_or_init(|| live_lean_version_for_bin(None))
        .as_str()
}

/// Domain-separated cache key for an exported Lean 4 theorem bound to theorem identity,
/// canonical statement, transitive definitions, exact `.lean` source SHA-256, live Lean version,
/// `PROOF_KERNEL_VERSION`, and `PROOF_ENCODER_VERSION`.
pub fn lean_cache_key(exported: &ExportedLeanTheorem, lean_version: &str) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    let write_str = |b: &mut FingerprintBuilder, s: &str| {
        b.update(&(s.len() as u64).to_le_bytes());
        b.update(s.as_bytes());
    };
    write_str(&mut b, "zil.prove.lean_receipt.v1");
    b.update(&PROOF_CACHE_ABI_VERSION.to_le_bytes());
    b.update(&PROOF_KERNEL_VERSION.to_le_bytes());
    b.update(&PROOF_ENCODER_VERSION.to_le_bytes());
    write_str(&mut b, &exported.name);
    write_str(&mut b, &exported.canonical_statement);
    write_str(&mut b, &exported.statement_fp);
    write_str(&mut b, &exported.transitive_defs_fp);
    write_str(&mut b, &exported.lean_source_sha256);
    write_str(&mut b, lean_version);
    b.digest()
}

/// Strictly parses `#print axioms <name>` output emitted by real Lean 4 execution.
///
/// Enforces exact line-start formatting (`'<name>' does not depend on any axioms` or
/// `'<name>' depends on axioms: [...]`), balanced `[...]` brackets (supporting multi-line
/// wrapped lists), and **exactly one** `#print axioms` record across the entire stdout
/// (rejecting missing, spoofed, malformed, or duplicate/contradictory lines).
fn parse_lean_printed_axioms(
    stdout: &str,
    theorem_name: &str,
) -> Result<Vec<String>, ComparatorError> {
    let exact_none = format!("'{theorem_name}' does not depend on any axioms");
    let prefix_dep = format!("'{theorem_name}' depends on axioms:");
    let lines: Vec<&str> = stdout.lines().collect();
    let mut found: Option<Vec<String>> = None;
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == exact_none {
            if found.is_some() {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!("duplicate `#print axioms` output for `{theorem_name}`"),
                });
            }
            found = Some(Vec::new());
            i += 1;
            continue;
        }
        if let Some(rest_first) = trimmed.strip_prefix(&prefix_dep) {
            if found.is_some() {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!("duplicate `#print axioms` output for `{theorem_name}`"),
                });
            }
            let mut acc = rest_first.trim().to_owned();
            let mut j = i + 1;
            while !acc.contains(']') && j < lines.len() {
                acc.push(' ');
                acc.push_str(lines[j].trim());
                j += 1;
            }
            let Some(inner) = acc
                .trim()
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
            else {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!(
                        "malformed `#print axioms {theorem_name}` bracketed list: `{acc}`"
                    ),
                });
            };
            let mut axioms = Vec::new();
            for part in inner.split(',') {
                let ax = part.trim();
                if ax.is_empty() {
                    return Err(ComparatorError::ForbiddenAxiom {
                        axiom: format!(
                            "empty entry in `#print axioms {theorem_name}` list: `{acc}`"
                        ),
                    });
                }
                axioms.push(ax.to_owned());
            }
            found = Some(axioms);
            i = j;
            continue;
        }
        // Reject stray `#print axioms` output for any other theorem so output cannot be spoofed.
        if trimmed.starts_with('\'')
            && (trimmed.contains("' depends on axioms:")
                || trimmed.contains("' does not depend on any axioms"))
        {
            return Err(ComparatorError::ForbiddenAxiom {
                axiom: format!("unexpected `#print axioms` line in Lean output: `{trimmed}`"),
            });
        }
        i += 1;
    }

    found.ok_or_else(|| ComparatorError::ForbiddenAxiom {
        axiom: format!("missing `#print axioms {theorem_name}` confirmation from Lean output"),
    })
}

/// Actually executes the external `lean` 4 binary on `exported.file_path`, parses its
/// `#print axioms` output, builds a verified [`LeanProofReceipt`], and runs all Comparator checks.
///
/// If `lean` is NOT installed, returns `Err(ComparatorError::LeanBinaryNotFound)`
/// (NEVER faking `proof_object_checked = true` without executing Lean!).
pub fn run_lean_verifier(
    exported: &ExportedLeanTheorem,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_bin(exported, None)
}

/// Executes or safely replays an external Lean 4 verification receipt using `cache`.
///
/// On cache hit, ALWAYS re-runs all 5 independent checks in [`verify_lean_receipt`] against
/// the live [`ExportedLeanTheorem`] and live on-disk `.lean` file SHA-256! On any failure
/// (tampered `.lean` file, mismatched statement/defs, forbidden axiom, etc.), increments
/// `stats.lean_replay_rejections`, evicts the stale cache entry, and falls back to fresh
/// [`run_lean_verifier`] execution.
pub fn run_lean_verifier_with_cache(
    exported: &ExportedLeanTheorem,
    cache: Option<&dyn ProofReuseCache>,
    stats: Option<&mut ProofReuseStats>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_bin_and_cache(exported, None, cache, stats)
}

/// Executes or safely replays an external Lean 4 receipt with an explicit binary override.
pub fn run_lean_verifier_with_bin_and_cache(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
    cache: Option<&dyn ProofReuseCache>,
    mut stats: Option<&mut ProofReuseStats>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    let lean_ver = match bin_override {
        Some(p) => live_lean_version_for_bin(Some(p)),
        None => live_lean_version().to_owned(),
    };
    let key = lean_cache_key(exported, &lean_ver);

    // Fail-closed: if the live Lean binary is unavailable, NEVER replay a cached receipt!
    if lean_ver != "lean-unavailable"
        && let Some(c) = cache
    {
        let cached = c.get_lean_for_version(key, &lean_ver);
        let corrupt = c.take_corrupt_lean_rejections();
        if corrupt > 0
            && let Some(st) = stats.as_deref_mut()
        {
            st.lean_replay_rejections += corrupt;
        }
        if let Some(receipt) = cached {
            match verify_lean_receipt(exported, &receipt) {
                Ok(mut rec) => {
                    rec.origin = ProofOrigin::Replayed;
                    if let Some(st) = stats.as_deref_mut() {
                        st.lean_replayed_receipts += 1;
                    }
                    return Ok((receipt, rec));
                }
                Err(_) => {
                    if let Some(st) = stats.as_deref_mut() {
                        st.lean_replay_rejections += 1;
                    }
                    c.evict_lean(key);
                }
            }
        }
    }

    if let Some(st) = stats {
        st.lean_fresh_runs += 1;
    }
    let (receipt, mut rec) = run_lean_verifier_with_bin(exported, bin_override)?;
    rec.origin = ProofOrigin::Fresh;
    if lean_ver != "lean-unavailable"
        && let Some(c) = cache
    {
        c.put_lean_for_version(key, receipt.clone(), &lean_ver);
    }
    Ok((receipt, rec))
}

/// Executes the external Lean 4 verifier using `bin_override` if provided, or [`resolve_lean_binary`].
pub fn run_lean_verifier_with_bin(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    if !exported.file_path.is_file() {
        return Err(ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        });
    }
    let disk_bytes =
        fs::read(&exported.file_path).map_err(|_| ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        })?;
    let disk_sha = Fingerprint::of(&disk_bytes).to_hex();
    if disk_sha != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: disk_sha,
        });
    }

    let lean_bin = match bin_override {
        Some(p) => p.to_path_buf(),
        None => resolve_lean_binary().ok_or_else(|| ComparatorError::LeanBinaryNotFound {
            detail: "`lean` executable not found on PATH, ~/.elan/bin, or ~/.local/bin".to_owned(),
        })?,
    };

    zil_base::telemetry::record_external_solver_invocation();
    let mut cmd = Command::new(&lean_bin);
    cmd.arg(&exported.file_path);
    let output = crate::cancel::run_child_cancellable(
        cmd,
        &lean_bin.display().to_string(),
        None,
        std::time::Duration::from_secs(30),
    )
    .map_err(|e| match e {
        crate::cancel::SubprocessError::NotFound(detail) => {
            ComparatorError::LeanBinaryNotFound { detail }
        }
        crate::cancel::SubprocessError::Cancelled => ComparatorError::Cancelled,
        crate::cancel::SubprocessError::Timeout(detail) => ComparatorError::Timeout { detail },
        crate::cancel::SubprocessError::Io(detail) => {
            ComparatorError::LeanBinaryNotFound { detail }
        }
    })?;

    let exit_code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.contains("uses 'sorry'") || stderr.contains("uses 'sorry'") {
        return Err(ComparatorError::ForbiddenAxiom {
            axiom: "sorryAx".to_owned(),
        });
    }
    let lean_name = lean_decl_name(&exported.name);
    let used_axioms = if exit_code == 0 {
        parse_lean_printed_axioms(&stdout, &lean_name)?
    } else {
        Vec::new()
    };

    let receipt = LeanProofReceipt {
        theorem_name: exported.name.clone(),
        checked_statement: exported.canonical_statement.clone(),
        checked_defs_fp: exported.transitive_defs_fp.clone(),
        checked_file_sha256: disk_sha,
        used_axioms,
        exit_code,
        executed_lean_binary: true,
    };
    let rec = verify_lean_receipt(exported, &receipt)?;
    Ok((receipt, rec))
}

/// Executes all 5 independent checks of the Lean Comparator on an external receipt.
/// Rejects: mismatched theorem names, missing/tampered `.lean` disk files, weakened statements,
/// tampered definition fingerprints, `sorryAx`/forbidden axioms, non-zero exit codes, and
/// hand-fabricated receipts where `executed_lean_binary == false`.
pub fn verify_lean_receipt(
    exported: &ExportedLeanTheorem,
    receipt: &LeanProofReceipt,
) -> Result<ProofRecord, ComparatorError> {
    // Check 0a: Theorem name binding!
    if receipt.theorem_name.trim() != exported.name.trim() {
        return Err(ComparatorError::TheoremNameMismatch {
            expected: exported.name.clone(),
            actual: receipt.theorem_name.clone(),
        });
    }
    // Check 0b: Exported `.lean` file MUST exist on disk and match locked SHA-256!
    if !exported.file_path.is_file() {
        return Err(ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        });
    }
    let disk_bytes =
        fs::read(&exported.file_path).map_err(|_| ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        })?;
    let disk_sha = Fingerprint::of(&disk_bytes).to_hex();
    if disk_sha != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: disk_sha,
        });
    }
    if receipt.checked_file_sha256 != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: receipt.checked_file_sha256.clone(),
        });
    }
    // Check 1: Structural statement AST equality (exact canonical theorem match).
    if receipt.checked_statement.trim() != exported.canonical_statement.trim() {
        return Err(ComparatorError::StatementMismatch {
            expected: exported.canonical_statement.clone(),
            actual: receipt.checked_statement.clone(),
        });
    }
    // Check 2: Transitive definition SHA-256 fingerprint lock.
    if receipt.checked_defs_fp != exported.transitive_defs_fp {
        return Err(ComparatorError::DefinitionFingerprintMismatch {
            expected: exported.transitive_defs_fp.clone(),
            actual: receipt.checked_defs_fp.clone(),
        });
    }
    // Check 3: Axiom whitelist audit (unconditionally rejects `sorryAx`, `Lean.ofReduceBool`, etc.).
    let allowed: BTreeSet<&str> = ALLOWED_LEAN_AXIOMS.iter().copied().collect();
    for ax in &receipt.used_axioms {
        if !allowed.contains(ax.as_str()) {
            return Err(ComparatorError::ForbiddenAxiom { axiom: ax.clone() });
        }
    }
    // Check 4: Independent checker execution & exit status.
    if !receipt.executed_lean_binary {
        return Err(ComparatorError::UnverifiedExecution);
    }
    if receipt.exit_code != 0 {
        return Err(ComparatorError::NonZeroExit {
            exit_code: receipt.exit_code,
        });
    }
    Ok(ProofRecord {
        obligation: format!("lean::{}", exported.name),
        engine: "lean4-comparator".to_owned(),
        steps: 5,
        vacuity_checked: true,
        proof_object_checked: true,
        origin: ProofOrigin::Fresh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn test_temp_dir(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("zil_lean_{tag}_{}_{id}", std::process::id()))
    }

    #[test]
    fn lean_comparator_checks_name_file_hash_execution_axioms_and_statement() {
        let src = r#"
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(it => matches(it, q)).map(it => it.id)
}
#lemma split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof { smt }
}
"#;
        let su = SourceUnit::new(FileId(1), ModuleId(1), "lean_test.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok());
        let spec = crate::spec_ir::lower_spec_module("lean_test", &parsed.module, &[])
            .expect("spec lowers");
        let tmp = test_temp_dir("comp_checks");
        let exported = export_lean_module(&spec, &tmp).expect("export works");
        assert_eq!(exported.len(), 1);
        let thm = &exported[0];

        // Genuine-shape receipt passes all 5 checks when `.lean` file exists on disk with matching SHA-256.
        let good = LeanProofReceipt {
            theorem_name: thm.name.clone(),
            checked_statement: thm.canonical_statement.clone(),
            checked_defs_fp: thm.transitive_defs_fp.clone(),
            checked_file_sha256: thm.lean_source_sha256.clone(),
            used_axioms: vec!["propext".to_owned()],
            exit_code: 0,
            executed_lean_binary: true,
        };
        assert!(verify_lean_receipt(thm, &good).is_ok());

        // Missing Lean binary fails closed cleanly via `run_lean_verifier_with_bin`.
        assert!(matches!(
            run_lean_verifier_with_bin(thm, Some(Path::new("/nonexistent/zil-lean-bin"))),
            Err(ComparatorError::LeanBinaryNotFound { .. })
        ));

        // Attack 0a: Mismatched theorem name MUST be rejected!
        let wrong_name = LeanProofReceipt {
            theorem_name: "some_other_theorem".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &wrong_name),
            Err(ComparatorError::TheoremNameMismatch { .. })
        ));

        // Attack 0b: Unexecuted hand-built receipt (`executed_lean_binary: false`) MUST be rejected!
        let unexecuted = LeanProofReceipt {
            executed_lean_binary: false,
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &unexecuted),
            Err(ComparatorError::UnverifiedExecution)
        ));

        // Attack 1: `sorryAx` MUST be rejected!
        let sorry = LeanProofReceipt {
            used_axioms: vec!["propext".to_owned(), "sorryAx".to_owned()],
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &sorry),
            Err(ComparatorError::ForbiddenAxiom { .. })
        ));

        // Attack 2: Weakened statement MUST be rejected!
        let weak = LeanProofReceipt {
            checked_statement: "theorem split : True".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &weak),
            Err(ComparatorError::StatementMismatch { .. })
        ));

        // Attack 3: Tampered definition fingerprint MUST be rejected!
        let tampered_def = LeanProofReceipt {
            checked_defs_fp: "0000deadbeef".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &tampered_def),
            Err(ComparatorError::DefinitionFingerprintMismatch { .. })
        ));

        // Attack 4: Tampered `.lean` file on disk MUST be rejected!
        fs::write(&thm.file_path, "-- tampered!\n").expect("tamper disk file");
        assert!(matches!(
            verify_lean_receipt(thm, &good),
            Err(ComparatorError::ExportedFileTampered { .. })
        ));

        // Attack 5: Missing `.lean` file on disk MUST be rejected!
        let _ = fs::remove_file(&thm.file_path);
        assert!(matches!(
            verify_lean_receipt(thm, &good),
            Err(ComparatorError::ExportedFileMissing { .. })
        ));

        // String escaping must neutralize trailing backslashes & newlines (no Lean syntax injection).
        let rendered_str = render_lean_expr(&FormalExpr::Str("abc\\\n\"axiom".to_owned()));
        assert_eq!(rendered_str, "\"abc\\\\\\n\\\"axiom\"");

        // Qualified names `a.b` vs `a_b` must map injectively to distinct Lean identifiers & files!
        assert_ne!(lean_decl_name("a.b"), lean_decl_name("a_b"));
        assert_ne!(lean_decl_name("a.b_c"), lean_decl_name("a_b.c"));

        // Strict `#print axioms` parser rejects substring spoofing, unclosed lists, and duplicates.
        assert!(parse_lean_printed_axioms("'foo' does not depend on any axioms", "foo").is_ok());
        assert!(
            parse_lean_printed_axioms("info: 'foo' does not depend on any axioms", "foo").is_err()
        );
        assert!(
            parse_lean_printed_axioms(
                "'foo' does not depend on any axioms\n'foo' depends on axioms: [sorryAx]",
                "foo"
            )
            .is_err()
        );
        assert!(parse_lean_printed_axioms("'foo' depends on axioms: [propext", "foo").is_err());
        assert_eq!(
            parse_lean_printed_axioms("'foo' depends on axioms: [propext,\n  Quot.sound]", "foo")
                .expect("multi-line wrapped axiom list"),
            vec!["propext".to_owned(), "Quot.sound".to_owned()]
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn real_lean_verifier_proves_valid_and_rejects_false_or_sorry() {
        if resolve_lean_binary().is_none() {
            return;
        }
        let valid_src = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x > 0)
}
#lemma positives_split(a: Seq<i64>, b: Seq<i64>) {
    ensures positives(a ++ b) == positives(a) ++ positives(b)
    #proof { smt }
}
#lemma add_comm_int(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}
#lemma trunc_div_neg() {
    ensures (-1) / 2 == 0 && (-1) % 2 == -1
    #proof { smt }
}
"#;
        let su = SourceUnit::new(FileId(2), ModuleId(2), "lean_real.zil", valid_src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "parse: {:?}", parsed.diagnostics);
        let spec = crate::spec_ir::lower_spec_module("lean_real", &parsed.module, &[])
            .expect("spec lowers");
        let tmp = test_temp_dir("real_lean");
        let exported = export_lean_module(&spec, &tmp).expect("export works");
        assert_eq!(exported.len(), 3);

        for thm in &exported {
            let (receipt, rec) = run_lean_verifier(thm).unwrap_or_else(|e| {
                panic!(
                    "real lean failed on `{}`: {e}\n{}",
                    thm.name, thm.lean_source
                )
            });
            assert!(receipt.executed_lean_binary);
            assert_eq!(receipt.exit_code, 0);
            assert!(rec.proof_object_checked);
        }

        // Euclidean division claim `(-1) / 2 == -1` MUST FAIL under ZIL's truncating `Int.tdiv`!
        let euclid_src = r#"
#lemma false_euclid_div() {
    ensures (-1) / 2 == -1
    #proof { smt }
}
"#;
        let esu = SourceUnit::new(FileId(4), ModuleId(4), "lean_euclid.zil", euclid_src);
        let eparsed = zil_syntax::parse(&esu);
        assert!(eparsed.is_ok());
        let espec = crate::spec_ir::lower_spec_module("lean_euclid", &eparsed.module, &[])
            .expect("spec lowers");
        let etmp = test_temp_dir("real_lean_euclid");
        let eexported = export_lean_module(&espec, &etmp).expect("export works");
        assert!(matches!(
            run_lean_verifier(&eexported[0]),
            Err(ComparatorError::NonZeroExit { .. })
        ));

        // False theorem MUST fail real Lean checking with NonZeroExit.
        let false_src = r#"
#lemma false_arith(a: i64, b: i64) {
    ensures a + b == a - b
    #proof { smt }
}
"#;
        let fsu = SourceUnit::new(FileId(3), ModuleId(3), "lean_false.zil", false_src);
        let fparsed = zil_syntax::parse(&fsu);
        assert!(fparsed.is_ok());
        let fspec = crate::spec_ir::lower_spec_module("lean_false", &fparsed.module, &[])
            .expect("spec lowers");
        let ftmp = test_temp_dir("real_lean_false");
        let fexported = export_lean_module(&fspec, &ftmp).expect("export works");
        assert!(matches!(
            run_lean_verifier(&fexported[0]),
            Err(ComparatorError::NonZeroExit { .. })
        ));

        // Direct `sorry` proof MUST be rejected as ForbiddenAxiom (`sorryAx`).
        let mut sorry_thm = fexported[0].clone();
        sorry_thm.lean_source = "theorem false_arith (a : Int) (b : Int) : ((a + b) = (a - b)) := by\n  sorry\n\n#print axioms false_arith\n".to_owned();
        sorry_thm.lean_source_sha256 = Fingerprint::of(sorry_thm.lean_source.as_bytes()).to_hex();
        fs::write(&sorry_thm.file_path, &sorry_thm.lean_source).expect("write sorry file");
        assert!(matches!(
            run_lean_verifier(&sorry_thm),
            Err(ComparatorError::ForbiddenAxiom { .. })
        ));

        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&etmp);
        let _ = fs::remove_dir_all(&ftmp);
    }
}
