<template>
  <div class="room-page">
    <!-- Error / loading states -->
    <div v-if="fatalError" class="fatal">
      <p>{{ fatalError }}</p>
      <div class="fatal-actions">
        <button @click="reload">Try again</button>
        <button @click="router.push('/')">Go home</button>
      </div>
    </div>

    <!-- The same person opened the room on another page or device, which has the seat now -->
    <div v-else-if="replacedHere" class="fatal replaced">
      <p>This room is open on another page or device, so this page left it.</p>
      <div class="fatal-actions">
        <button @click="useThisPage">Use this page</button>
        <button @click="router.push('/')">Go home</button>
      </div>
    </div>

    <template v-else>
      <!-- Header bar -->
      <div class="room-header">
        <div class="room-meta">
          <span class="room-title">{{ roomState.item?.title || 'Connecting…' }}</span>
          <span class="room-author">{{ roomState.item?.author }}</span>
        </div>
        <div class="room-code">
          Room: <strong>{{ roomId }}</strong>
          <button class="btn-copy" @click="copyLink" title="Copy invite link">📋</button>
        </div>
        <button class="btn-leave" @click="leaveRoom">Leave</button>
      </div>

      <!-- Main content: player + sidebar -->
      <div class="room-body">
        <!-- Player -->
        <div class="player-area">
          <div v-if="bookmarkSaved" class="notice">
            <template v-if="roomEpisodeLabel">
              ✅ Bookmark saved at your previous position in this episode — it's in the Bookmarks list here.
            </template>
            <template v-else>
              ✅ Bookmark saved at your previous position — you can restore it from the ABS bookmarks panel.
            </template>
          </div>
          <!-- Back in the room after a drop, but Audiobookshelf didn't answer: asking again -->
          <div v-if="absUnavailable && !preparing" class="notice warn">{{ absUnavailable }} Trying again…</div>
          <div v-if="preparing" class="status">{{ waitingForHost ? 'Waiting for the host to open the room…' : absUnavailable ? `${absUnavailable} Trying again…` : 'Opening playback session…' }}</div>

          <div v-else class="player">
            <!-- Cover -->
            <div class="cover-wrap">
              <img
                v-if="roomState.item?.id"
                :src="`/api/abs-proxy/api/items/${roomState.item.id}/cover`"
                class="cover"
                alt="cover"
              />
            </div>

            <!-- Progress bar -->
            <div class="progress-wrap">
              <span class="time">{{ fmt(player.currentTime.value) }}</span>
              <input
                type="range"
                class="progress"
                :value="player.currentTime.value"
                :max="player.duration.value || 1"
                step="1"
                :disabled="!canControl"
                @input="onSeek"
              />
              <span class="time">{{ fmt(player.duration.value) }}</span>
            </div>

            <!-- Chapter playing now (only when there are chapters to pick from) -->
            <div v-if="hasChapters" class="chapter-now">
              <span class="chapter-now-title">{{ currentChapter?.title || 'Before the first chapter' }}</span>
              <span v-if="currentChapter" class="chapter-now-count">{{ currentChapterIndex + 1 }} / {{ chapters.length }}</span>
            </div>

            <!-- Controls -->
            <div class="controls">
              <button v-if="hasChapters" class="ctrl-btn" title="Previous chapter" aria-label="Previous chapter"
                      :disabled="!canControl" @click="prevChapter">⏮</button>
              <button class="ctrl-btn" :disabled="!canControl" @click="skip(-10)">-10s</button>
              <button class="ctrl-btn play-btn" :class="{ buffering: buffering }" :disabled="!canControl" @click="togglePlay">
                {{ buffering ? '⏳' : player.isPlaying.value ? '⏸' : '▶' }}
              </button>
              <button class="ctrl-btn" :disabled="!canControl" @click="skip(10)">+10s</button>
              <button v-if="hasChapters" class="ctrl-btn" title="Next chapter" aria-label="Next chapter"
                      :disabled="!canControl || nextChapterAt === null" @click="nextChapter">⏭</button>
            </div>
            <div v-if="!canControl" class="locked-notice">🔒 Only the host can control playback</div>
            <div v-if="buffering" class="buffering-notice">Buffering…</div>
            <button v-if="player.blocked.value" class="btn-unblock" @click="resumeBlockedAudio">
              🔈 Your browser blocked audio. Tap to listen along
            </button>

            <div class="volume-row">
              <label class="volume-label">Vol
                <input
                  type="range"
                  class="volume-slider"
                  :value="player.volume.value"
                  min="0" max="1" step="0.05"
                  @input="e => player.setVolume(Number(e.target.value))"
                />
              </label>
            </div>

            <!-- Chapter list: pick one to jump there (for everyone, like any seek) -->
            <div v-if="hasChapters" class="chapters">
              <h3>Chapters</h3>
              <ol ref="chapterListEl" class="chapter-list">
                <li v-for="(c, i) in chapters" :key="c.id ?? i">
                  <button type="button" class="chapter-item"
                          :class="{ current: i === currentChapterIndex }"
                          :aria-current="i === currentChapterIndex ? 'true' : null"
                          @click="seekToChapter(c)">
                    <span class="chapter-title">{{ c.title }}</span>
                    <span class="chapter-time">{{ fmt(c.start) }}</span>
                  </button>
                </li>
              </ol>
            </div>
          </div>
        </div>

        <!-- Participants + Bookmarks sidebar -->
        <div class="sidebar">
          <h3>Listeners ({{ participants.length }})</h3>
          <ul class="participant-list">
            <li v-for="p in participants" :key="p.name" :class="{ host: p.is_host, away: p.away }">
              {{ p.name }}<span v-if="p.is_host" class="host-badge">host</span>
              <span v-if="p.away" class="away-badge">reconnecting…</span>
            </li>
          </ul>

          <div class="sidebar-divider"></div>

          <h3>Room settings</h3>
          <div class="room-settings">
            <label class="setting" :class="{ readonly: !isHost }">
              <input type="checkbox" :checked="roomSettings.host_only_controls" :disabled="!isHost"
                     @change="e => updateSetting('host_only_controls', e.target.checked)" />
              <span>Only host controls playback</span>
            </label>
            <label class="setting" :class="{ readonly: !isHost }">
              <input type="checkbox" :checked="roomSettings.pause_on_join_leave" :disabled="!isHost"
                     @change="e => updateSetting('pause_on_join_leave', e.target.checked)" />
              <span>Pause on join / leave</span>
            </label>
          </div>

          <div class="sidebar-divider"></div>

          <h3>This device</h3>
          <label class="setting" :class="{ readonly: !wakeLock.supported }">
            <input type="checkbox" :checked="keepAwake" :disabled="!wakeLock.supported"
                   @change="e => setKeepAwake(e.target.checked)" />
            <span>Keep screen on<template v-if="!wakeLock.supported"> (not supported by this browser)</template></span>
          </label>

          <div class="sidebar-divider"></div>

          <h3>Bookmarks</h3>
          <div class="bookmark-add">
            <input
              v-model="newBookmarkTitle"
              class="bookmark-input"
              placeholder="Title (optional)"
              @keyup.enter="addBookmark"
            />
            <button class="btn-bookmark-add" @click="addBookmark">Add</button>
          </div>
          <p v-if="bookmarkHint" class="bookmark-hint">{{ bookmarkHint }}</p>
          <ul class="bookmark-list">
            <li v-for="b in bookmarks" :key="b.time"
                class="bookmark-item"
                :class="{ 'bookmark-seekable': canControl }"
                @click="canControl && seekToBookmark(b)">
              <span class="bookmark-title">{{ b.title }}</span>
              <span class="bookmark-time">{{ fmt(b.time) }}</span>
            </li>
            <li v-if="bookmarks.length === 0" class="bookmark-empty">No bookmarks yet</li>
          </ul>
        </div>
      </div>

      <!-- Phones suspend pages that aren't on screen -->
      <div v-if="showMobileHint" class="hint-overlay">
        <div class="hint-card">
          <h3>Keep this page open</h3>
          <p>
            To save battery, your phone pauses pages that are in the background or behind a locked screen.
            Keep ABS Party open and the screen on, or you'll drop out of the room and stop hearing what the others do.
          </p>
          <p v-if="wakeLock.supported && keepAwake">
            "Keep screen on" is enabled while you're in a room. You can turn it off in the sidebar.
          </p>
          <label class="setting">
            <input type="checkbox" v-model="hintDontShowAgain" />
            <span>Don't show this again</span>
          </label>
          <button class="hint-ok" @click="closeMobileHint">Got it</button>
        </div>
      </div>

      <!-- Event log -->
      <div v-if="eventLog.length > 0" class="event-log">
        <div v-for="(e, i) in eventLog" :key="i" class="event-entry" :class="`event-${e.level}`">
          <span class="event-time">{{ e.time }}</span>
          <span class="event-msg">{{ e.message }}</span>
        </div>
      </div>
    </template>
  </div>
</template>

<script setup>
import { ref, reactive, computed, inject, onMounted, onUnmounted, watch, watchEffect, nextTick } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useWebSocket } from '../composables/useWebSocket.js'
import { useAbsPlayer } from '../composables/useAbsPlayer.js'
import { useSyncEngine } from '../composables/useSyncEngine.js'
import { getBookmarks, createBookmark } from '../api/abs.js'
import { useEventLog } from '../composables/useEventLog.js'
import { useAudioCues } from '../composables/useAudioCues.js'
import { useWakeLock } from '../composables/useWakeLock.js'
import { useMediaSession } from '../composables/useMediaSession.js'
import { shortenTitle } from '../utils/title.js'
import { episodeLabel, episodeBookmarkTitle, bookmarksForRoom, canBookmarkAt } from '../utils/bookmarks.js'
import { rememberRoom } from '../utils/session.js'
import { chapterIndexAt, prevChapterStart, nextChapterStart } from '../utils/chapters.js'
import { othersHere, shouldLead, applyParticipantEvent } from '../utils/roomSync.js'
import { createRoomClock } from '../utils/roomClock.js'
import { whenPlayable } from '../utils/playable.js'
import { DEFAULT_ROOM_SETTINGS, loadRoomSettings, saveRoomSettings, normalizeRoomSettings } from '../utils/roomSettings.js'
import { isMobileDevice, loadKeepAwake, saveKeepAwake, mobileHintDismissed, dismissMobileHint } from '../utils/device.js'

const route = useRoute()
const router = useRouter()
const auth = inject('auth')
const absBase = inject('ABS_BASE')
const signInExpired = inject('signInExpired')

const roomId = ref(route.params.id)
const isHostMode = route.query.host === 'true'  // constant: this tab intends to act as room creator
const displayName = computed(() => auth.username)

const fatalError = ref('')
// Another page or device of this same person took the seat (see 'replaced').
const replacedHere = ref(false)
// The room isn't open (yet, or any more): this guest page asks again.
const waitingForHost = ref(false)
const JOIN_RETRY_MS = 5000
let joinRetryTimer = null
// The server couldn't ask Audiobookshelf about our sign-in ('unavailable'):
// a blip on the server's side, so this page asks again, waiting a bit longer
// each time. Holds the message to show while it does; '' otherwise.
const absUnavailable = ref('')
const UNAVAILABLE_RETRY_MS = [5000, 10000, 20000, 30000] // then every 30 s
let unavailableRetries = 0
let unavailableTimer = null
const preparing = ref(true)
const bookmarkSaved = ref(false)
const buffering = ref(false)
const participants = ref([])
const bookmarks = ref([])
const newBookmarkTitle = ref('')
const bookmarkHint = ref('')
let bookmarkHintTimer = null
const roomState = reactive({ item: null })
const isHost = ref(isHostMode)
// '' in a book room; in a podcast room, the episode name its bookmarks carry.
const roomEpisodeLabel = computed(() => episodeLabel(roomState.item))
const roomSettings = reactive({ ...DEFAULT_ROOM_SETTINGS })
const canControl = computed(() => isHost.value || !roomSettings.host_only_controls)
// Where the room should be right now, per the server's last word (see utils/roomClock.js)
const clock = createRoomClock()
// True once our ABS session is open and we've seeked to the room — before that, sync
// messages only update `clock` and the open flow applies them afterwards
let playerReady = false
const DRIFT_CHECK_MS = 2000
const READY_FALLBACK_MS = 20_000


const previousTitle = document.title
watchEffect(() => {
  const bookTitle = roomState.item?.title
  if (bookTitle) {
    const role = isHost.value ? 'Host' : 'Guest'
    document.title = `${shortenTitle(bookTitle)} [${role}] — ABS Party`
  } else {
    document.title = 'ABS Party'
  }
})
onUnmounted(() => {
  document.title = previousTitle
  clearTimeout(joinRetryTimer)
  clearTimeout(unavailableTimer)
  document.removeEventListener('visibilitychange', retryJoinWhenVisible)
})

let bufferingTimeout = null
let cancelPlayable = null

let hasConnectedOnce = false

const player = useAbsPlayer(absBase)

const isMobile = isMobileDevice()
const keepAwake = ref(loadKeepAwake(isMobile))
const wakeLock = useWakeLock(keepAwake)
const showMobileHint = ref(isMobile && !mobileHintDismissed())
const hintDontShowAgain = ref(false)

useMediaSession(() => roomState.item, player, {
  play: () => {
    if (player.blocked.value) resumeBlockedAudio()
    else if (!player.isPlaying.value) togglePlay()
  },
  pause: () => { if (player.isPlaying.value) togglePlay() },
  skip,
  seekTo: seekRoom,
})

const { events: eventLog, addEvent } = useEventLog()
const { playJoinLeave, playAlert } = useAudioCues(player.volume)

const { connect, send, disconnect, connected, rtt } = useWebSocket(handleMessage)
const { handleMessage: applySyncMsg } = useSyncEngine(player, rtt, () => {
  addEvent('Desync detected — correcting…', 'alert')
  playAlert()
})

let leaving = false

// Drift correction: compare against the room clock and hard-seek when too far off.
// The server's 'sync' messages keep that clock right (handleMessage).
const driftTimer = setInterval(checkDrift, DRIFT_CHECK_MS)
onUnmounted(() => clearInterval(driftTimer))

function checkDrift() {
  if (!playerReady || buffering.value || !clock.isPlaying()) return
  if (!player.isPlaying.value || player.audio.seeking) return
  applySyncMsg({ type: 'sync', position: clock.current() })
}

watch(connected, (val, old) => {
  // Disconnected on purpose (Leave, replaced, an error screen): nothing to report.
  if (leaving || fatalError.value || replacedHere.value) return
  if (old && !val) {
    participants.value = []
    // A pending "ask again" is moot: the reconnect asks by itself.
    clearTimeout(unavailableTimer)
    unavailableTimer = null
    addEvent('Connection lost — reconnecting…', 'alert')
    playAlert()
  } else if (!old && val) {
    if (hasConnectedOnce) {
      addEvent('Reconnected', 'normal')
      playAlert()
      rejoinRoom()
    }
    hasConnectedOnce = true
  }
})

onMounted(async () => {
  if (!auth.token) {
    // Opened a shared link while signed out: sign in first, then come straight
    // back here (Home.vue reads the remembered room).
    rememberRoom(route.fullPath)
    router.replace({ path: '/', query: { signin: 'join' } })
    return
  }

  if (isHostMode && !route.query.itemId) {
    fatalError.value = 'Nothing selected. Please go back and pick a book or an episode from the library first.'
    return
  }

  connect()

  // Wait for WS to connect, then send join/create
  const waitForConnection = () => new Promise((resolve) => {
    const check = setInterval(() => {
      if (connected.value) { clearInterval(check); resolve() }
    }, 100)
    setTimeout(() => { clearInterval(check); resolve() }, 8000)
  })

  await waitForConnection()

  if (!connected.value) {
    fatalError.value = 'Could not connect to the party server.'
    return
  }

  send(joinMessage())
})

// Any of these answers a join or create_room, so a pending "ask again" after
// 'unavailable' is done with.
const JOIN_ANSWERS = ['room_state', 'room_not_found', 'auth_failed', 'error', 'replaced']

async function handleMessage(msg) {
  if (JOIN_ANSWERS.includes(msg.type)) clearUnavailable()

  if (msg.type === 'room_state') {
    waitingForHost.value = false
    clearTimeout(joinRetryTimer)
    roomState.item = msg.item
    // Any ready-check we were part of is gone; an active one is re-sent right after room_state
    cancelBuffering()
    clock.set({ position: msg.position, playing: msg.playing, speed: msg.speed })
    // Play at the room's speed. This page only heard 'speed' messages sent
    // while it was connected, so one that joined or came back after the host
    // chose 1.5x played at 1x and fell further behind every second.
    if (Number.isFinite(msg.speed) && msg.speed > 0) player.setSpeed(msg.speed)
    participants.value = msg.participants
    Object.assign(roomSettings, normalizeRoomSettings(msg.settings))

    const me = participants.value.find(p => p.name === displayName.value)
    isHost.value = me?.is_host ?? false
    const others = othersHere(participants.value, displayName.value)

    // Now open the player (saves bookmark, creates ABS session)
    if (preparing.value && auth.token && roomState.item?.id) {
      preparing.value = false
      try {
        await player.open(auth.token, roomState.item.id, {
          episodeId: roomState.item.episode_id || null,
          episodeLabel: roomEpisodeLabel.value,
        })
        bookmarkSaved.value = player.preJoinBookmarkSaved.value
        setTimeout(() => { bookmarkSaved.value = false }, 5000)
        await loadBookmarks()
        playerReady = true
        // A new room already starts at the host's ABS progress (the server looks
        // it up), and a room that is still open is the truth: follow it.
        followRoom()
      } catch (e) {
        fatalError.value = 'Failed to open playback session: ' + e.message
      }
    } else if (!playerReady) {
      // Still opening our session: the open flow follows the room when it's done
    } else if (shouldLead({ firstOpen: false, isHostMode, others })) {
      // Back after a drop with nobody else here: this page is the truth (it
      // may have kept playing in the background), so the room takes its state.
      leadRoom()
    } else {
      // Back after a drop: take the room's state from the people who stayed
      followRoom()
    }
    return
  }

  if (['participant_joined', 'participant_left', 'participant_away', 'participant_back'].includes(msg.type)) {
    participants.value = applyParticipantEvent(participants.value, msg)
    const what = {
      participant_joined: 'joined',
      participant_left: 'left',
      participant_away: 'is reconnecting…',
      participant_back: 'is back',
    }[msg.type]
    addEvent(`${msg.name} ${what}`, 'normal')
    if (msg.type === 'participant_joined' || msg.type === 'participant_left') playJoinLeave()
    return
  }
  if (msg.type === 'host_changed') {
    participants.value = participants.value.map(p => ({ ...p, is_host: p.name === msg.name }))
    isHost.value = msg.name === displayName.value
    return
  }
  if (msg.type === 'replaced') {
    // This person opened the room on another page or device, which has the
    // seat now. Stop for good, so the two pages don't keep taking it back.
    replacedHere.value = true
    disconnect()
    cancelBuffering()
    player.pause()
    return
  }
  if (msg.type === 'room_not_found') {
    // The host's page hasn't opened the room (yet, or again after it stood
    // empty and closed): wait and ask again.
    if (!waitingForHost.value && !preparing.value) {
      addEvent('The room closed. Waiting for the host to open it again…', 'alert')
    }
    waitingForHost.value = true
    scheduleJoinRetry()
    return
  }
  if (msg.type === 'auth_failed') {
    // ABS refused our token: sign in again and come back to this room.
    signInExpired()
    return
  }
  if (msg.type === 'unavailable') {
    // The server couldn't ask Audiobookshelf whether our sign-in is good (it
    // was down, slow, or its name didn't resolve for a moment). Nothing is
    // wrong with this page or the sign-in: keep both and ask again. This used
    // to arrive as an 'error', which ends the page, so a phone rejoining after
    // a drop during a one-minute DNS hiccup stayed out for good.
    const text = msg.message || 'Audiobookshelf could not be reached.'
    if (!absUnavailable.value) addEvent(`${text} Trying again…`, 'alert')
    absUnavailable.value = text
    scheduleUnavailableRetry()
    return
  }
  if (msg.type === 'settings_changed') {
    const before = { ...roomSettings }
    Object.assign(roomSettings, normalizeRoomSettings(msg.settings))
    if (before.host_only_controls !== roomSettings.host_only_controls) {
      addEvent(roomSettings.host_only_controls
        ? 'Host locked playback controls'
        : 'Everyone can control playback again', 'normal')
    }
    if (before.pause_on_join_leave !== roomSettings.pause_on_join_leave) {
      addEvent(roomSettings.pause_on_join_leave
        ? 'Playback will pause when someone joins or leaves'
        : 'Playback keeps going when someone joins or leaves', 'normal')
    }
    return
  }
  if (msg.type === 'control_denied') {
    // Our local seek/pause was rejected — snap back to the room
    addEvent('Only the host can control playback', 'alert')
    cancelBuffering()
    clock.set({ position: msg.position, playing: msg.playing })
    if (playerReady) followRoom()
    return
  }
  if (msg.type === 'error') {
    fatalError.value = msg.message
    // No reconnecting behind the error screen: that used to rejoin quietly
    // and hold this person's place while the page said it had failed.
    disconnect()
    return
  }

  if (msg.type === 'play_intent') {
    if (msg.joined) addEvent(`${msg.sender_name} joined — pausing until everyone has loaded…`, 'normal')
    else addEvent(`${msg.sender_name || 'Someone'} starting playback — buffering…`, 'normal')
    cancelBuffering()
    buffering.value = true
    clock.set({ position: msg.position, playing: false })
    // Still opening our session? The open flow calls startReadyWait() once it's done,
    // so we don't claim ready before we've loaded anything.
    if (playerReady) startReadyWait()
    return
  }

  if (msg.type === 'play') {
    const label = msg.sender_name ? `${msg.sender_name} resumed playback` : 'All ready — playing'
    addEvent(label, 'normal')
    cancelBuffering()
  }
  if (msg.type === 'pause') {
    addEvent(`${msg.sender_name} paused playback`, 'normal')
    cancelBuffering()
  }
  if (msg.type === 'seek')  addEvent(`${msg.sender_name} seeked to ${fmt(msg.position)}`, 'normal')

  if (msg.type === 'play') {
    // The message took ~half an RTT to get here
    clock.set({ position: msg.position + (rtt.value || 0) / 2000, playing: true })
  } else if (msg.type === 'pause') {
    clock.set({ position: msg.position, playing: false })
  } else if (msg.type === 'seek') {
    clock.set({ position: msg.position })
  } else if (msg.type === 'speed') {
    clock.set({ speed: msg.rate })
  } else if (msg.type === 'sync') {
    // The server's word on where the playing room is (hub.rs run_sync_ticker).
    // It took about half a round trip to get here. Keeping the clock on it
    // means a page that missed a message (or whose timers a phone slowed)
    // still corrects against the room, not its own guess.
    clock.set({ position: msg.position + (rtt.value || 0) / 2000 })
    checkDrift()
    return
  }

  if (playerReady) applySyncMsg(msg)
}

// Bring the local player in line with the room clock (after open, reconnect, denial)
function followRoom() {
  if (buffering.value) {
    startReadyWait()
    return
  }
  player.seekTo(clock.current())
  if (clock.isPlaying()) player.play()
  else player.pause()
}

// Part of a ready-check: pause, seek to the agreed spot, report ready once buffered
function startReadyWait() {
  cancelPlayable?.()
  clearTimeout(bufferingTimeout)
  player.pause()
  player.seekTo(clock.current())
  cancelPlayable = whenPlayable(player.audio, sendReady)
  bufferingTimeout = setTimeout(sendReady, READY_FALLBACK_MS)
}

function sendReady() {
  cancelBuffering()
  send({ type: 'ready' })
}

function cancelBuffering() {
  buffering.value = false
  clearTimeout(bufferingTimeout)
  bufferingTimeout = null
  cancelPlayable?.()
  cancelPlayable = null
}

// Autoplay was refused: this click is the user gesture the browser wants
function resumeBlockedAudio() {
  player.seekTo(clock.current())
  player.play()
}

// Ask for the room again every few seconds, but only while this page is on
// screen: a hidden tab that got in later would take the seat from the page
// the person is actually using.
function scheduleJoinRetry() {
  clearTimeout(joinRetryTimer)
  joinRetryTimer = setTimeout(() => {
    if (!waitingForHost.value || fatalError.value || replacedHere.value) return
    if (document.visibilityState === 'visible') rejoinRoom()
    else document.addEventListener('visibilitychange', retryJoinWhenVisible, { once: true })
  }, JOIN_RETRY_MS)
}

function retryJoinWhenVisible() {
  if (waitingForHost.value && document.visibilityState === 'visible') rejoinRoom()
}

// Ask again after 'unavailable', waiting longer each time. Unlike waiting for
// the host, this goes on with the screen off: this page was in the room (or
// on its way in) a moment ago, so it is the one being listened to.
function scheduleUnavailableRetry() {
  clearTimeout(unavailableTimer)
  const wait = UNAVAILABLE_RETRY_MS[Math.min(unavailableRetries, UNAVAILABLE_RETRY_MS.length - 1)]
  unavailableRetries++
  unavailableTimer = setTimeout(() => {
    unavailableTimer = null
    if (leaving || fatalError.value || replacedHere.value) return
    // Not connected: the reconnect asks again by itself.
    if (connected.value) rejoinRoom()
  }, wait)
}

function clearUnavailable() {
  clearTimeout(unavailableTimer)
  unavailableTimer = null
  unavailableRetries = 0
  absUnavailable.value = ''
}

// Alone in the room after a reconnect: make the room match this page.
// (Only someone who may steer it: in a host-only room a guest follows.)
function leadRoom() {
  if (!canControl.value) {
    followRoom()
    return
  }
  const pos = player.currentTime.value
  if (player.isPlaying.value && !clock.isPlaying()) {
    send({ type: 'play_intent', position: pos })
  } else if (!player.isPlaying.value && clock.isPlaying()) {
    clock.set({ position: pos, playing: false })
    send({ type: 'pause', position: pos })
  } else {
    clock.set({ position: pos })
    send({ type: 'seek', position: pos })
  }
}

// "Use this page" after another page took the seat: connect again; the
// connected watcher rejoins, which takes the seat back here.
function useThisPage() {
  replacedHere.value = false
  connect()
}

function reload() {
  location.reload()
}

function rejoinRoom() {
  send(joinMessage())
}

// The message that puts this page in the room: the host's page (re)opens it,
// a guest's joins. Until the room's state has arrived, the host's choice comes
// from the link that opened this page and the settings it picked (BookPicker).
// (Before, a host page asking again at that point sent a plain join, and then
// waited for a host: itself.) The server looks up the title, author and start
// position in ABS; the settings only count if the room has to be made anew.
function joinMessage() {
  if (!isHostMode) return { type: 'join', room_id: roomId.value, abs_token: auth.token }
  const it = roomState.item
  return {
    type: 'create_room',
    room_id: roomId.value,
    abs_token: auth.token,
    item_id: it ? it.id : route.query.itemId,
    episode_id: (it ? it.episode_id : route.query.episodeId) || null,
    settings: it ? { ...roomSettings } : loadRoomSettings(),
  }
}

function setKeepAwake(on) {
  keepAwake.value = on
  saveKeepAwake(on)
}

function closeMobileHint() {
  showMobileHint.value = false
  if (hintDontShowAgain.value) dismissMobileHint()
  // This click is a user gesture: a good moment for what browsers refuse without one
  wakeLock.acquire()
  if (player.blocked.value) resumeBlockedAudio()
}

function updateSetting(key, value) {
  if (!isHost.value) return
  const settings = { ...roomSettings, [key]: value }
  // Remember for the next room this user creates
  saveRoomSettings(settings)
  send({ type: 'update_settings', settings })
}

function togglePlay() {
  if (player.blocked.value) {
    // Room is playing, only our browser refused: just join in locally
    resumeBlockedAudio()
    return
  }
  if (!canControl.value) return
  const pos = player.currentTime.value
  if (player.isPlaying.value) {
    player.pause()
    clock.set({ position: pos, playing: false })
    send({ type: 'pause', position: pos })
    addEvent('You paused playback', 'normal')
  } else {
    send({ type: 'play_intent', position: pos })
    addEvent('You started playback — waiting for all to buffer…', 'normal')
  }
}

function onSeek(evt) {
  seekRoom(Number(evt.target.value))
}

function skip(seconds) {
  seekRoom(Math.max(0, player.currentTime.value + seconds))
}

// --- Chapters ---
const chapters = computed(() => player.chapters.value)
// A list with one chapter has nothing to pick, so it isn't shown.
const hasChapters = computed(() => chapters.value.length > 1)
const currentChapterIndex = computed(() => chapterIndexAt(chapters.value, player.currentTime.value))
const currentChapter = computed(() => chapters.value[currentChapterIndex.value] ?? null)
const nextChapterAt = computed(() => nextChapterStart(chapters.value, player.currentTime.value))
const chapterListEl = ref(null)

function seekToChapter(c) {
  seekRoom(c.start)
}

function prevChapter() {
  seekRoom(prevChapterStart(chapters.value, player.currentTime.value))
}

function nextChapter() {
  if (nextChapterAt.value !== null) seekRoom(nextChapterAt.value)
}

// Keep the chapter playing in view inside the list, without scrolling the page.
watch(currentChapterIndex, async () => {
  await nextTick()
  const list = chapterListEl.value
  const item = list?.querySelector('[aria-current="true"]')
  if (!list || !item) return
  const top = item.offsetTop
  const bottom = top + item.offsetHeight
  if (top < list.scrollTop || bottom > list.scrollTop + list.clientHeight) {
    list.scrollTop = top - (list.clientHeight - item.offsetHeight) / 2
  }
})

function seekToBookmark(b) {
  seekRoom(b.time)
}

// Seek here and take the room along (the bar, the skip buttons, chapters, bookmarks).
function seekRoom(pos) {
  if (!canControl.value) return
  player.seekTo(pos)
  clock.set({ position: pos })
  send({ type: 'seek', position: pos })
  addEvent(`You seeked to ${fmt(pos)}`, 'normal')
}

function showBookmarkHint(text) {
  clearTimeout(bookmarkHintTimer)
  bookmarkHint.value = text
  if (text) bookmarkHintTimer = setTimeout(() => { bookmarkHint.value = '' }, 6000)
}

async function loadBookmarks() {
  if (!roomState.item?.id) return
  try {
    const data = await getBookmarks(null, auth.token, roomState.item.id)
    // A podcast's bookmarks cover all its episodes: keep this episode's only.
    const mine = Array.isArray(data) ? bookmarksForRoom(data, roomEpisodeLabel.value) : []
    bookmarks.value = mine.sort((a, b) => b.time - a.time)
  } catch (e) {
    console.warn('Failed to load bookmarks:', e)
  }
}

async function addBookmark() {
  if (!roomState.item?.id) return
  const time = player.currentTime.value
  // At 0:00 an episode bookmark would rename another episode's (utils/bookmarks.js).
  if (!canBookmarkAt(roomEpisodeLabel.value, time)) {
    showBookmarkHint("A bookmark can't go at 0:00 in an episode. Play a moment first, then add it.")
    return
  }
  showBookmarkHint('')
  const ts = new Date().toISOString().slice(0, 19)
  const title = newBookmarkTitle.value.trim() || ts
  try {
    await createBookmark(null, auth.token, roomState.item.id, time,
      episodeBookmarkTitle(title, roomEpisodeLabel.value))
    newBookmarkTitle.value = ''
    await loadBookmarks()
  } catch (e) {
    console.warn('Failed to create bookmark:', e)
  }
}

async function leaveRoom() {
  // Give the seat up now; a connection that just drops holds it for a while.
  leaving = true
  send({ type: 'leave' })
  disconnect()
  await player.close()
  router.push('/')
}

function copyLink() {
  navigator.clipboard.writeText(`${location.origin}/room/${roomId.value}`)
}

function fmt(s) {
  if (!s || isNaN(s)) return '0:00'
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const sec = Math.floor(s % 60)
  if (h > 0) return `${h}:${String(m).padStart(2, '0')}:${String(sec).padStart(2, '0')}`
  return `${m}:${String(sec).padStart(2, '0')}`
}
</script>

<style scoped>
.room-page { display: flex; flex-direction: column; height: 100%; overflow: hidden; }
.room-header { display: flex; align-items: center; gap: 1rem; padding: 0.75rem 1.5rem; background: #16213e; border-bottom: 1px solid #0f3460; flex-wrap: wrap; }
.room-meta { flex: 1; }
.room-title { font-weight: 700; font-size: 1rem; color: #e0e0e0; }
.room-author { display: block; font-size: 0.8rem; color: #888; }
.room-code { font-size: 0.85rem; color: #aaa; display: flex; align-items: center; gap: 0.4rem; }
.btn-copy { background: none; border: none; cursor: pointer; font-size: 1rem; line-height: 1; }
.btn-leave { background: #d63031; border: none; border-radius: 6px; color: #fff; padding: 0.4rem 1rem; cursor: pointer; font-size: 0.85rem; }

.room-body { display: flex; flex: 1; overflow: hidden; min-height: 0; }
.player-area { flex: 1; display: flex; flex-direction: column; align-items: center; padding: 2rem; overflow-y: auto; }
.sidebar { width: 220px; border-left: 1px solid #0f3460; padding: 1rem; overflow-y: auto; background: #16213e; }

.notice { background: #00b894; color: #fff; border-radius: 8px; padding: 0.75rem 1rem; margin-bottom: 1rem; font-size: 0.85rem; max-width: 500px; }
.notice.warn { background: #e17055; }
.status { color: #888; margin: 3rem 0; }

.player { display: flex; flex-direction: column; align-items: center; gap: 1.5rem; width: 100%; max-width: 500px; }
.cover-wrap { width: 220px; height: 220px; border-radius: 12px; overflow: hidden; background: #0f3460; }
.cover { width: 100%; height: 100%; object-fit: cover; }

.progress-wrap { display: flex; align-items: center; gap: 0.75rem; width: 100%; }
.progress { flex: 1; accent-color: #6c5ce7; }
.time { font-size: 0.8rem; color: #888; white-space: nowrap; min-width: 45px; }

.controls { display: flex; gap: 1rem; align-items: center; flex-wrap: wrap; justify-content: center; }
.chapter-now { display: flex; gap: 0.5rem; align-items: baseline; justify-content: center; max-width: 100%; font-size: 0.9rem; color: #ccc; }
.chapter-now-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chapter-now-count { color: #888; font-size: 0.8rem; flex-shrink: 0; }
.chapters { width: 100%; }
.chapters h3 { margin: 0 0 0.5rem; font-size: 0.85rem; color: #aaa; text-transform: uppercase; letter-spacing: 0.05em; }
.chapter-list { position: relative; list-style: none; margin: 0; padding: 0; max-height: 14rem; overflow-y: auto; border: 1px solid #0f3460; border-radius: 8px; }
.chapter-item { display: flex; justify-content: space-between; gap: 0.75rem; width: 100%; padding: 0.5rem 0.75rem; background: none; border: none; border-bottom: 1px solid #0f3460; color: #ccc; font-size: 0.85rem; text-align: left; cursor: pointer; }
.chapter-list li:last-child .chapter-item { border-bottom: none; }
.chapter-item:hover { background: #16213e; }
.chapter-item.current { background: #0f3460; color: #fff; font-weight: 600; }
.chapter-time { color: #888; font-variant-numeric: tabular-nums; flex-shrink: 0; }
.bookmark-hint { margin: 0.35rem 0 0; font-size: 0.75rem; color: #fdcb6e; }
/* Phones: the sidebar goes under the player instead of beside it, and the
   whole room scrolls as one page. */
@media (max-width: 640px) {
  .room-header { padding: 0.75rem 1rem; }
  .room-body { flex-direction: column; overflow-y: auto; }
  .player-area { flex: none; overflow: visible; padding: 1rem; }
  .sidebar { width: auto; border-left: none; border-top: 1px solid #0f3460; overflow: visible; }
  .controls { gap: 0.5rem; }
  .ctrl-btn { padding: 0.6rem 0.8rem; }
}
.ctrl-btn { background: #16213e; border: 1px solid #0f3460; color: #ccc; padding: 0.6rem 1.2rem; border-radius: 8px; cursor: pointer; font-size: 0.9rem; }
.ctrl-btn:disabled { opacity: 0.4; cursor: default; }
.play-btn { font-size: 1.5rem; padding: 0.75rem 1.5rem; background: #6c5ce7; border-color: #6c5ce7; color: #fff; border-radius: 50%; width: 64px; height: 64px; display: flex; align-items: center; justify-content: center; }
.play-btn.buffering { background: #fdcb6e; border-color: #fdcb6e; color: #2d3436; }
.locked-notice { font-size: 0.8rem; color: #888; }
.btn-unblock { background: #fdcb6e; color: #2d3436; border: none; border-radius: 8px; padding: 0.6rem 1rem; cursor: pointer; font-weight: 600; }
.buffering-notice { font-size: 0.8rem; color: #fdcb6e; }

.volume-row { display: flex; align-items: center; justify-content: center; }
.volume-label { display: flex; align-items: center; gap: 0.5rem; font-size: 0.85rem; color: #aaa; white-space: nowrap; }
.volume-slider { width: 90px; accent-color: #6c5ce7; cursor: pointer; }

.sidebar h3 { margin: 0 0 0.75rem; font-size: 0.9rem; color: #aaa; }
.room-settings { display: flex; flex-direction: column; gap: 0.45rem; }
.setting { display: flex; align-items: center; gap: 0.45rem; font-size: 0.8rem; color: #ccc; cursor: pointer; }
.setting input { accent-color: #6c5ce7; margin: 0; }
.setting.readonly { color: #777; cursor: default; }
.sidebar-divider { border: none; border-top: 1px solid #0f3460; margin: 1rem 0; }
.bookmark-add { display: flex; gap: 0.4rem; margin-bottom: 0.6rem; }
.bookmark-input { flex: 1; min-width: 0; padding: 0.3rem 0.5rem; background: #0f3460; border: 1px solid #1a4a80; border-radius: 4px; color: #fff; font-size: 0.8rem; }
.bookmark-input::placeholder { color: #555; }
.btn-bookmark-add { background: #6c5ce7; border: none; border-radius: 4px; color: #fff; padding: 0.3rem 0.6rem; cursor: pointer; font-size: 0.8rem; white-space: nowrap; }
.bookmark-list { list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 0.35rem; }
.bookmark-item { display: flex; justify-content: space-between; align-items: baseline; gap: 0.4rem; font-size: 0.8rem; }
.bookmark-title { color: #ccc; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; }
.bookmark-time { color: #6c5ce7; white-space: nowrap; flex-shrink: 0; font-variant-numeric: tabular-nums; }
.bookmark-empty { font-size: 0.8rem; color: #555; }
.bookmark-seekable { cursor: pointer; }
.bookmark-seekable:hover .bookmark-time { color: #a29bfe; }
.participant-list { list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 0.5rem; }
.participant-list li { font-size: 0.9rem; color: #e0e0e0; display: flex; align-items: center; gap: 0.5rem; }
.participant-list li.host { color: #a29bfe; font-weight: 600; }
.host-badge { font-size: 0.7rem; background: #6c5ce7; color: #fff; padding: 0.15rem 0.4rem; border-radius: 4px; }
.participant-list li.away { opacity: 0.6; }
.away-badge { font-size: 0.7rem; color: #aaa; font-style: italic; }
.fatal { display: flex; flex-direction: column; align-items: center; justify-content: center; height: 100vh; gap: 1rem; color: #ff7675; }
.fatal button { background: #6c5ce7; border: none; border-radius: 6px; color: #fff; padding: 0.6rem 1.5rem; cursor: pointer; }
.fatal p { text-align: center; padding: 0 1rem; }
.fatal-actions { display: flex; gap: 0.75rem; flex-wrap: wrap; justify-content: center; }
.fatal.replaced { color: #e0e0e0; }

.event-log { background: #080815; border-top: 1px solid #0f3460; padding: 0.35rem 1rem; font-family: monospace; font-size: 0.72rem; display: flex; flex-direction: column; gap: 0.1rem; }
.event-entry { display: flex; gap: 0.75rem; }
.event-time { color: #444; flex-shrink: 0; }
.event-normal .event-msg { color: #778; }
.event-alert .event-msg { color: #e17055; }

.hint-overlay { position: fixed; inset: 0; background: rgba(0,0,0,0.7); display: flex; align-items: center; justify-content: center; padding: 1rem; z-index: 100; }
.hint-card { background: #16213e; border-radius: 12px; padding: 1.5rem; width: 100%; max-width: 380px; display: flex; flex-direction: column; gap: 0.75rem; }
.hint-card h3 { margin: 0; color: #e0e0e0; }
.hint-card p { margin: 0; font-size: 0.9rem; color: #ccc; line-height: 1.4; }
.hint-card .setting { font-size: 0.9rem; }
.hint-ok { padding: 0.65rem; background: #6c5ce7; border: none; border-radius: 6px; color: #fff; font-size: 1rem; cursor: pointer; }

/* Phones: player and sidebar stack in one scrolling column; header and event log stay put */
@media (max-width: 700px) {
  .room-header { gap: 0.5rem 1rem; padding: 0.6rem 1rem; }
  .room-meta { flex-basis: 100%; min-width: 0; }
  .room-title { font-size: 0.95rem; }
  .room-code { margin-right: auto; }
  .room-body { flex-direction: column; overflow-y: auto; }
  .player-area { flex: none; padding: 1rem; overflow: visible; }
  .player { gap: 1.1rem; }
  .cover-wrap { width: min(220px, 55vw); height: min(220px, 55vw); }
  .sidebar { width: auto; flex: none; overflow: visible; border-left: none; border-top: 1px solid #0f3460; }
  .setting, .bookmark-item, .bookmark-input, .btn-bookmark-add { font-size: 0.9rem; }
  .bookmark-item { padding: 0.25rem 0; }
  .event-log { padding: 0.35rem 1rem calc(0.35rem + env(safe-area-inset-bottom)); }
}
</style>
