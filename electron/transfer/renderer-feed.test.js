// @vitest-environment node
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { createRendererFeed } from './renderer-feed.js'

const job = (id, status, extra = {}) => ({ id, status, ...extra })
const tick = (jobId, percent) => ({ jobId, percent, bytesTransferred: percent, totalBytes: 100 })

describe('renderer feed', () => {
  let sent
  let feed

  beforeEach(() => {
    vi.useFakeTimers()
    sent = []
    feed = createRendererFeed({ send: (channel, payload) => sent.push([channel, payload]), intervalMs: 250 })
  })

  afterEach(() => { vi.useRealTimers() })

  it('sends the first change after a quiet spell at once', () => {
    feed.job(job('a', 'TRANSFERRING'))

    expect(sent).toEqual([['queue:updated', { type: 'updated', job: job('a', 'TRANSFERRING') }]])
  })

  it('sends at most once per interval while busy, and only each job\'s latest state', () => {
    feed.job(job('a', 'TRANSFERRING'))
    sent.length = 0

    for (let index = 0; index < 50; index++) {
      feed.job(job(`f${index}`, 'TRANSFERRING'))
      feed.job(job(`f${index}`, 'DONE'))
    }
    feed.job(job('a', 'DONE'))
    vi.advanceTimersByTime(249)
    expect(sent).toEqual([])

    vi.advanceTimersByTime(1)
    expect(sent).toHaveLength(51)
    expect(sent.every(([channel, payload]) => channel === 'queue:updated' && payload.job.status === 'DONE')).toBe(true)
    expect(sent.map(([, payload]) => payload.job.id)).toContain('a')
  })

  it('always sends what is still waiting once the burst ends', () => {
    feed.job(job('a', 'TRANSFERRING'))
    feed.job(job('a', 'DONE'))

    vi.advanceTimersByTime(250)

    expect(sent.map(([, payload]) => payload.job.status)).toEqual(['TRANSFERRING', 'DONE'])
  })

  it('sends each job\'s latest progress after its state, and drops ticks for jobs that settled', () => {
    feed.job(job('quiet', 'PENDING'))
    sent.length = 0
    feed.job(job('a', 'TRANSFERRING'))
    feed.progress(tick('a', 10))
    feed.progress(tick('a', 60))
    feed.progress(tick('b', 30))
    feed.progress(tick('c', 90))
    feed.job(job('c', 'DONE'))

    vi.advanceTimersByTime(250)

    expect(sent).toEqual([
      ['queue:updated', { type: 'updated', job: job('a', 'TRANSFERRING') }],
      ['queue:updated', { type: 'updated', job: job('c', 'DONE') }],
      ['transfer:progress', tick('a', 60)],
      ['transfer:progress', tick('b', 30)],
    ])
  })

  it('sends a user action at once, after the states waiting before it', () => {
    feed.job(job('quiet', 'PENDING'))
    sent.length = 0
    feed.job(job('a', 'TRANSFERRING'))

    feed.now('queue:updated', { type: 'removed', jobId: 'b' })

    expect(sent).toEqual([
      ['queue:updated', { type: 'updated', job: job('a', 'TRANSFERRING') }],
      ['queue:updated', { type: 'removed', jobId: 'b' }],
    ])
    vi.advanceTimersByTime(1000)
    expect(sent).toHaveLength(2)
  })
})
