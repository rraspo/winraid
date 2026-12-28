import * as queue from '../queue.js'
import { getConfig } from '../config.js'
import { sendToRenderer, notify } from '../ipc-bridge.js'
import { log } from '../logger.js'
import { pushActivity } from '../activity.js'
import { createTransferEngine } from './engine.js'
import { createBackend } from './create-backend.js'
import { createRendererFeed } from './renderer-feed.js'

/**
 * The transfer engine wired to the app: the real queue, config, notifier,
 * activity feed and backends, with its events forwarded to the renderer on
 * the channels it listens to (queue:updated, transfer:progress), coalesced
 * by renderer-feed.js.
 */
export function createAppTransferEngine() {
  const engine = createTransferEngine({
    queue,
    getConnection: (connectionId) => {
      if (!connectionId) return null
      return (getConfig().connections ?? []).find((connection) => connection.id === connectionId) ?? null
    },
    // Read each time a slot frees, so a changed setting applies without a restart.
    getConcurrency: () => getConfig().transferConcurrency,
    createBackend,
    notify,
    activity: pushActivity,
    log,
  })

  const feed = createRendererFeed({ send: sendToRenderer })
  const updated = ({ job }) => feed.job(job)
  for (const event of ['started', 'done', 'skipped', 'conflict', 'failed', 'requeued']) {
    engine.on(event, updated)
  }
  engine.on('progress', (progress) => feed.progress(progress))
  // The user cancelling a row sees it change at once.
  engine.on('cancelled', (cancelled) => {
    if (cancelled.removed) feed.now('queue:updated', { type: 'removed', jobId: cancelled.jobId })
    else feed.now('queue:updated', { type: 'updated', job: cancelled.job })
  })

  return engine
}
