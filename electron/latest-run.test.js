// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { createLatestRunRegistry } from './latest-run.js'

describe('latest run registry', () => {
  it('cancels the previous run when a new one begins', () => {
    const registry = createLatestRunRegistry()
    const older = registry.begin('k')
    const newer = registry.begin('k')
    expect(older.cancelled).toBe(true)
    expect(newer.cancelled).toBe(false)
  })

  it('keeps the newer run registered when the older one releases', () => {
    const registry = createLatestRunRegistry()
    const older = registry.begin('k')
    const newer = registry.begin('k')
    registry.release('k', older)
    expect(registry.isCurrent('k', newer)).toBe(true)
    expect(registry.cancel('k')).toBe(newer)
    expect(newer.cancelled).toBe(true)
  })

  it('forgets a run that releases while still current', () => {
    const registry = createLatestRunRegistry()
    const run = registry.begin('k')
    registry.release('k', run)
    expect(registry.cancel('k')).toBeNull()
  })

  it('keys runs independently', () => {
    const registry = createLatestRunRegistry()
    const first = registry.begin('a')
    registry.begin('b')
    expect(first.cancelled).toBe(false)
  })
})
