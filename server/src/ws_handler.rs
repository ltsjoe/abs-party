use std::sync::Arc;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::abs_client::{is_auth_refusal, is_client_error, AbsClient};
use crate::hub::{self, JoinError};
use crate::models::{is_abs_id, AbsMeResponse, ClientMessage, ItemInfo, ServerMessage};
use crate::room::Participant;
use crate::AppState;

pub async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();

    let participant_id = Uuid::new_v4();
    let mut current_room: Option<String> = None;

    // Forward outbound messages from channel → websocket
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let text = match serde_json::to_string(&msg) {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(raw)) = ws_rx.next().await {
        let text = match raw {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };

        let msg: ClientMessage = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(ServerMessage::Error {
                    message: format!("Invalid message: {e}"),
                });
                continue;
            }
        };

        match msg {
            ClientMessage::Join { room_id, abs_token } => {
                let me = match validate_token(&state.abs, &abs_token, state.config.bypass_auth).await {
                    Ok(m) => m,
                    Err(m) => { let _ = tx.send(m); continue; }
                };

                let rid = match room_id {
                    Some(r) => r,
                    None => {
                        let _ = tx.send(ServerMessage::Error { message: "room_id required for join".into() });
                        continue;
                    }
                };

                let participant = Participant { id: participant_id, name: me.username.clone(), abs_token, abs_username: me.username, tx: tx.clone(), away: false };

                leave_other_room(&state, &mut current_room, &rid, participant_id).await;
                match hub::join_room(&state.rooms, &rid, participant).await {
                    Ok(()) => current_room = Some(rid),
                    Err(JoinError::NotFound) => {
                        let _ = tx.send(ServerMessage::RoomNotFound { message: hub::ROOM_NOT_FOUND.into() });
                    }
                    Err(JoinError::Invalid(message)) => { let _ = tx.send(ServerMessage::Error { message }); }
                }
            }

            ClientMessage::CreateRoom { room_id, abs_token, item_id, episode_id, settings } => {
                // Every guest's browser puts these ids into its relay calls, so a
                // host can't hand them anything but plain ABS ids. `item_id` is a
                // Uuid by type; the episode id is checked here, then against ABS.
                if !episode_id.as_deref().is_none_or(is_abs_id) {
                    let _ = tx.send(ServerMessage::Error { message: "Invalid item or episode id".into() });
                    continue;
                }

                let me = match validate_token(&state.abs, &abs_token, state.config.bypass_auth).await {
                    Ok(m) => m,
                    Err(m) => { let _ = tx.send(m); continue; }
                };

                // Item details and the start position (host's progress) come from ABS, not the
                // client, so guests see what's really playing and never join at a stale 0:00.
                // For a podcast room that is the episode's title and progress.
                let (item, start_position) = match state.abs.item(&abs_token, item_id, episode_id.as_deref()).await {
                    Ok(Some((item, start))) => (ItemInfo { title: clip(item.title), author: clip(item.author), ..item }, start),
                    Ok(None) => {
                        let _ = tx.send(ServerMessage::Error { message: "That episode isn't in this podcast".into() });
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!("create_room: item {item_id} lookup failed: {e:#}");
                        // A 4xx is final (no such item, or no access to it). Anything
                        // else (ABS down, slow, its name not resolving) may pass, so the
                        // page hears `unavailable` and asks again, as for the sign-in
                        // check: the host's page rejoins through create_room.
                        let msg = if is_client_error(&e) {
                            ServerMessage::Error { message: "Could not load this item from ABS".into() }
                        } else {
                            ServerMessage::Unavailable { message: "Audiobookshelf could not be reached.".into() }
                        };
                        let _ = tx.send(msg);
                        continue;
                    }
                };
                let participant = Participant { id: participant_id, name: me.username.clone(), abs_token, abs_username: me.username, tx: tx.clone(), away: false };

                leave_other_room(&state, &mut current_room, &room_id, participant_id).await;
                match hub::create_room(&state.rooms, room_id.clone(), item, start_position, participant, settings).await {
                    Ok(true) => {
                        // New room created — send initial room_state
                        current_room = Some(room_id.clone());
                        if let Some(arc) = state.rooms.get(&room_id).map(|r| r.clone()) {
                            let room = arc.lock().await;
                            let _ = tx.send(room.state_message());
                        }
                    }
                    Ok(false) => {
                        // Joined existing room — join_room already sent room_state
                        current_room = Some(room_id);
                    }
                    Err(e) => {
                        let _ = tx.send(ServerMessage::Error { message: e });
                    }
                }
            }

            ClientMessage::PlayIntent { position } => {
                if let Some(ref rid) = current_room {
                    hub::handle_play_intent(&state.rooms, rid, participant_id, position).await;
                }
            }
            ClientMessage::Ready => {
                if let Some(ref rid) = current_room {
                    hub::handle_ready(&state.rooms, rid, participant_id).await;
                }
            }
            ClientMessage::Pause { position } => {
                if let Some(ref rid) = current_room {
                    hub::handle_pause(&state.rooms, rid, participant_id, position).await;
                }
            }
            ClientMessage::Seek { position } => {
                if let Some(ref rid) = current_room {
                    hub::handle_seek(&state.rooms, rid, participant_id, position).await;
                }
            }
            ClientMessage::Speed { rate } => {
                if let Some(ref rid) = current_room {
                    hub::handle_speed(&state.rooms, rid, participant_id, rate).await;
                }
            }
            ClientMessage::Leave => {
                if let Some(rid) = current_room.take() {
                    hub::leave_room(&state.rooms, &rid, participant_id, state.config.holds).await;
                }
            }
            ClientMessage::UpdateSettings { settings } => {
                if let Some(ref rid) = current_room {
                    hub::handle_update_settings(&state.rooms, rid, participant_id, settings).await;
                }
            }
            ClientMessage::Ping { sent_at } => {
                let _ = tx.send(ServerMessage::Pong { sent_at });
            }
        }
    }

    // Closed without a Leave (a phone switching apps, lost signal, a reload):
    // hold the seat so the same person can come back into it.
    if let Some(rid) = current_room {
        hub::disconnect(&state.rooms, &rid, participant_id, state.config.holds).await;
    }
}

/// One connection sits in one room. Joining a different room gives up the
/// seat in the one it was in.
async fn leave_other_room(state: &AppState, current_room: &mut Option<String>, next: &str, participant_id: Uuid) {
    if let Some(old) = current_room.take_if(|r| r.as_str() != next) {
        hub::leave_room(&state.rooms, &old, participant_id, state.config.holds).await;
    }
}

/// Title/author are display-only (Vue escapes them) but get broadcast to every guest;
/// ABS itself doesn't limit their length
const MAX_TEXT_CHARS: usize = 300;

fn clip(s: String) -> String {
    match s.char_indices().nth(MAX_TEXT_CHARS) {
        Some((end, _)) => s[..end].to_string(),
        None => s,
    }
}

/// Asks ABS who the token belongs to. On failure, returns the message to send:
/// `auth_failed` when ABS refused the token (the page then asks the person to sign
/// in again), `unavailable` when ABS could not be asked at all (the sign-in may be
/// fine, so the page keeps it and asks again). That used to be a plain `error`,
/// which the page treats as final: a one-minute DNS hiccup on the server then
/// left a phone that was rejoining after a drop on an error screen for good.
async fn validate_token(
    abs: &Arc<AbsClient>,
    token: &str,
    bypass: bool,
) -> Result<AbsMeResponse, ServerMessage> {
    if bypass {
        return Ok(AbsMeResponse { id: token.into(), username: token.into() });
    }
    abs.me(token).await.map_err(|e| {
        if is_auth_refusal(&e) {
            ServerMessage::AuthFailed {
                message: "Your sign-in has run out. Please sign in again.".into(),
            }
        } else {
            tracing::warn!("Checking a token with ABS failed: {e:#}");
            ServerMessage::Unavailable {
                message: "Audiobookshelf could not be reached.".into(),
            }
        }
    })
}

