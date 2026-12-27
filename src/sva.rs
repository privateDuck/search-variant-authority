use crate::search::{SearchEngine, SearchOpts};
use crate::types::{CompanyDoc, KbEntity, Row};
use arc_swap::ArcSwap;
use futures::TryStreamExt;
use mongodb::bson::doc;
use mongodb::options::FindOptions;
use mongodb::{Client, Collection};
use serde_json::from_str;
use std::error::Error;
use std::fs;
use std::sync::Arc;
use tklog::{LEVEL, LOG, Format, MODE, info};

pub struct SearchVariantAuthority {
    engine: ArcSwap<SearchEngine>,
    kb_data: Vec<KbEntity>,
    uri: String,
    db: String,
    col: String,
    pub token: String,

    pub rebuild_lock: tokio::sync::Mutex<()>,
}

impl SearchVariantAuthority {
    pub async fn new(
        uri: &str,
        db: &str,
        col: &str,
        kb_path: &str,
        token: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let companies = retrieve_mongo_data(uri, db, col).await?;
        let kb_data = read_kb_file(kb_path)?;

        let engine = SearchEngine::new(kb_data.clone(), companies);

        Ok(Self {
            engine: ArcSwap::from(Arc::new(engine)),
            kb_data,
            rebuild_lock: tokio::sync::Mutex::new(()),
            uri: uri.to_string(),
            db: db.to_string(),
            col: col.to_string(),
            token: token.to_string(),
        })
    }

    pub async fn refresh(&self) -> mongodb::error::Result<()> {
        let _lock = self.rebuild_lock.lock().await;

        let companies =
            retrieve_mongo_data(self.uri.as_str(), self.db.as_str(), self.col.as_str()).await?;
        let new_engine = SearchEngine::new(self.kb_data.clone(), companies);
        self.engine.store(Arc::new(new_engine));

        Ok(())
    }

    pub fn search(&self, query: &str) -> Vec<Row> {
        let engine = self.engine.load();
        let res = engine.run_search(query);
        info!(format!("[Search] => Query \"{:?}\" returned {:?} results", query, res.len()));
        res
    }

    pub fn search_with(&self, query: &str, opts: SearchOpts) -> Vec<Row> {
        let mut res: Vec<Row> = Vec::new();
        self.engine.load().run_search_into(query, opts, &mut res);
        info!(format!("[Search] => Query \"{:?}\" returned {:?} results", query, res.len()));
        res
    }
}

pub fn read_kb_file(path: &str) -> Result<Vec<KbEntity>, Box<dyn Error>> {
    let content = fs::read_to_string(path)?;
    let kb: Vec<KbEntity> = from_str(&content)?;

    Ok(kb)
}

pub fn log_init() {
    LOG.set_console(false)
        .set_level(LEVEL::Info)
        .set_format(Format::LevelFlag | Format::Time | Format::ShortFileName)
        .set_cutmode_by_time("sva_logs.txt", MODE::DAY, 10, true)
        .set_formatter("{level}{time} {file}:{message}\n");
}

pub async fn retrieve_mongo_data(
    uri: &str,
    db_name: &str,
    col: &str,
) -> mongodb::error::Result<Vec<CompanyDoc>> {
    let client = Client::with_uri_str(&uri).await?;
    let db = client.database(db_name);
    let collection: Collection<CompanyDoc> = db.collection(col);

    let opts = FindOptions::builder()
        .projection(doc! {
            "companyName": 1, "type": 1, "parentId": 1,
            "nameKeys": 1, "branchKeys": 1, "blacklisted": 1,
        })
        .build();

    let companies: Vec<CompanyDoc> = collection
        .find(doc! {})
        .with_options(opts)
        .await?
        .try_collect()
        .await?;
    info!(format!(
        "[Update] Fetched {:?} companies from {:?} in {:?}",
        companies.len(),
        col,
        db_name)
    );

    Ok(companies)
}
