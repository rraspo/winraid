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
//       and stop never abort the transfer already running; it finishes.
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
//       Never after a failure, a network requeue, a conflict, or a skip.
//   R13 mirror_clean also removes emptied parent folders up to, never
//       including, the watched root, unless keepEmptyDirs; only after a real
//       transfer (not a skip). Folders that still hold anything stay.
//   R14 A job cancelled while it was uploading is not overwritten with DONE:
//       it stays ERROR "Cancelled", the local source is kept even on a
//       delete-local connection, no completion notification. The bytes the
//       upload already wrote stay on the remote (cancel does not abort).
//       Cancelling a PENDING job removes it. (The cancel handler lives in the
//       composition root today; the harness reproduces it against the queue.)
//
//  Failure handling
//   R15 Network errors do not fail a job; it goes back to PENDING (progress 0)
//       and the whole queue waits: 5 s, doubling per consecutive failure, up
//       to 60 s. Network = codes ABORT_ERR ECONNRESET ECONNREFUSED ECONNABORTED
//       ETIMEDOUT EPIPE EHOSTUNREACH EHOSTDOWN ENETUNREACH ENETDOWN ENOTFOUND
//       EAI_AGAIN, or messages "Keepalive timeout", "Timed out while waiting
//       for handshake", "No response from server", "Not connected",
//       "Connection lost", "Channel open failure".
//   R16 A completed transfer (including a skip) resets the backoff.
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
// CURRENT BEHAVIOUR, questionable (kept as is; each is marked where tested):
//   Q1  A resumed job on a delete-local connection whose remote copy is already
//       complete is skipped and its local source is NEVER deleted (the move
//       promise is broken after a crash between upload and delete).
//   Q2  A cancelled job whose transfer then dies on a network error is put back
//       to PENDING, so Cancel is undone and the file is uploaded after all.
//   Q3  ECONNREFUSED is a network error: a refused connection never fails a
//       job, it is retried forever with backoff ("Connection refused" in the
//       error mapping is unreachable).
//   Q4  The backoff is global and the oldest PENDING job is always picked, so
//       one unreachable connection starves the jobs of every other connection
//       for as long as it keeps failing.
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

  // CURRENT BEHAVIOUR, questionable: a resumed job whose upload had in fact
  // finished (the app died before deleting the source) is skipped, and a skip
  // never deletes the source, so the file the connection promised to move
  // stays on disk for good.
  it('skips a resumed delete-local job whose remote copy is complete and leaves its source in place', async () => {
    const engine = await boot({ connection: MOVE })
    engine.nas.seedFile(`${REMOTE}/a.mkv`, 1000)
    const src = engine.localFile('a.mkv', BODY)
    const id = engine.enqueue(src, { relPath: 'a.mkv', targetRelPath: 'a.mkv' })
    engine.start()
    await engine.drain()

    expect(engine.eventsOf('skipped')).toEqual([{ type: 'skipped', jobId: id }])
    expect(engine.job(id).status).toBe('DONE')
    expect(engine.localExists(src)).toBe(true)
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
    expect(engine.nas.file(`${REMOTE}/c.mkv`).size).toBe(1000)
  })

  it('does not start the next job from the cancelled one being overwritten', async () => {
    const engine = await boot()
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

  // CURRENT BEHAVIOUR, questionable: the network error handler writes PENDING
  // over the terminal "Cancelled" state, so the cancelled file is uploaded
  // after all once the connection is back.
  it('is undone when the cancelled transfer then dies on a network error', async () => {
    const engine = await boot()
    engine.nas.scriptNext(async () => {
      await new Promise((resolve) => setTimeout(resolve, 150))
      throw error('ECONNRESET')
    })
    const id = engine.enqueue(engine.localFile('c.mkv'), { relPath: 'c.mkv' })
    engine.start()
    await engine.until(() => engine.eventsOf('started').length === 1)
    engine.cancel(id)
    await engine.until(() => engine.eventsOf('requeued').length === 1)

    expect(engine.job(id).status).toBe('PENDING')
    await engine.drain({ polls: 60 })
    expect(engine.job(id).status).toBe('DONE')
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

  // CURRENT BEHAVIOUR, questionable: the oldest PENDING job is always picked,
  // and the wait is global, so a job whose NAS is down starves the jobs of
  // every other connection for as long as it keeps failing.
  it('lets one unreachable connection starve the jobs of the others', async () => {
    const engine = await boot({ connections: [] })
    engine.config.connections.push(
      { id: 'conn-1', type: 'sftp', name: 'Atlas', localFolder: engine.watchDir, sftp: { host: 'nas.local', port: 22, username: 'u', password: 'p', remotePath: REMOTE } },
      { id: 'conn-2', type: 'sftp', name: 'Backup', sftp: { host: 'other.local', port: 22, username: 'u', password: 'p', remotePath: '/b' } },
    )
    engine.nas.connectError = (cfg) => (cfg.host === 'nas.local' ? error('ECONNRESET') : null)
    engine.enqueue(engine.localFile('a.mkv'), { relPath: 'a.mkv', connectionId: 'conn-1' })
    const other = engine.enqueue(engine.localFile('b.mkv'), { relPath: 'b.mkv', connectionId: 'conn-2' })
    engine.start()
    await engine.runFor(40_000)

    expect(engine.job(other).status).toBe('PENDING')
    expect(engine.nas.connects.some((connect) => connect.cfg.host === 'other.local')).toBe(false)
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
