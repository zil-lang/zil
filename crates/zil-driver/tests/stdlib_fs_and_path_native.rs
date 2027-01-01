//! Dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when enabled)
//! native execution tests for extended `std.fs` directory/metadata/rename APIs
//! and the canonical embedded `std.path` module.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-stdlib-fs-path-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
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

fn build_and_run_dual(dir: &Path, tag: &str, entry: &Path) -> (i32, Vec<u8>, Vec<u8>) {
    let mut expected: Option<(i32, Vec<u8>, Vec<u8>)> = None;
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("bin-{tag}-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));

        let code = out.status.code().unwrap_or(-1);
        if let Some((prev_code, ref prev_stdout, ref prev_stderr)) = expected {
            assert_eq!(
                code,
                prev_code,
                "exit code mismatch for {} on {label}",
                entry.display()
            );
            assert_eq!(
                out.stdout,
                *prev_stdout,
                "stdout mismatch for {} on {label}",
                entry.display()
            );
            assert_eq!(
                out.stderr,
                *prev_stderr,
                "stderr mismatch for {} on {label}",
                entry.display()
            );
        } else {
            expected = Some((code, out.stdout, out.stderr));
        }
    }
    expected.expect("at least one backend ran")
}

#[test]
fn std_fs_dir_metadata_rename_and_read_dir_execute_natively() {
    let dir = temp_dir("fs-dir-meta");
    let work_root = dir.join("work");
    let work_root_str = work_root.to_str().expect("utf8 path").replace('\\', "/");

    let long_name = if cfg!(target_os = "windows") {
        "long_entry_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789"
    } else {
        "long_entry_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_0123456789_012345"
    };
    let dev_null_check = if cfg!(unix) {
        r#"
    // Special device file (/dev/null) is neither regular file nor directory.
    let dev_null_meta = fs.metadata("/dev/null")!;
    if dev_null_meta.is_dir || dev_null_meta.is_file { return 34; }
    if fs.is_dir("/dev/null") || fs.is_file("/dev/null") { return 35; }
"#
    } else {
        ""
    };

    let src = format!(
        r#"
import std.fs;
import std.io;
import std.path;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {{
    if a.len() != b.len() {{ return false; }}
    var i: i64 = 0;
    while i < a.len() {{
        if a[i] != b[i] {{ return false; }}
        i += 1;
    }}
    return true;
}}

fn main() -> i32!io.Error {{
    let root = "{work_root_str}";

    // Clean start: root does not exist yet.
    if fs.exists(root) {{ return 1; }}
    if fs.is_dir(root) {{ return 2; }}
    if fs.is_file(root) {{ return 3; }}

    // 1. mkdir + metadata checks.
    fs.mkdir(root)!;
    if !fs.exists(root) {{ return 4; }}
    if !fs.is_dir(root) {{ return 5; }}
    if fs.is_file(root) {{ return 6; }}
    let root_meta = fs.metadata(root)!;
    if !root_meta.is_dir || root_meta.is_file {{ return 7; }}

    // Duplicate mkdir must fail.
    fs.mkdir(root) match {{
        .ok(_) => {{ return 8; }},
        .err(_) => {{}}
    }};

    // 2. mkdir_all nested, trailing slash, repeated slashes, and idempotency.
    let nested = path.join(root, "a//b/c/")!;
    fs.mkdir_all(nested.as_slice())!;
    let nested_clean = path.normalize(nested.as_slice())!;
    if !fs.is_dir(nested_clean.as_slice()) {{ return 9; }}
    // Idempotent mkdir_all on existing directory and root "/".
    fs.mkdir_all(nested_clean.as_slice())!;
    fs.mkdir_all("/")!;

    // 3. read_dir on empty directory skips "." and "..".
    let empty_entries = fs.read_dir(nested_clean.as_slice())!;
    if empty_entries.len() != 0 {{ return 10; }}

    // 4. write_bytes + metadata / is_file / is_dir / file_size.
    let f_empty = path.join(nested_clean.as_slice(), "empty.dat")!;
    fs.write_bytes(f_empty.as_slice(), "")!;
    if !fs.is_file(f_empty.as_slice()) {{ return 11; }}
    if fs.is_dir(f_empty.as_slice()) {{ return 12; }}
    if fs.file_size(f_empty.as_slice())! != 0 {{ return 13; }}

    let payload = "hello-fs-metadata-\0-tail-12345";
    let f_data = path.join(nested_clean.as_slice(), "alpha.txt")!;
    fs.write_bytes(f_data.as_slice(), payload)!;
    let meta = fs.metadata(f_data.as_slice())!;
    if !meta.is_file || meta.is_dir {{ return 14; }}
    if meta.size != payload.len() {{ return 15; }}
    if fs.file_size(f_data.as_slice())! != payload.len() {{ return 16; }}

    // mkdir_all on an existing regular file must fail.
    fs.mkdir_all(f_data.as_slice()) match {{
        .ok(_) => {{ return 17; }},
        .err(_) => {{}}
    }};

    // Create additional entries including dotfile, a long filename, and a subdirectory.
    let f_dot = path.join(nested_clean.as_slice(), ".hidden")!;
    fs.write_bytes(f_dot.as_slice(), "dot")!;
    let long_name = "{long_name}";
    let f_long = path.join(nested_clean.as_slice(), long_name)!;
    fs.write_bytes(f_long.as_slice(), "long")!;
    let sub_dir = path.join(nested_clean.as_slice(), "sub_dir_long_name_0123456789")!;
    fs.mkdir(sub_dir.as_slice())!;
{dev_null_check}
    // 5. read_dir returns exact entries and skips "." / "..".
    var entries = fs.read_dir(nested_clean.as_slice())!;
    if entries.len() != 5 {{ return 18; }}
    var seen_empty: i32 = 0;
    var seen_alpha: i32 = 0;
    var seen_dot: i32 = 0;
    var seen_long: i32 = 0;
    var seen_sub: i32 = 0;
    while entries.len() > 0 {{
        entries.pop() match {{
            Option.None() => {{ return 19; }},
            Option.Some(item) => {{
                let name = item.as_slice();
                if bytes_eq(name, ".") || bytes_eq(name, "..") {{ return 20; }}
                if bytes_eq(name, "empty.dat") {{ seen_empty += 1; }}
                else if bytes_eq(name, "alpha.txt") {{ seen_alpha += 1; }}
                else if bytes_eq(name, ".hidden") {{ seen_dot += 1; }}
                else if bytes_eq(name, long_name) {{ seen_long += 1; }}
                else if bytes_eq(name, "sub_dir_long_name_0123456789") {{ seen_sub += 1; }}
                else {{ return 21; }}
            }}
        }};
    }}
    if seen_empty != 1 || seen_alpha != 1 || seen_dot != 1 || seen_long != 1 || seen_sub != 1 {{ return 22; }}

    // Repeated read_dir calls exercise DirStream Drop / closedir cleanly without leaking fds.
    var iter: i32 = 0;
    while iter < 48 {{
        let batch = fs.read_dir(nested_clean.as_slice())!;
        if batch.len() != 5 {{ return 23; }}
        iter += 1;
    }}

    // 6. rename file (within dir and across dirs) and rename directory.
    let f_renamed = path.join(nested_clean.as_slice(), "beta.txt")!;
    fs.rename(f_data.as_slice(), f_renamed.as_slice())!;
    if fs.exists(f_data.as_slice()) {{ return 24; }}
    if !fs.is_file(f_renamed.as_slice()) {{ return 25; }}
    let read_back = fs.read_to_bytes(f_renamed.as_slice())!;
    if !bytes_eq(read_back.as_slice(), payload) {{ return 26; }}

    let sub_renamed = path.join(nested_clean.as_slice(), "sub_renamed")!;
    fs.rename(sub_dir.as_slice(), sub_renamed.as_slice())!;
    if fs.exists(sub_dir.as_slice()) {{ return 27; }}
    if !fs.is_dir(sub_renamed.as_slice()) {{ return 28; }}

    // Cross-directory rename into sub_renamed.
    let f_moved = path.join(sub_renamed.as_slice(), "moved.txt")!;
    fs.rename(f_renamed.as_slice(), f_moved.as_slice())!;
    if fs.exists(f_renamed.as_slice()) {{ return 36; }}
    if fs.file_size(f_moved.as_slice())! != payload.len() {{ return 37; }}

    // 7. remove_dir fails while non-empty, succeeds after cleanup.
    fs.remove_dir(nested_clean.as_slice()) match {{
        .ok(_) => {{ return 29; }},
        .err(_) => {{}}
    }};

    fs.remove_file(f_empty.as_slice()) match {{
        .ok(_) => {{}},
        .err(_) => {{ return 30; }}
    }};
    fs.remove_file(f_moved.as_slice()) match {{
        .ok(_) => {{}},
        .err(_) => {{ return 31; }}
    }};
    fs.remove_file(f_dot.as_slice()) match {{
        .ok(_) => {{}},
        .err(_) => {{ return 32; }}
    }};
    fs.remove_file(f_long.as_slice()) match {{
        .ok(_) => {{}},
        .err(_) => {{ return 38; }}
    }};
    fs.remove_dir(sub_renamed.as_slice())!;
    fs.remove_dir(nested_clean.as_slice())!;
    let p_b = path.parent(nested_clean.as_slice());
    fs.remove_dir(p_b)!;
    let p_a = path.parent(p_b);
    fs.remove_dir(p_a)!;
    fs.remove_dir(root)!;
    if fs.exists(root) {{ return 33; }}

    return 0;
}}
"#
    );
    let entry = write_source(&dir, "main.zil", &src);

    let (code, stdout, stderr) = build_and_run_dual(&dir, "fs-dir-meta", &entry);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
    assert!(!work_root.exists());
}

#[test]
fn std_fs_error_paths_execute_natively() {
    let dir = temp_dir("fs-errors");
    let missing = dir.join("missing_dir");
    let missing_str = missing.to_str().expect("utf8 path").replace('\\', "/");
    let regular = dir.join("regular_file.txt");
    let regular_str = regular.to_str().expect("utf8 path").replace('\\', "/");

    let src = format!(
        r#"
import std.fs;
import std.io;

fn main() -> i32!io.Error {{
    let missing = "{missing_str}";
    let regular = "{regular_str}";
    fs.write_bytes(regular, "x")!;

    // Missing path queries.
    if fs.is_dir(missing) {{ return 1; }}
    if fs.is_file(missing) {{ return 2; }}
    if fs.is_dir("") {{ return 3; }}
    if fs.is_file("bad\0path") {{ return 4; }}

    fs.metadata(missing) match {{
        .ok(_) => {{ return 5; }},
        .err(e) => {{
            e match {{
                io.Error.Read() => {{}},
                _ => {{ return 6; }}
            }};
        }}
    }};
    fs.metadata("bad\0path") match {{
        .ok(_) => {{ return 7; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 8; }}
            }};
        }}
    }};
    fs.file_size("") match {{
        .ok(_) => {{ return 9; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 10; }}
            }};
        }}
    }};

    // read_dir errors: missing dir, regular file, empty path, embedded NUL.
    fs.read_dir(missing) match {{
        .ok(_) => {{ return 11; }},
        .err(e) => {{
            e match {{
                io.Error.Open() => {{}},
                _ => {{ return 12; }}
            }};
        }}
    }};
    fs.read_dir(regular) match {{
        .ok(_) => {{ return 13; }},
        .err(e) => {{
            e match {{
                io.Error.Open() => {{}},
                _ => {{ return 14; }}
            }};
        }}
    }};
    fs.read_dir("") match {{
        .ok(_) => {{ return 15; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 16; }}
            }};
        }}
    }};
    fs.read_dir("bad\0dir") match {{
        .ok(_) => {{ return 17; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 18; }}
            }};
        }}
    }};

    // mkdir / mkdir_all / remove_dir / rename error paths.
    fs.mkdir("bad\0dir") match {{
        .ok(_) => {{ return 19; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 20; }}
            }};
        }}
    }};
    fs.mkdir_all("") match {{
        .ok(_) => {{ return 21; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 22; }}
            }};
        }}
    }};
    fs.mkdir_all("bad\0nested/dir") match {{
        .ok(_) => {{ return 23; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 24; }}
            }};
        }}
    }};
    fs.remove_dir(missing) match {{
        .ok(_) => {{ return 25; }},
        .err(e) => {{
            e match {{
                io.Error.Write() => {{}},
                _ => {{ return 26; }}
            }};
        }}
    }};
    fs.remove_dir("bad\0dir") match {{
        .ok(_) => {{ return 27; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 28; }}
            }};
        }}
    }};
    fs.rename(missing, regular) match {{
        .ok(_) => {{ return 29; }},
        .err(e) => {{
            e match {{
                io.Error.Write() => {{}},
                _ => {{ return 30; }}
            }};
        }}
    }};
    fs.rename(regular, "bad\0dst") match {{
        .ok(_) => {{ return 31; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 32; }}
            }};
        }}
    }};
    fs.rename("", regular) match {{
        .ok(_) => {{ return 33; }},
        .err(e) => {{
            e match {{
                io.Error.InvalidPath() => {{}},
                _ => {{ return 34; }}
            }};
        }}
    }};

    fs.remove_file(regular) match {{
        .ok(_) => {{}},
        .err(_) => {{ return 35; }}
    }};
    return 0;
}}
"#
    );
    let entry = write_source(&dir, "main.zil", &src);

    let (code, stdout, stderr) = build_and_run_dual(&dir, "fs-errors", &entry);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn std_path_all_operations_execute_natively() {
    let dir = temp_dir("path-ops");
    let src = r#"
import std.io;
import std.path;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

fn check_join(base: [u8]^, child: [u8]^, want: [u8]^) -> bool!io.Error {
    let got = path.join(base, child)!;
    return bytes_eq(got.as_slice(), want);
}

fn check_norm(input: [u8]^, want: [u8]^) -> bool!io.Error {
    let got = path.normalize(input)!;
    return bytes_eq(got.as_slice(), want);
}

fn main() -> i32!io.Error {
    // 1. join
    if !check_join("/a/b", "c", "/a/b/c")! { return 1; }
    if !check_join("/a/b/", "c", "/a/b/c")! { return 2; }
    if !check_join("/", "foo", "/foo")! { return 3; }
    if !check_join("/a/b", "/c/d", "/c/d")! { return 4; }
    if !check_join("rel", "/", "/")! { return 5; }
    if !check_join("", "child", "child")! { return 6; }
    if !check_join("/base", "", "/base")! { return 7; }
    if !check_join("/base/", "", "/base/")! { return 8; }
    if !check_join("", "", "")! { return 9; }
    if !check_join("a", "b/c", "a/b/c")! { return 10; }

    // 2. file_name
    if !bytes_eq(path.file_name("/a/b/c.txt"), "c.txt") { return 20; }
    if !bytes_eq(path.file_name("/a/b/c.txt///"), "c.txt") { return 21; }
    if !bytes_eq(path.file_name("foo"), "foo") { return 22; }
    if !bytes_eq(path.file_name("foo/"), "foo") { return 23; }
    if !bytes_eq(path.file_name("/foo"), "foo") { return 24; }
    if !bytes_eq(path.file_name("/"), "") { return 25; }
    if !bytes_eq(path.file_name("///"), "") { return 26; }
    if !bytes_eq(path.file_name(""), "") { return 27; }
    if !bytes_eq(path.file_name(".gitignore"), ".gitignore") { return 28; }
    if !bytes_eq(path.file_name("/repo/.gitignore"), ".gitignore") { return 29; }

    // 3. parent
    if !bytes_eq(path.parent("/a/b/c"), "/a/b") { return 30; }
    if !bytes_eq(path.parent("/a/b/c/"), "/a/b") { return 31; }
    if !bytes_eq(path.parent("/a//b///"), "/a") { return 32; }
    if !bytes_eq(path.parent("/foo"), "/") { return 33; }
    if !bytes_eq(path.parent("/foo/"), "/") { return 34; }
    if !bytes_eq(path.parent("//foo"), "/") { return 35; }
    if !bytes_eq(path.parent("a/b"), "a") { return 36; }
    if !bytes_eq(path.parent("a/b/"), "a") { return 37; }
    if !bytes_eq(path.parent("foo"), "") { return 38; }
    if !bytes_eq(path.parent("foo/"), "") { return 39; }
    if !bytes_eq(path.parent("/"), "") { return 40; }
    if !bytes_eq(path.parent("///"), "") { return 41; }
    if !bytes_eq(path.parent(""), "") { return 42; }

    // 4. extension
    if !bytes_eq(path.extension("foo.txt"), "txt") { return 50; }
    if !bytes_eq(path.extension("archive.tar.gz"), "gz") { return 51; }
    if !bytes_eq(path.extension("/dir.v1/file.zil"), "zil") { return 52; }
    if !bytes_eq(path.extension("/dir.v1/file"), "") { return 53; }
    if !bytes_eq(path.extension(".gitignore"), "") { return 54; }
    if !bytes_eq(path.extension("/repo/.gitignore"), "") { return 55; }
    if !bytes_eq(path.extension(".config.toml"), "toml") { return 56; }
    if !bytes_eq(path.extension("trailing."), "") { return 57; }
    if !bytes_eq(path.extension("."), "") { return 58; }
    if !bytes_eq(path.extension(".."), "") { return 59; }
    if !bytes_eq(path.extension("/"), "") { return 60; }
    if !bytes_eq(path.extension(""), "") { return 61; }
    if !bytes_eq(path.extension("dir/file.rs/"), "rs") { return 62; }

    // 5. normalize
    if !check_norm("", "")! { return 70; }
    if !check_norm("/", "/")! { return 71; }
    if !check_norm("///", "/")! { return 72; }
    if !check_norm("/.", "/")! { return 73; }
    if !check_norm("/..", "/")! { return 74; }
    if !check_norm("/../../a/./b/../c///", "/a/c")! { return 75; }
    if !check_norm("/a//b///c/", "/a/b/c")! { return 76; }
    if !check_norm(".", ".")! { return 77; }
    if !check_norm("./", ".")! { return 78; }
    if !check_norm("a/..", ".")! { return 79; }
    if !check_norm("a/b/../c", "a/c")! { return 80; }
    if !check_norm("a/../../b", "../b")! { return 81; }
    if !check_norm("../a/../b", "../b")! { return 82; }
    if !check_norm("../../a/b/..", "../../a")! { return 83; }
    if !check_norm("./a//./b/", "a/b")! { return 84; }
    if !check_norm("..", "..")! { return 85; }
    if !check_norm("a/.hidden/..foo", "a/.hidden/..foo")! { return 86; }
    if !check_norm("./..", "..")! { return 87; }
    if !check_norm("/a/..", "/")! { return 88; }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);

    let (code, stdout, stderr) = build_and_run_dual(&dir, "path-ops", &entry);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn std_io_create_new_and_fs_write_bytes_new_preserve_existing_and_distinguish_errors() {
    let dir = temp_dir("create-new");
    let work_root = dir.join("work");
    std::fs::create_dir_all(&work_root).expect("create work root");
    let work_root_str = work_root.to_str().expect("utf8 path").replace('\\', "/");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            work_root.join("sentinel.dat"),
            work_root.join("link_existing"),
        )
        .expect("create symlink to existing target");
        std::os::unix::fs::symlink(
            work_root.join("dangling_target.dat"),
            work_root.join("link_dangling"),
        )
        .expect("create dangling symlink");
    }

    let symlink_checks = if cfg!(unix) {
        r#"
    // Existing symlink (pointing to sentinel) must fail AlreadyExists and leave target intact.
    let link_existing = path.join(root, "link_existing")!;
    io.create_new(link_existing.as_slice(), 420) match {
        .ok(_) => { return 40; }
        .err(e) => {
            e match {
                io.Error.AlreadyExists => {}
                _ => { return 41; }
            };
        }
    };
    fs.write_bytes_new(link_existing.as_slice(), "CLOBBER-SYMLINK") match {
        .ok(_) => { return 42; }
        .err(e) => {
            e match {
                io.Error.AlreadyExists => {}
                _ => { return 43; }
            };
        }
    };
    let after_sym = fs.read_to_bytes(sentinel.as_slice())!;
    if !bytes_eq(after_sym.as_slice(), original) { return 44; }

    // Dangling symlink must ALSO fail AlreadyExists and MUST NOT create its target.
    let link_dangling = path.join(root, "link_dangling")!;
    let dangling_target = path.join(root, "dangling_target.dat")!;
    io.create_new(link_dangling.as_slice(), 420) match {
        .ok(_) => { return 45; }
        .err(e) => {
            e match {
                io.Error.AlreadyExists => {}
                _ => { return 46; }
            };
        }
    };
    fs.write_bytes_new(link_dangling.as_slice(), "DANGLING-WRITE") match {
        .ok(_) => { return 47; }
        .err(e) => {
            e match {
                io.Error.AlreadyExists => {}
                _ => { return 48; }
            };
        }
    };
    if fs.exists(dangling_target.as_slice()) { return 49; }
"#
    } else {
        ""
    };

    let src = format!(
        r#"import std.fs;
import std.io;
import std.path;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {{
    if a.len() != b.len() {{ return false; }}
    var i: i64 = 0;
    while i < a.len() {{
        if a[i] != b[i] {{ return false; }}
        i += 1;
    }}
    return true;
}}

fn main() -> i32!io.Error {{
    let root = "{work_root_str}";
    let original = "ORIGINAL-RECORDING-BYTES-82193-DO-NOT-CLOBBER";
    let sentinel = path.join(root, "sentinel.dat")!;
    let fresh = path.join(root, "fresh.dat")!;
    let existing_dir = path.join(root, "existing_dir")!;
    let missing_parent = path.join(root, "no_such_parent/file.dat")!;

    // Clean up any leftover outputs from earlier backend iterations in the dual runner.
    let _ = fs.remove_file(sentinel.as_slice());
    let _ = fs.remove_file(fresh.as_slice());
    let _ = fs.remove_dir(existing_dir.as_slice());

    // 1. Fresh exclusive creation via io.create_new succeeds and writes exact bytes.
    if true {{
        let f = io.create_new(sentinel.as_slice(), 420)!;
        io.write_all(f^, original)!;
    }}
    let read1 = fs.read_to_bytes(sentinel.as_slice())!;
    if !bytes_eq(read1.as_slice(), original) {{ return 10; }}

    // 2. Second io.create_new on existing file returns AlreadyExists and leaves file untouched.
    io.create_new(sentinel.as_slice(), 420) match {{
        .ok(_) => {{ return 11; }}
        .err(e) => {{
            e match {{
                io.Error.AlreadyExists => {{}}
                _ => {{ return 12; }}
            }};
        }}
    }};
    let read2 = fs.read_to_bytes(sentinel.as_slice())!;
    if !bytes_eq(read2.as_slice(), original) {{ return 13; }}

    // 3. fs.write_bytes_new succeeds on fresh path and returns AlreadyExists on existing path.
    fs.write_bytes_new(fresh.as_slice(), "FRESH-PAYLOAD")!;
    let fresh_read = fs.read_to_bytes(fresh.as_slice())!;
    if !bytes_eq(fresh_read.as_slice(), "FRESH-PAYLOAD") {{ return 14; }}
    fs.write_bytes_new(sentinel.as_slice(), "OVERWRITE-ATTEMPT") match {{
        .ok(_) => {{ return 15; }}
        .err(e) => {{
            e match {{
                io.Error.AlreadyExists => {{}}
                _ => {{ return 16; }}
            }};
        }}
    }};
    let read3 = fs.read_to_bytes(sentinel.as_slice())!;
    if !bytes_eq(read3.as_slice(), original) {{ return 17; }}

    // 4. Existing directory must return AlreadyExists, never Open.
    fs.mkdir(existing_dir.as_slice())!;
    io.create_new(existing_dir.as_slice(), 420) match {{
        .ok(_) => {{ return 20; }}
        .err(e) => {{
            e match {{
                io.Error.AlreadyExists => {{}}
                _ => {{ return 21; }}
            }};
        }}
    }};
    fs.write_bytes_new(existing_dir.as_slice(), "DIR-CLOBBER") match {{
        .ok(_) => {{ return 22; }}
        .err(e) => {{
            e match {{
                io.Error.AlreadyExists => {{}}
                _ => {{ return 23; }}
            }};
        }}
    }};

    // 5. Missing parent directory must return Open (distinguished from AlreadyExists).
    io.create_new(missing_parent.as_slice(), 420) match {{
        .ok(_) => {{ return 30; }}
        .err(e) => {{
            e match {{
                io.Error.Open => {{}}
                _ => {{ return 31; }}
            }};
        }}
    }};
    fs.write_bytes_new(missing_parent.as_slice(), "MISSING-PARENT") match {{
        .ok(_) => {{ return 32; }}
        .err(e) => {{
            e match {{
                io.Error.Open => {{}}
                _ => {{ return 33; }}
            }};
        }}
    }};

    // 6. Invalid paths (empty / embedded NUL) return InvalidPath.
    io.create_new("", 420) match {{
        .ok(_) => {{ return 34; }}
        .err(e) => {{
            e match {{
                io.Error.InvalidPath => {{}}
                _ => {{ return 35; }}
            }};
        }}
    }};
    io.create_new("bad\0path", 420) match {{
        .ok(_) => {{ return 36; }}
        .err(e) => {{
            e match {{
                io.Error.InvalidPath => {{}}
                _ => {{ return 37; }}
            }};
        }}
    }};
{symlink_checks}
    // 7. Existing overwrite semantics of io.create_write and fs.write_bytes remain intact.
    if true {{
        let ow = io.create_write(fresh.as_slice(), 420)!;
        io.write_all(ow^, "TRUNC1")!;
    }}
    let ow_read1 = fs.read_to_bytes(fresh.as_slice())!;
    if !bytes_eq(ow_read1.as_slice(), "TRUNC1") {{ return 60; }}
    fs.write_bytes(fresh.as_slice(), "TRUNC2")!;
    let ow_read2 = fs.read_to_bytes(fresh.as_slice())!;
    if !bytes_eq(ow_read2.as_slice(), "TRUNC2") {{ return 61; }}

    return 0;
}}
"#
    );

    let entry = write_source(&dir, "main.zil", &src);

    // Also verify the emitted LLVM IR passes structured LLVM-API preflight (critical on Linux
    // where zil_posix_openat_mode emits a variadic @openat call).
    let ir_exe = dir.join(format!("ir-check{}", std::env::consts::EXE_SUFFIX));
    let mut session = CompilationSession::new();
    let ir_opts = CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O0,
        backend: NativeBackend::Clang,
        output: Some(ir_exe.clone()),
        codegen: CodegenOptions { units: 1, jobs: 1 },
        ..CompileOptions::default()
    };
    let ir_report = session.compile_path(&entry, &ir_opts);
    assert_eq!(
        ir_report.status,
        ResultCategory::Success,
        "IR build failed: {:?}",
        ir_report.diagnostics
    );
    let ir_path = PathBuf::from(format!("{}.ll", ir_exe.display()));
    let ir_text = std::fs::read_to_string(&ir_path).expect("read emitted .ll");
    let host_triple = zil_base::TargetProfile::host_llvm().triple;
    zil_backend_llvm::preflight_structured_ir(&ir_text, &host_triple, "create-new-preflight")
        .expect("create_new emitted IR must pass structured LLVM-API preflight");

    let (code, stdout, stderr) = build_and_run_dual(&dir, "create-new", &entry);
    assert_eq!(code, 0, "stdout={stdout:?} stderr={stderr:?}");
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn std_io_create_new_concurrent_contention_has_single_winner() {
    let dir = temp_dir("create-new-race");
    let src = r#"import std.env;
import std.fs;
import std.io;

fn main() -> i32 {
    env.arg(1) match {
        Option.None() => { return 10; }
        Option.Some(target) => {
            env.arg(2) match {
                Option.None() => { return 11; }
                Option.Some(payload) => {
                    fs.write_bytes_new(target.as_slice(), payload.as_slice()) match {
                        .ok(_) => { return 0; }
                        .err(e) => {
                            e match {
                                io.Error.AlreadyExists => { return 2; }
                                _ => { return 3; }
                            };
                        }
                    };
                }
            };
        }
    };
}
"#;
    let entry = write_source(&dir, "race_worker.zil", src);

    let workers = 8usize;
    let rounds = 8usize;
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("race-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "race worker build failed ({label}): {:?}",
            report.diagnostics
        );

        for round in 0..rounds {
            let target = dir.join(format!("contested-{label}-{round}.dat"));
            let _ = std::fs::remove_file(&target);
            let target_str = target.to_str().expect("utf8 path").to_owned();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers));
            let mut handles = Vec::with_capacity(workers);
            for w in 0..workers {
                let b = std::sync::Arc::clone(&barrier);
                let bin = exe.clone();
                let t = target_str.clone();
                let payload = format!("winner-{label}-r{round}-w{w}");
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    let out = Command::new(&bin)
                        .arg(&t)
                        .arg(&payload)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .output()
                        .expect("spawn race worker");
                    (out.status.code().unwrap_or(-1), payload)
                }));
            }
            let mut winners = Vec::new();
            let mut already_exists = 0usize;
            for h in handles {
                let (code, payload) = h.join().expect("join race worker");
                match code {
                    0 => winners.push(payload),
                    2 => already_exists += 1,
                    other => panic!(
                        "unexpected worker exit code {other} on {label} round {round} (payload {payload})"
                    ),
                }
            }
            assert_eq!(
                winners.len(),
                1,
                "expected strictly 1 creator on {label} round {round}, got winners={winners:?}"
            );
            assert_eq!(
                already_exists,
                workers - 1,
                "expected strictly {} AlreadyExists failures on {label} round {round}, got {already_exists}",
                workers - 1
            );
            let actual = std::fs::read_to_string(&target).expect("read winning file");
            assert_eq!(
                actual, winners[0],
                "winning file content corrupted on {label} round {round}"
            );
        }
    }
}
