import { createLatestRunRegistry } from './latest-run.js'

const BACKUP_KEY = 'backup'

// Cancellation for backup:run. A new run supersedes the one in flight; a run
// that ends later must only release its own connection and slot, never the
// newer run's, or backup:cancel could no longer end that run.
export function createBackupControl() {
  const runs = createLatestRunRegistry()

  function endConnection(run) {
    const connection = run.connection
    run.connection = null
    if (!connection) return
    try { connection.end() } catch { /* already closed */ }
  }

  return {
    begin: () => runs.begin(BACKUP_KEY),

    // The SSH client interrupt-able by cancel (ends an in-flight fastGet).
    attach(run, connection) {
      run.connection = connection
    },

    // The run is over: close its own connection and give up its slot.
    finish(run) {
      endConnection(run)
      runs.release(BACKUP_KEY, run)
    },

    cancel() {
      const run = runs.cancel(BACKUP_KEY)
      if (run) endConnection(run)
    },
  }
}
