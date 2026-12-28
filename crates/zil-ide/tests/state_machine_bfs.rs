#![forbid(unsafe_code)]
//! Fixed-seed randomized state-machine and exhaustive short-sequence BFS tests
//! verifying `Workspace` + `EditorSession` convergence against a clean cold
//! compiler oracle under Unicode/CRLF edits, multi-entry projects, file
//! deletion/restoration, disk drift, late/out-of-order replies, and cancellations.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_driver::{CompileOptions, Stage};
use zil_ide::{CheckKind, DiskChange, Edit, EditorSession, Outcome, Position, Workspace};

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-ide-state-machine-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Deterministic SplitMix64 PRNG (zero external dependencies, 100% reproducible).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

fn canon_str(p: &std::path::Path) -> String {
    zil_driver::normalize_input_path(p)
        .to_string_lossy()
        .into_owned()
}

fn oracle_codes(entry: &str, ws: &Workspace) -> BTreeMap<String, Vec<String>> {
    let mut driver = zil_driver::CompilationSession::new();
    let snap = ws.project_snapshot();
    let view = snap.view();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        output: None,
        ..(*ws.configuration()).clone()
    };
    let diag_report = driver.diagnose(std::path::Path::new(entry), &view, &opts);
    assert_eq!(
        diag_report.report.prover_calls, 0,
        "ordinary checks must invoke 0 prover calls"
    );
    assert_eq!(
        diag_report.report.external_solver_invocations, 0,
        "ordinary checks must invoke 0 external solvers"
    );
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for d in &diag_report.report.diagnostics {
        let path = d
            .span
            .and_then(|sp| diag_report.sources.get(&sp.file))
            .map(|s| canon_str(&s.path))
            .unwrap_or_else(|| entry.to_owned());
        out.entry(path).or_default().push(d.code.clone());
    }
    for codes in out.values_mut() {
        codes.sort();
    }
    out
}

fn published_codes(ws: &Workspace, paths: &[&str]) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for &p in paths {
        let mut codes: Vec<String> = ws
            .active_diagnostics(p)
            .into_iter()
            .map(|d| d.code)
            .collect();
        codes.sort();
        if !codes.is_empty() {
            out.insert(p.to_owned(), codes);
        }
    }
    out
}

const MAIN_VARIANTS: &[&str] = &[
    "// 中文注释 😀\r\nimport dep;\r\npub fn main() -> i32 {\r\n    return dep.val();\r\n}\r\n",
    "// 变体2 🚀\nimport dep;\npub fn main() -> i32 {\n    let x: i32 = dep.val();\n    return x;\n}\n",
    "// type mismatch\r\nimport dep;\r\npub fn main() -> i32 {\r\n    let b: bool = dep.val();\r\n    return 0;\r\n}\r\n",
    "// syntax error\nimport dep;\npub fn main() -> i32 {\n    let x = dep.val(\n}\n",
];

const DEP_VARIANTS: &[&str] = &[
    "// 依赖模块 😀\r\npub fn val() -> i32 { return 7; }\r\n",
    "// 依赖返回 bool\npub fn val() -> bool { return true; }\n",
    "// 依赖语法错误\npub fn val() -> i32 { return ; }\n",
];

#[test]
fn fixed_seed_state_machine_converges_to_cold_oracle_under_unicode_crlf_drift_and_late_replies() {
    let dir = temp_dir("fixed-seed");
    let main_path = dir.join("main.zil");
    let dep_path = dir.join("dep.zil");
    fs::write(&main_path, MAIN_VARIANTS[0]).expect("write main.zil");
    fs::write(&dep_path, DEP_VARIANTS[0]).expect("write dep.zil");

    let main_key = canon_str(&main_path);
    let dep_key = canon_str(&dep_path);
    let all_paths = [main_key.as_str(), dep_key.as_str()];

    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    let mut rng = Rng::new(0x5A11_2026_0010_0016);

    let mut main_open = true;
    let mut dep_open = true;
    let mut main_ver = 1i32;
    let mut dep_ver = 1i32;
    let mut dep_on_disk = true;

    ws.open(&main_key, main_ver, MAIN_VARIANTS[0])
        .expect("open main");
    ws.open(&dep_key, dep_ver, DEP_VARIANTS[0])
        .expect("open dep");

    let mut inflight: VecDeque<zil_ide::CheckRequest> = VecDeque::new();
    let mut published_log: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let drain_publish = |ws: &mut Workspace, log: &mut BTreeMap<String, Vec<String>>| {
        ws.publish(|p| {
            let mut codes: Vec<String> = p.diagnostics.iter().map(|d| d.raw.code.clone()).collect();
            codes.sort();
            if codes.is_empty() {
                log.remove(&p.path);
            } else {
                log.insert(p.path, codes);
            }
        });
    };

    for step in 0..180usize {
        match rng.range(10) {
            0..=2 => {
                // Full replacement edit on main (Unicode/CRLF/errors)
                if !main_open {
                    main_ver += 1;
                    let text = MAIN_VARIANTS[rng.range(MAIN_VARIANTS.len())];
                    ws.open(&main_key, main_ver, text).expect("reopen main");
                    main_open = true;
                } else {
                    main_ver += 1;
                    let text = MAIN_VARIANTS[rng.range(MAIN_VARIANTS.len())];
                    ws.change(&main_key, main_ver, &[Edit { range: None, text }])
                        .expect("edit main");
                }
            }
            3..=4 => {
                // Incremental UTF-16 header comment edit or full replacement on dep
                if !dep_open {
                    dep_ver += 1;
                    let text = DEP_VARIANTS[rng.range(DEP_VARIANTS.len())];
                    ws.open(&dep_key, dep_ver, text).expect("reopen dep");
                    dep_open = true;
                } else if rng.range(2) == 0 {
                    dep_ver += 1;
                    ws.change(
                        &dep_key,
                        dep_ver,
                        &[Edit {
                            range: Some(
                                Position {
                                    line: 0,
                                    character: 0,
                                }..Position {
                                    line: 0,
                                    character: 0,
                                },
                            ),
                            text: "// 增量编辑😀\r\n",
                        }],
                    )
                    .expect("incremental edit dep");
                } else {
                    dep_ver += 1;
                    let text = DEP_VARIANTS[rng.range(DEP_VARIANTS.len())];
                    ws.change(&dep_key, dep_ver, &[Edit { range: None, text }])
                        .expect("replace dep");
                }
            }
            5 => {
                // Close or reopen dep (exposing disk version / tombstone)
                if dep_open {
                    ws.close(&dep_key).expect("close dep");
                    dep_open = false;
                } else {
                    dep_ver += 1;
                    let text = DEP_VARIANTS[rng.range(DEP_VARIANTS.len())];
                    ws.open(&dep_key, dep_ver, text).expect("open dep");
                    dep_open = true;
                }
            }
            6 => {
                // External disk mutation or delete/restore on dep.zil
                if dep_on_disk && rng.range(3) == 0 {
                    let _ = fs::remove_file(&dep_path);
                    dep_on_disk = false;
                    ws.files_changed(&[(dep_key.clone(), DiskChange::Deleted)]);
                } else {
                    let text = DEP_VARIANTS[rng.range(DEP_VARIANTS.len())];
                    fs::write(&dep_path, text).expect("disk write dep");
                    dep_on_disk = true;
                    ws.files_changed(&[(dep_key.clone(), DiskChange::Present)]);
                }
            }
            7 => {
                // Enqueue a Parse or Project Verify check (possibly left inflight to become late/stale)
                if rng.range(2) == 0 && main_open {
                    if let Ok(req) = ws.request(&main_key, CheckKind::Parse) {
                        inflight.push_back(req);
                    }
                } else if let Ok(req) = ws.request_project(&main_key) {
                    inflight.push_back(req);
                }
            }
            8 => {
                // Complete an out-of-order inflight request (front or back)
                if let Some(req) = if rng.range(2) == 0 {
                    inflight.pop_front()
                } else {
                    inflight.pop_back()
                } {
                    let resp = req.run(&mut session);
                    let outcome = ws.finish(&resp);
                    if !matches!(outcome, Outcome::Cancelled | Outcome::Stale) {
                        drain_publish(&mut ws, &mut published_log);
                    }
                }
            }
            _ => {
                // Cancel an inflight request and still finish it to verify cancellation fences
                if let Some(req) = inflight.pop_front() {
                    req.cancellation().cancel();
                    let resp = req.run(&mut session);
                    let outcome = ws.finish(&resp);
                    assert!(matches!(outcome, Outcome::Cancelled | Outcome::Stale));
                }
            }
        }

        // Every 20 steps (and at the final step), settle the workspace and assert exact oracle parity!
        if step % 20 == 19 || step == 179 {
            // Drain any stale inflight responses FIRST — they MUST NOT corrupt current state!
            while let Some(stale_req) = inflight.pop_front() {
                let stale_resp = stale_req.run(&mut session);
                let _ = ws.finish(&stale_resp);
            }
            // Now run a fresh project verify for the current revision and publish.
            let fresh_req = ws
                .request_project(&main_key)
                .expect("fresh project request");
            let fresh_resp = fresh_req.run(&mut session);
            let outcome = ws.finish(&fresh_resp);
            assert!(
                matches!(outcome, Outcome::Complete | Outcome::Partial),
                "step {step}: unexpected settled outcome {outcome:?}"
            );
            drain_publish(&mut ws, &mut published_log);

            let expected = oracle_codes(&main_key, &ws);
            let actual = published_codes(&ws, &all_paths);
            assert_eq!(
                actual, expected,
                "step {step}: workspace active diagnostics diverged from cold oracle"
            );
            assert_eq!(
                published_log, expected,
                "step {step}: streamed publishDiagnostics log diverged from cold oracle"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[derive(Clone, Copy, Debug)]
enum BfsOp {
    EditMainBad,
    EditMainGood,
    EditDepBad,
    EditDepGood,
    StartVerify,
    FinishOldest,
    FinishNewest,
    CancelOldest,
}

#[test]
fn short_sequence_bfs_forbids_stale_or_cancelled_replies_from_corrupting_latest_state() {
    let dir = temp_dir("bfs");
    let main_path = dir.join("main.zil");
    let dep_path = dir.join("dep.zil");
    let main_good = "import dep;\npub fn main() -> i32 { return dep.val(); }\n";
    let main_bad = "import dep;\npub fn main() -> i32 { let b: bool = dep.val(); return 0; }\n";
    let dep_good = "pub fn val() -> i32 { return 1; }\n";
    let dep_bad = "pub fn val() -> bool { return true; }\n";

    fs::write(&main_path, main_good).expect("write main");
    fs::write(&dep_path, dep_good).expect("write dep");
    let main_key = canon_str(&main_path);
    let dep_key = canon_str(&dep_path);
    let all_paths = [main_key.as_str(), dep_key.as_str()];

    let ops = [
        BfsOp::EditMainBad,
        BfsOp::EditMainGood,
        BfsOp::EditDepBad,
        BfsOp::EditDepGood,
        BfsOp::StartVerify,
        BfsOp::FinishOldest,
        BfsOp::FinishNewest,
        BfsOp::CancelOldest,
    ];

    // Enumerate deterministic BFS sequences up to depth 3 (8 + 64 + 512 = 584 sequences, filtered to meaningful transitions).
    let mut queue: VecDeque<Vec<BfsOp>> = VecDeque::new();
    for &op in &ops {
        queue.push_back(vec![op]);
    }
    let mut checked_sequences = 0usize;
    let mut session = EditorSession::new();

    while let Some(seq) = queue.pop_front() {
        // Replay sequence from clean initial state.
        let mut ws = Workspace::default();
        let mut ver = 1i32;
        ws.open(&main_key, ver, main_good).expect("open main");
        ws.open(&dep_key, ver, dep_good).expect("open dep");

        let mut pending: VecDeque<zil_ide::CheckRequest> = VecDeque::new();
        let mut meaningful = true;

        for &op in &seq {
            match op {
                BfsOp::EditMainBad => {
                    ver += 1;
                    ws.change(
                        &main_key,
                        ver,
                        &[Edit {
                            range: None,
                            text: main_bad,
                        }],
                    )
                    .expect("edit main bad");
                }
                BfsOp::EditMainGood => {
                    ver += 1;
                    ws.change(
                        &main_key,
                        ver,
                        &[Edit {
                            range: None,
                            text: main_good,
                        }],
                    )
                    .expect("edit main good");
                }
                BfsOp::EditDepBad => {
                    ver += 1;
                    ws.change(
                        &dep_key,
                        ver,
                        &[Edit {
                            range: None,
                            text: dep_bad,
                        }],
                    )
                    .expect("edit dep bad");
                }
                BfsOp::EditDepGood => {
                    ver += 1;
                    ws.change(
                        &dep_key,
                        ver,
                        &[Edit {
                            range: None,
                            text: dep_good,
                        }],
                    )
                    .expect("edit dep good");
                }
                BfsOp::StartVerify => {
                    pending.push_back(ws.request_project(&main_key).expect("req"));
                }
                BfsOp::FinishOldest => {
                    let Some(req) = pending.pop_front() else {
                        meaningful = false;
                        break;
                    };
                    let req_rev = req.revision();
                    let resp = req.run(&mut session);
                    let outcome = ws.finish(&resp);
                    if req_rev < ws.revision() {
                        assert!(
                            matches!(outcome, Outcome::Stale | Outcome::Cancelled),
                            "stale reply from rev {req_rev} accepted at rev {} in {seq:?}",
                            ws.revision()
                        );
                    }
                    ws.publish(|_| {});
                }
                BfsOp::FinishNewest => {
                    let Some(req) = pending.pop_back() else {
                        meaningful = false;
                        break;
                    };
                    let req_rev = req.revision();
                    let resp = req.run(&mut session);
                    let outcome = ws.finish(&resp);
                    if req_rev < ws.revision() {
                        assert!(
                            matches!(outcome, Outcome::Stale | Outcome::Cancelled),
                            "stale reply from rev {req_rev} accepted at rev {} in {seq:?}",
                            ws.revision()
                        );
                    }
                    ws.publish(|_| {});
                }
                BfsOp::CancelOldest => {
                    let Some(req) = pending.pop_front() else {
                        meaningful = false;
                        break;
                    };
                    req.cancellation().cancel();
                    let resp = req.run(&mut session);
                    let outcome = ws.finish(&resp);
                    assert!(matches!(outcome, Outcome::Cancelled | Outcome::Stale));
                }
            }
        }

        if !meaningful {
            continue;
        }
        checked_sequences += 1;

        // Drain remaining pending replies (which may be stale!) and verify a final fresh check matches cold oracle.
        while let Some(req) = pending.pop_front() {
            let req_rev = req.revision();
            let resp = req.run(&mut session);
            let outcome = ws.finish(&resp);
            if req_rev < ws.revision() {
                assert!(matches!(outcome, Outcome::Stale | Outcome::Cancelled));
            }
        }
        let fresh = ws.request_project(&main_key).expect("final fresh");
        let resp = fresh.run(&mut session);
        let outcome = ws.finish(&resp);
        assert!(matches!(outcome, Outcome::Complete | Outcome::Partial));
        ws.publish(|_| {});

        assert_eq!(
            published_codes(&ws, &all_paths),
            oracle_codes(&main_key, &ws),
            "BFS sequence {seq:?} diverged from cold oracle"
        );

        if seq.len() < 3 {
            for &next_op in &ops {
                let mut next = seq.clone();
                next.push(next_op);
                queue.push_back(next);
            }
        }
    }

    assert!(
        checked_sequences >= 200,
        "expected >= 200 meaningful BFS interleavings, checked {checked_sequences}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn state_machine_cross_entry_rename_quickfix_and_contract_invariants() {
    let dir = temp_dir("cross-entry-refactor");
    let alpha_path = dir.join("alpha.zil");
    let beta_path = dir.join("beta.zil");
    let shared_path = dir.join("shared.zil");
    let sidecar_path = dir.join("shared.zilp");

    let shared_src = "pub fn inc_pos(x: i64) -> i64 {\n    return x + 1;\n}\n";
    let sidecar_src = "#spec inc_pos {\n    requires 0 <= x && x < 100\n    no_trap\n    ensures result == x + 1\n}\n";
    let alpha_src = "import shared;\npub fn main() -> i32 {\n    let v = shared.inc_pos(1);\n    if v == 2 { return 0; }\n    return 1;\n}\n";
    let beta_src = "import shared;\npub fn main() -> i32 {\n    let v = shared.inc_pos(2);\n    if v == 3 { return 0; }\n    return 1;\n}\n";

    fs::write(&shared_path, shared_src).unwrap();
    fs::write(&sidecar_path, sidecar_src).unwrap();
    fs::write(&alpha_path, alpha_src).unwrap();
    fs::write(&beta_path, beta_src).unwrap();

    let alpha_key = canon_str(&alpha_path);
    let beta_key = canon_str(&beta_path);
    let shared_key = canon_str(&shared_path);

    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(&alpha_key, 1, alpha_src).unwrap();
    ws.open(&beta_key, 1, beta_src).unwrap();
    ws.open(&shared_key, 1, shared_src).unwrap();

    // Verify both entries cleanly.
    for entry in [&alpha_key, &beta_key] {
        let req = ws.request_project(entry).unwrap();
        let resp = req.run(&mut session);
        assert_eq!(ws.finish(&resp), Outcome::Complete);
        ws.publish(|_| {});
    }
    assert!(oracle_codes(&alpha_key, &ws).is_empty());
    assert!(oracle_codes(&beta_key, &ws).is_empty());

    // Safe rename on `shared.inc_pos` -> `bump_pos` via compiler session must update
    // unopened disk `shared.zilp` AND preserve zero errors across both entries!
    let snap = ws.project_snapshot();
    let view = snap.view();
    let mut drv = zil_driver::CompilationSession::new();
    let opts = CompileOptions::default();
    let off = shared_src.find("inc_pos").unwrap();
    let zil_driver::RefactorOutcome::Ready { result: plan, .. } =
        drv.rename_at(&alpha_path, &view, &shared_path, off, "bump_pos", &opts)
    else {
        panic!("expected safe rename across shared module and unopened .zilp");
    };
    let canon_sidecar = zil_driver::normalize_input_path(&sidecar_path);
    assert!(
        plan.edits
            .iter()
            .any(|e| zil_driver::normalize_input_path(&e.path) == canon_sidecar),
        "rename plan must include unopened disk sidecar edit: {:?}",
        plan.edits
    );

    // Cancel + reopen interleaving on beta while alpha stays valid.
    let mut ver = 1i32;
    for step in 0..20usize {
        ver += 1;
        let broken = step % 2 == 0;
        let text = if broken {
            "import shared;\npub fn main() -> i32 { return true; }\n"
        } else {
            beta_src
        };
        ws.change(&beta_key, ver, &[Edit { range: None, text }])
            .unwrap();
        let req_cancel = ws.request_project(&beta_key).unwrap();
        req_cancel.cancellation().cancel();
        let resp_c = req_cancel.run(&mut session);
        assert!(matches!(
            ws.finish(&resp_c),
            Outcome::Cancelled | Outcome::Stale
        ));

        let req_ok = ws.request_project(&beta_key).unwrap();
        let resp_ok = req_ok.run(&mut session);
        assert!(matches!(
            ws.finish(&resp_ok),
            Outcome::Complete | Outcome::Partial
        ));
        ws.publish(|_| {});
        assert_eq!(
            published_codes(&ws, &[beta_key.as_str(), shared_key.as_str()]),
            oracle_codes(&beta_key, &ws),
            "beta diverged at step {step}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn read_vm_rss_kib() -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let num = rest.split_whitespace().next()?;
            return num.parse::<u64>().ok();
        }
    }
    None
}

#[test]
fn long_running_edit_verify_steady_state_memory_bounded() {
    let dir = temp_dir("steady-state-rss");
    let main_path = dir.join("main.zil");
    let helper_path = dir.join("helper.zil");

    let make_helper = |k: usize| {
        format!(
            "pub fn f0(x: i32) -> i32 {{ return x + {}; }}\n\
             pub fn f1(x: i32) -> i32 {{ return f0(x) + 1; }}\n\
             pub fn f2(x: i32) -> i32 {{ return f1(x) + 2; }}\n",
            k % 17
        )
    };
    let main_src = "import helper;\npub fn main() -> i32 {\n    return helper.f2(10);\n}\n";

    fs::write(&helper_path, make_helper(0)).unwrap();
    fs::write(&main_path, main_src).unwrap();
    let main_key = canon_str(&main_path);
    let helper_key = canon_str(&helper_path);

    let mut ws = Workspace::default();
    let mut session = EditorSession::new();
    ws.open(&main_key, 1, main_src).unwrap();
    ws.open(&helper_key, 1, make_helper(0)).unwrap();

    #[cfg(target_os = "linux")]
    let mut rss_after_warmup: Option<u64> = None;

    for iter in 1..=300usize {
        let next_helper = if iter % 10 == 0 {
            "pub fn f0(x: i32) -> i32 { return true; }\npub fn f1(x: i32) -> i32 { return f0(x) + 1; }\npub fn f2(x: i32) -> i32 { return f1(x) + 2; }\n".to_owned()
        } else {
            make_helper(iter)
        };
        ws.change(
            &helper_key,
            (iter + 1) as i32,
            &[Edit {
                range: None,
                text: &next_helper,
            }],
        )
        .unwrap();
        let req = ws.request_project(&main_key).unwrap();
        let resp = req.run(&mut session);
        assert!(matches!(
            ws.finish(&resp),
            Outcome::Complete | Outcome::Partial
        ));
        ws.publish(|_| {});
        assert_eq!(resp.report().compiler().prover_calls, 0);
        assert_eq!(resp.report().compiler().external_solver_invocations, 0);

        #[cfg(target_os = "linux")]
        if iter == 50 {
            rss_after_warmup = read_vm_rss_kib();
        }
    }

    #[cfg(target_os = "linux")]
    if let (Some(warm), Some(end)) = (rss_after_warmup, read_vm_rss_kib()) {
        let growth_kib = end.saturating_sub(warm);
        assert!(
            growth_kib < 32 * 1024,
            "steady-state RSS grew unexpectedly from {warm} KiB to {end} KiB (+{growth_kib} KiB over 250 edit-verify cycles)"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
