# abs-party

Listen to an audiobook, or a podcast episode, together on a shared [Audiobookshelf](https://www.audiobookshelf.org/) instance. One person (the host) opens a room with a book or an episode, others join by link or room code, and playback stays in sync for everyone. Books with chapters get a chapter list to jump around in.

This fork adds SAML single sign-on, podcast episodes, chapters, and rooms that survive phones dropping their connection. See [Podcast libraries](#podcast-libraries), [Phones and dropped connections](#phones-and-dropped-connections) and [SAML sign-in](#saml-sign-in).

## Running

### Docker

```sh
docker run -d --name abs-party --restart unless-stopped -p 3456:3456 \
  -e ABS_BASE_URL=https://abs.example.com \
  0xpr03/abs-party:latest
```

Or with compose:

```yaml
services:
  abs-party:
    image: 0xpr03/abs-party:latest
    ports:
      - "3456:3456"
    environment:
      - ABS_BASE_URL=https://abs.example.com
    restart: unless-stopped
```

- Open `http://<host>:3456`, behind your HTTPS reverse proxy.
- Images: `0xpr03/abs-party` (Docker Hub), `ghcr.io/0xpr03/abs-party`; amd64 + arm64.
- Tags: `latest` (main), `<version>` (releases), `sha-<commit>`.
- Those images are upstream's and don't have this fork's additions. Build this fork from source (below).

### Configuration

| Variable | Default | |
|---|---|---|
| `ABS_BASE_URL` | `http://localhost:13378` | Your ABS instance, no trailing slash (**required**) |
| `BIND` / `PORT` | `0.0.0.0:3456` | Listen address, or just the port |
| `STATIC_DIR` | `./static` | Built SPA |
| `RUST_LOG` | | e.g. `abs_party=info` |
| `CORS_ORIGIN` | | Only if the SPA is served from a different origin |
| `SEAT_HOLD_SECS` | `120` | How long a dropped connection's seat is held for the person to come back. `0`: a dropped connection leaves the room at once |
| `ROOM_HOLD_MINUTES` | `30` | How long a room nobody is in is kept before it closes. `0`: it closes as soon as it is empty |
| `SYNC_INTERVAL_SECS` | `10` | How often a playing room sends everyone its position, so pages that drifted catch up (see [Staying in step](#staying-in-step)). `0`: never |
| `LOCAL_LOGIN` | `1` | `0` turns off the ABS username/password and API key sign-in. Needs SAML configured |
| `SAML_IDP_METADATA_URL` / `SAML_IDP_METADATA_FILE` | | IdP metadata. Setting either one turns on SAML sign-in |
| `PUBLIC_URL` | | With SAML: public `https://` URL of this server, no trailing slash |
| `ABS_ADMIN_API_KEY` / `ABS_ADMIN_API_KEY_FILE` | | With SAML: API key of an ABS admin user, used to mint per-user keys |
| `SAML_USERNAME_ATTRIBUTE` | Authentik's username attribute | SAML attribute holding the ABS username, or `NameID` |
| `SAML_SP_ENTITY_ID` | `$PUBLIC_URL/auth/saml/metadata` | SP entity ID; the IdP's audience must match it |
| `SSO_KEY_TTL_HOURS` | `2160` (90 days) | Lifetime of the ABS key minted for each SAML sign-in. The page swaps it for a fresh one on any day it is used, so only a sign-in left unused this long runs out |
| `SAML_LOGIN_LABEL` | `Sign in with single sign-on` | Text of the sign-in button |
| `BYPASS_AUTH` | `0` | Tests only, never in production |

Copy `abs-party.env.example` and edit it before deploying.

### From source

Development:

```sh
cd server && cargo run                    # Rust 1.85+
cd client && npm install && npm run dev   # http://localhost:5173, proxies /api and /ws to :3456
```

Tests: `cargo test` in `server/`, `npm test` in `client/`.

The server links libxml2, xmlsec1 (OpenSSL backend) and libltdl for SAML, and needs libclang to build; on Debian: `apt install pkg-config libclang-dev libxml2-dev libxmlsec1-dev libssl-dev libltdl-dev`. The Dockerfile does this.

Docker image from source (`docker-compose.yml` builds locally; set `ABS_BASE_URL` in `.env`):

```sh
docker compose up -d --build
```

lima/nerdctl (`down` is required, `up` alone keeps the old container):

```sh
lima nerdctl compose down
lima nerdctl compose build --no-cache
lima nerdctl compose up -d
```

systemd: build `server/` (`cargo build --release`) and `client/` (`npm run build`, outputs to `server/static`), copy both to `/opt/abs-party`, then:

```sh
sudo useradd -r -s /sbin/nologin abs-party
sudo mkdir -p /etc/abs-party
sudo cp abs-party.env.example /etc/abs-party/env   # edit ABS_BASE_URL
sudo cp abs-party.service /etc/systemd/system/
sudo systemctl enable --now abs-party
```

## How it works

- **Log in with your ABS account.** The party server forwards the login to ABS, or signs you in through SAML; there are no separate accounts.
- **Everyone streams from ABS themselves.** Each listener has their own ABS playback session, so progress is saved to their own account. The party server never touches audio.
- **The party server is a sync bus.** A WebSocket per listener relays play/pause/seek; play waits until everyone has buffered, and each listener corrects itself if it drifts more than 2.5s from the room.
- **ABS API calls go through a reverse proxy** (`/api/abs-proxy/*`) to avoid CORS. Only an allowlist of read and playback-session endpoints is forwarded.
- **Safety bookmarks:** when you open a room, your own ABS position is saved as a bookmark (`pre_party_<datetime>`); clicking Leave saves another (`leave_<datetime>`). The room sidebar lists your bookmarks for the book; clicking one seeks everyone there.
- **Who controls playback:** by default *everyone* in the room can play, pause and seek, and it applies to all listeners. The host can restrict this to themselves.
- **The host** is whoever created the room. If they leave or lose their connection, the longest-present listener becomes host until the person who opened the room is back; they get host back.
- **Room settings** (only the host can change them; set when creating the room, toggleable in the room; your last choice is remembered for your next room):

  | Setting | Default | |
  |---|---|---|
  | Only host controls playback | off | Guests can't play, pause or seek |
  | Pause on join / leave | on | A join pauses everyone until the newcomer has loaded and buffered, then playback resumes on its own. A leave pauses. When off, playback continues and newcomers catch up on their own |
- **Rooms live in memory.** A room nobody is in is kept for 30 minutes, then closes. No database.
- **Invite links work signed out.** A link opened while signed out goes to the sign-in page ("Sign in to join the room you were invited to") and, once signed in, straight on to the room. The same happens when a stored sign-in has stopped working: the page checks it when it loads, and again when it joins a room, and if ABS refuses it the page signs out, says so, and returns to the room after the new sign-in.

Stack: Rust (axum) server that also serves the Vue 3 SPA. See [ARCHITECTURE.md](ARCHITECTURE.md) for internals.

## Podcast libraries

In a podcast library the host picks one **episode**, and the room plays that episode (ABS's `POST /api/items/:id/play/:episodeId`). Two ways to find it:

- **All podcasts**: the library's podcasts (sort by title or date added, search by title). Pick one to see its episodes, newest first, marked `Finished` or with how much you've played, and filter them by title.
- **Latest episodes**: the newest episodes across every podcast in the library, like ABS's own podcast home page. ABS leaves out episodes you've finished.

ABS keeps progress per episode, so each listener's progress for that episode is saved as usual, and a new room starts at the host's progress in that episode. The server checks the episode is one of the podcast's and takes its title from ABS.

**Bookmarks in an episode room.** ABS bookmarks belong to a library item and have no episode field, and a whole podcast is one library item. So an episode room saves its bookmarks (`pre_party_…`, `leave_…` and your own) on the podcast with the episode's title in front, `[Episode title] my note`, and lists only the ones named for its own episode. Two limits follow from how ABS stores them: no bookmark is saved at exactly 0:00 in an episode (ABS treats two bookmarks on one item at the same second as one, and every episode starts at 0:00), and two episodes of one podcast with the very same title share their bookmarks. ABS's own web player hides bookmarks for podcasts, so look for them in the party room.

## Chapters

When the book (or episode) has two or more chapters, the room shows the chapter playing, ⏮ / ⏭ buttons beside -10s / +10s, and a list of all chapters with the current one marked. Picking a chapter seeks there and takes the room along, the same as dragging the progress bar. ⏮ goes back to the start of the chapter playing, or to the chapter before when pressed in the first 3 seconds of one. The chapters come from the ABS playback session (`chapters` in `POST /api/items/:id/play`), so they are whatever ABS shows for the book.

## Phones and dropped connections

Phones close the connection whenever the browser goes to the background, for example to answer a text. So a dropped connection doesn't count as leaving:

- **Your seat is held** for 2 minutes (`SEAT_HOLD_SECS`). The others see you as "reconnecting…" and keep listening; nothing pauses. When your page comes back it takes the seat back, host role included, and catches up with the room. If nobody else stayed connected, the room catches up with your page instead (it may have kept playing in the background).
- **A room nobody is in is kept** for 30 minutes (`ROOM_HOLD_MINUTES`), so its link still works. Whoever walks in runs it until the person who opened it is back; they get host back.
- **The same person opening the room again** (a second tab, another device, a link tapped twice) moves their seat to the newest page. The older page says so, goes quiet and stops reconnecting; its "Use this page" button takes the seat back.
- A guest who opens the link before the host's page has opened the room sees "Waiting for the host to open the room…" and gets in once it's there.
- **Leave** gives the seat up at once, and closes the room if you were the last one in.

The page reconnects when you come back to it, and it opens a fresh connection when the old one stops answering pings for 15 seconds. That happens when a phone moves between Wi-Fi and mobile data and the browser hasn't noticed the old connection is dead.

If Audiobookshelf can't be reached for a moment when a page joins or comes back (it's restarting, or the server's DNS hiccups), the page says "Audiobookshelf could not be reached. Trying again…" and asks again after 5, 10, 20, then every 30 seconds, until it gets in. Your sign-in is kept. The server gives each of those checks 10 seconds before it counts Audiobookshelf as unreachable. The same goes for the host's page reopening its room, when the server has to look the book up in ABS again.

On a phone, "Keep screen on" (in the room's sidebar, on by default there) keeps the browser from being put to sleep, which is what drops the connection in the first place.

## Staying in step

Play, pause and seek line everyone up. Each page also keeps a clock of where the room should be and checks itself against it every 2 seconds; a page more than 2.5 seconds off seeks there and notes "Desync detected — correcting…". That catches a phone that stalled on a slow connection or lost time moving on to the book's next audio file. A page whose audio is paused (between two files, at the end of the book, or paused from the phone's lock screen) is left alone.

So that clock can't wander off on its own, the server tells every playing room where its own clock says the book is, every 10 seconds (`SYNC_INTERVAL_SECS`), and each page resets its clock to that. A page that missed a message, or whose timers the phone slowed down, still ends up where the others are.

A page that joins or comes back plays at the room's speed, and keeps it across a multi-file book's file changes.

## Security notes

All ABS REST calls from the browser go through the `/api/abs-proxy/*` route on the party server rather than directly to ABS. This avoids CORS issues and lets the server enforce an allowlist of permitted endpoints: its route table (`server/src/proxy.rs`) is the allowlist, and every path segment must be letters, digits, `-` or `_`, so `..` and percent-encoded tricks such as `%252e%252e` are refused. ABS's `GET /api/me/progress/:id/remove-from-continue-listening` changes your shelf despite being a GET; it looks like an episode's progress to the route table, so it is refused by name.

A room's item and episode ids come from its host and end up in every guest's relay calls. So `create_room` takes only a UUID for the item, only a plain ABS id (letters, digits, `-` and `_`, up to 64 characters) for the episode, and only an episode ABS lists for that podcast. The title, author and start position come from ABS, never from the page.

Display names are taken from the ABS username and cannot be overridden. A room holds one seat per ABS username: joining again as the same user takes that seat over (see above), since ABS has already vouched that it is the same person.

## SAML sign-in

Optional single sign-on through a SAML identity provider, written for
[Authentik](https://goauthentik.io/); any SAML 2.0 IdP that signs its assertions
should work. The test suite runs the full flow against a signing test IdP and a mock
ABS.

### How SAML sign-in works

Listeners still need their own ABS account, and each one still streams from and
saves progress to that account. SAML only replaces typing the ABS password:

1. **Sign in** sends the browser to the IdP with a SAML AuthnRequest (HTTP-Redirect).
2. The IdP posts a signed response back to `/auth/saml/acs`. The server checks the
   signature against the IdP metadata's certificate, plus the audience, recipient,
   time window and `InResponseTo`. A short-lived HttpOnly cookie ties the response to
   the browser that started the sign-in, and each request ID is accepted only once.
3. The server finds the ABS user with the same username (case-insensitive, like ABS)
   and, using the admin API key, mints an ABS API key for that user
   (`POST /api/api-keys`, named `abs-party-sso:<user>:<time>`, expires after
   `SSO_KEY_TTL_HOURS`, 90 days by default).
4. The browser gets that key through a single-use code (`/?sso=<code>`, valid 60 s),
   so the key itself never shows up in a URL. From there on it works exactly like a
   token from the password sign-in.
5. **Staying signed in.** Each time the page loads it calls
   `POST /api/auth/sso/renew`. Once a key has used up a day of its life (half of it,
   for lifetimes under two days), the server checks the ABS user again (still there,
   still enabled, not root) and mints a fresh key with the full lifetime. The key it
   replaces is not deleted then, because another tab may be playing a room with it;
   it is deleted at the next renewal. So a browser holds at most two keys, and a
   sign-in only runs out if it goes unused for the whole lifetime.
6. **Logout** deletes both keys from ABS. Keys left behind expire on their own, and
   expired `abs-party-sso:` keys are deleted on later sign-ins.

Refused: users with no matching ABS account (the server never creates ABS users),
disabled ABS users, and the ABS **root** user (an SSO path to root would turn the IdP
account into the root key).

**Removing someone's access.** A renewal checks the ABS user, not the IdP: taking
someone out of the Authentik application stops new sign-ins but not a sign-in they
already have. To cut someone off now, disable their ABS user (their keys stop working
and are no longer renewed), or delete their `abs-party-sso:` keys in ABS under
*Settings → API Keys*.

### Security trade-off

Without SAML this server holds no credentials. **With SAML it holds an ABS admin API
key**, so a compromise of this server is a compromise of ABS. Use a dedicated ABS
user of type *admin* (not root), keep the key in a file (`ABS_ADMIN_API_KEY_FILE`),
and keep this server patched.

The server refuses to start if the IdP metadata has no signing certificate: the SAML
library skips signature checks entirely without one. It accepts RSA or ECDSA
signatures with SHA-256/384/512 only, so SHA-1 is refused.

### Setup with Authentik

1. **ABS:** create a user of type *admin* for the party server (e.g. `abs-party`) and
   an API key for it (*Settings → API Keys*, ABS 2.26 or later). Every listener needs
   an ABS user whose username equals their Authentik username.
2. **Authentik:** *Applications → Providers → Create → SAML Provider*:
   - **ACS URL:** `https://party.example.com/auth/saml/acs`
   - **Service Provider Binding:** Post
   - **Audience:** `https://party.example.com/auth/saml/metadata` (must equal `SAML_SP_ENTITY_ID`)
   - **Signing Certificate:** any certificate, with **Sign assertions** on
   - **Digest / Signature algorithm:** SHA256 / RSA-SHA256 (the defaults)
   - Property mappings: keep the default *authentik default SAML Mapping: Username*,
     which sends `http://schemas.goauthentik.io/2021/02/saml/username`.

   Then create an application for the provider and bind the users or group allowed in.
   Or import this server's metadata from `https://party.example.com/auth/saml/metadata`.
3. **Party server:** set `SAML_IDP_METADATA_URL` to the provider's metadata URL
   (*Download metadata* on the provider page, or
   `https://auth.example.com/api/v3/providers/saml/<id>/metadata/?download`),
   plus `PUBLIC_URL` and `ABS_ADMIN_API_KEY_FILE`. The metadata is read once at
   startup, so restart the server after rotating the Authentik certificate.
4. Once SSO works, `LOCAL_LOGIN=0` hides the password form.
