use std::{sync::Arc, time::Duration};

use mimalloc::MiMalloc;
use tokio::net::TcpSocket;
#[cfg(feature = "quic")]
use tokio::sync::Notify;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

use juiceback::{config::Config, state::AppState};

#[derive(Debug)]
struct SqlitePragmas;

impl r2d2::CustomizeConnection<rusqlite::Connection, rusqlite::Error> for SqlitePragmas {
    fn on_acquire(&self, conn: &mut rusqlite::Connection) -> Result<(), rusqlite::Error> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             -- 64 MiB page cache (default ~2 MiB spills the files table early).
             PRAGMA cache_size=-64000;
             -- Admin ORDER BY / COUNT sorts in memory instead of temp files.
             PRAGMA temp_store=MEMORY;
             -- 128 MiB read-only mmap window for metadata scans.
             PRAGMA mmap_size=134217728;
             -- Cap WAL growth; checkpoints still run automatically.
             PRAGMA journal_size_limit=67108864;",
        )
    }
}

async fn shutdown_signal() {
    juiceutils::shutdown_signal("juiceback").await;
}

/// Also serves the `hash-password` subcommand without booting.
fn main() {
    juiceutils::install_panic_handler("juiceback");
    juiceutils::config::load_dotenv();

    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "hash-password" {
        let password = if args.get(2).map(std::string::String::as_str) == Some("--stdin") {
            let mut input = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)
                .expect("Failed to read password from stdin");
            input.trim().to_string()
        } else {
            args.get(2).expect("usage: juiceback hash-password <password> OR echo 'password' | juiceback hash-password --stdin").clone()
        };
        let hash = juiceback::auth::hash_password(&password).expect("hashing failed");
        println!("{hash}");
        return;
    }

    let config = match Config::try_load() {
        Ok(config) => config,
        Err(error) => juiceutils::exit_on_config_error("juiceback", error),
    };
    let _sentry_guard = juiceutils::bootstrap::init_sentry(
        "SENTRY_DSN_JUICEBACK",
        &config.sentry_environment,
        sentry::release_name!(),
    );

    juiceutils::bootstrap::init_tracing(&config.log_level, true, true);

    tracing::info!("juiceback v{} starting", env!("CARGO_PKG_VERSION"));
    tracing::info!(
        "storage: juicehost={} public={}",
        config.juicehost_url,
        config.public_juicehost_url
    );
    if config.r2_enabled {
        tracing::info!("hot tier: R2 promotion enabled");
    }
    if config.cobalt_enabled {
        tracing::info!("cobalt: enabled ({})", config.cobalt_api_url);
    } else {
        tracing::debug!("cobalt: disabled");
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to create tokio runtime");

    runtime.block_on(async {
        let manager = r2d2_sqlite::SqliteConnectionManager::file(&config.database_path);
        let pool = r2d2::Pool::builder()
            .max_size(config.db_pool_size)
            .connection_timeout(Duration::from_secs(5))
            .connection_customizer(Box::new(SqlitePragmas))
            .build(manager)
            .expect("Failed to create database connection pool");

        {
            let conn = pool.get().expect("Failed to get connection for initialization");
            juiceback::db::init_db(&conn).expect("Failed to initialize database schema");
            juiceback::db::migrate_raw_ips_to_encrypted(
                &conn,
                &config.ip_encryption_key,
                &config.ip_pepper,
            ).expect("Failed to migrate raw IPs to encrypted form");
        }
        tracing::info!("database ready at {}", config.database_path);

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(juiceback::constants::HTTP_CONNECT_TIMEOUT_SECS))
            .pool_idle_timeout(Duration::from_secs(juiceback::constants::HTTP_IDLE_TIMEOUT_SECS))
            // Keep idle sockets for a full set of parallel TUS parts.
            .pool_max_idle_per_host(juiceback::constants::MAX_TUS_PARALLEL_PARTS)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("Failed to build reqwest client");

        let mut juicehost_headers = reqwest::header::HeaderMap::new();
        if !config.juicehost_api_key.is_empty() {
            juicehost_headers.insert(
                juiceproto::headers::HOST_API_KEY,
                config.juicehost_api_key.parse().expect("juicehost API key must be valid ASCII"),
            );
        }
        if !config.juiceback_origin.is_empty() {
            juicehost_headers.insert(
                juiceproto::headers::BACKEND_ORIGIN,
                config.juiceback_origin.parse().expect("juiceback origin must be valid ASCII"),
            );
        }

        // Startup tolerates an unreachable juicehost: retry with backoff, then serve degraded.
        let mut jh_config: Option<juiceback::storage_client::JuicehostConfig> = None;
        {
            let mut last_err = String::new();
            for attempt in 0..juiceback::constants::STARTUP_CONFIG_RETRIES {
                match juiceback::storage_client::fetch_juicehost_config(
                    &http,
                    &config.juicehost_url,
                    &juicehost_headers,
                ).await {
                    Ok(cfg) => {
                        if attempt == 0 {
                            tracing::debug!("juicehost config loaded");
                        } else {
                            tracing::info!("juicehost config loaded after {} attempts", attempt + 1);
                        }
                        jh_config = Some(cfg);
                        break;
                    }
                    Err(e) => {
                        let delay = juiceback::constants::STARTUP_BACKOFF_BASE_SECS.pow(attempt + 1);
                        tracing::warn!(
                            "juicehost config fetch attempt {}/{} failed: {} (retrying in {}s)",
                            attempt + 1,
                            juiceback::constants::STARTUP_CONFIG_RETRIES,
                            e,
                            delay,
                        );
                        last_err = e;
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                    }
                }
            }

            if jh_config.is_none() {
                tracing::error!(
                    "juicehost config fetch failed after {} attempts ({}). Starting in degraded mode.",
                    juiceback::constants::STARTUP_CONFIG_RETRIES,
                    last_err,
                );
            }
        }

        let state = AppState::new(pool, config.clone(), http.clone(), juicehost_headers.clone(), jh_config);
        if let Err(error) = state.refresh_trusted_host_nodes().await {
            tracing::warn!("failed to load trusted host nodes from database: {error}");
        }

        state.reload_banned_ips();

        let state_cleanup = Arc::clone(&state);
        tokio::spawn(async move {
            juiceback::jobs::cleanup::run_cleanup_loop(state_cleanup).await;
        });

        {
            let state_geo = Arc::clone(&state);
            tokio::spawn(async move {
                juiceback::jobs::geo::run_geo_loop(state_geo).await;
            });
        }

        if state.config.r2_enabled {
            let state_promo = Arc::clone(&state);
            tokio::spawn(async move {
                juiceback::jobs::promo::run_promo_loop(state_promo).await;
            });
        }

        if state.config.dte_enabled {
            let state_prune = Arc::clone(&state);
            tokio::spawn(async move {
                juiceback::jobs::cleanup::run_mint_limiter_prune_loop(state_prune).await;
            });
        }

        {
            let state_prune = Arc::clone(&state);
            tokio::spawn(async move {
                juiceback::jobs::cleanup::run_unlock_limiter_prune_loop(state_prune).await;
            });
        }

        let app = juiceback::routes::build_router(Arc::clone(&state));

        let host = &state.config.host;
        let port = state.config.port;
        let addr = format!("{host}:{port}");
        let socket = TcpSocket::new_v4().expect("could not create a TCP socket");
        socket
            .set_reuseaddr(true)
            .expect("could not set SO_REUSEADDR on the listener");
        // Match juicehost: TUS/PATCH frames are many small writes, so Nagle
        // would add latency to every chunk ack.
        socket
            .set_nodelay(true)
            .expect("could not set TCP_NODELAY on the listener");
        let bind_addr = addr
            .parse()
            .unwrap_or_else(|e| panic!("invalid bind address {addr}: {e}"));
        socket
            .bind(bind_addr)
            .unwrap_or_else(|e| panic!("cannot bind juiceback to {addr}: {e}"));
        let listener = socket
            .listen(1024)
            .unwrap_or_else(|e| panic!("cannot listen on {addr}: {e}"));

        #[cfg(feature = "quic")]
        {
            let shutdown = Arc::new(Notify::new());
            let quic_shutdown = Arc::clone(&shutdown);

            let quic_port = state.config.quic_port;
            let quic_listen: std::net::SocketAddr = format!("{host}:{quic_port}")
                .parse()
                .expect("Invalid QUIC address");

            // Advertise the QUIC listener to browsers on the TCP listener only;
            // without Alt-Svc there is no way to discover HTTP/3.
            let alt_svc: axum::http::HeaderValue = format!("h3=\":{quic_port}\"; ma=86400")
                .parse()
                .expect("valid Alt-Svc header value");
            let app = app.layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
                axum::http::header::HeaderName::from_static("alt-svc"),
                alt_svc,
            ));

            let quic_router = juiceback::routes::build_router(Arc::clone(&state));
            let quic_cert = state.config.quic_cert_path.clone();

            // Race HTTP and QUIC so a shutdown signal also stops the QUIC server.
            tokio::select! {
                () = async {
                    if let Err(error) = juiceutils::start_quic_server(quic_router, quic_listen, quic_shutdown, "juiceback", quic_cert).await {
                        tracing::error!("QUIC server failed: {error}");
                    }
                } => {}
                () = async {
                    tracing::info!("juiceback listening on http://{addr}");
                    axum::serve(
                        listener,
                        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                    )
                    .with_graceful_shutdown(shutdown_signal())
                    .await
                    .expect("juiceback HTTP server failed");
                } => {}
                () = shutdown_signal() => {
                    tracing::info!("juiceback shutting down...");
                    shutdown.notify_one();
                }
            }
        }

        #[cfg(not(feature = "quic"))]
        {
            tracing::info!("juiceback listening on http://{addr}");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await
            .expect("juiceback HTTP server failed");
        }
    });

    if let Some(client) = sentry::Hub::current().client() {
        client.close(Some(Duration::from_secs(2)));
    }
}
