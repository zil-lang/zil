use zil_base::{FileId, ModuleId, SourceUnit};
use zil_syntax::ast::{ItemKind, MetaItem};
use zil_syntax::formal::{
    AfterPhase, FormalClause, FormalDecl, FormalExpr, FormalStmtNode, meta_item_to_formal_item,
    parse_formal_item, parse_formal_stmt, parse_zilp_source, strip_formal_and_ghost,
};

fn src(text: &str) -> SourceUnit {
    SourceUnit::new(FileId(99), ModuleId(99), "formal_test.zil", text)
}

#[test]
fn contextual_ghost_never_breaks_ordinary_identifiers() {
    let code = r#"
struct Holder {
    ghost: i64,
}

fn use_ghost(ghost: i64) -> i64 {
    let h = Holder { ghost: ghost };
    return h.ghost + ghost;
}
"#;
    let parsed = zil_syntax::parse(&src(code));
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics);
    assert!(
        !parsed.module.has_formal_or_ghost,
        "ordinary identifier named `ghost` must not trigger formal/ghost mode"
    );
}

#[test]
fn formal_directives_and_ghost_modifiers_parse_and_roundtrip() {
    let code = r#"
#ghost linear struct FdPerm {
    fd: i32,
}

#model fn wanted(xs: Seq<i64>, q: String) -> Seq<i64> {
    xs.filter(it => matches_query(it, q)).map(it => it.id)
}

#lemma split(a: Seq<i64>, b: Seq<i64>, q: String) {
    decreases a.len()
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof {
        induct a {
            base => refl
            step => cases matches_query(head, q) {
                true => ih
                false => ih
            }
        }
    }
}

#protocol OrderedChunks(gen: i64, expected: Seq<i64>) {
    var delivered = empty()
    var finished = false
    after[phase=all] on_chunk(g, xs, last) -> ok {
        assert g == gen
        assert !finished
        if ok {
            delivered = delivered ++ xs
            assert delivered.is_prefix_of(expected)
            if last {
                assert delivered == expected
                finished = true
            }
        }
    }
    ensures delivered.is_prefix_of(expected)
}

pub trait Combiner<T> {
    #model fn view(self^) -> Seq<T>
    fn push(self~, x: T);
    #spec push {
        ensures self.view() == old(self.view()) ++ [old(x)]
    }
    #law assoc(a: Seq<T>, b: Seq<T>, c: Seq<T>) {
        (a ++ b) ++ c == a ++ (b ++ c)
    }
}

struct File {
    fd: i32,
    ghost perm: FdPerm,
}

#inv File {
    self.fd >= 0
}

pub fn binary_search(xs: Vec<i64>^, key: i64, ghost sorted: Proof<Sorted(xs)>) -> i64 {
    #reason "binary search requires sorted input"
    #invariant key == key
    #proof {
        smt
    }
    return 0;
}

#spec binary_search {
    no_trap
    ensures result >= -1
}

#axiom "POSIX close releases descriptor" posix_close(fd: i32): fd >= 0
"#;
    let parsed = zil_syntax::parse(&src(code));
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics);
    assert!(parsed.module.has_formal_or_ghost);

    // Round-trip through AST printer and re-parse.
    let printed = zil_syntax::print::print_module(&parsed.module);
    let reparsed = zil_syntax::parse(&src(&printed));
    assert!(
        reparsed.is_ok(),
        "round-trip print failed:\n{printed}\n{:#?}",
        reparsed.diagnostics
    );

    // Lazily parse every top-level formal item via `meta_item_to_formal_item` + `parse_formal_item`.
    let mut parsed_kinds = Vec::new();
    for item in &parsed.module.items {
        if let ItemKind::Meta(meta) = &item.kind
            && let Some(fi) = meta_item_to_formal_item(meta, code)
        {
            let decl = parse_formal_item(&fi)
                .unwrap_or_else(|e| panic!("failed to parse {:?}: {}", fi.kind, e.message));
            match &decl {
                FormalDecl::Protocol(p) => {
                    assert_eq!(p.name, "OrderedChunks");
                    assert!(p.clauses.iter().any(|c| matches!(
                        c,
                        FormalClause::After(a) if a.phase == AfterPhase::All && a.callee == "on_chunk"
                    )));
                }
                FormalDecl::Model(m) => {
                    assert_eq!(m.name, "wanted");
                    assert!(m.body.is_some());
                }
                FormalDecl::Lemma(l) => {
                    assert_eq!(l.name, "split");
                    assert!(l.decreases.is_some());
                    assert_eq!(l.ensures.len(), 1);
                    assert_eq!(l.proof.len(), 1);
                }
                FormalDecl::GhostStruct(g) => {
                    assert!(g.linear);
                    assert_eq!(g.name, "FdPerm");
                }
                FormalDecl::Axiom(a) => {
                    assert_eq!(a.name, "posix_close");
                    assert_eq!(a.reason, "POSIX close releases descriptor");
                }
                FormalDecl::Spec(s) => {
                    assert_eq!(s.target, vec!["binary_search".to_owned()]);
                    assert!(s.clauses.contains(&FormalClause::NoTrap));
                }
                FormalDecl::Inv(inv) => {
                    assert_eq!(inv.target, vec!["File".to_owned()]);
                }
                _ => {}
            }
            parsed_kinds.push(fi.kind);
        }
    }
    assert_eq!(parsed_kinds.len(), 7);

    // Also verify formal statements inside `binary_search`.
    let bs_fn = parsed
        .module
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Function(f) if f.name == "binary_search" => Some(f),
            _ => None,
        })
        .expect("binary_search fn");
    let zil_syntax::ast::FunctionBody::Block(body) = &bs_fn.body else {
        panic!("expected block body");
    };
    let mut parsed_stmts = Vec::new();
    for st in &body.statements {
        if let zil_syntax::ast::StmtKind::Meta(zil_syntax::ast::MetaStatement::Formal(fs)) =
            &st.kind
        {
            parsed_stmts.push(parse_formal_stmt(fs).expect("formal stmt parses"));
        }
    }
    assert!(matches!(parsed_stmts[0], FormalStmtNode::Reason(_)));
    assert!(matches!(
        parsed_stmts[1],
        FormalStmtNode::Invariant(FormalExpr::Binary { .. })
    ));
    assert!(matches!(parsed_stmts[2], FormalStmtNode::Proof(_)));

    // Verify strip_formal_and_ghost erases every formal item, formal stmt, ghost param, ghost field.
    let stripped = strip_formal_and_ghost(&parsed.module);
    assert!(!stripped.has_formal_or_ghost);
    assert!(stripped.items.iter().all(|it| !matches!(
        it.kind,
        ItemKind::Meta(MetaItem::Formal(_) | MetaItem::Spec { .. } | MetaItem::Proof { .. })
    )));
    let file_struct = stripped
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Aggregate(a) if a.name == "File" => Some(a),
            _ => None,
        })
        .expect("File struct");
    assert_eq!(file_struct.fields.len(), 1);
    assert_eq!(file_struct.fields[0].name, "fd");

    let bs_stripped = stripped
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Function(f) if f.name == "binary_search" => Some(f),
            _ => None,
        })
        .expect("binary_search stripped");
    assert_eq!(bs_stripped.params.len(), 2, "ghost param must be erased");
}

#[test]
fn zilp_sidecar_rejects_runtime_functions() {
    let good = src(r#"
#proof run_chunked_search {
    invariant delivered == wanted(items[..cursor], query)
}
"#);
    let items = parse_zilp_source(&good).expect("valid .zilp");
    assert_eq!(items.len(), 1);

    let bad = src("fn sneaky() -> i64 { return 1; }");
    let err = parse_zilp_source(&bad).expect_err("runtime fn in .zilp must be rejected");
    assert_eq!(err[0].code, "E-PROVE-SIDECAR-ITEM");
}

#[test]
fn enum_record_variant_ghost_fields_are_erased() {
    let code = r#"
enum Packet {
    Empty,
    Payload {
        len: i64,
        ghost witness: i64,
    },
}
"#;
    let parsed = zil_syntax::parse(&src(code));
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics);
    assert!(
        parsed.module.has_formal_or_ghost,
        "enum record variant with ghost field must set has_formal_or_ghost"
    );

    let stripped = strip_formal_and_ghost(&parsed.module);
    assert!(!stripped.has_formal_or_ghost);
    let enum_decl = stripped
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Enum(e) if e.name == "Packet" => Some(e),
            _ => None,
        })
        .expect("Packet enum");
    let payload = enum_decl
        .variants
        .iter()
        .find(|v| v.name == "Payload")
        .expect("Payload variant");
    match &payload.fields {
        zil_syntax::ast::VariantFields::Record(fields) => {
            assert_eq!(fields.len(), 1, "ghost field must be stripped from variant");
            assert_eq!(fields[0].name, "len");
        }
        other => panic!("expected record variant fields, got {other:?}"),
    }
}

#[test]
fn struct_body_rejects_public_formal_meta_items() {
    let code = r#"
struct Broken {
    x: i64,
    pub #proof { smt }
}
"#;
    let parsed = zil_syntax::parse(&src(code));
    assert!(
        !parsed.is_ok(),
        "pub #proof inside struct body must be rejected"
    );
    assert!(
        parsed
            .diagnostics
            .iter()
            .any(|d| d.code == "E-PARSE-META-MODIFIER"),
        "expected E-PARSE-META-MODIFIER, got: {:#?}",
        parsed.diagnostics
    );
}
