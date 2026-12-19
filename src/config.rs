use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use regex::Regex;

pub const MAX_QUERY_LEN: usize = 100;

/** Entity-level acceptance threshold after all adjustments (spec 5.3). */
pub const THRESHOLD: f64 = 0.55;

/** Total edits allowed over all tokens in one match (spec 5.1). */
pub const MAX_EDITS: usize = 2;

/** Score cost per edit (spec 5.2). */
pub const EDIT_PENALTY: f64 = 0.08;

/** Partial (token-run) formula: 0.50 + 0.45*c + 0.05*start (spec 5.2). */
pub const PARTIAL_BASE: f64 = 0.5;
pub const PARTIAL_COVER_WEIGHT: f64 = 0.45;
pub const PARTIAL_START_BONUS: f64 = 0.05;

/** Queries whose compact form is shorter than this get exact matches only. */
pub const MIN_COMPACT_LEN_FOR_PARTIAL: usize = 3;

/** Score for strings equal only after romanization fold (spec 5.2 step 3). */
pub const FOLD_SCORE: f64 = 0.97;

/** Non-exact matches are discounted by (1 - 0.1 * L) for acronym-like queries (spec 5.3). */
pub const ACRONYM_DISCOUNT: f64 = 0.1;

/** Variant penalties (spec 6.2). */
pub const VARIANT_KNOWN_BASE: f64 = 0.02;
pub const VARIANT_KNOWN_PER_EDIT: f64 = 0.03;
pub const VARIANT_UNKNOWN: f64 = 0.1;

/** Max words dropped from either edge of the query (spec 6.2). */
pub const MAX_DROPPED_WORDS: usize = 2;

/** Acronym likelihood base table keyed by token length (spec 2.4). */
pub static ACRONYM_LIKELIHOOD_BASE: LazyLock<HashMap<usize, f64>> = LazyLock::new(|| {
    HashMap::from([(2, 0.5), (3, 0.8), (4, 0.8), (5, 0.5), (6, 0.3)])
});
pub const ACRONYM_CAPS_BONUS: f64 = 0.2;

pub static LEGAL_FORMS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from(["pvt",
        "private",
        "ltd",
        "limited",
        "plc",
        "public",
        "inc",
        "incorporated",
        "llc",
        "llp",
        "co",
        "company",
        "corp",
        "corporation",
        "guarantee"])
});

pub static IS_DIGIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d").unwrap()
});