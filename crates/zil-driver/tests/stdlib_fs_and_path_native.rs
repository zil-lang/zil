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

#[test]
fn std_io_file_close_and_write_bytes_new_mode_execute_natively() {
    let dir = temp_dir("file-close-and-mode");
    let work_root = dir.join("work");
    std::fs::create_dir_all(&work_root).expect("create work root");
    let work_root_str = work_root.to_str().expect("utf8 path").replace('\\', "/");

    let unix_fd_checks = if cfg!(unix) {
        r#"
    // Verify zero double-close after explicit File.close() when the OS reuses the freed fd,
    // and verify File.close() surfaces OS close(2) errors (EBADF) as io.Error.Write.
    let reused_path = path.join(root, "reused_fd.dat")!;
    let broken_path = path.join(root, "broken_close.dat")!;
    let _ = fs.remove_file(reused_path.as_slice());
    let _ = fs.remove_file(broken_path.as_slice());

    let probe1 = dup_and_close_probe();
    if probe1 < 0 { return 40; }
    if true {
        let first = io.create_new(reused_path.as_slice(), 384)!;
        io.write_all(first^, "FIRST")!;
        first.close()!;

        // Immediately allocate a fresh descriptor; POSIX reuses probe1.
        // Exiting the block must not trigger a double-close of first's old fd.
        let second = io.create_new(broken_path.as_slice(), 384)!;
        io.write_all(second^, "SECOND-ALIVE")!;
        second.close()!;
    }
    let second_back = fs.read_to_bytes(broken_path.as_slice())!;
    if !bytes_eq(second_back.as_slice(), "SECOND-ALIVE") { return 41; }

    let _ = fs.remove_file(broken_path.as_slice());
    let probe2 = dup_and_close_probe();
    if probe2 < 0 { return 42; }
    let doomed = io.create_new(broken_path.as_slice(), 384)!;
    // Close the underlying fd directly so File.close() observes EBADF and returns io.Error.Write.
    if raw_close(probe2) != 0 { return 43; }
    doomed.close() match {
        .ok(_) => { return 44; }
        .err(e) => {
            e match {
                io.Error.Write => {}
                _ => { return 45; }
            };
        }
    };
"#
    } else {
        ""
    };

    let unix_externs = if cfg!(unix) {
        r#"extern "C" fn dup(fd: i32) -> i32;
extern "C" fn close(fd: i32) -> i32;

fn dup_and_close_probe() -> i32 {
    var fd: i32 = -1;
    trust {
        fd = dup(0);
        if fd >= 0 {
            let _ = close(fd);
        }
    }
    return fd;
}

fn raw_close(fd: i32) -> i32 {
    var rc: i32 = -1;
    trust { rc = close(fd); }
    return rc;
}
"#
    } else {
        ""
    };

    let src = format!(
        r#"import std.fs;
import std.io;
import std.path;
{unix_externs}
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
    let closed_path = path.join(root, "checked_close.dat")!;
    let priv_path = path.join(root, "private_0600.dat")!;
    let neg_mode_path = path.join(root, "neg_mode.dat")!;

    let _ = fs.remove_file(closed_path.as_slice());
    let _ = fs.remove_file(priv_path.as_slice());
    let _ = fs.remove_file(neg_mode_path.as_slice());

    // 1. Explicit File.close() succeeds and flushes exact payload.
    let f = io.create_new(closed_path.as_slice(), 384)!;
    io.write_all(f^, "CHECKED-CLOSE-OK")!;
    f.close()!;
    let read_closed = fs.read_to_bytes(closed_path.as_slice())!;
    if !bytes_eq(read_closed.as_slice(), "CHECKED-CLOSE-OK") {{ return 10; }}

    // 2. fs.write_bytes_new_mode creates private file (0600 = 384) and rejects existing path.
    fs.write_bytes_new_mode(priv_path.as_slice(), "PRIVATE-PREFS", 384)!;
    let read_priv = fs.read_to_bytes(priv_path.as_slice())!;
    if !bytes_eq(read_priv.as_slice(), "PRIVATE-PREFS") {{ return 20; }}

    fs.write_bytes_new_mode(priv_path.as_slice(), "CLOBBER", 384) match {{
        .ok(_) => {{ return 21; }}
        .err(e) => {{
            e match {{
                io.Error.AlreadyExists => {{}}
                _ => {{ return 22; }}
            }};
        }}
    }};
    let read_priv2 = fs.read_to_bytes(priv_path.as_slice())!;
    if !bytes_eq(read_priv2.as_slice(), "PRIVATE-PREFS") {{ return 23; }}

    // 3. Negative mode fails with io.Error.Open and creates no file.
    fs.write_bytes_new_mode(neg_mode_path.as_slice(), "NOPE", -1) match {{
        .ok(_) => {{ return 30; }}
        .err(e) => {{
            e match {{
                io.Error.Open => {{}}
                _ => {{ return 31; }}
            }};
        }}
    }};
    if fs.exists(neg_mode_path.as_slice()) {{ return 32; }}
{unix_fd_checks}
    return 0;
}}
"#
    );

    let entry = write_source(&dir, "main.zil", &src);
    let (code, stdout, stderr) = build_and_run_dual(&dir, "file-close-mode", &entry);
    assert_eq!(code, 0, "stdout={stdout:?} stderr={stderr:?}");
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let priv_meta =
            std::fs::metadata(work_root.join("private_0600.dat")).expect("stat private_0600.dat");
        let mode = priv_meta.permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o077,
            0,
            "write_bytes_new_mode(0600) must not grant group/other bits, got mode {mode:#o}"
        );
        assert_eq!(
            mode & 0o600,
            0o600,
            "write_bytes_new_mode(0600) must keep owner rw bits, got mode {mode:#o}"
        );
    }
}

#[test]
fn std_io_file_use_after_close_is_statically_rejected() {
    let dir = temp_dir("file-use-after-close");
    let src = r#"import std.io;

fn main() -> i32!io.Error {
    let f = io.create_new("/tmp/zil_should_never_compile.dat", 384)!;
    f.close()!;
    io.write_all(f^, "boom")!;
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "using File after consuming File.close() must be statically rejected, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
}

#[cfg(unix)]
#[test]
fn std_fs_write_bytes_new_preserves_ownership_on_write_failure() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("write-bytes-new-fsize-ownership");
    let src = r#"import std.env;
import std.fs;
import std.io;

fn main() -> i32 {
    env.arg(1) match {
        Option.None() => { return 10; }
        Option.Some(mode_kind) => {
            env.arg(2) match {
                Option.None() => { return 11; }
                Option.Some(target) => {
                    let payload = "12345678";
                    let res = if mode_kind.as_slice().len() == 1 && mode_kind.as_slice()[0] == 109u8 {
                        fs.write_bytes_new_mode(target.as_slice(), payload, 384)
                    } else {
                        fs.write_bytes_new(target.as_slice(), payload)
                    };
                    res match {
                        .ok(_) => { return 0; }
                        .err(e) => {
                            e match {
                                io.Error.Write => { return 2; }
                                io.Error.AlreadyExists => { return 3; }
                                io.Error.Unsupported => { return 5; }
                                io.Error.CloseAfterPublish => { return 6; }
                                _ => { return 4; }
                            };
                        }
                    };
                }
            };
        }
    };
}
"#;
    let entry = write_source(&dir, "fsize_writer.zil", src);

    // Emit LLVM IR once and prove write_bytes_new / write_bytes_new_mode never reference @unlink.
    let ir_exe = dir.join(format!("fsize-ir{}", std::env::consts::EXE_SUFFIX));
    let mut ir_session = CompilationSession::new();
    let ir_report = ir_session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(ir_exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        ir_report.status,
        ResultCategory::Success,
        "IR build failed: {:?}",
        ir_report.diagnostics
    );
    let ir_text =
        std::fs::read_to_string(format!("{}.ll", ir_exe.display())).expect("read emitted .ll");
    for sym in [
        "@__zil_fn_std_fs_write_bytes_new(",
        "@__zil_fn_std_fs_write_bytes_new_mode(",
        "@__zil_fn_std_fs_create_staged_new(",
    ] {
        let def_offset = ir_text
            .match_indices("define ")
            .find_map(|(idx, _)| {
                let line_end = ir_text[idx..]
                    .find('\n')
                    .map_or(ir_text.len(), |off| idx + off);
                ir_text[idx..line_end].contains(sym).then_some(idx)
            })
            .unwrap_or_else(|| panic!("expected emitted IR definition for {sym}"));
        let body = &ir_text[def_offset..];
        let end = body
            .find("\n}\n")
            .unwrap_or_else(|| panic!("expected closing brace for {sym}"));
        let fn_ir = &body[..end];
        assert!(
            !fn_ir.contains("remove_file") && !fn_ir.contains("@unlink"),
            "{sym} must never blindly unlink a public target path on failure:\n{fn_ir}"
        );
    }

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("fsize-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed ({label}): {:?}",
            report.diagnostics
        );

        let sub_dir = dir.join(format!("sub-{label}"));
        std::fs::create_dir_all(&sub_dir).expect("create sub dir");
        let target_default = sub_dir.join("partial-default.dat");
        let target_mode = sub_dir.join("partial-mode.dat");
        let existing = sub_dir.join("preexisting.dat");
        std::fs::write(&existing, b"KEEP-ME-INTACT").expect("seed preexisting file");

        let run_with_fsize4 = |kind: &str, path: &Path| -> i32 {
            let out = Command::new("python3")
                .arg("-c")
                .arg(
                    "import resource, signal, subprocess, sys; \
                     signal.signal(signal.SIGXFSZ, signal.SIG_IGN); \
                     resource.setrlimit(resource.RLIMIT_FSIZE, (4, 4)); \
                     sys.exit(subprocess.call(sys.argv[1:], restore_signals=False))",
                )
                .arg(&exe)
                .arg(kind)
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .expect("spawn python3 RLIMIT_FSIZE wrapper");
            out.status.code().unwrap_or(-1)
        };

        // 1. Under RLIMIT_FSIZE=4, write_bytes_new and write_bytes_new_mode surface io.Error.Write
        //    (exit 2) and leave ZERO partial-file residue (O_TMPFILE anonymous inode is reclaimed
        //    by the kernel on Drop with ZERO @unlink and ZERO TOCTOU risk).
        assert_eq!(
            run_with_fsize4("d", &target_default),
            2,
            "write_bytes_new must return io.Error.Write under RLIMIT_FSIZE=4 ({label})"
        );
        assert!(
            !target_default.exists(),
            "write_bytes_new must leave zero partial-file residue on RLIMIT_FSIZE failure ({label})"
        );

        assert_eq!(
            run_with_fsize4("m", &target_mode),
            2,
            "write_bytes_new_mode must return io.Error.Write under RLIMIT_FSIZE=4 ({label})"
        );
        assert!(
            !target_mode.exists(),
            "write_bytes_new_mode must leave zero partial-file residue on RLIMIT_FSIZE failure ({label})"
        );

        // Directory must contain ONLY the seeded preexisting file (zero orphan temp files).
        let entries: Vec<_> = std::fs::read_dir(&sub_dir)
            .expect("read sub_dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "failed O_TMPFILE writes must leave zero orphan directory entries ({label}): {entries:?}"
        );

        // 2. Subsequent unconstrained retry on the same paths succeeds cleanly (no stuck residue)
        //    and preserves explicit 0600 mode.
        for (kind, path) in [("d", &target_default), ("m", &target_mode)] {
            let out = Command::new(&exe)
                .arg(kind)
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .expect("spawn unconstrained retry");
            assert_eq!(
                out.status.code(),
                Some(0),
                "retry after failed staged write must succeed for kind={kind} ({label})"
            );
            assert_eq!(
                std::fs::read(path).expect("read retried file"),
                b"12345678",
                "retried file content mismatch for kind={kind} ({label})"
            );
        }
        let priv_mode = std::fs::metadata(&target_mode)
            .expect("stat mode file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            priv_mode & 0o077,
            0,
            "write_bytes_new_mode(0600) must keep private mode, got {priv_mode:#o}"
        );
        assert_eq!(
            priv_mode & 0o600,
            0o600,
            "write_bytes_new_mode(0600) must grant owner rw bits, got {priv_mode:#o}"
        );

        // 3. Preexisting file under RLIMIT_FSIZE=4 returns AlreadyExists (exit 3) and is NEVER touched.
        assert_eq!(
            run_with_fsize4("m", &existing),
            3,
            "write_bytes_new_mode on existing path must return AlreadyExists ({label})"
        );
        assert_eq!(
            std::fs::read(&existing).expect("preexisting file must survive"),
            b"KEEP-ME-INTACT",
            "preexisting file must never be modified or unlinked ({label})"
        );
    }

    // 4. Adversarial concurrent-replacement ownership & RAII StagedFile verification:
    //    - Uncommitted StagedFile is invisible before commit() and publishes atomically with 0600.
    //    - If a concurrent writer creates the target path BEFORE StagedFile drops or commits:
    //      * Dropping StagedFile NEVER deletes or modifies the concurrent writer's file.
    //      * Committing StagedFile returns AlreadyExists and NEVER overwrites or deletes it.
    let staged_src = r#"import std.env;
import std.fs;
import std.io;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

fn drop_uncommitted_after_race(path: [u8]^) -> i32 {
    let staged = fs.create_staged_new(path, 384) match {
        .ok(s) => s,
        .err(_) => { return 21; }
    };
    staged.write_all("PARTIAL-A") match {
        .ok(_) => {}
        .err(_) => { return 22; }
    };
    if fs.exists(path) { return 23; }
    // Simulate concurrent writer creating path while staged is still open & uncommitted.
    fs.write_bytes_new(path, "WINNER-B") match {
        .ok(_) => {}
        .err(_) => { return 24; }
    };
    // Return here drops `staged` without commit(); WINNER-B must survive untouched.
    return 0;
}

fn commit_after_race(path: [u8]^) -> i32 {
    let staged = fs.create_staged_new(path, 384) match {
        .ok(s) => s,
        .err(_) => { return 31; }
    };
    staged.write_all("LATE-A") match {
        .ok(_) => {}
        .err(_) => { return 32; }
    };
    fs.write_bytes_new(path, "WINNER-C") match {
        .ok(_) => {}
        .err(_) => { return 33; }
    };
    staged.commit() match {
        .ok(_) => { return 34; }
        .err(e) => {
            e match {
                io.Error.AlreadyExists => { return 0; }
                _ => { return 35; }
            };
        }
    };
}

fn main() -> i32 {
    env.arg(1) match {
        Option.None() => { return 10; }
        Option.Some(dir_arg) => {
            // Case A: multi-chunk streaming commit with invisible pre-commit state.
            let mut_a = {
                var p: Vec<u8> = Vec.new();
                var i: i64 = 0;
                while i < dir_arg.len() { p.push(dir_arg.as_slice()[i]); i += 1; }
                let suf = "/stream_ok.bin";
                i = 0;
                while i < suf.len() { p.push(suf[i]); i += 1; }
                p
            };
            let staged_ok = fs.create_staged_new(mut_a.as_slice(), 384) match {
                .ok(s) => s,
                .err(_) => { return 11; }
            };
            staged_ok.write_all("PART-1-") match {
                .ok(_) => {}
                .err(_) => { return 12; }
            };
            if fs.exists(mut_a.as_slice()) { return 13; }
            staged_ok.write_all("PART-2") match {
                .ok(_) => {}
                .err(_) => { return 14; }
            };
            staged_ok.commit() match {
                .ok(_) => {}
                .err(_) => { return 15; }
            };
            let got_a = fs.read_to_bytes(mut_a.as_slice()) match {
                .ok(b) => b,
                .err(_) => { return 16; }
            };
            if !bytes_eq(got_a.as_slice(), "PART-1-PART-2") { return 17; }

            // Case B: drop uncommitted after concurrent replacement.
            let mut_b = {
                var p: Vec<u8> = Vec.new();
                var i: i64 = 0;
                while i < dir_arg.len() { p.push(dir_arg.as_slice()[i]); i += 1; }
                let suf = "/race_drop.bin";
                i = 0;
                while i < suf.len() { p.push(suf[i]); i += 1; }
                p
            };
            let rc_b = drop_uncommitted_after_race(mut_b.as_slice());
            if rc_b != 0 { return rc_b; }
            let got_b = fs.read_to_bytes(mut_b.as_slice()) match {
                .ok(b) => b,
                .err(_) => { return 25; }
            };
            if !bytes_eq(got_b.as_slice(), "WINNER-B") { return 26; }

            // Case C: commit after concurrent replacement returns AlreadyExists and keeps WINNER-C.
            let mut_c = {
                var p: Vec<u8> = Vec.new();
                var i: i64 = 0;
                while i < dir_arg.len() { p.push(dir_arg.as_slice()[i]); i += 1; }
                let suf = "/race_commit.bin";
                i = 0;
                while i < suf.len() { p.push(suf[i]); i += 1; }
                p
            };
            let rc_c = commit_after_race(mut_c.as_slice());
            if rc_c != 0 { return rc_c; }
            let got_c = fs.read_to_bytes(mut_c.as_slice()) match {
                .ok(b) => b,
                .err(_) => { return 36; }
            };
            if !bytes_eq(got_c.as_slice(), "WINNER-C") { return 37; }
            return 0;
        }
    };
}
"#;
    let staged_entry = write_source(&dir, "staged_race.zil", staged_src);
    let staged_exe = dir.join(format!("staged-race{}", std::env::consts::EXE_SUFFIX));
    let mut staged_session = CompilationSession::new();
    let staged_report = staged_session.compile_path(
        &staged_entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(staged_exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        staged_report.status,
        ResultCategory::Success,
        "staged_race build failed: {:?}",
        staged_report.diagnostics
    );
    let race_dir = dir.join("race-work");
    std::fs::create_dir_all(&race_dir).expect("create race_dir");
    let race_out = Command::new(&staged_exe)
        .arg(&race_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run staged_race");
    assert_eq!(
        race_out.status.code(),
        Some(0),
        "staged_race failed: stderr={}",
        String::from_utf8_lossy(&race_out.stderr)
    );
    let stream_mode = std::fs::metadata(race_dir.join("stream_ok.bin"))
        .expect("stat stream_ok.bin")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        stream_mode & 0o077,
        0,
        "StagedFile(0600) must preserve private mode on commit, got {stream_mode:#o}"
    );
    let race_entries: Vec<_> = std::fs::read_dir(&race_dir)
        .expect("read race_dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        race_entries.len(),
        3,
        "race_dir must contain exactly 3 committed files with zero orphan temp files: {race_entries:?}"
    );

    // 5. Static compile-time safety: StagedFile.commit() consumes by value, rejecting use-after-commit.
    let uac_src = r#"import std.fs;
import std.io;

fn bad_use_after_commit(path: [u8]^) -> ()!io.Error {
    let staged = fs.create_staged_new(path, 384)!;
    staged.commit()!;
    return staged.write_all("AFTER-COMMIT");
}

fn main() -> i32 { return 0; }
"#;
    let uac_entry = write_source(&dir, "use_after_commit.zil", uac_src);
    let mut uac_session = CompilationSession::new();
    let uac_rep = uac_session.compile_path(
        &uac_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        uac_rep.status,
        ResultCategory::SafeReject,
        "use-after-commit on StagedFile must be statically rejected: {:?}",
        uac_rep.diagnostics
    );

    // 6. Verify caller-controlled private staging pattern (create_new + write_all + checked close
    //    inside a caller-owned staging directory, with explicit cleanup of the staging file on error
    //    and atomic rename on success).
    let stage_src = r#"import std.env;
import std.fs;
import std.io;

fn publish_staged(stage_path: [u8]^, final_path: [u8]^, data: [u8]^) -> ()!io.Error {
    let f = io.create_new(stage_path, 384)!;
    io.write_all(f^, data) match {
        .ok(_) => {
            f.close() match {
                .ok(_) => { return fs.rename(stage_path, final_path); }
                .err(e) => {
                    let _ = fs.remove_file(stage_path);
                    return .err(e);
                }
            };
        }
        .err(e) => {
            let _ = f.close();
            let _ = fs.remove_file(stage_path);
            return .err(e);
        }
    };
}

fn main() -> i32 {
    env.arg(1) match {
        Option.None() => { return 10; }
        Option.Some(stage_path) => {
            env.arg(2) match {
                Option.None() => { return 11; }
                Option.Some(final_path) => {
                    publish_staged(stage_path.as_slice(), final_path.as_slice(), "12345678") match {
                        .ok(_) => { return 0; }
                        .err(e) => {
                            e match {
                                io.Error.Write => { return 2; }
                                _ => { return 4; }
                            };
                        }
                    };
                }
            };
        }
    };
}
"#;
    let stage_entry = write_source(&dir, "staged_publish.zil", stage_src);
    let stage_exe = dir.join(format!("staged-bin{}", std::env::consts::EXE_SUFFIX));
    let mut stage_session = CompilationSession::new();
    let stage_report = stage_session.compile_path(
        &stage_entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(stage_exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        stage_report.status,
        ResultCategory::Success,
        "staged publish build failed: {:?}",
        stage_report.diagnostics
    );

    let private_stage_dir = dir.join("private_stage");
    std::fs::create_dir_all(&private_stage_dir).expect("create private stage dir");
    std::fs::set_permissions(&private_stage_dir, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 stage dir");
    let stage_file = private_stage_dir.join("tmp.part");
    let final_file = dir.join("published.dat");
    let _ = std::fs::remove_file(&stage_file);
    let _ = std::fs::remove_file(&final_file);

    let fail_out = Command::new("python3")
        .arg("-c")
        .arg(
            "import resource, signal, subprocess, sys; \
             signal.signal(signal.SIGXFSZ, signal.SIG_IGN); \
             resource.setrlimit(resource.RLIMIT_FSIZE, (4, 4)); \
             sys.exit(subprocess.call(sys.argv[1:], restore_signals=False))",
        )
        .arg(&stage_exe)
        .arg(&stage_file)
        .arg(&final_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn staged writer under RLIMIT_FSIZE=4");
    assert_eq!(fail_out.status.code(), Some(2));
    assert!(!stage_file.exists(), "caller-owned staging file cleaned up");
    assert!(
        !final_file.exists(),
        "public target must remain untouched when staged write fails"
    );

    let ok_out = Command::new(&stage_exe)
        .arg(&stage_file)
        .arg(&final_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn staged writer normally");
    assert_eq!(ok_out.status.code(), Some(0));
    assert!(!stage_file.exists());
    assert_eq!(
        std::fs::read(&final_file).expect("read published file"),
        b"12345678"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn std_fs_staged_strict_contract_handles_exec_only_dir_eopnotsupp_and_post_publish_close_eio() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("staged-strict-contract");
    let writer_src = r#"import std.env;
import std.fs;
import std.io;

fn main() -> i32 {
    env.arg(1) match {
        Option.None() => { return 10; }
        Option.Some(kind) => {
            env.arg(2) match {
                Option.None() => { return 11; }
                Option.Some(target) => {
                    let ks = kind.as_slice();
                    if ks.len() == 1 && ks[0] == 100u8 {
                        // 'd': create_staged_new + write_all + explicit discard()
                        let st = fs.create_staged_new(target.as_slice(), 384) match {
                            .ok(s) => s,
                            .err(e) => {
                                e match {
                                    io.Error.AlreadyExists => { return 3; }
                                    io.Error.Unsupported => { return 5; }
                                    _ => { return 4; }
                                };
                            }
                        };
                        st.write_all("12345678") match {
                            .ok(_) => {}
                            .err(_) => { return 2; }
                        };
                        st.discard() match {
                            .ok(_) => { return 0; }
                            .err(e) => {
                                e match {
                                    io.Error.Write => { return 7; }
                                    io.Error.CloseAfterPublish => { return 6; }
                                    _ => { return 8; }
                                };
                            }
                        };
                    }
                    // default ('m'): write_bytes_new_mode(..., 0600)
                    fs.write_bytes_new_mode(target.as_slice(), "12345678", 384) match {
                        .ok(_) => { return 0; }
                        .err(e) => {
                            e match {
                                io.Error.Write => { return 2; }
                                io.Error.AlreadyExists => { return 3; }
                                io.Error.Unsupported => { return 5; }
                                io.Error.CloseAfterPublish => { return 6; }
                                _ => { return 4; }
                            };
                        }
                    };
                }
            };
        }
    };
}
"#;
    let entry = write_source(&dir, "strict_writer.zil", writer_src);
    let base_exe = dir.join("strict-writer-base");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(base_exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "strict_writer build failed: {:?}",
        report.diagnostics
    );

    // 1. Linux parent directory with mode 0300 (-wx------: writable & searchable, non-readable).
    //    O_PATH | O_DIRECTORY | O_CLOEXEC must succeed where O_RDONLY would regress with EACCES.
    let wx_dir = dir.join("wx_only_dir");
    std::fs::create_dir_all(&wx_dir).expect("create wx_dir");
    let preexisting = wx_dir.join("existing.dat");
    let created = wx_dir.join("created.dat");
    let discarded = wx_dir.join("discarded.dat");
    std::fs::write(&preexisting, b"KEEP-EXIST").expect("seed existing.dat");
    std::fs::set_permissions(&wx_dir, std::fs::Permissions::from_mode(0o300))
        .expect("chmod 0300 wx_dir");

    let run_wx_new = Command::new(&base_exe)
        .arg("m")
        .arg(&created)
        .output()
        .expect("run write_bytes_new_mode in 0300 dir");
    let run_wx_exist = Command::new(&base_exe)
        .arg("m")
        .arg(&preexisting)
        .output()
        .expect("run preexisting check in 0300 dir");
    let run_wx_disc = Command::new(&base_exe)
        .arg("d")
        .arg(&discarded)
        .output()
        .expect("run discard in 0300 dir");

    // Restore 0700 immediately so assertions & temp cleanup can always inspect/remove wx_dir.
    std::fs::set_permissions(&wx_dir, std::fs::Permissions::from_mode(0o700))
        .expect("restore 0700 wx_dir");

    assert_eq!(
        run_wx_new.status.code(),
        Some(0),
        "write_bytes_new_mode must succeed inside a 0300 parent directory"
    );
    assert_eq!(
        std::fs::read(&created).expect("read created.dat"),
        b"12345678"
    );
    let created_mode = std::fs::metadata(&created)
        .expect("stat created.dat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        created_mode & 0o077,
        0,
        "0300-dir write_bytes_new_mode(0600) must preserve private permissions, got {created_mode:#o}"
    );
    assert_eq!(
        run_wx_exist.status.code(),
        Some(3),
        "preexisting file in 0300 parent directory must return AlreadyExists"
    );
    assert_eq!(
        std::fs::read(&preexisting).expect("read existing.dat"),
        b"KEEP-EXIST"
    );
    assert_eq!(
        run_wx_disc.status.code(),
        Some(0),
        "explicit StagedFile.discard() in 0300 parent directory must succeed"
    );
    assert!(
        !discarded.exists(),
        "explicit StagedFile.discard() must leave zero directory residue"
    );

    // Resolve the exact clang binary used by zil_driver for linker-wrap simulations.
    let clang_bin = report
        .commands
        .first()
        .and_then(|cmd| cmd.first())
        .map(String::as_str)
        .unwrap_or("clang");
    let ll_path = PathBuf::from(format!("{}.ll", base_exe.display()));
    assert!(
        ll_path.exists(),
        "expected emitted LLVM IR at {}",
        ll_path.display()
    );

    // 2. Simulated O_TMPFILE -> EOPNOTSUPP via -Wl,--wrap=openat:
    //    Strict staged API must return io.Error.Unsupported (exit 5) BEFORE creating any file
    //    at target — even under RLIMIT_FSIZE=4, zero partial "1234" residue is ever created.
    let eopnotsupp_c = dir.join("wrap_eopnotsupp.c");
    std::fs::write(
        &eopnotsupp_c,
        r#"#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>

extern int __real_openat(int dirfd, const char *pathname, int flags, ...);

int __wrap_openat(int dirfd, const char *pathname, int flags, ...) {
    mode_t mode = 0;
    if ((flags & O_CREAT) || ((flags & O_TMPFILE) == O_TMPFILE)) {
        va_list ap;
        va_start(ap, flags);
        mode = (mode_t)va_arg(ap, unsigned int);
        va_end(ap);
    }
    if ((flags & O_TMPFILE) == O_TMPFILE) {
        errno = EOPNOTSUPP;
        return -1;
    }
    return __real_openat(dirfd, pathname, flags, mode);
}
"#,
    )
    .expect("write wrap_eopnotsupp.c");
    let eopnotsupp_exe = dir.join("strict-writer-eopnotsupp");
    let link_eop = Command::new(clang_bin)
        .arg("-O2")
        .arg(&ll_path)
        .arg(&eopnotsupp_c)
        .arg("-Wl,--wrap=openat")
        .arg("-o")
        .arg(&eopnotsupp_exe)
        .output()
        .expect("link wrap_eopnotsupp");
    assert!(
        link_eop.status.success(),
        "linking wrap_eopnotsupp failed: {}",
        String::from_utf8_lossy(&link_eop.stderr)
    );

    let eop_dir = dir.join("eop-work");
    std::fs::create_dir_all(&eop_dir).expect("create eop_dir");
    let eop_target = eop_dir.join("never_partial.dat");
    let eop_out = Command::new("python3")
        .arg("-c")
        .arg(
            "import resource, signal, subprocess, sys; \
             signal.signal(signal.SIGXFSZ, signal.SIG_IGN); \
             resource.setrlimit(resource.RLIMIT_FSIZE, (4, 4)); \
             sys.exit(subprocess.call(sys.argv[1:], restore_signals=False))",
        )
        .arg(&eopnotsupp_exe)
        .arg("m")
        .arg(&eop_target)
        .output()
        .expect("run EOPNOTSUPP simulation under RLIMIT_FSIZE=4");
    assert_eq!(
        eop_out.status.code(),
        Some(5),
        "O_TMPFILE EOPNOTSUPP must return io.Error.Unsupported (exit 5), never silently fall back"
    );
    assert!(
        !eop_target.exists(),
        "O_TMPFILE EOPNOTSUPP must NOT create any partial file at target"
    );
    let eop_entries: Vec<_> = std::fs::read_dir(&eop_dir).expect("read eop_dir").collect();
    assert!(
        eop_entries.is_empty(),
        "O_TMPFILE EOPNOTSUPP must leave zero orphan directory entries: {eop_entries:?}"
    );

    // 3. Simulated post-linkat close(fd) -> EIO via -Wl,--wrap=linkat -Wl,--wrap=close:
    //    Must return io.Error.CloseAfterPublish (exit 6), strictly distinct from pre-publish
    //    io.Error.Write (exit 2), so callers know target WAS already published at path.
    let close_eio_c = dir.join("wrap_close_eio.c");
    std::fs::write(
        &close_eio_c,
        r#"#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <string.h>

extern int __real_linkat(int olddirfd, const char *oldpath, int newdirfd, const char *newpath, int flags);
extern int __real_close(int fd);

static int g_published_fd = -1;

int __wrap_linkat(int olddirfd, const char *oldpath, int newdirfd, const char *newpath, int flags) {
    int rc = __real_linkat(olddirfd, oldpath, newdirfd, newpath, flags);
    if (rc == 0 && oldpath != NULL && strncmp(oldpath, "/proc/self/fd/", 14) == 0) {
        g_published_fd = atoi(oldpath + 14);
    }
    return rc;
}

int __wrap_close(int fd) {
    if (g_published_fd >= 0 && fd == g_published_fd) {
        g_published_fd = -1;
        (void)__real_close(fd);
        errno = EIO;
        return -1;
    }
    return __real_close(fd);
}
"#,
    )
    .expect("write wrap_close_eio.c");
    let close_eio_exe = dir.join("strict-writer-close-eio");
    let link_close = Command::new(clang_bin)
        .arg("-O2")
        .arg(&ll_path)
        .arg(&close_eio_c)
        .arg("-Wl,--wrap=linkat")
        .arg("-Wl,--wrap=close")
        .arg("-o")
        .arg(&close_eio_exe)
        .output()
        .expect("link wrap_close_eio");
    assert!(
        link_close.status.success(),
        "linking wrap_close_eio failed: {}",
        String::from_utf8_lossy(&link_close.stderr)
    );

    let eio_dir = dir.join("eio-work");
    std::fs::create_dir_all(&eio_dir).expect("create eio_dir");
    let eio_target = eio_dir.join("published_then_eio.dat");
    let eio_out = Command::new(&close_eio_exe)
        .arg("m")
        .arg(&eio_target)
        .output()
        .expect("run post-publish close EIO simulation");
    assert_eq!(
        eio_out.status.code(),
        Some(6),
        "post-linkat close(fd)=EIO must return io.Error.CloseAfterPublish (exit 6), not pre-publish Write"
    );
    assert_eq!(
        std::fs::read(&eio_target).expect("published target must exist after linkat"),
        b"12345678"
    );
    let eio_retry = Command::new(&close_eio_exe)
        .arg("m")
        .arg(&eio_target)
        .output()
        .expect("retry after CloseAfterPublish");
    assert_eq!(
        eio_retry.status.code(),
        Some(3),
        "subsequent create on already-published path must return AlreadyExists"
    );

    // 4. Static compile-time safety: StagedFile.discard() consumes by value, rejecting use-after-discard.
    let uad_src = r#"import std.fs;
import std.io;

fn bad_use_after_discard(path: [u8]^) -> ()!io.Error {
    let staged = fs.create_staged_new(path, 384)!;
    staged.discard()!;
    return staged.write_all("AFTER-DISCARD");
}

fn main() -> i32 { return 0; }
"#;
    let uad_entry = write_source(&dir, "use_after_discard.zil", uad_src);
    let mut uad_session = CompilationSession::new();
    let uad_rep = uad_session.compile_path(
        &uad_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        uad_rep.status,
        ResultCategory::SafeReject,
        "use-after-discard on StagedFile must be statically rejected: {:?}",
        uad_rep.diagnostics
    );
}
