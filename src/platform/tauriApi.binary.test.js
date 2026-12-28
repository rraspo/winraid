import { describe, it, expect, vi } from 'vitest'
import { buildTauriApi } from './tauriApi'

// Tauri serialises the arguments as JSON, and JSON.stringify turns an
// ArrayBuffer into {} (its bytes are not enumerable). The editors hand
// remote.writeFileBinary an ArrayBuffer, so the shim must pass bytes the
// backend can read.
function makeApi() {
  const invoke = vi.fn().mockResolvedValue({ ok: true })
  const api = buildTauriApi({ invoke, listen: vi.fn().mockResolvedValue(() => {}) })
  return { api, invoke }
}

describe('binary arguments', () => {
  it('sends an ArrayBuffer as the bytes it holds', async () => {
    const { api, invoke } = makeApi()
    const buffer = new Uint8Array([1, 2, 255]).buffer

    await api.remote.writeFileBinary('conn', '/a.jpg', buffer, { atomic: true })

    const sent = invoke.mock.calls[0][1].args[2]
    expect(JSON.parse(JSON.stringify(sent))).toEqual({ 0: 1, 1: 2, 2: 255 })
  })

  it('leaves a typed array, text and plain objects as they are', async () => {
    const { api, invoke } = makeApi()
    const bytes = new Uint8Array([9, 8])
    const options = { atomic: false }

    await api.remote.writeFileBinary('conn', '/a.jpg', bytes, options)

    const sent = invoke.mock.calls[0][1].args
    expect(sent[0]).toBe('conn')
    expect(sent[2]).toBe(bytes)
    expect(sent[3]).toBe(options)
  })
})
