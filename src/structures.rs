//! Startup: build the KB search strings and the DB structures (spec sections 3 and 4).
//!
//! Hot-path keying: everything the query path iterates is index- or vec-based;
//! String-keyed HashMaps are only for id lookups and the final Row output.
//! `branchSetFor` (spec 6.2) is precomputed per candidate key at startup: the
//! (kbId, companyId) pairs are fixed once `kb_to_db` / `db_to_kb` exist, so
//! the query path never rebuilds branch sets.
use crate::config::CHANNEL_PRIORITY_FOR_DEDUPE;
use crate::normalize::Normalizer;
use crate::types::{
    BranchRef, BranchSource, Channel, CompanyDoc, CompanyType, IndexedString, KbEntity,
    SearchString,
};
use std::collections::{HashMap, HashSet};

/// One DB owner company in the query hot path (spec 6.1: was
/// `dbStringsByOwner: Map<string, IndexedString[]>`). Owners appear in
/// first-appearance doc order, matching JS Map iteration order.
pub struct DbOwner {
    /// The company doc _id (owner of all its strings).
    pub id: String,
    /// Index into `docs` of the owner company doc.
    pub doc_idx: usize,
    /// `db_to_kb` join resolved at startup (C3/merge, spec 6.3).
    pub kb_idx: Option<usize>,
    pub strings: Vec<IndexedString>,
    /// Precomputed `branchSetFor(dbToKb[owner], owner)`.
    pub branch_set: Vec<BranchRef>,
}

pub struct Structures {
    pub kb: Vec<KbEntity>,
    pub docs: Vec<CompanyDoc>,

    // Index into kb
    pub kb_by_id: HashMap<String, usize>,
    /// KB index, keyed by kb index (spec 6.1).
    pub kb_strings_by_entity: Vec<Vec<IndexedString>>,
    /// Branch keys of KB entities (spec 3.1), keyed by kb index.
    pub kb_branches: Vec<Vec<BranchRef>>,
    /// Precomputed `branchSetFor(kbId, kbToDb[kbId])` per kb index.
    pub kb_branch_sets: Vec<Vec<BranchRef>>,
    /// `kb_to_db` join resolved to an owner index, per kb index.
    pub kb_owner_idx: Vec<Option<usize>>,
    /// C3 join result (TS `row.dbId` for kb rows) per kb index.
    pub kb_db_id: Vec<Option<String>>,

    // Index into docs
    pub doc_by_id: HashMap<String, usize>,
    /// Branch docs grouped by parentId — always complete, every branch has a parentId (spec 4).
    pub branches_by_parent: HashMap<String, Vec<usize>>,
    /// Join key: normalized nameKey -> companyId. Duplicate nameKey keeps the smaller _id.
    pub company_by_name_key: HashMap<String, String>,
    /// C3: attach the DB _id to KB candidates.
    pub kb_to_db: HashMap<String, String>,
    /// Inverse of kb_to_db, used to merge rows.
    pub db_to_kb: HashMap<String, String>,
    /// DB hot-path index: one entry per owner company with at least one string.
    pub db_owners: Vec<DbOwner>,
    /// owner id -> index into db_owners.
    pub owner_by_id: HashMap<String, usize>,
    /// Branch refs per DB company, built from branch docs (spec 4).
    pub db_branches: HashMap<String, Vec<BranchRef>>,
}

fn dedupe_priority(channel: Channel) -> usize {
    CHANNEL_PRIORITY_FOR_DEDUPE
        .iter()
        .position(|&c| c == channel)
        .unwrap_or(usize::MAX) // unknown channel loses to every known one
}

/// Spec 6.2 `branchSetFor`: union of DB branches and KB branches, deduplicated
/// by foldedCompact, DB first (it carries the id). Startup-only: clones are fine.
fn push_branch_set(out: &mut Vec<BranchRef>, seen: &mut HashSet<String>, branches: &[BranchRef]) {
    for b in branches {
        if !seen.insert(b.normalized.folded_compact().to_string()) {
            continue;
        }
        out.push(b.clone());
    }
}

pub fn build_structures(kb: Vec<KbEntity>, docs: Vec<CompanyDoc>) -> Structures {
    let kb_by_id: HashMap<String, usize> = kb
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.clone(), i))
        .collect();

    // --- KB search strings (spec 3) ---
    // Startup-only code: allocations are fine here, so we use the convenient
    // owned `normalize()` and clone display text. The query path keeps
    // `normalize_into` + scratch buffers.
    let mut normalizer = Normalizer::new();
    let mut kb_strings_by_entity: Vec<Vec<IndexedString>> = Vec::with_capacity(kb.len());
    let mut kb_branches: Vec<Vec<BranchRef>> = Vec::with_capacity(kb.len());

    for e in &kb {
        // Startup check: KB and normalizer must agree, else fail fast.
        let name_n = normalizer.normalize(&e.full_name);
        let norm_n = normalizer.normalize(&e.normalized_name);
        if name_n.canonical() != norm_n.canonical() {
            panic!(
                "KB and normalizer disagree for entity \"{}\": \
                 fullName \"{}\" -> \"{}\" but normalizedName \"{}\" -> \"{}\"",
                e.id,
                e.full_name,
                name_n.canonical(),
                e.normalized_name,
                norm_n.canonical()
            );
        }

        let mut raw_strings: Vec<IndexedString> = Vec::new();
        raw_strings.push(IndexedString {
            ss: SearchString {
                channel: Channel::Name,
                text: e.full_name.clone(),
                normalized: name_n,
            },
            owner: None,
            branch_id: None,
            branch_name: None,
        });
        if let Some(acr) = &e.primary_acronym {
            raw_strings.push(IndexedString {
                ss: SearchString {
                    channel: Channel::Acr,
                    text: acr.clone(),
                    normalized: normalizer.normalize(acr),
                },
                owner: None,
                branch_id: None,
                branch_name: None,
            });
        }
        for a in &e.aliases {
            raw_strings.push(IndexedString {
                ss: SearchString {
                    channel: Channel::Alias,
                    text: a.clone(),
                    normalized: normalizer.normalize(a),
                },
                owner: None,
                branch_id: None,
                branch_name: None,
            });
        }
        for b in &e.known_brands {
            raw_strings.push(IndexedString {
                ss: SearchString {
                    channel: Channel::Brand,
                    text: b.clone(),
                    normalized: normalizer.normalize(b),
                },
                owner: None,
                branch_id: None,
                branch_name: None,
            });
        }

        // Drop duplicates inside one entity (same compact), keep the highest
        // channel priority: NAME > ACR > ALIAS > BRAND. Skip strings that
        // normalize to nothing.
        //
        // NOTE: the TS code relies on JS Map iteration order (first insertion
        // wins the position, later replacements only swap the value). We keep
        // that order with an explicit index map.
        let mut by_compact: HashMap<String, usize> = HashMap::new();
        let mut strings: Vec<IndexedString> = Vec::new();
        for s in raw_strings {
            if s.ss.normalized.flags.empty {
                continue;
            }
            let compact = s.ss.normalized.compact();
            let keep = match by_compact.get(&compact) {
                None => true,
                Some(&pos) => {
                    dedupe_priority(s.ss.channel) < dedupe_priority(strings[pos].ss.channel)
                }
            };
            if keep {
                match by_compact.get(&compact) {
                    None => {
                        by_compact.insert(compact, strings.len());
                        strings.push(s);
                    }
                    Some(&pos) => strings[pos] = s,
                }
            }
        }
        kb_strings_by_entity.push(strings);

        // Branch keys (spec 3.1).
        let mut branches: Vec<BranchRef> = Vec::new();
        for b in &e.branch_keys {
            let n = normalizer.normalize(b);
            if !n.flags.empty {
                branches.push(BranchRef {
                    name: b.clone(),
                    normalized: n,
                    id: None,
                    source: BranchSource::Kb,
                });
            }
        }
        kb_branches.push(branches);
    }

    // --- DB structures (spec 4) ---
    let doc_by_id: HashMap<String, usize> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| (d.id.clone(), i))
        .collect();

    let mut branches_by_parent: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, d) in docs.iter().enumerate() {
        if d.company_type == CompanyType::Branch {
            if let Some(parent) = &d.parent_id {
                branches_by_parent
                    .entry(parent.clone())
                    .or_default()
                    .push(i);
            }
        }
    }

    let mut company_by_name_key: HashMap<String, String> = HashMap::new();
    for d in &docs {
        if d.company_type != CompanyType::Company {
            continue;
        }
        for key in &d.name_keys {
            let canonical = normalizer.normalize(key).canonical(); // nameKeys are canonical already; normalize defensively
            // If two company docs share a nameKey, keep the one with the smaller _id.
            let keep = match company_by_name_key.get(&canonical) {
                None => true,
                Some(existing) => d.id < *existing,
            };
            if keep {
                company_by_name_key.insert(canonical, d.id.clone());
            }
        }
    }

    let mut kb_to_db: HashMap<String, String> = HashMap::new();
    let mut db_to_kb: HashMap<String, String> = HashMap::new();
    for e in &kb {
        let canonical = normalizer.normalize(&e.full_name).canonical();
        if let Some(company_id) = company_by_name_key.get(&canonical) {
            kb_to_db.insert(e.id.clone(), company_id.clone());
            db_to_kb
                .entry(company_id.clone())
                .or_insert_with(|| e.id.clone());
        }
    }

    let mut db_branches: HashMap<String, Vec<BranchRef>> = HashMap::new();
    for d in &docs {
        if d.company_type == CompanyType::Branch && !d.branch_keys.is_empty() {
            let owner = match d.company_type {
                CompanyType::Company => Some(&d.id),
                CompanyType::Branch => d.parent_id.as_ref(),
            };
            let Some(owner) = owner else { continue };
            // Branch display name = doc.branchKeys[0]; search uses nameKeys.
            let name = &d.branch_keys[0];
            let n = normalizer.normalize(name);
            if !n.flags.empty {
                db_branches
                    .entry(owner.clone())
                    .or_default()
                    .push(BranchRef {
                        name: name.clone(),
                        normalized: n,
                        id: Some(d.id.clone()),
                        source: BranchSource::Db,
                    });
            }
        }
    }

    // DB owners in first-appearance order (matches JS Map iteration order).
    let mut db_owners: Vec<DbOwner> = Vec::new();
    let mut owner_by_id: HashMap<String, usize> = HashMap::new();
    for d in &docs {
        // TS: `const owner = d.type === "company" ? d._id : d.parentId; if (!owner) continue;`
        let owner_id = match d.company_type {
            CompanyType::Company => Some(&d.id),
            CompanyType::Branch => d.parent_id.as_ref(),
        };
        let Some(owner_id) = owner_id else { continue };

        let Some(&doc_idx) = doc_by_id.get(owner_id) else {
            continue;
        };
        let o_idx = *owner_by_id
            .entry(owner_id.clone())
            .or_insert(db_owners.len());

        if o_idx == db_owners.len() {
            db_owners.push(DbOwner {
                id: owner_id.clone(),
                doc_idx,
                kb_idx: None,
                strings: Vec::new(),
                branch_set: Vec::new(),
            });
        }

        for key in &d.name_keys {
            let n = normalizer.normalize(key);
            if n.flags.empty {
                continue;
            }
            let mut item = IndexedString {
                ss: SearchString {
                    channel: Channel::Name,
                    text: key.clone(),
                    normalized: n,
                },
                owner: Some(owner_id.clone()),
                branch_id: None,
                branch_name: None,
            };
            if d.company_type == CompanyType::Branch {
                item.branch_id = Some(d.id.clone());
                item.branch_name = d.branch_keys.first().cloned();
            }
            db_owners[o_idx].strings.push(item);
        }
    }

    // Resolve the joins (C3 / merge, spec 6.3) once.
    let mut kb_owner_idx: Vec<Option<usize>> = Vec::with_capacity(kb.len());
    let mut kb_db_id: Vec<Option<String>> = Vec::with_capacity(kb.len());
    for e in &kb {
        let db_id = kb_to_db.get(&e.id).cloned();
        kb_owner_idx.push(db_id.as_ref().and_then(|id| owner_by_id.get(id).copied()));
        kb_db_id.push(db_id);
    }
    for o in db_owners.iter_mut() {
        o.kb_idx = db_to_kb
            .get(&o.id)
            .and_then(|kb_id| kb_by_id.get(kb_id).copied());
    }

    // Precompute `branchSetFor` for every candidate key (spec 6.2 hot path).
    let mut seen: HashSet<String> = HashSet::new();
    let mut kb_branch_sets: Vec<Vec<BranchRef>> = Vec::with_capacity(kb.len());
    for (k, e) in kb.iter().enumerate() {
        let mut set = Vec::new();
        seen.clear();
        if let Some(company_id) = kb_to_db.get(&e.id) {
            if let Some(db) = db_branches.get(company_id) {
                push_branch_set(&mut set, &mut seen, db);
            }
        }
        push_branch_set(&mut set, &mut seen, &kb_branches[k]);
        kb_branch_sets.push(set);
    }
    for o in db_owners.iter_mut() {
        let mut set = Vec::new();
        seen.clear();
        if let Some(db) = db_branches.get(&o.id) {
            push_branch_set(&mut set, &mut seen, db);
        }
        if let Some(k) = o.kb_idx {
            push_branch_set(&mut set, &mut seen, &kb_branches[k]);
        }
        o.branch_set = set;
    }

    Structures {
        kb,
        docs,
        kb_by_id,
        kb_strings_by_entity,
        kb_branches,
        kb_branch_sets,
        kb_owner_idx,
        kb_db_id,
        doc_by_id,
        branches_by_parent,
        company_by_name_key,
        kb_to_db,
        db_to_kb,
        db_owners,
        owner_by_id,
        db_branches,
    }
}
