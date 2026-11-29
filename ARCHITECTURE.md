# Architecture

## Layout

```
server/src/
  lib.rs         route table, login/config handlers
  config.rs      environment variables (holds, sync interval, SAML)
  proxy.rs       ABS REST proxy; its route table is the allowlist
  saml.rs        SAML sign-in: AuthnRequest, ACS, per-user ABS keys, renew/logout
  abs_client.rs  ABS calls the server makes itself (/api/me, item lookup, API keys)
  ws_handler.rs  per-connection WebSocket loop
  hub.rs         room registry, play/pause/seek/settings, held seats, sync ticker
  room.rs        Room state, host transfer, broadcast
  models.rs      WebSocket message types, RoomSettings
client/src/
  views/         Home (login), BookPicker (create room), Room (player)
  composables/   useAbsPlayer (hls.js / direct play), useWebSocket, useSyncEngine
  api/abs.js     ABS REST calls via /api/abs-proxy
  utils/roomSettings.js  last-used room settings (localStorage)
  utils/roomClock.js     where the room should be now (drift checks)
  utils/roomSync.js      lead or follow after a reconnect; participant events
  utils/episodes.js, bookmarks.js, chapters.js  podcast episodes, episode bookmarks, chapters
```

## HTTP routes

| Route | |
|---|---|
| `GET /ws` | WebSocket |
| `POST /api/abs/login` | Username/password login, forwarded to ABS (off with `LOCAL_LOGIN=0`) |
| `POST /api/abs/validate-key` | Validate an ABS API key via `/api/me` (not used by the UI; off with `LOCAL_LOGIN=0`) |
| `/api/abs-proxy/api/...` | ABS REST proxy. Only the routes in `proxy.rs` (others 403, wrong method 405); every segment must be `[A-Za-z0-9_-]+` |
| `GET /auth/saml/login`, `POST /auth/saml/acs`, `GET /auth/saml/metadata` | SAML sign-in (only when configured) |
| `POST /api/auth/sso/redeem`, `/renew`, `/logout` | Swap the single-use code for the ABS key; renew it; delete it (SAML only) |
| `GET /api/config` | `{ abs_base_url, local_login, saml_login, saml_login_label }` (runtime config for the SPA) |
| `GET /health` | |
| `*` | SPA, falls back to `index.html` |

Podcast routes in the proxy: `GET api/libraries/<id>/recent-episodes`, `POST api/items/<id>/play/<episode>`, `GET api/me/progress/<id>/<episode>` (but not `.../remove-from-continue-listening`, a GET that changes the user's shelf).

Covers go through the proxy too: `GET api/items/<id>/cover` is the one path allowed without a Bearer token (ABS serves covers unauthenticated and `<img>` can't send headers); no token is ever forwarded for it. Audio is loaded straight from ABS: HLS (`/hls/...`, no auth) or direct-play files with `?token=`.

## Sync model

- The server keeps the authoritative `position`, `playing` and `speed` for each room and extrapolates the position while playing.
- **Play is two-phase (ready-check):** a `play_intent` makes everyone pause, seek and buffer; each client replies `ready` once its session is open and the audio has data (`utils/playable.js`, 20s fallback); once all have replied, the server broadcasts `play`.
- **Drift correction:** each client keeps a room clock (`utils/roomClock.js`) from `room_state`/`play`/`pause`/`seek`/`speed`, and every 2s hard-seeks if it is more than 2.5s off. While a room plays (and no ready-check is pending) the server also sends everyone its own position every `SYNC_INTERVAL_SECS` (10s; `hub.rs` `run_sync_ticker`); the client resets its clock to that plus half the round trip and checks at once. A page whose audio is paused, or a position past the end, is left alone.
- **Speed:** `room_state` carries the room's speed and the client applies it (also as `defaultPlaybackRate`, so a multi-file book keeps it across file loads).
- **Autoplay:** a browser may refuse `play()` without a user gesture (e.g. a guest opened the invite link directly). The player sets `blocked` and the room shows a "tap to listen along" button that resumes locally only.
- `pause`/`seek` are applied immediately and sent to everyone except the sender. A `seek` (or `pause`) while a ready-check is pending cancels that play; the play button has to be pressed again.
- **Host** = room creator (the room's `owner`); on leave or a drop, host passes to the next connected participant in join order (`host_changed`), and goes back to the owner when they return.
- **Held seats:** a connection that closes without `leave` keeps its seat for `SEAT_HOLD_SECS` (`participant_away`; `participant_back` when the same ABS user returns). An away seat gets no broadcasts, can't steer the room, and isn't waited for by a ready-check. An empty room is kept for `ROOM_HOLD_MINUTES`. The same ABS user joining again takes the seat over; the old connection gets `replaced`.
- **Permissions:**

  | Message | Who may send |
  |---|---|
  | `play_intent`, `pause`, `seek` | anyone; host only if `host_only_controls` (others get `control_denied` and snap back) |
  | `ready` | anyone (part of the play handshake) |
  | `update_settings` | host only (silently ignored otherwise) |
  | `speed` | host only (protocol only — no UI yet) |

- `RoomSettings.pause_on_join_leave`:
  - on: a join while playing becomes a ready-check including the newcomer (`play_intent` with `joined: true`), so everyone waits for them to load and then resumes together. A join during a pending ready-check adds the newcomer to it. A leave while playing pauses.
  - off: joins and leaves don't touch playback; a newcomer follows the room clock.
  - Either way, a leaver is dropped from a pending ready-check so it can't block play.

## WebSocket protocol

JSON with a `type` field.

Client → server:

```
create_room      { room_id, abs_token, item_id, episode_id?, settings? }  // title/author/library looked up from ABS
join             { room_id, abs_token }
leave            {}                             // give the seat up now (a drop holds it)
play_intent      { position }
ready            {}
pause            { position }
seek             { position }
speed            { rate }                       // host only, 0.25–4.0, no UI yet
update_settings  { settings }                   // host only
ping             { sent_at }
```

`create_room` for an ID that already exists joins that room instead, and the existing settings stay.

`create_room` loads the item with the host's token (`GET /api/items/<id>?expanded=1&include=progress`, plus `&episode=<id>` for a podcast episode), so the title, author, library and a new room's start position (the host's progress; 0 if finished, like ABS) are ABS's, and a host can't open a room for an item they can't access (ABS 403/404 → `error`). An episode must be in the podcast's episode list (`error` otherwise); the room's title is then the episode's and the author the podcast's. When ABS can't be reached at all the answer is `unavailable`, not `error`, so the host's page asks again.

Input checks: `room_id` is exactly 8 letters/digits; `episode_id` must be a plain ABS id (letters, digits, `-`, `_`, up to 64); `item_id` must be a UUID (reserialized canonically, since it ends up in every guest's proxied ABS URLs); title/author are clipped to 300 chars; positions must be finite and ≥ 0; WebSocket messages over 64 KiB close the connection.

Server → client:

```
room_state         { room_id, item{id,library_id,episode_id,title,author}, position, playing, speed, participants[{name,is_host,away}], settings }
play_intent        { position, sender_name, joined? }  // joined: sync-pause for a newcomer, resumes automatically
play               { position, host_time, sender_name }
pause              { position, sender_name }
seek               { position, sender_name }
speed              { rate, sender_name }
settings_changed   { settings }
control_denied     { position, playing }       // only to the rejected sender
participant_joined { name }
participant_left   { name }
participant_away   { name }                    // connection dropped, seat held
participant_back   { name }
host_changed       { name }
sync               { position }                // playing room's position, every SYNC_INTERVAL_SECS
replaced           { message }                 // the same user took this seat on another page
room_not_found     { message }                 // not open (yet): a guest page asks again
auth_failed        { message }                 // ABS refused the token: sign in again
unavailable        { message }                 // ABS couldn't be asked: the page asks again
pong               { sent_at }
error              { message }                 // client treats as fatal
```

`settings` = `{ host_only_controls: bool (false), pause_on_join_leave: bool (true) }`.
