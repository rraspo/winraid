// @vitest-environment node
import { describe, it, expect, vi } from 'vitest'
import { START_HIDDEN_ARG, startsHidden, getAutostart, setAutostart } from './autostart'

function fakeApp({ openAtLogin = false, throwOnSet = false } = {}) {
  const state = { openAtLogin }
  return {
    state,
    getLoginItemSettings: vi.fn(() => ({ openAtLogin: state.openAtLogin })),
    setLoginItemSettings: vi.fn((settings) => {
      if (throwOnSet) throw new Error('registry denied')
      state.openAtLogin = settings.openAtLogin
    }),
  }
}

describe('startsHidden', () => {
  it('is true when the start-hidden argument is present', () => {
    expect(startsHidden(['WinRaid.exe', START_HIDDEN_ARG])).toBe(true)
  })
  it('is false for a normal launch', () => {
    expect(startsHidden(['WinRaid.exe'])).toBe(false)
    expect(startsHidden(undefined)).toBe(false)
  })
})

describe('getAutostart', () => {
  it('reads the login item for this build with the start-hidden argument', () => {
    const app = fakeApp({ openAtLogin: true })
    expect(getAutostart(app)).toBe(true)
    expect(app.getLoginItemSettings).toHaveBeenCalledWith({ args: [START_HIDDEN_ARG] })
  })
  it('is false when the login item is absent', () => {
    expect(getAutostart(fakeApp())).toBe(false)
  })
})

describe('setAutostart', () => {
  it('registers the login item hidden and returns the real state', () => {
    const app = fakeApp()
    expect(setAutostart(app, true)).toBe(true)
    expect(app.setLoginItemSettings).toHaveBeenCalledWith({ openAtLogin: true, args: [START_HIDDEN_ARG] })
  })
  it('removes the login item and returns the real state', () => {
    const app = fakeApp({ openAtLogin: true })
    expect(setAutostart(app, false)).toBe(false)
  })
  it('returns what the system reports, not what was asked', () => {
    const app = fakeApp()
    app.getLoginItemSettings.mockReturnValue({ openAtLogin: false })
    expect(setAutostart(app, true)).toBe(false)
  })
  it('lets a failed write surface to the caller', () => {
    expect(() => setAutostart(fakeApp({ throwOnSet: true }), true)).toThrow('registry denied')
  })
})
