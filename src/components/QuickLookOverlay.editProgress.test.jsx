import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, screen, cleanup, fireEvent, waitFor, act } from '@testing-library/react'
import { createWinraidMock } from '../__mocks__/winraid'
import * as remoteFS from '../services/remoteFS'
import * as toast from '../services/toast'
import QuickLookOverlay from './QuickLookOverlay'

// Contract under test — while a server-side edit (trim, rotate) runs, the
// viewer shows its progress (a determinate bar when the engine reports a
// fraction, otherwise an indeterminate one with the step label) and a Cancel
// button wired to remote.cancelEdit. A canceled edit ends in an "Edit
// canceled" notice, never an error toast; a failed one keeps its error.
// jsdom has no layout: the placement and look of the strip is not asserted.

const videoFile = { name: 'clip.mp4', path: '/v/clip.mp4', size: 100, modified: 0 }

let progressListener
let pendingEdit

function mockWith(editName) {
  progressListener = null
  pendingEdit = null
  const edit = vi.fn().mockImplementation(() => new Promise((resolve) => { pendingEdit = resolve }))
  window.winraid = createWinraidMock({
    remote: {
      list: vi.fn().mockResolvedValue({ ok: true, entries: [] }),
      [editName]: edit,
      cancelEdit: vi.fn().mockResolvedValue({ ok: true }),
      onEditProgress: vi.fn().mockImplementation((cb) => { progressListener = cb; return () => { progressListener = null } }),
    },
  })
  return edit
}

function renderOverlay() {
  render(
    <QuickLookOverlay
      file={videoFile} connectionId="c1" remoteBasePath="/v" files={[videoFile]}
      onNavigate={() => {}} onClose={() => {}} onDelete={() => {}} canServerEdit
    />
  )
}

async function startRotate() {
  const edit = mockWith('rotateVideo')
  renderOverlay()
  fireEvent.click(screen.getByLabelText('Rotate video'))
  await act(async () => {})
  fireEvent.click(screen.getByRole('button', { name: 'Save as new' }))
  await waitFor(() => expect(edit).toHaveBeenCalled())
}

async function startTrim() {
  const edit = mockWith('trimVideo')
  renderOverlay()
  Object.defineProperty(document.querySelector('video'), 'duration', { configurable: true, value: 12 })
  fireEvent.click(screen.getByLabelText('Trim video'))
  await act(async () => {})
  fireEvent.click(screen.getByRole('button', { name: 'Save as new' }))
  await waitFor(() => expect(edit).toHaveBeenCalled())
}

beforeEach(() => { vi.spyOn(toast, 'show') })
afterEach(() => { cleanup(); remoteFS.clearAll?.(); delete window.winraid; vi.restoreAllMocks() })

describe.each([
  ['rotate', startRotate],
  ['trim', startTrim],
])('QuickLookOverlay %s edit progress and cancel', (_name, start) => {
  it('shows an indeterminate state with a step label before any progress arrives', async () => {
    await start()
    const strip = screen.getByTestId('edit-progress')
    expect(strip).toBeInTheDocument()
    expect(screen.queryByRole('progressbar')).toBeNull()
    expect(strip.textContent).toMatch(/working/i)
  })

  it('shows a determinate bar with the phase when a fraction arrives', async () => {
    await start()
    act(() => progressListener({ connectionId: 'c1', path: '/v/clip.mp4', phase: 'upload', fraction: 0.42 }))
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '42')
    expect(screen.getByTestId('edit-progress').textContent).toMatch(/upload/i)
  })

  it('ignores progress for another file', async () => {
    await start()
    act(() => progressListener({ connectionId: 'c1', path: '/v/other.mp4', phase: 'upload', fraction: 0.9 }))
    expect(screen.queryByRole('progressbar')).toBeNull()
  })

  it('cancels through remote.cancelEdit and ends with Edit canceled, no error toast', async () => {
    await start()
    fireEvent.click(screen.getByRole('button', { name: 'Cancel edit' }))
    expect(window.winraid.remote.cancelEdit).toHaveBeenCalledWith('c1', '/v/clip.mp4')
    await act(async () => { pendingEdit({ ok: false, canceled: true }) })
    await waitFor(() => expect(toast.show).toHaveBeenCalledWith(expect.objectContaining({ msg: 'Edit canceled' })))
    expect(toast.show).not.toHaveBeenCalledWith(expect.objectContaining({ type: 'error' }))
    expect(screen.queryByTestId('edit-progress')).toBeNull()
  })

  it('keeps the error toast for a failed edit and removes the strip', async () => {
    await start()
    await act(async () => { pendingEdit({ ok: false, error: 'disk full' }) })
    await waitFor(() => expect(toast.show).toHaveBeenCalledWith({ msg: 'disk full', type: 'error' }))
    expect(screen.queryByTestId('edit-progress')).toBeNull()
  })
})
