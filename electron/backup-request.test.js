// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { join, resolve } from 'path'
import { checkBackupRequest } from './backup-request.js'

// Absolute on every platform (a drive letter on Windows), like os.homedir().
const home = resolve('/home', 'someone')
const request = (overrides = {}) => ({
  sources: ['/mnt/user/media/Photos'],
  localDest: join(home, 'Backups', 'nas'),
  connectionId: 'c1',
  ...overrides,
})

describe('checkBackupRequest', () => {
  it('accepts a destination inside home with a list of sources', () => {
    expect(checkBackupRequest(request(), home)).toBeNull()
    expect(checkBackupRequest(request({ sources: [] }), home)).toBeNull()
  })

  it.each([undefined, null, 'x', 7])('refuses missing or non-array sources (%s) with a clear error instead of throwing', (sources) => {
    expect(checkBackupRequest(request({ sources }), home)).toBe('invalid sources')
  })

  it('refuses a request without a sources field', () => {
    const withoutSources = request()
    delete withoutSources.sources
    expect(checkBackupRequest(withoutSources, home)).toBe('invalid sources')
  })

  it.each([[[1, 2]], [['/x', null]], [{ 0: '/x' }]])('refuses sources that are not all strings (%j)', (sources) => {
    expect(checkBackupRequest(request({ sources }), home)).toBe('invalid sources')
  })

  it('refuses a config that is not an object', () => {
    for (const bad of [undefined, null, 'cfg', 3]) expect(checkBackupRequest(bad, home)).toBe('invalid destination')
  })

  it('refuses a blank, missing or non-string destination', () => {
    for (const localDest of [undefined, '', '   ', 5, ['x']]) {
      expect(checkBackupRequest(request({ localDest }), home)).toBe('invalid destination')
    }
  })

  it('refuses a destination that is home itself or outside it', () => {
    expect(checkBackupRequest(request({ localDest: home }), home)).toBe('invalid destination')
    expect(checkBackupRequest(request({ localDest: join('/home', 'other', 'x') }), home)).toBe('invalid destination')
    expect(checkBackupRequest(request({ localDest: join(home, '..', 'x') }), home)).toBe('invalid destination')
  })

  it('refuses a missing connection id', () => {
    for (const connectionId of [undefined, '', 5]) {
      expect(checkBackupRequest(request({ connectionId }), home)).toBe('connectionId is required.')
    }
  })

  it('checks the destination before the connection id before the sources', () => {
    expect(checkBackupRequest({ localDest: '', connectionId: '', sources: null }, home)).toBe('invalid destination')
    expect(checkBackupRequest(request({ connectionId: '', sources: null }), home)).toBe('connectionId is required.')
  })
})
