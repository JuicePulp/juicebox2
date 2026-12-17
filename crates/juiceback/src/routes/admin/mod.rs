//! Every handler except login/logout uses the `AdminUser` extractor.

use std::sync::Arc;

use axum::Router;
use tower_governor::{GovernorLayer, governor::GovernorConfigBuilder};

use crate::{state::AppState, utils::TrustedClientIpKeyExtractor};

pub mod announcement;
pub mod api_keys;
pub mod auth;
pub mod bans;
pub mod common;
pub mod feedback;
pub mod files;
pub mod host_nodes;
pub mod hosters;
pub mod reports;
pub mod stats;

pub use announcement::{
    AnnouncementRequest, AnnouncementResponse, get_announcement_handler, put_announcement_handler,
};
pub use api_keys::{
    AdminApiKeysResponse, CreateApiKeyRequest, CreateApiKeyResponse, create_api_key_handler,
    list_api_keys_handler, revoke_api_key_handler,
};
pub use auth::{
    CheckResponse, LoginRequest, LoginResponse, check_handler, login_handler, logout_handler,
};
pub use bans::{
    AdminBansResponse, BanExportEntry, BanExportResponse, BanImportEntry, BanImportRequest,
    BanImportResponse, BanIpRequest, ban_ip_handler, export_bans_handler, import_bans_handler,
    list_bans_handler, unban_ip_handler,
};
pub use common::{AdminUser, ListParams};
pub use feedback::{
    AdminFeedbackEntry, AdminFeedbackResponse, delete_feedback_handler, list_feedback_handler,
};
pub use files::{
    AdminFileEntry, AdminFilesResponse, cool_file_handler, delete_file_handler,
    freeze_file_handler, list_files_handler, unfreeze_file_handler, warm_file_handler,
};
pub use host_nodes::{
    AdminHostNodesResponse, HostNodeRequest, create_host_node_handler, delete_host_node_handler,
    list_host_nodes_handler, update_host_node_handler,
};
pub use hosters::{
    AdminHostersResponse, HosterBanRequest, ban_hoster_handler, list_hosters_handler,
    unban_hoster_handler,
};
pub use reports::{
    AdminReportEntry, AdminReportsResponse, delete_report_handler, list_reports_handler,
    preview_report_handler,
};
pub use stats::{AdminStatsOverview, stats_overview_handler};

pub fn admin_routes(trusted_proxy_cidrs: &[juiceutils::proxy::IpCidr]) -> Router<Arc<AppState>> {
    let conf = {
        let mut builder = GovernorConfigBuilder::default();
        builder.period(std::time::Duration::from_secs_f64(
            crate::constants::ADMIN_RATE_LIMIT_WINDOW_SECS as f64
                / crate::constants::ADMIN_RATE_LIMIT_BURST as f64,
        ));
        builder.burst_size(crate::constants::ADMIN_RATE_LIMIT_BURST);
        Arc::new(
            builder
                .key_extractor(TrustedClientIpKeyExtractor::new(
                    trusted_proxy_cidrs.to_vec(),
                ))
                .finish()
                .expect("admin rate-limiter config must build"),
        )
    };
    let login_limiter = Router::new()
        .route("/api/admin/login", axum::routing::post(login_handler))
        .layer(GovernorLayer::new(Arc::clone(&conf)));

    // The router may be built more than once (e.g. in tests); keep a single
    // sweeper for the shared limiter configuration.
    static SWEEPER_STARTED: std::sync::Once = std::sync::Once::new();
    let sweeper_conf = Arc::clone(&conf);
    SWEEPER_STARTED.call_once(|| {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(120));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                sweeper_conf.limiter().retain_recent();
            }
        });
    });

    Router::new()
        .merge(login_limiter)
        .route(
            "/api/admin/logout",
            axum::routing::get(logout_handler).post(logout_handler),
        )
        .route("/api/admin/check", axum::routing::get(check_handler))
        .route("/api/admin/files", axum::routing::get(list_files_handler))
        .route(
            "/api/admin/file/{id}",
            axum::routing::delete(delete_file_handler),
        )
        .route(
            "/api/admin/file/{id}/warm",
            axum::routing::post(warm_file_handler),
        )
        .route(
            "/api/admin/file/{id}/cool",
            axum::routing::post(cool_file_handler),
        )
        .route(
            "/api/admin/file/{id}/freeze",
            axum::routing::post(freeze_file_handler),
        )
        .route(
            "/api/admin/file/{id}/unfreeze",
            axum::routing::post(unfreeze_file_handler),
        )
        .route(
            "/api/admin/reports",
            axum::routing::get(list_reports_handler),
        )
        .route(
            "/api/admin/report/{id}",
            axum::routing::delete(delete_report_handler),
        )
        .route(
            "/api/admin/report/{id}/preview",
            axum::routing::get(preview_report_handler),
        )
        .route(
            "/api/admin/stats/overview",
            axum::routing::get(stats_overview_handler),
        )
        .route(
            "/api/admin/bans",
            axum::routing::get(list_bans_handler).post(ban_ip_handler),
        )
        .route(
            "/api/admin/bans/export",
            axum::routing::get(export_bans_handler),
        )
        .route(
            "/api/admin/bans/import",
            axum::routing::post(import_bans_handler),
        )
        .route(
            "/api/admin/ban/{ip}",
            axum::routing::delete(unban_ip_handler),
        )
        .route(
            "/api/admin/announcement",
            axum::routing::get(get_announcement_handler).put(put_announcement_handler),
        )
        .route(
            "/api/admin/feedbacks",
            axum::routing::get(list_feedback_handler),
        )
        .route(
            "/api/admin/feedbacks/{id}",
            axum::routing::delete(delete_feedback_handler),
        )
        .route(
            "/api/admin/hosters",
            axum::routing::get(list_hosters_handler),
        )
        .route(
            "/api/admin/hosters/{host}/ban",
            axum::routing::post(ban_hoster_handler).delete(unban_hoster_handler),
        )
        .route(
            "/api/admin/host-nodes",
            axum::routing::get(list_host_nodes_handler).post(create_host_node_handler),
        )
        .route(
            "/api/admin/host-nodes/{id}",
            axum::routing::put(update_host_node_handler).delete(delete_host_node_handler),
        )
        .route(
            "/api/admin/api-keys",
            axum::routing::get(list_api_keys_handler).post(create_api_key_handler),
        )
        .route(
            "/api/admin/api-keys/{id}",
            axum::routing::delete(revoke_api_key_handler),
        )
}
