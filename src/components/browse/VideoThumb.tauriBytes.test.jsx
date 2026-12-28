import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, act, cleanup } from '@testing-library/react'
import VideoThumb, { DWELL_MS } from './VideoThumb'
import { __resetDecodeSlots } from '../../utils/decodeSlots'
import { createWinraidMock } from '../../__mocks__/winraid'

// Under Tauri the cached still comes back through JSON, so its bytes are a
// plain array of numbers, not a Uint8Array. new Blob([[1, 2, 3]]) would turn
// them into the text "1,2,3": the still must be built from the real bytes.

const observers = []
class IntersectionObserverStub {
  constructor(callback) { this.callback = callback; this.targets = new Set(); observers.push(this) }
  observe(el) { this.targets.add(el) }
  unobserve(el) { this.targets.delete(el) }
  disconnect() { this.targets.clear() }
  takeRecords() { return [] }
}

let saved
beforeEach(() => {
  vi.useFakeTimers()
  saved = { io: window.IntersectionObserver, createObjectURL: URL.createObjectURL, revokeObjectURL: URL.revokeObjectURL }
  window.IntersectionObserver = IntersectionObserverStub
  globalThis.IntersectionObserver = IntersectionObserverStub
  observers.length = 0
  URL.createObjectURL = vi.fn(() => 'blob:still')
  URL.revokeObjectURL = vi.fn()
  VideoThumb.__resetSeekConfig()
  __resetDecodeSlots()
  window.winraid = createWinraidMock({ config: { get: vi.fn().mockResolvedValue(null) } })
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  window.IntersectionObserver = saved.io
  globalThis.IntersectionObserver = saved.io
  URL.createObjectURL = saved.createObjectURL
  URL.revokeObjectURL = saved.revokeObjectURL
  delete window.winraid
})

async function flush() {
  await act(async () => { await Promise.resolve() })
  await act(async () => { await Promise.resolve() })
}

const BYTES = [0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50, 1, 2, 3, 4]

describe('VideoThumb cached still from a JSON reply', () => {
  it('builds the image from the bytes of a plain number array', async () => {
    window.winraid.cache.getVideoFrame.mockResolvedValue({ hit: true, bytes: BYTES, meta: { duration: 60 } })
    const { container } = render(
      <VideoThumb
        url="http://nas-stream.localhost/c1/media/clip.mp4?thumb=1&v=1760000000000"
        connectionId="c1"
        remotePath="/media/clip.mp4"
        modified={1_760_000_000_000}
        placeholder={<span />}
      />,
    )
    await flush()
    for (const observer of observers) {
      for (const target of observer.targets) act(() => observer.callback([{ isIntersecting: true, target }], observer))
    }
    await act(async () => { vi.advanceTimersByTime(DWELL_MS) })
    await flush()

    expect(container.querySelector('img')?.getAttribute('src')).toBe('blob:still')
    const blob = URL.createObjectURL.mock.calls[0][0]
    expect(blob.type).toBe('image/webp')
    expect(blob.size).toBe(BYTES.length)
  })
})
