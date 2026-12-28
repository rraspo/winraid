// What the transfer engine tells the renderer, coalesced.
//
// A batch of small files changes job state thousands of times a second, and
// every queue:updated message makes the mounted views ask main for the whole
// queue again. Sent one by one, those round trips took most of the main
// process's time and throttled the transfers themselves. So job updates and
// progress ticks are gathered and sent at most once per interval: the first
// change after a quiet spell goes out at once, later ones wait for the
// interval to end, and only each job's latest state is sent. A user action
// (a cancelled row) is sent at once, after whatever is waiting, so it can
// never be overtaken by an older state.
//
// The payloads are unchanged: queue:updated { type: 'updated', job } per job
// and transfer:progress { jobId, percent, ... } per job.

export const FEED_INTERVAL_MS = 250

const SETTLED = new Set(['DONE', 'ERROR', 'PENDING'])

/**
 * @param {{ send: (channel: string, payload: object) => void, intervalMs?: number }} options
 */
export function createRendererFeed({ send, intervalMs = FEED_INTERVAL_MS }) {
  const jobs = new Map()       // jobId -> latest job state not yet sent
  const progress = new Map()   // jobId -> latest progress tick not yet sent
  let timer = null
  let lastFlushAt = -Infinity

  function flush() {
    if (timer !== null) clearTimeout(timer)
    timer = null
    lastFlushAt = Date.now()
    const sentJobs = [...jobs.values()]
    const ticks = [...progress.values()]
    jobs.clear()
    progress.clear()
    for (const job of sentJobs) send('queue:updated', { type: 'updated', job })
    // A tick for a job that has since finished or gone back to waiting would
    // only be ignored by the views; leave it out.
    const settled = new Set(sentJobs.filter((job) => SETTLED.has(job.status)).map((job) => job.id))
    for (const tick of ticks) {
      if (!settled.has(tick.jobId)) send('transfer:progress', tick)
    }
  }

  function changed() {
    if (timer !== null) return
    const wait = lastFlushAt + intervalMs - Date.now()
    if (wait <= 0) flush()
    else timer = setTimeout(flush, wait)
  }

  return {
    /** A job's state changed. */
    job(job) {
      jobs.set(job.id, job)
      progress.delete(job.id)
      changed()
    },
    /** A progress tick for a running job. */
    progress(tick) {
      progress.set(tick.jobId, tick)
      changed()
    },
    /** Sends now, after anything still waiting. */
    now(channel, payload) {
      if (jobs.size > 0 || progress.size > 0) flush()
      send(channel, payload)
    },
    flush,
  }
}
