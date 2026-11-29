// Receives sync commands from the server and applies them to the player.
// Handles latency compensation on play commands using RTT.
// Drift correction: 'sync' carries where the room is right now, from Room.vue's
// room clock (utils/roomClock.js), which it checks every couple of seconds and
// sets from the server's own 'sync' (server/src/hub.rs run_sync_ticker, latency
// already allowed for there). If we're more than DRIFT_THRESHOLD seconds off,
// hard-seek.

export const DRIFT_THRESHOLD = 2.5

export function useSyncEngine(player, rtt, onDesync) {
  function handleMessage(msg) {
    switch (msg.type) {
      case 'play': {
        // Compensate for network latency: advance position by half RTT
        const latencyOffset = (rtt.value || 0) / 2000
        const targetPosition = msg.position + latencyOffset
        player.seekTo(targetPosition)
        player.play()
        break
      }
      case 'pause':
        player.seekTo(msg.position)
        player.pause()
        break
      case 'seek':
        player.seekTo(msg.position)
        break
      case 'speed':
        player.setSpeed(msg.rate)
        break
      case 'sync': {
        // Only a player that is actually playing gets corrected. A paused
        // audio element is between two files of the book, past its end, or
        // was paused from the phone's lock screen; seeking it would fight that.
        if (!player.isPlaying.value || player.audio?.paused) break
        const target = msg.position
        // The server's clock runs on past the end of the book; don't follow it there.
        const end = player.duration?.value
        if (end && target >= end) break
        const drift = Math.abs(player.currentTime.value - target)
        if (drift > DRIFT_THRESHOLD) {
          player.seekTo(target)
          onDesync?.()
        }
        break
      }
    }
  }

  return { handleMessage }
}
