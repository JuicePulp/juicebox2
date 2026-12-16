use std::sync::Arc;

use axum::routing;

use crate::{error::AppError, state::AppState};

/// TUS session URLs are bearer-capability-like, but every other file mutation
/// in juiceback checks ownership. Do the same here so a leaked/nano-guessable
/// session id cannot be used to hijack or cancel someone else's upload.
pub(crate) fn ensure_upload_owner(
    state: &Arc<AppState>,
    id: &str,
    user_id: &str,
) -> Result<(), AppError> {
    let upload = state.tus.get(id).ok_or(AppError::TusSessionNotFound)?;
    if upload.user_id != user_id {
        return Err(AppError::Forbidden("not your TUS upload session".into()));
    }
    Ok(())
}

pub mod completion;
pub mod create;
pub mod metadata;
pub mod parallel;
pub mod patch;
pub mod query;
pub mod state;
pub mod types;

#[cfg(test)]
mod tests;

pub use create::create_upload_handler;
pub use patch::patch_upload_handler;
pub use query::{
    delete_upload_handler, get_upload_handler, health_upload_handler, options_handler,
};

pub fn tus_create_routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route(
        "/api/tus",
        routing::post(create_upload_handler).options(options_handler),
    )
}

pub fn tus_data_routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route(
            "/api/tus/{id}",
            routing::get(get_upload_handler)
                .patch(patch_upload_handler)
                .delete(delete_upload_handler),
        )
        .route("/api/tus/{id}/health", routing::get(health_upload_handler))
}
