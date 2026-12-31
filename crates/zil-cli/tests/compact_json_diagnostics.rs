use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use zil_base::{Fingerprint, Limits, ResultCategory};
use zil_driver::{
    CancellationToken, CompactJsonOptions, CompilationSession, CompileOptions, OverlayEntry,
    OverlayInputView, Stage, compile_path, render_compact_json,
};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zil-compact-json-int-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch directory");
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_obj(&self) -> &BTreeMap<String, JsonValue> {
        match self {
            Self::Object(map) => map,
            other => panic!("expected JSON object, got {other:?}"),
        }
    }

    fn as_arr(&self) -> &[JsonValue] {
        match self {
            Self::Array(items) => items,
            other => panic!("expected JSON array, got {other:?}"),
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Str(s) => s,
            other => panic!("expected JSON string, got {other:?}"),
        }
    }

    fn as_i64(&self) -> i64 {
        match self {
            Self::Int(n) => *n,
            other => panic!("expected JSON int, got {other:?}"),
        }
    }

    fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            other => panic!("expected JSON bool, got {other:?}"),
        }
    }

    fn field(&self, key: &str) -> &JsonValue {
        self.as_obj()
            .get(key)
            .unwrap_or_else(|| panic!("missing JSON key `{key}` in {self:?}"))
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse_all(input: &'a str) -> JsonValue {
        let mut parser = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        parser.skip_ws();
        let value = parser.parse_value();
        parser.skip_ws();
        assert_eq!(
            parser.pos,
            parser.bytes.len(),
            "trailing JSON characters at byte {}: {:?}",
            parser.pos,
            &input[parser.pos..]
        );
        value
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> JsonValue {
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => JsonValue::Str(self.parse_string()),
            Some(b't') => {
                assert!(self.bytes[self.pos..].starts_with(b"true"));
                self.pos += 4;
                JsonValue::Bool(true)
            }
            Some(b'f') => {
                assert!(self.bytes[self.pos..].starts_with(b"false"));
                self.pos += 5;
                JsonValue::Bool(false)
            }
            Some(b'n') => {
                assert!(self.bytes[self.pos..].starts_with(b"null"));
                self.pos += 4;
                JsonValue::Null
            }
            Some(b'-' | b'0'..=b'9') => self.parse_int(),
            other => panic!("unexpected JSON byte {other:?} at offset {}", self.pos),
        }
    }

    fn parse_object(&mut self) -> JsonValue {
        assert_eq!(self.bytes[self.pos], b'{');
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return JsonValue::Object(map);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string();
            self.skip_ws();
            assert_eq!(self.bytes[self.pos], b':');
            self.pos += 1;
            let value = self.parse_value();
            assert!(
                map.insert(key.clone(), value).is_none(),
                "duplicate JSON key `{key}`"
            );
            self.skip_ws();
            match self.bytes.get(self.pos).copied() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected `,` or `}}` at {}, got {other:?}", self.pos),
            }
        }
        JsonValue::Object(map)
    }

    fn parse_array(&mut self) -> JsonValue {
        assert_eq!(self.bytes[self.pos], b'[');
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return JsonValue::Array(items);
        }
        loop {
            items.push(self.parse_value());
            self.skip_ws();
            match self.bytes.get(self.pos).copied() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                other => panic!("expected `,` or `]` at {}, got {other:?}", self.pos),
            }
        }
        JsonValue::Array(items)
    }

    fn parse_string(&mut self) -> String {
        assert_eq!(self.bytes[self.pos], b'"');
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    self.pos += 1;
                    return out;
                }
                b'\\' => {
                    self.pos += 1;
                    match self.bytes[self.pos] {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(&self.bytes[self.pos + 1..self.pos + 5])
                                .unwrap();
                            let cp = u32::from_str_radix(hex, 16).unwrap();
                            out.push(char::from_u32(cp).unwrap());
                            self.pos += 4;
                        }
                        other => panic!("invalid JSON escape `\\{}`", other as char),
                    }
                    self.pos += 1;
                }
                0x00..=0x1f => panic!("unescaped control byte {b} in JSON string"),
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..]).unwrap();
                    let ch = rest.chars().next().unwrap();
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        panic!("unterminated JSON string");
    }

    fn parse_int(&mut self) -> JsonValue {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        JsonValue::Int(s.parse().unwrap())
    }
}

#[test]
fn fifty_one_file_thousand_function_project_compact_json_is_minimal_and_self_contained() {
    let dir = ScratchDir::new("fifty_one_files");

    // 50 library modules * 20 functions each = 1,000 functions.
    let mut main_src = String::new();
    for m in 0..50usize {
        let mut mod_src = String::new();
        for f in 0..20usize {
            let _ = writeln!(
                mod_src,
                "pub fn f_{m:02}_{f:02}(x: i32) -> i32 {{ return x + {}; }}",
                f + 1
            );
        }
        fs::write(dir.0.join(format!("mod_{m:02}.zil")), &mod_src).unwrap();
        let _ = writeln!(main_src, "import mod_{m:02};");
    }

    // 51st file / 1,001st function (`main`) with a single type mismatch.
    main_src.push_str("pub fn main() -> i32 {\n");
    main_src.push_str("    var total: i32 = 0;\n");
    for m in 0..50usize {
        let _ = writeln!(main_src, "    total = total + mod_{m:02}.f_{m:02}_00(1);");
    }
    main_src.push_str("    let bad: i32 = true;\n");
    main_src.push_str("    return total + bad;\n");
    main_src.push_str("}\n");

    let main_path = dir.0.join("main.zil");
    fs::write(&main_path, &main_src).unwrap();

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = compile_path(&main_path, &opts);

    assert_eq!(report.status, ResultCategory::SafeReject);
    assert_eq!(
        report.source_files.len(),
        51,
        "all 51 project files must be compiled"
    );
    assert_eq!(report.prover_calls, 0);
    assert_eq!(report.external_solver_invocations, 0);
    assert!(report.verification_runs <= 1);

    let full_json = report.to_json();
    let compact_json = render_compact_json(&report, &CompactJsonOptions::default(), None);

    eprintln!(
        "51-file/1001-fn benchmark: full_json={} bytes, compact_json={} bytes ({:.1}% reduction)",
        full_json.len(),
        compact_json.len(),
        (1.0 - (compact_json.len() as f64 / full_json.len() as f64)) * 100.0
    );

    assert!(
        !compact_json.contains('\n'),
        "compact JSON must be minified"
    );
    assert!(
        compact_json.len() * 2 < full_json.len(),
        "compact JSON ({} bytes) must be significantly smaller than full CompileReport JSON ({} bytes)",
        compact_json.len(),
        full_json.len()
    );

    for forbidden in [
        "query_events",
        "commands",
        "artifacts",
        "seconds",
        "native_codegen",
        "verification_runs",
        "incremental_reuse",
        "mod_00.zil",
        "mod_49.zil",
    ] {
        assert!(
            !compact_json.contains(forbidden),
            "compact JSON must omit `{forbidden}`: {compact_json}"
        );
    }

    let parsed = JsonParser::parse_all(&compact_json);
    assert_eq!(parsed.field("schema_version").as_i64(), 1);
    assert_eq!(parsed.field("status").as_str(), "safe-reject");
    assert_eq!(parsed.field("phase").as_str(), "types");
    assert_eq!(parsed.field("check_completeness").as_str(), "complete");
    assert!(!parsed.field("ok").as_bool());
    assert_eq!(parsed.field("total_diagnostics").as_i64(), 1);
    assert_eq!(parsed.field("returned_diagnostics").as_i64(), 1);
    assert!(!parsed.field("truncated").as_bool());

    let files = parsed.field("files").as_arr();
    assert_eq!(files.len(), 1, "only the single referenced file may appear");
    assert_eq!(files[0].field("id").as_i64(), 0);
    assert!(files[0].field("path").as_str().ends_with("main.zil"));
    assert_eq!(
        files[0].field("sha256").as_str(),
        Fingerprint::of(main_src.as_bytes()).to_hex()
    );

    let d0 = &parsed.field("diagnostics").as_arr()[0];
    assert_eq!(d0.field("code").as_str(), "E-TYPE-MISMATCH");
    assert_eq!(d0.field("severity").as_str(), "error");
    assert_eq!(d0.field("rule").as_str(), "type-mismatch");
    assert_eq!(d0.field("expected_type").as_str(), "i32");
    assert_eq!(d0.field("found_type").as_str(), "bool");

    let primary = d0.field("primary");
    assert_eq!(primary.field("file_id").as_i64(), 0);
    let true_offset = main_src.find("true").unwrap();
    assert_eq!(primary.field("byte_start").as_i64(), true_offset as i64);
    assert_eq!(primary.field("byte_end").as_i64(), (true_offset + 4) as i64);
    let ctx = primary.field("context").as_arr();
    assert!(
        ctx.iter().any(|entry| entry
            .field("text")
            .as_str()
            .contains("let bad: i32 = true;")),
        "primary context must show the offending line: {ctx:?}"
    );
}

#[test]
fn cross_module_type_error_references_two_files_and_emits_applicable_edit() {
    let dir = ScratchDir::new("cross_module");
    let helper_src = "pub fn take_ref(x: i32^) -> i32 {\n    return x.*;\n}\n";
    let main_src = "import helper;\npub fn main() -> i32 {\n    let v: i32 = 42;\n    return helper.take_ref(v);\n}\n";
    let unused_src = "pub fn extra() -> i32 { return 99; }\n";

    let helper_path = dir.0.join("helper.zil");
    let main_path = dir.0.join("main.zil");
    let unused_path = dir.0.join("unused.zil");
    fs::write(&helper_path, helper_src).unwrap();
    fs::write(&main_path, main_src).unwrap();
    fs::write(&unused_path, unused_src).unwrap();

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = compile_path(&main_path, &opts);
    assert_eq!(report.status, ResultCategory::SafeReject);
    assert_eq!(report.prover_calls, 0);
    assert_eq!(report.external_solver_invocations, 0);

    let compact_json = render_compact_json(&report, &CompactJsonOptions::default(), None);
    let parsed = JsonParser::parse_all(&compact_json);

    let files = parsed.field("files").as_arr();
    assert_eq!(
        files.len(),
        2,
        "cross-module call error must include both caller and callee files: {compact_json}"
    );
    assert!(files[0].field("path").as_str().ends_with("main.zil"));
    assert_eq!(
        files[0].field("sha256").as_str(),
        Fingerprint::of(main_src.as_bytes()).to_hex()
    );
    assert!(files[1].field("path").as_str().ends_with("helper.zil"));
    assert_eq!(
        files[1].field("sha256").as_str(),
        Fingerprint::of(helper_src.as_bytes()).to_hex()
    );

    let d0 = &parsed.field("diagnostics").as_arr()[0];
    assert_eq!(d0.field("code").as_str(), "E-TYPE-MISMATCH");
    assert_eq!(d0.field("reason").as_str(), "missing_shared_borrow");
    assert_eq!(d0.field("origin").as_str(), "root_cause");
    assert_eq!(d0.field("expected_type").as_str(), "i32^");
    assert_eq!(d0.field("found_type").as_str(), "i32");
    assert_eq!(d0.field("parameter_index").as_i64(), 0);
    assert_eq!(d0.field("parameter_name").as_str(), "x");
    assert_eq!(d0.field("constraint_source").as_str(), "call_argument");

    let primary = d0.field("primary");
    assert_eq!(primary.field("file_id").as_i64(), 0);
    assert_eq!(primary.field("line").as_i64(), 4);

    let related = d0.field("related").as_arr();
    assert!(
        related
            .iter()
            .any(|r| r.field("role").as_str() == "expected" && r.field("file_id").as_i64() == 1),
        "related locations must point into helper.zil (file_id 1): {related:?}"
    );

    let suggestions = d0.field("suggestions").as_arr();
    assert!(!suggestions.is_empty(), "expected borrow suggestion");
    let sug = &suggestions[0];
    assert_eq!(sug.field("id").as_str(), "insert-shared-borrow");
    assert_eq!(sug.field("applicability").as_str(), "needs_confirmation");
    let edit = &sug.field("edits").as_arr()[0];
    assert_eq!(edit.field("file_id").as_i64(), 0);
    assert_eq!(
        edit.field("file_sha256").as_str(),
        Fingerprint::of(main_src.as_bytes()).to_hex()
    );
    assert_eq!(edit.field("expected_text").as_str(), "");
    assert_eq!(edit.field("replacement").as_str(), "^");

    // Apply the suggested edit directly using its byte offsets and verify the project now passes.
    let byte_start = edit.field("byte_start").as_i64() as usize;
    let byte_end = edit.field("byte_end").as_i64() as usize;
    let mut patched = String::new();
    patched.push_str(&main_src[..byte_start]);
    patched.push_str(edit.field("replacement").as_str());
    patched.push_str(&main_src[byte_end..]);
    fs::write(&main_path, &patched).unwrap();

    let fixed_report = compile_path(&main_path, &opts);
    assert_eq!(fixed_report.status, ResultCategory::Success);
    assert_eq!(fixed_report.verification_runs, 1);
    let fixed_parsed = JsonParser::parse_all(&render_compact_json(
        &fixed_report,
        &CompactJsonOptions::default(),
        None,
    ));
    assert_eq!(fixed_parsed.field("status").as_str(), "success");
    assert_eq!(
        fixed_parsed.field("check_completeness").as_str(),
        "complete"
    );
    assert!(fixed_parsed.field("ok").as_bool());
    assert_eq!(fixed_parsed.field("total_diagnostics").as_i64(), 0);
    assert!(fixed_parsed.field("files").as_arr().is_empty());
}

#[test]
fn max_diagnostics_truncation_sets_counts_and_prunes_files() {
    let dir = ScratchDir::new("truncation");
    let mod_a = "pub fn a() -> i32 {\n    let x: i32 = true;\n    return x;\n}\n";
    let mod_b = "pub fn b() -> i32 {\n    let y: i32 = false;\n    return y;\n}\n";
    let main_src = "import mod_a;\nimport mod_b;\npub fn main() -> i32 {\n    let z: i32 = true;\n    return mod_a.a() + mod_b.b() + z;\n}\n";

    fs::write(dir.0.join("mod_a.zil"), mod_a).unwrap();
    fs::write(dir.0.join("mod_b.zil"), mod_b).unwrap();
    let main_path = dir.0.join("main.zil");
    fs::write(&main_path, main_src).unwrap();

    let report = compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(report.status, ResultCategory::SafeReject);

    let full = JsonParser::parse_all(&render_compact_json(
        &report,
        &CompactJsonOptions::default(),
        None,
    ));
    let total = full.field("total_diagnostics").as_i64();
    assert!(
        total >= 3,
        "expected at least 3 diagnostics across modules, got {total}"
    );
    assert_eq!(full.field("returned_diagnostics").as_i64(), total);
    assert!(!full.field("truncated").as_bool());

    let trunc = JsonParser::parse_all(&render_compact_json(
        &report,
        &CompactJsonOptions {
            max_diagnostics: Some(1),
            ..CompactJsonOptions::default()
        },
        None,
    ));
    assert_eq!(trunc.field("total_diagnostics").as_i64(), total);
    assert_eq!(trunc.field("returned_diagnostics").as_i64(), 1);
    assert!(trunc.field("truncated").as_bool());
    assert_eq!(trunc.field("diagnostics").as_arr().len(), 1);
    assert_eq!(
        trunc.field("files").as_arr().len(),
        1,
        "truncated report must only include files referenced by returned diagnostics"
    );

    let zero = JsonParser::parse_all(&render_compact_json(
        &report,
        &CompactJsonOptions {
            max_diagnostics: Some(0),
            ..CompactJsonOptions::default()
        },
        None,
    ));
    assert_eq!(zero.field("total_diagnostics").as_i64(), total);
    assert_eq!(zero.field("returned_diagnostics").as_i64(), 0);
    assert!(zero.field("truncated").as_bool());
    assert!(zero.field("files").as_arr().is_empty());
    assert!(zero.field("diagnostics").as_arr().is_empty());
}

#[test]
fn cancelled_resource_limit_and_partial_reports_never_report_ok() {
    let dir = ScratchDir::new("completeness");
    let main_path = dir.0.join("main.zil");
    fs::write(
        &main_path,
        "pub fn main() -> i32 {\n    let a: i32 = 1;\n    let b: i32 = 2;\n    return a + b;\n}\n",
    )
    .unwrap();

    // 1. Cancelled compilation.
    let cancel_token = CancellationToken::new();
    cancel_token.cancel();
    let cancelled_report = compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            cancellation: cancel_token,
            ..CompileOptions::default()
        },
    );
    assert_eq!(cancelled_report.status, ResultCategory::Cancelled);
    let cancelled = JsonParser::parse_all(&render_compact_json(
        &cancelled_report,
        &CompactJsonOptions::default(),
        None,
    ));
    assert_eq!(cancelled.field("status").as_str(), "cancelled");
    assert_eq!(cancelled.field("check_completeness").as_str(), "cancelled");
    assert!(!cancelled.field("ok").as_bool());

    // 2. Resource-limit compilation.
    let limit_report = compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            limits: Limits {
                max_tokens: 4,
                ..Limits::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(limit_report.status, ResultCategory::ResourceLimit);
    let limited = JsonParser::parse_all(&render_compact_json(
        &limit_report,
        &CompactJsonOptions::default(),
        None,
    ));
    assert_eq!(limited.field("status").as_str(), "resource-limit");
    assert_eq!(
        limited.field("check_completeness").as_str(),
        "resource_limit"
    );
    assert!(!limited.field("ok").as_bool());

    // 3. Partial flag on an otherwise clean Success report must report partial & ok: false.
    let clean_report = compile_path(
        &main_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(clean_report.status, ResultCategory::Success);
    assert_eq!(clean_report.verification_runs, 1);

    let partial = JsonParser::parse_all(&render_compact_json(
        &clean_report,
        &CompactJsonOptions {
            is_partial: true,
            ..CompactJsonOptions::default()
        },
        None,
    ));
    assert_eq!(partial.field("status").as_str(), "success");
    assert_eq!(partial.field("check_completeness").as_str(), "partial");
    assert!(!partial.field("ok").as_bool());

    let complete = JsonParser::parse_all(&render_compact_json(
        &clean_report,
        &CompactJsonOptions::default(),
        None,
    ));
    assert_eq!(complete.field("status").as_str(), "success");
    assert_eq!(complete.field("check_completeness").as_str(), "complete");
    assert!(complete.field("ok").as_bool());
}

#[test]
fn source_overrides_unsaved_buffer_produces_override_sha256_and_context() {
    let dir = ScratchDir::new("unsaved_override");
    let main_path = dir.0.join("main.zil");
    let disk_src = "pub fn main() -> i32 {\n    return 42;\n}\n";
    let unsaved_src =
        "pub fn main() -> i32 {\n    let unsaved_val: i32 = true;\n    return unsaved_val;\n}\n";
    fs::write(&main_path, disk_src).unwrap();

    let view = OverlayInputView::with_disk_fallback(
        1,
        [(main_path.clone(), OverlayEntry::text(unsaved_src, Some(1)))],
    );
    let mut session = CompilationSession::new();
    let diag_report = session.diagnose(
        &main_path,
        &view,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(diag_report.report.status, ResultCategory::SafeReject);

    // Supply a non-canonical override key (with `.` segment) to verify canonical path matching.
    let mut overrides = BTreeMap::new();
    overrides.insert(dir.0.join(".").join("main.zil"), unsaved_src.to_owned());

    let compact_json = render_compact_json(
        &diag_report.report,
        &CompactJsonOptions::default(),
        Some(&overrides),
    );
    let parsed = JsonParser::parse_all(&compact_json);

    assert_eq!(fs::read_to_string(&main_path).unwrap(), disk_src);
    let files = parsed.field("files").as_arr();
    assert_eq!(files.len(), 1);
    let expected_sha = Fingerprint::of(unsaved_src.as_bytes()).to_hex();
    let disk_sha = Fingerprint::of(disk_src.as_bytes()).to_hex();
    assert_eq!(files[0].field("sha256").as_str(), expected_sha);
    assert_ne!(files[0].field("sha256").as_str(), disk_sha);

    let d0 = &parsed.field("diagnostics").as_arr()[0];
    let primary = d0.field("primary");
    let true_offset = unsaved_src.find("true").unwrap();
    assert_eq!(primary.field("byte_start").as_i64(), true_offset as i64);
    assert_eq!(primary.field("byte_end").as_i64(), (true_offset + 4) as i64);
    assert_eq!(primary.field("line").as_i64(), 2);
    let ctx = primary.field("context").as_arr();
    assert!(
        ctx.iter().any(|c| c
            .field("text")
            .as_str()
            .contains("let unsaved_val: i32 = true;")),
        "context must reflect unsaved buffer text: {ctx:?}"
    );
}

#[test]
fn compact_json_output_is_byte_identical_across_independent_runs() {
    let dir = ScratchDir::new("determinism");
    let helper_src = "pub fn need_ref(v: i32^) -> i32 { return v.*; }\n";
    let main_src = "import helper;\npub fn main() -> i32 {\n    let a: i32 = 1;\n    let b: i32 = true;\n    return helper.need_ref(a) + b;\n}\n";
    fs::write(dir.0.join("helper.zil"), helper_src).unwrap();
    let main_path = dir.0.join("main.zil");
    fs::write(&main_path, main_src).unwrap();

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let compact_opts = CompactJsonOptions::default();

    let report_1 = compile_path(&main_path, &opts);
    let json_1 = render_compact_json(&report_1, &compact_opts, None);

    let report_2 = compile_path(&main_path, &opts);
    let json_2 = render_compact_json(&report_2, &compact_opts, None);

    assert_eq!(
        json_1, json_2,
        "two independent runs must produce byte-identical compact JSON"
    );
    let parsed = JsonParser::parse_all(&json_1);
    assert_eq!(parsed.field("status").as_str(), "safe-reject");
    assert_eq!(parsed.field("files").as_arr().len(), 2);
}

#[test]
fn cli_check_compact_json_flag_emits_valid_minified_schema() {
    use std::process::Command;

    let dir = ScratchDir::new("cli_subprocess");
    let ok_path = dir.0.join("ok.zil");
    fs::write(&ok_path, "pub fn main() -> i32 { return 7; }\n").unwrap();

    let bin = env!("CARGO_BIN_EXE_zil");

    // 1. Complete clean check -> exit 0, ok: true, check_completeness: "complete".
    let ok_out = Command::new(bin)
        .args([
            "check",
            ok_path.to_str().unwrap(),
            "--diagnostic-format",
            "compact-json",
        ])
        .output()
        .expect("run zil check compact-json on valid file");
    assert!(ok_out.status.success(), "{ok_out:?}");
    let ok_stdout = String::from_utf8(ok_out.stdout).unwrap();
    let ok_line = ok_stdout.trim_end_matches('\n');
    assert!(!ok_line.contains('\n'), "must be single-line minified JSON");
    let ok_parsed = JsonParser::parse_all(ok_line);
    assert_eq!(ok_parsed.field("schema_version").as_i64(), 1);
    assert_eq!(ok_parsed.field("status").as_str(), "success");
    assert_eq!(ok_parsed.field("check_completeness").as_str(), "complete");
    assert!(ok_parsed.field("ok").as_bool());
    assert!(ok_parsed.field("files").as_arr().is_empty());

    // 2. Partial check (`--stop-after types`) -> check_completeness: "partial", ok: false.
    let partial_out = Command::new(bin)
        .args([
            "check",
            ok_path.to_str().unwrap(),
            "--stop-after",
            "types",
            "--diagnostic-format",
            "compact-json",
        ])
        .output()
        .expect("run zil check --stop-after types compact-json");
    assert!(partial_out.status.success(), "{partial_out:?}");
    let partial_stdout = String::from_utf8(partial_out.stdout).unwrap();
    let partial_parsed = JsonParser::parse_all(partial_stdout.trim_end_matches('\n'));
    assert_eq!(
        partial_parsed.field("check_completeness").as_str(),
        "partial"
    );
    assert!(!partial_parsed.field("ok").as_bool());

    // 3. Multi-error file with `--max-diagnostics 1` -> exit 1, truncated: true, returned_diagnostics: 1.
    let bad_path = dir.0.join("bad.zil");
    let bad_src = "pub fn main() -> i32 {\n    let a: i32 = true;\n    let b: i32 = false;\n    return a + b;\n}\n";
    fs::write(&bad_path, bad_src).unwrap();
    let bad_out = Command::new(bin)
        .args([
            "check",
            bad_path.to_str().unwrap(),
            "--diagnostic-format",
            "compact-json",
            "--max-diagnostics",
            "1",
            "--context-lines",
            "1",
        ])
        .output()
        .expect("run zil check compact-json on invalid file");
    assert_eq!(bad_out.status.code(), Some(1), "{bad_out:?}");
    let bad_stdout = String::from_utf8(bad_out.stdout).unwrap();
    let bad_parsed = JsonParser::parse_all(bad_stdout.trim_end_matches('\n'));
    assert_eq!(bad_parsed.field("status").as_str(), "safe-reject");
    assert_eq!(bad_parsed.field("check_completeness").as_str(), "complete");
    assert!(!bad_parsed.field("ok").as_bool());
    assert_eq!(bad_parsed.field("returned_diagnostics").as_i64(), 1);
    assert!(bad_parsed.field("total_diagnostics").as_i64() >= 2);
    assert!(bad_parsed.field("truncated").as_bool());
    assert_eq!(bad_parsed.field("files").as_arr().len(), 1);
    assert_eq!(
        bad_parsed.field("files").as_arr()[0]
            .field("sha256")
            .as_str(),
        Fingerprint::of(bad_src.as_bytes()).to_hex()
    );
}

#[test]
fn compact_json_uses_immutable_compile_snapshot_across_overwrite_delete_and_rejects_stale_edits() {
    let dir = ScratchDir::new("p0_snapshot_consistency");
    let helper_old = "pub fn read(x: i32^) -> i32 { return x.*; }\n";
    let main_old = "import helper;\npub fn main() -> i32 {\n    let a: i32 = 1;\n    let b = a^;\n    return helper.read(a);\n}\n";
    let main_new = "import helper;\npub fn main() -> i32 {\n    let a: i32 = 1;\n    let b = a^;\n    return helper.read(b);\n}\n";
    assert_eq!(
        main_old.len(),
        main_new.len(),
        "must test equal-length replacement"
    );
    let helper_new = "pub fn read(z: bool) -> i32 { return 0; }\n";

    let helper_path = dir.0.join("helper.zil");
    let main_path = dir.0.join("main.zil");
    fs::write(&helper_path, helper_old).unwrap();
    fs::write(&main_path, main_old).unwrap();

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = compile_path(&main_path, &opts);
    assert_eq!(report.status, ResultCategory::SafeReject);

    // Immediately overwrite both files on disk BEFORE rendering compact-json.
    fs::write(&main_path, main_new).unwrap();
    fs::write(&helper_path, helper_new).unwrap();

    let compact_after_edit = render_compact_json(&report, &CompactJsonOptions::default(), None);
    let parsed = JsonParser::parse_all(&compact_after_edit);

    let files = parsed.field("files").as_arr();
    assert_eq!(files.len(), 2, "must reference main + helper only");
    let main_entry = files
        .iter()
        .find(|f| f.field("path").as_str().ends_with("main.zil"))
        .expect("main.zil entry");
    let helper_entry = files
        .iter()
        .find(|f| f.field("path").as_str().ends_with("helper.zil"))
        .expect("helper.zil entry");

    let old_main_sha = Fingerprint::of(main_old.as_bytes()).to_hex();
    let new_main_sha = Fingerprint::of(main_new.as_bytes()).to_hex();
    let old_helper_sha = Fingerprint::of(helper_old.as_bytes()).to_hex();
    assert_ne!(old_main_sha, new_main_sha);
    assert_eq!(
        main_entry.field("sha256").as_str(),
        old_main_sha,
        "compact-json must report SHA-256 of the compiled snapshot, NEVER the newer disk file"
    );
    assert_eq!(
        helper_entry.field("sha256").as_str(),
        old_helper_sha,
        "dependency SHA-256 must come from the compiled snapshot"
    );

    let diag = &parsed.field("diagnostics").as_arr()[0];
    let primary_ctx = diag.field("primary").field("context").as_arr();
    assert!(
        primary_ctx
            .iter()
            .any(|l| l.field("text").as_str().contains("helper.read(a)")),
        "primary context must match compiled snapshot: {primary_ctx:?}"
    );
    assert!(
        !primary_ctx
            .iter()
            .any(|l| l.field("text").as_str().contains("helper.read(b)")),
        "newer disk content must never leak into diagnostic context: {primary_ctx:?}"
    );

    // Suggestion edit must carry the OLD snapshot hash, so verifying it against the current
    // disk file (`new_main_sha`) cleanly rejects the stale edit!
    let sug = &diag.field("suggestions").as_arr()[0];
    let edit = &sug.field("edits").as_arr()[0];
    assert_eq!(edit.field("file_sha256").as_str(), old_main_sha);
    assert_ne!(
        edit.field("file_sha256").as_str(),
        new_main_sha,
        "stale edit check must detect hash mismatch against updated disk file"
    );

    // Deleting both files from disk must still produce byte-identical compact-json.
    fs::remove_file(&main_path).unwrap();
    fs::remove_file(&helper_path).unwrap();
    let compact_after_delete = render_compact_json(&report, &CompactJsonOptions::default(), None);
    assert_eq!(
        compact_after_edit, compact_after_delete,
        "deleting files after compile must not alter compact-json output"
    );

    // Report stripped of source_snapshots must NEVER re-read disk and MUST revoke edits.
    fs::write(&main_path, main_new).unwrap();
    let mut stripped = report.clone();
    stripped.source_snapshots.clear();
    let stripped_json = render_compact_json(&stripped, &CompactJsonOptions::default(), None);
    let stripped_parsed = JsonParser::parse_all(&stripped_json);
    for f in stripped_parsed.field("files").as_arr() {
        assert_eq!(
            f.field("sha256"),
            &JsonValue::Null,
            "missing snapshot must never fabricate sha256 from current disk"
        );
    }
    let stripped_sug = &stripped_parsed.field("diagnostics").as_arr()[0]
        .field("suggestions")
        .as_arr()[0];
    assert_eq!(
        stripped_sug.field("applicability").as_str(),
        "explain_only",
        "missing snapshot must downgrade suggestion applicability"
    );
    assert!(
        stripped_sug.field("edits").as_arr().is_empty(),
        "missing snapshot must revoke machine edits"
    );
}

#[test]
fn compact_json_long_line_windows_around_error_column_with_mapping() {
    let dir = ScratchDir::new("long_line_window");
    let pad = " ".repeat(310);
    let src =
        format!("pub fn main() -> i32 {{\n{pad}let bad_val: i32 = true;\n    return 0;\n}}\n");
    let path = dir.0.join("long.zil");
    fs::write(&path, &src).unwrap();

    let report = compile_path(
        &path,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(report.status, ResultCategory::SafeReject);

    let json = render_compact_json(&report, &CompactJsonOptions::default(), None);
    let parsed = JsonParser::parse_all(&json);
    let diag = &parsed.field("diagnostics").as_arr()[0];
    let primary = diag.field("primary");
    let err_col = primary.field("col").as_i64();
    assert!(err_col > 300, "expected error past col 300, got {err_col}");

    let err_ctx = primary
        .field("context")
        .as_arr()
        .iter()
        .find(|c| c.field("line").as_i64() == 2)
        .expect("context entry for line 2");
    let text = err_ctx.field("text").as_str();
    assert!(
        text.contains("true"),
        "windowed long-line context must include actual error token `true`: {text}"
    );
    assert!(
        err_ctx.field("truncated").as_bool(),
        "long line must advertise truncated: true"
    );
    let col_start = err_ctx.field("col_start").as_i64();
    let col_end = err_ctx.field("col_end").as_i64();
    assert!(
        col_start <= err_col && err_col <= col_end,
        "error col {err_col} must lie inside [{col_start}, {col_end}]"
    );
    assert!(
        err_ctx.field("line_length").as_i64() > 320,
        "line_length must report full original line length"
    );
}

#[test]
fn compact_json_old_report_with_newer_overlay_override_preserves_old_snapshot_and_rejects_stale_patch()
 {
    let dir = ScratchDir::new("cross_version_overlay_override");
    let main_path = dir.0.join("main.zil");
    let v1_src = "fn read(x: i32^) -> i32 { return x.*; }\npub fn main() -> i32 {\n    let a = 1;\n    let b = a^;\n    return read(a);\n}\n";
    let v2_src = "fn read(x: i32^) -> i32 { return x.*; }\npub fn main() -> i32 {\n    let a = 1;\n    let b = a^;\n    return read(b);\n}\n";
    assert_eq!(v1_src.len(), v2_src.len(), "equal-length overlay edit");
    fs::write(&main_path, v1_src).unwrap();

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let mut session = CompilationSession::new();

    // Version 1 overlay: `read(a)` fails with missing shared borrow suggestion.
    let view_v1 = OverlayInputView::with_disk_fallback(
        1,
        [(main_path.clone(), OverlayEntry::text(v1_src, Some(1)))],
    );
    let rep_v1 = session.diagnose(&main_path, &view_v1, &opts);
    assert_eq!(rep_v1.report.status, ResultCategory::SafeReject);

    // Version 2 overlay on the same CompilationSession: `read(b)` succeeds cleanly.
    let view_v2 = OverlayInputView::with_disk_fallback(
        2,
        [(main_path.clone(), OverlayEntry::text(v2_src, Some(2)))],
    );
    let rep_v2 = session.diagnose(&main_path, &view_v2, &opts);
    assert_eq!(rep_v2.report.status, ResultCategory::Success);

    let sha_v1 = Fingerprint::of(v1_src.as_bytes()).to_hex();
    let sha_v2 = Fingerprint::of(v2_src.as_bytes()).to_hex();
    assert_ne!(sha_v1, sha_v2);

    // 1. Render v1 report while caller passes v2 as external source_overrides.
    // Must NEVER adopt v2's hash or context; old snapshot must win so v2 rejects the stale edit.
    let mut overrides_v2 = BTreeMap::new();
    overrides_v2.insert(main_path.clone(), v2_src.to_owned());
    let json_with_v2 = render_compact_json(
        &rep_v1.report,
        &CompactJsonOptions::default(),
        Some(&overrides_v2),
    );
    let parsed = JsonParser::parse_all(&json_with_v2);
    let files = parsed.field("files").as_arr();
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].field("sha256").as_str(),
        sha_v1,
        "external v2 override must never overwrite compile-time v1 snapshot hash"
    );
    assert_ne!(files[0].field("sha256").as_str(), sha_v2);

    let d0 = &parsed.field("diagnostics").as_arr()[0];
    let ctx = d0.field("primary").field("context").as_arr();
    assert!(
        ctx.iter()
            .any(|c| c.field("text").as_str().contains("return read(a);")),
        "context must stay on compile-time v1 snapshot: {ctx:?}"
    );
    assert!(
        !ctx.iter()
            .any(|c| c.field("text").as_str().contains("return read(b);")),
        "v2 override must never leak into v1 diagnostic context: {ctx:?}"
    );
    let sug = &d0.field("suggestions").as_arr()[0];
    let edits = sug.field("edits").as_arr();
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].field("file_sha256").as_str(),
        sha_v1,
        "edit hash must bind to v1 snapshot so applying against v2 is rejected"
    );
    assert_ne!(edits[0].field("file_sha256").as_str(), sha_v2);

    // 2. Clear trusted compile-time snapshots and pass external v2 overrides:
    // display context may use external override, but edits MUST be revoked!
    let mut cleared = rep_v1.report.clone();
    cleared.source_snapshots.clear();
    let cleared_json = render_compact_json(
        &cleared,
        &CompactJsonOptions::default(),
        Some(&overrides_v2),
    );
    let cleared_parsed = JsonParser::parse_all(&cleared_json);
    let cleared_d0 = &cleared_parsed.field("diagnostics").as_arr()[0];
    let cleared_sug = &cleared_d0.field("suggestions").as_arr()[0];
    assert_eq!(
        cleared_sug.field("applicability").as_str(),
        "explain_only",
        "missing trusted snapshot must downgrade suggestion even when external overrides exist"
    );
    assert!(
        cleared_sug.field("edits").as_arr().is_empty(),
        "missing trusted snapshot must revoke edits even when external overrides exist"
    );
    // Display fallback via external override still works for non-edit context.
    assert!(
        !cleared_d0
            .field("primary")
            .field("context")
            .as_arr()
            .is_empty(),
        "external override should still supply display context when snapshot is absent"
    );
}

#[test]
fn region_mismatch_compact_json_preserves_structured_contract() {
    let dir = ScratchDir::new("region_mismatch_scopes");
    let src = "\
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid(u: Ui@) -> El<@_> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
";
    let main_path = dir.0.join("region_mismatch.zil");
    fs::write(&main_path, src).unwrap();

    let report = compile_path(&main_path, &CompileOptions::default());
    assert_eq!(report.status, ResultCategory::SafeReject);

    let compact_json = render_compact_json(&report, &CompactJsonOptions::default(), None);
    let parsed = JsonParser::parse_all(&compact_json);
    assert_eq!(parsed.field("schema_version").as_i64(), 1);
    assert_eq!(parsed.field("status").as_str(), "safe-reject");
    assert_eq!(parsed.field("phase").as_str(), "types");
    assert_eq!(parsed.field("check_completeness").as_str(), "complete");
    assert!(!parsed.field("ok").as_bool());

    let d0 = &parsed.field("diagnostics").as_arr()[0];
    assert_eq!(d0.field("code").as_str(), "E-TYPE-MISMATCH");
    assert_eq!(d0.field("rule").as_str(), "type-mismatch");
    assert_eq!(d0.field("reason").as_str(), "scope_mismatch");
    assert_eq!(d0.field("expected_type").as_str(), "El<@_>");
    assert_eq!(d0.field("found_type").as_str(), "El<@u>");
    assert_eq!(d0.field("constraint_source").as_str(), "function_return");
    assert!(
        d0.field("message")
            .as_str()
            .contains("expected `El<@_>`, found `El<@u>`"),
        "unexpected message: {}",
        d0.field("message").as_str()
    );

    let related = d0.field("related").as_arr();
    assert!(
        related.iter().any(|r| {
            r.field("role").as_str() == "expected" && r.field("message").as_str().contains("El<@_>")
        }),
        "expected return-type related entry: {related:?}"
    );
    assert!(
        related.iter().any(|r| {
            r.field("role").as_str() == "input"
                && r.field("message").as_str().contains("parameter `u`")
        }),
        "expected parameter scope related entry: {related:?}"
    );

    let notes = d0.field("notes").as_arr();
    assert!(
        notes
            .iter()
            .any(|n| n.as_str().contains("@_") && n.as_str().contains("@u")),
        "expected wildcard scope explanation note: {notes:?}"
    );

    let suggestions = d0.field("suggestions").as_arr();
    assert_eq!(
        suggestions.len(),
        1,
        "expected one suggestion: {suggestions:?}"
    );
    let sug = &suggestions[0];
    assert_eq!(sug.field("id").as_str(), "bind-explicit-scope-param");
    assert_eq!(sug.field("applicability").as_str(), "explain_only");
    assert!(sug.field("edits").as_arr().is_empty());
    assert!(
        sug.field("message")
            .as_str()
            .contains("fn kid<@r>(u: Ui@r) -> El<@r>"),
        "unexpected suggestion message: {}",
        sug.field("message").as_str()
    );
}
