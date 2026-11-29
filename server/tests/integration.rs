use abs_party::{build_app, config::Config};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;
use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};

fn test_config() -> Config {
    Config::for_test()
}

// --- HTTP endpoint tests ---

#[tokio::test]
async fn health_returns_ok() {
    let app = build_app(test_config());
    let resp = app
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn config_endpoint_returns_abs_base_url() {
    let mut cfg = test_config();
    cfg.abs_base_url = "https://my.abs.example".into();

    let app = build_app(cfg);
    let resp = app
        .oneshot(Request::builder().uri("/api/config").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);

    let body = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["abs_base_url"], "https://my.abs.example");
}

#[tokio::test]
async fn unknown_route_returns_404_or_fallback() {
    let app = build_app(test_config());
    let resp = app
        .oneshot(Request::builder().uri("/nonexistent-path").body(Body::empty()).unwrap())
        .await
        .unwrap();
    // Static file fallback returns 404 when static dir doesn't exist
    assert!(resp.status().is_client_error() || resp.status().is_success());
}

// --- WebSocket tests ---

const ITEM: &str = "09c4e9ef-c12a-432c-b92f-88cc47add86a";
const LIBRARY: &str = "7f6a2b1c-3d4e-4f50-8a9b-0c1d2e3f4a5b";
/// The fake ABS answers 403 for this one, like ABS does for a library the user can't access
const FORBIDDEN_ITEM: &str = "00000000-0000-4000-8000-000000000403";
/// ...and returns an absurdly long title for this one
const LONG_TITLE_ITEM: &str = "00000000-0000-4000-8000-000000000999";
/// A podcast with two episodes (ABS episode ids aren't always UUIDs)
const PODCAST_ITEM: &str = "0b1c2d3e-aaaa-4bbb-8ccc-1234567890ab";

/// Fake ABS for the WebSocket tests: `GET /api/items/:id?expanded=1` the way ABS shapes it
async fn spawn_fake_abs_items() -> String {
    use axum::{extract::Path, http::StatusCode, response::IntoResponse, routing::get, Json};
    use std::collections::HashMap;
    let app = axum::Router::new().route("/api/items/:id", get(|Path(id): Path<String>, axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| async move {
        if id == PODCAST_ITEM {
            // ABS answers `include=progress&episode=<id>` with that episode's progress
            let current = match q.get("episode").map(String::as_str) { Some("ep_seven") => 33.5, _ => 0.0 };
            return Json(serde_json::json!({
                "id": id, "libraryId": LIBRARY, "mediaType": "podcast",
                "media": {
                    "metadata": { "title": "Some Show", "author": "Some Host" },
                    "episodes": [
                        { "id": "ep_seven", "title": "Episode 7" },
                        { "id": "9a8b7c6d-1111-4222-8333-444455556666", "title": "Episode 8" }
                    ]
                },
                "userMediaProgress": { "currentTime": current, "isFinished": false }
            })).into_response();
        }
        let title = match id.as_str() {
            FORBIDDEN_ITEM => return StatusCode::FORBIDDEN.into_response(),
            LONG_TITLE_ITEM => "ä".repeat(5000),
            _ => "Test Book".into(),
        };
        let author = if id == LONG_TITLE_ITEM { "x".repeat(5000) } else { "Test Author".into() };
        Json(serde_json::json!({
            "id": id, "libraryId": LIBRARY, "mediaType": "book",
            "media": { "metadata": { "title": title, "authorName": author }, "chapters": [] },
            "userMediaProgress": { "currentTime": 512.25, "isFinished": false }
        })).into_response()
    }))
    // Token "tok-<name>" belongs to user <name>; anything else is rejected like ABS does
    .route("/api/me", get(|headers: axum::http::HeaderMap| async move {
        let token = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
        match token.strip_prefix("Bearer tok-") {
            Some(name) => Json(serde_json::json!({ "id": format!("id-{name}"), "username": name })).into_response(),
            None => StatusCode::UNAUTHORIZED.into_response(),
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn spawn_test_server() -> std::net::SocketAddr {
    spawn_server(true).await
}

/// With real token validation against the fake ABS `/api/me` (no BYPASS_AUTH)
async fn spawn_test_server_with_auth() -> std::net::SocketAddr {
    spawn_server(false).await
}

async fn spawn_server(bypass_auth: bool) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = test_config();
    cfg.abs_base_url = spawn_fake_abs_items().await;
    cfg.bypass_auth = bypass_auth;
    let app = build_app(cfg);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn websocket_ping_pong() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("WS connect failed");

    ws.send(Message::Text(r#"{"type":"ping","sent_at":99999}"#.into()))
        .await
        .unwrap();

    let msg = ws.next().await.unwrap().unwrap();
    let text = msg.into_text().unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["type"], "pong");
    assert_eq!(json["sent_at"], 99999);
}

#[tokio::test]
async fn websocket_invalid_message_returns_error() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();

    ws.send(Message::Text(r#"{"type":"not_a_real_type"}"#.into()))
        .await
        .unwrap();

    let msg = ws.next().await.unwrap().unwrap();
    let json: serde_json::Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
    assert_eq!(json["type"], "error");
}

#[tokio::test]
async fn websocket_create_and_join_room() {
    let addr = spawn_test_server().await;

    // Host creates a room
    let (mut host_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();

    host_ws
        .send(Message::Text(
            serde_json::json!({
                "type": "create_room",
                "room_id": "abcd1234",
                "abs_token": "alice",
                "item_id": ITEM
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    let state_msg = host_ws.next().await.unwrap().unwrap();
    let state: serde_json::Value = serde_json::from_str(&state_msg.into_text().unwrap()).unwrap();
    assert_eq!(state["type"], "room_state");
    let room_id = state["room_id"].as_str().unwrap().to_string();
    assert_eq!(room_id, "abcd1234");
    assert_eq!(state["item"]["title"], "Test Book");

    // Guest joins the room
    let (mut guest_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();

    guest_ws
        .send(Message::Text(
            serde_json::json!({
                "type": "join",
                "room_id": room_id,
                "abs_token": "bob"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

    // Guest receives room_state
    let guest_msg = guest_ws.next().await.unwrap().unwrap();
    let guest_state: serde_json::Value =
        serde_json::from_str(&guest_msg.into_text().unwrap()).unwrap();
    assert_eq!(guest_state["type"], "room_state");

    // Host receives participant_joined notification
    let host_notif = host_ws.next().await.unwrap().unwrap();
    let notif: serde_json::Value =
        serde_json::from_str(&host_notif.into_text().unwrap()).unwrap();
    assert_eq!(notif["type"], "participant_joined");
    assert_eq!(notif["name"], "bob");
}

#[tokio::test]
async fn websocket_play_intent_and_ready_triggers_play() {
    let addr = spawn_test_server().await;

    let (mut host_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();
    host_ws
        .send(Message::Text(
            serde_json::json!({"type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":ITEM})
            .to_string().into(),
        ))
        .await
        .unwrap();
    let state: serde_json::Value =
        serde_json::from_str(&host_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    let room_id = state["room_id"].as_str().unwrap().to_string();

    let (mut guest_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap();
    guest_ws
        .send(Message::Text(
            serde_json::json!({"type":"join","room_id":room_id,"abs_token":"bob"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let _ = guest_ws.next().await; // drain room_state
    let _ = host_ws.next().await; // drain participant_joined

    // Host sends play_intent
    host_ws
        .send(Message::Text(
            serde_json::json!({"type":"play_intent","position":75.5}).to_string().into(),
        ))
        .await
        .unwrap();

    // Both host and guest receive play_intent
    let host_intent: serde_json::Value =
        serde_json::from_str(&host_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(host_intent["type"], "play_intent");
    let guest_intent: serde_json::Value =
        serde_json::from_str(&guest_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(guest_intent["type"], "play_intent");
    assert!((guest_intent["position"].as_f64().unwrap() - 75.5).abs() < f64::EPSILON);

    // Both send ready
    host_ws
        .send(Message::Text(serde_json::json!({"type":"ready"}).to_string().into()))
        .await
        .unwrap();
    guest_ws
        .send(Message::Text(serde_json::json!({"type":"ready"}).to_string().into()))
        .await
        .unwrap();

    // Both should receive play
    let host_play: serde_json::Value =
        serde_json::from_str(&host_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(host_play["type"], "play");
    let guest_play: serde_json::Value =
        serde_json::from_str(&guest_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(guest_play["type"], "play");
    assert!((guest_play["position"].as_f64().unwrap() - 75.5).abs() < f64::EPSILON);
}

// --- Podcast episodes ---

#[tokio::test]
async fn websocket_episode_room_tells_guests_the_episode() {
    let addr = spawn_test_server().await;

    let (mut host_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    host_ws
        .send(Message::Text(
            serde_json::json!({
                "type": "create_room",
                "room_id": "pod12345",
                "abs_token": "alice",
                "item_id": PODCAST_ITEM,
                "episode_id": "ep_seven"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let state: serde_json::Value =
        serde_json::from_str(&host_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(state["type"], "room_state");
    assert_eq!(state["item"]["episode_id"], "ep_seven");
    // The episode's own title and progress, the podcast's author
    assert_eq!(state["item"]["title"], "Episode 7");
    assert_eq!(state["item"]["author"], "Some Host");
    assert_eq!(state["position"], 33.5);

    let (mut guest_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    guest_ws
        .send(Message::Text(
            serde_json::json!({ "type": "join", "room_id": "pod12345", "abs_token": "bob" }).to_string().into(),
        ))
        .await
        .unwrap();
    let guest_state: serde_json::Value =
        serde_json::from_str(&guest_ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(guest_state["item"]["id"], PODCAST_ITEM);
    assert_eq!(guest_state["item"]["episode_id"], "ep_seven");
}

#[tokio::test]
async fn websocket_create_room_refuses_ids_that_are_not_plain() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();

    for (item_id, episode_id) in [
        ("../users", None),
        (PODCAST_ITEM, Some("ep/../../users")),
        (PODCAST_ITEM, Some("%2e%2e")),
        (PODCAST_ITEM, Some("ep_made_up")), // plain, but not one of this podcast's episodes
    ] {
        ws.send(Message::Text(
            serde_json::json!({
                "type": "create_room",
                "room_id": "bad12345",
                "abs_token": "alice",
                "item_id": item_id,
                "episode_id": episode_id
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let reply: serde_json::Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(reply["type"], "error", "{item_id} / {episode_id:?} should be refused");
    }
}

async fn proxy_status(method: &str, uri: &str) -> StatusCode {
    build_app(test_config())
        .oneshot(Request::builder().method(method).uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn proxy_lets_episode_paths_through_to_the_token_check() {
    // No Bearer token: an allowed path stops at 401, a refused one at 403.
    assert_eq!(proxy_status("POST", "/api/abs-proxy/api/items/li_1/play/ep_1").await, StatusCode::UNAUTHORIZED);
    assert_eq!(proxy_status("GET", "/api/abs-proxy/api/libraries/lib_1/recent-episodes?limit=40&page=0").await, StatusCode::UNAUTHORIZED);
    assert_eq!(proxy_status("GET", "/api/abs-proxy/api/me/progress/li_1/ep_1").await, StatusCode::UNAUTHORIZED);
    assert_eq!(proxy_status("POST", "/api/abs-proxy/api/items/li_1/play/ep_1/x").await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn proxy_refuses_the_continue_listening_get_that_looks_like_episode_progress() {
    assert_eq!(
        proxy_status("GET", "/api/abs-proxy/api/me/progress/li_1/remove-from-continue-listening").await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn proxy_refuses_double_encoded_dots() {
    assert_eq!(
        proxy_status("GET", "/api/abs-proxy/api/items/x/%252e%252e/%252e%252e/users").await,
        StatusCode::FORBIDDEN
    );
}

/// A WS server that really checks tokens with an ABS at `abs_base_url`.
async fn spawn_checking_server(abs_base_url: String) -> std::net::SocketAddr {
    let mut cfg = test_config();
    cfg.bypass_auth = false;
    cfg.abs_base_url = abs_base_url;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_app(cfg);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

async fn join_reply(addr: std::net::SocketAddr, token: &str) -> serde_json::Value {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    ws.send(Message::Text(
        serde_json::json!({ "type": "join", "room_id": "abc12345", "abs_token": token }).to_string().into(),
    ))
    .await
    .unwrap();
    serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap()
}

#[tokio::test]
async fn websocket_tells_a_refused_token_apart_from_abs_being_down() {
    // A stand-in ABS that refuses every token, like one whose key has run out.
    let abs = axum::Router::new().route(
        "/api/me",
        axum::routing::get(|| async { StatusCode::UNAUTHORIZED }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let abs_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, abs).await.unwrap() });

    let refused = join_reply(spawn_checking_server(format!("http://{abs_addr}")).await, "old-key").await;
    assert_eq!(refused["type"], "auth_failed", "{refused}");

    // Nothing listens on port 9 here: ABS can't be reached, so the token may be
    // fine. Not an `error` (the page gives up on those): `unavailable`, which
    // the page answers by asking again.
    let down = join_reply(spawn_checking_server("http://127.0.0.1:9".into()).await, "old-key").await;
    assert_eq!(down["type"], "unavailable", "{down}");
    assert!(down["message"].as_str().unwrap().contains("could not be reached"), "{down}");
}

#[tokio::test]
async fn websocket_create_room_while_abs_is_down_is_unavailable_not_an_error() {
    // The host's page rejoins through create_room after a drop, so the item
    // lookup must not turn a passing outage into a final error screen either.
    let mut cfg = test_config(); // bypass_auth: only the item lookup talks to ABS
    cfg.abs_base_url = "http://127.0.0.1:9".into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_app(cfg);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut ws, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":ITEM
    })).await;
    let reply = recv_json(&mut ws).await;
    assert_eq!(reply["type"], "unavailable", "{reply}");
}

#[tokio::test(start_paused = true)]
async fn a_hung_abs_check_gives_up_instead_of_holding_the_join() {
    // A stand-in ABS that takes a minute to answer. Without a time limit the
    // join would wait that minute and then succeed (room_not_found here); with
    // it, the check gives up after ME_TIMEOUT. The paused clock jumps ahead
    // while nothing else is running, so this takes no real time.
    let abs = axum::Router::new().route(
        "/api/me",
        axum::routing::get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            axum::Json(serde_json::json!({ "id": "u1", "username": "alice" }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let abs_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, abs).await.unwrap() });

    let reply = join_reply(spawn_checking_server(format!("http://{abs_addr}")).await, "tok").await;
    assert_eq!(reply["type"], "unavailable", "{reply}");
}

// --- Phones that drop their connection (switching apps to text someone) ---
// With bypass_auth the token is the username, so "alice" twice is one person.

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_connect(addr: std::net::SocketAddr) -> Ws {
    tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap().0
}

async fn ws_send(ws: &mut Ws, msg: serde_json::Value) {
    ws.send(Message::Text(msg.to_string())).await.unwrap();
}

/// Next message, or panic after 2 s (a missing message should fail, not hang).
async fn ws_next(ws: &mut Ws) -> serde_json::Value {
    let msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
        .await
        .expect("timed out waiting for a message")
        .unwrap()
        .unwrap();
    serde_json::from_str(&msg.into_text().unwrap()).unwrap()
}

fn create_msg(token: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "create_room", "room_id": "phone123", "abs_token": token,
        "item_id": ITEM
    })
}

fn join_msg(token: &str) -> serde_json::Value {
    serde_json::json!({ "type": "join", "room_id": "phone123", "abs_token": token })
}

#[tokio::test]
async fn websocket_same_person_twice_newest_connection_wins() {
    let addr = spawn_test_server().await;
    let mut host = ws_connect(addr).await;
    ws_send(&mut host, create_msg("alice")).await;
    assert_eq!(ws_next(&mut host).await["type"], "room_state");

    let mut tab1 = ws_connect(addr).await;
    ws_send(&mut tab1, join_msg("bob")).await;
    assert_eq!(ws_next(&mut tab1).await["type"], "room_state");
    assert_eq!(ws_next(&mut host).await["type"], "participant_joined");

    // Bob opens the link again (a second tab, or the page reconnecting before
    // the server noticed the old connection was gone). This used to be "Username taken".
    let mut tab2 = ws_connect(addr).await;
    ws_send(&mut tab2, join_msg("bob")).await;
    let state = ws_next(&mut tab2).await;
    assert_eq!(state["type"], "room_state");
    let names: Vec<&str> = state["participants"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alice", "bob"]);
    assert_eq!(ws_next(&mut tab1).await["type"], "replaced");

    // The host sees nothing change; the next thing it gets is its own pong.
    ws_send(&mut host, serde_json::json!({"type": "ping", "sent_at": 1})).await;
    assert_eq!(ws_next(&mut host).await["type"], "pong");
}

#[tokio::test]
async fn websocket_room_survives_the_host_switching_apps() {
    let addr = spawn_test_server().await;
    let mut host = ws_connect(addr).await;
    ws_send(&mut host, create_msg("alice")).await;
    assert_eq!(ws_next(&mut host).await["type"], "room_state");

    // The host's phone drops the connection (Chrome went to the background).
    host.close(None).await.unwrap();
    drop(host);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // The guest opens the link meanwhile: the room is there, host shown as away.
    // This used to be "Room not found".
    let mut guest = ws_connect(addr).await;
    ws_send(&mut guest, join_msg("bob")).await;
    let state = ws_next(&mut guest).await;
    assert_eq!(state["type"], "room_state");
    let alice = &state["participants"][0];
    assert_eq!((alice["name"].as_str(), alice["is_host"].as_bool(), alice["away"].as_bool()), (Some("alice"), Some(true), Some(true)));

    // The host's page reconnects and sends create_room again, as Room.vue does.
    let mut host2 = ws_connect(addr).await;
    ws_send(&mut host2, create_msg("alice")).await;
    let back = ws_next(&mut host2).await;
    assert_eq!(back["type"], "room_state");
    assert_eq!(back["participants"].as_array().unwrap().len(), 2);
    assert_eq!(back["participants"][0]["is_host"], true);
    assert_eq!(back["participants"][0]["away"], false);
    let to_guest = ws_next(&mut guest).await;
    assert_eq!((to_guest["type"].as_str(), to_guest["name"].as_str()), (Some("participant_back"), Some("alice")));
}

#[tokio::test]
async fn websocket_leave_closes_an_empty_room_at_once() {
    let addr = spawn_test_server().await;
    let mut host = ws_connect(addr).await;
    ws_send(&mut host, create_msg("alice")).await;
    assert_eq!(ws_next(&mut host).await["type"], "room_state");

    ws_send(&mut host, serde_json::json!({"type": "leave"})).await;
    ws_send(&mut host, serde_json::json!({"type": "ping", "sent_at": 2})).await;
    assert_eq!(ws_next(&mut host).await["type"], "pong"); // leave was handled

    let mut guest = ws_connect(addr).await;
    ws_send(&mut guest, join_msg("bob")).await;
    let reply = ws_next(&mut guest).await;
    assert_eq!(reply["type"], "room_not_found");
}

async fn send_json(ws: &mut Ws, value: serde_json::Value) {
    ws.send(Message::Text(value.to_string().into())).await.unwrap();
}

async fn recv_json(ws: &mut Ws) -> serde_json::Value {
    serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap()
}

/// A room's item_id ends up in every guest's proxied ABS calls (with the guest's token),
/// so a crafted one must never make it into a room — e.g. via a `?host=true&itemId=…` link.
#[tokio::test]
async fn websocket_create_room_rejects_crafted_item_ids() {
    let addr = spawn_test_server().await;
    for bad in ["..%2Fbackups%2F09c4e9ef-c12a-432c-b92f-88cc47add86a%2Fapply", "../users", "item1"] {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        send_json(&mut ws, serde_json::json!({
            "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":bad
        })).await;
        assert_eq!(recv_json(&mut ws).await["type"], "error", "{bad}");
    }
    // ...and none of them created the room
    let (mut guest, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut guest, serde_json::json!({"type":"join","room_id":"abcd1234","abs_token":"bob"})).await;
    let msg = recv_json(&mut guest).await;
    assert_eq!(msg["type"], "room_not_found");
}

#[tokio::test]
async fn websocket_room_item_details_come_from_abs_not_the_client() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    // An old/forged client still sending its own details: ignored
    send_json(&mut ws, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":ITEM,
        "item_title":"Totally Different Book","item_author":"Someone","library_id":"00000000-0000-4000-8000-000000000000"
    })).await;
    let state = recv_json(&mut ws).await;
    assert_eq!(state["item"]["id"], ITEM);
    assert_eq!(state["item"]["title"], "Test Book");
    assert_eq!(state["item"]["author"], "Test Author");
    assert_eq!(state["item"]["library_id"], LIBRARY);
    // ...and so does the start position: the host's ABS progress
    assert_eq!(state["position"], 512.25);
}

/// Names shown in a room are the ABS usernames behind the tokens — never client-supplied
#[tokio::test]
async fn websocket_participant_names_come_from_abs() {
    let addr = spawn_test_server_with_auth().await;
    let (mut host, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    // Extra name fields a forged client might try: ignored
    send_json(&mut host, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"tok-alice","item_id":ITEM,
        "name":"Mallory","username":"Mallory","abs_username":"Mallory"
    })).await;
    let state = recv_json(&mut host).await;
    assert_eq!(state["participants"], serde_json::json!([{"name":"alice","is_host":true,"away":false}]));

    let (mut guest, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut guest, serde_json::json!({
        "type":"join","room_id":"abcd1234","abs_token":"tok-bob","name":"alice"
    })).await;
    let state = recv_json(&mut guest).await;
    assert_eq!(state["participants"], serde_json::json!([{"name":"alice","is_host":true,"away":false},{"name":"bob","is_host":false,"away":false}]));
    let joined = recv_json(&mut host).await;
    assert_eq!(joined, serde_json::json!({"type":"participant_joined","name":"bob"}));
}

#[tokio::test]
async fn websocket_rejects_token_abs_does_not_accept() {
    let addr = spawn_test_server_with_auth().await;
    for msg in [
        serde_json::json!({"type":"create_room","room_id":"abcd1234","abs_token":"forged","item_id":ITEM}),
        serde_json::json!({"type":"join","room_id":"abcd1234","abs_token":"forged"}),
    ] {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        send_json(&mut ws, msg).await;
        let reply = recv_json(&mut ws).await;
        assert_eq!(reply["type"], "auth_failed", "{reply}");
    }
}

#[tokio::test]
async fn websocket_create_room_fails_for_item_host_cannot_access() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut ws, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":FORBIDDEN_ITEM
    })).await;
    let msg = recv_json(&mut ws).await;
    assert_eq!(msg["type"], "error");
    assert_eq!(msg["message"], "Could not load this item from ABS");
}

#[tokio::test]
async fn websocket_clips_long_title_and_author() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut ws, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":LONG_TITLE_ITEM
    })).await;
    let state = recv_json(&mut ws).await;
    assert_eq!(state["item"]["title"].as_str().unwrap().chars().count(), 300);
    assert_eq!(state["item"]["author"].as_str().unwrap().chars().count(), 300);
}

#[tokio::test]
async fn websocket_drops_oversized_messages() {
    let addr = spawn_test_server().await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let huge = format!(r#"{{"type":"ping","sent_at":0,"pad":"{}"}}"#, "x".repeat(100 * 1024));
    let _ = ws.send(Message::Text(huge.into())).await;
    // The server closes the connection instead of answering
    match ws.next().await {
        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => {}
        Some(Ok(other)) => panic!("expected the connection to close, got {other:?}"),
    }
}

#[tokio::test]
async fn websocket_room_settings_lifecycle() {
    let addr = spawn_test_server().await;

    // Host creates a host-only room
    let (mut host_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut host_ws, serde_json::json!({
        "type":"create_room","room_id":"abcd1234","abs_token":"alice","item_id":ITEM,
        "settings":{"host_only_controls":true,"pause_on_join_leave":false}
    })).await;
    let state = recv_json(&mut host_ws).await;
    assert_eq!(state["settings"]["host_only_controls"], true);
    assert_eq!(state["settings"]["pause_on_join_leave"], false);

    // Guest joins and sees the settings
    let (mut guest_ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
    send_json(&mut guest_ws, serde_json::json!({"type":"join","room_id":"abcd1234","abs_token":"bob"})).await;
    let guest_state = recv_json(&mut guest_ws).await;
    assert_eq!(guest_state["settings"]["host_only_controls"], true);
    let _ = recv_json(&mut host_ws).await; // participant_joined

    // Guest seek is denied
    send_json(&mut guest_ws, serde_json::json!({"type":"seek","position":99.0})).await;
    let denied = recv_json(&mut guest_ws).await;
    assert_eq!(denied["type"], "control_denied");
    assert_eq!(denied["playing"], false);

    // Guest cannot change settings: next thing the guest sees is the host's change, not their own
    send_json(&mut guest_ws, serde_json::json!({"type":"update_settings","settings":{"host_only_controls":false,"pause_on_join_leave":true}})).await;
    send_json(&mut host_ws, serde_json::json!({"type":"update_settings","settings":{"host_only_controls":false,"pause_on_join_leave":false}})).await;
    for ws in [&mut host_ws, &mut guest_ws] {
        let changed = recv_json(ws).await;
        assert_eq!(changed["type"], "settings_changed");
        assert_eq!(changed["settings"]["host_only_controls"], false);
        assert_eq!(changed["settings"]["pause_on_join_leave"], false);
    }

    // Guest may now seek; host receives it
    send_json(&mut guest_ws, serde_json::json!({"type":"seek","position":42.0})).await;
    let seek = recv_json(&mut host_ws).await;
    assert_eq!(seek["type"], "seek");
    assert_eq!(seek["position"], 42.0);
}

// --- ABS proxy: covers ---

/// Fake ABS that serves a cover and echoes whether it received an Authorization header.
async fn spawn_fake_abs() -> String {
    use axum::{http::HeaderMap, response::IntoResponse, routing::get, Router};
    let app = Router::new()
        .route("/api/items/:id/cover", get(|headers: HeaderMap| async move {
            let auth = if headers.contains_key("authorization") { "auth" } else { "noauth" };
            ([("content-type", "image/jpeg")], format!("cover-bytes-{auth}")).into_response()
        }))
        .route("/api/items/:id", get(|| async { "item" }))
        .route("/api/libraries/:id/search", get(|headers: HeaderMap, uri: axum::http::Uri| async move {
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("none").to_string();
            format!("{} {}", uri, auth)
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn proxy_get(abs_url: &str, path: &str, token: Option<&str>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    proxy_request(abs_url, "GET", path, token).await
}

async fn proxy_request(abs_url: &str, method: &str, path: &str, token: Option<&str>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut cfg = test_config();
    cfg.abs_base_url = abs_url.into();
    let mut req = Request::builder().method(method).uri(format!("/api/abs-proxy/{path}"));
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = build_app(cfg).oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

#[tokio::test]
async fn proxy_serves_cover_without_token() {
    let abs = spawn_fake_abs().await;
    let (status, headers, body) = proxy_get(&abs, "api/items/09c4e9ef-c12a-432c-b92f-88cc47add86a/cover", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/jpeg");
    assert!(headers["cache-control"].to_str().unwrap().contains("max-age"));
    assert_eq!(body, b"cover-bytes-noauth");
}

#[tokio::test]
async fn proxy_never_forwards_token_for_covers() {
    let abs = spawn_fake_abs().await;
    let (status, _, body) = proxy_get(&abs, "api/items/abc/cover", Some("secret")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"cover-bytes-noauth");
}

#[tokio::test]
async fn proxy_still_requires_token_for_other_item_paths() {
    let abs = spawn_fake_abs().await;
    let (status, _, _) = proxy_get(&abs, "api/items/abc", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn proxy_forwards_path_query_and_token() {
    let abs = spawn_fake_abs().await;
    let (status, _, body) = proxy_get(&abs, "api/libraries/lib1/search?q=fox&limit=40", Some("tok")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8(body).unwrap(), "/api/libraries/lib1/search?q=fox&limit=40 Bearer tok");
}

#[tokio::test]
async fn proxy_blocks_paths_not_in_route_table() {
    let abs = spawn_fake_abs().await;
    for path in [
        "api/items/abc/file/1",          // raw audio download — was allowed by the old prefix match
        "api/items/abc/ebook",
        "api/libraries/a/b/c/items",     // was allowed by the old prefix/suffix match
        "api/items/abc/cover/extra",
        "api/users",
        "login",
    ] {
        let (status, _, _) = proxy_get(&abs, path, Some("tok")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
}

/// Fake ABS that accepts anything and counts what reaches it.
async fn spawn_counting_abs() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = axum::Router::new().fallback(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        async { "forwarded" }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), hits)
}

/// Sensitive endpoints taken from the ABS source (server/routers/ApiRouter.js, Auth.js,
/// Server.js, routers/PublicRouter.js). None may reach ABS, even with a valid token —
/// a guest's token is still a full ABS session, maybe an admin's.
#[tokio::test]
async fn proxy_never_forwards_admin_destructive_or_auth_endpoints() {
    let (abs, hits) = spawn_counting_abs().await;
    let id = "09c4e9ef-c12a-432c-b92f-88cc47add86a";
    let cases: &[(&str, String)] = &[
        // Login / session / account
        ("POST", "login".into()),
        ("POST", "logout".into()),
        ("POST", "auth/refresh".into()),
        ("GET", "auth/openid".into()),
        ("GET", "auth/openid/config".into()),
        ("POST", "init".into()),
        ("GET", "status".into()),
        ("PATCH", "api/me/password".into()),
        ("POST", "api/authorize".into()),
        ("GET", "api/api-keys".into()),
        ("POST", "api/api-keys".into()),
        ("DELETE", format!("api/api-keys/{id}")),
        ("GET", "api/me/sessions".into()),
        ("DELETE", format!("api/me/sessions/{id}")),
        // User administration
        ("GET", "api/users".into()),
        ("GET", "api/users/online".into()),
        ("POST", "api/users".into()),
        ("GET", format!("api/users/{id}")),
        ("PATCH", format!("api/users/{id}")),
        ("DELETE", format!("api/users/{id}")),
        ("PATCH", format!("api/users/{id}/openid-unlink")),
        // Server administration
        ("PATCH", "api/settings".into()),
        ("GET", "api/auth-settings".into()),
        ("PATCH", "api/auth-settings".into()),
        ("GET", "api/backups".into()),
        ("POST", "api/backups".into()),
        ("GET", format!("api/backups/{id}/apply")),   // a GET that restores a backup
        ("GET", format!("api/backups/{id}/download")),
        ("DELETE", format!("api/backups/{id}")),
        ("PATCH", "api/backups/path".into()),
        ("GET", "api/filesystem".into()),
        ("POST", "api/filesystem/pathexists".into()),
        ("GET", "api/logger-data".into()),
        ("GET", "api/sessions".into()),
        ("POST", "api/sessions/batch/delete".into()),
        ("DELETE", format!("api/sessions/{id}")),
        ("POST", "api/notifications".into()),
        ("GET", "api/notifications/test".into()),
        ("PATCH", "api/emails/settings".into()),
        ("POST", "api/custom-metadata-providers".into()),
        ("POST", "api/cache/purge".into()),
        ("POST", "api/watcher/update".into()),
        ("POST", "api/validate-cron".into()),
        ("GET", "api/stats/server".into()),
        // Libraries
        ("POST", "api/libraries".into()),
        ("PATCH", format!("api/libraries/{id}")),
        ("DELETE", format!("api/libraries/{id}")),
        ("DELETE", format!("api/libraries/{id}/issues")),
        ("POST", format!("api/libraries/{id}/scan")),
        ("POST", format!("api/libraries/{id}/remove-metadata")),
        ("GET", format!("api/libraries/{id}/matchall")),  // GET that rewrites metadata
        ("GET", format!("api/libraries/{id}/download")),
        ("POST", "api/libraries/order".into()),
        // Media items
        ("DELETE", format!("api/items/{id}")),
        ("PATCH", format!("api/items/{id}/media")),
        ("POST", format!("api/items/{id}/cover")),
        ("PATCH", format!("api/items/{id}/cover")),
        ("DELETE", format!("api/items/{id}/cover")),
        ("POST", format!("api/items/{id}/match")),
        ("PATCH", format!("api/items/{id}/tracks")),
        ("POST", format!("api/items/{id}/scan")),
        ("POST", format!("api/items/{id}/chapters")),
        ("GET", format!("api/items/{id}/download")),
        ("GET", format!("api/items/{id}/file/123")),
        ("DELETE", format!("api/items/{id}/file/123")),
        ("POST", "api/items/batch/delete".into()),
        ("POST", "api/items/batch/update".into()),
        ("POST", "api/items/batch/scan".into()),
        ("POST", "api/upload".into()),
        ("POST", format!("api/tools/item/{id}/encode-m4b")),
        ("POST", format!("api/tools/item/{id}/embed-metadata")),
        ("POST", "api/tools/batch/embed-metadata".into()),
        ("DELETE", format!("api/authors/{id}")),
        ("PATCH", format!("api/series/{id}")),
        ("DELETE", "api/tags/sometag".into()),
        ("DELETE", "api/genres/somegenre".into()),
        ("POST", format!("api/podcasts/{id}/download-episodes")),
        ("GET", format!("api/podcasts/{id}/clear-queue")),   // GET that mutates
        ("DELETE", format!("api/podcasts/{id}/episode/{id}")),
        // Sharing / feeds (make media public)
        ("POST", "api/share/mediaitem".into()),
        ("POST", format!("api/feeds/item/{id}/open")),
        ("PATCH", "public/share/slug/progress".into()),
        // The user's own data, beyond what the party needs
        ("PATCH", format!("api/me/progress/{id}")),
        ("DELETE", format!("api/me/progress/{id}")),
        ("PATCH", "api/me/progress/batch/update".into()),
        ("GET", format!("api/me/progress/{id}/remove-from-continue-listening")),  // GET that mutates
        ("PATCH", format!("api/me/item/{id}/bookmark")),
        ("DELETE", format!("api/me/item/{id}/bookmark/123")),
        ("POST", "api/session/local".into()),
        ("POST", "api/session/local-all".into()),
        ("DELETE", format!("api/collections/{id}")),
        ("DELETE", format!("api/playlists/{id}")),
    ];
    for (method, path) in cases {
        let (status, _, _) = proxy_request(&abs, method, path, Some("tok")).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path} -> {status}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "a blocked request reached ABS");

    // Control: the counting fake does see an allowed request
    let (status, _, _) = proxy_request(&abs, "GET", &format!("api/items/{id}"), Some("tok")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn proxy_blocks_traversal_and_odd_segments() {
    let abs = spawn_fake_abs().await;
    for path in [
        "api/items/../cover",            // :item_id would capture ".."
        "api/items/..",
        "api/items/%2e%2e/cover",
        "api/items/a%2Fb/cover",
        "api/items/./cover",
        "api/items//cover",
        "api/me/",
    ] {
        let (status, _, _) = proxy_get(&abs, path, Some("tok")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn proxy_rejects_wrong_method_on_listed_paths() {
    let abs = spawn_fake_abs().await;
    for (method, path) in [
        ("POST", "api/items/abc/cover"),
        ("DELETE", "api/items/abc"),
        ("PATCH", "api/me"),
        ("GET", "api/items/abc/play"),
        ("PUT", "api/session/s1/sync"),
    ] {
        let (status, _, _) = proxy_request(&abs, method, path, Some("tok")).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
    }
}
