import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, screen, fireEvent, act } from '@testing-library/react'
import SettingsView from './SettingsView'
import { createWinraidMock } from '../__mocks__/winraid'
import * as toast from '../services/toast'

const getSwitch = () => screen.getByRole('switch', { name: 'Start with Windows' })

beforeEach(() => {
  vi.spyOn(toast, 'show').mockReturnValue(1)
})

afterEach(() => {
  delete window.winraid
  vi.restoreAllMocks()
})

describe('SettingsView - Start with Windows', () => {
  it('reads the real state on mount and starts off by default', async () => {
    window.winraid = createWinraidMock()
    render(<SettingsView />)
    await act(async () => {})
    expect(window.winraid.getAutostart).toHaveBeenCalled()
    expect(getSwitch().getAttribute('aria-checked')).toBe('false')
    expect(screen.getByText('Open WinRaid in the tray when you sign in.')).toBeTruthy()
  })

  it('shows on when the system says it is enabled', async () => {
    window.winraid = createWinraidMock({ getAutostart: vi.fn().mockResolvedValue(true) })
    render(<SettingsView />)
    await act(async () => {})
    expect(getSwitch().getAttribute('aria-checked')).toBe('true')
  })

  it('calls set with the new value and shows the state it returns', async () => {
    window.winraid = createWinraidMock()
    render(<SettingsView />)
    await act(async () => {})
    await act(async () => { fireEvent.click(getSwitch()) })
    expect(window.winraid.setAutostart).toHaveBeenCalledWith(true)
    expect(getSwitch().getAttribute('aria-checked')).toBe('true')
  })

  it('shows the returned state even when it differs from the request', async () => {
    window.winraid = createWinraidMock({ setAutostart: vi.fn().mockResolvedValue(false) })
    render(<SettingsView />)
    await act(async () => {})
    await act(async () => { fireEvent.click(getSwitch()) })
    expect(getSwitch().getAttribute('aria-checked')).toBe('false')
  })

  it('raises an error toast and reverts to the real state when set fails', async () => {
    window.winraid = createWinraidMock({
      getAutostart: vi.fn().mockResolvedValueOnce(false).mockResolvedValue(false),
      setAutostart: vi.fn().mockRejectedValue(new Error('registry denied')),
    })
    render(<SettingsView />)
    await act(async () => {})
    await act(async () => { fireEvent.click(getSwitch()) })
    expect(toast.show).toHaveBeenCalledWith(expect.objectContaining({ type: 'error' }))
    expect(getSwitch().getAttribute('aria-checked')).toBe('false')
  })
})
