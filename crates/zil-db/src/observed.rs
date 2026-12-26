//! Fine-grained observed-dependency query engine (`NodeKey`, per-dimension
//! `changed_at`, `verified_at`, reverse dependency index, negative lookups /
//! tombstones, and Tarjan SCC fixed-point publication).
//!
//! ## Trust Boundary
//! `verified_at` records ONLY that a node's observed dependency edges were
//! validated against the current input revision. It NEVER acts as a safety
//! verification capability (`zil-check`) or mathematical proof authority
//! (`zil-prove`).

use std::collections::{BTreeMap, BTreeSet};
use zil_base::{Diagnostic, Fingerprint, FingerprintBuilder, Phase, ResultCategory};

/// Domain-separated tombstone fingerprint published for deleted definitions
/// and observed by negative lookups (missing name, unmatched impl bucket).
pub const TOMBSTONE_TAG: &[u8] = b"ZIL-OBSERVED-TOMBSTONE-V1\0";

#[inline]
pub fn tombstone_fingerprint() -> Fingerprint {
    Fingerprint::of(TOMBSTONE_TAG)
}

/// Persistent definition identity independent of per-compilation numeric IDs
/// (`FnId`, `TyId`, `Local`, `BlockId`) and source byte offsets.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DefKey {
    pub package: String,
    pub logical_module: String,
    pub namespace: String,
    pub owner: String,
    pub item_kind: String,
    pub name: String,
    pub disambiguator: u32,
}

impl DefKey {
    pub fn module(logical_module: impl Into<String>) -> Self {
        Self {
            package: String::new(),
            logical_module: logical_module.into(),
            namespace: "mod".to_owned(),
            owner: String::new(),
            item_kind: "module".to_owned(),
            name: String::new(),
            disambiguator: 0,
        }
    }

    pub fn symbol(
        logical_module: impl Into<String>,
        namespace: impl Into<String>,
        item_kind: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            package: String::new(),
            logical_module: logical_module.into(),
            namespace: namespace.into(),
            owner: String::new(),
            item_kind: item_kind.into(),
            name: name.into(),
            disambiguator: 0,
        }
    }

    /// Versioned, domain-separated, length-prefixed deterministic encoding.
    pub fn fingerprint(&self) -> Fingerprint {
        let mut h = FingerprintBuilder::new();
        h.update(b"ZIL-DEF-KEY-V1\0");
        for part in [
            self.package.as_str(),
            self.logical_module.as_str(),
            self.namespace.as_str(),
            self.owner.as_str(),
            self.item_kind.as_str(),
            self.name.as_str(),
        ] {
            h.update(&(part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        h.update(&self.disambiguator.to_le_bytes());
        h.digest()
    }
}

/// Kind of query node attached to a persistent definition or instance.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueryKind {
    ModuleExports,
    ItemInterface,
    FnEffects,
    NameLookup,
    ImplBucket,
    FnBody,
    ProofGoal,
    Custom(String),
}

impl QueryKind {
    fn tag(&self) -> (&str, &str) {
        match self {
            Self::ModuleExports => ("module_exports", ""),
            Self::ItemInterface => ("item_interface", ""),
            Self::FnEffects => ("fn_effects", ""),
            Self::NameLookup => ("name_lookup", ""),
            Self::ImplBucket => ("impl_bucket", ""),
            Self::FnBody => ("fn_body", ""),
            Self::ProofGoal => ("proof_goal", ""),
            Self::Custom(s) => ("custom", s.as_str()),
        }
    }
}

/// Logical identity of a query node — strictly decoupled from input content
/// hashes so successive revisions compare old vs new outputs for early cutoff.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeKey {
    pub def: DefKey,
    pub kind: QueryKind,
    pub context: Fingerprint,
}

impl NodeKey {
    pub fn new(def: DefKey, kind: QueryKind, context: Fingerprint) -> Self {
        Self { def, kind, context }
    }

    pub fn fingerprint(&self) -> Fingerprint {
        let mut h = FingerprintBuilder::new();
        h.update(b"ZIL-NODE-KEY-V1\0");
        h.update(&self.def.fingerprint().0);
        let (k, extra) = self.kind.tag();
        h.update(&(k.len() as u64).to_le_bytes());
        h.update(k.as_bytes());
        h.update(&(extra.len() as u64).to_le_bytes());
        h.update(extra.as_bytes());
        h.update(&self.context.0);
        h.digest()
    }
}

/// Output facet observed across an edge. Separating facets ensures a change in
/// one dimension (e.g. `Implementation` or `PrivateProof`) never invalidates
/// consumers that only observed `Signature` or `Effects`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dimension {
    /// Names, visibility, candidate buckets, and negative lookup tombstones.
    NameVisibility,
    /// Types, receiver contract, generics, opaque bounds, and `must_use`.
    Signature,
    /// Borrow provenance, `domain_borrow_deps`, suspend, cancel, drop, trust.
    Effects,
    /// Resolved body / CT / inline / specialization / unfolded proof body.
    Implementation,
    /// Layout, ABI, vtable, target facets.
    LayoutAbi,
    /// Source positions, spans, and source map fidelity.
    SourcePositions,
    /// Public proof contract (`#spec`, `#theorem`, `#model`, public axioms).
    ProofContract,
    /// Private proof body / witness (`#proof`).
    PrivateProof,
    /// Rules, stdlib, manifest, lock, target, and resource policies.
    BuildInputs,
}

/// Single observed read edge from a consumer to `(producer, dimension)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObservedEdge {
    pub producer: NodeKey,
    pub dimension: Dimension,
    pub observed: Fingerprint,
}

/// Revision metadata for a single node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeRevision {
    /// Revision at which all direct inputs and transitive edges were verified.
    /// Dependency validation metadata only — never safety or proof authority.
    pub verified_at: u64,
    /// Per-dimension revision at which that facet's fingerprint last changed.
    pub changed_at: BTreeMap<Dimension, u64>,
}

/// Published (or tombstoned) node entry stored in [`ObservedGraph`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeEntry<V> {
    /// `None` represents a deleted or absent definition tombstone.
    pub value: Option<V>,
    pub input_fp: Fingerprint,
    pub dimensions: BTreeMap<Dimension, Fingerprint>,
    pub edges: Vec<ObservedEdge>,
    /// True when the node computation completed cleanly (not failed/invalidated).
    pub complete: bool,
    /// True when `edges` covers every producer read exactly; `false` when conservative
    /// candidate sets or unmodeled dispatch (e.g. `dyn`, indirect, closures) were present.
    pub edges_complete: bool,
    pub revision: NodeRevision,
}

impl<V> NodeEntry<V> {
    pub fn dimension_fp(&self, dim: Dimension) -> Fingerprint {
        self.dimensions
            .get(&dim)
            .copied()
            .unwrap_or_else(tombstone_fingerprint)
    }

    pub fn changed_at(&self, dim: Dimension) -> u64 {
        self.revision.changed_at.get(&dim).copied().unwrap_or(0)
    }
}

/// Transactional edge recorder populated while computing a node.
#[derive(Clone, Debug, Default)]
pub struct EdgeRecorder {
    edges: BTreeMap<(NodeKey, Dimension), Fingerprint>,
}

impl EdgeRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an observed read of `(producer, dimension)` returning `observed`.
    /// Negative lookups record `tombstone_fingerprint()`.
    pub fn record(&mut self, producer: NodeKey, dimension: Dimension, observed: Fingerprint) {
        self.edges.insert((producer, dimension), observed);
    }

    /// Record a negative lookup (absent name / unmatched candidate bucket).
    pub fn record_negative(&mut self, producer: NodeKey, dimension: Dimension) {
        self.record(producer, dimension, tombstone_fingerprint());
    }

    pub fn finish(self) -> Vec<ObservedEdge> {
        self.edges
            .into_iter()
            .map(|((producer, dimension), observed)| ObservedEdge {
                producer,
                dimension,
                observed,
            })
            .collect()
    }
}

/// Output of a node computation committed into [`ObservedGraph`].
#[derive(Clone, Debug)]
pub struct ComputedNode<V> {
    pub value: Option<V>,
    pub dimensions: BTreeMap<Dimension, Fingerprint>,
    pub edges: Vec<ObservedEdge>,
}

/// Result of publishing a node at the current revision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishDiff {
    pub changed_dimensions: BTreeSet<Dimension>,
    pub affected_consumers: BTreeSet<NodeKey>,
    pub edges_changed: bool,
}

/// Result of [`ObservedGraph::ensure`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnsureOutcome<V> {
    /// Node was already verified at `current_revision`.
    ReusedAtRevision(Option<V>),
    /// Direct inputs and every transitively verified observed edge matched ->
    /// `verified_at` advanced without recomputation (early cutoff).
    EarlyCutoff(Option<V>),
    /// Node was recomputed and atomically published.
    Recomputed { value: Option<V>, diff: PublishDiff },
}

impl<V> EnsureOutcome<V> {
    pub fn value(&self) -> Option<&V> {
        match self {
            Self::ReusedAtRevision(v)
            | Self::EarlyCutoff(v)
            | Self::Recomputed { value: v, .. } => v.as_ref(),
        }
    }

    pub fn was_recomputed(&self) -> bool {
        matches!(self, Self::Recomputed { .. })
    }
}

/// Observed-dependency query graph with early cutoff, reverse dependency index,
/// negative lookups / tombstones, snapshot binding, and failure isolation.
#[derive(Clone, Debug)]
pub struct ObservedGraph<V> {
    current_revision: u64,
    bound_snapshot: Option<Fingerprint>,
    graph_available: bool,
    entries: BTreeMap<NodeKey, NodeEntry<V>>,
    reverse_index: BTreeMap<(NodeKey, Dimension), BTreeSet<NodeKey>>,
    active: BTreeSet<NodeKey>,
}

impl<V> Default for ObservedGraph<V> {
    fn default() -> Self {
        Self {
            current_revision: 1,
            bound_snapshot: None,
            graph_available: false,
            entries: BTreeMap::new(),
            reverse_index: BTreeMap::new(),
            active: BTreeSet::new(),
        }
    }
}

fn cycle_error(msg: &str) -> Diagnostic {
    Diagnostic::error(Phase::Driver, "E-QUERY-CYCLE", None, msg)
}

impl<V: Clone> ObservedGraph<V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_revision(&self) -> u64 {
        self.current_revision
    }

    /// Snapshot identity currently described by this graph, if bound and available.
    pub fn bound_snapshot(&self) -> Option<Fingerprint> {
        self.graph_available
            .then_some(self.bound_snapshot)
            .flatten()
    }

    /// Whether the graph currently holds valid dependency facts for its bound snapshot.
    pub fn is_available(&self) -> bool {
        self.graph_available && self.bound_snapshot.is_some()
    }

    /// True ONLY when this graph is available and explicitly bound to `snapshot_key`.
    /// Downstream consumers (such as proof reuse) must require `is_valid_for(key)`
    /// before trusting any node or edge in the graph.
    pub fn is_valid_for(&self, snapshot_key: Fingerprint) -> bool {
        self.graph_available && self.bound_snapshot == Some(snapshot_key)
    }

    /// Binds this graph to `snapshot_key` and marks it available.
    pub fn bind_snapshot(&mut self, snapshot_key: Fingerprint) {
        self.bound_snapshot = Some(snapshot_key);
        self.graph_available = true;
    }

    /// Marks the graph explicitly unavailable (e.g. after a disk cache hit without
    /// observed dependency facts or a fail-closed purge), clearing entries and
    /// advancing the revision so stale nodes can never be read back.
    pub fn mark_unavailable(&mut self) {
        self.entries.clear();
        self.reverse_index.clear();
        self.active.clear();
        self.bound_snapshot = None;
        self.graph_available = false;
        self.current_revision = self.current_revision.saturating_add(1);
    }

    /// Advances the global logical revision for a new immutable input snapshot.
    pub fn advance_revision(&mut self) -> u64 {
        self.current_revision = self.current_revision.saturating_add(1);
        self.current_revision
    }

    pub fn get(&self, node: &NodeKey) -> Option<&NodeEntry<V>> {
        self.entries.get(node)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&NodeKey, &NodeEntry<V>)> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.reverse_index.clear();
        self.active.clear();
        self.bound_snapshot = None;
        self.graph_available = false;
    }

    /// Observe `(producer, dimension)` from the graph (recording into `recorder`).
    /// Returns `tombstone_fingerprint()` if the producer is absent or tombstoned.
    pub fn observe_dimension(
        &self,
        producer: &NodeKey,
        dimension: Dimension,
        recorder: &mut EdgeRecorder,
    ) -> Fingerprint {
        let fp = self
            .entries
            .get(producer)
            .filter(|e| e.complete)
            .map(|e| e.dimension_fp(dimension))
            .unwrap_or_else(tombstone_fingerprint);
        recorder.record(producer.clone(), dimension, fp);
        fp
    }

    /// Direct reverse-index consumers currently observing `(producer, dimension)`.
    pub fn consumers_of(&self, producer: &NodeKey, dimension: Dimension) -> BTreeSet<NodeKey> {
        self.reverse_index
            .get(&(producer.clone(), dimension))
            .cloned()
            .unwrap_or_default()
    }

    /// Borrowed view of direct reverse-index consumers observing `(producer, dimension)`.
    pub fn consumers_of_ref(
        &self,
        producer: &NodeKey,
        dimension: Dimension,
    ) -> Option<&BTreeSet<NodeKey>> {
        self.reverse_index.get(&(producer.clone(), dimension))
    }

    /// Advances `verified_at` to `current_revision` for every live, complete Layer-1
    /// node (`ModuleExports` / `FnBody`) belonging to `scope_key` via a lightweight
    /// `O(|V|)` metadata sweep without cloning or re-hashing unchanged entries.
    /// Tombstoned nodes (`value.is_none()`) and Layer-2 proof nodes are intentionally
    /// left untouched. (Replacing this `O(|V|)` metadata sweep with a revision-watermark
    /// representation is tracked separately.)
    pub fn refresh_live_layer1_verified_at(&mut self, scope_key: Fingerprint) {
        let rev = self.current_revision;
        for (key, entry) in &mut self.entries {
            if key.context == scope_key
                && matches!(key.kind, QueryKind::ModuleExports | QueryKind::FnBody)
                && entry.complete
                && entry.value.is_some()
            {
                entry.revision.verified_at = rev;
            }
        }
    }

    /// Collects all direct consumers whose observed dimension changed.
    fn collect_affected(
        &self,
        producer: &NodeKey,
        changed_dims: &BTreeSet<Dimension>,
    ) -> BTreeSet<NodeKey> {
        let mut out = BTreeSet::new();
        for &dim in changed_dims {
            if let Some(consumers) = self.reverse_index.get(&(producer.clone(), dim)) {
                out.extend(consumers.iter().cloned());
            }
        }
        out
    }

    fn replace_reverse_edges(
        &mut self,
        consumer: &NodeKey,
        old_edges: &[ObservedEdge],
        new_edges: &[ObservedEdge],
    ) {
        for edge in old_edges {
            let key = (edge.producer.clone(), edge.dimension);
            let remove_bucket = if let Some(set) = self.reverse_index.get_mut(&key) {
                set.remove(consumer);
                set.is_empty()
            } else {
                false
            };
            if remove_bucket {
                self.reverse_index.remove(&key);
            }
        }
        for edge in new_edges {
            self.reverse_index
                .entry((edge.producer.clone(), edge.dimension))
                .or_default()
                .insert(consumer.clone());
        }
    }

    /// Atomically publishes a completed node value or tombstone with exact edges
    /// (`edges_complete = true`).
    pub fn publish(
        &mut self,
        node: NodeKey,
        input_fp: Fingerprint,
        computed: ComputedNode<V>,
    ) -> PublishDiff {
        self.publish_with_completeness(node, input_fp, computed, true)
    }

    /// Atomically publishes a completed node value or tombstone, comparing each
    /// output dimension individually against the prior entry to preserve
    /// unchanged `changed_at` timestamps and replacing edges/reverse_index
    /// atomically (even when outputs match and only read edges changed), while
    /// recording whether `edges` is exact (`edges_complete = true`) or
    /// conservative/partial (`edges_complete = false`).
    pub fn publish_with_completeness(
        &mut self,
        node: NodeKey,
        input_fp: Fingerprint,
        computed: ComputedNode<V>,
        edges_complete: bool,
    ) -> PublishDiff {
        let rev = self.current_revision;
        let old = self.entries.get(&node).cloned();

        let mut all_dims: BTreeSet<Dimension> = computed.dimensions.keys().copied().collect();
        if let Some(prev) = &old {
            all_dims.extend(prev.dimensions.keys().copied());
        }

        let mut changed_dimensions = BTreeSet::new();
        let mut changed_at = BTreeMap::new();
        for dim in all_dims {
            let new_fp = computed
                .dimensions
                .get(&dim)
                .copied()
                .unwrap_or_else(tombstone_fingerprint);
            let old_fp = old.as_ref().map(|p| p.dimension_fp(dim));
            let prev_changed = old.as_ref().map(|p| p.changed_at(dim)).unwrap_or(0);
            if old_fp == Some(new_fp) && old.as_ref().is_some_and(|p| p.complete) {
                changed_at.insert(dim, prev_changed);
            } else {
                changed_dimensions.insert(dim);
                changed_at.insert(dim, rev);
            }
        }

        let old_edges = old.as_ref().map(|p| p.edges.as_slice()).unwrap_or(&[]);
        let edges_changed = old_edges != computed.edges.as_slice();
        if edges_changed || old.is_none() {
            self.replace_reverse_edges(&node, old_edges, &computed.edges);
        }

        let entry = NodeEntry {
            value: computed.value,
            input_fp,
            dimensions: computed.dimensions,
            edges: computed.edges,
            complete: true,
            edges_complete,
            revision: NodeRevision {
                verified_at: rev,
                changed_at,
            },
        };
        self.entries.insert(node.clone(), entry);
        let affected_consumers = self.collect_affected(&node, &changed_dimensions);
        PublishDiff {
            changed_dimensions,
            affected_consumers,
            edges_changed,
        }
    }

    /// Publishes an explicit deletion/absence tombstone for `node`, advancing
    /// `NameVisibility` (and any previously published dimension) so negative-
    /// and positive-lookup consumers both invalidate.
    pub fn publish_tombstone(&mut self, node: NodeKey, input_fp: Fingerprint) -> PublishDiff {
        let mut dims = BTreeMap::new();
        dims.insert(Dimension::NameVisibility, tombstone_fingerprint());
        self.publish(
            node,
            input_fp,
            ComputedNode {
                value: None,
                dimensions: dims,
                edges: Vec::new(),
            },
        )
    }

    /// Marks an existing entry as incomplete/failed at the current revision so
    /// subsequent requests CANNOT read back a stale prior success.
    pub fn invalidate_on_failure(&mut self, node: &NodeKey) {
        if let Some(entry) = self.entries.get_mut(node) {
            entry.complete = false;
            entry.revision.verified_at = 0;
        }
    }

    /// Validates a single node against `current_revision` following §10.2:
    /// 1. Already verified at `current_revision` -> return cached value.
    /// 2. If `old.input_fp == input_fp` and `old.complete`: recursively ensure
    ///    every producer of `old.edges` via `ensure_producer`, then verify
    ///    every observed dimension fingerprint still equals `edge.observed`.
    ///    If all match -> refresh `verified_at` and return `EarlyCutoff`.
    /// 3. Otherwise execute `compute` in a clean transaction; on error, discard
    ///    staged state, invalidate stale success, clean `active`, and propagate.
    /// 4. On success, compare per-dimension fingerprints, atomically update
    ///    edges and reverse index, and return `Recomputed`.
    pub fn ensure<P, C>(
        &mut self,
        node: NodeKey,
        input_fp: Fingerprint,
        mut ensure_producer: P,
        compute: C,
    ) -> Result<EnsureOutcome<V>, Diagnostic>
    where
        P: FnMut(&mut Self, &NodeKey) -> Result<(), Diagnostic>,
        C: FnOnce(&mut Self, &mut EdgeRecorder) -> Result<ComputedNode<V>, Diagnostic>,
    {
        let rev = self.current_revision;
        if let Some(existing) = self.entries.get(&node)
            && existing.complete
            && existing.revision.verified_at == rev
            && existing.input_fp == input_fp
        {
            return Ok(EnsureOutcome::ReusedAtRevision(existing.value.clone()));
        }

        if !self.active.insert(node.clone()) {
            return Err(cycle_error(
                "cyclic dependency detected in observed query graph",
            ));
        }

        let can_try_cutoff = self
            .entries
            .get(&node)
            .filter(|e| e.complete && e.input_fp == input_fp)
            .map(|e| e.edges.clone());

        if let Some(old_edges) = can_try_cutoff {
            let mut all_match = true;
            for edge in &old_edges {
                if let Err(err) = ensure_producer(self, &edge.producer) {
                    self.active.remove(&node);
                    self.invalidate_on_failure(&node);
                    return Err(err);
                }
                let actual = self
                    .entries
                    .get(&edge.producer)
                    .filter(|e| e.complete && e.revision.verified_at == rev)
                    .map(|e| e.dimension_fp(edge.dimension))
                    .unwrap_or_else(tombstone_fingerprint);
                if actual != edge.observed {
                    all_match = false;
                    break;
                }
            }
            if all_match {
                self.active.remove(&node);
                if let Some(entry) = self.entries.get_mut(&node) {
                    entry.revision.verified_at = rev;
                    return Ok(EnsureOutcome::EarlyCutoff(entry.value.clone()));
                }
            }
        }

        let mut recorder = EdgeRecorder::new();
        let computed = match compute(self, &mut recorder) {
            Ok(mut res) => {
                // Merge any edges recorded via `recorder` with explicit `res.edges`.
                for edge in res.edges {
                    recorder.record(edge.producer, edge.dimension, edge.observed);
                }
                res.edges = recorder.finish();
                res
            }
            Err(err) => {
                self.active.remove(&node);
                // Failure MUST NEVER allow a new request to read back old success.
                self.invalidate_on_failure(&node);
                return Err(err);
            }
        };

        self.active.remove(&node);
        let value = computed.value.clone();
        let diff = self.publish(node, input_fp, computed);
        Ok(EnsureOutcome::Recomputed { value, diff })
    }
}

/// Cycle handling mode for [`solve_scc_fixed_point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SccMode {
    /// Compute monotone lattice fixed point within each SCC and publish all
    /// members together once stabilized (recursive function / effect analysis).
    FixedPoint { max_iterations: usize },
    /// Reject any non-trivial cycle or self-loop (illegal CT or proof cycles).
    RejectCycles,
}

/// Result of iterative Tarjan SCC condensation and fixed-point evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SccSolveResult<T> {
    /// Topologically sorted SCCs (sink / leaf components first).
    pub sccs: Vec<Vec<NodeKey>>,
    /// Stabilized value for every node (published only after its SCC converged).
    pub values: BTreeMap<NodeKey, T>,
    /// Total fixed-point iterations executed across all SCCs.
    pub iterations: usize,
}

/// Computes iterative Tarjan SCCs in `O(V + E)` time (stack-safe on deep graphs).
/// Returns components in reverse topological order (dependencies first).
pub fn compute_tarjan_sccs<F>(nodes: &[NodeKey], mut neighbors: F) -> Vec<Vec<NodeKey>>
where
    F: FnMut(&NodeKey) -> Vec<NodeKey>,
{
    let mut sorted_nodes: Vec<NodeKey> = nodes.to_vec();
    sorted_nodes.sort();
    sorted_nodes.dedup();

    let n = sorted_nodes.len();
    let idx_of: BTreeMap<&NodeKey, usize> = sorted_nodes
        .iter()
        .enumerate()
        .map(|(i, k)| (k, i))
        .collect();
    let mut adj: Vec<Vec<usize>> = Vec::with_capacity(n);
    for node in &sorted_nodes {
        let mut outs: Vec<usize> = neighbors(node)
            .into_iter()
            .filter_map(|dst| idx_of.get(&dst).copied())
            .collect();
        outs.sort_unstable();
        outs.dedup();
        adj.push(outs);
    }

    struct Frame {
        v: usize,
        edge_idx: usize,
    }
    let mut next_index = 0usize;
    let mut index = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack = Vec::with_capacity(n);
    let mut call_stack: Vec<Frame> = Vec::new();
    let mut sccs = Vec::new();

    for start in 0..n {
        if index[start] != usize::MAX {
            continue;
        }
        index[start] = next_index;
        lowlink[start] = next_index;
        next_index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push(Frame {
            v: start,
            edge_idx: 0,
        });

        while let Some(frame) = call_stack.last_mut() {
            let v = frame.v;
            if frame.edge_idx < adj[v].len() {
                let w = adj[v][frame.edge_idx];
                frame.edge_idx += 1;
                if index[w] == usize::MAX {
                    index[w] = next_index;
                    lowlink[w] = next_index;
                    next_index += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    call_stack.push(Frame { v: w, edge_idx: 0 });
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(index[w]);
                }
            } else {
                call_stack.pop();
                if let Some(parent) = call_stack.last() {
                    lowlink[parent.v] = lowlink[parent.v].min(lowlink[v]);
                }
                if lowlink[v] == index[v] {
                    let mut members = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        members.push(sorted_nodes[w].clone());
                        if w == v {
                            break;
                        }
                    }
                    members.sort();
                    sccs.push(members);
                }
            }
        }
    }
    sccs
}

/// Solves a recursive fact dependency graph by decomposing into Tarjan SCCs
/// (re-partitioning whenever edges change), iterating each SCC to a conservative
/// fixed point in an isolated staging map, and publishing all members of an SCC
/// atomically only once stabilized.
pub fn solve_scc_fixed_point<T, E, I, S>(
    nodes: &[NodeKey],
    mut edges_fn: E,
    mut bottom_fn: I,
    mut step_fn: S,
    mode: SccMode,
) -> Result<SccSolveResult<T>, Diagnostic>
where
    T: Clone + Eq,
    E: FnMut(&NodeKey) -> Vec<NodeKey>,
    I: FnMut(&NodeKey) -> T,
    S: FnMut(&NodeKey, &BTreeMap<NodeKey, T>) -> Result<T, Diagnostic>,
{
    let sccs = compute_tarjan_sccs(nodes, |n| edges_fn(n));
    let mut published: BTreeMap<NodeKey, T> = BTreeMap::new();
    let mut total_iters = 0usize;

    for scc in &sccs {
        let has_cycle =
            scc.len() > 1 || (scc.len() == 1 && edges_fn(&scc[0]).iter().any(|dst| dst == &scc[0]));

        match mode {
            SccMode::RejectCycles if has_cycle => {
                return Err(Diagnostic::new(
                    Phase::Driver,
                    ResultCategory::SafeReject,
                    "E-QUERY-CYCLE",
                    format!(
                        "illegal dependency cycle across {} node(s) starting at `{}`",
                        scc.len(),
                        scc[0].def.name
                    ),
                    None,
                ));
            }
            SccMode::RejectCycles => {
                let node = &scc[0];
                let val = step_fn(node, &published)?;
                published.insert(node.clone(), val);
                total_iters += 1;
            }
            SccMode::FixedPoint { max_iterations } => {
                let mut staged = published.clone();
                for node in scc {
                    staged.insert(node.clone(), bottom_fn(node));
                }
                let budget = max_iterations.max(1);
                let mut converged = false;
                for _ in 0..budget {
                    total_iters += 1;
                    let mut changed = false;
                    let mut next_vals = Vec::with_capacity(scc.len());
                    for node in scc {
                        let next = step_fn(node, &staged)?;
                        if staged.get(node) != Some(&next) {
                            changed = true;
                        }
                        next_vals.push((node.clone(), next));
                    }
                    for (node, next) in next_vals {
                        staged.insert(node, next);
                    }
                    if !changed {
                        converged = true;
                        break;
                    }
                    if !has_cycle {
                        converged = true;
                        break;
                    }
                }
                if !converged {
                    return Err(Diagnostic::new(
                        Phase::Driver,
                        ResultCategory::ResourceLimit,
                        "E-QUERY-SCC-LIMIT",
                        format!(
                            "SCC fixed-point solver did not converge within {budget} iterations"
                        ),
                        None,
                    ));
                }
                // Publish all members of the stabilized SCC together.
                for node in scc {
                    if let Some(val) = staged.remove(node) {
                        published.insert(node.clone(), val);
                    }
                }
            }
        }
    }

    Ok(SccSolveResult {
        sccs,
        values: published,
        iterations: total_iters,
    })
}
