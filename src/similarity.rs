use crate::config::{ACRONYM_PREFIX_SCORE, EDIT_PENALTY, FOLD_SCORE, MAX_EDITS, MIN_COMPACT_LEN_FOR_PARTIAL, MIN_COMPACT_LEN_TYPEAHEAD, MIN_PREFIX_LEN, MIN_PREFIX_LEN_TYPEAHEAD, PARTIAL_BASE, PARTIAL_COVER_WEIGHT, PARTIAL_START_BONUS, PREFIX_PENALTY_BASE, PREFIX_PENALTY_MAX, PREFIX_PENALTY_PER_CHAR};
use crate::search::Matchable;
use crate::types::Channel::Acr;
use crate::types::{Kind, Normalized, ScoreResult};
use strsim::osa_distance;


pub fn has_digit(token: &str) -> bool {
    token.bytes().any(|b| b.is_ascii_digit())
}

fn compact_eq(a: &Normalized, b: &Normalized) -> bool {
    a.tokens().flat_map(str::bytes).eq(b.tokens().flat_map(str::bytes))
}

/**
 * Allowed edits depend on the QUERY token length, folded (spec 5.1).
 * One edit in a 4-letter word makes a different word ("bank"/"band"/"bang");
 * longer words give enough evidence to forgive an edit. Digits are exact so
 * "colombo 03" never matches "colombo 02".
 */
pub fn allowed_edits_for(query_token: &str) -> usize {
    if has_digit(query_token) {
        return 0;
    }
    if query_token.len() <= 4 {
        return 0;
    }
    if query_token.len() <= 8 {
        return 1;
    }
    2
}

/**
 * Optimal string alignment distance: Levenshtein (insert, delete, substitute)
 * plus swapping two adjacent letters, each counting as 1. Transpositions are
 * the most common typo, which is why OSA is used instead of plain Levenshtein.
 */
pub fn osa(a: &str, b: &str) -> usize {
    osa_distance(a, b)
}


pub fn score_string(v: &Normalized, s: Matchable, whole_only: bool) -> Option<ScoreResult> {
    // 1. Acronym channel: exact only. A 3-4 letter string is one edit away from
    //    dozens of other acronyms, so no fuzziness here.
    if s.channel == Acr {
        if compact_eq(v, s.n) {
            return Some(ScoreResult { score: 1.0, kind: Kind::Exact, edits: 0 })
        }
        if v.typeahead {
            let vc_len = v.compact_len();
            let vc_starts_w = s.n.compact_starts_with_compact(v);
            if vc_len >= 2 && vc_starts_w {
                return Some(ScoreResult { score: ACRONYM_PREFIX_SCORE, kind: Kind::Partial, edits: 0 });
            }
        }
        return None;
    }

    // 2. Exact (ignores spaces and case). Also catches merged/split words on the full string.
    if compact_eq(v, s.n) {
        return Some(ScoreResult { score: 1.0, kind: Kind::Exact, edits: 0 });
    }

    // 3. Equal after romanization fold: 0.97, never 1.0 (the fold merges really
    //    different spellings like wine/vine).
    if v.folded_compact() == s.n.folded_compact() {
        return Some(ScoreResult { score: FOLD_SCORE, kind: Kind::Spelling, edits: 0 });
    }

    // 4. Token-run match.
    let min_compact = if v.typeahead { MIN_COMPACT_LEN_TYPEAHEAD } else { MIN_COMPACT_LEN_FOR_PARTIAL };
    if v.compact_len() < min_compact { return None; }
    let min_prefix = if v.typeahead { MIN_PREFIX_LEN_TYPEAHEAD } else { MIN_PREFIX_LEN };

    let n = v.folded_ranges.len();
    let m = s.n.folded_ranges.len();
    if n == 0 || n > m {
        return None;
    }
    if whole_only && n != m {
        return None;
    }

    let total: usize = s.n.folded_tokens().map(str::len).sum();
    let mut best: Option<ScoreResult> = None;

    // Every contiguous run of n tokens in S.
    for i in 0..=(m - n) {
        let mut prefix_penalty = 0.0;
        let mut edits = 0usize;
        let mut feasible = true;

        for j in 0..n {
            let a = v.folded_token(j);
            let b = s.n.folded_token(i + j);
            if a == b {
                continue;
            }
            if j == n - 1 && a.len() >= min_prefix && !has_digit(a) {
                let (ar, br) = (v.token(j), s.n.token(i + j));
                let missing = if b.starts_with(a) {
                    Some(b.len() - a.len())
                } else if br.starts_with(ar) {
                    Some(br.len() - ar.len()) // raw fallback, see below
                } else {
                    None
                };
                if let Some(missing) = missing {
                    prefix_penalty = (PREFIX_PENALTY_BASE + PREFIX_PENALTY_PER_CHAR * missing as f64)
                        .min(PREFIX_PENALTY_MAX);
                    continue;
                }
            }
            let allowed = allowed_edits_for(a);
            if has_digit(a) || has_digit(b) || a.len().abs_diff(b.len()) > allowed {
                feasible = false;
                break;
            }
            let dist = osa(a, b);
            if dist > allowed {
                feasible = false;
                break;
            }
            edits += dist;
        }

        if !feasible || edits > MAX_EDITS {
            continue;
        }

        let covered: usize = (0..n).map(|j| s.n.folded_token(i + j).len()).sum();
        let c = if total > 0 { covered as f64 / total as f64 } else { 0.0 };

        let score = PARTIAL_BASE + PARTIAL_COVER_WEIGHT * c
            + if i == 0 { PARTIAL_START_BONUS } else { 0.0 }
            - EDIT_PENALTY * edits as f64
            - prefix_penalty;

        let kind = if n == m { Kind::Spelling } else { Kind::Partial };

        if best.as_ref().is_none_or(|b| score > b.score) {
            best = Some(ScoreResult { score, kind, edits: edits as u32 });
        }
    }
    best
}



















