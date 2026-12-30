// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'
import { createHash } from 'crypto'
import yaml from 'js-yaml'
import { buildLatestJson, buildLatestYml, installerFileName, writeManifests } from './updater-manifests.js'

const base = {
  version: '4.0.0',
  repo: 'rraspo/winraid',
  notes: '## Highlights\n\n- **One** - first',
  pubDate: '2026-12-30T10:00:00.000Z',
}

describe('installerFileName', () => {
  it('keeps the name users already know', () => {
    expect(installerFileName('4.0.0')).toBe('WinRaid-Setup-4.0.0.exe')
  })
})

describe('buildLatestJson', () => {
  const manifest = buildLatestJson({ ...base, signature: 'c2lnbmF0dXJl' })

  it('describes the version, notes and publish date', () => {
    expect(manifest.version).toBe('4.0.0')
    expect(manifest.notes).toBe(base.notes)
    expect(manifest.pub_date).toBe(base.pubDate)
  })

  it('points the windows platform at the renamed installer of that tag with its signature', () => {
    expect(manifest.platforms['windows-x86_64']).toEqual({
      signature: 'c2lnbmF0dXJl',
      url: 'https://github.com/rraspo/winraid/releases/download/v4.0.0/WinRaid-Setup-4.0.0.exe',
    })
  })

  it('refuses an empty signature, so an unsigned update can never be offered', () => {
    expect(() => buildLatestJson({ ...base, signature: '' })).toThrow(/signature/i)
    expect(() => buildLatestJson({ ...base, signature: '  \n' })).toThrow(/signature/i)
  })
})

describe('buildLatestYml', () => {
  const text = buildLatestYml({ ...base, sha512: 'aGFzaA==', size: 123456 })
  const parsed = yaml.load(text)

  it('is the feed an electron-updater client reads', () => {
    expect(parsed).toEqual({
      version: '4.0.0',
      files: [{ url: 'WinRaid-Setup-4.0.0.exe', sha512: 'aGFzaA==', size: 123456 }],
      path: 'WinRaid-Setup-4.0.0.exe',
      sha512: 'aGFzaA==',
      releaseDate: '2026-12-30T10:00:00.000Z',
    })
  })

  it('quotes the release date so it stays a string', () => {
    expect(typeof parsed.releaseDate).toBe('string')
  })

  it('refuses a missing checksum or size', () => {
    expect(() => buildLatestYml({ ...base, sha512: '', size: 1 })).toThrow(/sha512/)
    expect(() => buildLatestYml({ ...base, sha512: 'x', size: 0 })).toThrow(/size/)
  })
})

describe('writeManifests', () => {
  it('hashes the installer on disk and writes both feeds beside it', () => {
    const dir = mkdtempSync(join(tmpdir(), 'manifests-'))
    try {
      const installer = join(dir, 'tauri-output.exe')
      const bytes = Buffer.from('installer bytes')
      writeFileSync(installer, bytes)
      writeFileSync(`${installer}.sig`, 'c2ln\n')
      writeManifests({ ...base, installer, outDir: dir })

      const expectedSha = createHash('sha512').update(bytes).digest('base64')
      const feed = yaml.load(readFileSync(join(dir, 'latest.yml'), 'utf8'))
      expect(feed.sha512).toBe(expectedSha)
      expect(feed.files[0].size).toBe(bytes.length)

      const json = JSON.parse(readFileSync(join(dir, 'latest.json'), 'utf8'))
      expect(json.platforms['windows-x86_64'].signature).toBe('c2ln')
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  it('fails when the installer has no signature file', () => {
    const dir = mkdtempSync(join(tmpdir(), 'manifests-'))
    try {
      const installer = join(dir, 'tauri-output.exe')
      writeFileSync(installer, 'x')
      expect(() => writeManifests({ ...base, installer, outDir: dir })).toThrow()
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })
})
