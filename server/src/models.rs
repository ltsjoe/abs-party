use serde::{Deserialize, Serialize};
use uuid::Uuid;

// Messages from client → server
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Join {
        room_id: Option<String>,
        abs_token: String,
    },
    CreateRoom {
        room_id: String,
        abs_token: String,
        // Typed so only real ABS IDs get in: it ends up in proxied ABS URLs on every
        // guest's client, with the guest's token. Title, author and library are looked up
        // from ABS with the host's token (older clients still send them; serde ignores them).
        item_id: Uuid,
        /// Set when the room plays one podcast episode; absent for a book. The
        /// server checks it is one of the item's episodes in ABS, which also
        /// gives the episode's title.
        #[serde(default)]
        episode_id: Option<String>,
        #[serde(default)]
        settings: RoomSettings,
    },
    UpdateSettings {
        settings: RoomSettings,
    },
    PlayIntent {
        position: f64,
    },
    Ready,
    Pause {
        position: f64,
    },
    Seek {
        position: f64,
    },
    Speed {
        rate: f64,
    },
    /// The person pressed Leave: give up the seat now instead of holding it.
    Leave,
    Ping {
        sent_at: u64,
    },
}

// Messages from server → client
#[derive(Debug, Serialize, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    RoomState {
        room_id: String,
        item: ItemInfo,
        position: f64,
        playing: bool,
        speed: f64,
        participants: Vec<ParticipantInfo>,
        settings: RoomSettings,
    },
    SettingsChanged {
        settings: RoomSettings,
    },
    /// Sent only to a participant whose play/pause/seek was rejected,
    /// so they can snap back to the authoritative room state.
    ControlDenied {
        position: f64,
        playing: bool,
    },
    Play {
        position: f64,
        host_time: u64,
        sender_name: String,
    },
    Pause {
        position: f64,
        sender_name: String,
    },
    Seek {
        position: f64,
        sender_name: String,
    },
    Speed {
        rate: f64,
        sender_name: String,
    },
    PlayIntent {
        position: f64,
        sender_name: String,
        /// True when this ready-check was started because `sender_name` joined a playing room;
        /// playback resumes automatically once everyone (including the newcomer) is ready.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        joined: bool,
    },
    Sync {
        position: f64,
    },
    Pong {
        sent_at: u64,
    },
    ParticipantJoined {
        name: String,
    },
    ParticipantLeft {
        name: String,
    },
    /// Their connection dropped; the seat is held for them to come back.
    ParticipantAway {
        name: String,
    },
    /// They came back into their held seat.
    ParticipantBack {
        name: String,
    },
    /// The same person joined from another page or device, which now has the
    /// seat. This connection is out of the room; the page stops reconnecting.
    Replaced {
        message: String,
    },
    /// No room with that id right now (never opened, or closed after standing
    /// empty). A guest's page waits and asks again.
    RoomNotFound {
        message: String,
    },
    HostChanged {
        name: String,
    },
    /// Something the page can't recover from by asking again (a bad id, a
    /// malformed message). The page shows it and stops.
    Error {
        message: String,
    },
    /// Audiobookshelf couldn't be asked whether the sign-in is good (it was
    /// down, slow, or its name didn't resolve). Nothing is wrong with the
    /// page or the sign-in, so the page says so and asks again shortly.
    Unavailable {
        message: String,
    },
    /// ABS refused the browser's token (it expired, or was deleted). The page
    /// clears it and asks the person to sign in again.
    AuthFailed {
        message: String,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(default)]
pub struct RoomSettings {
    /// Only the host may play, pause or seek.
    pub host_only_controls: bool,
    /// Pause playback for everyone when a participant joins or leaves.
    pub pause_on_join_leave: bool,
}

impl Default for RoomSettings {
    fn default() -> Self {
        Self { host_only_controls: false, pause_on_join_leave: true }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ItemInfo {
    pub id: Uuid,
    pub library_id: Uuid,
    /// The podcast episode this room plays (an ABS episode id), or None for a
    /// book. For an episode, `title` is the episode's and `author` the podcast's.
    #[serde(default)]
    pub episode_id: Option<String>,
    pub title: String,
    pub author: String,
}

/// True for something shaped like an ABS id: a UUID (current ABS) or an old
/// "li_..."/"ep_..." id. A room's ids come from its host and end up in every
/// guest's relay calls (`api/items/<id>/play/<episode id>`), so only plain id
/// characters pass: no `/`, `.` or `%` that could point a guest's own token
/// at some other ABS path.
pub fn is_abs_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Serialize, Clone)]
pub struct ParticipantInfo {
    pub name: String,
    pub is_host: bool,
    /// Connection dropped, seat held ("reconnecting…" on the page).
    pub away: bool,
}

// ABS API response types
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsLoginResponse {
    pub user: AbsUser,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsUser {
    pub id: String,
    pub username: String,
    pub token: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AbsMeResponse {
    pub id: String,
    pub username: String,
}

/// One entry of ABS's admin-only GET /api/users.
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AbsUserSummary {
    pub id: String,
    pub username: String,
    /// "root", "admin", "user" or "guest".
    #[serde(rename = "type")]
    pub user_type: String,
    pub is_active: bool,
}

/// An ABS API key as listed by GET /api/api-keys (the secret itself is never listed).
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AbsApiKey {
    pub id: String,
    pub name: String,
    pub user_id: Option<String>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The reply to POST /api/api-keys: the only time ABS shows the key's secret.
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AbsApiKeyCreated {
    pub id: String,
    /// The secret, a JWT that works as a Bearer token.
    pub api_key: String,
}

/// `GET /api/items/:id?expanded=1&include=progress[&episode=<id>]` — only the
/// fields a room needs
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsItemResponse {
    pub id: Uuid,
    pub library_id: Uuid,
    pub media: AbsItemMedia,
    /// The requesting user's progress (on the episode, when `episode=` was
    /// asked for); absent/null if they never started it
    #[serde(default)]
    pub user_media_progress: Option<AbsMediaProgress>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsMediaProgress {
    #[serde(default)]
    pub current_time: f64,
    #[serde(default)]
    pub is_finished: bool,
}

impl AbsItemResponse {
    /// Where ABS would start this user's playback session (PlaybackSessionManager:
    /// a finished item restarts from 0)
    pub fn start_position(&self) -> f64 {
        match &self.user_media_progress {
            Some(p) if !p.is_finished => p.current_time,
            _ => 0.0,
        }
    }

    /// The room's item: the book, or one episode of this podcast. None when
    /// `episode_id` is not one of the item's episodes (made up, or deleted).
    pub fn into_item(self, episode_id: Option<&str>) -> Option<ItemInfo> {
        let AbsItemMedia { metadata, episodes } = self.media;
        let author = metadata.author_name.or(metadata.author).unwrap_or_default();
        let (episode_id, title) = match episode_id {
            None => (None, metadata.title),
            Some(want) => {
                let ep = episodes.into_iter().find(|e| e.id == want)?;
                (Some(ep.id), ep.title)
            }
        };
        Some(ItemInfo {
            id: self.id,
            library_id: self.library_id,
            episode_id,
            title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled".into()),
            author,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct AbsItemMedia {
    pub metadata: AbsItemMetadata,
    /// Podcasts only (a book has none): lets a room's episode be checked and named.
    #[serde(default)]
    pub episodes: Vec<AbsEpisodeSummary>,
}

#[derive(Debug, Deserialize)]
pub struct AbsEpisodeSummary {
    pub id: String,
    pub title: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbsItemMetadata {
    pub title: Option<String>,
    /// Books
    pub author_name: Option<String>,
    /// Podcasts
    pub author: Option<String>,
}

impl From<AbsItemResponse> for ItemInfo {
    fn from(r: AbsItemResponse) -> Self {
        let (id, library_id) = (r.id, r.library_id);
        r.into_item(None).unwrap_or(ItemInfo {
            id,
            library_id,
            episode_id: None,
            title: "Untitled".into(),
            author: String::new(),
        })
    }
}

pub type RoomId = String;
pub type ParticipantId = Uuid;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_message_join_deserializes() {
        let json = r#"{"type":"join","room_id":"abc123","abs_token":"tok"}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::Join { room_id: Some(_), .. }));
    }

    #[test]
    fn client_message_create_room_deserializes() {
        let json = r#"{"type":"create_room","room_id":"abcd1234","abs_token":"t","item_id":"09c4e9ef-c12a-432c-b92f-88cc47add86a"}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::CreateRoom { settings, .. } if settings == RoomSettings::default()));
    }

    #[test]
    fn client_message_create_room_with_settings_deserializes() {
        let json = r#"{"type":"create_room","room_id":"abcd1234","abs_token":"t","item_id":"09c4e9ef-c12a-432c-b92f-88cc47add86a","settings":{"host_only_controls":true,"pause_on_join_leave":false}}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::CreateRoom { settings, .. }
            if settings.host_only_controls && !settings.pause_on_join_leave));
    }

    #[test]
    fn client_message_update_settings_deserializes() {
        let json = r#"{"type":"update_settings","settings":{"host_only_controls":true}}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::UpdateSettings { settings }
            if settings.host_only_controls && settings.pause_on_join_leave));
    }

    #[test]
    fn client_message_ping_deserializes() {
        let json = r#"{"type":"ping","sent_at":1234567890}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::Ping { sent_at: 1234567890 }));
    }

    #[test]
    fn server_message_pong_serializes() {
        let msg = ServerMessage::Pong { sent_at: 42 };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"pong""#));
        assert!(json.contains(r#""sent_at":42"#));
    }

    #[test]
    fn server_message_play_serializes() {
        let msg = ServerMessage::Play { position: 123.4, host_time: 1000, sender_name: "Alice".into() };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"play""#));
        assert!(json.contains(r#""position":123.4"#));
    }

    #[test]
    fn server_message_error_serializes() {
        let msg = ServerMessage::Error { message: "oops".into() };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"error""#));
        assert!(json.contains(r#""message":"oops""#));
    }

    #[test]
    fn server_message_auth_failed_serializes() {
        let msg = ServerMessage::AuthFailed { message: "again".into() };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"auth_failed""#));
    }

    #[test]
    fn client_message_leave_deserializes() {
        let msg: ClientMessage = serde_json::from_str(r#"{"type":"leave"}"#).unwrap();
        assert!(matches!(msg, ClientMessage::Leave));
    }

    #[test]
    fn server_messages_for_held_seats_serialize() {
        let away = serde_json::to_value(ServerMessage::ParticipantAway { name: "Bob".into() }).unwrap();
        assert_eq!(away, serde_json::json!({"type": "participant_away", "name": "Bob"}));
        let back = serde_json::to_value(ServerMessage::ParticipantBack { name: "Bob".into() }).unwrap();
        assert_eq!(back, serde_json::json!({"type": "participant_back", "name": "Bob"}));
        let replaced = serde_json::to_value(ServerMessage::Replaced { message: "x".into() }).unwrap();
        assert_eq!(replaced["type"], "replaced");
        let missing = serde_json::to_value(ServerMessage::RoomNotFound { message: "x".into() }).unwrap();
        assert_eq!(missing["type"], "room_not_found");
        let info = serde_json::to_value(ParticipantInfo { name: "Bob".into(), is_host: false, away: true }).unwrap();
        assert_eq!(info, serde_json::json!({"name": "Bob", "is_host": false, "away": true}));
    }

    #[test]
    fn item_info_roundtrips() {
        let item = ItemInfo { id: Uuid::new_v4(), library_id: Uuid::new_v4(), episode_id: None, title: "T".into(), author: "A".into() };
        let json = serde_json::to_string(&item).unwrap();
        let back: ItemInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, item.id);
        assert_eq!(back.title, "T");
        assert_eq!(back.episode_id, None);
    }

    #[test]
    fn create_room_without_episode_is_a_book() {
        let json = r#"{"type":"create_room","room_id":"abcd1234","abs_token":"t","item_id":"09c4e9ef-c12a-432c-b92f-88cc47add86a"}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        assert!(matches!(msg, ClientMessage::CreateRoom { episode_id: None, .. }));
    }

    #[test]
    fn create_room_with_episode_deserializes() {
        let json = r#"{"type":"create_room","room_id":"abcd1234","abs_token":"t","item_id":"09c4e9ef-c12a-432c-b92f-88cc47add86a","episode_id":"ep_1"}"#;
        let msg: ClientMessage = serde_json::from_str(json).unwrap();
        match msg {
            ClientMessage::CreateRoom { episode_id, .. } => assert_eq!(episode_id.as_deref(), Some("ep_1")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn abs_ids_accept_uuids_and_old_ids_only() {
        assert!(is_abs_id("0b1c2d3e-aaaa-4bbb-8ccc-1234567890ab"));
        assert!(is_abs_id("li_8gch9ve09orgn4fdz8"));
        assert!(is_abs_id("ep_lh6ko39pumnrma3dhv"));
        let too_long = "x".repeat(65);
        for bad in ["", "..", "a/b", "a.b", "%2e%2e", "a b", "a?b", too_long.as_str()] {
            assert!(!is_abs_id(bad), "{bad:?} should be refused");
        }
    }

    fn create_room_json(item_id: &str) -> String {
        format!(r#"{{"type":"create_room","room_id":"abcd1234","abs_token":"t","item_id":"{item_id}"}}"#)
    }

    #[test]
    fn create_room_rejects_non_uuid_item_ids() {
        for bad in [
            "item1",
            "..",
            "..%2Fbackups%2F09c4e9ef-c12a-432c-b92f-88cc47add86a%2Fapply",
            "09c4e9ef-c12a-432c-b92f-88cc47add86a/../../users",
            "09c4e9ef-c12a-432c-b92f-88cc47add86a%2F..",
            "li_abc123",
            "",
        ] {
            assert!(serde_json::from_str::<ClientMessage>(&create_room_json(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn create_room_item_id_is_reserialized_canonically() {
        // Uuid also parses braced/urn/uppercase forms; what we send on is always plain hyphenated
        for alt in ["{09C4E9EF-C12A-432C-B92F-88CC47ADD86A}", "urn:uuid:09c4e9ef-c12a-432c-b92f-88cc47add86a", "09c4e9efc12a432cb92f88cc47add86a"] {
            let msg: ClientMessage = serde_json::from_str(&create_room_json(alt)).unwrap();
            let ClientMessage::CreateRoom { item_id, .. } = msg else { panic!() };
            assert_eq!(serde_json::to_value(item_id).unwrap(), "09c4e9ef-c12a-432c-b92f-88cc47add86a", "{alt}");
        }
    }

    #[test]
    fn abs_item_maps_book_and_podcast_metadata() {
        let book = r#"{"id":"09c4e9ef-c12a-432c-b92f-88cc47add86a","libraryId":"7f6a2b1c-3d4e-4f50-8a9b-0c1d2e3f4a5b","mediaType":"book",
            "media":{"metadata":{"title":"Dune","authorName":"Frank Herbert","authors":[{"id":"x","name":"Frank Herbert"}]},"chapters":[]}}"#;
        let item: ItemInfo = serde_json::from_str::<AbsItemResponse>(book).unwrap().into();
        assert_eq!((item.title.as_str(), item.author.as_str()), ("Dune", "Frank Herbert"));
        assert_eq!(item.library_id.to_string(), "7f6a2b1c-3d4e-4f50-8a9b-0c1d2e3f4a5b");

        let podcast = r#"{"id":"09c4e9ef-c12a-432c-b92f-88cc47add86a","libraryId":"7f6a2b1c-3d4e-4f50-8a9b-0c1d2e3f4a5b","mediaType":"podcast",
            "media":{"metadata":{"title":"","author":"Some Network"}}}"#;
        let item: ItemInfo = serde_json::from_str::<AbsItemResponse>(podcast).unwrap().into();
        assert_eq!((item.title.as_str(), item.author.as_str()), ("Untitled", "Some Network"));
    }

    #[test]
    fn abs_item_start_position_follows_abs_session_rules() {
        let with = |progress: &str| {
            let json = format!(r#"{{"id":"09c4e9ef-c12a-432c-b92f-88cc47add86a","libraryId":"7f6a2b1c-3d4e-4f50-8a9b-0c1d2e3f4a5b",
                "media":{{"metadata":{{"title":"T"}}}}{progress}}}"#);
            serde_json::from_str::<AbsItemResponse>(&json).unwrap().start_position()
        };
        assert_eq!(with(r#","userMediaProgress":{"currentTime":512.25,"isFinished":false}"#), 512.25);
        assert_eq!(with(r#","userMediaProgress":{"currentTime":9000,"isFinished":true}"#), 0.0);
        assert_eq!(with(r#","userMediaProgress":null"#), 0.0);
        assert_eq!(with(""), 0.0);
    }
}
