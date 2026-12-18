use utoipa::OpenApi;

use crate::{
    db::{BanRecord, FeedbackRecord, HostApiKeyRecord, HostNodeRecord, HosterRecord, ReportRecord},
    quota::QuotaSnapshot,
    routes::{
        admin::{
            AdminApiKeysResponse, AdminBansResponse, AdminFeedbackEntry, AdminFeedbackResponse,
            AdminFileEntry, AdminFilesResponse, AdminHostNodesResponse, AdminHostersResponse,
            AdminReportEntry, AdminReportsResponse, AdminStatsOverview, AnnouncementRequest,
            AnnouncementResponse, BanExportEntry, BanExportResponse, BanImportEntry,
            BanImportRequest, BanImportResponse, BanIpRequest, CheckResponse, CreateApiKeyRequest,
            CreateApiKeyResponse, HostNodeRequest, HosterBanRequest, LoginRequest, LoginResponse,
        },
        api_keys::InternalApiKeysResponse,
        manage::{
            ClientFilesRequest, ClientFilesResponse, FileInfoResponse, OwnedFilesRequest,
            OwnedFilesResponse, RenewRequest, RenewResponse,
        },
        pairing::{
            GenerateCodeRequest, GenerateCodeResponse, PairingDevice, VerifyCodeRequest,
            VerifyCodeResponse,
        },
        presence::{DeviceListResponse, PresenceDevice},
        register::{RegisterRequest, RegisterResponse},
        stats::{HitBatchRequest, HitRequest, VisitRequest},
        upload::{ReserveResponse, ReserveUploadRequest, UploadResponse},
    },
};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Juicebox API",
        description = "Public HTTP API for Juicebox... a privacy-first file hosting service.\n\nUpload files via multipart form, TUS resumable uploads, or direct device-to-device uploads (use /upload/direct/reserve with device_id). Manage files by renewing IDs, deleting, or looking up owned files. Pair juicebox-plus devices for direct uploads.\n\nWhen a per-user storage quota is configured on the server, uploads are checked against it and rejected with HTTP 413 and error code `QUOTA_EXCEEDED` when the limit would be exceeded. GET /api/quota returns the current usage snapshot, and /api/config exposes `storage_quota_bytes` when the quota is enabled.\n\nEvery endpoint returns JSON unless you send an `Accept: text/html` header, in which case some return HTML.",
        version = "1.0.0",
        license(name = "GPL-3.0-only", identifier = "GPL-3.0-only"),
        contact(name = "Juicebox", url = "https://box.juicey.dev"),
    ),
    servers(
        (url = "https://box.juicey.dev", description = "Production"),
        (url = "/", description = "Relative to the server root"),
    ),
    paths(

        crate::routes::upload::multipart::upload_handler,
        crate::routes::upload::multipart::reserve_upload_handler,
        crate::routes::upload::direct::direct_upload_reserve_handler,
        crate::routes::upload::direct::direct_upload_complete_handler,
        crate::routes::upload::parallel::direct_parallel_reserve_handler,
        crate::routes::upload::parallel::direct_parallel_complete_handler,
        crate::routes::tus::create::create_upload_handler,
        crate::routes::tus::query::get_upload_handler,
        crate::routes::tus::patch::patch_upload_handler,
        crate::routes::tus::query::delete_upload_handler,
        crate::routes::tus::query::options_handler,

        crate::routes::manage::files::file_info_handler,
        crate::routes::manage::files::delete_file_handler,
        crate::routes::manage::files::delete_file_form_handler,
        crate::routes::manage::files::renew_file_id_handler,
        crate::routes::manage::owned::owned_files_handler,
        crate::routes::manage::owned::quota_handler,
        crate::routes::manage::owned::list_client_files_handler,
        crate::routes::manage::owned::put_client_files_handler,

        crate::routes::pairing::generate_code_handler,
        crate::routes::pairing::verify_code_handler,
        crate::routes::pairing::list_devices_handler,
        crate::routes::pairing::unpair_device_handler,

        crate::routes::presence::device_status_handler,
        crate::routes::presence::presence_sse_handler,
        crate::routes::presence::ping_device_handler,
        crate::routes::presence::list_connected_devices_handler,

        crate::routes::health::health_handler,
        crate::routes::health::config_handler,
        crate::routes::health::announcement_handler,
        crate::routes::health::host_nodes_handler,
        crate::routes::health::validate_host_handler,
        crate::routes::health::ban_status_handler,
        crate::routes::noscript::report_submit_handler,
        crate::routes::noscript::feedback_submit_handler,
        crate::routes::register::register_handler,

        crate::routes::upload::internal::file_status_handler,
        crate::routes::upload::internal::resolve_file_handler,
        crate::routes::health::ban_snapshot_handler,

        crate::routes::stats::hit_handler,
        crate::routes::stats::hit_batch_handler,
        crate::routes::stats::visit_handler,

        crate::routes::fetch::handlers::fetch_start_handler,
        crate::routes::fetch::handlers::fetch_status_handler,
        crate::routes::fetch::handlers::fetch_services_handler,

        crate::routes::admin::auth::login_handler,
        crate::routes::admin::auth::logout_handler,
        crate::routes::admin::auth::check_handler,
        crate::routes::admin::files::list_files_handler,
        crate::routes::admin::files::delete_file_handler,
        crate::routes::admin::files::warm_file_handler,
        crate::routes::admin::files::cool_file_handler,
        crate::routes::admin::files::freeze_file_handler,
        crate::routes::admin::files::unfreeze_file_handler,
        crate::routes::admin::stats::stats_overview_handler,
        crate::routes::admin::reports::list_reports_handler,
        crate::routes::admin::reports::delete_report_handler,
        crate::routes::admin::feedback::list_feedback_handler,
        crate::routes::admin::feedback::delete_feedback_handler,
        crate::routes::admin::bans::list_bans_handler,
        crate::routes::admin::bans::ban_ip_handler,
        crate::routes::admin::bans::unban_ip_handler,
        crate::routes::admin::bans::export_bans_handler,
        crate::routes::admin::bans::import_bans_handler,
        crate::routes::admin::announcement::get_announcement_handler,
        crate::routes::admin::announcement::put_announcement_handler,
        crate::routes::admin::hosters::list_hosters_handler,
        crate::routes::admin::hosters::ban_hoster_handler,
        crate::routes::admin::hosters::unban_hoster_handler,
        crate::routes::admin::host_nodes::list_host_nodes_handler,
        crate::routes::admin::host_nodes::create_host_node_handler,
        crate::routes::admin::host_nodes::update_host_node_handler,
        crate::routes::admin::host_nodes::delete_host_node_handler,
        crate::routes::admin::api_keys::list_api_keys_handler,
        crate::routes::admin::api_keys::create_api_key_handler,
        crate::routes::admin::api_keys::revoke_api_key_handler,
        crate::routes::api_keys::internal_api_keys_handler,
    ),
    components(schemas(

        UploadResponse,
        ReserveResponse,
        ReserveUploadRequest,
        crate::routes::upload::direct::DirectUploadReserveRequest,
        crate::routes::upload::direct::DirectUploadReserveResponse,
        crate::routes::upload::direct::DirectUploadCompleteRequest,
        crate::routes::upload::parallel::DirectParallelReserveRequest,
        crate::routes::upload::parallel::DirectParallelReserveResponse,
        crate::routes::upload::parallel::DirectParallelPart,
        crate::routes::upload::parallel::DirectParallelCompleteRequest,

        FileInfoResponse,
        RenewResponse,
        RenewRequest,
        OwnedFilesRequest,
        OwnedFilesResponse,
        QuotaSnapshot,
        ClientFilesRequest,
        ClientFilesResponse,

        GenerateCodeRequest,
        GenerateCodeResponse,
        VerifyCodeRequest,
        VerifyCodeResponse,
        PairingDevice,

        DeviceListResponse,
        PresenceDevice,

        AdminFilesResponse,
        AdminFileEntry,
        AdminStatsOverview,
        AdminReportsResponse,
        AdminReportEntry,
        AdminFeedbackResponse,
        AdminFeedbackEntry,
        AdminBansResponse,
        BanRecord,
        AdminHostersResponse,
        HosterRecord,
        AdminHostNodesResponse,
        HostNodeRequest,
        HostNodeRecord,
        AdminApiKeysResponse,
        CreateApiKeyRequest,
        CreateApiKeyResponse,
        HostApiKeyRecord,
        InternalApiKeysResponse,
        AnnouncementResponse,
        AnnouncementRequest,

        LoginRequest,
        LoginResponse,
        CheckResponse,

        BanIpRequest,
        BanExportEntry,
        BanExportResponse,
        BanImportEntry,
        BanImportRequest,
        BanImportResponse,
        HosterBanRequest,

        ReportRecord,
        FeedbackRecord,

        RegisterRequest,
        RegisterResponse,
        HitRequest,
        HitBatchRequest,
        VisitRequest,
        crate::routes::fetch::FetchStartRequest,
        crate::routes::fetch::FetchStartResponse,
        crate::routes::fetch::FetchStatusResponse,
        crate::routes::fetch::FetchServicesResponse,
        crate::routes::fetch::FetchFileResponse,
    )),
    tags(
        (name = "Uploads", description = "File upload endpoints"),
        (name = "Files", description = "File management endpoints"),
        (name = "Pairing", description = "Device pairing endpoints...generate codes, verify codes, list and unpair paired devices."),
        (name = "Devices", description = "Device presence and communication...WebSocket connection, SSE events, ping, and status checks."),
        (name = "Cobalt", description = "JuiceBox x Cobalt.Tools URL fetching endpoints. Disabled unless enabled in [cobalt]."),
        (name = "General", description = "General endpoints"),
        (name = "Internal", description = "Internal endpoints for juiceback-juicehost communication. Protected by shared API key."),
        (name = "Admin", description = "Admin panel endpoints. All admin endpoints require a valid JWT token in a cookie named `token`, obtained via POST /api/admin/login."),
    ),
    modifiers(&SecurityAddon),
)]
pub struct ApiDoc;

struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "cookie_auth",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
        components.add_security_scheme(
            "api_key",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
        components.add_security_scheme(
            "device_jwt",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
    }
}
