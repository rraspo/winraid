// @vitest-environment node
import { describe, it, expect, vi } from 'vitest'
import { createBackupControl } from './backup-control.js'

const fakeConnection = () => ({ end: vi.fn() })

describe('backup control', () => {
  it('cancels the run in flight when a new one starts', () => {
    const control = createBackupControl()
    const older = control.begin()
    control.begin()
    expect(older.cancelled).toBe(true)
  })

  it('cancel ends the active connection and marks the run cancelled', () => {
    const control = createBackupControl()
    const run = control.begin()
    const connection = fakeConnection()
    control.attach(run, connection)
    control.cancel()
    expect(run.cancelled).toBe(true)
    expect(connection.end).toHaveBeenCalledTimes(1)
  })

  it('lets cancel reach the newer run after the older one finished', () => {
    const control = createBackupControl()
    const older = control.begin()
    control.attach(older, fakeConnection())
    const newer = control.begin()
    const newerConnection = fakeConnection()
    control.attach(newer, newerConnection)

    control.finish(older)
    control.cancel()

    expect(newer.cancelled).toBe(true)
    expect(newerConnection.end).toHaveBeenCalledTimes(1)
  })

  it('finish ends the run\'s own connection once, and cancel afterwards is harmless', () => {
    const control = createBackupControl()
    const run = control.begin()
    const connection = fakeConnection()
    control.attach(run, connection)
    control.finish(run)
    control.cancel()
    expect(connection.end).toHaveBeenCalledTimes(1)
  })

  it('survives a connection that is already closed when cancelled', () => {
    const control = createBackupControl()
    const run = control.begin()
    control.attach(run, { end: () => { throw new Error('closed') } })
    expect(() => control.cancel()).not.toThrow()
  })

  it('cancel with nothing running is a no-op', () => {
    expect(() => createBackupControl().cancel()).not.toThrow()
  })
})
