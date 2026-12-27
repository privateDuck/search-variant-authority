use bson::oid::ObjectId;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Flags {
    pub all_caps: bool,
    pub initials_merged: bool,
    pub dropped_non_latin: bool,
    pub empty: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Normalized {
    pub raw: String,
    /// token arena; token i = &buf[ranges[i]]
    pub buf: String,
    pub ranges: Vec<(u32, u32)>,
    /// folded-token arena (built last, tiles exactly)
    pub folded_buf: String,
    pub folded_ranges: Vec<(u32, u32)>,
    /// legal_stripped, ranges into buf
    pub legal: Vec<(u32, u32)>,
    pub flags: Flags,
    pub acronym_likelihood: f64,
    /// The last token may be an unfinished word (typeahead).
    pub typeahead: bool,
}

impl Normalized {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&mut self) {
        self.raw.clear();
        self.buf.clear();
        self.ranges.clear();
        self.folded_buf.clear();
        self.folded_ranges.clear();
        self.legal.clear();
        self.flags = Flags::default();
        self.acronym_likelihood = 0.0;
        self.typeahead = false;
    }

    #[inline]
    pub fn n_tokens(&self) -> usize {
        self.ranges.len()
    }

    #[inline]
    pub fn token(&self, i: usize) -> &str {
        let (s, e) = self.ranges[i];
        &self.buf[s as usize..e as usize]
    }

    pub fn tokens(&self) -> impl Iterator<Item = &str> + '_ {
        self.ranges
            .iter()
            .map(move |&(s, e)| &self.buf[s as usize..e as usize])
    }

    /// tokens.join(" ")
    pub fn canonical(&self) -> String {
        let mut s = String::with_capacity(self.buf.len() + self.ranges.len());
        for (i, (s0, e0)) in self.ranges.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(&self.buf[*s0 as usize..*e0 as usize]);
        }
        s
    }

    /// tokens.join(""); allocates a small String because legal-form stripping
    /// and the leading-"the" drop leave orphan bytes in the arena.
    pub fn compact(&self) -> String {
        let mut s = String::with_capacity(self.buf.len());
        for &(s0, e0) in &self.ranges {
            s.push_str(&self.buf[s0 as usize..e0 as usize]);
        }
        s
    }

    pub fn compact_len(&self) -> usize {
        let mut len = 0;
        for &(s0, e0) in &self.ranges {
            len += e0 - s0;
        }
        len as usize
    }

    pub fn compact_starts_with(&self, prefix: &str) -> bool {
        let mut i = 0usize;

        for &(s, e) in &self.ranges {
            let s = s as usize;
            let e = e as usize;
            let len = (e - s).min(prefix.len() - i);

            if self.buf[s..s + len] != prefix[i..i + len] {
                return false;
            }

            i += len;
            if i == prefix.len() {
                return true;
            }
        }
        false
    }

    pub fn compact_starts_with_compact(&self, other: &Self) -> bool {
        if self.compact_len() < other.compact_len() {
            return false;
        }

        let mut i = 0usize;
        let mut j = 0usize;
        let mut a_pos = 0usize;
        let mut b_pos = 0usize;

        while j < other.ranges.len() {
            let (a_s, a_e) = self.ranges[i];
            let (b_s, b_e) = other.ranges[j];

            let a_start = a_s as usize + a_pos;
            let b_start = b_s as usize + b_pos;

            let a_remaining = (a_e - a_s) as usize - a_pos;
            let b_remaining = (b_e - b_s) as usize - b_pos;

            let len = a_remaining.min(b_remaining);

            if self.buf[a_start..a_start + len]
                != other.buf[b_start..b_start + len]
            {
                return false;
            }

            a_pos += len;
            b_pos += len;

            if a_pos == (a_e - a_s) as usize {
                i += 1;
                a_pos = 0;
            }

            if b_pos == (b_e - b_s) as usize {
                j += 1;
                b_pos = 0;
            }

            if i == self.ranges.len() && j < other.ranges.len() {
                return false;
            }
        }

        true
    }

    pub fn write_compact(&self, out: &mut String) {
        for &(s0, e0) in &self.ranges {
            out.push_str(&self.buf[s0 as usize..e0 as usize]);
        }
    }

    #[inline]
    pub fn folded_token(&self, i: usize) -> &str {
        let (s, e) = self.folded_ranges[i];
        &self.folded_buf[s as usize..e as usize]
    }

    pub fn folded_tokens(&self) -> impl Iterator<Item = &str> + '_ {
        self.folded_ranges
            .iter()
            .map(move |&(s, e)| &self.folded_buf[s as usize..e as usize])
    }

    /// folded_tokens.join("")
    #[inline]
    pub fn folded_compact(&self) -> &str {
        &self.folded_buf
    }

    pub fn legal_stripped(&self) -> impl Iterator<Item = &str> + '_ {
        self.legal
            .iter()
            .map(move |&(s, e)| &self.buf[s as usize..e as usize])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Exact,
    Spelling,
    Partial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParentRelation {
    Parent,
    Subsidiary,
    Branch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompanyType {
    Company,
    Branch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channel {
    #[serde(rename = "NAME")]
    Name,
    #[serde(rename = "ACR")]
    Acr,
    #[serde(rename = "ALIAS")]
    Alias,
    #[serde(rename = "BRAND")]
    Brand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BranchSource {
    Db,
    Kb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueryBranchStatus {
    Added,
    Known,
    Unrecognized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BranchStatus {
    Added,
    Known,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbEntity {
    pub id: String,
    pub full_name: String,
    pub normalized_name: String,
    #[serde(default)]
    pub primary_acronym: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub parent_relation: Option<ParentRelation>,
    #[serde(default)]
    pub known_brands: Vec<String>,
    #[serde(default)]
    pub branch_keys: Vec<String>,
}

/// ObjectId -> hex String
fn oid_to_string<'de, D>(d: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(ObjectId::deserialize(d)?.to_hex())
}

/// Option<ObjectId> -> Option<String> (handles null)
fn opt_oid_to_string<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<ObjectId>::deserialize(d)?.map(|o| o.to_hex()))
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompanyDoc {
    #[serde(rename = "_id", deserialize_with = "oid_to_string")]
    pub id: String,
    #[serde(rename = "companyName")]
    pub company_name: String,
    #[serde(rename = "type")]
    pub company_type: CompanyType,
    #[serde(rename = "parentId", default, deserialize_with = "opt_oid_to_string")]
    pub parent_id: Option<String>,
    #[serde(rename = "nameKeys", default)]
    pub name_keys: Vec<String>,
    #[serde(rename = "branchKeys", default)]
    pub branch_keys: Vec<String>,
    #[serde(default)]
    pub blacklisted: bool,
}

#[derive(Debug, Clone)]
pub struct SearchString {
    pub channel: Channel,
    pub text: String,
    pub normalized: Normalized,
}

#[derive(Debug, Clone)]
pub struct IndexedString {
    pub ss: SearchString,
    pub owner: Option<String>,
    pub branch_id: Option<String>,
    pub branch_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BranchRef {
    pub name: String,
    pub normalized: Normalized,
    pub id: Option<String>,
    pub source: BranchSource,
}

#[derive(Debug, Clone)]
pub struct BranchMatch {
    pub branch: BranchRef,
    pub edits: u32,
}

#[derive(Debug, Clone)]
pub struct Variant {
    pub normalized: Normalized,
    pub dropped_tokens: Option<Vec<String>>,
    pub dropped_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScoreResult {
    pub score: f64,
    pub kind: Kind,
    pub edits: u32,
}

#[derive(Debug, Clone)]
pub struct CandidateMatch {
    pub score: f64,
    pub final_score: f64,
    pub kind: Kind,
    pub edits: u32,
    pub channel: Channel,
    pub matched_text: String,
    pub variant: Option<Variant>,
    pub branch_match: Option<BranchMatch>,
    pub branch_id: Option<String>,
    pub branch_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowParent {
    pub kb_id: String,
    pub name: String,
    pub relation: Option<ParentRelation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchData {
    pub channel: Channel,
    pub kind: Kind,
    pub matched_text: String,
    pub edits: u32,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryBranchInfo {
    pub text: String,
    pub matched_name: Option<String>,
    pub status: QueryBranchStatus,
    pub edits: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchRow {
    pub name: String,
    pub status: BranchStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub rank: u32,
    pub score: f64,
    pub kb_id: Option<String>,
    pub db_id: Option<String>,
    pub display_name: String,
    pub in_db: bool,
    pub parent: Option<RowParent>,
    #[serde(rename = "match")]
    pub match_data: MatchData,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_branch: Option<QueryBranchInfo>,
    pub branches: Vec<BranchRow>,
    pub is_blacklisted: bool,
}
