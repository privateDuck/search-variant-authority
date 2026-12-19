use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct Normalized {
    pub raw: String,
    pub canonical: String,
    pub tokens: Vec<String>,
    pub compact: String,
    pub folded_tokens: Vec<String>,
    pub folded_compact: String,
    pub legal_stripped: Vec<String>,
    pub flag_all_caps: bool,
    pub flag_initials_merged: bool,
    pub flag_dropped_non_latin: bool,
    pub flag_empty: bool,
    pub acronym_likelihood: f64,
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
    pub primary_acronym: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub parent_id: Option<String>,
    pub parent_relation: Option<ParentRelation>,
    #[serde(default)]
    pub known_brands: Vec<String>,
    #[serde(default)]
    pub branch_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanyDocs {
    pub _id: String,
    #[serde(rename = "companyName")]
    pub company_name: String,
    #[serde(rename = "type")]
    pub company_type: CompanyType,
    #[serde(rename = "parentId")]
    pub parent_id: Option<String>,
    #[serde(rename = "nameKeys", default)]
    pub name_keys: Vec<String>,
    #[serde(rename = "branchKeys", default)]
    pub branch_keys: Vec<String>,
    #[serde(default)]
    pub is_blacklisted: bool,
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
}