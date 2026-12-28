// The server-side edits (trim, rotate, crop) in flight, one per remote file,
// so a renderer's cancel finds the right one and a second edit of a file that
// is already being edited is refused instead of racing the first.

const BUSY_ERROR = 'This file is already being edited'

export function createEditRegistry() {
  const running = new Map()

  const keyFor = (connectionId, path) => `${connectionId}\0${path}`

  /**
   * Wraps an edit's ipc handler: (event, connectionId, options, signal) =>
   * reply. `options.path` is the file being edited. The handler gets an abort
   * signal; when it fires and the edit did not already succeed, the reply is
   * `{ ok: false, canceled: true }`.
   */
  function guard(handler) {
    return async (event, connectionId, options) => {
      const path = options?.path
      // No usable path: nothing to register, the handler rejects the request.
      if (typeof path !== 'string' || !path) {
        return handler(event, connectionId, options, new AbortController().signal)
      }
      const key = keyFor(connectionId, path)
      if (running.has(key)) return { ok: false, error: BUSY_ERROR }

      const controller = new AbortController()
      running.set(key, controller)
      try {
        const reply = await handler(event, connectionId, options, controller.signal)
        if (controller.signal.aborted && !reply?.ok) return { ok: false, canceled: true }
        return reply
      } catch (err) {
        if (controller.signal.aborted) return { ok: false, canceled: true }
        throw err
      } finally {
        running.delete(key)
      }
    }
  }

  /** Stops the edit of `path`; `{ ok: false }` when none is running. */
  function cancel(connectionId, path) {
    const controller = running.get(keyFor(connectionId, path))
    if (!controller) return { ok: false }
    controller.abort()
    return { ok: true }
  }

  return { guard, cancel }
}
