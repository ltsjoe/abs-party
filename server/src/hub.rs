use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use dashmap::mapref::entry::Entry;
use dashmap::DashMap;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::config::Holds;
use crate::models::{ItemInfo, RoomSettings, ServerMessage};
use crate::room::{now_millis, Participant, ReadyCheck, Room};

// Rooms live in memory only. Phones drop their WebSocket whenever the browser
// goes to the background (switching to Messages to text the others), so a
// dropped connection does not mean the person left: their seat is held for
// `Holds::seat` and they get it back when the page reconnects. A room nobody
// is in is kept for `Holds::room`. Only Leave gives a seat up at once.

pub type RoomMap = Arc<DashMap<String, Arc<Mutex<Room>>>>;

pub const ROOM_NOT_FOUND: &str = "Room not found — the host hasn't opened the room yet";

const REPLACED: &str = "You opened this room on another page or device, so this page left it.";

pub fn new_room_map() -> RoomMap {
    Arc::new(DashMap::new())
}

fn validate_room_id(id: &str) -> Result<(), String> {
    if id.len() != 8 {
        return Err("Room ID must be exactly 8 characters".into());
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Room ID may only contain letters and digits".into());
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum JoinError {
    /// No open room with that id (never opened, or closed after standing empty).
    NotFound,
    /// The room id itself is malformed.
    Invalid(String),
}

/// Create a new room with the given ID, or join the existing room if the ID is already in use.
/// Returns Ok(true) if a new room was created, Ok(false) if joined an existing room.
/// `start_position` (the host's ABS progress) and `settings` only apply to a new room.
pub async fn create_room(
    rooms: &RoomMap,
    room_id: String,
    item: ItemInfo,
    start_position: f64,
    host: Participant,
    settings: RoomSettings,
) -> Result<bool, String> {
    validate_room_id(&room_id)?;
    loop {
        let arc = match rooms.entry(room_id.clone()) {
            Entry::Vacant(v) => {
                let mut room = Room::new(room_id, item, host, settings);
                if start_position.is_finite() && start_position > 0.0 {
                    room.position = start_position;
                }
                v.insert(Arc::new(Mutex::new(room)));
                return Ok(true);
            }
            Entry::Occupied(o) => o.get().clone(),
        };
        let mut room = arc.lock().await;
        if room.closed {
            // Closed between the lookup and the lock. It is out of the map
            // already; go round again and open a fresh room under this id.
            drop(room);
            rooms.remove_if(&room_id, |_, v| Arc::ptr_eq(v, &arc));
            continue;
        }
        seat(&mut room, host);
        return Ok(false);
    }
}

pub async fn join_room(
    rooms: &RoomMap,
    room_id: &str,
    participant: Participant,
) -> Result<(), JoinError> {
    validate_room_id(room_id).map_err(JoinError::Invalid)?;
    let arc = rooms.get(room_id).map(|r| r.clone()).ok_or(JoinError::NotFound)?;
    let mut room = arc.lock().await;
    if room.closed {
        return Err(JoinError::NotFound);
    }
    seat(&mut room, participant);
    Ok(())
}

/// Puts `p` in the room. A seat's name is the ABS username, which ABS vouched
/// for when this connection joined, so a seat with the same username is this
/// same person: they get it back. Anyone else is a newcomer.
fn seat(room: &mut Room, p: Participant) {
    match room.participants.iter().position(|s| s.abs_username == p.abs_username) {
        Some(idx) => retake_seat(room, idx, p),
        None => add_newcomer(room, p),
    }
}

/// The same person again: back from a dropped connection, or a newer page or
/// device. The new connection takes the seat (place in the list, host role)
/// and an older connection still on it is told it was replaced. Playback is
/// not paused for the others; the returning page catches up from room_state.
fn retake_seat(room: &mut Room, idx: usize, p: Participant) {
    let (old_id, was_away, name) = {
        let s = &room.participants[idx];
        (s.id, s.away, s.name.clone())
    };
    let new_id = p.id;
    if old_id != new_id && !was_away {
        let _ = room.participants[idx].tx.send(ServerMessage::Replaced { message: REPLACED.into() });
        forget_in_ready_check(room, old_id);
    }
    {
        let s = &mut room.participants[idx];
        s.id = new_id;
        s.tx = p.tx;
        s.abs_token = p.abs_token;
        s.away = false;
    }
    if room.host_id == old_id {
        room.host_id = new_id;
    }
    let host_back = give_owner_host_back(room, new_id, &p.abs_username);
    let state = room.state_message();
    room.send_to(new_id, state);
    if was_away {
        room.broadcast_except(new_id, &ServerMessage::ParticipantBack { name: name.clone() });
    }
    if host_back {
        room.broadcast_except(new_id, &ServerMessage::HostChanged { name });
    }
}

fn add_newcomer(room: &mut Room, p: Participant) {
    let name = p.name.clone();
    let id = p.id;
    let username = p.abs_username.clone();
    let pause_for_join = room.settings.pause_on_join_leave;

    // Sync-pause: if playing, turn the join into a ready-check that includes the newcomer,
    // so everyone pauses until they've loaded and buffered, then resumes together.
    // Away seats aren't waited on: they can't buffer. With pause_on_join_leave off the
    // room keeps going and the newcomer catches up alone (room_state, then the drift
    // check's Sync rounds).
    let join_check_position = if pause_for_join && room.playing {
        let pos = room.estimated_position();
        room.pause_now();
        let mut expected: HashSet<Uuid> = room.participants.iter().filter(|s| !s.away).map(|s| s.id).collect();
        expected.insert(id);
        room.ready_check = Some(ReadyCheck { position: pos, expected, ready: HashSet::new() });
        Some(pos)
    } else {
        None
    };

    // Someone walking into a room that stood empty runs it until its owner is back.
    let first_in = room.is_empty();
    // Push the newcomer first so room_state includes them in the participant list
    room.participants.push(p);
    if first_in {
        room.host_id = id;
    }
    let host_back = give_owner_host_back(room, id, &username);

    let state = room.state_message();
    room.send_to(id, state);
    // Joined before HostChanged, so the others' lists have the name to mark.
    room.broadcast_except(id, &ServerMessage::ParticipantJoined { name: name.clone() });
    if host_back {
        room.broadcast_except(id, &ServerMessage::HostChanged { name: name.clone() });
    }

    if let Some(position) = join_check_position {
        room.broadcast(&ServerMessage::PlayIntent { position, sender_name: name, joined: true });
    } else if pause_for_join {
        // A play is already waiting on everyone to buffer: make it wait for the newcomer too
        if let Some(check) = room.ready_check.as_mut() {
            check.expected.insert(id);
            let position = check.position;
            room.send_to(id, ServerMessage::PlayIntent { position, sender_name: String::new(), joined: false });
        }
    }
}

/// Whoever opened the room is its host again when they come back after the
/// role passed to someone else. True when the host changed (the caller
/// tells the others, after they know this person is in the room).
fn give_owner_host_back(room: &mut Room, id: Uuid, username: &str) -> bool {
    if username == room.owner && room.host_id != id {
        room.host_id = id;
        true
    } else {
        false
    }
}

/// Takes `id` off a pending play's wait list. If everyone still on it is
/// ready, the play starts; if nobody is left on it, it is dropped.
fn forget_in_ready_check(room: &mut Room, id: Uuid) {
    let Some(check) = room.ready_check.as_mut() else { return };
    check.expected.remove(&id);
    check.ready.remove(&id);
    if check.expected.is_empty() {
        room.ready_check = None;
    } else if check.expected.is_subset(&check.ready) {
        start_play(room);
    }
}

fn start_play(room: &mut Room) {
    let Some(check) = room.ready_check.take() else { return };
    room.playing = true;
    room.position = check.position;
    room.play_started_at = Some(Instant::now());
    room.broadcast(&ServerMessage::Play {
        position: check.position,
        host_time: now_millis(),
        sender_name: String::new(),
    });
}

pub async fn handle_play_intent(rooms: &RoomMap, room_id: &str, sender_id: Uuid, position: f64) {
    if !position.is_finite() || position < 0.0 { return; }
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) { return; }
        if !room.may_control(sender_id) {
            room.deny_control(sender_id);
            return;
        }
        let sender_name = room.participants.iter()
            .find(|p| p.id == sender_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        room.pause_now();
        room.position = position;
        // Wait only for people who are here: an away seat can't buffer.
        let expected: HashSet<Uuid> = room.participants.iter().filter(|p| !p.away).map(|p| p.id).collect();
        room.ready_check = Some(ReadyCheck { position, expected, ready: HashSet::new() });
        // Broadcast to ALL participants (including sender) so everyone starts buffering
        room.broadcast(&ServerMessage::PlayIntent { position, sender_name, joined: false });
    }
}

pub async fn handle_ready(rooms: &RoomMap, room_id: &str, sender_id: Uuid) {
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) { return; }
        let fire_play = match room.ready_check.as_mut() {
            Some(check) => {
                check.ready.insert(sender_id);
                check.expected.is_subset(&check.ready)
            }
            None => false,
        };
        if fire_play {
            start_play(&mut room);
        }
    }
}

pub async fn handle_pause(rooms: &RoomMap, room_id: &str, sender_id: Uuid, position: f64) {
    if !position.is_finite() || position < 0.0 { return; }
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) { return; }
        if !room.may_control(sender_id) {
            room.deny_control(sender_id);
            return;
        }
        let sender_name = room.participants.iter()
            .find(|p| p.id == sender_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        room.position = position;
        room.playing = false;
        room.play_started_at = None;
        room.ready_check = None;
        let msg = ServerMessage::Pause { position, sender_name };
        room.broadcast_except(sender_id, &msg);
    }
}

pub async fn handle_seek(rooms: &RoomMap, room_id: &str, sender_id: Uuid, position: f64) {
    if !position.is_finite() || position < 0.0 { return; }
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) { return; }
        if !room.may_control(sender_id) {
            room.deny_control(sender_id);
            return;
        }
        let sender_name = room.participants.iter()
            .find(|p| p.id == sender_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        room.position = position;
        // Keep the clock running if we're playing, otherwise estimated_position freezes here
        room.play_started_at = if room.playing { Some(Instant::now()) } else { None };
        room.ready_check = None;
        let msg = ServerMessage::Seek { position, sender_name };
        room.broadcast_except(sender_id, &msg);
    }
}

pub async fn handle_speed(rooms: &RoomMap, room_id: &str, sender_id: Uuid, rate: f64) {
    if !rate.is_finite() || !(0.25_f64..=4.0_f64).contains(&rate) { return; }
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) || !room.is_host(sender_id) {
            return;
        }
        let sender_name = room.participants.iter()
            .find(|p| p.id == sender_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        // Keep estimated_position right across the change of rate
        if room.playing {
            room.position = room.estimated_position();
            room.play_started_at = Some(Instant::now());
        }
        room.speed = rate;
        let msg = ServerMessage::Speed { rate, sender_name };
        room.broadcast_except(sender_id, &msg);
    }
}

/// Host only: change how the room behaves (host-only controls, pausing for
/// joins and leaves). Everyone hears the new settings.
pub async fn handle_update_settings(rooms: &RoomMap, room_id: &str, sender_id: Uuid, settings: RoomSettings) {
    if let Some(arc) = rooms.get(room_id).map(|r| r.clone()) {
        let mut room = arc.lock().await;
        if !room.is_present(sender_id) || !room.is_host(sender_id) {
            return;
        }
        room.settings = settings;
        room.broadcast(&ServerMessage::SettingsChanged { settings });
    }
}

/// The person pressed Leave: their seat goes now. If they were the last one
/// in, the room closes at once too.
pub async fn leave_room(rooms: &RoomMap, room_id: &str, participant_id: Uuid, holds: Holds) {
    remove_seat(rooms, room_id, participant_id, holds, true).await;
}

/// The connection closed without a Leave: a phone switching apps or losing
/// signal, a closed tab, a reload. The seat is held for `holds.seat` so the
/// person can come back into it; after that it is given up.
pub async fn disconnect(rooms: &RoomMap, room_id: &str, conn_id: Uuid, holds: Holds) {
    if holds.seat.is_zero() {
        remove_seat(rooms, room_id, conn_id, holds, false).await;
        return;
    }
    let Some(arc) = rooms.get(room_id).map(|r| r.clone()) else { return };
    {
        let mut room = arc.lock().await;
        if room.closed { return; }
        // No seat with this id: the person is already back on a newer connection.
        let Some(seat) = room.participants.iter_mut().find(|p| p.id == conn_id && !p.away) else { return };
        seat.away = true;
        let name = seat.name.clone();
        forget_in_ready_check(&mut room, conn_id);
        room.broadcast(&ServerMessage::ParticipantAway { name });
    }
    let rooms = rooms.clone();
    tokio::spawn(async move {
        tokio::time::sleep(holds.seat).await;
        let mut room = arc.lock().await;
        // Coming back gives the seat the new connection's id, so this finds
        // nothing unless they stayed away the whole time.
        if room.closed || !room.participants.iter().any(|p| p.id == conn_id && p.away) {
            return;
        }
        if let Some(name) = room.remove_participant(conn_id) {
            // No pause: the others have been listening on without them.
            room.broadcast(&ServerMessage::ParticipantLeft { name });
        }
        if room.is_empty() {
            room_emptied(&rooms, &arc, &mut room, holds, false);
        }
    });
}

async fn remove_seat(rooms: &RoomMap, room_id: &str, participant_id: Uuid, holds: Holds, close_now: bool) {
    let Some(arc) = rooms.get(room_id).map(|r| r.clone()) else { return };
    let mut room = arc.lock().await;
    if room.closed { return; }
    let Some(name) = room.remove_participant(participant_id) else { return };
    room.broadcast(&ServerMessage::ParticipantLeft { name: name.clone() });

    if room.is_empty() {
        room_emptied(rooms, &arc, &mut room, holds, close_now);
    } else if room.playing && room.settings.pause_on_join_leave {
        let pos = room.estimated_position();
        room.pause_now();
        room.broadcast(&ServerMessage::Pause {
            position: pos,
            sender_name: format!("{} left", name),
        });
    } else {
        forget_in_ready_check(&mut room, participant_id);
    }
}

/// The last seat is gone. Stop the room's clock, then close the room: at once
/// after a Leave (or with no room hold), otherwise after `holds.room` unless
/// someone came in meanwhile.
fn room_emptied(rooms: &RoomMap, arc: &Arc<Mutex<Room>>, room: &mut Room, holds: Holds, close_now: bool) {
    room.pause_now();
    room.empty_epoch += 1;
    if close_now || holds.room.is_zero() {
        close_room(rooms, arc, room);
        return;
    }
    let epoch = room.empty_epoch;
    let (rooms, arc) = (rooms.clone(), arc.clone());
    tokio::spawn(async move {
        tokio::time::sleep(holds.room).await;
        let mut room = arc.lock().await;
        if !room.closed && room.is_empty() && room.empty_epoch == epoch {
            close_room(&rooms, &arc, &mut room);
        }
    });
}

/// Takes the room out of the map, under its lock. `closed` tells any join that
/// found the room just before this to treat it as gone.
fn close_room(rooms: &RoomMap, arc: &Arc<Mutex<Room>>, room: &mut Room) {
    room.closed = true;
    rooms.remove_if(&room.id, |_, v| Arc::ptr_eq(v, arc));
}

// --- Drift correction ---
//
// Play, pause and seek line everyone up, but nothing kept them lined up
// afterwards: a phone that stalled on a slow connection, or lost a few seconds
// moving on to the book's next audio file, stayed behind until someone pressed
// something. So every `every` the server tells each playing room where its
// clock says the book is (`Sync`), and a page more than 2.5 s off seeks there
// (client/src/composables/useSyncEngine.js).

/// Runs for the life of the server: one `Sync` round every `every`. Zero
/// turns drift correction off.
pub async fn run_sync_ticker(rooms: RoomMap, every: Duration) {
    if every.is_zero() {
        return;
    }
    let mut tick = tokio::time::interval(every);
    // After a stall, carry on from now rather than firing the missed rounds at once.
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // the first tick is immediate; start one interval in
    loop {
        tick.tick().await;
        sync_rooms(&rooms).await;
    }
}

/// One round: every room that is playing sends its position to the people in it.
pub async fn sync_rooms(rooms: &RoomMap) {
    // Copy the room handles out first, so no map lock is held while waiting on a room.
    let all: Vec<Arc<Mutex<Room>>> = rooms.iter().map(|r| r.value().clone()).collect();
    for arc in all {
        let room = arc.lock().await;
        // Not while paused or waiting for everyone to buffer (a ready check
        // leaves `playing` false): there is no clock to follow then.
        if room.closed || !room.playing {
            continue;
        }
        room.broadcast(&ServerMessage::Sync { position: room.estimated_position() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ServerMessage;
    use crate::room::test_helpers::{make_item, make_participant};
    use std::time::Duration;
    use tokio::sync::mpsc::UnboundedReceiver;

    const HOLDS: Holds = Holds { seat: Duration::from_secs(120), room: Duration::from_secs(1800) };

    fn drain(rx: &mut UnboundedReceiver<ServerMessage>) -> Vec<ServerMessage> {
        let mut out = Vec::new();
        while let Ok(m) = rx.try_recv() {
            out.push(m);
        }
        out
    }

    async fn room_of(rooms: &RoomMap, id: &str) -> Arc<Mutex<Room>> {
        rooms.get(id).map(|r| r.clone()).expect("room should exist")
    }

    /// Alice opens "testroom" and Bob joins; both inboxes start empty.
    async fn alice_and_bob(rooms: &RoomMap) -> (Uuid, UnboundedReceiver<ServerMessage>, Uuid, UnboundedReceiver<ServerMessage>) {
        let (alice, mut alice_rx) = make_participant("Alice");
        let alice_id = alice.id;
        create_room(rooms, "testroom".into(), make_item(), 0.0, alice, RoomSettings::default()).await.unwrap();
        let (bob, mut bob_rx) = make_participant("Bob");
        let bob_id = bob.id;
        join_room(rooms, "testroom", bob).await.unwrap();
        drain(&mut alice_rx);
        drain(&mut bob_rx);
        (alice_id, alice_rx, bob_id, bob_rx)
    }

    async fn start_playing(rooms: &RoomMap, ids: &[Uuid]) {
        handle_play_intent(rooms, "testroom", ids[0], 10.0).await;
        for id in ids {
            handle_ready(rooms, "testroom", *id).await;
        }
    }

    // --- Held seats: a dropped connection is someone coming right back ---

    #[tokio::test(start_paused = true)]
    async fn dropped_seat_is_held_and_others_hear_it_is_away() {
        let rooms = new_room_map();
        let (_alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;

        disconnect(&rooms, "testroom", bob_id, HOLDS).await;

        let msgs = drain(&mut alice_rx);
        assert!(matches!(&msgs[..], [ServerMessage::ParticipantAway { name }] if name == "Bob"), "{msgs:?}");
        let arc = room_of(&rooms, "testroom").await;
        let room = arc.lock().await;
        assert_eq!(room.participants.len(), 2);
        assert!(room.participants.iter().any(|p| p.name == "Bob" && p.away));
    }

    #[tokio::test(start_paused = true)]
    async fn coming_back_retakes_the_seat_without_pausing_the_others() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        drain(&mut alice_rx);
        drain(&mut bob_rx);

        // Alice (the host) switches apps, then her page reconnects.
        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
        let (alice2, mut alice2_rx) = make_participant("Alice");
        let alice2_id = alice2.id;
        join_room(&rooms, "testroom", alice2).await.unwrap();

        let to_bob = drain(&mut bob_rx);
        assert!(matches!(&to_bob[..], [ServerMessage::ParticipantAway { .. }, ServerMessage::ParticipantBack { name }] if name == "Alice"), "{to_bob:?}");
        match alice2_rx.try_recv().unwrap() {
            ServerMessage::RoomState { playing, participants, .. } => {
                assert!(playing, "the room kept playing");
                assert_eq!(participants.len(), 2, "no second Alice");
                assert!(participants.iter().any(|p| p.name == "Alice" && p.is_host && !p.away));
            }
            other => panic!("expected room_state, got {other:?}"),
        }
        let arc = room_of(&rooms, "testroom").await;
        let room = arc.lock().await;
        assert!(room.is_host(alice2_id));
        assert!(room.playing);
        // Her seat kept its place at the top of the list.
        assert_eq!(room.participants[0].id, alice2_id);
    }

    #[tokio::test(start_paused = true)]
    async fn a_newer_connection_replaces_a_live_one() {
        let rooms = new_room_map();
        let (_alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;

        // Bob opens the link again in another tab while the first is still connected.
        let (bob2, mut bob2_rx) = make_participant("Bob");
        let bob2_id = bob2.id;
        join_room(&rooms, "testroom", bob2).await.unwrap();

        assert!(matches!(drain(&mut bob_rx)[..], [ServerMessage::Replaced { .. }]));
        assert!(matches!(bob2_rx.try_recv().unwrap(), ServerMessage::RoomState { .. }));
        assert!(drain(&mut alice_rx).is_empty(), "Alice sees nothing change");

        // The replaced tab can no longer steer the room, and its close changes nothing.
        handle_pause(&rooms, "testroom", bob_id, 99.0).await;
        disconnect(&rooms, "testroom", bob_id, HOLDS).await;
        assert!(drain(&mut alice_rx).is_empty());
        let arc = room_of(&rooms, "testroom").await;
        let room = arc.lock().await;
        assert_eq!(room.participants.iter().filter(|p| p.name == "Bob").count(), 1);
        assert!(room.is_present(bob2_id));
    }

    #[tokio::test(start_paused = true)]
    async fn held_seat_is_given_up_after_the_hold_without_pausing() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        drain(&mut alice_rx);
        drain(&mut bob_rx);

        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(119)).await;
        assert!(matches!(drain(&mut bob_rx)[..], [ServerMessage::ParticipantAway { .. }]));
        tokio::time::sleep(Duration::from_secs(2)).await;

        let msgs = drain(&mut bob_rx);
        assert!(matches!(&msgs[..], [ServerMessage::HostChanged { name }, ServerMessage::ParticipantLeft { .. }] if name == "Bob"), "{msgs:?}");
        let arc = room_of(&rooms, "testroom").await;
        let room = arc.lock().await;
        assert_eq!(room.participants.len(), 1);
        assert!(room.playing, "Bob kept listening");
    }

    #[tokio::test(start_paused = true)]
    async fn coming_back_in_time_cancels_the_give_up() {
        let rooms = new_room_map();
        let (alice_id, _alice_rx, _bob_id, mut bob_rx) = alice_and_bob(&rooms).await;

        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let (alice2, _alice2_rx) = make_participant("Alice");
        join_room(&rooms, "testroom", alice2).await.unwrap();
        tokio::time::sleep(Duration::from_secs(300)).await;

        let msgs = drain(&mut bob_rx);
        assert!(!msgs.iter().any(|m| matches!(m, ServerMessage::ParticipantLeft { .. })), "{msgs:?}");
        assert_eq!(room_of(&rooms, "testroom").await.lock().await.participants.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_room_is_kept_for_the_room_hold_then_closed() {
        let rooms = new_room_map();
        let (alice, _rx) = make_participant("Alice");
        let alice_id = alice.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, alice, RoomSettings::default()).await.unwrap();
        start_playing(&rooms, &[alice_id]).await;

        // The only listener switches apps and stays away.
        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(121)).await;
        {
            let arc = room_of(&rooms, "testroom").await;
            let room = arc.lock().await;
            assert!(room.is_empty());
            assert!(!room.playing, "an empty room's clock stops");
        }
        tokio::time::sleep(Duration::from_secs(1800 - 2)).await;
        assert!(rooms.contains_key("testroom"));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!rooms.contains_key("testroom"));
    }

    #[tokio::test(start_paused = true)]
    async fn walking_into_an_empty_room_makes_you_host_until_the_owner_returns() {
        let rooms = new_room_map();
        let (alice, _rx) = make_participant("Alice");
        let alice_id = alice.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, alice, RoomSettings::default()).await.unwrap();
        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(121)).await;

        // Bob opens the link while the room stands empty: it is still there.
        let (bob, mut bob_rx) = make_participant("Bob");
        let bob_id = bob.id;
        join_room(&rooms, "testroom", bob).await.unwrap();
        assert!(room_of(&rooms, "testroom").await.lock().await.is_host(bob_id));
        drain(&mut bob_rx);

        // Alice comes back (her held seat is long gone) and gets host back.
        let (alice2, _rx2) = make_participant("Alice");
        let alice2_id = alice2.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, alice2, RoomSettings::default()).await.unwrap();
        assert!(room_of(&rooms, "testroom").await.lock().await.is_host(alice2_id));
        let msgs = drain(&mut bob_rx);
        assert!(
            matches!(&msgs[..], [ServerMessage::ParticipantJoined { name: j }, ServerMessage::HostChanged { name: h }] if j == "Alice" && h == "Alice"),
            "{msgs:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_room_someone_came_back_to_is_not_closed_by_the_old_timer() {
        let rooms = new_room_map();
        let (alice, _rx) = make_participant("Alice");
        let alice_id = alice.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, alice, RoomSettings::default()).await.unwrap();
        disconnect(&rooms, "testroom", alice_id, HOLDS).await;
        tokio::time::sleep(Duration::from_secs(600)).await; // empty since 120 s

        let (alice2, _rx2) = make_participant("Alice");
        join_room(&rooms, "testroom", alice2).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(rooms.contains_key("testroom"));
    }

    #[tokio::test(start_paused = true)]
    async fn play_does_not_wait_for_an_away_seat() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;
        disconnect(&rooms, "testroom", bob_id, HOLDS).await;
        drain(&mut alice_rx);

        handle_play_intent(&rooms, "testroom", alice_id, 5.0).await;
        handle_ready(&rooms, "testroom", alice_id).await;

        let msgs = drain(&mut alice_rx);
        assert!(matches!(&msgs[..], [ServerMessage::PlayIntent { .. }, ServerMessage::Play { .. }]), "{msgs:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_drop_during_a_ready_check_lets_the_rest_start() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;
        handle_play_intent(&rooms, "testroom", alice_id, 5.0).await;
        handle_ready(&rooms, "testroom", alice_id).await;
        drain(&mut alice_rx);

        disconnect(&rooms, "testroom", bob_id, HOLDS).await;

        let msgs = drain(&mut alice_rx);
        assert!(msgs.iter().any(|m| matches!(m, ServerMessage::Play { .. })), "{msgs:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_away_seat_cannot_steer_the_room() {
        let rooms = new_room_map();
        let (_alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;
        disconnect(&rooms, "testroom", bob_id, HOLDS).await;
        drain(&mut alice_rx);

        handle_seek(&rooms, "testroom", bob_id, 500.0).await;
        handle_play_intent(&rooms, "testroom", bob_id, 500.0).await;

        assert!(drain(&mut alice_rx).is_empty());
        assert_eq!(room_of(&rooms, "testroom").await.lock().await.position, 0.0);
    }

    #[tokio::test(start_paused = true)]
    async fn zero_holds_drop_seats_and_rooms_at_once_as_before() {
        let rooms = new_room_map();
        let none = Holds { seat: Duration::ZERO, room: Duration::ZERO };
        let (alice_id, _alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;

        disconnect(&rooms, "testroom", alice_id, none).await;
        let msgs = drain(&mut bob_rx);
        assert!(msgs.iter().any(|m| matches!(m, ServerMessage::ParticipantLeft { name } if name == "Alice")), "{msgs:?}");
        disconnect(&rooms, "testroom", bob_id, none).await;
        assert!(!rooms.contains_key("testroom"));
    }

    #[tokio::test]
    async fn a_closed_room_counts_as_gone() {
        let rooms = new_room_map();
        let (alice, _rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, alice, RoomSettings::default()).await.unwrap();
        // As if a join found the room just before it was closed and left in the map.
        room_of(&rooms, "testroom").await.lock().await.closed = true;

        let (bob, _bob_rx) = make_participant("Bob");
        assert_eq!(join_room(&rooms, "testroom", bob).await, Err(JoinError::NotFound));

        let (carol, _carol_rx) = make_participant("Carol");
        let created = create_room(&rooms, "testroom".into(), make_item(), 0.0, carol, RoomSettings::default()).await.unwrap();
        assert!(created, "create_room opens a fresh room in place of a closed one");
        assert!(!room_of(&rooms, "testroom").await.lock().await.closed);
    }

    #[test]
    fn validate_room_id_rejects_short() {
        assert!(validate_room_id("abc").is_err());
    }

    #[test]
    fn validate_room_id_rejects_long() {
        assert!(validate_room_id("abcdefghi").is_err());
    }

    #[test]
    fn validate_room_id_rejects_invalid_chars() {
        assert!(validate_room_id("abcd!@#$").is_err());
        assert!(validate_room_id("abcd efgh").is_err());
    }

    #[test]
    fn validate_room_id_accepts_valid() {
        assert!(validate_room_id("abcd1234").is_ok());
        assert!(validate_room_id("ABCD1234").is_ok());
        assert!(validate_room_id("AbCd1234").is_ok());
    }

    #[tokio::test]
    async fn create_room_inserts_into_map() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        let created = create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();
        assert!(created); // new room
        assert!(rooms.contains_key("testroom"));
    }

    #[tokio::test]
    async fn create_room_starts_at_host_progress_but_rejoin_keeps_room_position() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 1234.5, host, RoomSettings::default()).await.unwrap();
        let (guest, mut guest_rx) = make_participant("Bob");
        create_room(&rooms, "testroom".into(), make_item(), 99.0, guest, RoomSettings::default()).await.unwrap();
        let msg = guest_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::RoomState { position, .. } if position == 1234.5));
    }

    #[tokio::test]
    async fn create_room_joins_existing_room() {
        let rooms = new_room_map();
        let (host, _host_rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();

        let (guest, mut guest_rx) = make_participant("Bob");
        let joined = create_room(&rooms, "testroom".into(), make_item(), 0.0, guest, RoomSettings::default()).await.unwrap();
        assert!(!joined); // joined existing
        // join_room sends room_state to the newcomer
        let msg = guest_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::RoomState { .. }));
    }

    #[tokio::test]
    async fn create_room_rejects_invalid_id() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        let result = create_room(&rooms, "bad!id".into(), make_item(), 0.0, host, RoomSettings::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn join_room_sends_state_to_newcomer() {
        let rooms = new_room_map();
        let (host, _host_rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();

        let (guest, mut guest_rx) = make_participant("Bob");
        join_room(&rooms, "testroom", guest).await.unwrap();

        let msg = guest_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::RoomState { .. }));
    }

    #[tokio::test]
    async fn join_room_notifies_existing_participants() {
        let rooms = new_room_map();
        let (host, mut host_rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();

        let (guest, _guest_rx) = make_participant("Bob");
        join_room(&rooms, "testroom", guest).await.unwrap();

        let msg = host_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::ParticipantJoined { name } if name == "Bob"));
    }

    #[tokio::test]
    async fn join_nonexistent_room_returns_error() {
        let rooms = new_room_map();
        let (guest, _rx) = make_participant("Bob");
        let result = join_room(&rooms, "nonexist", guest).await;
        assert_eq!(result, Err(JoinError::NotFound));
    }

    #[tokio::test]
    async fn join_room_rejects_invalid_id() {
        let rooms = new_room_map();
        let (guest, _rx) = make_participant("Bob");
        let result = join_room(&rooms, "bad!", guest).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn play_intent_broadcasts_to_all_and_ready_fires_play() {
        let rooms = new_room_map();
        let (host, mut host_rx) = make_participant("Alice");
        let host_id = host.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();
        let room_id = "testroom";

        let (guest, mut guest_rx) = make_participant("Bob");
        let guest_id = guest.id;
        join_room(&rooms, room_id, guest).await.unwrap();
        // Room was not playing, so join only sends ParticipantJoined to host
        let _ = host_rx.recv().await; // drain ParticipantJoined
        let _ = guest_rx.recv().await; // drain room_state

        handle_play_intent(&rooms, room_id, host_id, 100.0).await;

        // Both should receive PlayIntent (broadcast to all)
        let h_msg = host_rx.recv().await.unwrap();
        let g_msg = guest_rx.recv().await.unwrap();
        assert!(matches!(h_msg, ServerMessage::PlayIntent { position, .. } if (position - 100.0).abs() < f64::EPSILON));
        assert!(matches!(g_msg, ServerMessage::PlayIntent { .. }));

        // Host sends Ready — not all ready yet (guest hasn't)
        handle_ready(&rooms, room_id, host_id).await;
        assert!(host_rx.try_recv().is_err());
        assert!(guest_rx.try_recv().is_err());

        // Guest sends Ready — now all ready, Play fires to everyone
        handle_ready(&rooms, room_id, guest_id).await;
        let h_play = host_rx.recv().await.unwrap();
        let g_play = guest_rx.recv().await.unwrap();
        assert!(matches!(h_play, ServerMessage::Play { position, .. } if (position - 100.0).abs() < f64::EPSILON));
        assert!(matches!(g_play, ServerMessage::Play { .. }));
    }

    #[tokio::test]
    async fn guest_can_send_play_intent() {
        let rooms = new_room_map();
        let (host, mut host_rx) = make_participant("Alice");
        let host_id = host.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();
        let room_id = "testroom";

        let (guest, mut guest_rx) = make_participant("Bob");
        let guest_id = guest.id;
        join_room(&rooms, room_id, guest).await.unwrap();
        let _ = host_rx.recv().await; // drain ParticipantJoined
        let _ = guest_rx.recv().await; // drain room_state

        handle_play_intent(&rooms, room_id, guest_id, 50.0).await;

        // Both receive PlayIntent
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::PlayIntent { .. }));
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::PlayIntent { .. }));

        // Both send Ready → all ready → Play fires to both
        handle_ready(&rooms, room_id, guest_id).await;
        handle_ready(&rooms, room_id, host_id).await;

        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::Play { .. }));
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::Play { .. }));
    }

    #[tokio::test]
    async fn leave_room_removes_empty_room() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        let host_id = host.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();

        leave_room(&rooms, "testroom", host_id, Holds::default()).await;

        // Leave is on purpose, so an empty room closes at once, hold or not.
        assert!(!rooms.contains_key("testroom"));
    }

    #[tokio::test]
    async fn leave_room_notifies_remaining() {
        let rooms = new_room_map();
        let (host, mut host_rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, RoomSettings::default()).await.unwrap();
        let room_id = "testroom";

        let (guest, _guest_rx) = make_participant("Bob");
        let guest_id = guest.id;
        join_room(&rooms, room_id, guest).await.unwrap();
        let _ = host_rx.recv().await; // drain joined notification

        leave_room(&rooms, room_id, guest_id, Holds::default()).await;

        let msg = host_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::ParticipantLeft { name } if name == "Bob"));
    }

    // --- Drift correction: a playing room tells everyone where it is ---

    fn sync_positions(msgs: &[ServerMessage]) -> Vec<f64> {
        msgs.iter()
            .filter_map(|m| match m {
                ServerMessage::Sync { position } => Some(*position),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_playing_room_sends_everyone_its_position() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await; // plays from 10.0
        drain(&mut alice_rx);
        drain(&mut bob_rx);

        sync_rooms(&rooms).await;

        for rx in [&mut alice_rx, &mut bob_rx] {
            let got = sync_positions(&drain(rx));
            assert_eq!(got.len(), 1, "{got:?}");
            // The room's clock, which has run for a moment since 10.0.
            assert!((10.0..11.0).contains(&got[0]), "{got:?}");
        }
    }

    #[tokio::test]
    async fn the_position_follows_seeks_and_speed() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        handle_seek(&rooms, "testroom", bob_id, 500.0).await;
        handle_speed(&rooms, "testroom", alice_id, 2.0).await; // host only
        drain(&mut alice_rx);

        sync_rooms(&rooms).await;

        let got = sync_positions(&drain(&mut alice_rx));
        assert!(got.len() == 1 && (500.0..501.0).contains(&got[0]), "{got:?}");
        assert_eq!(room_of(&rooms, "testroom").await.lock().await.speed, 2.0);
        drain(&mut bob_rx);
    }

    #[tokio::test]
    async fn paused_rooms_and_rooms_waiting_to_start_send_nothing() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;

        // Never started.
        sync_rooms(&rooms).await;
        // Play pressed, but Bob hasn't buffered yet: no clock to follow.
        handle_play_intent(&rooms, "testroom", alice_id, 10.0).await;
        handle_ready(&rooms, "testroom", alice_id).await;
        sync_rooms(&rooms).await;
        handle_ready(&rooms, "testroom", bob_id).await;
        handle_pause(&rooms, "testroom", alice_id, 20.0).await;
        sync_rooms(&rooms).await; // paused again

        assert!(sync_positions(&drain(&mut alice_rx)).is_empty());
        assert!(sync_positions(&drain(&mut bob_rx)).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_away_seat_gets_no_sync() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, mut bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        disconnect(&rooms, "testroom", bob_id, HOLDS).await;
        drain(&mut alice_rx);
        drain(&mut bob_rx);

        sync_rooms(&rooms).await;

        assert_eq!(sync_positions(&drain(&mut alice_rx)).len(), 1);
        assert!(drain(&mut bob_rx).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_ticker_sends_a_round_every_interval() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        drain(&mut alice_rx);
        tokio::spawn(run_sync_ticker(rooms.clone(), Duration::from_secs(10)));

        tokio::time::sleep(Duration::from_secs(9)).await;
        assert!(sync_positions(&drain(&mut alice_rx)).is_empty(), "not before the first interval");
        tokio::time::sleep(Duration::from_secs(22)).await; // to t = 31 s
        assert_eq!(sync_positions(&drain(&mut alice_rx)).len(), 3, "at 10, 20 and 30 s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_interval_turns_it_off() {
        let rooms = new_room_map();
        let (alice_id, mut alice_rx, bob_id, _bob_rx) = alice_and_bob(&rooms).await;
        start_playing(&rooms, &[alice_id, bob_id]).await;
        drain(&mut alice_rx);

        // Returns at once instead of running forever.
        run_sync_ticker(rooms.clone(), Duration::ZERO).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(drain(&mut alice_rx).is_empty());
    }

    /// Room "testroom" with host Alice and guest Bob, all setup messages drained.
    async fn two_person_room(
        settings: RoomSettings,
    ) -> (RoomMap, Uuid, tokio::sync::mpsc::UnboundedReceiver<ServerMessage>, Uuid, tokio::sync::mpsc::UnboundedReceiver<ServerMessage>) {
        let rooms = new_room_map();
        let (host, mut host_rx) = make_participant("Alice");
        let host_id = host.id;
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, settings).await.unwrap();
        let (guest, mut guest_rx) = make_participant("Bob");
        let guest_id = guest.id;
        join_room(&rooms, "testroom", guest).await.unwrap();
        while host_rx.try_recv().is_ok() {}
        while guest_rx.try_recv().is_ok() {}
        (rooms, host_id, host_rx, guest_id, guest_rx)
    }

    fn host_only() -> RoomSettings {
        RoomSettings { host_only_controls: true, pause_on_join_leave: true }
    }

    #[tokio::test]
    async fn create_room_stores_settings_in_room_state() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        let settings = RoomSettings { host_only_controls: true, pause_on_join_leave: false };
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, settings).await.unwrap();
        let (guest, mut guest_rx) = make_participant("Bob");
        join_room(&rooms, "testroom", guest).await.unwrap();
        let msg = guest_rx.recv().await.unwrap();
        assert!(matches!(msg, ServerMessage::RoomState { settings: s, .. } if s == settings));
    }

    #[tokio::test]
    async fn rejoining_existing_room_keeps_original_settings() {
        let rooms = new_room_map();
        let (host, _rx) = make_participant("Alice");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, host, host_only()).await.unwrap();
        let (guest, _guest_rx) = make_participant("Bob");
        create_room(&rooms, "testroom".into(), make_item(), 0.0, guest, RoomSettings::default()).await.unwrap();
        let room = rooms.get("testroom").unwrap().clone();
        assert_eq!(room.lock().await.settings, host_only());
    }

    #[tokio::test]
    async fn host_only_rejects_guest_play_pause_seek() {
        let (rooms, _host_id, mut host_rx, guest_id, mut guest_rx) = two_person_room(host_only()).await;

        handle_play_intent(&rooms, "testroom", guest_id, 10.0).await;
        handle_pause(&rooms, "testroom", guest_id, 20.0).await;
        handle_seek(&rooms, "testroom", guest_id, 30.0).await;

        // Guest gets a ControlDenied for each attempt with the unchanged room position
        for _ in 0..3 {
            let msg = guest_rx.recv().await.unwrap();
            assert!(matches!(msg, ServerMessage::ControlDenied { position, playing: false } if position == 0.0));
        }
        // Host saw nothing, and room state is untouched
        assert!(host_rx.try_recv().is_err());
        let room = rooms.get("testroom").unwrap().clone();
        let room = room.lock().await;
        assert_eq!(room.position, 0.0);
        assert!(room.ready_check.is_none());
    }

    #[tokio::test]
    async fn host_only_still_allows_host_controls() {
        let (rooms, host_id, _host_rx, _guest_id, mut guest_rx) = two_person_room(host_only()).await;

        handle_seek(&rooms, "testroom", host_id, 42.0).await;
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::Seek { position, .. } if position == 42.0));

        handle_play_intent(&rooms, "testroom", host_id, 42.0).await;
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::PlayIntent { .. }));
    }

    #[tokio::test]
    async fn guests_control_when_host_only_disabled() {
        let (rooms, _host_id, mut host_rx, guest_id, _guest_rx) = two_person_room(RoomSettings::default()).await;
        handle_seek(&rooms, "testroom", guest_id, 42.0).await;
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::Seek { position, .. } if position == 42.0));
    }

    #[tokio::test]
    async fn host_can_update_settings_and_all_are_notified() {
        let (rooms, host_id, mut host_rx, guest_id, mut guest_rx) = two_person_room(RoomSettings::default()).await;

        handle_update_settings(&rooms, "testroom", host_id, host_only()).await;
        for rx in [&mut host_rx, &mut guest_rx] {
            assert!(matches!(rx.recv().await.unwrap(), ServerMessage::SettingsChanged { settings } if settings == host_only()));
        }

        // New setting takes effect immediately
        handle_seek(&rooms, "testroom", guest_id, 5.0).await;
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::ControlDenied { .. }));
    }

    #[tokio::test]
    async fn guest_cannot_update_settings() {
        let (rooms, _host_id, mut host_rx, guest_id, mut guest_rx) = two_person_room(RoomSettings::default()).await;

        handle_update_settings(&rooms, "testroom", guest_id, host_only()).await;

        assert!(host_rx.try_recv().is_err());
        assert!(guest_rx.try_recv().is_err());
        let room = rooms.get("testroom").unwrap().clone();
        assert_eq!(room.lock().await.settings, RoomSettings::default());
    }

    #[tokio::test]
    async fn host_only_follows_host_transfer() {
        let (rooms, host_id, _host_rx, guest_id, mut guest_rx) = two_person_room(host_only()).await;
        leave_room(&rooms, "testroom", host_id, HOLDS).await;
        while guest_rx.try_recv().is_ok() {}

        // Bob is now host and may control
        handle_seek(&rooms, "testroom", guest_id, 7.0).await;
        assert!(guest_rx.try_recv().is_err()); // seek is not echoed to sender, and no denial
        let room = rooms.get("testroom").unwrap().clone();
        assert_eq!(room.lock().await.position, 7.0);
    }

    async fn start_from_zero(rooms: &RoomMap, ids: &[Uuid]) {
        handle_play_intent(rooms, "testroom", ids[0], 0.0).await;
        for id in ids {
            handle_ready(rooms, "testroom", *id).await;
        }
    }

    #[tokio::test]
    async fn join_sync_pauses_until_newcomer_ready_then_resumes() {
        let (rooms, host_id, mut host_rx, guest_id, mut guest_rx) = two_person_room(RoomSettings::default()).await;
        start_from_zero(&rooms, &[host_id, guest_id]).await;
        while host_rx.try_recv().is_ok() {}
        while guest_rx.try_recv().is_ok() {}

        let (carol, mut carol_rx) = make_participant("Carol");
        let carol_id = carol.id;
        join_room(&rooms, "testroom", carol).await.unwrap();

        // Newcomer gets a paused room_state, then everyone gets a join ready-check
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::RoomState { playing: false, .. }));
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::ParticipantJoined { .. }));
        assert!(matches!(guest_rx.recv().await.unwrap(), ServerMessage::ParticipantJoined { .. }));
        for rx in [&mut host_rx, &mut guest_rx, &mut carol_rx] {
            assert!(matches!(rx.recv().await.unwrap(),
                ServerMessage::PlayIntent { joined: true, sender_name, .. } if sender_name == "Carol"));
        }
        let room = rooms.get("testroom").unwrap().clone();
        assert!(!room.lock().await.playing);

        // Existing listeners are ready, but play waits for the newcomer
        handle_ready(&rooms, "testroom", host_id).await;
        handle_ready(&rooms, "testroom", guest_id).await;
        assert!(host_rx.try_recv().is_err());

        handle_ready(&rooms, "testroom", carol_id).await;
        for rx in [&mut host_rx, &mut guest_rx, &mut carol_rx] {
            assert!(matches!(rx.recv().await.unwrap(), ServerMessage::Play { .. }));
        }
        assert!(room.lock().await.playing);
    }

    #[tokio::test]
    async fn join_while_paused_does_not_start_ready_check() {
        let (rooms, _host_id, mut host_rx, _guest_id, _guest_rx) = two_person_room(RoomSettings::default()).await;
        let (carol, _carol_rx) = make_participant("Carol");
        join_room(&rooms, "testroom", carol).await.unwrap();
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::ParticipantJoined { .. }));
        assert!(host_rx.try_recv().is_err());
        let room = rooms.get("testroom").unwrap().clone();
        assert!(room.lock().await.ready_check.is_none());
    }

    #[tokio::test]
    async fn join_during_pending_play_waits_for_newcomer() {
        let (rooms, host_id, mut host_rx, guest_id, _guest_rx) = two_person_room(RoomSettings::default()).await;
        handle_play_intent(&rooms, "testroom", host_id, 30.0).await;
        handle_ready(&rooms, "testroom", host_id).await;
        while host_rx.try_recv().is_ok() {}

        let (carol, mut carol_rx) = make_participant("Carol");
        let carol_id = carol.id;
        join_room(&rooms, "testroom", carol).await.unwrap();
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::RoomState { .. }));
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::PlayIntent { position, .. } if position == 30.0));

        handle_ready(&rooms, "testroom", guest_id).await;
        assert!(!matches!(host_rx.try_recv(), Ok(ServerMessage::Play { .. })));
        handle_ready(&rooms, "testroom", carol_id).await;
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::Play { position, .. } if position == 30.0));
    }

    #[tokio::test]
    async fn join_during_pending_play_does_not_wait_when_pause_disabled() {
        let settings = RoomSettings { host_only_controls: false, pause_on_join_leave: false };
        let (rooms, host_id, _host_rx, guest_id, _guest_rx) = two_person_room(settings).await;
        handle_play_intent(&rooms, "testroom", host_id, 30.0).await;
        handle_ready(&rooms, "testroom", host_id).await;

        let (carol, mut carol_rx) = make_participant("Carol");
        join_room(&rooms, "testroom", carol).await.unwrap();
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::RoomState { .. }));
        assert!(carol_rx.try_recv().is_err()); // not part of the ready-check

        handle_ready(&rooms, "testroom", guest_id).await;
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::Play { .. }));
    }

    #[tokio::test]
    async fn join_and_leave_keep_playing_when_pause_disabled() {
        let settings = RoomSettings { host_only_controls: false, pause_on_join_leave: false };
        let (rooms, host_id, mut host_rx, guest_id, _guest_rx) = two_person_room(settings).await;
        start_from_zero(&rooms, &[host_id, guest_id]).await;
        while host_rx.try_recv().is_ok() {}

        let (carol, mut carol_rx) = make_participant("Carol");
        let carol_id = carol.id;
        join_room(&rooms, "testroom", carol).await.unwrap();
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::ParticipantJoined { .. }));
        assert!(matches!(carol_rx.recv().await.unwrap(), ServerMessage::RoomState { playing: true, .. }));

        leave_room(&rooms, "testroom", carol_id, HOLDS).await;
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::ParticipantLeft { .. }));
        assert!(host_rx.try_recv().is_err());

        let room = rooms.get("testroom").unwrap().clone();
        assert!(room.lock().await.playing);
    }

    #[tokio::test]
    async fn leave_pauses_playback_by_default() {
        let (rooms, host_id, mut host_rx, guest_id, _guest_rx) = two_person_room(RoomSettings::default()).await;
        start_from_zero(&rooms, &[host_id, guest_id]).await;
        while host_rx.try_recv().is_ok() {}

        leave_room(&rooms, "testroom", guest_id, HOLDS).await;
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::ParticipantLeft { .. }));
        assert!(matches!(host_rx.recv().await.unwrap(), ServerMessage::Pause { .. }));
    }

    #[tokio::test]
    async fn seek_while_playing_keeps_position_advancing() {
        let (rooms, host_id, _host_rx, guest_id, _guest_rx) = two_person_room(RoomSettings::default()).await;
        start_from_zero(&rooms, &[host_id, guest_id]).await;

        handle_seek(&rooms, "testroom", host_id, 100.0).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let room = rooms.get("testroom").unwrap().clone();
        let room = room.lock().await;
        assert!(room.playing);
        assert!(room.estimated_position() > 100.0);
    }
}
