use super::*;
use std::time::Duration;
fn key(n: u8) -> QueryKey {
    QueryKey {
        module: ModuleId(n as u32),
        phase: Phase::Types,
        input: Fingerprint::of(&[n]),
        rules: Fingerprint::of(b"rules"),
        target: Fingerprint::of(b"target"),
    }
}
fn fingerprints() -> ResultFingerprints {
    ResultFingerprints {
        semantic: Fingerprint::of(b"contract"),
        abi: Fingerprint::of(b"abi"),
        private_implementation: Fingerprint::of(b"body"),
        source_positions: Fingerprint::of(b"positions"),
        build_inputs: Fingerprint::of(b"build"),
    }
}
fn publish(
    db: &mut Database,
    id: u8,
    fps: ResultFingerprints,
    dependencies: Vec<Dependency>,
) -> Arc<QuerySnapshot> {
    db.begin(key(id)).unwrap();
    db.publish(
        key(id),
        ResultCategory::Success,
        fps,
        dependencies,
        vec![id],
    )
    .unwrap()
}
fn edge(id: u8, kind: FingerprintKind, fps: &ResultFingerprints) -> Dependency {
    Dependency {
        key: key(id),
        kind,
        observed: fps.get(kind),
    }
}

#[test]
fn all_fingerprint_kinds_control_the_actual_transitive_invalidation_set() {
    let kinds = [
        FingerprintKind::Semantic,
        FingerprintKind::Abi,
        FingerprintKind::PrivateImplementation,
        FingerprintKind::SourcePositions,
        FingerprintKind::BuildInputs,
    ];
    for (changed_index, kind) in kinds.into_iter().enumerate() {
        let mut db = Database::default();
        let old = fingerprints();
        publish(&mut db, 0, old.clone(), vec![]);
        let mut original = Vec::new();
        for (index, edge_kind) in kinds.into_iter().enumerate() {
            original.push(publish(
                &mut db,
                index as u8 + 1,
                old.clone(),
                vec![edge(0, edge_kind, &old)],
            ));
            publish(
                &mut db,
                index as u8 + 11,
                old.clone(),
                vec![edge(index as u8 + 1, FingerprintKind::Semantic, &old)],
            );
        }
        let mut new = old.clone();
        let changed = Fingerprint::of(b"changed");
        match kind {
            FingerprintKind::Semantic => new.semantic = changed,
            FingerprintKind::Abi => new.abi = changed,
            FingerprintKind::PrivateImplementation => new.private_implementation = changed,
            FingerprintKind::SourcePositions => new.source_positions = changed,
            FingerprintKind::BuildInputs => new.build_inputs = changed,
        }
        // Replacing a published producer triggers invalidation without relying
        // on callers remembering a separate invalidate operation.
        publish(&mut db, 0, new, vec![]);
        for (index, previous) in original.iter().enumerate() {
            let direct = db.read(&key(index as u8 + 1)).unwrap();
            let indirect = db.read(&key(index as u8 + 11)).unwrap();
            if index == changed_index {
                assert!(direct.is_none());
                assert!(indirect.is_none());
            } else {
                assert!(Arc::ptr_eq(&direct.unwrap(), previous));
                assert!(indirect.is_some());
            }
        }
    }
}

#[test]
fn dependency_cycles_and_active_ancestors_cannot_be_observed_or_published() {
    let mut db = Database::default();
    let fps = fingerprints();
    publish(&mut db, 0, fps.clone(), vec![]);
    publish(
        &mut db,
        1,
        fps.clone(),
        vec![edge(0, FingerprintKind::Semantic, &fps)],
    );
    publish(
        &mut db,
        2,
        fps.clone(),
        vec![edge(1, FingerprintKind::Semantic, &fps)],
    );
    db.begin(key(0)).unwrap();
    assert_eq!(db.read(&key(2)).unwrap_err().code, "E-QUERY-CYCLE");
    let error = db
        .publish(
            key(0),
            ResultCategory::Success,
            fps.clone(),
            vec![edge(2, FingerprintKind::Semantic, &fps)],
            vec![],
        )
        .unwrap_err();
    assert_eq!(error.code, "E-QUERY-CYCLE");
    assert_eq!(db.active_count(), 0);
    assert!(db.read(&key(2)).unwrap().is_some());
}

#[test]
fn stale_input_and_cancelled_publication_abort_the_active_record() {
    let mut db = Database::default();
    db.begin(key(1)).unwrap();
    let error = db
        .publish(
            key(1),
            ResultCategory::Success,
            fingerprints(),
            vec![Dependency {
                key: key(2),
                kind: FingerprintKind::Abi,
                observed: Fingerprint::ZERO,
            }],
            vec![],
        )
        .unwrap_err();
    assert_eq!(error.code, "E-QUERY-STALE-INPUT");
    assert_eq!(db.active_count(), 0);
    db.begin(key(1)).unwrap();
    assert_eq!(
        db.publish(
            key(1),
            ResultCategory::Cancelled,
            fingerprints(),
            vec![],
            vec![]
        )
        .unwrap_err()
        .code,
        "E-QUERY-INCOMPLETE"
    );
    assert!(db.is_empty());
    assert_eq!(db.active_count(), 0);
}

#[test]
fn cancellation_is_shared_and_deadlines_do_not_require_background_threads() {
    let token = CancellationToken::default();
    let other = token.clone();
    assert!(!token.is_cancelled());
    other.cancel();
    assert_eq!(
        token.check(Phase::Analyze).unwrap_err().category,
        ResultCategory::Cancelled
    );
    let deadline = CancellationToken::with_timeout(Duration::ZERO);
    assert!(deadline.is_cancelled());
}

// Frozen pre-084 algorithm: test-only complete scan, including absent keys.
// It must remain independent of Database::invalidate's shortcut.
fn legacy_invalidated(
    snapshots: &BTreeMap<QueryKey, Arc<QuerySnapshot>>,
    producer: &QueryKey,
    new: &ResultFingerprints,
) -> BTreeSet<QueryKey> {
    let mut gone = BTreeSet::new();
    loop {
        let next = snapshots
            .iter()
            .filter(|(candidate, value)| {
                !gone.contains(*candidate)
                    && value.dependencies.iter().any(|dependency| {
                        (dependency.key == *producer
                            && new.get(dependency.kind) != dependency.observed)
                            || gone.contains(&dependency.key)
                    })
            })
            .map(|(candidate, _)| candidate.clone())
            .collect::<Vec<_>>();
        if next.is_empty() {
            return gone;
        }
        gone.extend(next);
    }
}

fn assert_closed(db: &Database) {
    for snapshot in db.snapshots.values() {
        for dependency in &snapshot.dependencies {
            assert!(db.snapshots.contains_key(&dependency.key));
        }
    }
}

#[test]
fn absent_producers_match_legacy_scanning_on_reachable_dags_and_after_eviction() {
    let kinds = [
        FingerprintKind::Semantic,
        FingerprintKind::Abi,
        FingerprintKind::PrivateImplementation,
        FingerprintKind::SourcePositions,
        FingerprintKind::BuildInputs,
    ];
    let old = fingerprints();
    let changed = Fingerprint::of(b"084-changed");
    let mut compared = 0;
    // All 64 topologically numbered four-node DAGs, five rotations of edge
    // kinds, each existing/absent producer and each changed/unchanged result.
    // Duplicated edges are intentional and cannot enlarge the lost-node set.
    for mask in 0..64u8 {
        for rotation in 0..kinds.len() {
            for producer in 0..=4u8 {
                for change in 0..=kinds.len() {
                    let mut db = Database::default();
                    for consumer in 0..4u8 {
                        let mut dependencies = Vec::new();
                        for input in 0..consumer {
                            let bit = consumer * consumer.saturating_sub(1) / 2 + input;
                            if mask & (1 << bit) != 0 {
                                let kind = kinds[(bit as usize + rotation) % kinds.len()];
                                let dependency = edge(input, kind, &old);
                                dependencies.push(dependency.clone());
                                if bit % 2 == 0 {
                                    dependencies.push(dependency);
                                }
                            }
                        }
                        publish(&mut db, consumer, old.clone(), dependencies);
                    }
                    assert_closed(&db);
                    let mut new = old.clone();
                    match change {
                        0 => new.semantic = changed,
                        1 => new.abi = changed,
                        2 => new.private_implementation = changed,
                        3 => new.source_positions = changed,
                        4 => new.build_inputs = changed,
                        _ => {}
                    }
                    let original = db.snapshots.clone();
                    let expected = legacy_invalidated(&original, &key(producer), &new);
                    let actual = db.invalidate(&key(producer), &new);
                    assert_eq!(actual, expected.iter().cloned().collect::<Vec<_>>());
                    assert_eq!(db.len(), original.len() - expected.len());
                    assert_closed(&db);
                    for (id, snapshot) in &original {
                        if expected.contains(id) {
                            assert!(db.read(id).unwrap().is_none());
                        } else {
                            assert!(Arc::ptr_eq(&db.read(id).unwrap().unwrap(), snapshot));
                        }
                    }
                    // Deleted keys also have no surviving incoming edges.
                    // Restore in topological order through the real publish API.
                    for deleted in &expected {
                        assert!(db.invalidate(deleted, &new).is_empty());
                        let snapshot = &original[deleted];
                        publish(
                            &mut db,
                            deleted.module.0 as u8,
                            snapshot.fingerprints.clone(),
                            snapshot.dependencies.clone(),
                        );
                        assert_closed(&db);
                    }
                    assert_eq!(db.len(), original.len());
                    // The public replacement path must retain kind-selective
                    // transitive invalidation, including producers with inputs.
                    let dependencies = original
                        .get(&key(producer))
                        .map_or_else(Vec::new, |s| s.dependencies.clone());
                    publish(&mut db, producer, new, dependencies);
                    for id in original.keys() {
                        assert_eq!(db.read(id).unwrap().is_none(), expected.contains(id));
                    }
                    assert_closed(&db);
                    assert_eq!(db.active_count(), 0);
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(compared, 9_600);
}

#[test]
fn absent_invalidation_preserves_active_queries_revision_and_published_identity() {
    let mut db = Database::default();
    let fps = fingerprints();
    let snapshot = publish(&mut db, 0, fps.clone(), vec![]);
    publish(
        &mut db,
        1,
        fps.clone(),
        vec![edge(0, FingerprintKind::Semantic, &fps)],
    );
    db.begin(key(0)).unwrap();
    let revision = db.revision;
    assert!(
        db.invalidate(&key(7), &ResultFingerprints::default())
            .is_empty()
    );
    assert_eq!(db.revision, revision);
    assert_eq!(db.active_count(), 1);
    assert_eq!(db.read(&key(1)).unwrap_err().code, "E-QUERY-CYCLE");
    db.abort(&key(0));
    assert!(Arc::ptr_eq(&db.read(&key(0)).unwrap().unwrap(), &snapshot));
    assert_closed(&db);
    db.clear();
    assert!(db.invalidate(&key(0), &fps).is_empty());
    assert_eq!(db.active_count(), 0);
    publish(&mut db, 0, fps, vec![]);
    assert_closed(&db);
}

#[test]
fn failed_new_publications_cannot_create_forward_edges_or_replace_old_snapshots() {
    let mut db = Database::default();
    let fps = fingerprints();
    let snapshot = publish(&mut db, 0, fps.clone(), vec![]);
    for status in [ResultCategory::Cancelled, ResultCategory::InfraError] {
        db.begin(key(1)).unwrap();
        let error = db
            .publish(key(1), status, fps.clone(), vec![], vec![])
            .unwrap_err();
        assert_eq!(error.code, "E-QUERY-INCOMPLETE");
        assert_eq!(db.active_count(), 0);
        assert_eq!(db.len(), 1);
    }
    let error = db
        .publish(key(1), ResultCategory::Success, fps.clone(), vec![], vec![])
        .unwrap_err();
    assert_eq!(error.code, "E-QUERY-NOT-ACTIVE");
    db.begin(key(1)).unwrap();
    let error = db
        .publish(
            key(1),
            ResultCategory::Success,
            fps.clone(),
            vec![edge(2, FingerprintKind::Semantic, &fps)],
            vec![],
        )
        .unwrap_err();
    assert_eq!(error.code, "E-QUERY-STALE-INPUT");
    assert_eq!(db.active_count(), 0);
    assert!(db.invalidate(&key(2), &fps).is_empty());
    assert!(Arc::ptr_eq(&db.read(&key(0)).unwrap().unwrap(), &snapshot));
    assert_closed(&db);
}

#[test]
fn collecting_raw_roots_keeps_transitive_receipts_and_current_invalidation() {
    let mut db = Database::default();
    let fps = fingerprints();
    publish(&mut db, 0, fps.clone(), vec![]);
    publish(
        &mut db,
        1,
        fps.clone(),
        vec![edge(0, FingerprintKind::Semantic, &fps)],
    );
    let root = publish(
        &mut db,
        2,
        fps.clone(),
        vec![edge(1, FingerprintKind::Abi, &fps)],
    );
    publish(&mut db, 3, fps.clone(), vec![]);
    db.retain_reachable([&key(2)]);
    assert_eq!(db.len(), 3);
    assert!(Arc::ptr_eq(&root, &db.read(&key(2)).unwrap().unwrap()));
    assert!(db.read(&key(3)).unwrap().is_none());
    let mut changed = fps;
    changed.semantic = Fingerprint::of(b"changed after raw eviction");
    publish(&mut db, 0, changed, vec![]);
    assert!(db.read(&key(2)).unwrap().is_none());
    db.retain_reachable(std::iter::empty());
    assert!(db.is_empty());
}

#[test]
fn collection_does_not_interrupt_an_active_query() {
    let mut db = Database::default();
    publish(&mut db, 0, fingerprints(), vec![]);
    db.begin(key(1)).unwrap();
    db.retain_reachable(std::iter::empty());
    assert_eq!(db.len(), 1);
    assert_eq!(db.active_count(), 1);
    db.abort(&key(1));
    db.retain_reachable(std::iter::empty());
    assert!(db.is_empty());
}

fn obs_node(module: &str, name: &str, kind: QueryKind) -> NodeKey {
    NodeKey::new(
        DefKey::symbol(module, "val", "fn", name),
        kind,
        Fingerprint::ZERO,
    )
}

#[test]
fn observed_early_cutoff_and_dimension_isolation() {
    let mut g = ObservedGraph::<String>::new();
    let leaf = obs_node("leaf", "compute", QueryKind::FnEffects);
    let caller = obs_node("c0", "run", QueryKind::FnBody);

    let mut leaf_dims = std::collections::BTreeMap::new();
    leaf_dims.insert(Dimension::Signature, Fingerprint::of(b"sig-v1"));
    leaf_dims.insert(Dimension::Effects, Fingerprint::of(b"eff-v1"));
    leaf_dims.insert(Dimension::Implementation, Fingerprint::of(b"impl-plus-1"));
    let d1 = g.publish(
        leaf.clone(),
        Fingerprint::of(b"leaf-src-1"),
        ComputedNode {
            value: Some("plus1".into()),
            dimensions: leaf_dims.clone(),
            edges: Vec::new(),
        },
    );
    assert!(d1.changed_dimensions.contains(&Dimension::Effects));
    assert_eq!(g.get(&leaf).unwrap().changed_at(Dimension::Effects), 1);

    // Caller observes ONLY Signature and Effects (not Implementation).
    let caller_in = Fingerprint::of(b"caller-src-1");
    let out1 = g
        .ensure(
            caller.clone(),
            caller_in,
            |_g, _p| Ok(()),
            |g, rec| {
                let s = g.observe_dimension(&leaf, Dimension::Signature, rec);
                let e = g.observe_dimension(&leaf, Dimension::Effects, rec);
                let mut dims = std::collections::BTreeMap::new();
                dims.insert(
                    Dimension::Implementation,
                    Fingerprint::of(&[s.0, e.0].concat()),
                );
                Ok(ComputedNode {
                    value: Some("caller-v1".into()),
                    dimensions: dims,
                    edges: Vec::new(),
                })
            },
        )
        .unwrap();
    assert!(out1.was_recomputed());
    assert!(g.consumers_of(&leaf, Dimension::Effects).contains(&caller));
    assert!(
        !g.consumers_of(&leaf, Dimension::Implementation)
            .contains(&caller)
    );

    // Revision 2: edit leaf body `+1` -> `+2` (Implementation changes, Signature & Effects identical).
    let rev2 = g.advance_revision();
    let mut leaf_dims_v2 = leaf_dims.clone();
    leaf_dims_v2.insert(Dimension::Implementation, Fingerprint::of(b"impl-plus-2"));
    let d2 = g.publish(
        leaf.clone(),
        Fingerprint::of(b"leaf-src-2"),
        ComputedNode {
            value: Some("plus2".into()),
            dimensions: leaf_dims_v2.clone(),
            edges: Vec::new(),
        },
    );
    assert_eq!(
        d2.changed_dimensions,
        std::collections::BTreeSet::from([Dimension::Implementation])
    );
    assert!(d2.affected_consumers.is_empty());
    assert_eq!(g.get(&leaf).unwrap().changed_at(Dimension::Effects), 1);
    assert_eq!(g.get(&leaf).unwrap().revision.verified_at, rev2);

    // Ensuring caller MUST early-cutoff without invoking compute!
    let out2 = g
        .ensure(
            caller.clone(),
            caller_in,
            |_g, _p| Ok(()),
            |_g, _rec| panic!("caller must early-cutoff when Effects/Signature did not change"),
        )
        .unwrap();
    assert_eq!(out2, EnsureOutcome::EarlyCutoff(Some("caller-v1".into())));
    assert_eq!(g.get(&caller).unwrap().revision.verified_at, rev2);

    // Revision 3: leaf changes Effects (e.g., return borrow provenance switches).
    let rev3 = g.advance_revision();
    let mut leaf_dims_v3 = leaf_dims_v2;
    leaf_dims_v3.insert(
        Dimension::Effects,
        Fingerprint::of(b"eff-v2-switched-provenance"),
    );
    let d3 = g.publish(
        leaf.clone(),
        Fingerprint::of(b"leaf-src-3"),
        ComputedNode {
            value: Some("switched".into()),
            dimensions: leaf_dims_v3,
            edges: Vec::new(),
        },
    );
    assert!(d3.changed_dimensions.contains(&Dimension::Effects));
    assert!(d3.affected_consumers.contains(&caller));
    assert_eq!(g.get(&leaf).unwrap().changed_at(Dimension::Effects), rev3);

    let out3 = g
        .ensure(
            caller.clone(),
            caller_in,
            |_g, _p| Ok(()),
            |g, rec| {
                let _ = g.observe_dimension(&leaf, Dimension::Signature, rec);
                let e = g.observe_dimension(&leaf, Dimension::Effects, rec);
                let mut dims = std::collections::BTreeMap::new();
                dims.insert(Dimension::Implementation, e);
                Ok(ComputedNode {
                    value: Some("caller-v2".into()),
                    dimensions: dims,
                    edges: Vec::new(),
                })
            },
        )
        .unwrap();
    assert!(out3.was_recomputed());
    assert_eq!(out3.value().map(String::as_str), Some("caller-v2"));
}

#[test]
fn observed_edge_switch_a_to_b_with_same_output_updates_reverse_index() {
    let mut g = ObservedGraph::<i64>::new();
    let a = obs_node("mod_a", "f", QueryKind::ItemInterface);
    let b = obs_node("mod_b", "f", QueryKind::ItemInterface);
    let c = obs_node("consumer", "use_it", QueryKind::FnBody);

    let same_sig =
        std::collections::BTreeMap::from([(Dimension::Signature, Fingerprint::of(b"i64"))]);
    g.publish(
        a.clone(),
        Fingerprint::of(b"a1"),
        ComputedNode {
            value: Some(1),
            dimensions: same_sig.clone(),
            edges: Vec::new(),
        },
    );
    g.publish(
        b.clone(),
        Fingerprint::of(b"b1"),
        ComputedNode {
            value: Some(1),
            dimensions: same_sig.clone(),
            edges: Vec::new(),
        },
    );

    // Rev 1: C reads A, produces deterministic output `10`.
    let out_dims = std::collections::BTreeMap::from([(Dimension::Effects, Fingerprint::of(b"10"))]);
    g.ensure(
        c.clone(),
        Fingerprint::of(b"c-reads-a"),
        |_g, _p| Ok(()),
        |g, rec| {
            let _ = g.observe_dimension(&a, Dimension::Signature, rec);
            Ok(ComputedNode {
                value: Some(10),
                dimensions: out_dims.clone(),
                edges: Vec::new(),
            })
        },
    )
    .unwrap();
    assert!(g.consumers_of(&a, Dimension::Signature).contains(&c));
    assert!(!g.consumers_of(&b, Dimension::Signature).contains(&c));

    // Rev 2: C edits to read B instead of A, STILL producing exact same output `10`!
    g.advance_revision();
    let out2 = g
        .ensure(
            c.clone(),
            Fingerprint::of(b"c-reads-b"),
            |_g, _p| Ok(()),
            |g, rec| {
                let _ = g.observe_dimension(&b, Dimension::Signature, rec);
                Ok(ComputedNode {
                    value: Some(10),
                    dimensions: out_dims.clone(),
                    edges: Vec::new(),
                })
            },
        )
        .unwrap();
    match out2 {
        EnsureOutcome::Recomputed { diff, .. } => {
            assert!(diff.changed_dimensions.is_empty());
            assert!(diff.edges_changed);
        }
        other => panic!("expected recomputed on direct input change, got {other:?}"),
    }
    // Reverse index MUST have moved from A to B!
    assert!(!g.consumers_of(&a, Dimension::Signature).contains(&c));
    assert!(g.consumers_of(&b, Dimension::Signature).contains(&c));

    // Rev 3: mutate B -> MUST notify C!
    g.advance_revision();
    let diff_b = g.publish(
        b.clone(),
        Fingerprint::of(b"b2"),
        ComputedNode {
            value: Some(2),
            dimensions: std::collections::BTreeMap::from([(
                Dimension::Signature,
                Fingerprint::of(b"i32"),
            )]),
            edges: Vec::new(),
        },
    );
    assert!(diff_b.affected_consumers.contains(&c));
}

#[test]
fn observed_negative_lookup_tombstone_and_failure_isolation() {
    let mut g = ObservedGraph::<String>::new();
    let missing_impl = obs_node("traits", "ImplForFoo", QueryKind::ImplBucket);
    let consumer = obs_node("app", "call_foo", QueryKind::FnBody);

    // Rev 1: negative lookup — `missing_impl` does not exist yet!
    let c_in = Fingerprint::of(b"app-v1");
    g.ensure(
        consumer.clone(),
        c_in,
        |_g, _p| Ok(()),
        |g, rec| {
            let fp = g.observe_dimension(&missing_impl, Dimension::NameVisibility, rec);
            assert_eq!(fp, tombstone_fingerprint());
            Ok(ComputedNode {
                value: Some("fallback".into()),
                dimensions: std::collections::BTreeMap::from([(
                    Dimension::Implementation,
                    Fingerprint::of(b"fallback"),
                )]),
                edges: Vec::new(),
            })
        },
    )
    .unwrap();
    assert!(
        g.consumers_of(&missing_impl, Dimension::NameVisibility)
            .contains(&consumer)
    );

    // Rev 2: `missing_impl` appears! Negative lookup consumer MUST be invalidated!
    g.advance_revision();
    let appear = g.publish(
        missing_impl.clone(),
        Fingerprint::of(b"impl-added"),
        ComputedNode {
            value: Some("impl".into()),
            dimensions: std::collections::BTreeMap::from([(
                Dimension::NameVisibility,
                Fingerprint::of(b"impl-present-v1"),
            )]),
            edges: Vec::new(),
        },
    );
    assert!(appear.affected_consumers.contains(&consumer));
    let out2 = g
        .ensure(
            consumer.clone(),
            c_in,
            |_g, _p| Ok(()),
            |g, rec| {
                let fp = g.observe_dimension(&missing_impl, Dimension::NameVisibility, rec);
                assert_ne!(fp, tombstone_fingerprint());
                Ok(ComputedNode {
                    value: Some("matched-impl".into()),
                    dimensions: std::collections::BTreeMap::from([(
                        Dimension::Implementation,
                        Fingerprint::of(b"matched"),
                    )]),
                    edges: Vec::new(),
                })
            },
        )
        .unwrap();
    assert!(out2.was_recomputed());
    assert_eq!(out2.value().map(String::as_str), Some("matched-impl"));

    // Rev 3: definition deleted -> publish tombstone -> consumer invalidated again!
    g.advance_revision();
    let del = g.publish_tombstone(missing_impl.clone(), Fingerprint::of(b"impl-deleted"));
    assert!(del.affected_consumers.contains(&consumer));

    // Rev 4: failure MUST NOT let a subsequent request read back stale success!
    g.advance_revision();
    let err = g
        .ensure(
            consumer.clone(),
            c_in,
            |_g, _p| Ok(()),
            |_g, _rec| Err(Diagnostic::error(Phase::Types, "E-BOOM", None, "broken")),
        )
        .unwrap_err();
    assert_eq!(err.code, "E-BOOM");
    assert_eq!(g.active_count(), 0);
    // Next ensure at same revision with same input MUST NOT hit ReusedAtRevision or EarlyCutoff!
    let mut ran_again = false;
    let out_retry = g
        .ensure(
            consumer.clone(),
            c_in,
            |_g, _p| Ok(()),
            |_g, _rec| {
                ran_again = true;
                Ok(ComputedNode {
                    value: Some("recovered".into()),
                    dimensions: std::collections::BTreeMap::new(),
                    edges: Vec::new(),
                })
            },
        )
        .unwrap();
    assert!(ran_again, "failed query must never serve stale success");
    assert!(out_retry.was_recomputed());
}

#[test]
fn observed_tarjan_scc_fixed_point_merge_split_and_cycle_rejection() {
    let f_a = obs_node("rec", "a", QueryKind::FnEffects);
    let f_b = obs_node("rec", "b", QueryKind::FnEffects);
    let f_leaf = obs_node("rec", "leaf", QueryKind::FnEffects);
    let nodes = vec![f_a.clone(), f_b.clone(), f_leaf.clone()];

    // Mutual recursion: a <-> b, b -> leaf (leaf suspends = true).
    let res = solve_scc_fixed_point(
        &nodes,
        |n| {
            if n == &f_a {
                vec![f_b.clone()]
            } else if n == &f_b {
                vec![f_a.clone(), f_leaf.clone()]
            } else {
                Vec::new()
            }
        },
        |_n| false,
        |n, vals| {
            if n == &f_leaf {
                Ok(true)
            } else if n == &f_b {
                Ok(*vals.get(&f_a).unwrap_or(&false) || *vals.get(&f_leaf).unwrap_or(&false))
            } else {
                Ok(*vals.get(&f_b).unwrap_or(&false))
            }
        },
        SccMode::FixedPoint { max_iterations: 16 },
    )
    .unwrap();
    // Sink SCC [leaf] first, then mutual SCC [a, b] published together!
    assert_eq!(res.sccs.len(), 2);
    assert_eq!(res.sccs[0], vec![f_leaf.clone()]);
    assert_eq!(res.sccs[1], vec![f_a.clone(), f_b.clone()]);
    assert_eq!(res.values.get(&f_a), Some(&true));
    assert_eq!(res.values.get(&f_b), Some(&true));
    assert_eq!(res.values.get(&f_leaf), Some(&true));

    // Removing b -> a splits the SCC into 3 singletons!
    let split = compute_tarjan_sccs(&nodes, |n| {
        if n == &f_a {
            vec![f_b.clone()]
        } else if n == &f_b {
            vec![f_leaf.clone()]
        } else {
            Vec::new()
        }
    });
    assert_eq!(split.len(), 3);

    // Illegal CT / proof cycle MUST be rejected under `SccMode::RejectCycles`!
    let cyc_err = solve_scc_fixed_point(
        &nodes,
        |n| {
            if n == &f_a {
                vec![f_b.clone()]
            } else if n == &f_b {
                vec![f_a.clone()]
            } else {
                Vec::new()
            }
        },
        |_n| false,
        |_n, _vals| Ok(false),
        SccMode::RejectCycles,
    )
    .unwrap_err();
    assert_eq!(cyc_err.code, "E-QUERY-CYCLE");
}
