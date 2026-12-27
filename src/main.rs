use std::env;
use std::sync::Arc;
use axum::extract::{Query, Request, State};
use axum::{middleware, Json, Router};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use crate::search::SearchOpts;
use crate::sva::{log_init, SearchVariantAuthority};
use crate::types::Row;

pub mod types;
pub mod config;
pub mod similarity;
pub mod structures;
pub mod normalize;
pub mod search;
pub mod sva;

async fn require_auth(State(state): State<Arc<SearchVariantAuthority>>, req: Request, next: Next) -> Result<Response, StatusCode> {
    let auth_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());

    let Some(token) = auth_header.and_then(|v| v.strip_prefix("Bearer ")) else {
        return Err(StatusCode::UNAUTHORIZED);
    };

    if !is_valid_token(&state.token, token) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(next.run(req).await)
}

fn is_valid_token(provided: &str, expected: &str) -> bool {
    let a = provided.as_bytes();
    let b = expected.as_bytes();
    a.len() == b.len() && a.ct_eq(b).into()
}

#[derive(Deserialize)]
struct SearchParams {
    query: String,
    limit: Option<usize>
}
async fn search(State(state): State<Arc<SearchVariantAuthority>>, Query(params): Query<SearchParams>) -> Json<Vec<Row>> {
    let result = state.search(params.query.as_str());
    Json(result)
}

async fn suggest(State(state): State<Arc<SearchVariantAuthority>>, Query(p): Query<SearchParams>) -> Json<Vec<Row>> {
    if p.query.trim().chars().count() < 2 { return Json(vec![]); }
    let limit = p.limit.unwrap_or(25).clamp(1, 100);
    Json(state.search_with(&p.query, SearchOpts { typeahead: true, limit: Some(limit) }))
}

async fn update(State(state): State<Arc<SearchVariantAuthority>>) -> StatusCode {
    match state.refresh().await {
        Ok(_) => StatusCode::OK,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn health_check() -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {

    dotenvy::dotenv().ok();
    log_init();

    let port = env::var("PORT").unwrap_or_else(|_| "8080".to_string());

    // should panic without them
    let uri = env::var("MONGODB_URI").expect("MONGODB_URI missing");
    let db = env::var("DB_NAME").expect("DB Name missing");
    let collection = env::var("COLLECTION").expect("COLLECTION Name missing");
    let kb_path = env::var("KB_PATH").expect("KB Path missing");
    let token = env::var("SVA_SECRET").expect("SVA Secrets missing");

    let state = Arc::new(SearchVariantAuthority::new(uri.as_str(), db.as_str(), collection.as_str(), kb_path.as_str(), token.as_str()).await?);

    let app = Router::new()
        .route("/search", get(search))
        .route("/suggest", get(suggest))
        .route("/update", post(update))
        .route("/health", get(health_check))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(
        format!("127.0.0.1:{port}")
    ).await?;

    axum::serve(listener, app).await?;

    Ok(())
}
