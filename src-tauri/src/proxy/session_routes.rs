//! Per-session routes: one CLI process uses one chosen provider card, whatever
//! the global selection is.
//!
//! Another local app (a terminal that starts agents) points a single process at
//! `http://127.0.0.1:<port>/session/<tool>/<provider id>`. The request is sent to
//! that card only, the way an aggregated ("Stack") model is: no global route, no
//! failover, no change to any client file. Keys stay in CC Switch.
//!
//! This runs on its own listener, so turning the main local proxy on or off never
//! cuts a session, and starting a session never turns the main proxy on. It exists
//! only while the user has the sharing setting on, listens on loopback only, and
//! every request must carry the token from `agent-session-token` (0600).
//!
//! Official subscription cards are refused, the same rule as for Stack members.

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

use super::server::{ProxyServer, ProxyState};
use super::{handlers, types::ProxyConfig};
use crate::app_config::AppType;
use crate::mode::stack::StackTarget;
use crate::provider::Provider;
use crate::store::AppState;

const TOKEN_FILE: &str = "agent-session-token";
/// Fixed, so a running session keeps working after CC Switch restarts.
const PORT: u16 = 15731;

/// Put on an admitted request; the handlers read it instead of the global route.
#[derive(Clone)]
pub(crate) struct SessionRoute(Arc<Provider>);

impl SessionRoute {
    /// The client was started with a model this card accepts, so the name is sent
    /// as it is. Only the card's own 1M marker is restored.
    pub(crate) fn target(&self, app: &AppType, model: &str) -> StackTarget {
        let upstream_model = match app {
            AppType::Claude => crate::mode::stack::claude_upstream_model(&self.0, model),
            _ => None,
        }
        .unwrap_or_else(|| model.to_string());
        StackTarget {
            provider: self.0.as_ref().clone(),
            upstream_model,
            original_model: model.to_string(),
        }
    }
}

#[derive(Clone)]
struct SessionState {
    proxy: ProxyState,
    token: Arc<str>,
}

pub(super) fn router(proxy: ProxyState, token: Arc<str>) -> Router {
    Router::new()
        .route("/session/claude/:provider/v1/messages", post(claude))
        .route(
            "/session/codex/:provider/v1/responses",
            post(codex).get(handlers::handle_responses_websocket),
        )
        .route(
            "/session/codex/:provider/v1/responses/compact",
            post(codex_compact),
        )
        .layer(DefaultBodyLimit::max(handlers::MAX_REQUEST_BODY_BYTES))
        .with_state(SessionState { proxy, token })
}

async fn claude(
    State(state): State<SessionState>,
    Path(provider): Path<String>,
    mut request: Request,
) -> Response {
    match admit(
        &state,
        &AppType::Claude,
        &provider,
        "/v1/messages",
        &mut request,
    ) {
        Ok(()) => handlers::handle_messages(State(state.proxy), request)
            .await
            .into_response(),
        Err(refused) => *refused,
    }
}

async fn codex(
    State(state): State<SessionState>,
    Path(provider): Path<String>,
    mut request: Request,
) -> Response {
    match admit(
        &state,
        &AppType::Codex,
        &provider,
        "/v1/responses",
        &mut request,
    ) {
        Ok(()) => handlers::handle_responses(State(state.proxy), request)
            .await
            .into_response(),
        Err(refused) => *refused,
    }
}

async fn codex_compact(
    State(state): State<SessionState>,
    Path(provider): Path<String>,
    mut request: Request,
) -> Response {
    let path = "/v1/responses/compact";
    match admit(&state, &AppType::Codex, &provider, path, &mut request) {
        Ok(()) => handlers::handle_responses_compact(State(state.proxy), request)
            .await
            .into_response(),
        Err(refused) => *refused,
    }
}

/// Check the token, find the card, and rewrite the path to the one the normal
/// handlers expect. Nothing falls back to another card.
fn admit(
    state: &SessionState,
    app: &AppType,
    provider_id: &str,
    path: &str,
    request: &mut Request,
) -> Result<(), Box<Response>> {
    if !has_token(request.headers(), &state.token) {
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "missing or wrong session token",
        ));
    }
    let provider = state
        .proxy
        .db
        .get_provider_by_id(provider_id, app)
        .map_err(|error| {
            log::warn!("[session-route] could not read provider: {error}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read the provider",
            )
        })?
        .ok_or_else(|| {
            refuse(
                StatusCode::NOT_FOUND,
                "this provider no longer exists in CC Switch",
            )
        })?;
    if !can_route(app, &provider) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "this provider cannot be used through a session route",
        ));
    }
    let target = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_string(),
    };
    *request.uri_mut() = target
        .parse::<Uri>()
        .map_err(|_| refuse(StatusCode::BAD_REQUEST, "invalid request query"))?;
    request
        .extensions_mut()
        .insert(SessionRoute(Arc::new(provider)));
    Ok(())
}

fn has_token(headers: &HeaderMap, token: &str) -> bool {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let key = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok());
    !token.is_empty()
        && [bearer, key]
            .into_iter()
            .flatten()
            .any(|given| bool::from(given.as_bytes().ct_eq(token.as_bytes())))
}

fn refuse(status: StatusCode, message: &str) -> Box<Response> {
    let body: Value = json!({
        "type": "error",
        "error": { "type": "cc_switch_session_route", "message": format!("CC Switch: {message}") }
    });
    Box::new((status, Json(body)).into_response())
}

/// Third-party cards only: an official subscription never goes through a proxy.
pub(crate) fn can_route(app: &AppType, provider: &Provider) -> bool {
    matches!(app, AppType::Claude | AppType::Codex)
        && crate::mode::controller::check_stack_member(app, provider).is_ok()
}

struct Running {
    server: ProxyServer,
    origin: String,
}

static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

pub(crate) fn token_path() -> PathBuf {
    crate::config::get_app_config_dir().join(TOKEN_FILE)
}

/// One private settings file per Claude card, for `claude --settings`.
pub(crate) fn settings_path(provider_id: &str) -> PathBuf {
    settings_dir().join(format!("claude-{provider_id}.json"))
}

fn settings_dir() -> PathBuf {
    crate::config::get_app_config_dir().join("agent-sessions")
}

/// Write the card's settings file. It holds the local address and the session
/// token, never the card's own key or address.
pub(crate) fn write_settings(
    path: &std::path::Path,
    provider: &Provider,
    origin: &str,
) -> Result<(), crate::error::AppError> {
    let token = load_or_create_token()?;
    let document = claude_settings(provider, origin, &token);
    let current = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if current.as_ref() == Some(&document) {
        return Ok(());
    }
    crate::config::write_json_file_private(path, &document)
}

/// Remove the files of cards that are gone, or all of them when sharing is off.
pub(crate) fn keep_settings_files(keep: &[PathBuf]) {
    let Ok(entries) = std::fs::read_dir(settings_dir()) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let ours = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("claude-") && name.ends_with(".json"));
        if ours && !keep.contains(&path) {
            if let Err(error) = std::fs::remove_file(&path) {
                log::warn!("[session-route] could not remove a settings file: {error}");
            }
        }
    }
}

/// These values sit on top of the user's `settings.json`, whose `env` is merged key
/// by key. A key a global switch may put there is therefore always written here,
/// empty when this card does not use it (Claude Code reads empty as unset).
fn claude_settings(provider: &Provider, origin: &str, token: &str) -> Value {
    let empty = serde_json::Map::new();
    let card = provider
        .settings_config
        .get("env")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let own = |key: &str| {
        card.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let default_model = own("ANTHROPIC_MODEL")
        .or_else(|| {
            crate::mode::stack::claude_models("", provider)
                .into_iter()
                .next()
                .map(|model| model.upstream)
        })
        .unwrap_or_default();
    let mut env = serde_json::Map::new();
    let mut set = |key: &str, value: String| env.insert(key.to_string(), Value::String(value));
    set(
        "ANTHROPIC_BASE_URL",
        format!("{origin}/session/claude/{}", provider.id),
    );
    set("ANTHROPIC_AUTH_TOKEN", token.to_string());
    set("ANTHROPIC_MODEL", default_model.clone());
    set(
        "ANTHROPIC_SMALL_FAST_MODEL",
        own("ANTHROPIC_SMALL_FAST_MODEL")
            .or_else(|| own("ANTHROPIC_DEFAULT_HAIKU_MODEL"))
            .unwrap_or_else(|| default_model.clone()),
    );
    for tier in ["HAIKU", "SONNET", "OPUS", "FABLE"] {
        let key = format!("ANTHROPIC_DEFAULT_{tier}_MODEL");
        let model = own(&key).unwrap_or_else(|| default_model.clone());
        set(&key, model);
        for suffix in ["NAME", "DESCRIPTION"] {
            let key = format!("{key}_{suffix}");
            let text = own(&key).unwrap_or_default();
            set(&key, text);
        }
    }
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_CUSTOM_HEADERS",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        set(key, String::new());
    }
    for key in [
        "CLAUDE_CODE_SUBAGENT_MODEL",
        "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
    ] {
        set(key, own(key).unwrap_or_default());
    }
    let picker = crate::live::project::claude::terminal_model_picker(&env, &provider.name);
    json!({ "env": env, "modelPicker": picker })
}

/// Where a session can reach the routes now; `None` while they are off.
pub(crate) fn origin() -> Option<String> {
    RUNNING
        .try_lock()
        .ok()?
        .as_ref()
        .map(|running| running.origin.clone())
}

/// Start or stop the listener to match the setting. A failure is logged: sharing
/// routes is a convenience and must not fail a settings save or the app's start.
pub(crate) async fn apply(state: &AppState, enabled: bool) {
    let mut running = RUNNING.lock().await;
    if !enabled {
        if let Some(running) = running.take() {
            if let Err(error) = running.server.stop().await {
                log::warn!("[session-route] could not stop: {error}");
            }
        }
        if let Err(error) = std::fs::remove_file(token_path()) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("[session-route] could not remove the token: {error}");
            }
        }
        return;
    }
    if running.is_some() {
        return;
    }
    let token = match load_or_create_token() {
        Ok(token) => token,
        Err(error) => {
            log::warn!("[session-route] could not prepare the token: {error}");
            return;
        }
    };
    let config = ProxyConfig {
        listen_address: "127.0.0.1".to_string(),
        listen_port: PORT,
        ..ProxyConfig::default()
    };
    let server = ProxyServer::new_session_only(config, state.db.clone(), token.into());
    match server.start().await {
        Ok(info) => {
            *running = Some(Running {
                server,
                origin: format!("http://127.0.0.1:{}", info.port),
            });
        }
        Err(error) => log::warn!("[session-route] could not listen on {PORT}: {error}"),
    }
}

/// The same token across restarts, so running sessions stay valid.
fn load_or_create_token() -> Result<String, crate::error::AppError> {
    let path = token_path();
    if let Ok(text) = std::fs::read_to_string(&path) {
        let token = text.trim();
        if token.len() >= 32 && token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(token.to_string());
        }
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    crate::config::write_text_file_private(&path, &token)?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn a_settings_file_covers_what_a_global_switch_writes_and_holds_no_key() {
        let card: Provider = serde_json::from_value(json!({
            "id": "p1", "name": "Relay", "settingsConfig": { "env": {
                "ANTHROPIC_BASE_URL": "https://relay.example.test",
                "ANTHROPIC_AUTH_TOKEN": "sk-secret-value",
                "ANTHROPIC_MODEL": "vendor/big",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL": "vendor/small"
            }}
        }))
        .unwrap();

        let settings = claude_settings(&card, "http://127.0.0.1:1", TOKEN);

        let env = &settings["env"];
        assert_eq!(
            env["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:1/session/claude/p1"
        );
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], TOKEN);
        assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "vendor/small");
        assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "vendor/big");
        assert_eq!(env["ANTHROPIC_API_KEY"], "");
        assert_eq!(env["CLAUDE_CODE_SUBAGENT_MODEL"], "");
        let text = settings.to_string();
        assert!(!text.contains("sk-secret-value") && !text.contains("relay.example.test"));
    }
    type Seen = Arc<std::sync::Mutex<Vec<(String, HeaderMap, Value)>>>;

    /// An upstream that records what reached it and answers like Anthropic.
    async fn upstream() -> (String, Seen) {
        let seen = Seen::default();
        let record = seen.clone();
        let app = Router::new().fallback(move |request: Request| {
            let record = record.clone();
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                record.lock().unwrap().push((
                    parts.uri.path().to_string(),
                    parts.headers,
                    serde_json::from_slice(&bytes).unwrap_or_default(),
                ));
                Json(json!({
                    "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
                    "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 1, "output_tokens": 1}
                }))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), seen)
    }

    fn claude_card(id: &str, base_url: &str, key: &str) -> Provider {
        Provider::with_id(
            id.to_string(),
            id.to_string(),
            json!({ "env": {
                "ANTHROPIC_BASE_URL": base_url,
                "ANTHROPIC_AUTH_TOKEN": key,
                "ANTHROPIC_MODEL": "vendor/model-a[1m]"
            }}),
            None,
        )
    }

    async fn serve(db: Arc<Database>) -> (ProxyServer, String) {
        let config = ProxyConfig {
            listen_port: 0,
            ..ProxyConfig::default()
        };
        let server = ProxyServer::new_session_only(config, db, TOKEN.into());
        let info = server.start().await.unwrap();
        (server, format!("http://127.0.0.1:{}", info.port))
    }

    async fn ask(origin: &str, provider: &str, token: &str, model: &str) -> reqwest::Response {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{origin}/session/claude/{provider}/v1/messages"))
            .bearer_auth(token)
            .json(&json!({
                "model": model, "max_tokens": 8,
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn each_session_reaches_its_own_card_and_not_the_current_one() {
        let _home = crate::test_support::TestHome::new();
        let (first, first_seen) = upstream().await;
        let (second, second_seen) = upstream().await;
        let db = Arc::new(Database::memory().unwrap());
        for card in [
            claude_card("a", &first, "key-a"),
            claude_card("b", &second, "key-b"),
        ] {
            db.save_provider(&AppType::Claude, &card).unwrap();
        }
        db.set_current_provider(&AppType::Claude, "a").unwrap();
        let (server, origin) = serve(db.clone()).await;

        let answer = ask(&origin, "b", TOKEN, "vendor/model-b").await;

        assert_eq!(answer.status(), 200);
        assert!(
            first_seen.lock().unwrap().is_empty(),
            "never the current card"
        );
        let seen = second_seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "/v1/messages");
        assert_eq!(seen[0].2["model"], "vendor/model-b");
        let headers = format!("{:?}", seen[0].1);
        assert!(headers.contains("key-b"), "the card's own key is sent");
        assert!(!headers.contains(TOKEN), "the session token stays local");
        assert_eq!(
            db.get_current_provider(&AppType::Claude)
                .unwrap()
                .as_deref(),
            Some("a"),
            "the global selection is untouched"
        );
        server.stop().await.unwrap();
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn a_refused_request_never_reaches_any_provider() {
        let _home = crate::test_support::TestHome::new();
        let (url, seen) = upstream().await;
        let db = Arc::new(Database::memory().unwrap());
        db.save_provider(&AppType::Claude, &claude_card("a", &url, "key-a"))
            .unwrap();
        let mut official = claude_card("official", &url, "key-o");
        official.category = Some("official".to_string());
        db.save_provider(&AppType::Claude, &official).unwrap();
        db.set_current_provider(&AppType::Claude, "a").unwrap();
        let (server, origin) = serve(db).await;

        assert_eq!(ask(&origin, "a", "wrong", "m").await.status(), 401);
        assert_eq!(ask(&origin, "gone", TOKEN, "m").await.status(), 404);
        assert_eq!(ask(&origin, "official", TOKEN, "m").await.status(), 403);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let no_model = client
            .post(format!("{origin}/session/claude/a/v1/messages"))
            .bearer_auth(TOKEN)
            .json(&json!({ "messages": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(no_model.status(), 400);
        let global = client
            .post(format!("{origin}/v1/messages"))
            .bearer_auth(TOKEN)
            .json(&json!({ "model": "m", "messages": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(global.status(), 404, "the global route is not served here");
        let page = client
            .post(format!("{origin}/session/claude/a/v1/messages"))
            .bearer_auth(TOKEN)
            .header("Origin", "https://example.test")
            .json(&json!({ "model": "m", "messages": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), 403, "web pages are rejected");

        assert!(seen.lock().unwrap().is_empty());
        server.stop().await.unwrap();
    }

    #[test]
    fn the_cards_own_one_million_marker_is_restored() {
        let route = SessionRoute(Arc::new(claude_card("a", "http://x.test", "k")));
        let target = route.target(&AppType::Claude, "vendor/model-a");
        assert_eq!(target.upstream_model, "vendor/model-a[1m]");
        let other = route.target(&AppType::Claude, "vendor/other");
        assert_eq!(other.upstream_model, "vendor/other");
    }
}
