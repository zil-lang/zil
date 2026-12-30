//! Cross-SHA resident CompilationSession performance probe for G10.11 paired
//! Windows x64 verification. Uses only the stable CompilationSession::compile_path
//! and CompileReport telemetry fields shared across v0.10.0 (`fd29a73`),
//! Baseline B (`0fa88bd`), G10.11 rework (`076abb5`), `main`, and candidate SHAs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use zil_base::{Phase, ResultCategory};
use zil_driver::{CompilationSession, CompileOptions, NativeBackend, QueryDisposition, Stage};

fn leaf_module(idx: usize, functions: usize, edit: usize) -> String {
    let mut text = format!(
        "fn h0() -> i32 {{ return {}{}; }}\n",
        idx,
        if edit == 0 {
            String::new()
        } else {
            format!(" + {edit}")
        }
    );
    for f in 1..functions - 1 {
        text.push_str(&format!("fn h{f}() -> i32 {{ return h{}(); }}\n", f - 1));
    }
    text.push_str(&format!(
        "pub fn value() -> i32 {{ return h{}(); }}\n",
        functions - 2
    ));
    text
}

fn single_module(functions: usize, edit: usize) -> String {
    let mut text = format!(
        "fn h0() -> i32 {{ return {}{}; }}\n",
        1,
        if edit == 0 {
            String::new()
        } else {
            format!(" + {edit}")
        }
    );
    for f in 1..functions - 1 {
        text.push_str(&format!("fn h{f}() -> i32 {{ return h{}(); }}\n", f - 1));
    }
    text.push_str(&format!(
        "pub fn main() -> i32 {{ return h{}(); }}\n",
        functions - 2
    ));
    text
}

fn write_split_project(root: &Path, modules: usize, functions: usize) -> PathBuf {
    fs::create_dir_all(root).expect("create split project root");
    let mut main = String::new();
    for i in 1..modules {
        main.push_str(&format!("import m{i};\n"));
    }
    main.push_str("pub fn total_value() -> i32 {\n    var total: i32 = 0;\n");
    for i in 1..modules {
        main.push_str(&format!("    total = total + m{i}.value();\n"));
    }
    main.push_str("    return total;\n}\n");
    let main_path = root.join("main.zil");
    fs::write(&main_path, main).expect("write main.zil");
    for i in 1..modules {
        fs::write(root.join(format!("m{i}.zil")), leaf_module(i, functions, 0))
            .expect("write leaf module");
    }
    main_path
}

fn write_small_project(root: &Path, functions: usize) -> PathBuf {
    fs::create_dir_all(root).expect("create small project root");
    let main_path = root.join("main.zil");
    fs::write(&main_path, single_module(functions, 0)).expect("write small main.zil");
    main_path
}

#[derive(Default)]
struct TelemetryTotals {
    cache_hits: usize,
    verification_runs: usize,
    reused_typeck_fns: usize,
    total_typeck_fns: usize,
    reused_cert_fns: usize,
    executed_events: usize,
    reused_events: usize,
    verify_phase_events: usize,
    verify_executed_events: usize,
    verify_reused_events: usize,
    last_report_json: Option<String>,
}

struct SampleOutcome {
    elapsed_ns: u128,
    cache_hit: bool,
    verification_runs: usize,
    reused_typeck_fns: usize,
    total_typeck_fns: usize,
    reused_cert_fns: usize,
    executed_events: usize,
    reused_events: usize,
    verify_phase_events: usize,
    verify_executed_events: usize,
    verify_reused_events: usize,
    report_json: String,
}

impl TelemetryTotals {
    fn record(&mut self, s: SampleOutcome) -> u128 {
        if s.cache_hit {
            self.cache_hits += 1;
        }
        self.verification_runs += s.verification_runs;
        self.reused_typeck_fns += s.reused_typeck_fns;
        self.total_typeck_fns += s.total_typeck_fns;
        self.reused_cert_fns += s.reused_cert_fns;
        self.executed_events += s.executed_events;
        self.reused_events += s.reused_events;
        self.verify_phase_events += s.verify_phase_events;
        self.verify_executed_events += s.verify_executed_events;
        self.verify_reused_events += s.verify_reused_events;
        self.last_report_json = Some(s.report_json);
        s.elapsed_ns
    }
}

fn run_compile(
    session: &mut CompilationSession,
    path: &Path,
    options: &CompileOptions,
) -> SampleOutcome {
    let started = Instant::now();
    let report = session.compile_path(path, options);
    let elapsed_ns = started.elapsed().as_nanos();
    let report_json = report.to_json();
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "compile_path failed for {}: {}",
        path.display(),
        report_json
    );
    let mut executed_events = 0usize;
    let mut reused_events = 0usize;
    let mut verify_phase_events = 0usize;
    let mut verify_executed_events = 0usize;
    let mut verify_reused_events = 0usize;
    for ev in &report.query_events {
        match ev.disposition {
            QueryDisposition::Executed => executed_events += 1,
            QueryDisposition::Reused => reused_events += 1,
        }
        if ev.phase == Phase::Verify {
            verify_phase_events += 1;
            match ev.disposition {
                QueryDisposition::Executed => verify_executed_events += 1,
                QueryDisposition::Reused => verify_reused_events += 1,
            }
        }
    }
    SampleOutcome {
        elapsed_ns,
        cache_hit: report.cache_hit,
        verification_runs: report.verification_runs,
        reused_typeck_fns: report.reused_typeck_fns,
        total_typeck_fns: report.total_typeck_fns,
        reused_cert_fns: report.reused_cert_fns,
        executed_events,
        reused_events,
        verify_phase_events,
        verify_executed_events,
        verify_reused_events,
        report_json,
    }
}

fn mutate_zui_real_method(original: &str, edit: usize) -> String {
    const NEEDLE: &str = "    app.frames_rasterized += 1;\n";
    let replacement = format!(
        "    let __bench_tick: i64 = {edit};\n    app.frames_rasterized += 1 + (__bench_tick - __bench_tick);\n"
    );
    assert!(
        original.contains(NEEDLE),
        "expected paint_and_rasterize body marker in zui-integrated/app.zil"
    );
    let mutated = original.replacen(NEEDLE, &replacement, 1);
    assert_ne!(mutated, original, "real ZUI method edit must change source");
    mutated
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!(
            "usage: win_perf_probe <scenario> <samples> <warmup> <work_dir> [extra_source_path]"
        );
        std::process::exit(2);
    }
    let scenario = args[1].as_str();
    let samples: usize = args[2].parse().expect("valid samples");
    let warmup: usize = args[3].parse().expect("valid warmup");
    let work_dir = PathBuf::from(&args[4]);
    fs::create_dir_all(&work_dir).expect("create work_dir");

    let mut session = CompilationSession::with_capacity(16);
    let mut check_opts = CompileOptions::default();
    check_opts.stop_after = Stage::Verify;

    let mut measured_ns: Vec<u128> = Vec::with_capacity(samples);
    let mut totals = TelemetryTotals::default();
    let mut verified_exec_stdout: Option<String> = None;

    match scenario {
        "small.check.noop" => {
            let main_path = write_small_project(&work_dir, 64);
            let _ = run_compile(&mut session, &main_path, &check_opts);
            for i in 0..(warmup + samples) {
                let sample = run_compile(&mut session, &main_path, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "small.check.edit" => {
            let main_path = write_small_project(&work_dir, 64);
            let _ = run_compile(&mut session, &main_path, &check_opts);
            for i in 0..(warmup + samples) {
                fs::write(&main_path, single_module(64, i + 1)).expect("update small main.zil");
                let sample = run_compile(&mut session, &main_path, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "split.check.noop" => {
            let main_path = write_split_project(&work_dir, 64, 16);
            let _ = run_compile(&mut session, &main_path, &check_opts);
            for i in 0..(warmup + samples) {
                let sample = run_compile(&mut session, &main_path, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "split.check.edit" | "split.check.edit10" | "split.check.edit50" => {
            let edit_count = match scenario {
                "split.check.edit" => 1usize,
                "split.check.edit10" => 10usize,
                "split.check.edit50" => 50usize,
                _ => unreachable!(),
            };
            let main_path = write_split_project(&work_dir, 64, 16);
            let _ = run_compile(&mut session, &main_path, &check_opts);
            for i in 0..(warmup + samples) {
                for m in 1..=edit_count {
                    fs::write(work_dir.join(format!("m{m}.zil")), leaf_module(m, 16, i + 1))
                        .expect("update leaf module");
                }
                let sample = run_compile(&mut session, &main_path, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "split.build.edit" => {
            let main_path = write_split_project(&work_dir, 16, 16);
            let mut build_opts = CompileOptions::default();
            build_opts.stop_after = Stage::Build;
            build_opts.backend = NativeBackend::LlvmApi;
            build_opts.entry = Some("total_value".to_string());
            let exe_name = if cfg!(windows) {
                "program.exe"
            } else {
                "program"
            };
            let out_bin = work_dir.join(exe_name);
            build_opts.output = Some(out_bin.clone());
            build_opts.object_cache = Some(work_dir.join("objects"));
            build_opts.codegen.units = 8;
            build_opts.codegen.jobs = 2;

            let _ = run_compile(&mut session, &main_path, &build_opts);
            let mut last_edit = 0usize;
            for i in 0..(warmup + samples) {
                last_edit = i + 1;
                fs::write(work_dir.join("m1.zil"), leaf_module(1, 16, last_edit))
                    .expect("update m1.zil");
                let sample = run_compile(&mut session, &main_path, &build_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
            let expected_sum: usize = (1..16usize).sum::<usize>() + last_edit;
            let run_out = Command::new(&out_bin)
                .output()
                .expect("execute built split.build.edit binary");
            assert!(
                run_out.status.success(),
                "built binary exited non-zero: {:?}",
                run_out.status
            );
            let stdout = String::from_utf8_lossy(&run_out.stdout).trim().to_string();
            assert_eq!(
                stdout,
                expected_sum.to_string(),
                "built binary output mismatch"
            );
            verified_exec_stdout = Some(stdout);
        }
        "zui.check.edit" => {
            let src_path = PathBuf::from(
                args.get(5)
                    .expect("zui.check.edit requires path to zui-integrated/app.zil"),
            );
            let original = fs::read_to_string(&src_path).expect("read zui app.zil");
            let working_file = work_dir.join("app.zil");
            fs::write(&working_file, &original).expect("write initial working app.zil");
            let _ = run_compile(&mut session, &working_file, &check_opts);
            for i in 0..(warmup + samples) {
                let mutated = format!(
                    "{original}\nfn __bench_private_tick() -> i32 {{ return {}; }}\n",
                    i + 1
                );
                fs::write(&working_file, &mutated).expect("write mutated app.zil");
                let sample = run_compile(&mut session, &working_file, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "zui.check.real_edit" => {
            let src_path = PathBuf::from(
                args.get(5)
                    .expect("zui.check.real_edit requires path to zui-integrated/app.zil"),
            );
            let original = fs::read_to_string(&src_path).expect("read zui app.zil");
            let working_file = work_dir.join("app.zil");
            fs::write(&working_file, &original).expect("write initial working app.zil");
            let _ = run_compile(&mut session, &working_file, &check_opts);
            for i in 0..(warmup + samples) {
                let mutated = mutate_zui_real_method(&original, i + 1);
                fs::write(&working_file, &mutated).expect("write real-edited app.zil");
                let sample = run_compile(&mut session, &working_file, &check_opts);
                if i >= warmup {
                    measured_ns.push(totals.record(sample));
                }
            }
        }
        "stall_probe_130" => {
            let main_path = write_split_project(&work_dir, 64, 16);
            let _ = run_compile(&mut session, &main_path, &check_opts);
            for edit in 1..=samples {
                fs::write(work_dir.join("m1.zil"), leaf_module(1, 16, edit))
                    .expect("update m1.zil");
                let sample = run_compile(&mut session, &main_path, &check_opts);
                measured_ns.push(totals.record(sample));
            }
        }
        other => {
            eprintln!("unknown scenario: {other}");
            std::process::exit(2);
        }
    }

    let ns_list: Vec<String> = measured_ns.iter().map(|v| v.to_string()).collect();
    let exec_json = match verified_exec_stdout {
        Some(ref s) => format!("\"{s}\""),
        None => "null".to_string(),
    };
    let last_report = totals
        .last_report_json
        .as_deref()
        .unwrap_or("null");
    println!(
        "{{\"scenario\":\"{scenario}\",\"samples_ns\":[{}],\"cache_hits\":{},\"verification_runs\":{},\"reused_typeck_fns\":{},\"total_typeck_fns\":{},\"reused_cert_fns\":{},\"executed_events\":{},\"reused_events\":{},\"verify_phase_events\":{},\"verify_executed_events\":{},\"verify_reused_events\":{},\"verified_exec_stdout\":{exec_json},\"last_report\":{last_report}}}",
        ns_list.join(","),
        totals.cache_hits,
        totals.verification_runs,
        totals.reused_typeck_fns,
        totals.total_typeck_fns,
        totals.reused_cert_fns,
        totals.executed_events,
        totals.reused_events,
        totals.verify_phase_events,
        totals.verify_executed_events,
        totals.verify_reused_events,
    );
}
