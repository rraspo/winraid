// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'
import { stampTauriVersion } from './tauri-version.js'

function fixture(version) {
  const root = mkdtempSync(join(tmpdir(), 'tauri-version-'))
  mkdirSync(join(root, 'src-tauri'))
  writeFileSync(join(root, 'src-tauri', 'tauri.conf.json'), JSON.stringify({ productName: 'WinRaid', version }, null, 2) + '\n')
  writeFileSync(
    join(root, 'src-tauri', 'Cargo.toml'),
    `[package]\nname = "winraid"\nversion = "${version}"\nedition = "2021"\n\n[dependencies]\nserde = { version = "1" }\n`,
  )
  writeFileSync(
    join(root, 'src-tauri', 'Cargo.lock'),
    `[[package]]\nname = "serde"\nversion = "1.0.1"\n\n[[package]]\nname = "winraid"\nversion = "${version}"\ndependencies = [\n "serde",\n]\n`,
  )
  return root
}

describe('stampTauriVersion', () => {
  it('moves the config, the manifest and the lockfile to the release version', () => {
    const root = fixture('3.2.0')
    try {
      stampTauriVersion(root, '4.0.0')
      const conf = JSON.parse(readFileSync(join(root, 'src-tauri', 'tauri.conf.json'), 'utf8'))
      expect(conf.version).toBe('4.0.0')
      const cargo = readFileSync(join(root, 'src-tauri', 'Cargo.toml'), 'utf8')
      expect(cargo).toContain('[package]\nname = "winraid"\nversion = "4.0.0"')
      expect(cargo).toContain('serde = { version = "1" }')
      const lock = readFileSync(join(root, 'src-tauri', 'Cargo.lock'), 'utf8')
      expect(lock).toContain('name = "winraid"\nversion = "4.0.0"')
      expect(lock).toContain('name = "serde"\nversion = "1.0.1"')
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })

  it('returns the files it changed, none when already current', () => {
    const root = fixture('4.0.0')
    try {
      expect(stampTauriVersion(root, '4.0.0')).toEqual([])
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })

  it('fails loudly when a file does not hold the expected version line', () => {
    const root = fixture('3.2.0')
    try {
      writeFileSync(join(root, 'src-tauri', 'Cargo.lock'), '# empty\n')
      expect(() => stampTauriVersion(root, '4.0.0')).toThrow(/Cargo.lock/)
    } finally {
      rmSync(root, { recursive: true, force: true })
    }
  })
})
