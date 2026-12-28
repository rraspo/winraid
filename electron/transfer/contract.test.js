// @vitest-environment node
//
// TRANSFER ENGINE CONTRACT SUITE
//
// Characterises what the transfer engine does, at the engine boundary
// { start, stop, pause, resume, interrupt, enqueue, on(event) }, with the queue
// store and the remote faked. It describes behaviour, not structure: the
// engine may be re-wired (shared connections, parallel jobs, another
// language) and these scenarios must keep holding. contract-harness.js is the
// only file that knows how the engine is built; repoint it, never edit this.
//
// Events: started, progress, done, skipped, conflict, failed, requeued
// (plus cancelled, emitted by the harness when the user cancels a row).
// jsdom-free: real temp files stand in for the watched folder, an in-memory
// SFTP server stands in for the NAS. The SMB backend is not covered here (it
// needs Windows UNC paths); its rules are identical and covered by its own
// unit tests.
//
// RULES THE ENGINE KEEPS (each is asserted below)
//
//  Queue and scheduling
//   R1  Jobs start oldest first; a job that fails does not block the next.
//   R2  Nothing is dequeued before start, after stop, or while paused. Pause
//       and stop never abort the transfers already running; they finish.
//       Starting twice is the same as starting once.
//   R3  A job moves PENDING -> TRANSFERRING -> DONE (progress 1) or ERROR
//       (errorMsg set). Progress is reported while it runs; the renderer feed
//       is throttled but the final tick (100%) is always sent.
//   R4  A job whose connection was deleted fails "Connection not found or
//       deleted."; an unknown connection type fails "Backend init failed: ...".
//
//  Where and how a file lands
//   R5  Remote path = (job.remoteDest ?? connection remote root) + relPath.
//   R6  Missing remote directories are created, parents first (mkdir -p);
//       existing ones are not recreated.
//   R7  The source's atime/mtime are copied to the remote file (whole
//       seconds). A failure to set them is only logged; the job is still DONE.
//   R8  The SFTP link is opened with a 10 s ready timeout and without
//       recording host keys (the worker never writes config); keepalives are
//       sent every 10 s and the link is dropped after 3 missed (so a dead link
//       is noticed).
//
//  Same name already on the remote
//   R9  Copy connections: a remote file of the SAME SIZE counts as already
//       transferred -> "skipped", job DONE, nothing uploaded, no "complete"
//       notification, no activity entry. A different size is overwritten.
//   R10 Delete-local connections (operation "move", or folderMode
//       "mirror_clean"): a fresh job never skips past or overwrites a remote
//       file it did not write. With renameDuplicates it lands as "name (n).ext"
//       (first free n) and reports that name; without, it is a "conflict":
//       job ERROR "Already exists on remote - local file kept", a failure
//       notification and activity entry, nothing uploaded, local file kept.
//       A conflict is final (not retried by itself).
//   R11 The path a job resolved to (targetRelPath) is stored before the first
//       byte is written. A job that already has one resumes there: whatever is
//       at that path is its own partial upload (never a conflict, never
//       renamed again); same size -> skip, otherwise upload again from byte 0.
//
//  The local source
//   R12 Delete-local connections remove the source (Recycle Bin first, an
//       outright delete if the bin refuses) only after the upload completed.
//       Never after a failure, a network requeue or a conflict. A skip deletes
//       it only on a "move" connection whose job resumes its own upload
//       (targetRelPath set): the remote copy is then the job's, finished before
//       the app went down. mirror_clean keeps it on a skip (R13).
//   R13 mirror_clean also removes emptied parent folders up to, never
//       including, the watched root, unless keepEmptyDirs; only after a real
//       transfer (not a skip). Folders that still hold anything stay.
//   R14 A job cancelled while it was uploading is aborted within a second and
//       is not overwritten with DONE: it stays ERROR "Cancelled", the local
//       source is kept even on a delete-local connection, no completion
//       notification, and a network error from the aborted upload never puts
//       it back to PENDING. The queue moves on to the next job.
//       Cancelling a PENDING job removes it.
//
//  Failure handling
//   R15 Network errors do not fail a job; it goes back to PENDING (progress 0)
//       and every job of that configured connection waits: 5 s, doubling per
//       consecutive failure, up to 60 s. Other connections' jobs go on. Network = codes ABORT_ERR ECONNRESET ECONNREFUSED ECONNABORTED
//       ETIMEDOUT EPIPE EHOSTUNREACH EHOSTDOWN ENETUNREACH ENETDOWN ENOTFOUND
//       EAI_AGAIN, or messages "Keepalive timeout", "Timed out while waiting
//       for handshake", "No response from server", "Not connected",
//       "Connection lost", "Channel open failure".
//   R16 A completed transfer (including a skip) resets that connection's
//       backoff.
//   R17 interrupt() (the PC woke from sleep): resets the backoff; if a
//       transfer is running it is aborted and requeued without any wait and
//       retried at once. Idle, it only resets the backoff.
//   R18 Any other error fails the job (ERROR, no backoff, queue goes on, local
//       file kept, failure notification + activity entry) with a short message:
//       missing source "Source file not found", "No such file" -> "Remote path
//       not found", "Permission denied", "Authentication failed", timeouts
//       "Connection timed out"; anything else as is, cut to 60 chars with an
//       ellipsis.
//   R19 After a mid-transfer disconnect the partial remote file is replaced by
//       the retry (size differs), at the same path (R11).
//
//  Restart
//   R20 The queue survives the app quitting; a job that was TRANSFERRING comes
//       back PENDING and is transferred again; DONE jobs are not repeated.
//
//  The SSH connection
//   R21 Each configured connection has at most one SSH connection, opened on
//       its first job and reused by every job after it; two configured
//       connections never share one.
//   R22 It is closed after 30 s with no job (measured on the engine's clock,
//       which advanceTime moves), and on stop() or quit. The next job opens a
//       new one.
//   R23 A connection that errors or that the server closes is never reused:
//       the job it was carrying is requeued (R15) and the retry opens a fresh
//       connection, even when the close reaches no pending request (an SFTP
//       reply that never comes must not hang the queue). A connection closed while idle is replaced on the next job
//       without failing or requeueing it.
//   R25 The queue drains back to back: when a job ends or one is enqueued the
//       next starts at once, with no poll gap.
//   R26 Up to N jobs run at once (config transferConcurrency, default 4,
//       clamped to 1..8), sharing the connection; each reports its own
//       progress. Two jobs that land on the same remote path never run at
//       once. Cancelling one leaves the others running.
//   R24 An authentication failure makes one connection attempt and fails every
//       PENDING job of that configured connection with "Authentication
//       failed" (a wrong password must not be tried once per file: the NAS may
//       ban the address). Other connections' jobs are unaffected; a job queued
//       afterwards tries again.
//
// CURRENT BEHAVIOUR, questionable (kept as is; each is marked where tested):
//   Q3  ECONNREFUSED is a network error: a refused connection never fails a
//       job, it is retried forever with backoff ("Connection refused" in the
//       error mapping is unreachable).
//   Q5  Same-size is the only integrity check: a different file of equal size
//       counts as already transferred on a copy connection.

import { describe, it, expect, afterEach } from 'vitest'
import { rmSync } from 'fs'
import { join } from 'path'
import { createEngine } from './contract-harness.js'

const REMOTE = '/mnt/user/media'
const POLL = 800
const live = []

async function boot(options) {
  const engine = await createEngine(options)
  live.push(engine)
  return engine
}

afterEach(() => {
  while (live.length) live.pop().dispose()
})

function error(code, message = code) {
  return Object.assign(new Error(message), { code })
}

const MOVE = { operation: 'move' }
const MOVE_RENAME = { operation: 'move', renameDuplicates: true }
const MIRROR_CLEAN = { folderMode: 'mirror_clean' }
const BODY = 'x'.repeat(1000)

// ---------------------------------------------------------------------------
describe('a transfer end to end', () => {
  it('uploads to remote root + relPath, creating missing folders parents-first, and reports its progress', async () => {
    const engine = await boot()
    const src = engine.localFile('show/season1/ep1.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'show/season1/ep1.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'DONE', progress: 1 })
    expect(engine.nas.file(`${REMOTE}/show/season1/ep1.mkv`).size).toBe(1000)
    expect(engine.nas.mkdirCalls).toEqual(['/mnt', '/mnt/user', REMOTE, `${REMOTE}/show`, `${REMOTE}/show/season1`])
    const types = engine.events.map((event) => event.type)
    expect(types[0]).toBe('started')
    expect(types.at(-1)).toBe('done')
    expect(engine.eventsOf('progress').at(-1)).toMatchObject({ jobId: id, percent: 100, bytesTransferred: 1000, totalBytes: 1000 })
    expect(engine.notifications).toContainEqual({ title: 'Transfer complete', body: 'ep1.mkv' })
    expect(engine.activity).toHaveLength(1)
    expect(engine.activity[0]).toMatchObject({ type: 'upload', level: 'info', connectionId: 'conn-1' })
    expect(engine.localExists(src)).toBe(true) // a copy connection never removes the source
  })

  it('does not recreate folders that already exist', async () => {
    const engine = await boot()
    engine.nas.seedDir(REMOTE)
    engine.nas.seedDir(`${REMOTE}/show`)
    engine.enqueue(engine.localFile('show/a.mkv'), { relPath: 'show/a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.mkdirCalls).toEqual([])
    expect(engine.nas.has(`${REMOTE}/show/a.mkv`)).toBe(true)
  })

  it('lands a dropped job under its remoteDest instead of the connection root', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv', remoteDest: '/mnt/user/other/dropped' })
    engine.start()
    await engine.drain()

    expect(engine.nas.has('/mnt/user/other/dropped/b.mkv')).toBe(true)
    expect(engine.nas.has(`${REMOTE}/b.mkv`)).toBe(false)
  })

  it('preserves the source timestamps on the remote file', async () => {
    const engine = await boot()
    const src = engine.localFile('t.mkv', BODY, { mtime: 1_700_000_000 })
    engine.enqueue(src, { relPath: 't.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.file(`${REMOTE}/t.mkv`)).toMatchObject({ mtime: 1_700_000_000, atime: 1_700_000_000 })
  })

  it('still finishes the job when the timestamps cannot be set', async () => {
    const engine = await boot()
    engine.nas.setstatError = new Error('Failure')
    const id = engine.enqueue(engine.localFile('t.mkv'), { relPath: 't.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.file(`${REMOTE}/t.mkv`).size).toBe(1000)
  })

  it('throttles progress events but always sends the final 100%', async () => {
    const engine = await boot()
    engine.nas.scriptNext(async (ctx) => {
      for (let step = 1; step <= 9; step++) ctx.step(step * 100)
      ctx.writePartial(ctx.size)
      ctx.step(ctx.size)
    })
    const id = engine.enqueue(engine.localFile('p.mkv'), { relPath: 'p.mkv' })
    engine.start()
    await engine.drain()

    const progress = engine.eventsOf('progress')
    expect(progress.length).toBeGreaterThan(0)
    expect(progress.length).toBeLessThan(10)
    expect(progress.at(-1).percent).toBe(100)
    expect(engine.job(id).progress).toBe(1)
  })

  it('starts jobs oldest first, and a failed job does not block the next one', async () => {
    const engine = await boot()
    const first = engine.enqueue(engine.localFile('one.mkv'), { relPath: 'one.mkv' })
    const second = engine.enqueue(engine.localFile('two.mkv'), { relPath: 'two.mkv' })
    const third = engine.enqueue(engine.localFile('three.mkv'), { relPath: 'three.mkv' })
    rmSync(join(engine.watchDir, 'two.mkv'))
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('started').map((event) => event.jobId)).toEqual([first, second, third])
    expect(engine.job(first).status).toBe('DONE')
    expect(engine.job(second).status).toBe('ERROR')
    expect(engine.job(third).status).toBe('DONE')
  })
})

// ---------------------------------------------------------------------------
describe('a name that already exists on the remote', () => {
  it('skips a copy job when the remote holds a same-size file', async () => {
    const engine = await boot()
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    const src = engine.localFile('a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('skipped')).toEqual([{ type: 'skipped', jobId: id }])
    expect(engine.eventsOf('done')).toHaveLength(0)
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.putCalls).toHaveLength(0)
    expect(engine.notifications.filter((n) => n.title === 'Transfer complete')).toHaveLength(0)
    expect(engine.activity).toHaveLength(0)
    expect(engine.localExists(src)).toBe(true)
  })

  // CURRENT BEHAVIOUR, questionable: size is the only integrity check, so an
  // unrelated file of equal size is taken for the same file.
  it('treats any same-size remote file as already transferred', async () => {
    const engine = await boot()
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    engine.enqueue(engine.localFile('a.mkv', 'y'.repeat(1000)), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('skipped')).toHaveLength(1)
    expect(engine.nas.putCalls).toHaveLength(0)
  })

  it('uploads over a remote file of a different size', async () => {
    const engine = await boot()
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 400)
    const id = engine.enqueue(engine.localFile('a.mkv', BODY), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('done')).toHaveLength(1)
    expect(engine.nas.file(`${REMOTE}/a.mkv`).size).toBe(1000)
    expect(engine.job(id).status).toBe('DONE')
  })

  for (const [label, connection] of [['move', MOVE], ['mirror_clean', MIRROR_CLEAN]]) {
    it(`reports a conflict on a ${label} connection and keeps everything (even for a same-size remote file)`, async () => {
      const engine = await boot({ connection })
      engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
      const src = engine.localFile('a.mkv', BODY)
      const id = engine.enqueue(src, { relPath: 'a.mkv' })
      engine.start()
      await engine.drain()
      await engine.runFor(5_000)

      expect(engine.eventsOf('conflict')).toEqual([
        { type: 'conflict', jobId: id, message: 'Already exists on remote \u2014 local file kept' },
      ])
      expect(engine.eventsOf('skipped')).toHaveLength(0)
      expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Already exists on remote \u2014 local file kept' })
      expect(engine.nas.putCalls).toHaveLength(0)
      expect(engine.nas.file(`${REMOTE}/a.mkv`).size).toBe(1000)
      expect(engine.localExists(src)).toBe(true)
      expect(engine.notifications).toContainEqual({ title: 'Transfer failed', body: 'a.mkv: Already exists on remote \u2014 local file kept' })
      expect(engine.activity).toHaveLength(1)
      expect(engine.activity[0]).toMatchObject({ type: 'upload', level: 'error' })
      expect(engine.eventsOf('started')).toHaveLength(1) // a conflict is final, not retried
    })
  }

  it('lands next to it as "name (n).ext" when renameDuplicates is on, and removes the source', async () => {
    const engine = await boot({ connection: MOVE_RENAME })
    engine.nas.seedFile(`${REMOTE}/show/a.mkv`, 1000)
    engine.nas.seedFile(`${REMOTE}/show/a (1).mkv`, 5)
    const src = engine.localFile('show/a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'show/a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.file(`${REMOTE}/show/a (2).mkv`).size).toBe(1000)
    expect(engine.nas.file(`${REMOTE}/show/a.mkv`).size).toBe(1000)
    expect(engine.nas.file(`${REMOTE}/show/a (1).mkv`).size).toBe(5)
    expect(engine.eventsOf('done')).toEqual([{ type: 'done', jobId: id, landedName: 'a (2).mkv' }])
    expect(engine.job(id).targetRelPath).toBe('show/a (2).mkv')
    expect(engine.localExists(src)).toBe(false)
  })

  it('stores the resolved target before the first byte is written', async () => {
    const engine = await boot({ connection: MOVE_RENAME })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    const seenDuringUpload = []
    engine.nas.scriptNext(async (ctx) => {
      seenDuringUpload.push(engine.job(id).targetRelPath)
      ctx.complete()
    })
    engine.start()
    await engine.drain()

    expect(seenDuringUpload).toEqual(['a (1).mkv'])
  })

  it('resumes a job that already began: its own partial file is not a conflict and is not renamed again', async () => {
    const engine = await boot({ connection: MOVE_RENAME })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000) // someone else's file
    engine.nas.seedFile(`${REMOTE}/a (1).mkv`, 300) // this job's earlier partial upload
    const src = engine.localFile('a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'a.mkv', targetRelPath: 'a (1).mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.putCalls.map((call) => call.remote)).toEqual([`${REMOTE}/a (1).mkv`])
    expect(engine.nas.file(`${REMOTE}/a (1).mkv`).size).toBe(1000)
    expect(engine.nas.has(`${REMOTE}/a (2).mkv`)).toBe(false)
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.localExists(src)).toBe(false)
  })

  // The app died after the upload finished but before the source was
  // deleted: the remote copy is the job's own, so the move is completed.
  it('finishes the move of a resumed delete-local job whose remote copy is complete', async () => {
    const engine = await boot({ connection: MOVE })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    const src = engine.localFile('a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'a.mkv', targetRelPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('skipped')).toEqual([{ type: 'skipped', jobId: id }])
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.putCalls).toHaveLength(0)
    expect(engine.localExists(src)).toBe(false)
  })
})

// ---------------------------------------------------------------------------
describe('deleting the local source', () => {
  it('removes it through the Recycle Bin only after the upload completed (move)', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('m.mkv', BODY)
    let existedWhileUploading = null
    engine.nas.scriptNext(async (ctx) => {
      existedWhileUploading = engine.localExists(src)
      ctx.complete()
    })
    engine.enqueue(src, { relPath: 'm.mkv' })
    engine.start()
    await engine.drain()

    expect(existedWhileUploading).toBe(true)
    expect(engine.nas.file(`${REMOTE}/m.mkv`).size).toBe(1000)
    expect(engine.nas.trashed).toEqual([src])
    expect(engine.localExists(src)).toBe(false)
  })

  it('deletes outright when the Recycle Bin refuses, so a move still leaves nothing behind', async () => {
    const engine = await boot({ connection: MOVE })
    engine.nas.trashRefused = true
    const src = engine.localFile('m.mkv')
    engine.enqueue(src, { relPath: 'm.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.trashed).toEqual([])
    expect(engine.localExists(src)).toBe(false)
  })

  it('keeps the source while the upload is still running', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('m.mkv')
    const hold = engine.nas.holdNext()
    engine.enqueue(src, { relPath: 'm.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)
    await engine.runFor(2_000)
    expect(engine.localExists(src)).toBe(true)

    hold.release()
    await engine.drain()
    expect(engine.localExists(src)).toBe(false)
  })

  it('keeps the source when the upload fails', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('m.mkv')
    engine.nas.failNext(error('EACCES', 'Permission denied'))
    const id = engine.enqueue(src, { relPath: 'm.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id).status).toBe('ERROR')
    expect(engine.localExists(src)).toBe(true)
    expect(engine.nas.trashed).toEqual([])
  })

  it('keeps the source when the network drops, and removes it once the retry completes', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('m.mkv')
    engine.nas.failNext(error('ECONNRESET'), { bytes: 300 })
    const id = engine.enqueue(src, { relPath: 'm.mkv' })
    engine.start()
    await engine.until(() => engine.job(id).status === 'PENDING' && engine.eventsOf('requeued').length === 1)
    expect(engine.localExists(src)).toBe(true)

    await engine.drain()
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.localExists(src)).toBe(false)
  })

  it('never deletes on a copy connection', async () => {
    const engine = await boot({ connection: { operation: 'copy', folderMode: 'mirror' } })
    const src = engine.localFile('c.mkv')
    engine.enqueue(src, { relPath: 'c.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.localExists(src)).toBe(true)
  })

  describe('mirror_clean pruning of emptied folders', () => {
    it('removes emptied parents up to, never including, the watched root', async () => {
      const engine = await boot({ connection: MIRROR_CLEAN })
      const src = engine.localFile('a/b/f.mkv')
      engine.enqueue(src, { relPath: 'a/b/f.mkv' })
      engine.start()
      await engine.drain()

      expect(engine.localExists(src)).toBe(false)
      expect(engine.localExists(join(engine.watchDir, 'a/b'))).toBe(false)
      expect(engine.localExists(join(engine.watchDir, 'a'))).toBe(false)
      expect(engine.localExists(engine.watchDir)).toBe(true)
    })

    it('keeps a folder that still holds something', async () => {
      const engine = await boot({ connection: MIRROR_CLEAN })
      engine.localFile('a/other.mkv')
      const src = engine.localFile('a/b/f.mkv')
      engine.enqueue(src, { relPath: 'a/b/f.mkv' })
      engine.start()
      await engine.drain()

      expect(engine.localExists(join(engine.watchDir, 'a/b'))).toBe(false)
      expect(engine.localExists(join(engine.watchDir, 'a/other.mkv'))).toBe(true)
    })

    it('keeps the folder structure when keepEmptyDirs is set', async () => {
      const engine = await boot({ connection: { ...MIRROR_CLEAN, keepEmptyDirs: true } })
      const src = engine.localFile('a/b/f.mkv')
      engine.enqueue(src, { relPath: 'a/b/f.mkv' })
      engine.start()
      await engine.drain()

      expect(engine.localExists(src)).toBe(false)
      expect(engine.localExists(join(engine.watchDir, 'a/b'))).toBe(true)
    })

    it('does not prune after a skip (the source was left in place)', async () => {
      const engine = await boot({ connection: MIRROR_CLEAN })
      engine.nas.seedFile(`${REMOTE}/a/b/f.mkv`, 1000)
      const src = engine.localFile('a/b/f.mkv', BODY)
      engine.enqueue(src, { relPath: 'a/b/f.mkv', targetRelPath: 'a/b/f.mkv' })
      engine.start()
      await engine.drain()

      expect(engine.eventsOf('skipped')).toHaveLength(1)
      expect(engine.localExists(src)).toBe(true)
    })
  })
})

// ---------------------------------------------------------------------------
describe('cancelling', () => {
  it('keeps the job cancelled, the local source and the written bytes when cancelled mid-transfer', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('c.mkv', BODY)
    const hold = engine.nas.holdNext()
    const id = engine.enqueue(src, { relPath: 'c.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    engine.cancel(id)
    hold.release()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Cancelled' })
    expect(engine.eventsOf('done')).toHaveLength(0)
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.eventsOf('cancelled')).toHaveLength(1)
    expect(engine.notifications.filter((n) => n.title === 'Transfer complete')).toHaveLength(0)
    expect(engine.activity).toHaveLength(0)
    expect(engine.localExists(src)).toBe(true)
  })

  it('does not start the next job from the cancelled one being overwritten', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    const hold = engine.nas.holdNext()
    const first = engine.enqueue(engine.localFile('c1.mkv'), { relPath: 'c1.mkv' })
    const second = engine.enqueue(engine.localFile('c2.mkv'), { relPath: 'c2.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)
    engine.cancel(first)
    hold.release()
    await engine.drain()

    expect(engine.job(first).status).toBe('ERROR')
    expect(engine.job(second).status).toBe('DONE')
  })

  it('removes a cancelled PENDING job from the queue so it is never transferred', async () => {
    const engine = await boot()
    const id = engine.enqueue(engine.localFile('c.mkv'), { relPath: 'c.mkv' })
    engine.cancel(id)
    engine.start()
    await engine.runFor(3_000)

    expect(engine.job(id)).toBeUndefined()
    expect(engine.nas.connects).toHaveLength(0)
  })

  it('stays cancelled when the cancelled transfer then dies on a network error', async () => {
    const engine = await boot()
    engine.nas.scriptNext(async () => {
      await new Promise((resolve) => setTimeout(resolve, 150))
      throw error('ECONNRESET')
    })
    const id = engine.enqueue(engine.localFile('c.mkv'), { relPath: 'c.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)
    engine.cancel(id)
    await engine.runFor(10_000)

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Cancelled' })
    expect(engine.eventsOf('requeued')).toHaveLength(0)
    expect(engine.nas.putCalls).toHaveLength(1)
  })

  it('aborts the upload in flight within a second and moves on to the next job', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    engine.nas.holdNext() // never released: only an abort ends this upload
    const first = engine.enqueue(engine.localFile('c1.mkv'), { relPath: 'c1.mkv' })
    const second = engine.enqueue(engine.localFile('c2.mkv'), { relPath: 'c2.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    const cancelledAt = Date.now()
    engine.cancel(first)
    await engine.until(() => engine.job(second)?.status === 'DONE', { polls: 8 })

    const secondStarted = engine.eventsOf('started')[1]
    expect(secondStarted.jobId).toBe(second)
    expect(engine.job(first)).toMatchObject({ status: 'ERROR', errorMsg: 'Cancelled' })
    expect(Date.now() - cancelledAt).toBeLessThanOrEqual(1_000 + 2 * POLL)
    expect(engine.eventsOf('failed')).toHaveLength(0)
  })
})

// ---------------------------------------------------------------------------
describe('failures that end the job', () => {
  it('fails on bad credentials without backing off, keeping the local file', async () => {
    const engine = await boot()
    engine.nas.connectError = new Error('All configured authentication methods failed')
    const src = engine.localFile('a.mkv')
    const id = engine.enqueue(src, { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('failed')).toEqual([{ type: 'failed', jobId: id, message: 'Authentication failed' }])
    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Authentication failed' })
    expect(engine.notifications).toContainEqual({ title: 'Transfer failed', body: 'a.mkv: Authentication failed' })
    expect(engine.activity[0]).toMatchObject({ type: 'upload', level: 'error', connectionId: 'conn-1' })
    expect(engine.localExists(src)).toBe(true)

    // no backoff: the next job is picked up on the very next poll
    engine.nas.connectError = null
    const next = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    await engine.advanceTime(POLL)
    await engine.until(() => engine.job(next).status === 'DONE', { polls: 2 })
  })

  it('fails with the remote-full error, keeps the source and goes on to the next job', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('big.mkv')
    engine.nas.failNext(error(4, 'No space left on device'), { bytes: 300 })
    const id = engine.enqueue(src, { relPath: 'big.mkv' })
    const next = engine.enqueue(engine.localFile('small.mkv'), { relPath: 'small.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'No space left on device' })
    expect(engine.localExists(src)).toBe(true)
    expect(engine.job(next).status).toBe('DONE')
  })

  it('fails when the local file vanished before the upload', async () => {
    const engine = await boot()
    const src = engine.localFile('gone.mkv')
    const id = engine.enqueue(src, { relPath: 'gone.mkv' })
    rmSync(src)
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Source file not found' })
    expect(engine.nas.putCalls).toHaveLength(0)
    expect(engine.eventsOf('failed')).toHaveLength(1)
    expect(engine.notifications).toContainEqual({ title: 'Transfer failed', body: 'gone.mkv: Source file not found' })
  })

  it('fails a job whose connection was deleted', async () => {
    const engine = await boot()
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv', connectionId: 'deleted-connection' })
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Connection not found or deleted.' })
    expect(engine.nas.connects).toHaveLength(0)
  })

  it('fails a job whose connection type has no backend', async () => {
    const engine = await boot({ connections: [{ id: 'conn-x', type: 'ftp', name: 'Old' }] })
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv', connectionId: 'conn-x' })
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: 'Backend init failed: Unknown connection type: "ftp"' })
  })

  it.each([
    ['a permission error', error('EACCES', 'Permission denied'), 'Permission denied'],
    ['a missing remote folder', new Error('No such file'), 'Remote path not found'],
    ['a vanished source reported by the transport', error('ENOENT', 'ENOENT: no such file'), 'Source file not found'],
    ['a timeout message', new Error('Operation timed out'), 'Connection timed out'],
    ['an SFTP failure', error(4, 'Failure'), 'Failure'],
    ['a long message', new Error('x'.repeat(90)), `${'x'.repeat(57)}\u2026`],
  ])('maps %s to a short user-facing message and does not retry', async (_label, thrown, expected) => {
    const engine = await boot()
    engine.nas.failNext(thrown)
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id)).toMatchObject({ status: 'ERROR', errorMsg: expected })
    expect(engine.eventsOf('requeued')).toHaveLength(0)
  })
})

// ---------------------------------------------------------------------------
describe('network failures requeue instead of failing', () => {
  // CURRENT BEHAVIOUR, questionable: a refused connection is a network error,
  // so the job waits forever instead of ending as "Connection refused".
  it('requeues a refused connection and succeeds once the NAS answers', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNREFUSED', 'connect ECONNREFUSED 10.0.0.1:22')
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('requeued').length === 1)

    expect(engine.job(id)).toMatchObject({ status: 'PENDING', progress: 0 })
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.notifications).toHaveLength(0)

    engine.nas.connectError = null
    await engine.drain({ polls: 60 })
    expect(engine.job(id).status).toBe('DONE')
  })

  it('requeues a mid-transfer disconnect and the retry replaces the partial file at the same path', async () => {
    const engine = await boot()
    engine.nas.failNext(error('ECONNRESET'), { bytes: 300 })
    const id = engine.enqueue(engine.localFile('a.mkv', BODY), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('requeued').length === 1)

    expect(engine.job(id)).toMatchObject({ status: 'PENDING', progress: 0, targetRelPath: 'a.mkv' })
    expect(engine.nas.file(`${REMOTE}/a.mkv`).size).toBe(300)

    await engine.drain({ polls: 60 })
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.file(`${REMOTE}/a.mkv`).size).toBe(1000)
    expect(engine.eventsOf('done')).toHaveLength(1)
    expect(engine.eventsOf('failed')).toHaveLength(0)
  })

  it('retries a renamed upload at the name it already chose (never "(2)")', async () => {
    const engine = await boot({ connection: MOVE_RENAME })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    engine.nas.failNext(error('ECONNRESET'), { bytes: 300 })
    const src = engine.localFile('a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'a.mkv' })
    engine.start()
    await engine.drain({ polls: 60 })

    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.file(`${REMOTE}/a (1).mkv`).size).toBe(1000)
    expect(engine.nas.has(`${REMOTE}/a (2).mkv`)).toBe(false)
    expect(engine.eventsOf('done')[0].landedName).toBe('a (1).mkv')
    expect(engine.localExists(src)).toBe(false)
  })

  it.each([
    'ABORT_ERR', 'ECONNRESET', 'ECONNREFUSED', 'ECONNABORTED', 'ETIMEDOUT', 'EPIPE',
    'EHOSTUNREACH', 'EHOSTDOWN', 'ENETUNREACH', 'ENETDOWN', 'ENOTFOUND', 'EAI_AGAIN',
  ])('treats code %s as a network failure', async (code) => {
    const engine = await boot()
    engine.nas.failNext(error(code))
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('requeued').length === 1)

    expect(engine.job(id).status).toBe('PENDING')
    expect(engine.eventsOf('failed')).toHaveLength(0)
  })

  it.each([
    'Keepalive timeout', 'Timed out while waiting for handshake', 'No response from server',
    'Not connected', 'Connection lost', 'Channel open failure',
  ])('treats the message "%s" as a network failure', async (message) => {
    const engine = await boot()
    engine.nas.failNext(new Error(message))
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('requeued').length === 1)

    expect(engine.job(id).status).toBe('PENDING')
    expect(engine.eventsOf('failed')).toHaveLength(0)
  })
})

// ---------------------------------------------------------------------------
describe('backoff', () => {
  const gaps = (engine) => engine.nas.connects.slice(1).map((connect, index) => connect.at - engine.nas.connects[index].at)

  it('waits 5 s, doubling per consecutive failure, up to a minute', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNRESET')
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.runFor(210_000)

    const observed = gaps(engine).slice(0, 6)
    const expected = [5_000, 10_000, 20_000, 40_000, 60_000, 60_000]
    expect(observed).toHaveLength(6)
    observed.forEach((gap, index) => {
      expect(gap).toBeGreaterThanOrEqual(expected[index])
      expect(gap).toBeLessThan(expected[index] + 2 * POLL)
    })
  })

  it('starts over at 5 s after a transfer completes', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNRESET')
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.runFor(20_000) // two failures: next wait is 20 s
    engine.nas.connectError = null
    await engine.drain({ polls: 60 })

    engine.nas.connectError = error('ECONNRESET')
    engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    const before = engine.nas.connects.length
    await engine.runFor(20_000)

    const second = engine.nas.connects.slice(before)
    expect(second.length).toBeGreaterThanOrEqual(2)
    const gap = second[1].at - second[0].at
    expect(gap).toBeGreaterThanOrEqual(5_000)
    expect(gap).toBeLessThan(5_000 + 2 * POLL)
  })

  it('resets after a skip too', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNRESET')
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.runFor(20_000)
    engine.nas.connectError = null
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    await engine.drain({ polls: 60 })
    expect(engine.eventsOf('skipped')).toHaveLength(1)

    engine.nas.connectError = error('ECONNRESET')
    engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    const before = engine.nas.connects.length
    await engine.runFor(20_000)
    const second = engine.nas.connects.slice(before)
    expect(second[1].at - second[0].at).toBeLessThan(5_000 + 2 * POLL)
  })

  it('does not back off after a job fails for a non-network reason', async () => {
    const engine = await boot()
    engine.nas.failNext(error('EACCES', 'Permission denied'))
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    const next = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    engine.start()
    await engine.until(() => engine.job(next).status === 'DONE', { polls: 4 })
  })

  it('backs off only the unreachable connection; the others keep transferring', async () => {
    const engine = await boot({ connections: [] })
    engine.config.connections.push(
      { id: 'conn-1', type: 'sftp', name: 'Atlas', localFolder: engine.watchDir, sftp: { host: 'nas.local', port: 22, username: 'u', password: 'p', remotePath: REMOTE } },
      { id: 'conn-2', type: 'sftp', name: 'Backup', sftp: { host: 'other.local', port: 22, username: 'u', password: 'p', remotePath: '/b' } },
    )
    engine.nas.connectError = (cfg) => (cfg.host === 'nas.local' ? error('ECONNRESET') : null)
    const stuck = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv', connectionId: 'conn-1' })
    const other = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv', connectionId: 'conn-2' })
    engine.start()
    await engine.runFor(40_000)

    expect(engine.job(other).status).toBe('DONE')
    expect(engine.job(stuck).status).toBe('PENDING')
  })


  it('interrupt() clears the wait so the retry happens on the next poll', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNRESET')
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.runFor(16_000) // three failures: next wait is 20 s
    engine.nas.connectError = null
    const interruptedAt = Date.now()
    engine.interrupt('resume from sleep')
    await engine.until(() => engine.job(id).status === 'DONE', { polls: 4 })

    expect(Date.now() - interruptedAt).toBeLessThanOrEqual(3 * POLL)
  })

  it('interrupt() while idle changes nothing but the wait', async () => {
    const engine = await boot()
    engine.interrupt('resume from sleep')
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.job(id).status).toBe('DONE')
    expect(engine.eventsOf('requeued')).toHaveLength(0)
  })
})

// ---------------------------------------------------------------------------
describe('interrupting a transfer in flight', () => {
  it('aborts it, requeues without any wait and retries at once', async () => {
    const engine = await boot()
    const hold = engine.nas.holdNext() // the first attempt hangs on a dead link
    const id = engine.enqueue(engine.localFile('a.mkv', BODY), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    const interruptedAt = Date.now()
    engine.interrupt('resume from sleep')
    await engine.until(() => engine.job(id).status === 'DONE', { polls: 6 })

    expect(Date.now() - interruptedAt).toBeLessThanOrEqual(5 * POLL)
    expect(engine.eventsOf('requeued')).toHaveLength(1)
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.nas.connects).toHaveLength(2)
    expect(engine.nas.connectEnds).toBeGreaterThanOrEqual(1) // the dead link was closed
    expect(engine.nas.file(`${REMOTE}/a.mkv`).size).toBe(1000)
    hold.release()
  })
})

// ---------------------------------------------------------------------------
describe('start, stop, pause, resume', () => {
  it('does nothing until started', async () => {
    const engine = await boot()
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    await engine.runFor(3_000)

    expect(engine.job(id).status).toBe('PENDING')
    expect(engine.nas.connects).toHaveLength(0)
  })

  it('starting twice does not transfer a job twice', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    engine.start()
    await engine.drain()
    await engine.runFor(3_000)

    expect(engine.nas.putCalls).toHaveLength(1)
    expect(engine.eventsOf('done')).toHaveLength(1)
  })

  it('does not dequeue while paused, and carries on after resume', async () => {
    const engine = await boot()
    engine.pause()
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.runFor(3_000)
    expect(engine.job(id).status).toBe('PENDING')

    engine.resume()
    await engine.drain()
    expect(engine.job(id).status).toBe('DONE')
  })

  it('lets the transfer in flight finish when paused, then holds the rest', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    const hold = engine.nas.holdNext()
    const first = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    const second = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    engine.pause()
    hold.release()
    await engine.until(() => engine.job(first).status === 'DONE')
    await engine.runFor(3_000)

    expect(engine.job(second).status).toBe('PENDING')
  })

  it('lets the transfer in flight finish when stopped, then dequeues nothing more', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    const hold = engine.nas.holdNext()
    const first = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    const second = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    engine.stop()
    hold.release()
    await engine.until(() => engine.job(first).status === 'DONE')
    await engine.runFor(3_000)

    expect(engine.job(second).status).toBe('PENDING')

    engine.start()
    await engine.drain()
    expect(engine.job(second).status).toBe('DONE')
  })
})

// ---------------------------------------------------------------------------
describe('the app quitting', () => {
  it('re-queues a transfer cut off by quitting and finishes it after the restart', async () => {
    const engine = await boot({ connection: MOVE })
    const src = engine.localFile('q.mkv', BODY)
    engine.nas.scriptNext(async (ctx) => {
      ctx.writePartial(300)
      ctx.step(300)
      await new Promise(() => {}) // the process dies here
    })
    const id = engine.enqueue(src, { relPath: 'q.mkv' })
    engine.start()
    await engine.until(() => engine.nas.has(`${REMOTE}/q.mkv`)) // bytes are flowing
    expect(engine.job(id).status).toBe('TRANSFERRING')

    const restarted = await engine.restart()
    live.push(restarted)
    expect(restarted.job(id)).toMatchObject({ status: 'PENDING', srcPath: src })
    expect(restarted.localExists(src)).toBe(true)

    restarted.start()
    await restarted.drain()
    expect(restarted.job(id).status).toBe('DONE')
    expect(restarted.nas.file(`${REMOTE}/q.mkv`).size).toBe(1000)
    expect(restarted.localExists(src)).toBe(false)
  })

  it('keeps pending jobs and does not repeat finished ones', async () => {
    const engine = await boot()
    const done = engine.enqueue(engine.localFile('done.mkv'), { relPath: 'done.mkv' })
    engine.start()
    await engine.drain()
    engine.stop()
    const waiting = engine.enqueue(engine.localFile('waiting.mkv'), { relPath: 'waiting.mkv' })

    const restarted = await engine.restart()
    live.push(restarted)
    expect(restarted.job(done).status).toBe('DONE')
    expect(restarted.job(waiting).status).toBe('PENDING')

    restarted.start()
    await restarted.drain()
    expect(restarted.nas.putCalls.map((call) => call.remote)).toEqual([`${REMOTE}/done.mkv`, `${REMOTE}/waiting.mkv`])
  })

  it('persists the path an upload resolved to, so the restarted job resumes there', async () => {
    const engine = await boot({ connection: MOVE_RENAME })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    engine.nas.scriptNext(async (ctx) => {
      ctx.writePartial(300)
      await new Promise(() => {})
    })
    const id = engine.enqueue(engine.localFile('a.mkv', BODY), { relPath: 'a.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)
    await engine.until(() => engine.nas.has(`${REMOTE}/a (1).mkv`))

    const restarted = await engine.restart()
    live.push(restarted)
    expect(restarted.job(id)).toMatchObject({ status: 'PENDING', targetRelPath: 'a (1).mkv' })

    restarted.start()
    await restarted.drain()
    expect(restarted.nas.file(`${REMOTE}/a (1).mkv`).size).toBe(1000)
    expect(restarted.nas.has(`${REMOTE}/a (2).mkv`)).toBe(false)
  })
})

// ---------------------------------------------------------------------------
describe('how the link to the NAS is opened', () => {
  it('connects with the connection settings, a 10 s ready timeout and without pinning host keys', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.nas.connects[0].cfg).toMatchObject({ host: 'nas.local', port: 22, username: 'user', remotePath: REMOTE })
    expect(engine.nas.connects[0].options).toMatchObject({ readyTimeout: 10_000, pinHostKeys: false })
  })

  it('sends keepalives every 10 s and gives up after 3 missed, so a dead link is noticed', async () => {
    const engine = await boot()
    const config = await engine.sshConfigFor({ host: 'nas.local', username: 'user', password: ' secret ' })

    expect(config).toMatchObject({ host: 'nas.local', port: 22, username: 'user', password: 'secret', keepaliveInterval: 10_000, keepaliveCountMax: 3 })
  })
})

// ---------------------------------------------------------------------------
describe('the SSH connection', () => {
  const OTHER = { id: 'conn-2', type: 'sftp', name: 'Backup', sftp: { host: 'other.local', port: 22, username: 'u', password: 'p', remotePath: '/b' } }

  it('carries a whole batch on one connection', async () => {
    const engine = await boot()
    const ids = ['a', 'b', 'c', 'd', 'e'].map((name) => engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv` }))
    engine.start()
    await engine.drain()

    expect(ids.map((id) => engine.job(id).status)).toEqual(['DONE', 'DONE', 'DONE', 'DONE', 'DONE'])
    expect(engine.nas.connects).toHaveLength(1)
    expect(engine.nas.putCalls).toHaveLength(5)
  })

  it('keeps one connection per configured connection, never shared between them', async () => {
    const engine = await boot()
    engine.config.connections.push({ ...OTHER, localFolder: engine.watchDir })
    for (const name of ['a', 'b', 'c', 'd']) {
      engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv`, connectionId: name < 'c' ? 'conn-1' : 'conn-2' })
    }
    engine.enqueue(engine.localFile('e.mkv'), { relPath: 'e.mkv', connectionId: 'conn-1' })
    engine.start()
    await engine.drain()

    expect(engine.nas.connects.map((connect) => connect.cfg.host).sort()).toEqual(['nas.local', 'other.local'])
    expect(engine.jobs().every((job) => job.status === 'DONE')).toBe(true)
  })

  it('closes the connection after 30 s without a job, and the next job opens a new one', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    await engine.runFor(25_000)
    expect(engine.nas.openLinks.size).toBe(1)
    await engine.runFor(6_000 + 2 * POLL)
    expect(engine.nas.openLinks.size).toBe(0)

    const next = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    await engine.until(() => engine.job(next).status === 'DONE')
    expect(engine.nas.connects).toHaveLength(2)
  })

  it('keeps an idle connection open while jobs keep arriving', async () => {
    const engine = await boot()
    engine.start()
    for (const name of ['a', 'b', 'c']) {
      const id = engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv` })
      await engine.until(() => engine.job(id).status === 'DONE')
      await engine.runFor(20_000)
    }
    expect(engine.nas.connects).toHaveLength(1)
  })

  it('closes the connection on stop', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()
    expect(engine.nas.openLinks.size).toBe(1)

    engine.stop()
    await engine.runFor(POLL)
    expect(engine.nas.openLinks.size).toBe(0)
  })

  it('reopens a connection that dropped mid-batch and retries the job it was carrying', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    const ids = ['a', 'b', 'c'].map((name) => engine.enqueue(engine.localFile(`${name}.mkv`, BODY), { relPath: `${name}.mkv` }))
    engine.nas.scriptNext(async (ctx) => ctx.complete())
    engine.nas.scriptNext(async (ctx) => {
      ctx.writePartial(400)
      ctx.step(400)
      engine.nas.dropAll()
      throw error('ECONNRESET')
    })
    engine.start()
    await engine.drain({ polls: 60 })

    expect(ids.map((id) => engine.job(id).status)).toEqual(['DONE', 'DONE', 'DONE'])
    expect(engine.eventsOf('requeued').map((event) => event.jobId)).toEqual([ids[1]])
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.nas.connects).toHaveLength(2)
    expect(engine.nas.file(`${REMOTE}/b.mkv`).size).toBe(1000)
  })

  it('requeues a job whose connection closed under it without any error reaching the upload', async () => {
    const engine = await boot()
    engine.config.transferConcurrency = 1 // one transfer at a time is what this test describes
    engine.nas.holdNext() // the server went away mid-request: this reply never comes
    const ids = ['a', 'b'].map((name) => engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv` }))
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)

    const droppedAt = Date.now()
    engine.nas.dropAll()
    await engine.until(() => engine.eventsOf('requeued').length === 1, { polls: 4 })
    expect(Date.now() - droppedAt).toBeLessThanOrEqual(2 * POLL)
    await engine.drain({ polls: 60 })

    expect(ids.map((id) => engine.job(id).status)).toEqual(['DONE', 'DONE'])
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.nas.connects).toHaveLength(2)
  })

  it('never reuses a connection after an upload on it failed with a network error', async () => {
    const engine = await boot()
    engine.nas.failNext(error('EPIPE')) // the link is broken, though nothing reported a close
    const id = engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain({ polls: 60 })

    expect(engine.job(id).status).toBe('DONE')
    expect(engine.nas.connects).toHaveLength(2)
    expect(engine.nas.openLinks.size).toBe(1)
  })

  it('replaces a connection the server closed while idle, without failing or requeueing the next job', async () => {
    const engine = await boot()
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    engine.nas.dropAll()
    const next = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    await engine.until(() => engine.job(next).status === 'DONE', { polls: 4 })

    expect(engine.eventsOf('requeued')).toHaveLength(0)
    expect(engine.eventsOf('failed')).toHaveLength(0)
    expect(engine.nas.connects).toHaveLength(2)
  })

  it('fails every pending job of the connection after one rejected login', async () => {
    const engine = await boot()
    engine.config.connections.push({ ...OTHER, localFolder: engine.watchDir })
    engine.nas.connectError = (cfg) => (cfg.host === 'nas.local' ? new Error('All configured authentication methods failed') : null)
    const mine = ['a', 'b', 'c'].map((name) => engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv` }))
    const theirs = engine.enqueue(engine.localFile('d.mkv'), { relPath: 'd.mkv', connectionId: 'conn-2' })
    engine.start()
    await engine.drain()

    expect(mine.map((id) => engine.job(id))).toEqual(mine.map(() => expect.objectContaining({ status: 'ERROR', errorMsg: 'Authentication failed' })))
    expect(engine.nas.connects.filter((connect) => connect.cfg.host === 'nas.local')).toHaveLength(1)
    expect(engine.job(theirs).status).toBe('DONE')
    expect(engine.eventsOf('requeued')).toHaveLength(0)
  })

  it('tries again for a job queued after a rejected login', async () => {
    const engine = await boot()
    engine.nas.connectError = new Error('All configured authentication methods failed')
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    engine.nas.connectError = null // the password was corrected
    const next = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv' })
    await engine.until(() => engine.job(next).status === 'DONE', { polls: 4 })
    expect(engine.nas.connects).toHaveLength(2)
  })
})

// ---------------------------------------------------------------------------
describe('draining and running several transfers at once', () => {
  it('drains a full queue back to back, with no poll between jobs', async () => {
    const engine = await boot()
    const ids = Array.from({ length: 12 }, (_, index) => engine.enqueue(engine.localFile(`f${index}.mkv`), { relPath: `f${index}.mkv` }))
    engine.start()
    await engine.until(() => ids.every((id) => engine.job(id).status === 'DONE'), { polls: 1 })
    expect(engine.nas.putCalls).toHaveLength(12)
  })

  it('starts a job enqueued while idle at once', async () => {
    const engine = await boot()
    engine.start()
    await engine.runFor(2_000)
    const id = engine.enqueue(engine.localFile('late.mkv'), { relPath: 'late.mkv' })
    await engine.until(() => engine.job(id).status === 'DONE', { polls: 1 })
  })

  it('runs four transfers at once by default and starts the fifth when one ends', async () => {
    const engine = await boot()
    const holds = Array.from({ length: 5 }, () => engine.nas.holdNext())
    const ids = Array.from({ length: 5 }, (_, index) => engine.enqueue(engine.localFile(`p${index}.mkv`), { relPath: `p${index}.mkv` }))
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 4, { polls: 2 })
    await engine.runFor(2 * POLL)
    expect(engine.eventsOf('started')).toHaveLength(4)
    expect(engine.job(ids[4]).status).toBe('PENDING')
    expect(engine.nas.connects).toHaveLength(1)

    holds[0].release()
    await engine.until(() => engine.eventsOf('started').length === 5, { polls: 2 })
    holds.slice(1).forEach((hold) => hold.release())
    await engine.drain()
    expect(ids.map((id) => engine.job(id).status)).toEqual(['DONE', 'DONE', 'DONE', 'DONE', 'DONE'])
  })

  it.each([
    [1, 1], [2, 2], [8, 8], [20, 8], [0, 1], [-3, 1], ['many', 4],
  ])('with transferConcurrency %s runs %s at once', async (setting, expected) => {
    const engine = await boot()
    engine.config.transferConcurrency = setting
    const holds = Array.from({ length: 10 }, () => engine.nas.holdNext())
    Array.from({ length: 10 }, (_, index) => engine.enqueue(engine.localFile(`s${index}.mkv`), { relPath: `s${index}.mkv` }))
    engine.start()
    await engine.runFor(3 * POLL)
    expect(engine.eventsOf('started')).toHaveLength(expected)
    holds.forEach((hold) => hold.release())
    await engine.drain()
  })

  it('reports the progress of each job under its own id', async () => {
    const engine = await boot()
    const ids = ['a', 'b', 'c'].map((name) => engine.enqueue(engine.localFile(`${name}.mkv`), { relPath: `${name}.mkv` }))
    engine.start()
    await engine.drain()
    for (const id of ids) {
      expect(engine.eventsOf('progress').filter((event) => event.jobId === id).at(-1)).toMatchObject({ percent: 100, totalBytes: 1000 })
    }
  })

  it('never runs two jobs for the same remote path at once', async () => {
    const engine = await boot()
    const hold = engine.nas.holdNext()
    const first = engine.enqueue(engine.localFile('same.mkv', 'a'.repeat(500)), { relPath: 'same.mkv' })
    const second = engine.enqueue(engine.localFile('sub/same.mkv', 'b'.repeat(700)), { relPath: 'same.mkv' })
    const other = engine.enqueue(engine.localFile('other.mkv'), { relPath: 'other.mkv' })
    engine.start()
    await engine.until(() => engine.job(other).status === 'DONE', { polls: 2 })
    expect(engine.job(first).status).toBe('TRANSFERRING')
    expect(engine.job(second).status).toBe('PENDING')

    hold.release()
    await engine.drain()
    expect(engine.job(second).status).toBe('DONE')
    expect(engine.nas.file(`${REMOTE}/same.mkv`).size).toBe(700)
  })

  it('pause stops new jobs and lets every running one finish', async () => {
    const engine = await boot()
    const holds = Array.from({ length: 3 }, () => engine.nas.holdNext())
    const ids = Array.from({ length: 6 }, (_, index) => engine.enqueue(engine.localFile(`q${index}.mkv`), { relPath: `q${index}.mkv` }))
    engine.config.transferConcurrency = 3
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 3, { polls: 2 })
    engine.pause()
    holds.forEach((hold) => hold.release())
    await engine.runFor(5_000)

    expect(ids.slice(0, 3).map((id) => engine.job(id).status)).toEqual(['DONE', 'DONE', 'DONE'])
    expect(ids.slice(3).map((id) => engine.job(id).status)).toEqual(['PENDING', 'PENDING', 'PENDING'])
    engine.resume()
    await engine.drain()
    expect(engine.jobs().every((job) => job.status === 'DONE')).toBe(true)
  })

  it('cancelling one running job leaves the others running', async () => {
    const engine = await boot()
    const holds = Array.from({ length: 3 }, () => engine.nas.holdNext())
    const ids = Array.from({ length: 3 }, (_, index) => engine.enqueue(engine.localFile(`k${index}.mkv`), { relPath: `k${index}.mkv` }))
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 3, { polls: 2 })
    engine.cancel(ids[1])
    await engine.runFor(2 * POLL)
    expect(engine.job(ids[1])).toMatchObject({ status: 'ERROR', errorMsg: 'Cancelled' })
    expect(engine.job(ids[0]).status).toBe('TRANSFERRING')
    expect(engine.job(ids[2]).status).toBe('TRANSFERRING')

    holds[0].release()
    holds[2].release()
    await engine.drain()
    expect(engine.job(ids[0]).status).toBe('DONE')
    expect(engine.job(ids[2]).status).toBe('DONE')
  })

  it('deletes each moved source only after its own upload completed', async () => {
    const engine = await boot({ connection: MOVE })
    const holdSlow = engine.nas.holdNext()
    const slow = engine.localFile('slow.mkv', BODY)
    const fast = engine.localFile('fast.mkv', BODY)
    engine.enqueue(slow, { relPath: 'slow.mkv' })
    const fastId = engine.enqueue(fast, { relPath: 'fast.mkv' })
    engine.start()
    await engine.until(() => engine.job(fastId).status === 'DONE', { polls: 2 })
    await engine.runFor(POLL)

    expect(engine.localExists(fast)).toBe(false)
    expect(engine.localExists(slow)).toBe(true)
    holdSlow.release()
    await engine.drain()
    expect(engine.localExists(slow)).toBe(false)
  })

  it('backs every worker of a failing connection off together instead of each retrying', async () => {
    const engine = await boot()
    engine.nas.connectError = error('ECONNRESET')
    Array.from({ length: 6 }, (_, index) => engine.enqueue(engine.localFile(`b${index}.mkv`), { relPath: `b${index}.mkv` }))
    engine.start()
    await engine.runFor(4_000)
    expect(engine.nas.connects).toHaveLength(1)
    await engine.runFor(3_000)
    expect(engine.nas.connects).toHaveLength(2)
  })

  it('recovers every job when the shared connection drops under several transfers', async () => {
    const engine = await boot()
    Array.from({ length: 4 }, () => engine.nas.holdNext())
    const ids = Array.from({ length: 6 }, (_, index) => engine.enqueue(engine.localFile(`d${index}.mkv`), { relPath: `d${index}.mkv` }))
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 4, { polls: 2 })
    engine.nas.dropAll()
    await engine.drain({ polls: 60 })

    expect(ids.map((id) => engine.job(id).status)).toEqual(ids.map(() => 'DONE'))
    expect(engine.eventsOf('failed')).toHaveLength(0)
  })
})
