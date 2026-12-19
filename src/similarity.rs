use strsim::osa_distance;
use crate::config::{EDIT_PENALTY, FOLD_SCORE, IS_DIGIT_RE, MAX_EDITS, MIN_COMPACT_LEN_FOR_PARTIAL, PARTIAL_BASE, PARTIAL_COVER_WEIGHT, PARTIAL_START_BONUS};
use crate::types::{Channel, Kind, Normalized, ScoreResult};
use crate::types::Channel::Acr;


macro_rules! ternary {
    ($cond:expr, $if_true:expr, $if_false:expr) => {
        if $cond { $if_true } else { $if_false }
    };
}

pub struct MatchableString {
    pub channel: Channel,
    pub N: Normalized,
}

pub fn has_digit(token: &str) -> bool {
    IS_DIGIT_RE.is_match(token)
}

/**
 * Allowed edits depend on the QUERY token length, folded (spec 5.1).
 * One edit in a 4-letter word makes a different word ("bank"/"band"/"bang");
 * longer words give enough evidence to forgive an edit. Digits are exact so
 * "colombo 03" never matches "colombo 02".
 */
pub fn allowed_edits_for(query_token: &str) -> usize {
    if (has_digit(query_token)) {
        return 0;
    }
    if (query_token.len() <= 4) {
        return 0;
    }
    if (query_token.len() <= 8) {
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


pub fn score_string(v: Normalized, s: MatchableString, whole_only: bool) -> Option<ScoreResult> {
    // 1. Acronym channel: exact only. A 3-4 letter string is one edit away from
    //    dozens of other acronyms, so no fuzziness here.
    if s.channel == Acr {
        return if v.compact == s.N.compact { Some(ScoreResult { score: 1.0, kind: Kind::Exact, edits: 0 }) } else { None };
    }

    // 2. Exact (ignores spaces and case). Also catches merged/split words on the full string.
    if v.compact == s.N.compact {
        return Some(ScoreResult { score: 1.0, kind: Kind::Exact, edits: 0 });
    }

    // 3. Equal after romanization fold: 0.97, never 1.0 (the fold merges really
    //    different spellings like wine/vine).
    if v.folded_compact == s.N.folded_compact {
        return Some(ScoreResult { score: FOLD_SCORE, kind: Kind::Spelling, edits: 0 });
    }

    // 4. Token-run match.
    if v.compact.len() < MIN_COMPACT_LEN_FOR_PARTIAL as usize {
        return None;
    }

    let n = v.folded_tokens.len();
    let m = s.N.folded_tokens.len();
    if n == 0 || n > m {
        return None;
    }
    if whole_only && n != m {
        return None;
    }

    let total = s.N.folded_tokens.iter().map(String::len).sum::<usize>();
    let mut best : Option<ScoreResult> = None;

    // Every contiguous run of n tokens in S.
    if n <= m {
        for i in 0..=(m - n) {
            let mut edits = 0;
            let mut feasible = true;

            for j in 0..n {
                let a = &v.folded_tokens[j];
                let b = &s.N.folded_tokens[i + j];

                if a == b {
                    continue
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
                continue
            }
            // c: fraction of the candidate string the query covers. Covering everything
            // with i = 0 gives exactly 1.00 before edits.
            let mut covered = 0;
            for j in 0..n {
                covered += s.N.folded_tokens[i + j].len();
            }
            let c = ternary!(total > 0, covered / total, 0);

            let score =
                PARTIAL_BASE
                    + PARTIAL_COVER_WEIGHT * c as f64
                    + ternary!(i == 0, PARTIAL_START_BONUS,  0f64)
                    - EDIT_PENALTY * edits as f64;

            let kind : Kind = ternary!(n == m, Kind::Spelling, Kind::Partial);

            if best.as_ref().is_none_or(|inner| score > inner.score) {
                best = Some(ScoreResult { score, kind, edits: edits as u32 });
            }
        }
    }
    None
}



















