//! The search procedure (spec section 6).
//!
//! Ownership model: `SearchEngine` OWNS its data, so it is `'static` — no
//! borrowed lifetimes, no self-referential structs.
//!
//! * `SearchEngine::new(kb, docs, scorer)` builds the `Structures` snapshot
//!   from the owned KB entities + company docs and keeps it as
//!   `Arc<Structures>`. Rebuilding on a DB change is just constructing a new
//!   engine; with `arc_swap::ArcSwap<SearchEngine>` the swap is wait-free and
//!   in-flight queries finish against the old snapshot (RCU semantics).
//! * Queries take `&self`. That is REQUIRED for arc-swap: `load()` hands out
//!   shared references, so `&mut self` entry points are unusable behind one.
//!   All per-query mutable state (scorer + scratch buffers) therefore lives
//!   in `Mutex<Core>`. Concurrent queries on one engine serialise on that
//!   lock; for heavy parallel load use one engine per worker thread sharing
//!   the same `Arc<Structures>` (see `structures_arc` / `from_structures`) —
//!   those locks are then uncontended.
//! * Candidates no longer borrow from `Structures` (the old `&'a str` fields
//!   are gone): they store small `Src` index handles, resolved to text only
//!   when output rows are built. That is what keeps the scratch `Core`
//!   lifetime-free and therefore storable in the Mutex.
//!
//! Query-path allocation strategy (unchanged):
//! * the engine owns every scratch buffer (query `Normalized`, variants,
//!   candidate lists, rows); after warm-up the only per-query allocations are
//!   the returned `Row`s (owned strings, a handful of rows above threshold).
//! * `branchSetFor` (spec 6.2) is precomputed per candidate key at startup;
//!   the TS rebuilds it per entity per query.
//! * the dropped-words `Normalized` (TS `fromTokens` inside `branchMatch`) is
//!   built ONCE per variant, not once per entity per variant.
//! * C1/C2/rows are `Vec`s indexed by kb/owner index — no string hashing.
use lexical_sort::lexical_cmp;

use crate::config::{
    ACRONYM_DISCOUNT, MAX_DROPPED_WORDS, THRESHOLD, VARIANT_KNOWN_BASE, VARIANT_KNOWN_PER_EDIT,
    VARIANT_UNKNOWN,
};
use crate::normalize::Normalizer;
use crate::similarity::score_string;
use crate::structures::{Structures, build_structures};
use crate::types::{
    BranchRef, BranchRow, BranchStatus, Channel, CompanyDoc, IndexedString, KbEntity, Kind,
    MatchData, Normalized, QueryBranchInfo, QueryBranchStatus, Row, RowParent, ScoreResult,
};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
// ---------------------------------------------------------------------------
// Scorer abstraction (scoreString is provided elsewhere, spec 5)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct SearchOpts {
    pub typeahead: bool,
    pub limit: Option<usize>,
}

/// TS `MatchableString`: the channel plus a reference to the normalized string.
pub struct Matchable<'a> {
    pub channel: Channel,
    pub n: &'a Normalized,
}

/// Implemented by the spec-5 scoring engine. `&mut self` so implementations
/// can keep edit-distance scratch buffers. The engine stores the scorer
/// inside its own mutex, so implementations need only `Send` — no `Sync`.
pub trait Scorer {
    fn score_string(
        &mut self,
        v: &Normalized,
        s: Matchable,
        whole_only: bool,
    ) -> Option<ScoreResult>;
}

// ---------------------------------------------------------------------------
// Borrow-free candidate handles
// ---------------------------------------------------------------------------

/// Identifies one `IndexedString` inside `Structures` without borrowing it.
/// Candidates live in the engine's reusable scratch, so they must be
/// lifetime-free; the text/branch ids are resolved only when an output row is
/// built (few rows, so the two index hops are irrelevant).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    /// `kb_strings_by_entity[k][s]`
    Kb { k: usize, s: usize },
    /// `db_owners[o].strings[s]`
    Db { o: usize, s: usize },
}

/// Which entity the candidate loop is scoring (passed into `best_for_entity`).
#[derive(Clone, Copy)]
enum EntityRef {
    Kb(usize),
    Db(usize),
}

impl EntityRef {
    fn src(self, string_idx: usize) -> Src {
        match self {
            EntityRef::Kb(k) => Src::Kb { k, s: string_idx },
            EntityRef::Db(o) => Src::Db { o, s: string_idx },
        }
    }
}

fn src_string(st: &Structures, src: Src) -> &IndexedString {
    match src {
        Src::Kb { k, s } => &st.kb_strings_by_entity[k][s],
        Src::Db { o, s } => &st.db_owners[o].strings[s],
    }
}

/// Resolve a branch-set hit (spec 6.2) back to its `BranchRef`; the set is
/// always the one precomputed for the same entity that produced `src`.
fn branch_ref(st: &Structures, src: Src, idx: usize) -> &BranchRef {
    match src {
        Src::Kb { k, .. } => &st.kb_branch_sets[k][idx],
        Src::Db { o, .. } => &st.db_owners[o].branch_set[idx],
    }
}

// ---------------------------------------------------------------------------
// Internal candidate / variant types (lifetime-free, no per-query Strings)
// ---------------------------------------------------------------------------

/// TS `CandidateMatch` with index handles instead of owned Strings.
#[derive(Clone, Copy, Debug)]
struct Cand {
    /// After variant penalty, before the acronym-likelihood discount (spec 5.3).
    score: f64,
    /// Filled in after the entity's best is picked; threshold applies to this.
    final_score: f64,
    kind: Kind,
    edits: u32,
    channel: Channel,
    /// The winning `IndexedString` (text / branch ids resolved via `Structures`).
    src: Src,
    /// Index into the variant scratch; None = plain query won.
    variant_idx: Option<usize>,
    /// Branch recognition of the dropped words (spec 6.2): index into the
    /// entity's precomputed branch set + edit distance. None for plain.
    branch_hit: Option<(usize, u32)>,
}

/// TS `Variant` with reused arenas (spec 6.2).
struct VariantData {
    /// The plain query, or the query with 0/1/2 words dropped from one edge.
    v: Normalized,
    /// The dropped words, normalized — TS builds this inside `branchMatch`
    /// for EVERY entity; we build it once per variant.
    d: Normalized,
    /// The dropped words as typed (normalized), joined by " "; empty for plain.
    dropped_text: String,
    /// True for the plain query.
    plain: bool,
}

struct RowInternal {
    kb_idx: Option<usize>,
    owner_idx: Option<usize>,
    best: Cand,
}

// ---------------------------------------------------------------------------
// Channel priority (spec 6.4) — depends on query acronym likelihood
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct ChannelRank {
    acro: bool,
}

impl ChannelRank {
    pub fn for_likelihood(query_likelihood: f64) -> Self {
        Self {
            acro: query_likelihood >= 0.5,
        }
    }

    #[inline]
    pub fn rank(self, ch: Channel) -> usize {
        const ACRO: [Channel; 4] = [Channel::Acr, Channel::Name, Channel::Alias, Channel::Brand];
        const DEFAULT: [Channel; 4] = [Channel::Name, Channel::Alias, Channel::Brand, Channel::Acr];
        let order = if self.acro { ACRO } else { DEFAULT };
        order.iter().position(|&c| c == ch).unwrap_or(usize::MAX)
    }
}

/// 5.3: acronym-looking queries discount non-exact matches; exact 1.00 untouched.
pub fn final_score(raw_score: f64, query_likelihood: f64) -> f64 {
    if raw_score >= 1.0 - 1e-9 {
        return 1.0;
    }
    raw_score * (1.0 - ACRONYM_DISCOUNT * query_likelihood)
}

// ---------------------------------------------------------------------------
// Deterministic comparisons (spec 6.4). NOTE: `.length` in the TS is UTF-16
// length, so mirror it here (differs from byte length for non-ASCII names).
// ---------------------------------------------------------------------------

#[inline]
fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// JS `a.name.localeCompare(b.name) < 0` approximation (lexical_cmp, case
/// insensitive, accents folded to ASCII). Deterministic; may differ from ICU
/// collation on punctuation (lexical_cmp sorts punctuation first).
fn locale_lt(x: &str, y: &str) -> bool {
    lexical_cmp(x, y) == Ordering::Less
}

/// 6.1: better picks the higher score; tie prefers the plain query, then
/// channel priority, then the shorter matched text.
fn is_better_candidate(st: &Structures, cand: &Cand, best: &Cand, rank: ChannelRank) -> bool {
    if cand.score != best.score {
        return cand.score > best.score;
    }
    let cand_plain = usize::from(cand.variant_idx.is_none());
    let best_plain = usize::from(best.variant_idx.is_none());
    if cand_plain != best_plain {
        return cand_plain < best_plain;
    }
    let cand_rank = rank.rank(cand.channel);
    let best_rank = rank.rank(best.channel);
    if cand_rank != best_rank {
        return cand_rank < best_rank;
    }
    utf16_len(&src_string(st, cand.src).ss.text) < utf16_len(&src_string(st, best.src).ss.text)
}

fn better_branch_match(a: (&BranchRef, u32), b: (&BranchRef, u32)) -> bool {
    if a.1 != b.1 {
        return a.1 < b.1;
    }
    let a_db = usize::from(a.0.id.is_none());
    let b_db = usize::from(b.0.id.is_none());
    if a_db != b_db {
        return a_db < b_db; // DB branch over KB-only
    }
    if utf16_len(&a.0.name) != utf16_len(&b.0.name) {
        return utf16_len(&a.0.name) < utf16_len(&b.0.name);
    }
    locale_lt(&a.0.name, &b.0.name)
}

/// 6.3 merge: higher score; on equal score keep the branch-doc match, since
/// that carries branchId; then channel priority.
fn is_better_on_merge(st: &Structures, cand: &Cand, current: &Cand, rank: ChannelRank) -> bool {
    if cand.score != current.score {
        return cand.score > current.score;
    }
    let cand_branch = usize::from(src_string(st, cand.src).branch_id.is_none());
    let cur_branch = usize::from(src_string(st, current.src).branch_id.is_none());
    if cand_branch != cur_branch {
        return cand_branch < cur_branch;
    }
    rank.rank(cand.channel) < rank.rank(current.channel)
}

#[inline]
fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

// ---------------------------------------------------------------------------
// SearchEngine
// ---------------------------------------------------------------------------

pub struct SearchEngine {
    /// Immutable snapshot shared with `structures_arc()` consumers and
    /// per-worker engines. `Arc` (not a plain field) so the snapshot can be
    /// handed out and rebuilt without any lifetime tying the engine down.
    structures: Arc<Structures>,
    /// All per-query mutable state, behind a lock so queries run through
    /// `&self` (required for `ArcSwap::load()`). Poisoning is recovered from:
    /// `run_query` clears every buffer before using it, so a panicked query
    /// leaves nothing behind.
    core: Mutex<Core>,
}

/// Scorer + scratch buffers, reused across queries. Lifetime-free: candidates
/// reference `Structures` through `Src` handles, never directly.
struct Core {
    /*scorer: Box<dyn Scorer + Send>,*/
    norm: Normalizer,
    q: Normalized,
    q_copy: String,
    q_ranges: Vec<(u32, u32)>,
    row_scratch_norm: Normalized,
    variants: Vec<VariantData>,
    /// Number of variants valid for the current query (1 + 2*kmax).
    variant_count: usize,
    c1: Vec<(usize, Cand)>,
    c2: Vec<(usize, Cand)>,
    rows: Vec<RowInternal>,
    row_by_kb: HashMap<usize, u32>,
}

impl Core {
    fn new(/*scorer: Box<dyn Scorer + Send>*/) -> Self {
        Self {
            /*scorer,*/
            norm: Normalizer::new(),
            q: Normalized::default(),
            q_copy: String::new(),
            q_ranges: Vec::new(),
            row_scratch_norm: Normalized::default(),
            variants: (0..1 + 2 * MAX_DROPPED_WORDS)
                .map(|_| VariantData {
                    v: Normalized::default(),
                    d: Normalized::default(),
                    dropped_text: String::new(),
                    plain: true,
                })
                .collect(),
            variant_count: 1,
            c1: Vec::new(),
            c2: Vec::new(),
            rows: Vec::new(),
            row_by_kb: HashMap::new(),
        }
    }
}

impl SearchEngine {
    /// Builds the engine from OWNED data (kb entities + company docs). The
    /// `Structures` snapshot is constructed here — startup allocations are
    /// fine — and kept as an `Arc`, so the engine is `'static` and can live
    /// in an `arc_swap::ArcSwap`.
    pub fn new(
        kb: Vec<KbEntity>,
        docs: Vec<CompanyDoc>, /*, scorer: Box<dyn Scorer + Send>*/
    ) -> Self {
        Self::from_structures(Arc::new(build_structures(kb, docs)) /*, scorer*/)
    }

    /// Wrap an already-built snapshot. The parallel pattern: one engine per
    /// worker thread, all cloning the same `Arc<Structures>` (see
    /// `structures_arc`). Their scratch locks are then uncontended and every
    /// worker keeps the `&self` API.
    pub fn from_structures(
        structures: Arc<Structures>, /*, scorer: Box<dyn Scorer + Send>*/
    ) -> Self {
        Self {
            structures,
            core: Mutex::new(Core::new(/*scorer*/)),
        }
    }

    /// The snapshot this engine queries against.
    pub fn structures(&self) -> &Structures {
        &self.structures
    }

    /// Cheap handle to the snapshot, for per-worker engines or an
    /// `ArcSwap<Structures>`.
    pub fn structures_arc(&self) -> Arc<Structures> {
        Arc::clone(&self.structures)
    }

    pub fn run_search(&self, raw_query: &str) -> Vec<Row> {
        let mut out = Vec::new();
        self.run_search_into(raw_query, SearchOpts::default(), &mut out);
        out
    }

    /// Zero-alloc variant: caller reuses `out` across queries (rows themselves
    /// own their strings — they are the returned data). `&self`: safe to call
    /// through an `ArcSwap` `load()` from several threads; concurrent queries
    /// share the scratch lock.
    pub fn run_search_into(&self, raw_query: &str, search_opts: SearchOpts, out: &mut Vec<Row>) {
        let st: &Structures = &self.structures;
        let mut c = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        run_query(st, &mut c, raw_query, search_opts, out);
    }
}

fn row_in_db(st: &Structures, r: &RowInternal) -> bool {
    r.owner_idx.is_some() || r.kb_idx.is_some_and(|k| st.kb_db_id[k].is_some())
}

fn run_query(st: &Structures, c: &mut Core, raw_query: &str, search_opts: SearchOpts, out: &mut Vec<Row>) {
    out.clear();

    c.norm.normalize_into(raw_query, &mut c.q);
    if c.q.flags.empty {
        return;
    }
    c.q.typeahead = search_opts.typeahead && raw_query.chars().last().is_some_and(|ch| ch.is_alphanumeric());

    let rank = ChannelRank::for_likelihood(c.q.acronym_likelihood);
    let q_likelihood = c.q.acronym_likelihood;
    build_variants(c);

    // C1: KB candidates. Candidates in C1 are always returned.
    c.c1.clear();
    for k in 0..st.kb.len() {
        let strings = &st.kb_strings_by_entity[k];
        if strings.is_empty() {
            continue;
        }
        let Some(mut best) = best_for_entity(
            st,
            c,
            strings,
            &st.kb_branch_sets[k],
            EntityRef::Kb(k),
            rank,
        ) else {
            continue;
        };
        best.final_score = final_score(best.score, q_likelihood);
        if best.final_score >= THRESHOLD {
            c.c1.push((k, best));
        }
    }

    // C2: DB candidates (company and branch strings), keyed by owner.
    c.c2.clear();
    for o in 0..st.db_owners.len() {
        let owner = &st.db_owners[o];
        if owner.strings.is_empty() {
            continue;
        }
        let Some(mut best) = best_for_entity(
            st,
            c,
            &owner.strings,
            &owner.branch_set,
            EntityRef::Db(o),
            rank,
        ) else {
            continue;
        };
        best.final_score = final_score(best.score, q_likelihood);
        if best.final_score >= THRESHOLD {
            c.c2.push((o, best));
        }
    }

    // Merge into rows, keyed by identity only (kbIdx <-> ownerIdx). Rows are
    // never deduplicated by name similarity (spec 6.3). Split the disjoint
    // Core fields so c1/c2 can be iterated while rows/row_by_kb grow. The
    // block confines the field borrows so the output pass can split again.
    c.rows.clear();
    c.row_by_kb.clear();
    {
        let Core {
            c1,
            c2,
            rows,
            row_by_kb,
            ..
        } = &mut *c;
        for &(k, best) in c1.iter() {
            row_by_kb.insert(k, rows.len() as u32);
            rows.push(RowInternal {
                kb_idx: Some(k),
                owner_idx: st.kb_owner_idx[k],
                best,
            });
        }
        for &(o, best) in c2.iter() {
            match st.db_owners[o].kb_idx {
                Some(k) => match row_by_kb.get(&k) {
                    Some(&ri) => {
                        let row = &mut rows[ri as usize];
                        row.owner_idx = Some(o);
                        if is_better_on_merge(st, &best, &row.best, rank) {
                            row.best = best;
                        }
                    }
                    None => {
                        row_by_kb.insert(k, rows.len() as u32);
                        rows.push(RowInternal {
                            kb_idx: Some(k),
                            owner_idx: Some(o),
                            best,
                        });
                    }
                },
                None => {
                    rows.push(RowInternal {
                        kb_idx: None,
                        owner_idx: Some(o),
                        best,
                    });
                }
            }
        }

        // 6.4 Deterministic sort
        rows.sort_by(|a, b| {
            let sa = round3(a.best.final_score);
            let sb = round3(b.best.final_score);
            if sa != sb {
                return sb.partial_cmp(&sa).expect("scores are finite");
            }
            let a_db = usize::from(!row_in_db(st, a));
            let b_db = usize::from(!row_in_db(st, b));
            if a_db != b_db {
                return a_db.cmp(&b_db); // returning what is already in the DB is the point
            }
            let ca = rank.rank(a.best.channel);
            let cb = rank.rank(b.best.channel);
            if ca != cb {
                return ca.cmp(&cb);
            }
            let da = display_name(st, a);
            let dbn = display_name(st, b);
            let (la, lb) = (utf16_len(da), utf16_len(dbn));
            if la != lb {
                return la.cmp(&lb);
            }
            lexical_cmp(da, dbn)
        });
    }

    // Output: split disjoint fields again — rows are read while norm and the
    // row scratch are mutated for branch folding.
    let Core {
        rows,
        variants,
        norm,
        row_scratch_norm,
        ..
    } = &mut *c;

    if let Some(l) = search_opts.limit { rows.truncate(l); }
    for (i, r) in rows.iter().enumerate() {
        out.push(build_row(st, r, i + 1, variants, norm, row_scratch_norm));
    }
}

/// 6.2: drop up to MAX_DROPPED_WORDS words from either edge of the query.
/// A query like "peoples bank kandy" is longer than any name, so the
/// plain query cannot match.
fn build_variants(c: &mut Core) {
    let n = c.q.ranges.len();
    c.q_copy.clear();
    c.q_copy.push_str(&c.q.buf);
    c.q_ranges.clear();
    c.q_ranges.extend_from_slice(&c.q.ranges);

    let kmax = MAX_DROPPED_WORDS.min(n.saturating_sub(1));
    c.variant_count = 1 + 2 * kmax;
    for vd in &mut c.variants {
        vd.dropped_text.clear();
        vd.plain = false;
    }
    let t = c.q.typeahead;
    // plain query first (TS pushes it first)
    {
        let vd = &mut c.variants[0];
        vd.plain = true;
        c.norm.from_ranges_into(&c.q_copy, &c.q_ranges[..n], &mut vd.v);
        vd.v.typeahead = t;
    }
    // per k: end-drop variant, then start-drop variant (TS push order)
    for k in 1..=kmax {
        let vi = 2 * k - 1;
        {
            let vd = &mut c.variants[vi];
            c.norm.from_ranges_into(&c.q_copy, &c.q_ranges[..n - k], &mut vd.v);
            c.norm.from_ranges_into(&c.q_copy, &c.q_ranges[n - k..], &mut vd.d);
            vd.v.typeahead = false;
            vd.d.typeahead = t;

            for (j, &(s, e)) in c.q_ranges[n - k..].iter().enumerate() {
                if j > 0 {
                    vd.dropped_text.push(' ');
                }
                vd.dropped_text.push_str(&c.q_copy[s as usize..e as usize]);
            }
        }
        let vi = 2 * k;
        {
            let vd = &mut c.variants[vi];
            c.norm.from_ranges_into(&c.q_copy, &c.q_ranges[k..], &mut vd.v);
            c.norm.from_ranges_into(&c.q_copy, &c.q_ranges[..k], &mut vd.d);
            vd.v.typeahead = t;
            vd.d.typeahead = false;

            for (j, &(s, e)) in c.q_ranges[..k].iter().enumerate() {
                if j > 0 {
                    vd.dropped_text.push(' ');
                }
                vd.dropped_text.push_str(&c.q_copy[s as usize..e as usize]);
            }
        }
    }
}

/// Score every string of one entity against the plain query and all
/// variants (spec 6.1). No cap applied here: every candidate above the
/// threshold is kept by the caller.
fn best_for_entity(
    st: &Structures,
    c: &mut Core,
    strings: &[IndexedString],
    branch_set: &[BranchRef],
    entity: EntityRef,
    rank: ChannelRank,
) -> Option<Cand> {
    // Split the core borrow: the variants scratch is shared while the scorer
    // runs mutably (it may hold edit-distance scratch of its own).
    let vc = c.variant_count;
    let Core {
        /*scorer,*/ variants,
        ..
    } = c;
    /*let scorer: &mut (dyn Scorer + Send) = scorer.as_mut();*/
    let mut best: Option<Cand> = None;
    for (vi, vd) in variants.iter().take(vc).enumerate() {
        // Variant penalty is decided per entity by whether the dropped
        // words are one of that entity's branches (spec 6.2). 0 for plain.
        let (penalty, bm) = if vd.plain {
            (0.0, None)
        } else {
            let bm = branch_match(/*scorer,*/ &vd.d, branch_set);
            let p = match bm {
                Some((_, edits)) => VARIANT_KNOWN_BASE + VARIANT_KNOWN_PER_EDIT * edits as f64,
                None => VARIANT_UNKNOWN,
            };
            (p, bm)
        };
        let whole_only = !vd.plain && bm.is_none();
        for (si, s) in strings.iter().enumerate() {
            let m = Matchable {
                channel: s.ss.channel,
                n: &s.ss.normalized,
            };
            let Some(r) = score_string(&vd.v, m, whole_only) else {
                continue;
            };
            let cand = Cand {
                score: r.score - penalty,
                final_score: 0.0,
                kind: r.kind,
                edits: r.edits,
                channel: s.ss.channel,
                src: entity.src(si),
                variant_idx: if vd.plain { None } else { Some(vi) },
                branch_hit: if vd.plain { None } else { bm },
            };
            if best.map_or(true, |b| is_better_candidate(st, &cand, &b, rank)) {
                best = Some(cand);
            }
        }
    }
    best
}

/// Whether the dropped words are one of the entity's own branches. Uses
/// the same scorer and the same edit rules as names, with wholeOnly = true,
/// so "kandi" is recognized as "kandy". Returns the index into `branches`.
fn branch_match(
    /*scorer: &mut (dyn Scorer + Send),*/
    d: &Normalized,
    branches: &[BranchRef],
) -> Option<(usize, u32)> {
    let mut best: Option<(usize, &BranchRef, u32)> = None;
    for (i, b) in branches.iter().enumerate() {
        let m = Matchable {
            channel: Channel::Name,
            n: &b.normalized,
        };
        let Some(r) = score_string(d, m, true) else {
            continue;
        };
        let cand = (i, b, r.edits);
        if best.map_or(true, |bb| better_branch_match((b, r.edits), (bb.1, bb.2))) {
            best = Some(cand);
        }
    }
    best.map(|(i, _, edits)| (i, edits))
}

fn display_name<'a>(st: &'a Structures, row: &RowInternal) -> &'a str {
    if let Some(k) = row.kb_idx {
        return &st.kb[k].full_name;
    }
    if let Some(o) = row.owner_idx {
        return &st.docs[st.db_owners[o].doc_idx].company_name;
    }
    src_string(st, row.best.src)
        .branch_name
        .as_deref()
        .unwrap_or("Unknown")
}

fn label_for(channel: Channel, /* kind: Kind, */ matched_text: &str, display_name: &str) -> String {
    match channel {
        // Kind resolving happens on the client side during rendering
        Channel::Name => {
            return "".to_string(); // No need to return anything if the name matched
            /* if kind == Kind::Exact {
                "Name match".to_string()
            } else {
                format!("Similar name: {matched_text}")
            } */
        }
        Channel::Acr => format!("Acronym of {display_name}"), // spelling/partial never occurs: acronyms are exact
        Channel::Alias => {
            return  format!("Also known as \"{matched_text}\"");
            /* if kind == Kind::Exact {
                return  format!("Also known as {matched_text}");
            } else {
                return  format!("Similar to alias: {matched_text}");
            } */
        }
        Channel::Brand => {
            return format!("Product of {display_name}");
            /* if kind == Kind::Exact {
            } else {
                format!("Similar to {matched_text}, a product of {display_name}")
            } */
        }
    }
}

/// 6.6 queryBranch: what the query said about a branch.
fn build_query_branch(
    st: &Structures,
    best: &Cand,
    variants: &[VariantData],
) -> Option<QueryBranchInfo> {
    if let Some(vi) = best.variant_idx {
        let text = variants[vi].dropped_text.clone();
        if let Some((bi, edits)) = best.branch_hit {
            let b = branch_ref(st, best.src, bi);
            return Some(if b.id.is_some() {
                QueryBranchInfo {
                    text,
                    matched_name: Some(b.name.clone()),
                    status: QueryBranchStatus::Added,
                    edits,
                    branch_id: b.id.clone(),
                }
            } else {
                QueryBranchInfo {
                    text,
                    matched_name: Some(b.name.clone()),
                    status: QueryBranchStatus::Known,
                    edits,
                    branch_id: None,
                }
            });
        }
        return Some(QueryBranchInfo {
            text,
            matched_name: None,
            status: QueryBranchStatus::Unrecognized,
            edits: 0,
            branch_id: None,
        });
    }
    // Winning match is a DB branch doc (branch ids ride on the IndexedString).
    let is = src_string(st, best.src);
    if let Some(bid) = &is.branch_id {
        let name = is.branch_name.clone().unwrap_or_default();
        return Some(QueryBranchInfo {
            text: name.clone(),
            matched_name: Some(name),
            status: QueryBranchStatus::Added,
            edits: 0,
            branch_id: Some(bid.clone()),
        });
    }
    None
}

/// 6.5 + 7: build one output row. Rows are few (above threshold), so owned
/// Strings here are fine.
fn build_row(
    st: &Structures,
    row: &RowInternal,
    rank_number: usize,
    variants: &[VariantData],
    norm: &mut Normalizer,
    scratch: &mut Normalized,
) -> Row {
    let best = &row.best;
    let matched_text: &str = &src_string(st, best.src).ss.text;
    let display_name_str = display_name(st, row).to_string();

    // KB parent pass-through, no effect on scoring (spec 11.5).
    let mut parent: Option<RowParent> = None;
    if let Some(k) = row.kb_idx {
        let entity = &st.kb[k];
        if let Some(pid) = &entity.parent_id {
            if let Some(&pk) = st.kb_by_id.get(pid) {
                parent = Some(RowParent {
                    kb_id: pid.clone(),
                    name: st.kb[pk].full_name.clone(),
                    relation: entity.parent_relation,
                });
            }
        }
    }

    // 6.5 Branches of a row: complete for every row; collapsing is a UI concern.
    let mut branches: Vec<BranchRow> = Vec::new();
    let mut db_branch_folded: HashSet<String> = HashSet::new();
    if let Some(o) = row.owner_idx {
        let db_id = &st.db_owners[o].id;
        if let Some(doc_idxs) = st.branches_by_parent.get(db_id) {
            for &di in doc_idxs {
                let doc = &st.docs[di];
                let Some(name) = doc.branch_keys.first() else {
                    continue;
                };
                norm.normalize_into(name, scratch);
                db_branch_folded.insert(scratch.folded_compact().to_string());
                branches.push(BranchRow {
                    name: name.clone(),
                    status: BranchStatus::Added,
                    branch_id: Some(doc.id.clone()),
                });
            }
        }
    }
    if let Some(k) = row.kb_idx {
        for b in &st.kb_branches[k] {
            // "known" means in the KB but not in the DB, so the user can add it.
            if db_branch_folded.contains(b.normalized.folded_compact()) {
                continue;
            }
            branches.push(BranchRow {
                name: b.name.clone(),
                status: BranchStatus::Known,
                branch_id: None,
            });
        }
    }
    branches.sort_by(|a, b| lexical_cmp(&a.name, &b.name));

    // TS `row.dbId`: the owner company's id, or the C3 join result for kb rows
    // (kept even when the joined company has no strings / no owner entry).
    let db_id = row
        .owner_idx
        .map(|o| st.db_owners[o].id.clone())
        .or_else(|| row.kb_idx.and_then(|k| st.kb_db_id[k].clone()));
    let in_db = db_id.is_some();
    let label = label_for(best.channel/* , best.kind */, matched_text, &display_name_str);
    let mut blacklist = false;
    if let Some(doc_id) = &db_id {
        if let Some(idx) = st.doc_by_id.get(doc_id.as_str()) {
            blacklist = st.docs[*idx].blacklisted;
        }
    }
    Row {
        rank: rank_number as u32,
        score: round3(best.final_score),
        kb_id: row.kb_idx.map(|k| st.kb[k].id.clone()),
        db_id,
        display_name: display_name_str,
        in_db, /*row.owner_idx.is_some(),*/
        parent,
        match_data: MatchData {
            channel: best.channel,
            kind: best.kind,
            matched_text: matched_text.to_string(),
            edits: best.edits,
            label,
        },
        query_branch: build_query_branch(st, best, variants),
        branches,
        is_blacklisted: blacklist,
    }
}
