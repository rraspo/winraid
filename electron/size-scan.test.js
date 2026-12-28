// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { EventEmitter } from 'events'
import { createSizeScanner } from './size-scan.js'

const ROOT = '/mnt/data'
const DIR_MODE = 0o040000

function entry(filename, isDir = true) {
  return { filename, attrs: { mode: isDir ? DIR_MODE : 0o100644, size: 2048 } }
}

// A client whose exec answers from `reply(command)`: { stdout, stderr, code }.
// A reply may be a promise to hold the command open.
function fakeClient(reply) {
  return {
    exec(command, callback) {
      const stream = new EventEmitter()
      stream.stderr = new EventEmitter()
      stream.destroy = () => {}
      callback(null, stream)
      Promise.resolve(reply(command)).then(({ stdout = '', stderr = '', code = 0 }) => {
        if (stdout) stream.emit('data', Buffer.from(stdout))
        if (stderr) stream.stderr.emit('data', Buffer.from(stderr))
        stream.emit('close', code)
      })
    },
  }
}

function fakeSftp(listings) {
  return {
    readdir(path, callback) {
      const listing = listings[path]
      if (listing instanceof Error) return callback(listing)
      callback(null, listing ?? [])
    },
  }
}

function build({ listings = { [ROOT]: [entry('Docs')] }, reply = () => ({ stdout: '10\t/x\n' }), poolEntry, conn, detectTool = async () => 'du' } = {}) {
  const sent = []
  const logs = []
  const client = fakeClient(reply)
  const pool = poolEntry === undefined ? { sftp: fakeSftp(listings), client } : poolEntry
  const scanner = createSizeScanner({
    getConnConfig: async () => (conn === undefined ? { type: 'sftp', sftp: { remotePath: ROOT } } : conn),
    getPoolEntry: async () => pool,
    touch: () => {},
    detectTool,
    readMounts: async () => [],
    send: (channel, payload) => sent.push({ channel, payload }),
    log: (level, message) => logs.push({ level, message }),
    validateRemotePath: () => true,
  })
  return { scanner, sent, logs }
}

const on = (sent, channel) => sent.filter((event) => event.channel === channel).map((event) => event.payload)
const folderEntry = (sent, path) =>
  on(sent, 'size:level').flatMap((payload) => payload.entries).filter((item) => item.path === path).at(-1)

describe('sizing one folder', () => {
  it('reports a folder whose du output cannot be parsed as failed, never as 0 KB', async () => {
    const { scanner, sent, logs } = build({ reply: () => ({ stdout: 'total: lots\n' }) })
    await scanner.scan('c1')
    expect(folderEntry(sent, `${ROOT}/Docs`)).toMatchObject({ status: 'failed' })
    expect(logs.some((log) => log.level === 'warn' && log.message.includes(`${ROOT}/Docs`))).toBe(true)
  })

  it('reports a folder whose du exits non-zero with no output as failed and logs the reason', async () => {
    const reply = () => ({ stdout: '', stderr: "du: cannot read directory '/mnt/data/Docs': Permission denied", code: 1 })
    const { scanner, sent, logs } = build({ reply })
    await scanner.scan('c1')
    expect(folderEntry(sent, `${ROOT}/Docs`)).toMatchObject({ status: 'failed' })
    expect(logs.some((log) => log.message.includes('Permission denied'))).toBe(true)
    expect(on(sent, 'size:done')).toHaveLength(1)
  })

  it('still accepts a partial du total that came with a non-zero exit', async () => {
    const { scanner, sent } = build({ reply: () => ({ stdout: '42\t/mnt/data/Docs\n', code: 1 }) })
    await scanner.scan('c1')
    expect(folderEntry(sent, `${ROOT}/Docs`)).toMatchObject({ sizeKb: 42 })
    expect(folderEntry(sent, `${ROOT}/Docs`).status).toBeUndefined()
  })
})

describe('a superseded scan', () => {
  // Each sizing command waits on its own gate, so a test decides which scan's
  // folder finishes first.
  function gatedSizing() {
    const gates = []
    const reply = () => new Promise((resolve) => { gates.push(() => resolve({ stdout: '5\t/x\n' })) })
    return { gates, reply }
  }
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

  it('lets the newer scan finish and announce done after the older one ends', async () => {
    const { gates, reply } = gatedSizing()
    const { scanner, sent } = build({ reply })

    const older = scanner.scan('c1')
    await settle()
    const newer = scanner.scan('c1')
    await settle()
    expect(gates).toHaveLength(2)

    gates[0]()
    await older
    gates[1]()
    await newer

    expect(on(sent, 'size:done')).toHaveLength(1)
    expect(folderEntry(sent, `${ROOT}/Docs`)).toMatchObject({ sizeKb: 5 })
  })

  it('still cancels the newer scan after the older one ended', async () => {
    const { gates, reply } = gatedSizing()
    const { scanner, sent } = build({ reply })

    const older = scanner.scan('c1')
    await settle()
    const newer = scanner.scan('c1')
    await settle()

    gates[0]()
    await older
    scanner.cancel('c1')
    gates[1]()
    await newer

    expect(on(sent, 'size:done')).toHaveLength(0)
  })

  it('does not unregister the newer scan when it fails, and keeps its error off the newer scan', async () => {
    const { gates, reply } = gatedSizing()
    let failOlder
    const olderFails = new Promise((_, reject) => { failOlder = reject })
    let probes = 0
    const { scanner, sent } = build({ reply, detectTool: async () => (++probes === 1 ? olderFails : 'du') })

    const older = scanner.scan('c1')
    await settle()
    const newer = scanner.scan('c1')
    await settle()

    failOlder(new Error('boom'))
    await older
    gates[0]()
    await newer

    expect(on(sent, 'size:done')).toHaveLength(1)
    expect(on(sent, 'size:error')).toHaveLength(0)
  })
})

describe('scan failures are announced', () => {
  it('emits size:error when the connection is unavailable, so the view does not wait for its watchdog', async () => {
    const { scanner, sent } = build({ poolEntry: null })
    const result = await scanner.scan('c1')
    expect(result).toEqual({ ok: false, error: 'Connection unavailable' })
    expect(on(sent, 'size:error')).toEqual([{ connectionId: 'c1', error: 'Connection unavailable' }])
  })

  it('names the folder and the reason when the root cannot be read', async () => {
    const listings = { [ROOT]: new Error('Permission denied') }
    const { scanner, sent } = build({ listings })
    const result = await scanner.scan('c1')
    expect(result).toEqual({ ok: false, error: `Could not read ${ROOT}: Permission denied` })
    expect(on(sent, 'size:error')).toEqual([{ connectionId: 'c1', error: `Could not read ${ROOT}: Permission denied` }])
    expect(on(sent, 'size:done')).toHaveLength(0)
  })

  it('names the folder when a drill cannot read it', async () => {
    const listings = { [`${ROOT}/Private`]: new Error('Permission denied') }
    const { scanner, sent } = build({ listings })
    const result = await scanner.scanSubtree('c1', `${ROOT}/Private`)
    expect(result).toEqual({ ok: false, error: `Could not read ${ROOT}/Private: Permission denied` })
    expect(sent).toHaveLength(0)
  })

  it('still refuses a missing connection without an event', async () => {
    const { scanner, sent } = build({ conn: null })
    expect(await scanner.scan('c1')).toEqual({ ok: false, error: 'Connection not found' })
    expect(sent).toHaveLength(0)
  })
})
