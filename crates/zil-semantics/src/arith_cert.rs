//! Refutation-based linear integer arithmetic certificates (`ArithCert`).
//!
//! Strict Layer-1 TCB rules (`#![forbid(unsafe_code)]`, zero external deps):
//! 1. Premises `A x <= b` are ALWAYS reconstructed solely by the checker from
//!    its own verified `State::lin_facts` (never read from an untrusted cert).
//! 2. To verify a goal `G`, the checker appends the integer negation row(s) of
//!    `G` to form `A' x <= b'` and checks `λ >= 0`, `λ^T A' = 0`, `λ^T b' < 0`
//!    using strictly checked `i128` arithmetic (any overflow -> reject).
//! 3. Only checked integer ops (`+`, `-`, `*const`, `<`, `<=`, `>`, `>=`, `==`)
//!    produce linear premises; wrapping ops (`+%`, `-%`, `*%`) never do.

#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::BTreeMap;
use zil_ir::body::{ArithGoal, ArithTerm, LinearIneqClaim, Local};

/// Hard caps enforced by both synthesizer and checker to keep Layer-1 checking
/// deterministic, bounded, and immune to DoS certificates.
pub const MAX_LIN_FACTS: usize = 32;
pub const MAX_CERT_ROWS: usize = 40;
pub const MAX_CERT_VARS: usize = 32;
pub const MAX_CERT_WEIGHT: u32 = 65_535;
pub const MAX_TERMS_PER_ROW: usize = 8;

/// Canonical linear integer inequality `sum_k terms[k].coeff * terms[k].local <= rhs` in `Z`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinearIneq {
    pub terms: Vec<ArithTerm>,
    pub rhs: i64,
}

impl LinearIneq {
    /// Builds a canonical `LinearIneq` (merged by local, sorted, non-zero terms only).
    /// Returns `None` if coefficients overflow `i64`, exceed `MAX_TERMS_PER_ROW`,
    /// or collapse to a tautology `0 <= rhs` (`rhs >= 0`).
    pub fn canonical(raw_terms: &[(Local, i128)], rhs: i128) -> Option<Self> {
        let rhs_i64 = i64::try_from(rhs).ok()?;
        let mut merged: BTreeMap<Local, i128> = BTreeMap::new();
        for &(loc, c) in raw_terms {
            if c == 0 {
                continue;
            }
            let entry = merged.entry(loc).or_insert(0);
            *entry = entry.checked_add(c)?;
        }
        let mut terms = Vec::with_capacity(merged.len());
        for (local, coeff) in merged {
            if coeff == 0 {
                continue;
            }
            let c64 = i64::try_from(coeff).ok()?;
            terms.push(ArithTerm { local, coeff: c64 });
        }
        if terms.len() > MAX_TERMS_PER_ROW {
            return None;
        }
        if terms.is_empty() && rhs_i64 >= 0 {
            return None;
        }
        Some(LinearIneq {
            terms,
            rhs: rhs_i64,
        })
    }

    pub fn from_claim(claim: &LinearIneqClaim) -> Option<Self> {
        if claim.terms.len() > MAX_TERMS_PER_ROW {
            return None;
        }
        // Reject unsorted, duplicate, or zero-coefficient claims (fail closed).
        let mut prev: Option<Local> = None;
        for t in &claim.terms {
            if t.coeff == 0 {
                return None;
            }
            if let Some(p) = prev
                && t.local <= p
            {
                return None;
            }
            prev = Some(t.local);
        }
        Some(LinearIneq {
            terms: claim.terms.clone(),
            rhs: claim.rhs,
        })
    }

    pub fn to_claim(&self) -> LinearIneqClaim {
        LinearIneqClaim {
            terms: self.terms.clone(),
            rhs: self.rhs,
        }
    }

    /// True if this inequality mentions `local`.
    pub fn mentions(&self, local: Local) -> bool {
        self.terms.binary_search_by_key(&local, |t| t.local).is_ok()
    }

    /// Rewrites `from` -> `to`, returning a new canonical inequality (used on copy/injective convert).
    /// Substitutes `from -> to` in a linear inequality ONLY when `from` is present
    /// and `to` is NOT already mentioned (preventing stale pre-assignment `to_old`
    /// from collapsing with post-assignment `to_new`).
    pub fn substitute(&self, from: Local, to: Local) -> Option<Self> {
        if !self.mentions(from) || self.mentions(to) {
            return None;
        }
        let raw: Vec<(Local, i128)> = self
            .terms
            .iter()
            .map(|t| {
                (
                    if t.local == from { to } else { t.local },
                    i128::from(t.coeff),
                )
            })
            .collect();
        Self::canonical(&raw, i128::from(self.rhs))
    }

    /// Helper: `a - b <= rhs`.
    pub fn diff(a: Local, b: Local, rhs: i64) -> Option<Self> {
        if a == b {
            if rhs < 0 {
                return Some(LinearIneq {
                    terms: Vec::new(),
                    rhs,
                });
            }
            return None;
        }
        Self::canonical(&[(a, 1), (b, -1)], i128::from(rhs))
    }

    /// Helper: `a <= c`.
    pub fn upper(a: Local, c: i64) -> Self {
        LinearIneq {
            terms: vec![ArithTerm { local: a, coeff: 1 }],
            rhs: c,
        }
    }

    /// Helper: `c <= a` (i.e. `-a <= -c`).
    pub fn lower(a: Local, c: i64) -> Option<Self> {
        let neg_c = c.checked_neg()?;
        Some(LinearIneq {
            terms: vec![ArithTerm {
                local: a,
                coeff: -1,
            }],
            rhs: neg_c,
        })
    }
}

/// Returns the integer negation row(s) of `goal` to append to `premises`.
///
/// Soundness over `Z`:
/// - `¬(a < b)`  ⇔ `b - a <= 0`
/// - `¬(a != b)` ⇔ `a - b <= 0 ∧ b - a <= 0`
/// - `¬(a <= b)` ⇔ `b - a <= -1`
/// - `¬(0 <= a)` ⇔ `a <= -1`
/// - `¬(False)`  ⇔ `∅` (premises themselves yield `0 <= -1`)
pub fn goal_negation_rows(goal: ArithGoal) -> Vec<LinearIneq> {
    match goal {
        ArithGoal::Lt { left, right } => {
            if left == right {
                // `left < left` is unsatisfiable; its negation is tautological `0 <= 0`.
                vec![LinearIneq {
                    terms: Vec::new(),
                    rhs: 0,
                }]
            } else {
                vec![LinearIneq::diff(right, left, 0).expect("distinct locals")]
            }
        }
        ArithGoal::Neq { left, right } => {
            if left == right {
                vec![
                    LinearIneq {
                        terms: Vec::new(),
                        rhs: 0,
                    },
                    LinearIneq {
                        terms: Vec::new(),
                        rhs: 0,
                    },
                ]
            } else {
                vec![
                    LinearIneq::diff(left, right, 0).expect("distinct locals"),
                    LinearIneq::diff(right, left, 0).expect("distinct locals"),
                ]
            }
        }
        ArithGoal::Le { left, right } => {
            if left == right {
                // `left <= left` is always true; its negation is `0 <= -1`.
                vec![LinearIneq {
                    terms: Vec::new(),
                    rhs: -1,
                }]
            } else {
                vec![LinearIneq::diff(right, left, -1).expect("distinct locals")]
            }
        }
        ArithGoal::NonNeg { value } => vec![LinearIneq::upper(value, -1)],
        ArithGoal::Unreachable => Vec::new(),
    }
}

/// Independently verifies an untrusted integer linear refutation witness:
/// checks `λ >= 0`, `λ^T A' = 0`, `λ^T b' < 0` using checked `i128` arithmetic.
///
/// Returns the number of scalar step units consumed (for `CheckBudget` charging).
pub fn verify_refutation(
    premises: &[LinearIneq],
    goal: ArithGoal,
    weights: &[u32],
) -> Result<u64, &'static str> {
    let neg_rows = goal_negation_rows(goal);
    let total_rows = premises.len() + neg_rows.len();
    if total_rows > MAX_CERT_ROWS {
        return Err("arithmetic certificate exceeds row limit");
    }
    if weights.len() != total_rows {
        return Err("arithmetic certificate weight vector length mismatch");
    }

    let mut coeff_sums: BTreeMap<Local, i128> = BTreeMap::new();
    let mut rhs_sum: i128 = 0;
    let mut steps: u64 = 1;

    for (idx, row) in premises.iter().chain(neg_rows.iter()).enumerate() {
        let w = weights[idx];
        if w > MAX_CERT_WEIGHT {
            return Err("arithmetic certificate multiplier exceeds bound");
        }
        if w == 0 {
            continue;
        }
        let w128 = i128::from(w);
        let contrib_rhs = w128
            .checked_mul(i128::from(row.rhs))
            .ok_or("arithmetic certificate rhs multiplication overflow")?;
        rhs_sum = rhs_sum
            .checked_add(contrib_rhs)
            .ok_or("arithmetic certificate rhs addition overflow")?;
        steps += 1;
        for term in &row.terms {
            let prod = w128
                .checked_mul(i128::from(term.coeff))
                .ok_or("arithmetic certificate term multiplication overflow")?;
            let entry = coeff_sums.entry(term.local).or_insert(0);
            *entry = entry
                .checked_add(prod)
                .ok_or("arithmetic certificate term addition overflow")?;
            if coeff_sums.len() > MAX_CERT_VARS {
                return Err("arithmetic certificate exceeds variable limit");
            }
            steps += 1;
        }
    }

    if coeff_sums.values().any(|&c| c != 0) {
        return Err("arithmetic certificate does not cancel all variables");
    }
    if rhs_sum >= 0 {
        return Err("arithmetic certificate does not derive a contradiction (rhs >= 0)");
    }
    Ok(steps)
}

/// Deterministic, bounded, zero-external-dep refutation multiplier synthesizer
/// for `zil-solve`.
///
/// Handles:
/// 1. Direct difference-constraint chains (`0 <= i < k <= j < n` -> `i < j`, `0 <= i`, `j < n`)
///    in O(E * V) via shortest-path / Bellman-Ford witness extraction;
/// 2. Scaled integer inequalities (`2i - 2j <= -1` -> `i < j` with `[1, 2]`, and small
///    multi-row linear combinations with weights in `0..=4`).
///
/// The output is strictly untrusted and always independently re-checked via [`verify_refutation`].
pub fn synthesize_refutation(premises: &[LinearIneq], goal: ArithGoal) -> Option<Vec<u32>> {
    let neg_rows = goal_negation_rows(goal);
    let total_rows = premises.len() + neg_rows.len();
    if total_rows == 0 || total_rows > MAX_CERT_ROWS {
        return None;
    }

    let all_rows: Vec<&LinearIneq> = premises.iter().chain(neg_rows.iter()).collect();

    // Fast path 1: difference-constraint path search for `Lt` / `Le` / `Neq` goals
    // when rows are pure difference inequalities `u - v <= c`.
    if let Some(w) = synth_diff_chain(premises, goal, &neg_rows)
        && verify_refutation(premises, goal, &w).is_ok()
    {
        return Some(w);
    }

    // Fast path 2: single-premise + negation scaling (covers `2i - 2j <= -1` -> `i < j`,
    // `k*a - k*b <= -1` -> `a < b`, etc. with arbitrary small integer multiplier `1..=16`).
    if neg_rows.len() == 1 {
        let neg = &neg_rows[0];
        for (pi, prem) in premises.iter().enumerate() {
            if prem.terms.len() != neg.terms.len() || prem.terms.is_empty() {
                continue;
            }
            for wp in 1u32..=8 {
                for wn in 1u32..=16 {
                    let mut w = vec![0u32; total_rows];
                    w[pi] = wp;
                    w[premises.len()] = wn;
                    if verify_refutation(premises, goal, &w).is_ok() {
                        return Some(w);
                    }
                }
            }
        }
    }

    // Fast path 2b: eliminate non-goal temporary equalities (`t == E`, encoded as
    // `t - E <= c` and `-t + E <= -c`) while tracking exact premise weight vectors.
    // This resolves lowered multi-temp arithmetic such as `2*i - 2*j <= -1 => i < j`
    // in O(n) without combinatorial blowup.
    if let Some(w) = synth_via_temp_elim(premises, goal, &neg_rows)
        && verify_refutation(premises, goal, &w).is_ok()
    {
        return Some(w);
    }

    // Fast path 3: subset search over premises sharing variables with the goal (up to 10 relevant rows).
    let mut goal_vars: Vec<Local> = neg_rows
        .iter()
        .flat_map(|r| r.terms.iter().map(|t| t.local))
        .collect();
    goal_vars.sort_unstable();
    goal_vars.dedup();

    // Expand one hop in the variable-row incidence graph to pick relevant rows.
    let mut relevant: Vec<usize> = Vec::new();
    let mut active_vars = goal_vars;
    for _ in 0..3 {
        let mut added = false;
        for (ri, r) in premises.iter().enumerate() {
            if relevant.contains(&ri) {
                continue;
            }
            if active_vars.is_empty() || r.terms.iter().any(|t| active_vars.contains(&t.local)) {
                relevant.push(ri);
                for t in &r.terms {
                    if !active_vars.contains(&t.local) {
                        active_vars.push(t.local);
                    }
                }
                added = true;
                if relevant.len() >= 10 {
                    break;
                }
            }
        }
        if !added || relevant.len() >= 10 {
            break;
        }
    }

    // Enumerate 0/1 combinations on relevant premises with negation weight 1..=2.
    let n_rel = relevant.len().min(10);
    if n_rel > 0 {
        for neg_w in 1u32..=2 {
            for neg_sel in 0..neg_rows.len().max(1) {
                for mask in 1usize..(1usize << n_rel) {
                    let mut w = vec![0u32; total_rows];
                    for (bit, &ri) in relevant[..n_rel].iter().enumerate() {
                        if (mask & (1 << bit)) != 0 {
                            w[ri] = 1;
                        }
                    }
                    if !neg_rows.is_empty() {
                        w[premises.len() + neg_sel] = neg_w;
                    }
                    if verify_refutation(premises, goal, &w).is_ok() {
                        return Some(w);
                    }
                }
            }
        }
    }

    // Also try setting all negation rows to 1 for `Neq` goals (using both `a-b<=0` and `b-a<=0`).
    if neg_rows.len() == 2 && n_rel > 0 && n_rel <= 8 {
        for mask in 1usize..(1usize << n_rel) {
            let mut w = vec![0u32; total_rows];
            for (bit, &ri) in relevant[..n_rel].iter().enumerate() {
                if (mask & (1 << bit)) != 0 {
                    w[ri] = 1;
                }
            }
            w[premises.len()] = 1;
            w[premises.len() + 1] = 1;
            if verify_refutation(premises, goal, &w).is_ok() {
                return Some(w);
            }
        }
    }

    let _ = all_rows;
    None
}

/// Eliminates temporary equality pairs (`t - E <= c` and `-t + E <= -c` for non-goal
/// local `t`) while maintaining exact non-negative premise weight vectors, then checks
/// single-row scaling and difference paths on the reduced rows.
fn synth_via_temp_elim(
    premises: &[LinearIneq],
    goal: ArithGoal,
    neg_rows: &[LinearIneq],
) -> Option<Vec<u32>> {
    let total_rows = premises.len() + neg_rows.len();
    let mut goal_vars: Vec<Local> = neg_rows
        .iter()
        .flat_map(|r| r.terms.iter().map(|t| t.local))
        .collect();
    goal_vars.sort_unstable();
    goal_vars.dedup();

    // Represent each derived inequality alongside its non-negative premise weight vector.
    let mut rows: Vec<(LinearIneq, Vec<u32>)> = premises
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut w = vec![0u32; premises.len()];
            w[i] = 1;
            (p.clone(), w)
        })
        .collect();

    // Find unit-coefficient equality definitions for non-goal locals:
    // `r_pos` has `+1 * t`, `r_neg` has exact negated terms and `-rhs`.
    let mut eq_defs: Vec<(Local, usize, usize)> = Vec::new();
    for i in 0..premises.len() {
        for j in (i + 1)..premises.len() {
            let a = &premises[i];
            let b = &premises[j];
            if a.terms.len() != b.terms.len() || a.rhs.checked_neg() != Some(b.rhs) {
                continue;
            }
            let exact_neg =
                a.terms.iter().zip(&b.terms).all(|(ta, tb)| {
                    ta.local == tb.local && ta.coeff.checked_neg() == Some(tb.coeff)
                });
            if !exact_neg {
                continue;
            }
            for ta in &a.terms {
                if !goal_vars.contains(&ta.local) && (ta.coeff == 1 || ta.coeff == -1) {
                    let (pos_i, neg_i) = if ta.coeff == 1 { (i, j) } else { (j, i) };
                    if !eq_defs.iter().any(|(l, _, _)| *l == ta.local) {
                        eq_defs.push((ta.local, pos_i, neg_i));
                    }
                }
            }
        }
    }
    if eq_defs.is_empty() {
        return None;
    }

    // Substitute out each temp `t` across derived rows (up to 6 rounds).
    for _ in 0..6 {
        let mut progressed = false;
        for &(tmp, pos_i, neg_i) in &eq_defs {
            let pos_row = &premises[pos_i]; // +1*tmp + rest <= c
            let neg_row = &premises[neg_i]; // -1*tmp - rest <= -c
            for (row, w) in &mut rows {
                let Ok(ti) = row.terms.binary_search_by_key(&tmp, |t| t.local) else {
                    continue;
                };
                let coeff = row.terms[ti].coeff;
                if coeff == 0 {
                    continue;
                }
                // Skip the defining rows themselves (all coeffs would cancel to 0 <= 0).
                if row == pos_row || row == neg_row {
                    continue;
                }
                let Ok(mult) = u32::try_from(coeff.unsigned_abs()) else {
                    continue;
                };
                if mult == 0 || mult > 64 {
                    continue;
                }
                let (add_row, add_idx) = if coeff > 0 {
                    (neg_row, neg_i)
                } else {
                    (pos_row, pos_i)
                };
                let mut raw: Vec<(Local, i128)> = row
                    .terms
                    .iter()
                    .map(|t| (t.local, i128::from(t.coeff)))
                    .collect();
                for t in &add_row.terms {
                    raw.push((t.local, i128::from(mult) * i128::from(t.coeff)));
                }
                let Some(new_rhs) =
                    i128::from(row.rhs).checked_add(i128::from(mult) * i128::from(add_row.rhs))
                else {
                    continue;
                };
                let Some(combined) = LinearIneq::canonical(&raw, new_rhs) else {
                    continue;
                };
                let Some(new_w) = w[add_idx].checked_add(mult) else {
                    continue;
                };
                if new_w > MAX_CERT_WEIGHT {
                    continue;
                }
                *row = combined;
                w[add_idx] = new_w;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }

    // Check single-row scaled cancellation against `neg_rows[0]` (or direct contradiction `0 <= -1`).
    for (row, pw) in &rows {
        if row.terms.is_empty() && row.rhs < 0 {
            let mut full = pw.clone();
            full.resize(total_rows, 0);
            if verify_refutation(premises, goal, &full).is_ok() {
                return Some(full);
            }
        }
        if neg_rows.len() == 1 {
            let neg = &neg_rows[0];
            if row.terms.len() == neg.terms.len() && !row.terms.is_empty() {
                for wp in 1u32..=8 {
                    for wn in 1u32..=16 {
                        let mut full = Vec::with_capacity(total_rows);
                        let mut overflow = false;
                        for &x in pw {
                            match x.checked_mul(wp) {
                                Some(v) if v <= MAX_CERT_WEIGHT => full.push(v),
                                _ => {
                                    overflow = true;
                                    break;
                                }
                            }
                        }
                        if overflow {
                            continue;
                        }
                        full.push(wn);
                        if verify_refutation(premises, goal, &full).is_ok() {
                            return Some(full);
                        }
                    }
                }
            }
        }
    }

    // Also try difference-chain search on the reduced rows and map multipliers back to original premises.
    let reduced_prems: Vec<LinearIneq> = rows.iter().map(|(r, _)| r.clone()).collect();
    if let Some(rw) = synth_diff_chain(&reduced_prems, goal, neg_rows) {
        let mut full = vec![0u32; total_rows];
        for (ri, &mult) in rw[..reduced_prems.len()].iter().enumerate() {
            if mult == 0 {
                continue;
            }
            for (pi, &pw) in rows[ri].1.iter().enumerate() {
                if pw == 0 {
                    continue;
                }
                let add = pw.checked_mul(mult)?;
                full[pi] = full[pi].checked_add(add)?;
                if full[pi] > MAX_CERT_WEIGHT {
                    return None;
                }
            }
        }
        for (ni, &nw) in rw[reduced_prems.len()..].iter().enumerate() {
            full[premises.len() + ni] = nw;
        }
        if verify_refutation(premises, goal, &full).is_ok() {
            return Some(full);
        }
    }
    None
}

/// Extracts a pure difference-graph path (`src -> ... -> dst` with weight `< 0` or `<= target_rhs`)
/// using Bellman-Ford, producing exact 0/1 Farkas multipliers in polynomial time.
fn synth_diff_chain(
    premises: &[LinearIneq],
    goal: ArithGoal,
    neg_rows: &[LinearIneq],
) -> Option<Vec<u32>> {
    // Represent `u - v <= c` as directed edge `u -> v` with weight `c`.
    // Use `u32::MAX` as virtual zero node for unary bounds `u <= c` / `-u <= c`.
    const ZERO_NODE: u32 = u32::MAX;
    let mut edges: Vec<(u32, u32, i128, usize)> = Vec::new();
    let mut nodes: Vec<u32> = vec![ZERO_NODE];
    for (idx, row) in premises.iter().enumerate() {
        match row.terms.as_slice() {
            [a, b] if a.coeff == 1 && b.coeff == -1 => {
                edges.push((a.local.0, b.local.0, i128::from(row.rhs), idx));
                nodes.push(a.local.0);
                nodes.push(b.local.0);
            }
            [a, b] if a.coeff == -1 && b.coeff == 1 => {
                edges.push((b.local.0, a.local.0, i128::from(row.rhs), idx));
                nodes.push(a.local.0);
                nodes.push(b.local.0);
            }
            [a] if a.coeff == 1 => {
                edges.push((a.local.0, ZERO_NODE, i128::from(row.rhs), idx));
                nodes.push(a.local.0);
            }
            [a] if a.coeff == -1 => {
                edges.push((ZERO_NODE, a.local.0, i128::from(row.rhs), idx));
                nodes.push(a.local.0);
            }
            _ => {}
        }
    }
    if edges.is_empty() {
        return None;
    }
    nodes.sort_unstable();
    nodes.dedup();

    let find_path = |src: u32, dst: u32, max_cost: i128| -> Option<Vec<usize>> {
        let mut dist: BTreeMap<u32, i128> = BTreeMap::new();
        let mut pred: BTreeMap<u32, (u32, usize)> = BTreeMap::new();
        dist.insert(src, 0);
        for _ in 0..nodes.len() {
            let mut changed = false;
            for &(u, v, cost, edge_idx) in &edges {
                if let Some(&du) = dist.get(&u)
                    && let Some(cand) = du.checked_add(cost)
                    && dist.get(&v).is_none_or(|&dv| cand < dv)
                {
                    dist.insert(v, cand);
                    pred.insert(v, (u, edge_idx));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let &final_d = dist.get(&dst)?;
        if final_d > max_cost {
            return None;
        }
        let mut path_edges = Vec::new();
        let mut cur = dst;
        let mut steps = 0usize;
        while cur != src {
            let &(prev, edge_idx) = pred.get(&cur)?;
            path_edges.push(edge_idx);
            cur = prev;
            steps += 1;
            if steps > nodes.len() + 1 {
                return None;
            }
        }
        Some(path_edges)
    };

    let total_rows = premises.len() + neg_rows.len();
    match goal {
        ArithGoal::Lt { left, right } => {
            // Need `left - right <= -1` (combines with `right - left <= 0` -> `0 <= -1`).
            let path = find_path(left.0, right.0, -1)?;
            let mut w = vec![0u32; total_rows];
            for e in path {
                w[e] = w[e].saturating_add(1);
            }
            w[premises.len()] = 1;
            Some(w)
        }
        ArithGoal::Le { left, right } => {
            // Need `left - right <= 0` (combines with `right - left <= -1` -> `0 <= -1`).
            let path = find_path(left.0, right.0, 0)?;
            let mut w = vec![0u32; total_rows];
            for e in path {
                w[e] = w[e].saturating_add(1);
            }
            w[premises.len()] = 1;
            Some(w)
        }
        ArithGoal::NonNeg { value } => {
            // Need `0 - value <= 0` (combines with `value - 0 <= -1` -> `0 <= -1`).
            let path = find_path(ZERO_NODE, value.0, 0)?;
            let mut w = vec![0u32; total_rows];
            for e in path {
                w[e] = w[e].saturating_add(1);
            }
            w[premises.len()] = 1;
            Some(w)
        }
        ArithGoal::Neq { left, right } => {
            // Either `left < right` (uses neg row 1: `right - left <= 0`)
            // or `right < left` (uses neg row 0: `left - right <= 0`).
            if let Some(path) = find_path(left.0, right.0, -1) {
                let mut w = vec![0u32; total_rows];
                for e in path {
                    w[e] = w[e].saturating_add(1);
                }
                w[premises.len() + 1] = 1;
                return Some(w);
            }
            if let Some(path) = find_path(right.0, left.0, -1) {
                let mut w = vec![0u32; total_rows];
                for e in path {
                    w[e] = w[e].saturating_add(1);
                }
                w[premises.len()] = 1;
                return Some(w);
            }
            None
        }
        ArithGoal::Unreachable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_chained_index_guard_refutation() {
        let (i, k, j, n) = (Local(0), Local(1), Local(2), Local(3));
        // 0 <= i && i < k && k <= j && j < n
        let premises = vec![
            LinearIneq::lower(i, 0).unwrap(),
            LinearIneq::diff(i, k, -1).unwrap(),
            LinearIneq::diff(k, j, 0).unwrap(),
            LinearIneq::diff(j, n, -1).unwrap(),
        ];
        let g1 = ArithGoal::NonNeg { value: i };
        let w1 = synthesize_refutation(&premises, g1).expect("0 <= i");
        assert!(verify_refutation(&premises, g1, &w1).is_ok());

        let g2 = ArithGoal::Lt { left: i, right: j };
        let w2 = synthesize_refutation(&premises, g2).expect("i < j");
        assert_eq!(w2, vec![0, 1, 1, 0, 1]);
        assert!(verify_refutation(&premises, g2, &w2).is_ok());

        let g3 = ArithGoal::Neq { left: i, right: j };
        let w3 = synthesize_refutation(&premises, g3).expect("i != j");
        assert!(verify_refutation(&premises, g3, &w3).is_ok());

        let g4 = ArithGoal::Lt { left: j, right: n };
        let w4 = synthesize_refutation(&premises, g4).expect("j < n");
        assert!(verify_refutation(&premises, g4, &w4).is_ok());
    }

    #[test]
    fn verifies_scaled_integer_refutation_2i_minus_2j() {
        let (i, j) = (Local(0), Local(1));
        // 2i - 2j <= -1  =>  i < j  (requires multiplier 2 on negated goal j - i <= 0!)
        let premises = vec![LinearIneq::canonical(&[(i, 2), (j, -2)], -1).unwrap()];
        let goal = ArithGoal::Lt { left: i, right: j };
        let w = synthesize_refutation(&premises, goal).expect("scaled refutation");
        assert_eq!(w, vec![1, 2]);
        assert!(verify_refutation(&premises, goal, &w).is_ok());
    }

    #[test]
    fn rejects_non_strict_missing_contradiction_and_forged_weights() {
        let (i, k, j) = (Local(0), Local(1), Local(2));
        // i <= k && k <= j does NOT imply i < j
        let premises = vec![
            LinearIneq::diff(i, k, 0).unwrap(),
            LinearIneq::diff(k, j, 0).unwrap(),
        ];
        let goal = ArithGoal::Lt { left: i, right: j };
        assert!(synthesize_refutation(&premises, goal).is_none());
        assert!(verify_refutation(&premises, goal, &[1, 1, 1]).is_err());
        // Weight bound exceeded -> rejected
        assert!(verify_refutation(&premises, goal, &[MAX_CERT_WEIGHT + 1, 1, 1]).is_err());
        // Wrong length -> rejected
        assert!(verify_refutation(&premises, goal, &[1, 1]).is_err());
    }

    #[test]
    fn substitute_rejects_stale_target_aliasing_p0_1() {
        let (d, s, x) = (Local(0), Local(1), Local(2));
        // x = s + d_old (encoded as x - s - d <= 0 and -x + s + d <= 0)
        let f1 = LinearIneq::canonical(&[(x, 1), (s, -1), (d, -1)], 0).unwrap();
        let f2 = LinearIneq::canonical(&[(x, -1), (s, 1), (d, 1)], 0).unwrap();
        // Substituting s -> d MUST return None because `d` already occurs in the inequality!
        assert!(f1.substitute(s, d).is_none());
        assert!(f2.substitute(s, d).is_none());
        // Substituting into a fresh local `t` that does NOT occur is sound and allowed.
        let t = Local(3);
        let r = f1.substitute(s, t).expect("fresh target substitution");
        assert!(r.mentions(t) && !r.mentions(s));
    }
}
