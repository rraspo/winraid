// @vitest-environment node
import { describe, it, expect, vi } from 'vitest'
import { createEditRegistry } from './edit-registry.js'

function deferred() {
  let resolve
  const promise = new Promise((resolvePromise) => { resolve = resolvePromise })
  return { promise, resolve }
}

describe('createEditRegistry guard', () => {
  it('runs an edit and hands it an abort signal', async () => {
    const registry = createEditRegistry()
    const handler = vi.fn(async (_event, _connectionId, _options, signal) => ({ ok: true, aborted: signal.aborted }))

    const result = await registry.guard(handler)({}, 'conn1', { path: '/m/a.mp4' })

    expect(result).toEqual({ ok: true, aborted: false })
  })

  it('refuses a second edit of a file that is already being edited', async () => {
    const registry = createEditRegistry()
    const gate = deferred()
    const guarded = registry.guard(async () => { await gate.promise; return { ok: true } })

    const first = guarded({}, 'conn1', { path: '/m/a.mp4' })
    const second = await guarded({}, 'conn1', { path: '/m/a.mp4' })

    expect(second).toEqual({ ok: false, error: 'This file is already being edited' })
    gate.resolve()
    expect(await first).toEqual({ ok: true })
  })

  it('lets different files, and the same path on another connection, edit at once', async () => {
    const registry = createEditRegistry()
    const gate = deferred()
    const handler = vi.fn(async () => { await gate.promise; return { ok: true } })
    const guarded = registry.guard(handler)

    const running = [
      guarded({}, 'conn1', { path: '/m/a.mp4' }),
      guarded({}, 'conn1', { path: '/m/b.mp4' }),
      guarded({}, 'conn2', { path: '/m/a.mp4' }),
    ]
    await Promise.resolve()
    expect(handler).toHaveBeenCalledTimes(3)
    gate.resolve()
    expect((await Promise.all(running)).every((reply) => reply.ok)).toBe(true)
  })

  it('lets the file be edited again once the edit finished, succeeded or not', async () => {
    const registry = createEditRegistry()
    const failing = registry.guard(async () => { throw new Error('boom') })
    await expect(failing({}, 'conn1', { path: '/m/a.mp4' })).rejects.toThrow('boom')

    const result = await registry.guard(async () => ({ ok: true }))({}, 'conn1', { path: '/m/a.mp4' })
    expect(result).toEqual({ ok: true })
  })

  it('aborts the running edit on cancel and answers it as canceled', async () => {
    const registry = createEditRegistry()
    const guarded = registry.guard(async (_event, _connectionId, _options, signal) => {
      await new Promise((resolve) => signal.addEventListener('abort', resolve))
      return { ok: false, error: 'ffmpeg exited null' }
    })

    const running = guarded({}, 'conn1', { path: '/m/a.mp4' })
    expect(registry.cancel('conn1', '/m/a.mp4')).toEqual({ ok: true })

    expect(await running).toEqual({ ok: false, canceled: true })
  })

  it('keeps a result that finished before the cancel landed', async () => {
    const registry = createEditRegistry()
    const guarded = registry.guard(async (_event, _connectionId, _options, signal) => {
      registry.cancel('conn1', '/m/a.mp4')
      expect(signal.aborted).toBe(true)
      return { ok: true, outPath: '/m/a.mp4' }
    })

    expect(await guarded({}, 'conn1', { path: '/m/a.mp4' })).toEqual({ ok: true, outPath: '/m/a.mp4' })
  })

  it('answers a cancel for a file that is not being edited', () => {
    expect(createEditRegistry().cancel('conn1', '/m/a.mp4')).toEqual({ ok: false })
  })

  it('does not guard a request with no usable path and leaves its validation to the handler', async () => {
    const registry = createEditRegistry()
    const handler = vi.fn(async () => ({ ok: false, error: 'Invalid remote path' }))

    expect(await registry.guard(handler)({}, 'conn1', {})).toEqual({ ok: false, error: 'Invalid remote path' })
    expect(handler).toHaveBeenCalled()
  })
})
