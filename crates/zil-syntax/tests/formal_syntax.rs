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

#[test]
fn wave_f_a_arbitrary_precision_integers_never_truncate_to_i64() {
    use zil_base::Span;
    use zil_syntax::ast::{FormalItem, FormalItemKind, FormalOrigin};
    use zil_syntax::formal::{FormalInt, FormalUnOp};

    let mk_spec = |payload: &str| FormalItem {
        kind: FormalItemKind::Spec,
        raw: payload.to_owned(),
        span: Span::new(FileId(0), 0, payload.len()),
        public: false,
        origin: FormalOrigin::Inline,
    };

    let payload = r#"big {
        ensures a == 18446744073709551615
        ensures b == -9223372036854775808
        ensures c == 340282366920938463463374607431768211455
        ensures d == 0xFFFF_FFFF_FFFF_FFFF
        ensures e == 0b1010_0101
        ensures f == 0o777
    }"#;
    let FormalDecl::Spec(sp) = parse_formal_item(&mk_spec(payload)).expect("parse big ints") else {
        panic!("expected Spec");
    };
    assert_eq!(sp.clauses.len(), 6);

    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[0] {
        assert_eq!(
            rhs.as_ref(),
            &FormalExpr::Int(FormalInt::from_u64(u64::MAX))
        );
    } else {
        panic!("expected binary eq");
    }

    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[1] {
        match rhs.as_ref() {
            FormalExpr::Unary {
                op: FormalUnOp::Neg,
                expr,
            } => {
                assert_eq!(
                    expr.as_ref(),
                    &FormalExpr::Int(FormalInt::from_u64(9223372036854775808))
                );
            }
            FormalExpr::Int(v) => assert_eq!(v, &FormalInt::from_i64(i64::MIN)),
            other => panic!("unexpected i64::MIN AST: {other:?}"),
        }
    } else {
        panic!("expected binary eq");
    }

    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[2] {
        assert_eq!(rhs.as_ref(), &FormalExpr::Int(FormalInt::from(u128::MAX)));
    } else {
        panic!("expected binary eq");
    }

    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[3] {
        assert_eq!(
            rhs.as_ref(),
            &FormalExpr::Int(FormalInt::from_u64(u64::MAX))
        );
    }
    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[4] {
        assert_eq!(
            rhs.as_ref(),
            &FormalExpr::Int(FormalInt::from_i64(0b10100101))
        );
    }
    if let FormalClause::Ensures(FormalExpr::Binary { rhs, .. }) = &sp.clauses[5] {
        assert_eq!(rhs.as_ref(), &FormalExpr::Int(FormalInt::from_i64(0o777)));
    }

    for bad in [
        "f { ensures x == 0x }",
        "f { ensures x == 0b102 }",
        "f { ensures x == 0o88 }",
        "f { ensures x == 123abc }",
    ] {
        assert!(
            parse_formal_item(&mk_spec(bad)).is_err(),
            "malformed literal MUST be rejected: {bad}"
        );
    }
}

#[test]
fn wave_f_a_strict_lexer_parser_wrapping_bitwise_cast_stable_and_provenance() {
    use zil_base::Span;
    use zil_syntax::ast::{FormalItem, FormalItemKind, FormalOrigin, FormalStmt, FormalStmtKind};
    use zil_syntax::formal::{
        FormalBinOp, FormalInt, meta_item_to_formal_item_with_meta, parse_formal_meta_item_spanned,
        parse_formal_stmt_spanned,
    };

    let mk_spec = |payload: &str| FormalItem {
        kind: FormalItemKind::Spec,
        raw: payload.to_owned(),
        span: Span::new(FileId(0), 0, payload.len()),
        public: false,
        origin: FormalOrigin::Inline,
    };

    // Strict lexer & parser rejection checks:
    assert!(parse_formal_item(&mk_spec("f { ensures x == $y }")).is_err());
    assert!(parse_formal_item(&mk_spec("f { ensures x == `y }")).is_err());
    assert!(parse_formal_item(&mk_spec("f { ensures x == 1 } trailing")).is_err());
    assert!(parse_formal_item(&mk_spec("f { ensures forall x: , x == x }")).is_err());
    assert!(parse_formal_item(&mk_spec("f { ensures forall x: +++, x == x }")).is_err());
    assert!(parse_formal_item(&mk_spec("f { x == 1 }")).is_err());
    assert!(parse_formal_item(&mk_spec("f { bogus_clause x == 1 }")).is_err());

    let bad_stmt_full = "#assert x == 1 trailing_garbage";
    let bad_stmt = FormalStmt {
        kind: FormalStmtKind::Assert,
        raw: "x == 1 trailing_garbage".to_owned(),
        span: Span::new(FileId(0), 0, bad_stmt_full.len()),
    };
    assert!(parse_formal_stmt(&bad_stmt).is_err());
    assert!(parse_formal_stmt_spanned(FileId(0), bad_stmt_full, &bad_stmt).is_err());

    // `#inv` still allows bare invariant propositions.
    let inv_payload = "Counter { self.value >= 0 }";
    let inv_item = FormalItem {
        kind: FormalItemKind::Inv,
        raw: inv_payload.to_owned(),
        span: Span::new(FileId(0), 0, inv_payload.len()),
        public: false,
        origin: FormalOrigin::Inline,
    };
    assert!(parse_formal_item(&inv_item).is_ok());

    // Wrapping, bitwise, cast, postfix borrow `^` vs binary `BitXor`:
    let ops_payload = r#"ops {
        ensures (a +% b) -% (c *% d) == -%e
        ensures ((x & y) | (z ^ w)) == ~u
        ensures (v << 2) == (v >> 1)
        ensures (x :> u32) == 7
        ensures req.query^ == 0
    }"#;
    let FormalDecl::Spec(sp) = parse_formal_item(&mk_spec(ops_payload)).expect("parse ops") else {
        panic!("expected Spec");
    };
    assert_eq!(sp.clauses.len(), 5);
    if let FormalClause::Ensures(FormalExpr::Binary { lhs, .. }) = &sp.clauses[3] {
        assert_eq!(
            lhs.as_ref(),
            &FormalExpr::Cast {
                expr: Box::new(FormalExpr::Ident("x".to_owned())),
                ty: "u32".to_owned(),
            }
        );
    } else {
        panic!("expected Cast eq");
    }

    let xor_stmt = FormalStmt {
        kind: FormalStmtKind::Assert,
        raw: "a ^ b == c".to_owned(),
        span: Span::new(FileId(0), 0, 10),
    };
    assert_eq!(
        parse_formal_stmt(&xor_stmt).expect("parse a ^ b == c"),
        FormalStmtNode::Assert(FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: Box::new(FormalExpr::Binary {
                op: FormalBinOp::BitXor,
                lhs: Box::new(FormalExpr::Ident("a".to_owned())),
                rhs: Box::new(FormalExpr::Ident("b".to_owned())),
            }),
            rhs: Box::new(FormalExpr::Ident("c".to_owned())),
        })
    );

    // Full `stable` expression preservation:
    let stable_payload = "f { stable xs[0]\n stable xs.len()\n stable missing[0]\n ensures true }";
    let FormalDecl::Spec(st_sp) = parse_formal_item(&mk_spec(stable_payload)).expect("stable")
    else {
        panic!("expected Spec");
    };
    assert_eq!(
        st_sp.clauses[0],
        FormalClause::Stable(FormalExpr::Index {
            base: Box::new(FormalExpr::Ident("xs".to_owned())),
            index: Box::new(FormalExpr::Int(FormalInt::from_i64(0))),
        })
    );

    // `pub #spec` visibility and `.zilp` sidecar provenance:
    let zil_src = r#"
pub fn probe(x: i32) -> i32 { return x + 1; }
pub #spec probe { no_trap }
#spec probe { requires x < 10; ensures result > x }
"#;
    let parsed = zil_syntax::parse(&src(zil_src));
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics);
    let metas: Vec<_> = parsed
        .module
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Meta(m) => Some((it.public, m)),
            _ => None,
        })
        .collect();
    assert_eq!(metas.len(), 2);
    assert!(metas[0].0);
    assert!(!metas[1].0);
    let fi0 =
        meta_item_to_formal_item_with_meta(metas[0].1, metas[0].0, FormalOrigin::Inline, zil_src)
            .expect("fi0");
    let FormalDecl::Spec(sp0) = parse_formal_item(&fi0).expect("parse sp0") else {
        panic!("expected Spec");
    };
    assert!(sp0.is_public);
    assert_eq!(sp0.origin, FormalOrigin::Inline);
    assert!(
        parse_formal_meta_item_spanned(FileId(99), zil_src, metas[0].1)
            .expect("formal meta item")
            .is_ok()
    );

    let sidecar_unit = SourceUnit::new(
        FileId(100),
        ModuleId(100),
        "probe.zilp",
        "#spec probe { requires x < 2147483647; ensures result == result }\n",
    );
    let items = parse_zilp_source(&sidecar_unit).expect("parse sidecar");
    assert_eq!(items.len(), 1);
    assert!(!items[0].public);
    assert_eq!(
        items[0].origin,
        FormalOrigin::Sidecar("probe.zilp".to_owned())
    );
    let FormalDecl::Spec(side_sp) = parse_formal_item(&items[0]).expect("parse sidecar spec")
    else {
        panic!("expected Spec");
    };
    assert!(!side_sp.is_public);
    assert_eq!(
        side_sp.origin,
        FormalOrigin::Sidecar("probe.zilp".to_owned())
    );
}
