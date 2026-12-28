// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { moveIntoPlace } from './atomic-write.js'

// An in-memory SFTP that, like SFTP v3 servers that refuse to overwrite,
// fails a rename whose target exists. `failures` makes chosen operations fail.
function fakeSftp(initial, failures = {}) {
  const files = new Map(Object.entries(initial))
  const calls = []
  const fail = (op, key) => failures[`${op} ${key}`]
  return {
    files,
    calls,
    rename(from, to, callback) {
      calls.push(`rename ${from} ${to}`)
      const injected = fail('rename', `${from} ${to}`)
      if (injected) return callback(new Error(injected))
      if (!files.has(from)) return callback(new Error('No such file'))
      if (files.has(to)) return callback(new Error('Failure'))
      files.set(to, files.get(from))
      files.delete(from)
      callback(null)
    },
    unlink(path, callback) {
      calls.push(`unlink ${path}`)
      const injected = fail('unlink', path)
      if (injected) return callback(new Error(injected))
      if (!files.has(path)) return callback(new Error('No such file'))
      files.delete(path)
      callback(null)
    },
  }
}

const PATH = '/mnt/user/media/photo.jpg'
const TEMP = `${PATH}.winraid-tmp-1-2`
const ASIDE = `${PATH}.winraid-old-1-2`

describe('moveIntoPlace', () => {
  it('renames straight over a target that does not exist', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new' })
    expect(await moveIntoPlace(sftp, TEMP, PATH, ASIDE)).toEqual({ ok: true })
    expect(sftp.files.get(PATH)).toBe('new')
  })

  it('keeps the original aside until the new file is in place, then removes it', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' })
    expect(await moveIntoPlace(sftp, TEMP, PATH, ASIDE)).toEqual({ ok: true })
    expect(sftp.files.get(PATH)).toBe('new')
    expect(sftp.files.has(ASIDE)).toBe(false)
    expect(sftp.calls).toEqual([
      `rename ${TEMP} ${PATH}`,
      `rename ${PATH} ${ASIDE}`,
      `rename ${TEMP} ${PATH}`,
      `unlink ${ASIDE}`,
    ])
  })

  it('never unlinks the original before the new file is in place', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' })
    await moveIntoPlace(sftp, TEMP, PATH, ASIDE)
    expect(sftp.calls.indexOf(`unlink ${PATH}`)).toBe(-1)
  })

  it('restores the original and reports the real error when the final rename fails', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' }, {
      [`rename ${TEMP} ${PATH}`]: 'Quota exceeded',
    })
    const result = await moveIntoPlace(sftp, TEMP, PATH, ASIDE)
    expect(result).toEqual({ ok: false, error: 'Quota exceeded' })
    expect(sftp.files.get(PATH)).toBe('old')
    expect(sftp.files.has(ASIDE)).toBe(false)
  })

  it('names where the original is when it cannot be put back', async () => {
    // The first rename (temp -> path) fails because the target exists; the
    // aside rename works; then the move into place and the restore both fail.
    let tempRenames = 0
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' })
    const rename = sftp.rename.bind(sftp)
    sftp.rename = (from, to, callback) => {
      if (from === TEMP) {
        tempRenames++
        if (tempRenames > 1) return callback(new Error('Quota exceeded'))
      }
      if (from === ASIDE && to === PATH) return callback(new Error('Permission denied'))
      rename(from, to, callback)
    }
    const result = await moveIntoPlace(sftp, TEMP, PATH, ASIDE)
    expect(result.ok).toBe(false)
    expect(result.error).toContain('Quota exceeded')
    expect(result.error).toContain('Permission denied')
    expect(result.error).toContain(ASIDE)
    expect(sftp.files.get(ASIDE)).toBe('old')
  })

  it('leaves the original untouched when it cannot be moved aside', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' }, {
      [`rename ${PATH} ${ASIDE}`]: 'Permission denied',
    })
    const result = await moveIntoPlace(sftp, TEMP, PATH, ASIDE)
    expect(result).toEqual({ ok: false, error: 'Permission denied' })
    expect(sftp.files.get(PATH)).toBe('old')
  })

  it('still succeeds when the leftover aside copy cannot be deleted', async () => {
    const sftp = fakeSftp({ [TEMP]: 'new', [PATH]: 'old' }, { [`unlink ${ASIDE}`]: 'Permission denied' })
    expect(await moveIntoPlace(sftp, TEMP, PATH, ASIDE)).toEqual({ ok: true })
    expect(sftp.files.get(PATH)).toBe('new')
  })
})
