//! Tests for ZIL-0.10 Section 7.4 formal verification interface anchors:
//! - `#spec` / `pub #spec` / `#spec assume` / `#proof` parsing, roundtrip, and zero-runtime-ABI compilation
//! - Public contract & modifiable-range summary + incremental cache invalidation vs private `#proof` invariance
//! - `trust` is never auto-axiomatized; strict verification reports missing/unknown/timeout/unavailable/trust explicitly as unverified
//! - Named external assumptions listed separately from verified outcomes

use std::path::PathBuf;
use std::process::Command;

use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_typeck::{
    ExternalAssumptionKind, FormalModuleInterface, FormalProofBackend, FormalProofEntry,
    FormalSpecEntry, FormalVerifyMode, ProofStatus, TrustObligation, UnavailableProofBackend,
    UnverifiedReason, extract_effective_signature, extract_formal_interface,
    module_export_signature_fp, verify_formal_interface,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-formal-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

#[test]
fn formal_spec_proof_interface_abi_invariance_and_strict_unverified_reporting() {
    let src_v1 = r#"
trust extern "C" fn abs(x: i32) -> i32;

pub #spec inc_post { ensures result == x + 1 }
#spec assume c_abs_total { forall x: i32, x != i32.MIN => abs(x) >= 0 }
#spec missing_proof_prop { forall n: i32, n + 0 == n }

#proof inc_post {
    by omega;
}

pub fn inc(x: i32) -> i32 with sync => x + 1;

pub fn bump(v: i32~) with sync {
    v += 1;
}

pub fn read_raw(p: i32^&) -> i32 with trust {
    trust { p.* }
}

fn main() -> i32 {
    var x = 40;
    bump(x~);
    let r = x.^&;
    let y = trust { read_raw(r) };
    inc(y) + abs(-3) // 42 + 3 = 45
}
"#;

    // v2 modifies ONLY the private `#proof` body: public formal interface fingerprint,
    // effective module signature fingerprint, and incremental export signature MUST stay identical.
    let src_v2_private_proof_edit = src_v1.replace("by omega;", "by simp; linarith;");

    // v3 modifies `pub #spec inc_post`: MUST invalidate both formal interface & incremental export fingerprint.
    let src_v3_public_spec_edit = src_v1.replace("ensures result == x + 1", "ensures result > x");

    // 1. Roundtrip parse & print
    let u1 = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", src_v1);
    let p1 = zil_syntax::parse(&u1);
    assert!(p1.is_ok(), "{:?}", p1.diagnostics);
    let printed = zil_syntax::print::print_module(&p1.module);
    let u1_rt = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", printed.clone());
    let p1_rt = zil_syntax::parse(&u1_rt);
    assert!(
        p1_rt.is_ok(),
        "roundtrip failed:\n{printed}\n{:?}",
        p1_rt.diagnostics
    );

    // 2. `pub #proof` is rejected
    let bad_pub_proof = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "bad.zil",
        "pub #proof p { by trivial; } fn main() -> i32 { 0 }",
    );
    let bad_res = zil_syntax::parse(&bad_pub_proof);
    assert!(
        bad_res
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PARSE-META-MODIFIER"),
        "expected E-PARSE-META-MODIFIER for `pub #proof`, got: {:?}",
        bad_res.diagnostics
    );

    // 3. Extract formal interface + effective signatures + incremental export fingerprints
    let u2 = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "formal.zil",
        src_v2_private_proof_edit.clone(),
    );
    let p2 = zil_syntax::parse(&u2);
    assert!(p2.is_ok());

    let u3 = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "formal.zil",
        src_v3_public_spec_edit.clone(),
    );
    let p3 = zil_syntax::parse(&u3);
    assert!(p3.is_ok());

    let eff1 = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p1.module,
            resolved_imports: None,
        }],
        0,
        src_v1,
    )
    .expect("eff1");
    let eff2 = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p2.module,
            resolved_imports: None,
        }],
        0,
        &src_v2_private_proof_edit,
    )
    .expect("eff2");
    let eff3 = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p3.module,
            resolved_imports: None,
        }],
        0,
        &src_v3_public_spec_edit,
    )
    .expect("eff3");

    let iface1 = extract_formal_interface("formal", &p1.module, src_v1, &eff1);
    let iface2 = extract_formal_interface("formal", &p2.module, &src_v2_private_proof_edit, &eff2);
    let iface3 = extract_formal_interface("formal", &p3.module, &src_v3_public_spec_edit, &eff3);

    // Private proof edit preserves runtime ABI, effective sig, formal interface fp, and export fp
    assert_eq!(eff1.fingerprint(), eff2.fingerprint());
    assert_eq!(
        iface1.public_interface_fingerprint(),
        iface2.public_interface_fingerprint()
    );
    assert_eq!(
        module_export_signature_fp("mod_a", &p1.module, src_v1),
        module_export_signature_fp("mod_a", &p2.module, &src_v2_private_proof_edit)
    );

    // Public `#spec` edit invalidates formal interface fp and incremental export fp
    assert_ne!(
        iface1.public_interface_fingerprint(),
        iface3.public_interface_fingerprint()
    );
    assert_ne!(
        module_export_signature_fp("mod_a", &p1.module, src_v1),
        module_export_signature_fp("mod_a", &p3.module, &src_v3_public_spec_edit)
    );

    // Modifiable ranges extracted on `bump(v: i32~)`
    let bump_sum = iface1
        .public_functions
        .get("bump")
        .expect("bump public summary");
    assert!(
        bump_sum
            .modifiable_ranges
            .iter()
            .any(|m| m.target == "param:v"),
        "expected param:v modifiable range, got: {:?}",
        bump_sum.modifiable_ranges
    );

    // Named external assumptions listed separately (`#spec assume` + `trust extern`)
    assert_eq!(iface1.named_external_assumptions.len(), 2);
    assert!(
        iface1
            .named_external_assumptions
            .iter()
            .any(|a| a.name == "c_abs_total" && a.kind == ExternalAssumptionKind::SpecAssume)
    );
    assert!(
        iface1
            .named_external_assumptions
            .iter()
            .any(|a| a.name == "abs" && a.kind == ExternalAssumptionKind::TrustExtern)
    );

    // Strict mode with UnavailableProofBackend: NEVER marks anything Verified!
    let report =
        verify_formal_interface(&iface1, FormalVerifyMode::Strict, &UnavailableProofBackend);
    assert!(!report.all_verified());
    assert!(report.outcomes.iter().any(|o| {
        o.name == "inc_post"
            && o.status == ProofStatus::Unverified(UnverifiedReason::BackendUnavailable)
    }));
    assert!(report.outcomes.iter().any(|o| {
        o.name == "missing_proof_prop"
            && o.status == ProofStatus::Unverified(UnverifiedReason::MissingProof)
    }));
    // Both `with trust` decl (`read_raw`) and `trust { ... }` blocks are flagged TrustNotAxiom
    assert!(
        report
            .outcomes
            .iter()
            .filter(|o| o.status == ProofStatus::Unverified(UnverifiedReason::TrustNotAxiom))
            .count()
            >= 2,
        "expected trust obligations reported as TrustNotAxiom, got: {:#?}",
        report.outcomes
    );
    assert_eq!(report.assumptions.len(), 2);

    // Custom backend reporting Unknown / Timeout also NEVER marks Verified!
    struct TimeoutUnknownBackend;
    impl FormalProofBackend for TimeoutUnknownBackend {
        fn check_spec(
            &self,
            _spec: &FormalSpecEntry,
            _proof: &FormalProofEntry,
            _iface: &FormalModuleInterface,
        ) -> ProofStatus {
            ProofStatus::Unverified(UnverifiedReason::Timeout)
        }
        fn check_trust(
            &self,
            _obligation: &TrustObligation,
            _iface: &FormalModuleInterface,
        ) -> ProofStatus {
            ProofStatus::Unverified(UnverifiedReason::Unknown)
        }
    }
    let rep_tu = verify_formal_interface(&iface1, FormalVerifyMode::Strict, &TimeoutUnknownBackend);
    assert!(!rep_tu.all_verified());
    assert!(
        rep_tu
            .outcomes
            .iter()
            .any(|o| o.status == ProofStatus::Unverified(UnverifiedReason::Timeout))
    );
    assert!(
        rep_tu
            .outcomes
            .iter()
            .any(|o| o.status == ProofStatus::Unverified(UnverifiedReason::Unknown))
    );

    // 4. Native dual-backend compilation & execution with `#spec` and `#proof` present
    let dir = temp_dir("native");
    let entry = dir.join("formal.zil");
    std::fs::write(&entry, src_v1).expect("write formal.zil");
    for (label, backend, opt) in dual_configs() {
        let out = dir.join(format!("formal_{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                output: Some(out.clone()),
                backend,
                optimization: opt,
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{label}] compile failed: {:#?}",
            report.diagnostics
        );
        let run = Command::new(&out).output().expect("run formal binary");
        assert_eq!(
            run.status.code(),
            Some(45),
            "[{label}] unexpected exit code"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn formal_interface_covers_trait_defaults_and_public_impl_methods() {
    let trait_src = "trait T { fn f(self: Self^) -> i32 with trust { trust { 1 } } } struct S { x: i32 } impl T for S {} fn main() -> i32 { 0 }";
    let u_tr = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", trait_src);
    let p_tr = zil_syntax::parse(&u_tr);
    assert!(p_tr.is_ok(), "{:?}", p_tr.diagnostics);
    let eff_tr = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p_tr.module,
            resolved_imports: None,
        }],
        0,
        trait_src,
    )
    .expect("eff_tr");
    let iface_tr = extract_formal_interface("formal", &p_tr.module, trait_src, &eff_tr);
    assert_eq!(
        iface_tr.trust_obligations.len(),
        2,
        "trait default `with trust` + `trust {{ ... }}` must both be recorded: {:?}",
        iface_tr.trust_obligations
    );
    let rep_tr = verify_formal_interface(
        &iface_tr,
        FormalVerifyMode::Strict,
        &UnavailableProofBackend,
    );
    assert_eq!(rep_tr.outcomes.len(), 2);
    assert!(
        !rep_tr.all_verified(),
        "strict mode must NOT mark unproved trait default trust obligations verified"
    );

    let method_plain = "pub struct S { pub x: i32 } impl S { pub fn f(self: Self^) -> i32 { .x } }";
    let method_trust =
        "pub struct S { pub x: i32 } impl S { pub fn f(self: Self^) -> i32 with trust { .x } }";
    let u_m1 = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", method_plain);
    let u_m2 = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", method_trust);
    let p_m1 = zil_syntax::parse(&u_m1);
    let p_m2 = zil_syntax::parse(&u_m2);
    assert!(p_m1.is_ok() && p_m2.is_ok());
    let eff_m1 = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p_m1.module,
            resolved_imports: None,
        }],
        0,
        method_plain,
    )
    .expect("eff_m1");
    let eff_m2 = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "formal".into(),
            ast: &p_m2.module,
            resolved_imports: None,
        }],
        0,
        method_trust,
    )
    .expect("eff_m2");
    let iface_m1 = extract_formal_interface("formal", &p_m1.module, method_plain, &eff_m1);
    let iface_m2 = extract_formal_interface("formal", &p_m2.module, method_trust, &eff_m2);
    assert!(
        iface_m1.public_functions.contains_key("S::f"),
        "expected S::f in public_functions: {:?}",
        iface_m1.public_functions.keys().collect::<Vec<_>>()
    );
    assert!(
        iface_m2.public_functions.contains_key("S::f"),
        "expected S::f in public_functions: {:?}",
        iface_m2.public_functions.keys().collect::<Vec<_>>()
    );
    assert_ne!(
        iface_m1.public_interface_fingerprint(),
        iface_m2.public_interface_fingerprint(),
        "adding `with trust` to a public impl method MUST change public_interface_fingerprint"
    );
    let rep_m2 = verify_formal_interface(
        &iface_m2,
        FormalVerifyMode::Strict,
        &UnavailableProofBackend,
    );
    assert!(!rep_m2.all_verified());
}

#[test]
fn formal_interface_field_defaults_const_extern_read_contracts_and_private_proof_independence() {
    let analyze = |src: &str| {
        let u = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", src);
        let p = zil_syntax::parse(&u);
        assert!(p.is_ok(), "parse failed for `{src}`: {:?}", p.diagnostics);
        let eff = extract_effective_signature(
            &[zil_typeck::ModuleInput {
                path: "formal".into(),
                ast: &p.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("effective signature");
        let iface = extract_formal_interface("formal", &p.module, src, &eff);
        let rep =
            verify_formal_interface(&iface, FormalVerifyMode::Strict, &UnavailableProofBackend);
        (iface, rep)
    };

    // 1. Struct field default containing `trust { ... }` must be collected and reported unverified.
    let (iface_fc, rep_fc) = analyze(
        r#"
extern "C" fn abs(v: i32) -> i32;
struct S { n: i32 = trust { abs(-42) }, }
fn main() -> i32 { let s = S {}; s.n }
"#,
    );
    assert_eq!(iface_fc.trust_obligations.len(), 1);
    assert_eq!(rep_fc.outcomes.len(), 1);
    assert!(!rep_fc.all_verified());

    // 2. Module `const` initializer containing `trust { ... }` must be collected and unverified.
    let (iface_const, rep_const) = analyze(
        r#"
const n: i32 = trust { 42 };
fn main() -> i32 { n }
"#,
    );
    assert_eq!(iface_const.trust_obligations.len(), 1);
    assert_eq!(rep_const.outcomes.len(), 1);
    assert!(!rep_const.all_verified());

    // 3. Ordinary `pub extern "C" fn` must report `requires_trust = true` in public summary;
    //    `pub trust extern "C" fn` reports `requires_trust = false` + TrustExtern assumption.
    let (iface_ext, _) = analyze(
        r#"
pub extern "C" fn abs(x: i32) -> i32;
fn main() -> i32 { 42 }
"#,
    );
    let abs_summary = iface_ext
        .public_functions
        .get("abs")
        .expect("public extern abs summary");
    assert!(
        abs_summary.requires_trust,
        "ordinary pub extern must have requires_trust = true"
    );
    let (iface_text, _) = analyze(
        r#"
pub trust extern "C" fn abs(x: i32) -> i32;
fn main() -> i32 { 42 }
"#,
    );
    let abs_trust_summary = iface_text
        .public_functions
        .get("abs")
        .expect("public trust extern abs summary");
    assert!(!abs_trust_summary.requires_trust);
    assert_eq!(iface_text.named_external_assumptions.len(), 1);

    // 4. Editing preceding private `#proof` length must NOT alter `public_interface_fingerprint`
    //    even when followed by an anonymous `pub #spec { ... }`.
    let (iface_pa, _) = analyze("#proof p { trivial } pub #spec { true } fn main() -> i32 { 42 }");
    let (iface_pb, _) =
        analyze("#proof p { trivial extra } pub #spec { true } fn main() -> i32 { 42 }");
    assert_eq!(
        iface_pa.public_interface_fingerprint(),
        iface_pb.public_interface_fingerprint(),
        "private #proof length must not shift anonymous pub #spec identity in public fingerprint"
    );

    // 5. Read-only field contract changes (`with self{x^}` vs `with self{y^}`) and write field
    //    contract changes (`with self{x~}` vs `with self{y~}`) must both change public fingerprint.
    let (iface_rx, _) = analyze(
        "pub struct S { pub x: i32, pub y: i32, } impl S { pub fn inspect(self: Self^) -> i32 with self{x^} { 42 } } fn main() -> i32 { 42 }",
    );
    let (iface_ry, _) = analyze(
        "pub struct S { pub x: i32, pub y: i32, } impl S { pub fn inspect(self: Self^) -> i32 with self{y^} { 42 } } fn main() -> i32 { 42 }",
    );
    assert_ne!(
        iface_rx.public_interface_fingerprint(),
        iface_ry.public_interface_fingerprint(),
        "read-only field contract change must alter public_interface_fingerprint"
    );
    let (iface_wx, _) = analyze(
        "pub struct S { pub x: i32, pub y: i32, } impl S { pub fn inspect(self: Self~) -> i32 with self{x~} { 42 } } fn main() -> i32 { 42 }",
    );
    let (iface_wy, _) = analyze(
        "pub struct S { pub x: i32, pub y: i32, } impl S { pub fn inspect(self: Self~) -> i32 with self{y~} { 42 } } fn main() -> i32 { 42 }",
    );
    assert_ne!(
        iface_wx.public_interface_fingerprint(),
        iface_wy.public_interface_fingerprint(),
        "write field contract change must alter public_interface_fingerprint"
    );
}

#[test]
fn formal_interface_resolved_modifiable_ranges_for_aliases_and_default_receivers() {
    let analyze = |src: &str| {
        let u = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", src);
        let p = zil_syntax::parse(&u);
        assert!(p.is_ok(), "parse failed for `{src}`: {:?}", p.diagnostics);
        let eff = extract_effective_signature(
            &[zil_typeck::ModuleInput {
                path: "formal".into(),
                ast: &p.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("effective signature");
        extract_formal_interface("formal", &p.module, src, &eff)
    };

    // 1. Type alias expanding to `i32~` must produce the same modifiable range & fingerprint as `i32~`.
    let iface_alias = analyze("pub type W = i32~;\npub fn set(p: W) { p.* = 42; }\n");
    let iface_direct = analyze("pub type W = i32~;\npub fn set(p: i32~) { p.* = 42; }\n");
    assert_eq!(
        iface_alias.public_functions["set"].modifiable_ranges,
        iface_direct.public_functions["set"].modifiable_ranges
    );
    assert_eq!(
        iface_alias.public_functions["set"].modifiable_ranges,
        vec![zil_typeck::ModifiableRange {
            target: "param:p".to_string(),
            detail: "I32~".to_string(),
        }]
    );
    assert_eq!(
        iface_alias.public_interface_fingerprint(),
        iface_direct.public_interface_fingerprint()
    );

    // 2. Shared alias `pub type R = i32^` must NOT appear in modifiable_ranges.
    let iface_shared = analyze("pub type R = i32^;\npub fn read(p: R) -> i32 { p.* }\n");
    assert!(
        iface_shared.public_functions["read"]
            .modifiable_ranges
            .is_empty()
    );

    // 3. Default `impl S(self: S~)` receiver must match explicit `pub fn put(self: S~)`.
    let iface_def_mut = analyze(
        "pub struct S { pub x: i32, }\nimpl S(self: S~) { pub fn put() { self.x = 42; } }\n",
    );
    let iface_exp_mut =
        analyze("pub struct S { pub x: i32, }\nimpl S { pub fn put(self: S~) { self.x = 42; } }\n");
    assert_eq!(
        iface_def_mut.public_functions["S::put"].modifiable_ranges,
        iface_exp_mut.public_functions["S::put"].modifiable_ranges
    );
    assert_eq!(
        iface_def_mut.public_functions["S::put"].modifiable_ranges,
        vec![zil_typeck::ModifiableRange {
            target: "param:self".to_string(),
            detail: "formal.S~".to_string(),
        }]
    );
    assert_eq!(
        iface_def_mut.public_interface_fingerprint(),
        iface_exp_mut.public_interface_fingerprint()
    );

    // 4. Default shared receiver `impl S(self: S^)` with writable extra parameter `out: i32~`
    //    must align `param:out` with `I32~` (matching explicit `pub fn put(self: S^, out: i32~)`).
    let iface_def_dual = analyze(
        "pub struct S { pub x: i32, }\nimpl S(self: S^) { pub fn put(out: i32~) { out.* = self.x; } }\n",
    );
    let iface_exp_dual = analyze(
        "pub struct S { pub x: i32, }\nimpl S { pub fn put(self: S^, out: i32~) { out.* = self.x; } }\n",
    );
    assert_eq!(
        iface_def_dual.public_functions["S::put"].modifiable_ranges,
        iface_exp_dual.public_functions["S::put"].modifiable_ranges
    );
    assert_eq!(
        iface_def_dual.public_functions["S::put"].modifiable_ranges,
        vec![zil_typeck::ModifiableRange {
            target: "param:out".to_string(),
            detail: "I32~".to_string(),
        }]
    );
    assert_eq!(
        iface_def_dual.public_interface_fingerprint(),
        iface_exp_dual.public_interface_fingerprint()
    );

    // 5. Default shared receiver with no writable params produces empty modifiable_ranges.
    let iface_def_read = analyze(
        "pub struct S { pub x: i32, }\nimpl S(self: S^) { pub fn put() { _ = self.x; } }\n",
    );
    assert!(
        iface_def_read.public_functions["S::put"]
            .modifiable_ranges
            .is_empty()
    );

    // 6. `pub trait` method with aliased exclusive ref parameter records `param:p`.
    let iface_trait_alias =
        analyze("pub type W = i32~;\npub trait Touch { fn touch(self~, p: W); }\n");
    let touch_ranges = &iface_trait_alias.public_functions["Touch::touch"].modifiable_ranges;
    assert!(
        touch_ranges.iter().any(|r| r.target == "param:p"),
        "expected param:p in trait method modifiable_ranges: {touch_ranges:?}"
    );
}

#[test]
fn formal_interface_generic_aliases_traits_generic_impls_and_canonical_identity() {
    let analyze = |src: &str| {
        let u = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", src);
        let p = zil_syntax::parse(&u);
        assert!(p.is_ok(), "parse failed for `{src}`: {:?}", p.diagnostics);
        let eff = extract_effective_signature(
            &[zil_typeck::ModuleInput {
                path: "formal".into(),
                ast: &p.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("effective signature");
        let iface = extract_formal_interface("formal", &p.module, src, &eff);
        (eff, iface)
    };

    // 1. Generic alias `Id<i32~>` and indirect `W = Id<i32~>` on a public trait MUST record
    //    `param:p: I32~`, match direct `i32~`, and change fingerprint when flipped to `Id<i32^>`.
    let (eff_tr_w, iface_tr_w) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32~>;\npub trait Touch { fn touch(self^, p: W); }\n",
    );
    let (eff_tr_id, iface_tr_id) =
        analyze("pub type Id<T> = T;\npub trait Touch { fn touch(self^, p: Id<i32~>); }\n");
    let (eff_tr_dir, iface_tr_dir) = analyze("pub trait Touch { fn touch(self^, p: i32~); }\n");
    let (eff_tr_ro, iface_tr_ro) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32^>;\npub trait Touch { fn touch(self^, p: W); }\n",
    );
    let want_p = vec![zil_typeck::ModifiableRange {
        target: "param:p".to_string(),
        detail: "I32~".to_string(),
    }];
    assert_eq!(
        iface_tr_w.public_functions["Touch::touch"].modifiable_ranges,
        want_p
    );
    assert_eq!(
        iface_tr_id.public_functions["Touch::touch"].modifiable_ranges,
        want_p
    );
    assert_eq!(
        iface_tr_dir.public_functions["Touch::touch"].modifiable_ranges,
        want_p
    );
    assert!(
        iface_tr_ro.public_functions["Touch::touch"]
            .modifiable_ranges
            .is_empty()
    );
    assert_eq!(
        iface_tr_w.public_interface_fingerprint(),
        iface_tr_id.public_interface_fingerprint()
    );
    assert_eq!(
        iface_tr_w.public_interface_fingerprint(),
        iface_tr_dir.public_interface_fingerprint()
    );
    assert_ne!(
        iface_tr_w.public_interface_fingerprint(),
        iface_tr_ro.public_interface_fingerprint()
    );
    assert_eq!(eff_tr_w.fingerprint(), eff_tr_id.fingerprint());
    assert_eq!(eff_tr_w.fingerprint(), eff_tr_dir.fingerprint());
    assert_ne!(eff_tr_w.fingerprint(), eff_tr_ro.fingerprint());

    // 2. Generic `impl<T> Boxed<T>` with indirect generic alias `W = Id<i32~>`, direct `Id<i32~>`,
    //    renamed type parameter `impl<U> Boxed<U>`, and default receiver `impl<T> Boxed<T>(self: Boxed<T>~)`
    //    MUST use canonical resolved identity (`Boxed<T0>::touch`) and record exact write ranges.
    let (_, iface_gen_w) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32~>;\npub struct Boxed<T> { pub v: T, }\nimpl<T> Boxed<T> { pub fn touch(self^, p: W) { p.* = 42; } }\n",
    );
    let (_, iface_gen_u) = analyze(
        "pub struct Boxed<T> { pub v: T, }\nimpl<U> Boxed<U> { pub fn touch(self^, p: i32~) { p.* = 42; } }\n",
    );
    let (_, iface_gen_ro) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32^>;\npub struct Boxed<T> { pub v: T, }\nimpl<T> Boxed<T> { pub fn touch(self^, p: W) { _ = p.*; } }\n",
    );
    assert_eq!(
        iface_gen_w.public_functions["Boxed<T0>::touch"].modifiable_ranges,
        want_p
    );
    assert_eq!(
        iface_gen_w.public_interface_fingerprint(),
        iface_gen_u.public_interface_fingerprint(),
        "generic impl renaming `T` -> `U` and alias expansion must produce identical fingerprints"
    );
    assert_ne!(
        iface_gen_w.public_interface_fingerprint(),
        iface_gen_ro.public_interface_fingerprint(),
        "changing generic impl alias from `Id<i32~>` to `Id<i32^>` must change fingerprint"
    );

    let (_, iface_gen_def_mut) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32~>;\npub struct Boxed<T> { pub v: T, }\nimpl<T> Boxed<T>(self: Boxed<T>~) { pub fn touch(p: W) { p.* = 42; } }\n",
    );
    let (_, iface_gen_exp_mut) = analyze(
        "pub struct Boxed<T> { pub v: T, }\nimpl<T> Boxed<T> { pub fn touch(self: Boxed<T>~, p: i32~) { p.* = 42; } }\n",
    );
    assert_eq!(
        iface_gen_def_mut.public_functions["Boxed<T0>::touch"].modifiable_ranges,
        iface_gen_exp_mut.public_functions["Boxed<T0>::touch"].modifiable_ranges
    );
    assert_eq!(
        iface_gen_def_mut.public_interface_fingerprint(),
        iface_gen_exp_mut.public_interface_fingerprint()
    );

    // 3. Public trait impl `impl<T> Touch for Boxed<T>` with generic alias `W = Id<i32~>` vs `Id<i32^>`.
    let (_, iface_timpl_w) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32~>;\npub trait Touch { fn touch(self^, p: W); }\npub struct Boxed<T> { pub v: T, }\nimpl<T> Touch for Boxed<T> { fn touch(self^, p: W) { p.* = 42; } }\n",
    );
    let (_, iface_timpl_ro) = analyze(
        "pub type Id<T> = T;\npub type W = Id<i32^>;\npub trait Touch { fn touch(self^, p: W); }\npub struct Boxed<T> { pub v: T, }\nimpl<T> Touch for Boxed<T> { fn touch(self^, p: W) { _ = p.*; } }\n",
    );
    assert_eq!(
        iface_timpl_w.public_functions["<Boxed<T0> as Touch>::touch"].modifiable_ranges,
        want_p
    );
    assert!(
        iface_timpl_ro.public_functions["<Boxed<T0> as Touch>::touch"]
            .modifiable_ranges
            .is_empty()
    );
    assert_ne!(
        iface_timpl_w.public_interface_fingerprint(),
        iface_timpl_ro.public_interface_fingerprint()
    );

    // 4. Target type alias equivalence: `impl AliasS` == `impl S` under canonical identity.
    let (_, iface_alias_impl) = analyze(
        "pub struct S { pub x: i32, }\npub type AliasS = S;\nimpl AliasS { pub fn bump(self~) { self.x += 1; } }\n",
    );
    let (_, iface_direct_impl) =
        analyze("pub struct S { pub x: i32, }\nimpl S { pub fn bump(self~) { self.x += 1; } }\n");
    assert_eq!(
        iface_alias_impl.public_interface_fingerprint(),
        iface_direct_impl.public_interface_fingerprint()
    );
}

#[test]
fn structural_canonical_type_digests_distinguish_compound_groupings() {
    let analyze = |src: &str| {
        let u = SourceUnit::new(FileId(0), ModuleId(0), "formal.zil", src);
        let p = zil_syntax::parse(&u);
        assert!(p.is_ok(), "parse failed for `{src}`: {:?}", p.diagnostics);
        let eff = extract_effective_signature(
            &[zil_typeck::ModuleInput {
                path: "formal".into(),
                ast: &p.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("effective signature");
        let iface = extract_formal_interface("formal", &p.module, src, &eff);
        (eff, iface)
    };

    let defs = "pub struct E { pub c: i32, }\npub struct F { pub c: i32, }\n";
    let pairs = [
        ("err_ref", "(i32!E)^", "i32!E^"),
        ("nested_err", "(i32!E)!F", "i32!(E!F)"),
        ("fn_ref", "(fn() -> i32)^", "fn() -> i32^"),
        ("fn_err", "(fn() -> i32)!E", "fn() -> i32!E"),
        ("vec_err_ref", "Vec<(i32!E)^>", "Vec<i32!E^>"),
        ("fn_effects", "fn() -> i32", "fn() -> i32 with trust"),
    ];

    for (label, ty_a, ty_b) in pairs {
        // 1. Free public function parameter & return positions
        let (eff_a, iface_a) = analyze(&format!("{defs}pub fn f(p: {ty_a}) {{ _ = p; }}\n"));
        let (eff_b, iface_b) = analyze(&format!("{defs}pub fn f(p: {ty_b}) {{ _ = p; }}\n"));
        assert_ne!(
            eff_a.fingerprint(),
            eff_b.fingerprint(),
            "[{label}] free fn effective signature fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
        assert_ne!(
            iface_a.public_interface_fingerprint(),
            iface_b.public_interface_fingerprint(),
            "[{label}] free fn formal interface fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
        assert!(
            !zil_typeck::check_effective_sig_compat(&eff_a, &eff_b).is_empty(),
            "[{label}] free fn compat check must flag `{ty_a}` -> `{ty_b}`"
        );

        // 2. Public trait method parameter position
        let (teff_a, tiface_a) = analyze(&format!(
            "{defs}pub trait Tr {{ fn m(self^, p: {ty_a}); }}\n"
        ));
        let (teff_b, tiface_b) = analyze(&format!(
            "{defs}pub trait Tr {{ fn m(self^, p: {ty_b}); }}\n"
        ));
        assert_ne!(
            teff_a.fingerprint(),
            teff_b.fingerprint(),
            "[{label}] trait method effective signature fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
        assert_ne!(
            tiface_a.public_interface_fingerprint(),
            tiface_b.public_interface_fingerprint(),
            "[{label}] trait method formal interface fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
        assert!(
            !zil_typeck::check_effective_sig_compat(&teff_a, &teff_b).is_empty(),
            "[{label}] trait method compat check must flag `{ty_a}` -> `{ty_b}`"
        );

        // 3. Generic inherent impl method parameter position
        let (geff_a, giface_a) = analyze(&format!(
            "{defs}pub struct Boxed<T> {{ pub v: T, }}\nimpl<T> Boxed<T> {{ pub fn m(self^, p: {ty_a}) {{ _ = p; }} }}\n"
        ));
        let (geff_b, giface_b) = analyze(&format!(
            "{defs}pub struct Boxed<T> {{ pub v: T, }}\nimpl<T> Boxed<T> {{ pub fn m(self^, p: {ty_b}) {{ _ = p; }} }}\n"
        ));
        assert_ne!(
            geff_a.fingerprint(),
            geff_b.fingerprint(),
            "[{label}] generic impl effective signature fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
        assert_ne!(
            giface_a.public_interface_fingerprint(),
            giface_b.public_interface_fingerprint(),
            "[{label}] generic impl formal interface fingerprint must distinguish `{ty_a}` vs `{ty_b}`"
        );
    }

    // Alias equivalence must still hold identically for compound types.
    let (eff_alias, iface_alias) = analyze(&format!(
        "{defs}pub type Id<T> = T;\npub type A = Id<(i32!E)^>;\npub fn f(p: A) {{ _ = p; }}\n"
    ));
    let (eff_direct, iface_direct) = analyze(&format!(
        "{defs}pub type Id<T> = T;\npub type A = Id<(i32!E)^>;\npub fn f(p: (i32!E)^) {{ _ = p; }}\n"
    ));
    assert_eq!(eff_alias.fingerprint(), eff_direct.fingerprint());
    assert_eq!(
        iface_alias.public_interface_fingerprint(),
        iface_direct.public_interface_fingerprint()
    );
}

#[test]
fn trait_impl_method_signatures_validated_at_definition_time() {
    let dir = temp_dir("trait_impl_sig_consistency");
    let verify = |tag: &str, src: &str| {
        let path = dir.join(format!("{tag}.zil"));
        std::fs::write(&path, src).expect("write source");
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        };
        session.compile_path(&path, &opts)
    };

    // Every mismatched trait impl method MUST be rejected at definition time even when never called.
    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_param_i32_vs_bool",
            "pub trait T { fn f(self^, p: i32); }\npub struct S {}\nimpl T for S { fn f(self^, p: bool) { _ = p; } }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_compound_err_ref",
            "pub struct E {}\npub trait T { fn f(self^, p: (i32!E)^); }\npub struct S {}\nimpl T for S { fn f(self^, p: i32!E^) { _ = p; } }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_compound_nested_err",
            "pub struct E {}\npub struct F {}\npub trait T { fn f(self^, p: (i32!E)!F); }\npub struct S {}\nimpl T for S { fn f(self^, p: i32!(E!F)) { _ = p; } }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_compound_fn_ref",
            "pub trait T { fn f(self^, p: (fn() -> i32)^); }\npub struct S {}\nimpl T for S { fn f(self^, p: fn() -> i32^) { _ = p; } }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_return_type_mismatch",
            "pub trait T { fn f(self^) -> i32; }\npub struct S {}\nimpl T for S { fn f(self^) -> bool => true; }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_receiver_mutability_mismatch",
            "pub trait T { fn f(self^); }\npub struct S {}\nimpl T for S { fn f(self~) {} }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_arity_mismatch",
            "pub trait T { fn f(self^, p: i32); }\npub struct S {}\nimpl T for S { fn f(self^) {} }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_method_generic_count_mismatch",
            "pub trait T { fn f<U>(self^, x: U) -> U; }\npub struct S {}\nimpl T for S { fn f(self^, x: i32) -> i32 => x; }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_assoc_type_return_mismatch",
            "pub trait P { type Item; fn get(self^) -> Self.Item; }\npub struct S {}\nimpl P for S { type Item = i32; fn get(self^) -> bool => true; }\nfn main() -> i32 => 0;\n",
        ),
        (
            "neg_missing_trait_method",
            r#"trait T { fn required(self^); fn defaulted(self^) {} }
struct S {}
impl T for S { fn defaulted(self^) {} }
fn main() -> i32 { 0 }"#,
        ),
        (
            "neg_trait_result_origin",
            r#"trait Pick { fn pick<@a, @b>(self^, x: i32^a, y: i32^b) -> i32^a; }
struct S {}
impl Pick for S { fn pick<@u, @v>(self^, x: i32^u, y: i32^v) -> i32^v { y } }
fn main() -> i32 { 0 }"#,
        ),
        (
            "neg_trait_merged_regions",
            r#"trait Pick { fn pick<@a, @b>(self^, x: i32^a, y: i32^b) -> i32^a; }
struct S {}
impl Pick for S { fn pick<@u>(self^, x: i32^u, y: i32^u) -> i32^u { x } }
fn main() -> i32 { 0 }"#,
        ),
        (
            "neg_trait_record_origin",
            r#"struct View<@m> { value: i32^m }
trait Pick { fn pick<@a, @b>(self^, x: View<@a>, y: View<@b>) -> View<@a>; }
struct S {}
impl Pick for S { fn pick<@a, @b>(self^, x: View<@a>, y: View<@b>) -> View<@b> { y } }
fn main() -> i32 { 0 }"#,
        ),
        (
            "neg_trait_header_origin",
            r#"trait Read<@a> { fn read(self^) -> i32^a; }
struct View<@m, @n> { x: i32^m, y: i32^n }
impl<@m, @n> Read<@n> for View<@m, @n> { fn read(self^) -> i32^m { self.x } }
fn main() -> i32 { 0 }"#,
        ),
        (
            "neg_fn_ptr_effect_mismatch",
            "pub trait T { fn f(self^, cb: fn() -> i32); }\npub struct S {}\nimpl T for S { fn f(self^, cb: fn() -> i32 with trust) { _ = cb; } }\nfn main() -> i32 => 0;\n",
        ),
    ];

    for &(tag, src) in neg_cases {
        let report = verify(tag, src);
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "{tag}: expected SafeReject, got {:?} ({:?})",
            report.status,
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "E-TYPE-MISMATCH"),
            "{tag}: expected E-TYPE-MISMATCH, got {:?}",
            report.diagnostics
        );
    }

    // Positive controls: matching via generic alias expansion, compound grouping, and associated type.
    let pos_src = r#"
pub struct E {}
pub type Id<T> = T;
pub type A = Id<(i32!E)^>;
pub trait T {
    type Item;
    fn f(self^, p: (i32!E)^) -> Self.Item;
}
pub struct S {}
impl T for S {
    type Item = i32;
    fn f(self^, p: A) -> i32 {
        _ = p;
        42
    }
}
fn main() -> i32 {
    let s = S {};
    let v: i32!E = 1;
    s.f(v^)
}
"#;
    let pos_report = verify("pos_alias_compound_assoc", pos_src);
    assert_eq!(
        pos_report.status,
        ResultCategory::Success,
        "expected Success for matching trait impl, got {:?} ({:?})",
        pos_report.status,
        pos_report.diagnostics
    );

    let duplicate = verify(
        "neg_duplicate_trait_method",
        r#"trait T { fn f(self^) -> i32; }
struct S {}
impl T for S { fn f(self^) -> i32 { 1 } fn f(self^) -> i32 { 2 } }
fn main() -> i32 { 0 }"#,
    );
    assert_eq!(duplicate.status, ResultCategory::SafeReject);
    assert!(
        duplicate
            .diagnostics
            .iter()
            .any(|d| d.code == "E-NAME-DUPLICATE")
    );

    let regions = verify(
        "pos_trait_header_and_method_regions",
        r#"trait Read<@a> {
    fn read<@b>(self^, other: i32^b) -> (i32^a, i32^b);
    fn relay<@c>(self^, arg: i32^c) -> i32^c { arg }
}
struct View<@m, @n> { x: i32^m, y: i32^n }
impl<@m, @n> Read<@n> for View<@m, @n> {
    fn read<@u>(self^, other: i32^u) -> (i32^n, i32^u) { (self.y, other) }
}
fn main() -> i32 { 0 }"#,
    );
    assert_eq!(
        regions.status,
        ResultCategory::Success,
        "{:?}",
        regions.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}
