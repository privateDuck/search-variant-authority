//! Port of normalize.ts (spec section 2).
//!
//! Design notes (why this is allocation-free in steady state):
//! * Every `replace(...)` chain in the TS version allocates one new string per
//!   step (~15 full-size copies per query). Here the whole pipeline 4..=9 is
//!   fused into ONE pass over the decomposed text, and every intermediate
//!   result lives in a reusable scratch buffer owned by `Normalizer`.
//! * Tokens are stored as `(start, end)` ranges into a single arena `String`.
//!   Since dropped characters are simply never copied, the ranges tile the
//!   arena, so `compact` / `folded_compact` are slices, not joins.
//! * `normalize_into(raw, &mut out)` reuses `out`'s capacity across calls:
//!   after warm-up, normalizing queries performs zero heap allocations.

use crate::config::{
    ACRONYM_CAPS_BONUS, ACRONYM_LIKELIHOOD_BASE, LEGAL_FORMS, MAX_QUERY_LEN,
};
use crate::types::{Flags, Normalized};
use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_normalization::UnicodeNormalization;

// ---------------------------------------------------------------------------
// Romanization fold (spec 2.3)
// ---------------------------------------------------------------------------

/// Single pass over the token's bytes; zero allocations (target `out` reused).
///
/// Semantics are *exactly* the TS chained-replace pipeline (verified against
/// the original with a 300k-case differential fuzz):
///  * the TS version protects "ch" as \\x01 and collapses runs BEFORE
///    restoring it, so a "ch" pair behaves as ONE unit for the dedup rule —
///    hence the `Unit::Ch` variant instead of comparing the last byte;
///  * in the TS chain, `ck -> k` runs AFTER `kh -> k`, so a "k" produced by
///    "ck" merges with a following 'h' and folds away ("ckh" -> "k").
pub fn fold_token_into(token: &str, out: &mut String) {
    #[derive(PartialEq, Clone, Copy)]
    enum Unit {
        Ch,
        One(u8),
    }

    #[inline]
    fn push_unit(out: &mut String, last: &mut Option<Unit>, u: Unit) {
        if *last == Some(u) {
            return; // == TS step 6: collapse repeated letters
        }
        *last = Some(u);
        match u {
            Unit::Ch => out.push_str("ch"),
            Unit::One(c) => out.push(c as char),
        }
    }

    out.clear();
    out.reserve(token.len());
    let b = token.as_bytes();
    let mut i = 0;
    let mut last: Option<Unit> = None;
    while i < b.len() {
        if i + 1 < b.len() {
            let pair = [b[i], b[i + 1]];
            let unit = match pair {
                [b'c', b'h'] => Some(Unit::Ch),
                [b'p', b'h'] => Some(Unit::One(b'f')),
                [b's', b'h'] => Some(Unit::One(b's')),
                [b't', b'h'] => Some(Unit::One(b't')),
                [b'd', b'h'] => Some(Unit::One(b'd')),
                [b'b', b'h'] => Some(Unit::One(b'b')),
                [b'k', b'h'] => Some(Unit::One(b'k')),
                [b'g', b'h'] => Some(Unit::One(b'g')),
                [b'c', b'k'] => Some(Unit::One(b'k')),
                [b'e', b'e'] => Some(Unit::One(b'i')),
                [b'o', b'o'] => Some(Unit::One(b'u')),
                _ => None,
            };
            if let Some(u) = unit {
                push_unit(out, &mut last, u);
                i += 2;
                if pair == *b"ck" && i < b.len() && b[i] == b'h' {
                    i += 1; // the chained TS rules fold this 'h' away
                }
                continue;
            }
        }
        let cur = b[i];
        let u = if cur == b'c' {
            let front = i + 1 < b.len() && matches!(b[i + 1], b'e' | b'i' | b'y');
            Unit::One(if front { b's' } else { b'k' })
        } else if cur == b'w' {
            Unit::One(b'v')
        } else {
            // tokens only ever contain [a-z0-9] here, so `cur as char` is safe
            Unit::One(cur)
        };
        push_unit(out, &mut last, u);
        i += 1;
    }
}

// ---------------------------------------------------------------------------
// Normalizer
// ---------------------------------------------------------------------------

/// Owns every scratch buffer. Create once, reuse per query.
#[derive(Default)]
pub struct Normalizer {
    work: String,        // step 2 output: NFKD minus combining marks
    fold_scratch: String,
}

impl Normalizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Convenience one-shot (allocates the output struct).
    pub fn normalize(&mut self, raw: &str) -> Normalized {
        let mut out = Normalized::default();
        self.normalize_into(raw, &mut out);
        out
    }

    /// The whole TS pipeline into a reusable `Normalized`.
    pub fn normalize_into(&mut self, raw: &str, out: &mut Normalized) {
        out.clear();
        out.raw.push_str(raw);

        // 1+2. Truncate, NFKD per scalar value, delete combining marks.
        //      (TS truncates by UTF-16 units; char-based truncation differs
        //      only for astral chars cut in half, which is irrelevant here.)
        //      Per-char NFKD is equivalent to whole-string NFKD because the
        //      only cross-char effect (canonical reordering of marks) applies
        //      exclusively to the marks we are about to delete.
        self.work.clear();
        for c in raw.chars().take(MAX_QUERY_LEN) {
            for d in c.nfkd() {
                if !matches!(
                    get_general_category(d),
                    GeneralCategory::NonspacingMark
                        | GeneralCategory::SpacingMark
                        | GeneralCategory::EnclosingMark
                ) {
                    self.work.push(d);
                }
            }
        }

        // 3. allCaps, recorded before lowercasing.
        let mut letters = 0usize;
        let mut lower_letters = 0usize;
        for c in self.work.chars() {
            match get_general_category(c) {
                GeneralCategory::LowercaseLetter => {
                    letters += 1;
                    lower_letters += 1;
                }
                GeneralCategory::UppercaseLetter
                | GeneralCategory::TitlecaseLetter
                | GeneralCategory::ModifierLetter
                | GeneralCategory::OtherLetter => letters += 1,
                _ => {}
            }
        }
        let all_caps = letters >= 2 && lower_letters == 0;

        // 4..=9 fused into one pass: lowercase, drop non a-z letters (they do
        // NOT act as separators), delete apostrophes, symbols -> words, any
        // other non-[a-z0-9] char is a separator, tokens straight into the
        // arena. Runs of separators collapse for free (cur_start is None).
        let mut dropped_non_latin = false;
        let mut cur_start: Option<usize> = None;
        {
            let Normalized { buf, ranges, .. } = out;
            macro_rules! flush {
                () => {
                    if let Some(s) = cur_start.take() {
                        if buf.len() > s {
                            ranges.push((s as u32, buf.len() as u32));
                        }
                    }
                };
            }
            macro_rules! word {
                ($w:expr) => {{
                    flush!();
                    let s = buf.len();
                    buf.push_str($w);
                    ranges.push((s as u32, buf.len() as u32));
                }};
            }
            for c in self.work.chars() {
                for lc in c.to_lowercase() {
                    match lc {
                        'a'..='z' | '0'..='9' => {
                            if cur_start.is_none() {
                                cur_start = Some(buf.len());
                            }
                            buf.push(lc);
                        }
                        'A'..='Z' => {
                            if cur_start.is_none() {
                                cur_start = Some(buf.len());
                            }
                            buf.push(lc.to_ascii_lowercase());
                        }
                        '\u{27}' | '\u{2019}' | '\u{60}' => {} // apostrophes: no space left
                        '&' => word!("and"),
                        '+' => word!("plus"),
                        '@' => word!("at"),
                        _ => {
                            if matches!(
                                get_general_category(lc),
                                GeneralCategory::UppercaseLetter
                                    | GeneralCategory::LowercaseLetter
                                    | GeneralCategory::TitlecaseLetter
                                    | GeneralCategory::ModifierLetter
                                    | GeneralCategory::OtherLetter
                            ) {
                                dropped_non_latin = true; // deleted, neighbours stay joined
                            } else {
                                flush!(); // separator
                            }
                        }
                    }
                }
            }
            flush!();
        }

        // 10. Merge initials: every run of 2+ single-char tokens becomes one
        //     token. In-place compaction of the range vector.
        let mut initials_merged = false;
        {
            let r = &mut out.ranges;
            let mut write = 0usize;
            let mut i = 0usize;
            while i < r.len() {
                if r[i].1 - r[i].0 == 1 {
                    let mut j = i;
                    while j < r.len() && r[j].1 - r[j].0 == 1 {
                        j += 1;
                    }
                    if j - i >= 2 {
                        initials_merged = true;
                        r[write] = (r[i].0, r[j - 1].1);
                    } else {
                        r[write] = r[i];
                    }
                    i = j;
                } else {
                    r[write] = r[i];
                    i += 1;
                }
                write += 1;
            }
            r.truncate(write);
        }

        // 11. Strip legal forms from the end (only while > 1 token remains).
        //     The popped ranges stay valid: the arena bytes are untouched.
        while out.ranges.len() > 1 {
            let (s, e) = *out.ranges.last().unwrap();
            if LEGAL_FORMS.contains(&&out.buf[s as usize..e as usize]) {
                out.legal.push((s, e));
                out.ranges.pop();
            } else {
                break;
            }
        }
        out.legal.reverse(); // order of appearance

        // 12. Drop a leading "the" (only if more than one token remains).
        if out.ranges.len() > 1 && out.token(0) == "the" {
            out.ranges.remove(0);
        }

        // 13. Fold every surviving token into the folded arena.
        {
            let Normalized { buf, ranges, folded_buf, folded_ranges, .. } = out;
            for &(s, e) in ranges.iter() {
                fold_token_into(&buf[s as usize..e as usize], &mut self.fold_scratch);
                let start = folded_buf.len() as u32;
                folded_buf.push_str(&self.fold_scratch);
                folded_ranges.push((start, folded_buf.len() as u32));
            }
        }

        out.flags = Flags {
            all_caps,
            initials_merged,
            dropped_non_latin,
            empty: out.ranges.is_empty(),
        };
        out.acronym_likelihood = if out.ranges.is_empty() {
            0.0
        } else {
            acronym_likelihood(out.ranges.len(), out.token(0), all_caps, initials_merged)
        };
    }

    /// Spec 6.2 `fromTokens`: rebuild from already-normalized tokens.
    pub fn from_tokens_into(&mut self, tokens: &[&str], out: &mut Normalized) {
        out.clear();
        for (i, t) in tokens.iter().enumerate() {
            if i > 0 {
                out.raw.push(' ');
            }
            out.raw.push_str(t);
        }
        for t in tokens {
            let s = out.buf.len() as u32;
            out.buf.push_str(t);
            out.ranges.push((s, out.buf.len() as u32));
        }
        {
            let Normalized { buf, ranges, folded_buf, folded_ranges, .. } = out;
            for &(s, e) in ranges.iter() {
                fold_token_into(&buf[s as usize..e as usize], &mut self.fold_scratch);
                let start = folded_buf.len() as u32;
                folded_buf.push_str(&self.fold_scratch);
                folded_ranges.push((start, folded_buf.len() as u32));
            }
        }
        out.flags.empty = tokens.is_empty();
    }

    /// Spec 6.2 `fromTokens` over token ranges of an existing arena.
    /// Used by the variant builder (spec 6.2): copies the tokens into `out`'s
    /// arena, folds them into the folded arena, zero allocations after warm-up.
    /// Note: `out.raw` is NOT set (variants carry no raw text).
    pub fn from_ranges_into(&mut self, src: &str, ranges: &[(u32, u32)], out: &mut Normalized) {
        out.clear();
        for &(s, e) in ranges {
            let start = out.buf.len() as u32;
            out.buf.push_str(&src[s as usize..e as usize]);
            out.ranges.push((start, out.buf.len() as u32));
        }
        for &(s, e) in ranges {
            fold_token_into(&src[s as usize..e as usize], &mut self.fold_scratch);
            let start = out.folded_buf.len() as u32;
            out.folded_buf.push_str(&self.fold_scratch);
            out.folded_ranges.push((start, out.folded_buf.len() as u32));
        }
        out.flags.empty = ranges.is_empty();
    }
}

/// Spec 2.4. Never rejects anything; it only weights.
fn acronym_likelihood(n_tokens: usize, token: &str, all_caps: bool, initials_merged: bool) -> f64 {
    if n_tokens != 1 {
        return 0.0;
    }
    let len = token.len();
    if len < 2 || len > 6 || !token.bytes().all(|b| b.is_ascii_lowercase()) {
        return 0.0;
    }
    let base = ACRONYM_LIKELIHOOD_BASE[&len];
    let bonus = if all_caps || initials_merged {
        ACRONYM_CAPS_BONUS
    } else {
        0.0
    };
    (base + bonus).min(1.0)
}
