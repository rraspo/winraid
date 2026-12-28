// @vitest-environment node
import { describe, it, expect, vi } from 'vitest'
import { verifyClean, verifyDelete } from './verify-mirror.js'

const NO_SUCH_FILE = 2

function sftpError(message, code) {
  return Object.assign(new Error(message), { code })
}

// Local files are { rel, size }; remote entries are keyed by absolute remote path.
function harness({ local, remote = {}, remoteErrors = {}, remoteBase = '/mnt/user/media/Backup' }) {
  const localFiles = local.map((file) => `/watch/${file.rel}`)
  const sizes = Object.fromEntries(local.map((file) => [`/watch/${file.rel}`, file.size]))
  const statRemote = vi.fn(async (remotePath) => {
    if (remotePath in remoteErrors) throw remoteErrors[remotePath]
    if (!(remotePath in remote)) throw sftpError('No such file', NO_SUCH_FILE)
    return remote[remotePath]
  })
  const localSize = vi.fn(async (abs) => sizes[abs])
  return { args: { localFolder: '/watch', localFiles, remoteBase, statRemote, localSize }, statRemote }
}

describe('verifyClean', () => {
  it('confirms a file only when the remote size equals the local size', async () => {
    const { args } = harness({
      local: [{ rel: 'a.txt', size: 10 }],
      remote: { '/mnt/user/media/Backup/a.txt': { size: 10 } },
    })
    const report = await verifyClean(args)
    expect(report).toEqual({ total: 1, confirmed: ['a.txt'], notFound: [], mismatched: [], unverified: [] })
  })

  it('reports a zero-byte remote copy as mismatched, never confirmed', async () => {
    const { args } = harness({
      local: [{ rel: 'big.mkv', size: 5_000_000 }],
      remote: { '/mnt/user/media/Backup/big.mkv': { size: 0 } },
    })
    const report = await verifyClean(args)
    expect(report.confirmed).toEqual([])
    expect(report.mismatched).toEqual(['big.mkv'])
  })

  it('reports a truncated remote copy as mismatched', async () => {
    const { args } = harness({
      local: [{ rel: 'sub/b.bin', size: 100 }],
      remote: { '/mnt/user/media/Backup/sub/b.bin': { size: 40 } },
    })
    expect((await verifyClean(args)).mismatched).toEqual(['sub/b.bin'])
  })

  it('reports a missing remote file as notFound only for no-such-file', async () => {
    const { args } = harness({ local: [{ rel: 'gone.txt', size: 3 }] })
    const report = await verifyClean(args)
    expect(report.notFound).toEqual(['gone.txt'])
    expect(report.unverified).toEqual([])
  })

  it('reports permission denied as unverified with the reason, not missing or confirmed', async () => {
    const { args } = harness({
      local: [{ rel: 'locked.txt', size: 3 }],
      remote: { '/mnt/user/media/Backup/locked.txt': { size: 3 } },
      remoteErrors: { '/mnt/user/media/Backup/locked.txt': sftpError('Permission denied', 3) },
    })
    const report = await verifyClean(args)
    expect(report.unverified).toEqual([{ file: 'locked.txt', error: 'Permission denied' }])
    expect(report.confirmed).toEqual([])
    expect(report.notFound).toEqual([])
  })

  it('reports a dropped connection as unverified', async () => {
    const { args } = harness({
      local: [{ rel: 'a.txt', size: 3 }],
      remoteErrors: { '/mnt/user/media/Backup/a.txt': new Error('Not connected') },
    })
    expect((await verifyClean(args)).unverified).toEqual([{ file: 'a.txt', error: 'Not connected' }])
  })

  it('reports a remote entry that carries no size as unverified', async () => {
    const { args } = harness({
      local: [{ rel: 'a.txt', size: 3 }],
      remote: { '/mnt/user/media/Backup/a.txt': {} },
    })
    expect((await verifyClean(args)).unverified.map((entry) => entry.file)).toEqual(['a.txt'])
  })

  it('reports a local file that cannot be measured as unverified', async () => {
    const { args } = harness({
      local: [{ rel: 'a.txt', size: 3 }],
      remote: { '/mnt/user/media/Backup/a.txt': { size: 3 } },
    })
    args.localSize = vi.fn(async () => { throw new Error('EBUSY: resource busy') })
    const report = await verifyClean(args)
    expect(report.unverified[0]).toMatchObject({ file: 'a.txt' })
    expect(report.confirmed).toEqual([])
  })

  it('splits a mixed folder and its groups add up to the total', async () => {
    const { args } = harness({
      local: [
        { rel: 'ok.txt', size: 1 },
        { rel: 'short.txt', size: 9 },
        { rel: 'missing.txt', size: 1 },
        { rel: 'denied.txt', size: 1 },
      ],
      remote: {
        '/mnt/user/media/Backup/ok.txt': { size: 1 },
        '/mnt/user/media/Backup/short.txt': { size: 2 },
      },
      remoteErrors: { '/mnt/user/media/Backup/denied.txt': sftpError('Permission denied', 3) },
    })
    const report = await verifyClean(args)
    expect(report.total).toBe(4)
    expect(report.confirmed.length + report.notFound.length + report.mismatched.length + report.unverified.length).toBe(4)
  })

  it('roots the remote path at / when the connection has no base', async () => {
    const { args, statRemote } = harness({ local: [{ rel: 'a.txt', size: 1 }], remoteBase: '' })
    await verifyClean(args)
    expect(statRemote).toHaveBeenCalledWith('/a.txt')
  })
})

describe('verifyDelete', () => {
  function deps(overrides = {}) {
    return {
      trashItem: vi.fn(async () => {}),
      statLocal: vi.fn(async () => ({ isFile: () => true })),
      log: vi.fn(),
      ...overrides,
    }
  }

  it('moves each file to the recycle bin instead of deleting it permanently', async () => {
    const dependencies = deps()
    const result = await verifyDelete({ localFolder: '/watch', relPaths: ['a.txt', 'sub/b.txt'] }, dependencies)
    expect(result).toEqual({ ok: true, deleted: 2, errors: [] })
    expect(dependencies.trashItem).toHaveBeenCalledTimes(2)
    expect(dependencies.trashItem.mock.calls[0][0]).toMatch(/watch[\\/]a\.txt$/)
  })

  it('reports a refusing recycle bin as an error and keeps counting the rest', async () => {
    const dependencies = deps({
      trashItem: vi.fn(async (path) => {
        if (path.endsWith('a.txt')) throw new Error('Recycle Bin unavailable')
      }),
    })
    const result = await verifyDelete({ localFolder: '/watch', relPaths: ['a.txt', 'b.txt'] }, dependencies)
    expect(result.deleted).toBe(1)
    expect(result.errors).toEqual([{ file: 'a.txt', error: 'Recycle Bin unavailable' }])
  })

  it('refuses a folder in the list without trashing it', async () => {
    const dependencies = deps({ statLocal: vi.fn(async () => ({ isFile: () => false })) })
    const result = await verifyDelete({ localFolder: '/watch', relPaths: ['sub'] }, dependencies)
    expect(result.deleted).toBe(0)
    expect(result.errors).toHaveLength(1)
    expect(dependencies.trashItem).not.toHaveBeenCalled()
  })

  it('reports a missing file as an error', async () => {
    const dependencies = deps({ statLocal: vi.fn(async () => { throw new Error('ENOENT: no such file') }) })
    const result = await verifyDelete({ localFolder: '/watch', relPaths: ['gone.txt'] }, dependencies)
    expect(result.errors[0]).toMatchObject({ file: 'gone.txt' })
    expect(dependencies.trashItem).not.toHaveBeenCalled()
  })

  it('blocks path traversal without touching anything', async () => {
    const dependencies = deps()
    const result = await verifyDelete({ localFolder: '/watch', relPaths: ['../outside.txt'] }, dependencies)
    expect(result.errors).toEqual([{ file: '../outside.txt', error: 'Path traversal blocked.' }])
    expect(dependencies.trashItem).not.toHaveBeenCalled()
  })

  it('refuses a missing folder and a filesystem root as a whole', async () => {
    const dependencies = deps()
    expect(await verifyDelete({ localFolder: '', relPaths: ['a'] }, dependencies)).toEqual({ ok: false, error: 'No local folder specified.' })
    expect(await verifyDelete({ localFolder: '/', relPaths: ['a'] }, dependencies)).toEqual({ ok: false, error: 'Refusing to delete from a drive root.' })
    expect(await verifyDelete({ localFolder: 'C:\\', relPaths: ['a'] }, dependencies)).toEqual({ ok: false, error: 'Refusing to delete from a drive root.' })
    expect(dependencies.trashItem).not.toHaveBeenCalled()
  })
})
