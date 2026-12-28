// Tracks the most recent run per key (a connection's size scan, the backup).
// Starting a run supersedes the previous one; a run that ends later must only
// release the slot if it still owns it, or it would unregister the newer run
// and leave cancel unable to reach it.
export function createLatestRunRegistry() {
  const runs = new Map()

  function begin(key) {
    runs.get(key)?.cancel()
    const run = {
      cancelled: false,
      cancel() { this.cancelled = true },
    }
    runs.set(key, run)
    return run
  }

  const isCurrent = (key, run) => runs.get(key) === run

  function release(key, run) {
    if (isCurrent(key, run)) runs.delete(key)
  }

  function cancel(key) {
    const run = runs.get(key)
    if (!run) return null
    run.cancel()
    return run
  }

  return { begin, isCurrent, release, cancel }
}
