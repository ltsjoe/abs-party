import { describe, it, expect, vi } from 'vitest'
import { ref } from 'vue'
import { useSyncEngine } from './useSyncEngine.js'

// `playing`: the page's own state (the room plays); `paused`: the audio
// element's, which also pauses between two files and at the end of the book.
function makePlayer(initialTime = 0, { playing = false, paused = !playing, duration = 0 } = {}) {
  return {
    currentTime: ref(initialTime),
    isPlaying: ref(playing),
    duration: ref(duration),
    audio: { paused },
    play: vi.fn(),
    pause: vi.fn(),
    seekTo: vi.fn(),
    setSpeed: vi.fn(),
  }
}

describe('useSyncEngine', () => {
  it('ignores all commands when caller is host', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'play', position: 100 }, true)
    handleMessage({ type: 'pause', position: 100 }, true)
    handleMessage({ type: 'seek', position: 100 }, true)

    expect(player.play).not.toHaveBeenCalled()
    expect(player.pause).not.toHaveBeenCalled()
    expect(player.seekTo).not.toHaveBeenCalled()
  })

  it('applies play with latency compensation', () => {
    const player = makePlayer()
    const rtt = ref(400) // 400ms → 0.2s offset
    const { handleMessage } = useSyncEngine(player, rtt)

    handleMessage({ type: 'play', position: 100 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(100.2)
    expect(player.play).toHaveBeenCalled()
  })

  it('applies play with zero latency when rtt is 0', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'play', position: 50 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(50)
    expect(player.play).toHaveBeenCalled()
  })

  it('applies pause at given position', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'pause', position: 77.5 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(77.5)
    expect(player.pause).toHaveBeenCalled()
  })

  it('applies seek directly', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'seek', position: 200 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(200)
    expect(player.play).not.toHaveBeenCalled()
  })

  it('applies speed change', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'speed', rate: 1.5 }, false)

    expect(player.setSpeed).toHaveBeenCalledWith(1.5)
  })

  it('sync does not seek when drift is within threshold', () => {
    const player = makePlayer(100, { playing: true })
    const { handleMessage } = useSyncEngine(player, ref(0))

    // 101 vs 100 = 1s drift, below 2.5s threshold
    handleMessage({ type: 'sync', position: 101 }, false)

    expect(player.seekTo).not.toHaveBeenCalled()
  })

  it('sync hard-seeks when drift exceeds threshold', () => {
    const player = makePlayer(100, { playing: true })
    const { handleMessage } = useSyncEngine(player, ref(0))

    // 107 vs 100 = 7s drift, above 2.5s threshold
    handleMessage({ type: 'sync', position: 107 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(107)
  })

  it('sync handles negative drift (guest ahead of host)', () => {
    const player = makePlayer(110, { playing: true })
    const { handleMessage } = useSyncEngine(player, ref(0))

    // guest is 10s ahead — should seek back
    handleMessage({ type: 'sync', position: 100 }, false)

    expect(player.seekTo).toHaveBeenCalledWith(100)
  })

  it('sync tells the page when it corrected a drift', () => {
    const player = makePlayer(100, { playing: true })
    const onDesync = vi.fn()
    const { handleMessage } = useSyncEngine(player, ref(0), onDesync)

    handleMessage({ type: 'sync', position: 101 })
    expect(onDesync).not.toHaveBeenCalled()
    handleMessage({ type: 'sync', position: 107 })
    expect(onDesync).toHaveBeenCalledTimes(1)
  })

  it('sync allows for the time the message took to arrive', () => {
    const player = makePlayer(100, { playing: true })
    const { handleMessage } = useSyncEngine(player, ref(400)) // 0.2 s each way

    handleMessage({ type: 'sync', position: 107 })

    expect(player.seekTo).toHaveBeenCalledWith(107.2)
  })

  it('sync leaves a page alone that is not playing', () => {
    const player = makePlayer(100) // the room paused, as far as this page knows
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'sync', position: 200 })

    expect(player.seekTo).not.toHaveBeenCalled()
  })

  it('sync leaves a paused audio element alone (between files, or paused from the lock screen)', () => {
    const player = makePlayer(100, { playing: true, paused: true })
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'sync', position: 200 })

    expect(player.seekTo).not.toHaveBeenCalled()
  })

  it('sync does not follow the room past the end of the book', () => {
    const player = makePlayer(590, { playing: true, duration: 600 })
    const { handleMessage } = useSyncEngine(player, ref(0))

    handleMessage({ type: 'sync', position: 605 })
    expect(player.seekTo).not.toHaveBeenCalled()
    handleMessage({ type: 'sync', position: 595 }) // still inside it: corrected
    expect(player.seekTo).toHaveBeenCalledWith(595)
  })

  it('unknown message type does nothing', () => {
    const player = makePlayer()
    const { handleMessage } = useSyncEngine(player, ref(0))

    // Should not throw
    handleMessage({ type: 'room_state', position: 0 }, false)

    expect(player.play).not.toHaveBeenCalled()
    expect(player.seekTo).not.toHaveBeenCalled()
  })
})
