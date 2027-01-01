#![forbid(unsafe_code)]
mod diag_render;
mod qc;
mod resident;
mod work_profile;
use diag_render::{ColorChoice, DiagnosticFormat, RenderOptions};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use work_profile::WorkProfile;
use zil_base::{Diagnostic, Fingerprint, Phase, ResultCategory, TargetProfile, json_string};
use zil_driver::{
    CancellationToken, CompactJsonOptions, CompileOptions, CompileReport, DiskCacheStatus,
    ExecutionProfile, FunctionMerging, NativeBackend, Optimization, ProjectManifest, Stage,
    SyntaxLock, WindowsLinkOptions, compile_path, fix_path, render_compact_json,
};
#[cfg(feature = "formal")]
use zil_driver::{
    CandidateReleaseView, ObligationStatus, ProveCliOptions, ProveVerdict, ReleaseBaseline,
    SmtSolver, VerificationLevel, parse_proof_policy, prove_path, reconcile_release_set,
    render_prove_cli_json,
};

// The executable owns the default policy; library callers choose explicitly.
const DEFAULT_BACKEND: NativeBackend = if cfg!(feature = "llvm-api") {
    NativeBackend::LlvmApi
} else {
    NativeBackend::Clang
};

const HELP: &str = concat!(
    "ZIL ",
    env!("CARGO_PKG_VERSION"),
    " — ZIL 0.10 compiler\n\nUsage:\n  zil check FILE [--stop-after parse|core|types|analyze|verify] [--diagnostic-format human|short|json|compact-json] [--json]\n  zil build FILE [-o OUTPUT] [--entry NAME] [--emit-dir DIR] [--diagnostic-format human|short|json|compact-json] [--json]\n  zil run FILE [--entry NAME] [--emit-dir DIR] [--diagnostic-format human|short|json|compact-json] [--json]\n  zil prove FILE [--mode runtime|bounded|smt|lean] [--policy auto|bounded|smt|lean|strict-hybrid|strict-lean] [--strict] [--solver z3|cvc5] [--bounded N] [--export-lean DIR] [--proof-cache DIR] [--release-baseline PATH] [--json]\n  zil test [PROJECT] [--test-timeout-ms N] [--diagnostic-format human|short|json|compact-json] [--json]\n  zil fix PATH [--write] [--check] [--json]\n  zil lock [PROJECT]\n  zil qc [--tool PATH] COMMAND [OPTIONS]\n  zil version\n\nOptions:\n  --diagnostic-format FMT  Diagnostic output: human|short|json|compact-json (default: human)\n  --color MODE             Color policy: auto|always|never (default: auto)\n  --max-diagnostics N      Maximum diagnostics to display before truncating\n  --context-lines N        Source lines of context around each diagnostic span (default: 1)\n  --resident               Explicit JSON stdio session for check/build; compile/clear/stats/quit\n  --resident-capacity N    Raw query entries, 8..16384 (default: 32; not a byte bound)\n  --resident-reset-after N Drop all retained state every N requests, 1..4096 (default: 64)\n  --cache-dir DIR           Store unverified source candidates\n  --semantic-cache DIR      Trusted-local semantic build cache (opt-in; fresh Verify always runs)\n  --proof-cache DIR         Cross-process replayable proof cache for zil prove (Alethe/Lean only)\n  --release-baseline PATH   Immutable release baseline manifest for B ⊆ C reconciliation\n  --syntax-lock PATH        Read a locked syntax-provider registry\n  --object-cache DIR        Trusted local LLVM API object cache (opt-in)\n  --object-cache-max-mb N   Best-effort soft LRU budget in MiB (default: 32; 0=unlimited; active build objects kept)\n  --backend clang|llvm-api  Object generation strategy (standard build: llvm-api)\n  --clang PATH              LLVM clang executable (default: ZIL_CLANG or clang)\n  --wasm-ld PATH            WebAssembly linker executable (default: ZIL_WASM_LD, clang sibling, or PATH)\n  --emit-dir DIR            Write actual phase artifacts\n  --target TARGET           Select target: native|win64|wasm32|wasm32-unknown-unknown\n  --windows-lib PATH        Explicit Win64 import archive (repeatable)\n  --linker PATH             Win64 lld-link executable\n  --closed-executable      Linux build: generated ZIL symbols have no export contract\n  --incremental-o2         O2 build: bounded complete imports or ordinary multi-unit fallback\n  --function-merging MODE   O2 build: off|after|before-and-after (default: off)\n  --opt O0|O2               Native LLVM optimization level\n  --codegen-units N         Maximum native units, 1..64 (default: 1)\n  --codegen-jobs N          Concurrent native compiles, 1..64 (default: 1)\n  --compile-timeout-ms N    Cooperative deadline checked between compiler phases\n  --test-timeout-ms N       Per-test native execution deadline (default: 5000)\n  --profile native|managed  Managed is explicitly Unsupported\n  --work-profile standard|alpha  Bounded compiler work quota (default: alpha)\n  --bare-metal              Bare-metal async target: reject blocking(...) unless --with-blocking-pool\n  --with-blocking-pool      Declare that a bare-metal target supplies a blocking thread pool\n  --no-heap                 Reject reachable general-purpose heap allocation and unbounded go\n  --fallible-capacity       Require static capacity proof for every infallible go\n  --default-task-capacity N Static slot bound for the default task group\n  --ram-budget BYTES        Enforce static async RAM upper bound in bytes\n  --async-capacity-report   Emit static frame/group/RAM upper-bound report\n\nNative run requires an explicit main; it adds no implicit module execution or GC.\nUnsupported language features return Unsupported; they are never silently accepted.\n"
);

struct DiagCliFlags {
    legacy_json: bool,
    explicit_format: Option<DiagnosticFormat>,
    color: ColorChoice,
    max_diagnostics: Option<usize>,
    context_lines: usize,
}

impl Default for DiagCliFlags {
    fn default() -> Self {
        Self {
            legacy_json: false,
            explicit_format: None,
            color: ColorChoice::Auto,
            max_diagnostics: None,
            context_lines: 1,
        }
    }
}

impl DiagCliFlags {
    fn parse_one(&mut self, args: &[String], index: &mut usize) -> Result<bool, &'static str> {
        let arg = args[*index].as_str();
        if arg == "--json" {
            self.legacy_json = true;
            return Ok(true);
        }
        if let Some(value) = arg.strip_prefix("--diagnostic-format=") {
            self.explicit_format = Some(DiagnosticFormat::parse(value).ok_or(
                "unknown diagnostic format; expected human, short, json, or compact-json",
            )?);
            return Ok(true);
        }
        if arg == "--diagnostic-format" {
            *index += 1;
            let value = args
                .get(*index)
                .ok_or("--diagnostic-format requires human, short, json, or compact-json")?;
            self.explicit_format = Some(DiagnosticFormat::parse(value).ok_or(
                "unknown diagnostic format; expected human, short, json, or compact-json",
            )?);
            return Ok(true);
        }
        if let Some(value) = arg.strip_prefix("--color=") {
            self.color = ColorChoice::parse(value)
                .ok_or("unknown color option; expected auto, always, or never")?;
            return Ok(true);
        }
        if arg == "--color" {
            *index += 1;
            let value = args
                .get(*index)
                .ok_or("--color requires auto, always, or never")?;
            self.color = ColorChoice::parse(value)
                .ok_or("unknown color option; expected auto, always, or never")?;
            return Ok(true);
        }
        if let Some(value) = arg.strip_prefix("--max-diagnostics=") {
            self.max_diagnostics = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| "--max-diagnostics must be a non-negative integer")?,
            );
            return Ok(true);
        }
        if arg == "--max-diagnostics" {
            *index += 1;
            let value = args
                .get(*index)
                .ok_or("--max-diagnostics requires a non-negative integer")?;
            self.max_diagnostics = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| "--max-diagnostics must be a non-negative integer")?,
            );
            return Ok(true);
        }
        if let Some(value) = arg.strip_prefix("--context-lines=") {
            self.context_lines = value
                .parse::<usize>()
                .map_err(|_| "--context-lines must be a non-negative integer")?;
            return Ok(true);
        }
        if arg == "--context-lines" {
            *index += 1;
            let value = args
                .get(*index)
                .ok_or("--context-lines requires a non-negative integer")?;
            self.context_lines = value
                .parse::<usize>()
                .map_err(|_| "--context-lines must be a non-negative integer")?;
            return Ok(true);
        }
        Ok(false)
    }

    fn into_render_options(self) -> RenderOptions {
        let format = self.explicit_format.unwrap_or(if self.legacy_json {
            DiagnosticFormat::Json
        } else {
            DiagnosticFormat::Human
        });
        RenderOptions {
            format,
            color: self.color.resolve(),
            max_diagnostics: self.max_diagnostics,
            context_lines: self.context_lines,
        }
    }
}

fn raw_wants_json(raw: &[OsString]) -> bool {
    let mut legacy_json = false;
    let mut explicit_json: Option<bool> = None;
    let mut i = 0;
    while i < raw.len() {
        if let Some(arg) = raw[i].to_str() {
            if arg == "--json" {
                legacy_json = true;
            } else if let Some(fmt) = arg.strip_prefix("--diagnostic-format=") {
                if let Some(parsed) = DiagnosticFormat::parse(fmt) {
                    explicit_json = Some(parsed.is_json());
                }
            } else if arg == "--diagnostic-format"
                && let Some(next) = raw.get(i + 1).and_then(|s| s.to_str())
            {
                if let Some(parsed) = DiagnosticFormat::parse(next) {
                    explicit_json = Some(parsed.is_json());
                }
                i += 1;
            }
        }
        i += 1;
    }
    explicit_json.unwrap_or(legacy_json)
}

fn usage(message: &str, json: bool) -> ExitCode {
    let diagnostic = Diagnostic::error(Phase::Driver, "E-CLI-ARGUMENT", None, message);
    if json {
        println!(
            "{{\"status\":\"SafeReject\",\"phase\":\"driver\",\"diagnostics\":[{}],\"artifacts\":{{}}}}",
            diagnostic.to_json()
        );
    } else {
        eprintln!("{message}\n\n{HELP}");
    }
    ExitCode::from(64)
}

fn unsupported_cli(message: &str, json: bool) -> ExitCode {
    let diagnostic = Diagnostic::new(
        Phase::Driver,
        ResultCategory::Unsupported,
        "E-TARGET-UNSUPPORTED",
        message,
        None,
    );
    if json {
        println!(
            "{{\"status\":\"Unsupported\",\"phase\":\"driver\",\"diagnostics\":[{}],\"artifacts\":{{}}}}",
            diagnostic.to_json()
        );
    } else {
        eprintln!("error[E-TARGET-UNSUPPORTED]: {message}");
    }
    ExitCode::from(3)
}
fn main() -> ExitCode {
    let raw = env::args_os().skip(1).collect::<Vec<_>>();
    let json = raw_wants_json(&raw);
    let args = match raw
        .into_iter()
        .map(|argument| argument.into_string())
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(args) => args,
        Err(_) => return usage("command arguments must be valid UTF-8", json),
    };
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args[0] == "qc" {
        return qc::run(&args[1..]);
    }
    if matches!(args[0].as_str(), "version" | "--version") {
        println!(
            "zil {} ({}; Rust 2024; default backend: {})",
            env!("CARGO_PKG_VERSION"),
            zil_base::RULE_VERSION,
            DEFAULT_BACKEND.name()
        );
        return ExitCode::SUCCESS;
    }
    let action = &args[0];
    if !matches!(
        action.as_str(),
        "check" | "build" | "run" | "prove" | "test" | "fix" | "lock"
    ) {
        return usage("unknown command", json);
    }
    if action == "prove" {
        return run_prove_cli(&args[1..], json);
    }
    if action == "fix" {
        let mut target: Option<PathBuf> = None;
        let mut write = false;
        let mut check = false;
        let mut from_09 = false;
        let mut diag_flags = DiagCliFlags::default();
        let mut i = 1;
        while i < args.len() {
            match diag_flags.parse_one(&args, &mut i) {
                Ok(true) => {
                    i += 1;
                    continue;
                }
                Err(msg) => return usage(msg, json),
                Ok(false) => {}
            }
            match args[i].as_str() {
                "--write" => write = true,
                "--check" => check = true,
                "--from-09" => from_09 = true,
                other if other.starts_with('-') => {
                    return usage(&format!("unknown option for zil fix: {other}"), json);
                }
                path_arg => {
                    if target.is_some() {
                        return usage("zil fix takes exactly one file or directory path", json);
                    }
                    target = Some(PathBuf::from(path_arg));
                }
            }
            i += 1;
        }
        let render_options = diag_flags.into_render_options();
        let fix_json = render_options.format.is_json();
        let Some(target) = target else {
            return usage("zil fix requires a file or directory path", fix_json);
        };
        if write && check {
            return usage("zil fix cannot combine --write and --check", fix_json);
        }
        let mut limits = CompileOptions::default().limits;
        WorkProfile::default().apply(&mut limits);
        let fix_result = if from_09 {
            zil_driver::fix_path_09(&target, write, &limits)
        } else {
            fix_path(&target, write, &limits)
        };
        return match fix_result {
            Ok(outcomes) => {
                let changed_count = outcomes.iter().filter(|o| o.changed).count();
                if fix_json {
                    let changed_paths: Vec<String> = outcomes
                        .iter()
                        .filter(|o| o.changed)
                        .map(|o| json_string(&o.path.display().to_string()))
                        .collect();
                    println!(
                        "{{\"status\":\"{}\",\"phase\":\"syntax\",\"checked\":{},\"changed\":{},\"files\":[{}]}}",
                        if check && changed_count > 0 {
                            "NeedsFix"
                        } else {
                            "Ok"
                        },
                        outcomes.len(),
                        changed_count,
                        changed_paths.join(",")
                    );
                } else if !write && !check && outcomes.len() == 1 && target.is_file() {
                    print!("{}", outcomes[0].output);
                } else {
                    for outcome in outcomes.iter().filter(|o| o.changed) {
                        println!("{}", outcome.path.display());
                    }
                }
                if check && changed_count > 0 {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(errors) => {
                project_errors(&errors, &render_options, WorkProfile::default(), &limits)
            }
        };
    }
    if action == "lock" {
        if args.len() > 2 {
            return usage("zil lock takes at most one project path", json);
        }
        let path = args
            .get(1)
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let render_options = RenderOptions {
            format: if json {
                DiagnosticFormat::Json
            } else {
                DiagnosticFormat::Human
            },
            color: ColorChoice::Auto.resolve(),
            max_diagnostics: None,
            context_lines: 1,
        };
        return match ProjectManifest::open(&path, &CompileOptions::default().limits)
            .and_then(|manifest| manifest.write_lock())
        {
            Ok(()) => {
                println!("{}", path.display());
                ExitCode::SUCCESS
            }
            Err(errors) => project_errors(
                &errors,
                &render_options,
                WorkProfile::Standard,
                &CompileOptions::default().limits,
            ),
        };
    }
    let mut options = CompileOptions {
        backend: DEFAULT_BACKEND,
        stop_after: if action == "check" {
            Stage::Verify
        } else {
            Stage::Build
        },
        ..CompileOptions::default()
    };
    let mut work_profile = WorkProfile::default();
    work_profile.apply(&mut options.limits);
    let mut work_profile_seen = false;
    let mut bare_metal_blocking_pool = false;
    let mut resident_mode = false;
    let mut resident_config = resident::Config::default();
    let mut resident_tuned = false;
    let mut diag_flags = DiagCliFlags::default();
    let mut input = None;
    let mut test_timeout = Duration::from_secs(5);
    let mut index = 1;
    while index < args.len() {
        match diag_flags.parse_one(&args, &mut index) {
            Ok(true) => {
                index += 1;
                continue;
            }
            Err(msg) => return usage(msg, json),
            Ok(false) => {}
        }
        match args[index].as_str() {
            "--bare-metal" => {
                options.async_policy.bare_metal = true;
                options.async_policy.has_blocking_pool = bare_metal_blocking_pool;
            }
            "--with-blocking-pool" => {
                bare_metal_blocking_pool = true;
                options.async_policy.has_blocking_pool = true;
            }
            "--no-heap" => options.async_policy.no_heap = true,
            "--fallible-capacity" => options.async_policy.fallible_capacity = true,
            "--async-capacity-report" => options.async_policy.emit_capacity_report = true,
            "--work-profile" => {
                if work_profile_seen {
                    return usage("--work-profile may be specified only once", json);
                }
                work_profile_seen = true;
                index += 1;
                let Some(value) = args.get(index) else {
                    return usage("--work-profile requires standard or alpha", json);
                };
                let Some(selected) = WorkProfile::parse(value) else {
                    return usage("unknown work profile; expected standard or alpha", json);
                };
                work_profile = selected;
                work_profile.apply(&mut options.limits);
            }
            "--resident" => resident_mode = true,
            "--resident-capacity" | "--resident-reset-after" => {
                let flag = args[index].as_str();
                if index + 1 == args.len() {
                    return usage("resident option requires a value", json);
                }
                index += 1;
                let Ok(value) = args[index].parse::<usize>() else {
                    return usage("invalid resident capacity/reset count", json);
                };
                resident_tuned = true;
                if flag == "--resident-capacity" {
                    if !(8..=16384).contains(&value) {
                        return usage("resident capacity must be 8..16384 entries", json);
                    }
                    resident_config.capacity = value;
                } else {
                    if !(1..=4096).contains(&value) {
                        return usage("resident reset count must be 1..4096", json);
                    }
                    resident_config.reset_after = value;
                }
            }
            "--closed-executable" => options.closed_executable = true,
            "--incremental-o2" => options.incremental_o2 = true,
            "--test-timeout-ms" => {
                if action != "test" || index + 1 == args.len() {
                    return usage("--test-timeout-ms needs a value on zil test", json);
                }
                index += 1;
                let Ok(millis @ 1..=3_600_000) = args[index].parse::<u64>() else {
                    return usage("test timeout must be 1..=3600000 milliseconds", json);
                };
                test_timeout = Duration::from_millis(millis);
            }
            "-o"
            | "--output"
            | "--entry"
            | "--emit-dir"
            | "--stop-after"
            | "--cache-dir"
            | "--object-cache"
            | "--object-cache-max-mb"
            | "--semantic-cache"
            | "--syntax-lock"
            | "--backend"
            | "--clang"
            | "--wasm-ld"
            | "--target"
            | "--windows-lib"
            | "--linker"
            | "--opt"
            | "--function-merging"
            | "--codegen-units"
            | "--codegen-jobs"
            | "--profile"
            | "--compile-timeout-ms"
            | "--default-task-capacity"
            | "--ram-budget" => {
                if index + 1 == args.len() {
                    return usage("option requires a value", json);
                }
                let flag = &args[index];
                index += 1;
                let value = &args[index];
                match flag.as_str() {
                    "-o" | "--output" => options.output = Some(PathBuf::from(value)),
                    "--entry" => options.entry = Some(value.clone()),
                    "--emit-dir" => options.emit_dir = Some(PathBuf::from(value)),
                    "--cache-dir" => options.cache_dir = Some(PathBuf::from(value)),
                    "--object-cache" => options.object_cache = Some(PathBuf::from(value)),
                    "--object-cache-max-mb" => {
                        let Ok(mb) = value.parse::<u64>() else {
                            return usage(
                                "object-cache-max-mb must be a non-negative integer",
                                json,
                            );
                        };
                        options.object_cache_max_bytes = if mb == 0 {
                            None
                        } else {
                            Some(mb.saturating_mul(1024 * 1024))
                        };
                    }
                    "--semantic-cache" => options.semantic_cache = Some(PathBuf::from(value)),
                    "--syntax-lock" => {
                        resident_config.syntax_lock = Some(PathBuf::from(value));
                        let contents = match std::fs::read_to_string(value) {
                            Ok(contents) => contents,
                            Err(error) => {
                                return usage(&format!("cannot read syntax lock: {error}"), json);
                            }
                        };
                        options.syntax_lock = match SyntaxLock::parse(&contents) {
                            Ok(lock) => Some(lock),
                            Err(errors) => return usage(&errors[0].message, json),
                        };
                    }
                    "--backend" => {
                        options.backend = match value.as_str() {
                            "clang" => NativeBackend::Clang,
                            "llvm-api" => NativeBackend::LlvmApi,
                            _ => return usage("backend must be clang or llvm-api", json),
                        }
                    }
                    "--clang" => options.clang = Some(PathBuf::from(value)),
                    "--wasm-ld" => options.wasm_ld = Some(PathBuf::from(value)),
                    "--target" => match zil_base::ResolvedTarget::parse_cli(value) {
                        Ok(resolved) => options.target = resolved.to_profile(),
                        Err(err) => {
                            return unsupported_cli(&err.message, json);
                        }
                    },
                    "--windows-lib" => options
                        .windows
                        .get_or_insert_with(WindowsLinkOptions::default)
                        .import_libraries
                        .push(PathBuf::from(value)),
                    "--linker" => {
                        options
                            .windows
                            .get_or_insert_with(WindowsLinkOptions::default)
                            .linker = PathBuf::from(value)
                    }
                    "--codegen-units" | "--codegen-jobs" => {
                        let Ok(count @ 1..=64) = value.parse::<usize>() else {
                            return usage("codegen units and jobs must be in 1..=64", json);
                        };
                        if flag == "--codegen-units" {
                            options.codegen.units = count;
                        } else {
                            options.codegen.jobs = count;
                        }
                    }
                    "--function-merging" => {
                        options.function_merging = match value.as_str() {
                            "off" => FunctionMerging::Disabled,
                            "after" => FunctionMerging::AfterOptimization,
                            "before-and-after" => FunctionMerging::BeforeAndAfter,
                            _ => {
                                return usage(
                                    "function merging must be off, after or before-and-after",
                                    json,
                                );
                            }
                        };
                    }
                    "--opt" => {
                        options.optimization = match value.as_str() {
                            "O0" => Optimization::O0,
                            "O2" => Optimization::O2,
                            _ => return usage("optimization must be O0 or O2", json),
                        }
                    }
                    "--profile" => {
                        options.profile = match value.as_str() {
                            "native" => ExecutionProfile::Native,
                            "managed" => ExecutionProfile::Managed,
                            _ => return usage("unknown execution profile", json),
                        }
                    }
                    "--compile-timeout-ms" => {
                        let millis = match value.parse::<u64>() {
                            Ok(value) => value,
                            Err(_) => {
                                return usage("compile timeout must be an unsigned integer", json);
                            }
                        };
                        resident_config.timeout = Some(Duration::from_millis(millis));
                        options.cancellation =
                            CancellationToken::with_timeout(Duration::from_millis(millis));
                    }
                    "--default-task-capacity" => {
                        let Ok(cap @ 1..=1_048_576) = value.parse::<u32>() else {
                            return usage(
                                "default-task-capacity must be an integer in 1..=1048576",
                                json,
                            );
                        };
                        options.async_policy.default_group_capacity = Some(cap);
                    }
                    "--ram-budget" => {
                        let Ok(bytes) = value.parse::<u64>() else {
                            return usage("ram-budget must be a non-negative byte integer", json);
                        };
                        options.async_policy.ram_budget_bytes = Some(bytes);
                    }
                    "--stop-after" => {
                        if action != "check" {
                            return usage("--stop-after is valid only for check", json);
                        }
                        options.stop_after = match Stage::from_name(value) {
                            Some(stage) if stage <= Stage::Verify => stage,
                            _ => return usage("invalid check stage", json),
                        };
                    }
                    _ => unreachable!(),
                }
            }
            flag if flag.starts_with('-') => return usage("unknown option", json),
            path => {
                if input.replace(PathBuf::from(path)).is_some() {
                    return usage("exactly one input file is required", json);
                }
            }
        }
        index += 1;
    }
    let render_options = diag_flags.into_render_options();
    let json_output = render_options.format.is_json();
    if resident_mode
        && (!matches!(action.as_str(), "check" | "build")
            || render_options.format != DiagnosticFormat::Json)
    {
        return usage("--resident requires check/build and --json", json_output);
    }
    if resident_tuned && !resident_mode {
        return usage(
            "resident capacity/reset options require --resident",
            json_output,
        );
    }
    if options.incremental_o2 && (action != "build" || options.optimization != Optimization::O2) {
        return usage("--incremental-o2 requires an O2 build", json_output);
    }
    if options.function_merging != FunctionMerging::Disabled
        && (action != "build" || options.optimization != Optimization::O2)
    {
        return usage("--function-merging requires an O2 build", json_output);
    }
    if options.closed_executable
        && (action != "build" || options.target.triple != "x86_64-unknown-linux-gnu")
    {
        return usage(
            "--closed-executable requires a complete Linux x86_64 build",
            json_output,
        );
    }
    if action == "run" && options.target.triple != TargetProfile::host_llvm().triple {
        return unsupported_cli(
            "cross-target output must use build and an explicit external runner",
            json_output,
        );
    }
    if action == "test" && options.target.triple != TargetProfile::host_llvm().triple {
        return unsupported_cli("zil test requires native host target", json_output);
    }
    let input = match input {
        Some(input) => input,
        None if action == "test" => PathBuf::from("."),
        None => return usage("input file is required", json_output),
    };
    if resident_mode {
        resident_config.work_profile = work_profile;
        return resident::run(&input, &options, resident_config);
    }
    let input = if action == "test"
        || input.is_dir()
        || input.file_name().is_some_and(|name| name == "Zil.toml")
    {
        let manifest = match ProjectManifest::open(&input, &options.limits) {
            Ok(manifest) => manifest,
            Err(errors) => {
                return project_errors(&errors, &render_options, work_profile, &options.limits);
            }
        };
        if let Err(errors) = manifest.check_lock() {
            return project_errors(&errors, &render_options, work_profile, &options.limits);
        }
        options.build_inputs = manifest.fingerprint;
        let entry = manifest.entry.clone();
        options.project = Some(Arc::new(manifest));
        entry
    } else {
        input
    };
    if action == "test" {
        if options.entry.is_some() {
            return usage(
                "zil test selects #[test] functions; --entry is invalid",
                json_output,
            );
        }
        return run_tests(
            &input,
            &options,
            work_profile,
            test_timeout,
            &render_options,
        );
    }
    let _temporary = if action == "run" && options.output.is_none() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = env::temp_dir().join(format!("zil-run-{}-{nonce}", std::process::id()));
        if let Err(error) = std::fs::create_dir(&directory) {
            return runtime_infrastructure(
                "E-RUN-DIRECTORY",
                &error.to_string(),
                &render_options,
                None,
            );
        }
        options.output = Some(directory.join(if cfg!(windows) {
            "program.exe"
        } else {
            "program"
        }));
        Some(RunDirectory(directory))
    } else {
        None
    };
    let report = compile_path(&input, &options);
    let compact_opts = CompactJsonOptions {
        max_diagnostics: render_options.max_diagnostics,
        context_lines: render_options.context_lines,
        is_partial: action == "check" && options.stop_after < Stage::Verify,
    };
    if report.status != ResultCategory::Success {
        match render_options.format {
            DiagnosticFormat::Json => {
                println!("{}", work_profile.report_json(&report, &options.limits));
            }
            DiagnosticFormat::CompactJson => {
                println!("{}", render_compact_json(&report, &compact_opts, None));
            }
            DiagnosticFormat::Human | DiagnosticFormat::Short => {
                let rendered = diag_render::render_report(&report, &render_options);
                if !rendered.is_empty() {
                    eprint!("{rendered}");
                }
            }
        }
        return ExitCode::from(match report.status {
            ResultCategory::Unsupported => 3,
            ResultCategory::ResourceLimit => 4,
            ResultCategory::InfraError => 2,
            ResultCategory::Cancelled => 5,
            _ => 1,
        });
    }
    if !json_output && !report.warnings.is_empty() {
        let rendered = diag_render::render_report(&report, &render_options);
        if !rendered.is_empty() {
            eprint!("{rendered}");
        }
    }
    if action == "run" {
        return run_native(
            &report,
            &render_options,
            &compact_opts,
            work_profile,
            &options.limits,
        );
    }
    match render_options.format {
        DiagnosticFormat::Json => {
            println!("{}", work_profile.report_json(&report, &options.limits));
        }
        DiagnosticFormat::CompactJson => {
            println!("{}", render_compact_json(&report, &compact_opts, None));
        }
        DiagnosticFormat::Human | DiagnosticFormat::Short => {
            if let Some(cap) = &report.async_capacity_report {
                eprintln!(
                    "async capacity report: total_ram_upper_bound={} bytes (groups={} bytes, sync_stack={} bytes, entries={})",
                    cap.total_ram_upper_bound,
                    cap.static_groups_bytes,
                    cap.sync_stack_reserve_bytes,
                    cap.entries.len()
                );
            }
            if let Some(path) = report
                .artifacts
                .get("executable")
                .or_else(|| report.artifacts.get("wasm"))
            {
                println!("{}", path.display());
            } else {
                println!("{}: {}", input.display(), report.phase);
            }
        }
    }
    ExitCode::SUCCESS
}
fn run_native(
    report: &CompileReport,
    render_options: &RenderOptions,
    compact_opts: &CompactJsonOptions,
    work_profile: WorkProfile,
    limits: &zil_base::Limits,
) -> ExitCode {
    let compile_json = match render_options.format {
        DiagnosticFormat::Json => work_profile.report_json(report, limits),
        DiagnosticFormat::CompactJson => render_compact_json(report, compact_opts, None),
        DiagnosticFormat::Human | DiagnosticFormat::Short => String::new(),
    };
    let json = render_options.format.is_json();
    let Some(path) = report.artifacts.get("executable") else {
        return runtime_infrastructure(
            "E-RUN-ARTIFACT",
            "successful build omitted executable",
            render_options,
            Some(&compile_json),
        );
    };
    let status = if json {
        let output = match Command::new(path).stdin(Stdio::inherit()).output() {
            Ok(output) => output,
            Err(error) => {
                return runtime_infrastructure(
                    "E-RUN-EXEC",
                    &error.to_string(),
                    render_options,
                    Some(&compile_json),
                );
            }
        };
        let signal = signal(&output.status);
        println!(
            "{{\"compile\":{},\"run\":{{\"exit_code\":{},\"signal\":{},\"stdout\":{},\"stderr\":{}}}}}",
            compile_json,
            output
                .status
                .code()
                .map_or("null".into(), |code| code.to_string()),
            signal.map_or("null".into(), |signal| signal.to_string()),
            json_string(&String::from_utf8_lossy(&output.stdout)),
            json_string(&String::from_utf8_lossy(&output.stderr))
        );
        output.status
    } else {
        match Command::new(path).status() {
            Ok(status) => status,
            Err(error) => {
                return runtime_infrastructure(
                    "E-RUN-EXEC",
                    &error.to_string(),
                    render_options,
                    Some(&compile_json),
                );
            }
        }
    };
    let code = status
        .code()
        .unwrap_or_else(|| signal(&status).map_or(1, |signal| 128 + signal));
    ExitCode::from((code & 255) as u8)
}
fn signal(status: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}
fn runtime_infrastructure(
    code: &str,
    message: &str,
    render_options: &RenderOptions,
    compile: Option<&str>,
) -> ExitCode {
    let diagnostic = Diagnostic::new(Phase::Run, ResultCategory::InfraError, code, message, None);
    if render_options.format.is_json() {
        let result = format!(
            "{{\"status\":\"InfraError\",\"phase\":\"run\",\"diagnostics\":[{}],\"exit_code\":null}}",
            diagnostic.to_json()
        );
        if let Some(compile) = compile {
            println!("{{\"compile\":{compile},\"run\":{result}}}");
        } else {
            println!("{result}");
        }
    } else {
        let rendered =
            diag_render::render_diagnostics(&[diagnostic], &BTreeMap::new(), render_options);
        if !rendered.is_empty() {
            eprint!("{rendered}");
        }
    }
    ExitCode::from(2)
}
struct RunDirectory(PathBuf);
impl Drop for RunDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project_errors(
    errors: &[Diagnostic],
    render_options: &RenderOptions,
    work_profile: WorkProfile,
    limits: &zil_base::Limits,
) -> ExitCode {
    let status = errors
        .first()
        .map_or(ResultCategory::SafeReject, |error| error.category);
    match render_options.format {
        DiagnosticFormat::Json => {
            println!(
                "{}",
                work_profile.annotate_json(
                    &format!(
                        "{{\"status\":{},\"phase\":\"driver\",\"diagnostics\":[{}]}}",
                        json_string(status.as_str()),
                        errors
                            .iter()
                            .map(Diagnostic::to_json)
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                    limits
                )
            );
        }
        DiagnosticFormat::CompactJson => {
            let phase = errors.first().map_or(Phase::Driver, |error| error.phase);
            let report = CompileReport {
                status,
                phase,
                diagnostics: errors.to_vec(),
                warnings: Vec::new(),
                artifacts: BTreeMap::new(),
                input_fingerprint: Fingerprint::ZERO,
                seconds: 0.0,
                cache_hit: false,
                commands: Vec::new(),
                native_codegen: None,
                disk_cache: DiskCacheStatus::Disabled,
                query_events: Vec::new(),
                verification_runs: 0,
                verification_attempts: 0,
                candidate_rejections: 0,
                deployment_checks: 0,
                full_fallback_rebuilds: 0,
                prover_calls: 0,
                external_solver_invocations: 0,
                reused_typeck_fns: 0,
                total_typeck_fns: 0,
                reused_cert_fns: 0,
                incremental_reuse: Default::default(),
                fallback_reason: None,
                source_files: BTreeMap::new(),
                source_snapshots: BTreeMap::new(),
                async_capacity_report: None,
                wasm_receipt: None,
            };
            let compact_opts = CompactJsonOptions {
                max_diagnostics: render_options.max_diagnostics,
                context_lines: render_options.context_lines,
                is_partial: false,
            };
            println!("{}", render_compact_json(&report, &compact_opts, None));
        }
        DiagnosticFormat::Human | DiagnosticFormat::Short => {
            let rendered =
                diag_render::render_diagnostics(errors, &BTreeMap::new(), render_options);
            if !rendered.is_empty() {
                eprint!("{rendered}");
            }
        }
    }
    ExitCode::from(match status {
        ResultCategory::InfraError => 2,
        ResultCategory::Unsupported => 3,
        ResultCategory::ResourceLimit => 4,
        ResultCategory::Cancelled => 5,
        _ => 1,
    })
}

fn emit_failed_report(
    report: &CompileReport,
    render_options: &RenderOptions,
    work_profile: WorkProfile,
    limits: &zil_base::Limits,
) -> ExitCode {
    match render_options.format {
        DiagnosticFormat::Json => {
            println!("{}", work_profile.report_json(report, limits));
        }
        DiagnosticFormat::CompactJson => {
            let compact_opts = CompactJsonOptions {
                max_diagnostics: render_options.max_diagnostics,
                context_lines: render_options.context_lines,
                is_partial: false,
            };
            println!("{}", render_compact_json(report, &compact_opts, None));
        }
        DiagnosticFormat::Human | DiagnosticFormat::Short => {
            let rendered = diag_render::render_report(report, render_options);
            if !rendered.is_empty() {
                eprint!("{rendered}");
            }
        }
    }
    ExitCode::from(match report.status {
        ResultCategory::Unsupported => 3,
        ResultCategory::ResourceLimit => 4,
        ResultCategory::InfraError => 2,
        ResultCategory::Cancelled => 5,
        _ => 1,
    })
}

fn run_tests(
    root: &std::path::Path,
    options: &CompileOptions,
    work_profile: WorkProfile,
    timeout: Duration,
    render_options: &RenderOptions,
) -> ExitCode {
    let json = render_options.format.is_json();
    let Some(manifest) = &options.project else {
        return usage("zil test requires Zil.toml", json);
    };
    let mut sources = vec![root.to_path_buf()];
    sources.extend(manifest.tests.iter().cloned());
    let mut cases = Vec::new();
    for source in &sources {
        match zil_driver::discover_tests_report(source, options) {
            Ok(names) => cases.extend(names.into_iter().map(|name| (source.clone(), name))),
            Err(report) => {
                return emit_failed_report(&report, render_options, work_profile, &options.limits);
            }
        }
    }
    if cases.is_empty() {
        return project_errors(
            &[Diagnostic::error(
                Phase::Driver,
                "E-TEST-EMPTY",
                None,
                "no #[test] functions selected",
            )],
            render_options,
            work_profile,
            &options.limits,
        );
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory = env::temp_dir().join(format!("zil-test-{}-{nonce}", std::process::id()));
    if let Err(error) = std::fs::create_dir(&directory) {
        return runtime_infrastructure(
            "E-TEST-DIRECTORY",
            &error.to_string(),
            render_options,
            None,
        );
    }
    let _temporary = RunDirectory(directory.clone());
    let compact_opts = CompactJsonOptions {
        max_diagnostics: render_options.max_diagnostics,
        context_lines: render_options.context_lines,
        is_partial: false,
    };
    let mut passed = 0usize;
    let mut results = Vec::new();
    for (index, (source, name)) in cases.iter().enumerate() {
        let executable = directory.join(if cfg!(windows) {
            format!("test-{index}.exe")
        } else {
            format!("test-{index}")
        });
        let mut selected = options.clone();
        selected.test_harness = true;
        selected.entry = Some(name.clone());
        selected.output = Some(executable.clone());
        selected.stop_after = Stage::Build;
        let report = compile_path(source, &selected);
        let outcome = if report.status != ResultCategory::Success {
            if !json {
                if render_options.format == DiagnosticFormat::Human {
                    eprintln!("{}::{name}:", source.display());
                }
                let rendered = diag_render::render_report(&report, render_options);
                if !rendered.is_empty() {
                    eprint!("{rendered}");
                }
            }
            "compile-failed".to_owned()
        } else if let Some(path) = report.artifacts.get("executable") {
            if !json && !report.warnings.is_empty() {
                let rendered = diag_render::render_report(&report, render_options);
                if !rendered.is_empty() {
                    eprint!("{rendered}");
                }
            }
            let mut command = Command::new(path);
            command.stdin(Stdio::null());
            if json {
                command.stdout(Stdio::null()).stderr(Stdio::null());
            }
            match command.spawn() {
                Err(error) => {
                    if !json {
                        eprintln!("{}::{name}: {error}", source.display());
                    }
                    "spawn-failed".to_owned()
                }
                Ok(mut child) => {
                    let start = std::time::Instant::now();
                    loop {
                        match child.try_wait() {
                            Ok(Some(status)) => {
                                break if status.success() {
                                    "pass".to_owned()
                                } else {
                                    format!(
                                        "exit:{}",
                                        status.code().map_or_else(
                                            || "signal".to_owned(),
                                            |code| code.to_string()
                                        )
                                    )
                                };
                            }
                            Ok(None) if start.elapsed() >= timeout => {
                                let _ = child.kill();
                                let _ = child.wait();
                                break "timeout".to_owned();
                            }
                            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                            Err(error) => {
                                let _ = child.kill();
                                let _ = child.wait();
                                break format!("wait-failed:{error}");
                            }
                        }
                    }
                }
            }
        } else {
            "artifact-missing".to_owned()
        };
        if outcome == "pass" {
            passed += 1;
        }
        if !json {
            if outcome == "pass" {
                eprintln!("PASS {}::{name}", source.display());
            } else {
                eprintln!("FAIL {}::{name} ({outcome})", source.display());
            }
        }
        match render_options.format {
            DiagnosticFormat::CompactJson => {
                results.push(format!(
                    "{{\"source\":{},\"name\":{},\"outcome\":{},\"compile\":{}}}",
                    json_string(&source.to_string_lossy()),
                    json_string(name),
                    json_string(&outcome),
                    render_compact_json(&report, &compact_opts, None),
                ));
            }
            _ => {
                results.push(work_profile.annotate_json(&format!(
                    "{{\"source\":{},\"name\":{},\"outcome\":{},\"compile_status\":{},\"verification_runs\":{},\"diagnostics\":[{}]}}",
                    json_string(&source.to_string_lossy()),
                    json_string(name),
                    json_string(&outcome),
                    json_string(report.status.as_str()),
                    report.verification_runs,
                    report.diagnostics.iter().map(Diagnostic::to_json).collect::<Vec<_>>().join(",")
                ), &selected.limits));
            }
        }
    }
    match render_options.format {
        DiagnosticFormat::Json => {
            println!(
                "{}",
                work_profile.annotate_json(
                    &format!(
                        "{{\"status\":{},\"passed\":{passed},\"total\":{},\"tests\":[{}]}}",
                        json_string(if passed == cases.len() {
                            "Pass"
                        } else {
                            "Fail"
                        }),
                        cases.len(),
                        results.join(",")
                    ),
                    &options.limits
                )
            );
        }
        DiagnosticFormat::CompactJson => {
            println!(
                "{{\"status\":{},\"passed\":{passed},\"total\":{},\"tests\":[{}]}}",
                json_string(if passed == cases.len() {
                    "Pass"
                } else {
                    "Fail"
                }),
                cases.len(),
                results.join(",")
            );
        }
        DiagnosticFormat::Human | DiagnosticFormat::Short => {
            eprintln!("{passed}/{} tests passed", cases.len());
        }
    }
    if passed == cases.len() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(not(feature = "formal"))]
fn run_prove_cli(_args: &[String], json: bool) -> ExitCode {
    let diag = Diagnostic::unsupported(
        Phase::Driver,
        "zil prove requires the optional `formal` feature (rebuild zil-cli with `--features formal`)",
        None,
    );
    if json {
        println!(
            "{{\"status\":\"Unsupported\",\"phase\":\"driver\",\"diagnostics\":[{}]}}",
            diag.to_json()
        );
    } else {
        eprintln!("error[{}]: {}", diag.code, diag.message);
    }
    ExitCode::from(3)
}

#[cfg(feature = "formal")]
fn run_prove_cli(args: &[String], json: bool) -> ExitCode {
    let mut opts = ProveCliOptions::default();
    WorkProfile::default().apply(&mut opts.compile.limits);
    let mut target: Option<PathBuf> = None;
    let mut release_baseline_path: Option<PathBuf> = None;
    let mut solver_explicit = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--strict" => {
                opts.prove.strict = true;
                if !solver_explicit {
                    opts.prove.solver = SmtSolver::Cvc5;
                }
            }
            "--allow-empty-no-done" => {
                opts.prove.require_empty_catalog_done = false;
            }
            "--policy" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage(
                        "--policy requires auto|bounded|smt|lean|strict-hybrid|strict-lean",
                        json,
                    );
                };
                let Some(policy) = parse_proof_policy(val) else {
                    return usage(
                        "unknown --policy; expected auto|bounded|smt|lean|strict-hybrid|strict-lean",
                        json,
                    );
                };
                opts.prove.policy = Some(policy);
                if policy.is_strict() && !solver_explicit {
                    opts.prove.solver = SmtSolver::Cvc5;
                }
            }
            "--mode" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--mode requires runtime|bounded|smt|lean", json);
                };
                opts.prove.level = match val.as_str() {
                    "runtime" | "L1" => VerificationLevel::Runtime,
                    "bounded" | "L2" => VerificationLevel::Bounded,
                    "smt" | "L3" => VerificationLevel::Smt,
                    "lean" | "L4" => VerificationLevel::Lean,
                    _ => return usage("unknown --mode; expected runtime|bounded|smt|lean", json),
                };
            }
            "--bounded" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--bounded requires a positive integer depth", json);
                };
                let Ok(steps @ 1..=256) = val.parse::<usize>() else {
                    return usage("--bounded depth must be in 1..=256", json);
                };
                opts.prove.level = VerificationLevel::Bounded;
                opts.prove.bounded_steps = steps;
            }
            "--solver" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--solver requires z3 or cvc5", json);
                };
                solver_explicit = true;
                opts.prove.solver = match val.as_str() {
                    "z3" => SmtSolver::Z3,
                    "cvc5" => SmtSolver::Cvc5,
                    _ => return usage("unknown --solver; expected z3 or cvc5", json),
                };
            }
            "--export-lean" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--export-lean requires an output directory", json);
                };
                opts.prove.export_lean_dir = Some(PathBuf::from(val));
            }
            "--proof-cache" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--proof-cache requires a directory path", json);
                };
                opts.proof_cache_dir = Some(PathBuf::from(val));
            }
            "--target" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--target requires a target triple or alias", json);
                };
                match zil_base::ResolvedTarget::parse_cli(val) {
                    Ok(resolved) => opts.compile.target = resolved.to_profile(),
                    Err(err) => return unsupported_cli(&err.message, json),
                }
            }
            "--release-baseline" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return usage("--release-baseline requires a manifest file path", json);
                };
                release_baseline_path = Some(PathBuf::from(val));
            }
            other if other.starts_with('-') => {
                return usage(&format!("unknown option for zil prove: {other}"), json);
            }
            path_arg => {
                if target.is_some() {
                    return usage("zil prove takes exactly one input file", json);
                }
                target = Some(PathBuf::from(path_arg));
            }
        }
        i += 1;
    }

    let Some(path) = target else {
        return usage("zil prove requires a .zil file path", json);
    };

    let release_baseline = if let Some(baseline_path) = &release_baseline_path {
        let source_path_str = baseline_path.display().to_string();
        let raw_bytes = match std::fs::read(baseline_path) {
            Ok(b) => b,
            Err(e) => {
                let diag = Diagnostic::error(
                    Phase::Driver,
                    "E-PROVE-BASELINE-IO",
                    None,
                    format!("cannot read release baseline {source_path_str}: {e}"),
                );
                if json {
                    println!(
                        "{{\"status\":\"SafeReject\",\"phase\":\"driver\",\"baseline_source_path\":{},\"diagnostics\":[{}]}}",
                        json_string(&source_path_str),
                        diag.to_json()
                    );
                } else {
                    eprintln!("error[{}]: {}", diag.code, diag.message);
                }
                return ExitCode::from(1);
            }
        };
        let file_sha256 = Fingerprint::of(&raw_bytes).to_hex();
        let raw = match String::from_utf8(raw_bytes) {
            Ok(s) => s,
            Err(e) => {
                let diag = Diagnostic::error(
                    Phase::Driver,
                    "E-PROVE-BASELINE-PARSE",
                    None,
                    format!("invalid UTF-8 in release baseline {source_path_str}: {e}"),
                );
                if json {
                    println!(
                        "{{\"status\":\"SafeReject\",\"phase\":\"driver\",\"baseline_source_path\":{},\"baseline_sha256\":{},\"diagnostics\":[{}]}}",
                        json_string(&source_path_str),
                        json_string(&file_sha256),
                        diag.to_json()
                    );
                } else {
                    eprintln!("error[{}]: {}", diag.code, diag.message);
                }
                return ExitCode::from(1);
            }
        };
        let baseline = match ReleaseBaseline::from_json(&raw) {
            Ok(b) => b,
            Err(e) => {
                let diag = Diagnostic::error(
                    Phase::Driver,
                    "E-PROVE-BASELINE-PARSE",
                    None,
                    format!("invalid release baseline {source_path_str}: {e}"),
                );
                if json {
                    println!(
                        "{{\"status\":\"SafeReject\",\"phase\":\"driver\",\"baseline_source_path\":{},\"baseline_sha256\":{},\"diagnostics\":[{}]}}",
                        json_string(&source_path_str),
                        json_string(&file_sha256),
                        diag.to_json()
                    );
                } else {
                    eprintln!("error[{}]: {}", diag.code, diag.message);
                }
                return ExitCode::from(1);
            }
        };
        if let Err(v) = baseline.verify_integrity() {
            let diag = Diagnostic::error(
                Phase::Driver,
                "E-PROVE-BASELINE-INTEGRITY",
                None,
                format!(
                    "release baseline integrity check failed for {source_path_str}: {}",
                    v.to_json()
                ),
            );
            if json {
                println!(
                    "{{\"status\":\"SafeReject\",\"phase\":\"driver\",\"baseline_source_path\":{},\"baseline_sha256\":{},\"violation\":{},\"diagnostics\":[{}]}}",
                    json_string(&source_path_str),
                    json_string(&file_sha256),
                    v.to_json(),
                    diag.to_json()
                );
            } else {
                eprintln!("error[{}]: {}", diag.code, diag.message);
            }
            return ExitCode::from(1);
        }
        Some((baseline, source_path_str, file_sha256))
    } else {
        None
    };

    let report = prove_path(&path, &opts);
    let telemetry = zil_base::telemetry::InvocationCounts {
        prover_calls: report.prover_calls,
        external_solver_invocations: report.external_solver_invocations,
    };
    if let Some(proved) = &report.proved {
        let use_policy_verdict = opts.prove.policy.is_some();
        let verdict = if use_policy_verdict {
            proved.policy_verdict()
        } else {
            proved.verdict()
        };
        let target_pw = u32::from(opts.compile.target.pointer_width);
        let pw = if target_pw != 0 {
            target_pw
        } else {
            opts.prove.pointer_width
        };
        let reconciliation = release_baseline
            .as_ref()
            .map(|(baseline, src_path, file_sha256)| {
                let candidate = CandidateReleaseView::from_proved_module(proved, pw);
                let mut rec = reconcile_release_set(baseline, &candidate, true);
                rec.baseline_source_path = Some(src_path.clone());
                rec.baseline_sha256 = Some(file_sha256.clone());
                rec
            });

        if json {
            println!(
                "{}",
                render_prove_cli_json(
                    proved,
                    Some(report.verification_runs),
                    Some(telemetry),
                    use_policy_verdict,
                    reconciliation.as_ref(),
                )
            );
        } else {
            let l = &proved.trust_ledger;
            let m = &proved.metrics;
            let r = &proved.reuse_stats;
            println!(
                "zil prove [{} | policy={} | strict={}]: {}",
                proved.level.as_str(),
                proved.policy.as_str(),
                proved.strict,
                verdict.as_str()
            );
            println!(
                "  TrustLedger: kernel_lemmas={} smt_alethe_checked={} smt_trusted={} bounded={} lean={} unsafe={}/{} axioms={} stability_assumptions={} truncated={} unknown={} unsupported={} unproved={}",
                l.kernel_checked_lemmas.len(),
                l.smt_checked_proofs.len(),
                l.smt_trusted_vcs.len(),
                l.bounded_checks.len(),
                l.lean_checked_theorems.len(),
                l.unsafe_obligations.iter().filter(|u| u.proved).count(),
                l.unsafe_obligations.len(),
                l.axioms.len(),
                l.stability_assumptions.len(),
                l.count_by_status(ObligationStatus::Truncated),
                l.count_by_status(ObligationStatus::Unknown),
                l.count_by_status(ObligationStatus::Unsupported),
                l.count_by_status(ObligationStatus::Unproved),
            );
            let adapter_display = match m.verifier_adapter_loc {
                Some(n) => n.to_string(),
                None => "unmeasured(static-audit)".to_owned(),
            };
            println!(
                "  Metrics: program_loc={} spec_loc={} manual_proof_loc={} auto_proof_loc={} (vcs={} smt_lines={} lean_lines={}) alethe_steps={} kernel_steps={} adapter_loc={} unproved={} axioms={} prove_ms={}ms",
                m.program_loc,
                m.spec_loc,
                m.manual_proof_loc,
                m.auto_generated_proof_loc,
                m.generated_vc_count,
                m.generated_smt_lines,
                m.exported_lean_lines,
                m.alethe_proof_steps,
                m.kernel_proof_steps,
                adapter_display,
                m.unproved_obligations,
                m.trusted_axioms,
                m.prove_ms
            );
            println!(
                "  Telemetry: verification_runs={} prover_calls={} external_solver_invocations={}",
                report.verification_runs, report.prover_calls, report.external_solver_invocations
            );
            if r.vc_replayed_alethe > 0
                || r.vc_replayed_smt_trusted > 0
                || r.lean_replayed_receipts > 0
                || r.vc_replay_rejections > 0
                || r.vc_strict_trust_rejections > 0
                || r.lean_replay_rejections > 0
                || r.revoked_obligations > 0
                || opts.proof_cache_dir.is_some()
            {
                println!(
                    "  ProofReuse: fresh_vc={} replayed_alethe={} replayed_trusted={} uncovered={} replay_rejects={} strict_rejects={} lean_fresh={} lean_replayed={} lean_rejects={} revoked={}",
                    r.vc_fresh_solves,
                    r.vc_replayed_alethe,
                    r.vc_replayed_smt_trusted,
                    r.vc_uncovered,
                    r.vc_replay_rejections,
                    r.vc_strict_trust_rejections,
                    r.lean_fresh_runs,
                    r.lean_replayed_receipts,
                    r.lean_replay_rejections,
                    r.revoked_obligations,
                );
            }
            if let Some(rec) = &reconciliation {
                println!(
                    "  ReleaseReconciliation [{} | source={} | sha256={}]: authorized={} satisfied={}/{} violations={}",
                    rec.baseline_id,
                    rec.baseline_source_path.as_deref().unwrap_or("<in-memory>"),
                    rec.baseline_sha256.as_deref().unwrap_or("<none>"),
                    rec.authorized,
                    rec.satisfied_ids.len(),
                    rec.required_count,
                    rec.violations.len()
                );
                for v in &rec.violations {
                    eprintln!("  [RELEASE-BLOCK] {}: {}", v.kind_name(), v.to_json());
                }
            }
            println!("  BackendTrust: {}", l.compiler_backend_trust);
            if !report.sidecar_files.is_empty() {
                let paths: Vec<String> = report
                    .sidecar_files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                println!("  Sidecars: {}", paths.join(", "));
            }
            if !proved.exported_lean.is_empty() {
                println!(
                    "  LeanExport: {} theorem(s) exported",
                    proved.exported_lean.len()
                );
            }
            for a in &l.axioms {
                println!("  [AXIOM] {} ({}): {}", a.name, a.module, a.reason);
            }
            for s in &l.stability_assumptions {
                println!("  [STABLE] {} ({}): {}", s.function, s.scope, s.source);
            }
            for o in &l.obligations {
                if o.status.is_unproved_or_incomplete() && o.status != ObligationStatus::Failed {
                    eprintln!(
                        "  [{}] {} [{}]: {}",
                        o.status.as_str(),
                        o.name,
                        o.phase,
                        o.detail
                    );
                }
            }
            for f in &l.failures {
                eprintln!(
                    "  [FAIL] {} [{} | {}]: {}",
                    f.obligation,
                    f.phase,
                    f.kind.as_str(),
                    f.reason
                );
                if let Some(ce) = &f.counterexample {
                    eprintln!("    counterexample: {ce}");
                }
            }
        }
        if reconciliation.as_ref().is_some_and(|r| !r.authorized) {
            return ExitCode::from(1);
        }
        return match verdict {
            ProveVerdict::Proved
            | ProveVerdict::ProvedWithAssumptions
            | ProveVerdict::BoundedPass => ExitCode::SUCCESS,
            ProveVerdict::NoGoals
            | ProveVerdict::Incomplete
            | ProveVerdict::Refuted
            | ProveVerdict::CandidateCounterexample
            | ProveVerdict::SpecError
            | ProveVerdict::Cancelled
            | ProveVerdict::Stale
            | ProveVerdict::Failed => ExitCode::from(1),
        };
    }

    if json {
        let diags: Vec<String> = report.diagnostics.iter().map(Diagnostic::to_json).collect();
        println!(
            "{{\"status\":{},\"phase\":{},\"verification_runs\":{},\"prover_calls\":{},\"external_solver_invocations\":{},\"diagnostics\":[{}]}}",
            json_string(report.status.as_str()),
            json_string(report.phase.as_str()),
            report.verification_runs,
            report.prover_calls,
            report.external_solver_invocations,
            diags.join(",")
        );
    } else {
        for d in &report.diagnostics {
            eprintln!("error[{}]: {}", d.code, d.message);
        }
    }
    ExitCode::from(match report.status {
        ResultCategory::Unsupported => 3,
        ResultCategory::ResourceLimit => 4,
        ResultCategory::InfraError => 2,
        ResultCategory::Cancelled => 5,
        _ => 1,
    })
}
