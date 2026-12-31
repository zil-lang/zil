//! Dual-backend native acceptance tests for flow-sensitive scope identity,
//! placement (`x@p` / `try_place`), `struct @S`, compact scopes (`: u32`, `: u16`),
//! scope parameters (`<@s>`), elided `@` defaulting, ZST placement, LIFO slot
//! destructors, and generational `Pool<T>` / `Key<@p>`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-scope-identity-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    // Also verify `body_structured::build_structured_module` parses the emitted LLVM IR cleanly
    // (guards the `NativeBackend::LlvmApi` pipeline even when `libLLVM-23.so` is absent locally).
    {
        let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
            .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
        let ir = zil_backend_llvm::emit_verified_body(&verified, true)
            .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
        zil_backend_llvm::build_structured_module(
            &ir,
            &zil_base::TargetProfile::host_llvm().triple,
            "test-fp",
        )
        .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    }

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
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
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} failed at Parse instead of semantic/verify phase: {:?}",
        report.diagnostics
    );
    if let Some(needle) = expected_needle {
        let joined = report
            .diagnostics
            .iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.to_lowercase().contains(&needle.to_lowercase()),
            "expected diagnostic containing '{needle}' for {label}, got:\n{joined}"
        );
    }
}

#[test]
fn scope_struct_native_cyclic_graph_and_move_identity() {
    let dir = temp_dir("native_graph_move");
    let src = r#"
struct Node {
  val: i64,
  next: Node@?,
}

struct @Graph {
  head: Node@?,
}

fn make_cycle() -> Graph {
  var g = Graph { head: Option.None };
  let a = Node { val: 17, next: Option.None }@g;
  let b = Node { val: 25, next: Option.Some(a) }@g;
  a.next = Option.Some(b);
  g.head = Option.Some(a);
  return g;
}

fn main() -> i32 {
  let g = make_cycle();
  let h = g.head;
  let g2 = g;
  var out: i64 = 0;
  h match {
    Option.Some(a) => {
      a.next match {
        Option.Some(b) => { out = a.val + b.val; }
        Option.None() => {}
      }
    }
    Option.None() => {}
  };
  let _keep = g2;
  return i32(out);
}
"#;
    run_dual_native(&dir, "native_graph_move", src, 42);
}

#[test]
fn scope_struct_u32_and_u16_compact_polymorphism_and_niche_option() {
    let dir = temp_dir("compact_poly");
    let src = r#"
struct Node {
  val: i64,
  next: Node@?,
}

struct @GraphNative {
  head: Node@?,
}

struct @Graph32: u32 {
  head: Node@?,
}

struct @Graph16: u16 {
  head: Node@?,
}

fn sum_two<@s>(first: Node@s) -> i64 {
  var rest: i64 = 0;
  first.next match {
    Option.Some(n) => { rest = n.val; }
    Option.None() => {}
  };
  return first.val + rest;
}

fn main() -> i32 {
  var gn = GraphNative { head: Option.None };
  let n2 = Node { val: 4, next: Option.None }@gn;
  let n1 = Node { val: 6, next: Option.Some(n2) }@gn;
  gn.head = Option.Some(n1);

  var g32 = Graph32 { head: Option.None };
  let m2 = Node { val: 11, next: Option.None }@g32;
  let m1 = Node { val: 9, next: Option.Some(m2) }@g32;
  g32.head = Option.Some(m1);

  var g16 = Graph16 { head: Option.None };
  let k2 = Node { val: 7, next: Option.None }@g16;
  let k1 = Node { val: 5, next: Option.Some(k2) }@g16;
  g16.head = Option.Some(k1);

  let s1 = sum_two(n1);
  let s2 = sum_two(m1);
  let s3 = sum_two(k1);
  return i32(s1 + s2 + s3);
}
"#;
    run_dual_native(&dir, "compact_poly", src, 42);
}

#[test]
fn scope_named_result_factory_and_loop_placement() {
    let dir = temp_dir("result_factory");
    let src = r#"
struct Node {
  val: i64,
  next: Node@?,
}

fn build_chain<@r>(count: i64) -> Node@r? {
  var head: Node@r? = Option.None;
  var i: i64 = 1;
  while i <= count {
    let n = Node { val: i, next: head }@r;
    head = Option.Some(n);
    i = i + 1;
  }
  return head;
}

fn sum_list<@s>(start: Node@s?) -> i64 {
  var cur = start;
  var total: i64 = 0;
  while true {
    cur match {
      Option.Some(n) => {
        total = total + n.val;
        cur = n.next;
      }
      Option.None() => { break; }
    };
  }
  return total;
}

fn main() -> i32 {
  let list = build_chain(9);
  return i32(sum_list(list));
}
"#;
    run_dual_native(&dir, "result_factory", src, 45);
}

#[test]
fn scope_struct_method_if_branch_defaults_to_self() {
    let dir = temp_dir("method_if_self");
    let src = r#"
struct Node {
  val: i64,
  next: Node@?,
}

struct @List {
  head: Node@?,
}

impl List {
  fn push_if(self~, cond: bool, v: i64) {
    if cond {
      let n = Node { val: v, next: self.head }@;
      self.head = Option.Some(n);
    }
  }
}

fn main() -> i32 {
  var l = List { head: Option.None };
  l.push_if(true, 12);
  l.push_if(false, 99);
  l.push_if(true, 30);
  var out: i64 = 0;
  l.head match {
    Option.Some(a) => {
      a.next match {
        Option.Some(b) => { out = a.val + b.val; }
        Option.None() => {}
      }
    }
    Option.None() => {}
  };
  return i32(out);
}
"#;
    run_dual_native(&dir, "method_if_self", src, 42);
}

#[test]
fn scope_disjoint_fields_and_guarded_neq_ptr_writes() {
    let dir = temp_dir("disjoint_and_neq");
    let src = r#"
struct Pair {
  a: i64,
  b: i64,
}

struct @Arena {
  p1: Pair@?,
  p2: Pair@?,
}

fn bump_if_distinct<@s>(x: Pair@s, y: Pair@s) -> i64 {
  let ra = x.a^;
  y.b = y.b + 10;
  var extra: i64 = ra.*;
  if x != y {
    let xa = x.a~;
    let ya = y.a~;
    xa.* = xa.* + 1;
    ya.* = ya.* + 2;
    extra = extra + xa.* + ya.*;
  }
  return extra;
}

fn main() -> i32 {
  var ar = Arena { p1: Option.None, p2: Option.None };
  let x = Pair { a: 5, b: 1 }@ar;
  let y = Pair { a: 10, b: 2 }@ar;
  let r = bump_if_distinct(x, y);
  // ra=5, xa=6, ya=12 => 5 + 6 + 12 = 23; y.b = 12 => total 35
  return i32(r + y.b);
}
"#;
    run_dual_native(&dir, "disjoint_and_neq", src, 35);
}

#[test]
fn scope_try_place_compact_u16_full_recovers_value_without_leak() {
    let dir = temp_dir("try_place_u16");
    let src = r#"
struct Row8 {
  v: [i64; 8],
}

struct Block64 {
  r: [Row8; 8],
}

struct Chunk {
  tag: i64,
  b0: Block64,
  b1: Block64,
  b2: Block64,
  b3: Block64,
  b4: Block64,
  b5: Block64,
  b6: Block64,
  b7: Block64,
}

struct @Tiny: u16 {
  last: Chunk@?,
}

fn zero_row() -> Row8 {
  return Row8 { v: [0, 0, 0, 0, 0, 0, 0, 0] };
}

fn zero_block() -> Block64 {
  return Block64 {
    r: [
      zero_row(), zero_row(), zero_row(), zero_row(),
      zero_row(), zero_row(), zero_row(), zero_row(),
    ],
  };
}

fn make_chunk(tag: i64) -> Chunk {
  return Chunk {
    tag: tag,
    b0: zero_block(),
    b1: zero_block(),
    b2: zero_block(),
    b3: zero_block(),
    b4: zero_block(),
    b5: zero_block(),
    b6: zero_block(),
    b7: zero_block(),
  };
}

fn main() -> i32 {
  var t = Tiny { last: Option.None };
  var placed: i64 = 0;
  var recovered: i64 = 0;
  var i: i64 = 1;
  while i <= 20 {
    let res = try_place(t, make_chunk(i));
    res match {
      .ok(h) => {
        t.last = Option.Some(h);
        placed = placed + 1;
      }
      .err(e) => {
        let c = e.into_inner();
        recovered = c.tag;
        break;
      }
    };
    i = i + 1;
  }
  // 65536 bytes window, cursor starts at 1, Chunk is 4104 bytes aligned to 8:
  // 15 chunks fit (8 + 15 * 4104 = 61568 <= 65536), 16th fails (61568 + 4104 > 65536) with tag 16.
  if placed == 15 && recovered == 16 {
    return 42;
  }
  return i32(placed);
}
"#;
    run_dual_native(&dir, "try_place_u16", src, 42);
}

#[test]
fn scope_zst_distinct_addresses_and_lifo_slot_drop_order() {
    let dir = temp_dir("zst_and_lifo");
    let src = r#"
struct Empty {}

struct Log {
  acc: i64,
}

struct Item {
  id: i64,
  log: Log~&,
}

impl Drop for Item {
  fn drop(self~) {
    trust {
      self.log.*.acc = self.log.*.acc * 10 + self.id;
    }
  }
}

struct @Bag {
  log: Log~&,
  first: Item@?,
}

impl Drop for Bag {
  fn drop(self~) {
    trust {
      self.log.*.acc = self.log.*.acc * 10 + 9;
    }
  }
}

fn main() -> i32 {
  let e1 = Empty {}@;
  let e2 = Empty {}@;
  if e1 == e2 {
    return 1;
  }
  var log = Log { acc: 0 };
  let lp: Log~& = log.~&;
  scope: {
    var bag = Bag { log: lp, first: Option.None };
    let a = Item { id: 1, log: lp }@bag;
    let _b = Item { id: 2, log: lp }@bag;
    let _c = Item { id: 3, log: lp }@bag;
    bag.first = Option.Some(a);
  }
  // Bag::drop runs first (9), then slots drop in LIFO order: 3, 2, 1 => 9321.
  if log.acc == 9321 {
    return 42;
  }
  return i32(log.acc % 100);
}
"#;
    run_dual_native(&dir, "zst_and_lifo", src, 42);
}

#[test]
fn pool_generational_crud_stale_key_and_drop() {
    let dir = temp_dir("pool_crud");
    let src = r#"
struct Counter {
  sum: i64,
}

struct Entry {
  v: i64,
  c: Counter~&,
}

impl Drop for Entry {
  fn drop(self~) {
    trust {
      self.c.*.sum = self.c.*.sum + self.v;
    }
  }
}

fn main() -> i32 {
  var cnt = Counter { sum: 0 };
  let cp: Counter~& = cnt.~&;
  var out: i64 = 0;
  inner: {
    var pool = Pool.<Entry>.new();
    let k1 = pool.put(Entry { v: 10, c: cp });
    let k2 = pool.put(Entry { v: 20, c: cp });
    if pool.len() != 2 {
      return 1;
    }
    pool.get_mut(k1) match {
      Option.Some(r) => { r.v = 11; }
      Option.None() => { return 2; }
    };
    // Remove k1 once: succeeds and returns Entry(11).
    pool.remove(k1) match {
      Option.Some(e) => { out = out + e.v; }
      Option.None() => { return 3; }
    };
    // Remove k1 a second time: stale key must return None (§12 L539).
    pool.remove(k1) match {
      Option.Some(_) => { return 4; }
      Option.None() => {}
    };
    // Reuse freed slot for k3; stale k1 must still return None.
    let k3 = pool.put(Entry { v: 30, c: cp });
    pool.get(k1) match {
      Option.Some(_) => { return 5; }
      Option.None() => {}
    };
    pool.get(k3) match {
      Option.Some(r) => { out = out + r.v; }
      Option.None() => { return 6; }
    };
    if pool.len() != 2 {
      return 7;
    }
  }
  // Drops: e (11) dropped inside remove match arm + k2 (20) + k3 (30) dropped with pool => 61.
  // out = 11 + 30 = 41.
  if cnt.sum == 61 && out == 41 {
    return 42;
  }
  return 9;
}
"#;
    run_dual_native(&dir, "pool_crud", src, 42);
}

#[test]
fn reject_block_scope_escape() {
    let dir = temp_dir("reject_blk_escape");
    let src = r#"
struct Node {
  val: i64,
}

fn main() -> i32 {
  var escaped: Node@? = Option.None;
  blk: {
    let n = Node { val: 7 }@blk;
    escaped = Option.Some(n);
  }
  escaped match {
    Option.Some(h) => { return i32(h.val); }
    Option.None() => { return 0; }
  };
}
"#;
    expect_safe_reject(&dir, "reject_blk_escape", src, None);
}

#[test]
fn reject_loop_iteration_bare_at_into_outer_or_self_field() {
    let dir = temp_dir("reject_loop_bare_at");
    let src = r#"
struct Node {
  val: i64,
  next: Node@?,
}

struct @List {
  head: Node@?,
}

impl List {
  fn bad_loop(self~, n: i64) {
    var i: i64 = 0;
    while i < n {
      let node = Node { val: i, next: self.head }@;
      self.head = Option.Some(node);
      i = i + 1;
    }
  }
}

fn main() -> i32 {
  var l = List { head: Option.None };
  l.bad_loop(3);
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_loop_bare_at", src, None);
}

#[test]
fn reject_closure_bare_at_into_self_field() {
    let dir = temp_dir("reject_closure_bare_at");
    let src = r#"
struct Node {
  val: i64,
}

struct @Holder {
  item: Node@?,
}

impl Holder {
  fn bad_closure(self~) {
    let f = () => {
      let n = Node { val: 1 }@;
      self.item = Option.Some(n);
    };
    f();
  }
}

fn main() -> i32 {
  var h = Holder { item: Option.None };
  h.bad_closure();
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_closure_bare_at", src, None);
}

#[test]
fn reject_use_after_scope_overwrite() {
    let dir = temp_dir("reject_scope_overwrite");
    let src = r#"
struct Node {
  val: i64,
}

struct @Graph {
  root: Node@?,
}

fn make_graph(v: i64) -> Graph {
  var g = Graph { root: Option.None };
  let n = Node { val: v }@g;
  g.root = Option.Some(n);
  return g;
}

fn main() -> i32 {
  var g = make_graph(10);
  let old = g.root;
  g = make_graph(20);
  old match {
    Option.Some(h) => { return i32(h.val); }
    Option.None() => { return 0; }
  };
}
"#;
    expect_safe_reject(&dir, "reject_scope_overwrite", src, None);
}

#[test]
fn reject_aliasing_scope_params_same_field_write() {
    let dir = temp_dir("reject_alias_params");
    let src = r#"
struct Node {
  val: i64,
}

fn bad_pair<@a, @b>(x: Node@a, y: Node@b) -> i64 {
  let rx = x.val~;
  let ry = y.val~;
  rx.* = 1;
  ry.* = 2;
  return rx.* + ry.*;
}

fn main() -> i32 {
  let n = Node { val: 0 }@;
  return i32(bad_pair(n, n));
}
"#;
    expect_safe_reject(&dir, "reject_alias_params", src, None);
}

#[test]
fn reject_local_borrow_placed_into_struct_scope() {
    let dir = temp_dir("reject_local_borrow_in_scope");
    let src = r#"
struct RefHolder {
  r: i64^,
}

struct @Boxed {
  slot: RefHolder@?,
}

fn main() -> i32 {
  var b = Boxed { slot: Option.None };
  inner: {
    let x: i64 = 99;
    let h = RefHolder { r: x^ }@b;
    b.slot = Option.Some(h);
  }
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_local_borrow_in_scope", src, None);
}

#[test]
fn reject_owner_stored_into_own_scope() {
    let dir = temp_dir("reject_owner_in_own_scope");
    let src = r#"
struct BoxG {
  inner: Graph?,
}

struct @Graph {
  slot: BoxG@?,
}

fn main() -> i32 {
  var g = Graph { slot: Option.None };
  let h = BoxG { inner: Option.None }@g;
  g.slot = Option.Some(h);
  h.inner = Option.Some(g);
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_owner_in_own_scope", src, None);
}

#[test]
fn reject_cross_compact_scope_ptr_store() {
    let dir = temp_dir("reject_cross_compact");
    let src = r#"
struct Node {
  val: i64,
}

struct @G: u32 {
  head: Node@?,
}

fn main() -> i32 {
  var g1 = G { head: Option.None };
  var g2 = G { head: Option.None };
  let n1 = Node { val: 5 }@g1;
  g2.head = Option.Some(n1);
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_cross_compact", src, None);
}

#[test]
fn reject_pool_cross_instance_key() {
    let dir = temp_dir("reject_pool_cross_key");
    let src = r#"
fn main() -> i32 {
  var p1 = Pool.<i64>.new();
  var p2 = Pool.<i64>.new();
  let k1 = p1.put(10);
  p2.get(k1) match {
    Option.Some(v) => { return i32(v.*); }
    Option.None() => { return 0; }
  };
}
"#;
    expect_safe_reject(&dir, "reject_pool_cross_key", src, None);
}

#[test]
fn reject_compact_u16_over_aligned_type() {
    let dir = temp_dir("reject_compact_align");
    let src = r#"
#[align(128)]
struct CacheWide {
  x: i64,
}

struct @Tiny: u16 {
  slot: CacheWide@?,
}

fn main() -> i32 {
  var t = Tiny { slot: Option.None };
  let c = CacheWide { x: 1 }@t;
  t.slot = Option.Some(c);
  return 0;
}
"#;
    expect_safe_reject(&dir, "reject_compact_align", src, Some("E-COMPACT-ALIGN"));
}

#[test]
fn pool_o1_freelist_churn_reuse_and_drop_dual_native() {
    let dir = temp_dir("pool_o1_freelist_churn");
    let src = r#"
struct Counter {
  drops: i64,
  sum: i64,
}

struct Item {
  v: i64,
  c: Counter~&,
}

impl Drop for Item {
  fn drop(self~) {
    trust {
      self.c.*.drops = self.c.*.drops + 1;
      self.c.*.sum = self.c.*.sum + self.v;
    }
  }
}

fn main() -> i32 {
  var cnt = Counter { drops: 0, sum: 0 };
  let cp: Counter~& = cnt.~&;
  var expected_sum: i64 = 0;
  inner: {
    var pool = Pool.<Item>.new();
    var keys = Vec.<Key<@pool>>.new();
    var stale = Vec.<Key<@pool>>.new();
    var i: i64 = 0;
    while i < 4096 {
      let v = i + 1;
      let k = pool.put(Item { v: v, c: cp });
      keys.push(k);
      expected_sum = expected_sum + v;
      i = i + 1;
    }
    if pool.len() != 4096 {
      return 1;
    }
    // Remove every even slot (2,048 items) into the intrusive free list.
    var r: i64 = 0;
    while r < 4096 {
      let k = keys.at(r).*;
      pool.remove(k) match {
        Option.Some(item) => {
          if item.v != r + 1 {
            return 2;
          }
          stale.push(k);
        }
        Option.None() => { return 3; }
      };
      // Double-remove of the same key must fail immediately.
      pool.remove(k) match {
        Option.Some(_) => { return 4; }
        Option.None() => {}
      };
      r = r + 2;
    }
    if pool.len() != 2048 || cnt.drops != 2048 {
      return 5;
    }
    // Re-insert 2,048 items (reusing freed slots in O(1) LIFO order) plus 512 fresh appends.
    var j: i64 = 0;
    while j < 2560 {
      let v = 10000 + j;
      let k = pool.put(Item { v: v, c: cp });
      pool.get(k) match {
        Option.Some(it) => {
          if it.v != v {
            return 6;
          }
        }
        Option.None() => { return 7; }
      };
      expected_sum = expected_sum + v;
      j = j + 1;
    }
    if pool.len() != 4608 {
      return 8;
    }
    // Every stale key from the deleted slots must still fail lookup after slot reuse.
    var s: i64 = 0;
    while s < stale.len() {
      pool.get(stale.at(s).*) match {
        Option.Some(_) => { return 9; }
        Option.None() => {}
      };
      s = s + 1;
    }
    // Surviving odd keys from the initial batch must still resolve to their original values.
    var o: i64 = 1;
    while o < 4096 {
      pool.get(keys.at(o).*) match {
        Option.Some(it) => {
          if it.v != o + 1 {
            return 10;
          }
        }
        Option.None() => { return 11; }
      };
      o = o + 2;
    }
  }
  // Total inserted = 4096 + 2560 = 6656; every value must have dropped exactly once.
  if cnt.drops != 6656 {
    return 12;
  }
  if cnt.sum != expected_sum {
    return 13;
  }
  return 0;
}
"#;
    run_dual_native(&dir, "pool_o1_freelist_churn", src, 0);
}

#[test]
fn scope_ptr_ref_in_vec_option_tuple_struct_dual_native() {
    let dir = temp_dir("scope_ptr_ref_composites");
    let src = r#"
struct Ui { n: i64 }
struct Wrap<@r> { p: (Ui@r)^ }
struct WrapMut<@r> { p: (Ui@r)~ }
struct Outer<@r> { w: Wrap<@r> }
struct PairRef<@a, @b> { a: (Ui@a)^, b: (Ui@b)^ }

pub fn main() -> i32 {
    u: {
        var u_ptr = Ui { n: 10 }@u;

        // 1. Vec<Ui@u>.get(0) unpacked via Option.Some(cb) => cb.*.*.n
        var v: Vec<Ui@u> = Vec.new();
        v.push(u_ptr);
        let r1 = v.get(0) match {
            Option.Some(cb) => cb.*.*.n,
            Option.None() => 0,
        };

        // 2. Option<(Ui@u)^> unpacked via match
        let opt: Option<(Ui@u)^> = Option.Some(u_ptr^);
        let r2 = opt match {
            Option.Some(cb) => cb.*.*.n,
            Option.None() => 0,
        };

        // 3. Tuple (u^, 1): both unpacked binding and direct projection deref
        let t = (u_ptr^, 1);
        let cb = t.0;
        let r3 = cb.*.*.n + t.0.*.*.n;

        // 4. Struct Wrap { p: u^ } and nested Outer { w: Wrap { p: u^ } }
        let w = Wrap { p: u_ptr^ };
        let r4 = w.p.*.*.n;
        let o = Outer { w: Wrap { p: u_ptr^ } };
        let r5 = o.w.p.*.*.n;

        // 5. Two distinct scopes in one struct PairRef<@u, @v>
        var r6: i64 = 0;
        v_sc: {
            let v_ptr = Ui { n: 7 }@v_sc;
            let pr = PairRef { a: u_ptr^, b: v_ptr^ };
            r6 = pr.a.*.*.n + pr.b.*.*.n;
        }

        // 6. Mutable ref inside WrapMut { p: u~ }
        let wm = WrapMut { p: u_ptr~ };
        wm.p.*.*.n = 25;
        let r7 = wm.p.*.*.n;

        // 10 + 10 + 20 + 10 + 10 + 17 + 25 = 102
        if r1 + r2 + r3 + r4 + r5 + r6 + r7 == 102 {
            return 0;
        }
        return 1;
    }
}
"#;
    run_dual_native(&dir, "scope_ptr_ref_composites_pos", src, 0);
}

#[test]
fn scope_ptr_ref_in_composite_escape_and_cross_scope_rejected() {
    let dir = temp_dir("scope_ptr_ref_composites_neg");

    // 1. Escaping cb from Vec<Ui@u>.get(0) out of `u` MUST be rejected.
    expect_safe_reject(
        &dir,
        "vec_get_scope_ptr_ref_escape",
        r#"
struct Ui { n: i64 }
pub fn main() -> i32 {
    var escaped: Option<(Ui@u)^> = Option.None();
    u: {
        let u_ptr = Ui { n: 10 }@u;
        var v: Vec<Ui@u> = Vec.new();
        v.push(u_ptr);
        escaped = v.get(0);
    }
    return escaped match {
        Option.Some(cb) => i32(cb.*.*.n),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 2. Escaping Option<(Ui@u)^> out of `u` MUST be rejected.
    expect_safe_reject(
        &dir,
        "option_scope_ptr_ref_escape",
        r#"
struct Ui { n: i64 }
pub fn main() -> i32 {
    var escaped: Option<(Ui@u)^> = Option.None();
    u: {
        let u_ptr = Ui { n: 10 }@u;
        escaped = Option.Some(u_ptr^);
    }
    return escaped match {
        Option.Some(cb) => i32(cb.*.*.n),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 3. Escaping tuple carrying (Ui@u)^ out of `u` MUST be rejected.
    expect_safe_reject(
        &dir,
        "tuple_scope_ptr_ref_escape",
        r#"
struct Ui { n: i64 }
pub fn main() -> i32 {
    var escaped: Option<((Ui@u)^, i64)> = Option.None();
    u: {
        let u_ptr = Ui { n: 10 }@u;
        let t = (u_ptr^, 1);
        escaped = Option.Some(t);
    }
    return escaped match {
        Option.Some(t) => i32(t.0.*.*.n),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 4. Escaping Wrap { p: u^ } out of `u` MUST be rejected.
    expect_safe_reject(
        &dir,
        "struct_wrap_scope_ptr_ref_escape",
        r#"
struct Ui { n: i64 }
struct Wrap<@r> { p: (Ui@r)^ }
pub fn main() -> i32 {
    var escaped: Option<Wrap<@u>> = Option.None();
    u: {
        let u_ptr = Ui { n: 10 }@u;
        let w = Wrap { p: u_ptr^ };
        escaped = Option.Some(w);
    }
    return escaped match {
        Option.Some(w) => i32(w.p.*.*.n),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 5. Cross-scope mixing via PairRef { a: u^, b: v^ }: storing pr.a.* into a @v slot MUST be rejected.
    expect_safe_reject(
        &dir,
        "pair_ref_cross_scope_store",
        r#"
struct Node { val: i64, next: Option<Node@> }
struct PairRef<@a, @b> { a: (Node@a)^, b: (Node@b)^ }
pub fn main() -> i32 {
    u: {
        let u_node = Node { val: 1, next: Option.None() }@u;
        v: {
            let v_node = Node { val: 2, next: Option.None() }@v;
            let pr = PairRef { a: u_node^, b: v_node^ };
            v_node.*.next = Option.Some(pr.a.*);
        }
    }
    return 0;
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 6. Escaping unpacked ScopePtr `cb.*` from Vec<Ui@u>.get(0) out of `u` MUST be rejected.
    expect_safe_reject(
        &dir,
        "vec_get_unpacked_scope_ptr_escape",
        r#"
struct Ui { n: i64 }
pub fn main() -> i32 {
    var escaped: Option<Ui@u> = Option.None();
    u: {
        let u_ptr = Ui { n: 10 }@u;
        var v: Vec<Ui@u> = Vec.new();
        v.push(u_ptr);
        v.get(0) match {
            Option.Some(cb) => { escaped = Option.Some(cb.*); },
            Option.None() => {},
        };
    }
    return escaped match {
        Option.Some(p) => i32(p.*.n),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );
}

#[test]
fn local_closure_composite_scope_ptr_params_dual_native() {
    let dir = temp_dir("closure_composite_scope_ptr_pos");
    let src = r#"
struct A { x: i64 }
struct View<@a> { a: A@a }
struct Pair<@a, @b> { a: A@a, b: A@b }
struct Outer<@a, @b> { v: View<@a>, t: (A@b, i64) }
struct RefView<@a> { a: (A@a)^ }

pub fn main() -> i32 {
    a: {
        let oa = A { x: 42 }@a;

        // 1. Single-scope struct View<@a>
        let f_view = (p: View<@a>) => p.a.*.x;
        let r1 = f_view(View { a: oa });

        // 2. Borrowed View<@a>^ and RefView<@a>
        let f_ref = (p: View<@a>^) => p.*.a.*.x;
        let vw = View { a: oa };
        let r2 = f_ref(vw^);

        let f_rview = (p: RefView<@a>) => p.a.*.*.x;
        let r3 = f_rview(RefView { a: oa^ });

        // 3. Option<A@a> parameter
        let f_opt = (p: Option<A@a>) => p match {
            Option.Some(x) => x.*.x,
            Option.None() => 5,
        };
        let r4 = f_opt(Option.Some(oa)) + f_opt(Option.None());

        // 4. Dual-scope Pair<@a, @b> and nested struct+tuple Outer<@a, @b>
        var r5: i64 = 0;
        var r6: i64 = 0;
        b: {
            let ob = A { x: 11 }@b;
            let f_pair = (p: Pair<@a, @b>) => p.a.*.x + p.b.*.x;
            r5 = f_pair(Pair { a: oa, b: ob });

            let f_outer = (p: Outer<@a, @b>) => p.v.a.*.x + p.t.0.*.x + p.t.1;
            r6 = f_outer(Outer { v: View { a: oa }, t: (ob, 3) });

            // 5. Direct tuple parameter (A@a, A@b)
            let f_tup = (p: (A@a, A@b)) => p.0.*.x - p.1.*.x;
            r6 = r6 + f_tup((oa, ob));
        }

        // r1=42, r2=42, r3=42, r4=47, r5=53, r6=(42+11+3)+(42-11)=87 -> total 313
        if r1 + r2 + r3 + r4 + r5 + r6 == 313 {
            return 0;
        }
        return 1;
    }
}
"#;
    run_dual_native(&dir, "closure_composite_scope_ptr_pos", src, 0);
}

#[test]
fn local_closure_composite_scope_ptr_params_negatives_rejected() {
    let dir = temp_dir("closure_composite_scope_ptr_neg");

    // 1a. Cross-scope write inside local closure taking distinct elided-scope fields:
    //     both `p.a` and `p.b` have elided `Node@` type so typeck passes them to zil-semantics,
    //     which MUST assign distinct ScopeIdentity IDs and reject `p.b.*.next = Option.Some(p.a)`
    //     with E-SAFETY-SOLVE.
    expect_safe_reject(
        &dir,
        "closure_pair_elided_cross_scope_write",
        r#"
struct Node { val: i64, next: Node@? }
struct @G { head: Node@? }
struct Pair { a: Node@, b: Node@ }
pub fn main() -> i32 {
    var g1 = G { head: Option.None };
    var g2 = G { head: Option.None };
    let na = Node { val: 1, next: Option.None }@g1;
    let nb = Node { val: 2, next: Option.None }@g2;
    let f = (p: Pair) => {
        p.b.*.next = Option.Some(p.a);
    };
    f(Pair { a: na, b: nb });
    return 0;
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 1b. Cross-scope write inside local closure taking explicitly parameterized Pair<@a, @b>
    //     MUST also be rejected (caught at typeck or safety).
    expect_safe_reject(
        &dir,
        "closure_pair_cross_scope_write",
        r#"
struct Node { val: i64, next: Node@? }
struct Pair<@a, @b> { a: Node@a, b: Node@b }
pub fn main() -> i32 {
    a: {
        let na = Node { val: 1, next: Option.None }@a;
        b: {
            let nb = Node { val: 2, next: Option.None }@b;
            let f = (p: Pair<@a, @b>) => {
                p.b.*.next = Option.Some(p.a);
            };
            f(Pair { a: na, b: nb });
        }
    }
    return 0;
}
"#,
        None,
    );

    // 2. Storing an inner local-scope pointer into a closure parameter's elided @ slot MUST be rejected.
    expect_safe_reject(
        &dir,
        "closure_view_inner_scope_write",
        r#"
struct Node { val: i64, next: Node@? }
struct @G { head: Node@? }
struct View { a: Node@ }
pub fn main() -> i32 {
    var g = G { head: Option.None };
    let na = Node { val: 1, next: Option.None }@g;
    let f = (p: View) => {
        var inner_g = G { head: Option.None };
        let loc = Node { val: 9, next: Option.None }@inner_g;
        p.a.*.next = Option.Some(loc);
    };
    f(View { a: na });
    return 0;
}
"#,
        None,
    );

    // 3. Returning View from local closure (p: View) => p and escaping past scope owner `g` MUST be rejected with E-SAFETY-SOLVE.
    expect_safe_reject(
        &dir,
        "closure_view_return_escape_scope",
        r#"
struct A { x: i64 }
struct @G { head: A@? }
struct View { a: A@ }
pub fn main() -> i32 {
    var escaped: Option<View> = Option.None;
    {
        var g = G { head: Option.None };
        let obj = A { x: 42 }@g;
        let f = (p: View) => p;
        escaped = Option.Some(f(View { a: obj }));
    }
    return escaped match {
        Option.Some(v) => i32(v.a.*.x),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );

    // 4. Returning Pair from local closure (p: Pair) => p and escaping past inner scope owner `g2` MUST be rejected with E-SAFETY-SOLVE.
    expect_safe_reject(
        &dir,
        "closure_pair_return_inner_escape_scope",
        r#"
struct A { x: i64 }
struct @G { head: A@? }
struct Pair { a: A@, b: A@ }
pub fn main() -> i32 {
    var g1 = G { head: Option.None };
    let oa = A { x: 1 }@g1;
    var escaped: Option<Pair> = Option.None;
    {
        var g2 = G { head: Option.None };
        let ob = A { x: 2 }@g2;
        let f = (p: Pair) => p;
        escaped = Option.Some(f(Pair { a: oa, b: ob }));
    }
    return escaped match {
        Option.Some(p) => i32(p.b.*.x),
        Option.None() => 0,
    };
}
"#,
        Some("E-SAFETY-SOLVE"),
    );
}
