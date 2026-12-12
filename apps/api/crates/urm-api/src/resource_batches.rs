//! Immutable selection and admission for the resource-operation runtime.

pub(crate) mod api;
pub(crate) mod model;
pub(crate) mod runtime;
mod store;

pub(crate) use api::{confirm, create, fetch, retry, stop};

pub(crate) fn router() -> axum::Router<crate::AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/sources/{name}/resources/batches", post(create))
        .route("/api/sources/{name}/resources/batches/{id}", get(fetch))
        .route("/api/sources/{name}/resources/batches/{id}/confirm", post(confirm))
        .route("/api/sources/{name}/resources/batches/{id}/stop", post(stop))
        .route("/api/sources/{name}/resources/batches/{id}/retry", post(retry))
}
