pub mod abs_client;
pub mod config;
pub mod hub;
pub mod models;
pub mod proxy;
pub mod room;
pub mod saml;
pub mod ws_handler;

use std::sync::Arc;
use axum::{
    extract::{ws::WebSocketUpgrade, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use tower_http::{
    cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer},
    services::{ServeDir, ServeFile},
};

use abs_client::AbsClient;
use config::Config;
use hub::{new_room_map, RoomMap};
use saml::Saml;

#[derive(Clone)]
pub struct AppState {
    pub rooms: RoomMap,
    pub abs: Arc<AbsClient>,
    pub config: Config,
    /// Set when SAML sign-in is configured and its IdP metadata loaded.
    pub saml: Option<Arc<Saml>>,
}

fn build_cors(config: &Config) -> CorsLayer {
    match &config.cors_origin {
        Some(origin) => {
            let value = origin
                .parse::<axum::http::HeaderValue>()
                .expect("CORS_ORIGIN is not a valid header value");
            CorsLayer::new()
                .allow_origin(AllowOrigin::exact(value))
                .allow_headers(AllowHeaders::list([
                    header::AUTHORIZATION,
                    header::CONTENT_TYPE,
                ]))
                .allow_methods(AllowMethods::list([Method::GET, Method::POST]))
        }
        None => CorsLayer::new(),
    }
}

pub fn build_app(config: Config) -> Router {
    build_app_with_saml(config, None)
}

pub fn build_app_with_saml(config: Config, saml: Option<Arc<Saml>>) -> Router {
    build_app_with_rooms(config, saml, new_room_map())
}

/// The app on a room map the caller keeps too (`run` hands the same map to the
/// drift-correction ticker).
pub fn build_app_with_rooms(config: Config, saml: Option<Arc<Saml>>, rooms: RoomMap) -> Router {
    let state = AppState {
        rooms,
        abs: Arc::new(AbsClient::new(config.abs_base_url.clone())),
        config: config.clone(),
        saml,
    };

    let mut router = Router::new().route("/ws", get(ws_upgrade));
    if config.local_login {
        router = router
            .route("/api/abs/login", post(abs_login_proxy))
            .route("/api/abs/validate-key", post(abs_validate_key_proxy));
    }
    if state.saml.is_some() {
        router = router
            .route("/auth/saml/login", get(saml::login))
            .route("/auth/saml/acs", post(saml::acs))
            .route("/auth/saml/metadata", get(saml::metadata))
            .route("/api/auth/sso/redeem", post(saml::redeem))
            .route("/api/auth/sso/logout", post(saml::logout))
            .route("/api/auth/sso/renew", post(saml::renew));
    }

    router
        .nest("/api/abs-proxy", proxy::router())
        .route("/api/config", get(api_config))
        .route("/health", get(|| async { "ok" }))
        .fallback_service(
            ServeDir::new(&config.static_dir)
                .append_index_html_on_directories(true)
                .fallback(ServeFile::new(format!("{}/index.html", &config.static_dir))),
        )
        .layer(build_cors(&config))
        .with_state(state)
}

pub async fn run() {
    use tracing_subscriber::EnvFilter;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::from_default_env()
                .add_directive("abs_party=info".parse().unwrap()),
        )
        .init();

    let config = Config::from_env();
    let bind = config.bind.clone();
    let saml = match config.saml.clone() {
        Some(saml_config) => {
            let saml = Saml::load(saml_config)
                .await
                .unwrap_or_else(|e| panic!("SAML setup failed: {e:#}"));
            tracing::info!("SAML sign-in enabled");
            Some(Arc::new(saml))
        }
        None => None,
    };
    let holds = config.holds;
    let sync_every = config.sync_every;
    let rooms = new_room_map();
    tokio::spawn(hub::run_sync_ticker(rooms.clone(), sync_every));
    let app = build_app_with_rooms(config, saml, rooms);

    tracing::info!(
        "abs-party listening on {bind}; dropped seats kept {} s, empty rooms {} min, drift check every {} s (0 = off)",
        holds.seat.as_secs(),
        holds.room.as_secs() / 60,
        sync_every.as_secs()
    );
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .expect("bind failed");
    axum::serve(listener, app).await.unwrap();
}

// --- Handlers ---

async fn ws_upgrade(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    // Our largest message (create_room) is well under 2 KiB; axum's default allows 64 MiB
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| ws_handler::handle_socket(socket, state))
}

#[derive(serde::Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn abs_login_proxy(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Response {
    match state.abs.login(&body.username, &body.password).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct ValidateKeyBody {
    api_key: String,
}

async fn abs_validate_key_proxy(
    State(state): State<AppState>,
    Json(body): Json<ValidateKeyBody>,
) -> Response {
    match state.abs.me(&body.api_key).await {
        Ok(user) => Json(serde_json::json!({
            "token": body.api_key,
            "user": { "id": user.id, "username": user.username, "token": body.api_key }
        }))
        .into_response(),
        Err(e) => {
            tracing::warn!("API key validation failed: {e:#}");
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "error": format!("Validation failed: {e}") })),
            )
                .into_response()
        }
    }
}

async fn api_config(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "abs_base_url": state.config.abs_base_url,
        "local_login": state.config.local_login,
        "saml_login": state.saml.is_some(),
        "saml_login_label": state.config.saml.as_ref().map(|s| s.login_label.as_str()),
    }))
}
