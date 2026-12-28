// @vitest-environment node
import { describe, it, expect, beforeEach, afterEach } from 'vitest'
import { mkdtempSync, rmSync, readFileSync, writeFileSync, readdirSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'
import { createSizeCache } from './size-cache.js'

let dir
let file
let logs
let cache

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'size-cache-'))
  file = join(dir, 'size-cache.json')
  logs = []
  cache = createSizeCache(file, (level, message) => logs.push({ level, message }))
})
afterEach(() => rmSync(dir, { recursive: true, force: true }))

const onDisk = () => JSON.parse(readFileSync(file, 'utf8'))
const entryFor = (name) => ({ tree: { name, children: [] }, scanMeta: { totalFolders: 0 } })

describe('size cache', () => {
  it('has the entry on disk by the time save answers ok', async () => {
    expect(await cache.save('c1', entryFor('one'))).toEqual({ ok: true })
    expect(onDisk()).toEqual({ c1: entryFor('one') })
  })

  it('loads back what was saved and nothing for an unknown or blank connection', async () => {
    await cache.save('c1', entryFor('one'))
    expect(await cache.load('c1')).toEqual(entryFor('one'))
    expect(await cache.load('c2')).toBeNull()
    expect(await cache.load('  ')).toBeNull()
  })

  it('keeps every entry when saves for different connections overlap', async () => {
    const ids = Array.from({ length: 8 }, (_, index) => `conn-${index}`)
    const results = await Promise.all(ids.map((id) => cache.save(id, entryFor(id))))
    expect(results.every((result) => result.ok)).toBe(true)
    expect(Object.keys(onDisk()).sort()).toEqual(ids)
  })

  it('keeps the last write when saves for one connection overlap', async () => {
    await Promise.all([cache.save('c1', entryFor('a')), cache.save('c1', entryFor('b')), cache.save('c1', entryFor('c'))])
    expect(onDisk().c1).toEqual(entryFor('c'))
  })

  it('leaves no temporary file behind', async () => {
    await cache.save('c1', entryFor('one'))
    await cache.save('c2', entryFor('two'))
    expect(readdirSync(dir)).toEqual(['size-cache.json'])
  })

  it('refuses a blank connection id and writes nothing', async () => {
    expect(await cache.save('', entryFor('x'))).toEqual({ ok: false })
    expect(readdirSync(dir)).toEqual([])
  })

  it('answers not ok and logs when the file cannot be written', async () => {
    const broken = createSizeCache(join(dir, 'missing', 'size-cache.json'), (level, message) => logs.push({ level, message }))
    expect(await broken.save('c1', entryFor('one'))).toEqual({ ok: false })
    expect(logs.some((log) => log.level === 'warn')).toBe(true)
  })

  describe('a corrupt cache file', () => {
    it('is kept aside, logged, and not used to wipe the file silently', async () => {
      const original = '{"c1":{"tree":1},"c2":{"tree":2}, truncated'
      writeFileSync(file, original)
      expect(await cache.save('c3', entryFor('three'))).toEqual({ ok: true })

      const aside = readdirSync(dir).filter((name) => name !== 'size-cache.json')
      expect(aside).toHaveLength(1)
      expect(aside[0]).toMatch(/^size-cache\.corrupt-.*\.json$/)
      expect(readFileSync(join(dir, aside[0]), 'utf8')).toBe(original)
      expect(onDisk()).toEqual({ c3: entryFor('three') })
      expect(logs.some((log) => log.level === 'warn' && log.message.includes(aside[0]))).toBe(true)
    })

    it('counts a file that is not an object as corrupt', async () => {
      writeFileSync(file, '[1,2,3]')
      await cache.save('c1', entryFor('one'))
      expect(readdirSync(dir).filter((name) => name.includes('corrupt'))).toHaveLength(1)
      expect(onDisk()).toEqual({ c1: entryFor('one') })
    })

    it('loads as nothing and is left in place', async () => {
      writeFileSync(file, '{ not json')
      expect(await cache.load('c1')).toBeNull()
      expect(readFileSync(file, 'utf8')).toBe('{ not json')
    })
  })
})
