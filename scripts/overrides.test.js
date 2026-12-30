import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import semver from 'semver'

// An npm override forces a version on every package that depends on it, and
// npm stops reporting the mismatch. A forced version outside a dependent's
// declared range can break it only at install time on a fresh machine (node-gyp
// cannot unpack Electron headers with a tar it was not written for), so every
// override must stay inside the range each of its dependents declares.

// vitest runs from the repo root (vitest.config.js lives there).
const manifest = JSON.parse(readFileSync(resolve('package.json'), 'utf8'))
const lock = JSON.parse(readFileSync(resolve('package-lock.json'), 'utf8'))

// Node's lookup: the nearest node_modules/<name> walking up from the dependent.
function resolveFrom(dependentPath, name) {
  let base = dependentPath
  for (;;) {
    const candidate = `${base ? `${base}/` : ''}node_modules/${name}`
    if (lock.packages[candidate]) return lock.packages[candidate]
    if (!base) return null
    const cut = base.lastIndexOf('/node_modules/')
    base = cut === -1 ? '' : base.slice(0, cut)
  }
}

// Dependents checked by hand against the forced version, keyed
// "<dependent>><package>". Each one names the calls that were read and why they
// still work; anything not listed here must accept its forced version as is.
const REVIEWED = {
  // Uses tar only as tar.create({ file, portable, cwd, prefix }) and
  // tar.extract({ file, cwd, strip }), which tar 8 keeps; checked again on 8.2.3.
  'node_modules/app-builder-lib>tar': '8.2.3',
  // Drives node-gyp's programmatic runner, unchanged in 13; 13 is the release built for tar 8.
  'node_modules/@electron/rebuild>node-gyp': '13.2.0',
}

function dependentsOf(name) {
  return Object.entries(lock.packages).flatMap(([path, entry]) => {
    const range = entry.dependencies?.[name] ?? entry.optionalDependencies?.[name] ?? entry.peerDependencies?.[name]
    return range ? [{ path: path || '(root)', range, resolved: resolveFrom(path, name)?.version }] : []
  })
}

describe('npm overrides stay inside their dependents\' declared ranges', () => {
  for (const name of Object.keys(manifest.overrides ?? {})) {
    it(`every package that depends on ${name} accepts the version it gets`, () => {
      const outOfRange = dependentsOf(name).filter(({ path, range, resolved }) =>
        resolved
        && !semver.satisfies(resolved, range, { includePrerelease: true })
        && REVIEWED[`${path}>${name}`] !== resolved)
      expect(outOfRange).toEqual([])
    })
  }
})
