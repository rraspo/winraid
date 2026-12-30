import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, screen, fireEvent, act, waitFor } from '@testing-library/react'
import PlayOverlay from './PlayOverlay'
import { createWinraidMock } from '../__mocks__/winraid'
import * as toast from '../services/toast'

vi.mock('./QuickLookOverlay', () => ({ default: () => <div data-testid="quicklook" /> }))

// The native image menu's Download item reaches the window as an event; Play
// answers it only while its own viewer is open.

class ObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
  takeRecords() { return [] }
}

const IMAGE = '/photos/cat.png'
let fire
let unsubscribe
let onMediaFoundCb

beforeEach(() => {
  window.IntersectionObserver = ObserverStub
  window.ResizeObserver = ObserverStub
  globalThis.IntersectionObserver = ObserverStub
  globalThis.ResizeObserver = ObserverStub
  unsubscribe = vi.fn()
  fire = null
  window.winraid = {
    ...createWinraidMock({
      config: { get: vi.fn().mockResolvedValue({ recursive: true, shuffle: false }) },
      remote: {
        mediaScan: vi.fn().mockResolvedValue({ ok: true }),
        mediaCancel: vi.fn().mockResolvedValue({ ok: true }),
        onMediaFound: vi.fn().mockImplementation((cb) => { onMediaFoundCb = cb; return () => {} }),
        onMediaDone: vi.fn().mockReturnValue(() => {}),
        onMediaError: vi.fn().mockReturnValue(() => {}),
      },
      downloads: { start: vi.fn().mockResolvedValue({ ok: true }) },
    }),
    selectDownloadPath: vi.fn().mockResolvedValue('C:\\Users\\test\\Downloads\\cat.png'),
    onImageDownloadRequested: vi.fn((callback) => { fire = callback; return unsubscribe }),
  }
})

afterEach(() => {
  toast.clearAll()
  delete window.winraid
})

async function mount(props = {}) {
  render(<PlayOverlay connectionId="c1" path="/photos" onClose={() => {}} remoteBasePath="/photos" onMutated={() => {}} {...props} />)
  await act(async () => {})
  act(() => { onMediaFoundCb?.({ files: [{ path: IMAGE, size: 100, mtime: 0, type: 'image' }] }) })
}

async function openViewer() {
  fireEvent.click(screen.getByRole('button', { name: 'Open cat.png' }))
  await screen.findByTestId('quicklook')
}

describe('Download from the image menu in Play', () => {
  it('opens the Save dialog and starts the download while the viewer is open', async () => {
    await mount()
    await openViewer()

    await act(async () => { await fire({ connectionId: 'c1', remotePath: IMAGE }) })

    expect(window.winraid.selectDownloadPath).toHaveBeenCalledWith('cat.png', false)
    expect(window.winraid.downloads.start).toHaveBeenCalledWith(
      'c1',
      [{ remotePath: IMAGE, localPath: 'C:\\Users\\test\\Downloads\\cat.png', isDir: false }],
      'C:\\Users\\test\\Downloads\\cat.png',
    )
  })

  it('does not listen while the viewer is closed', async () => {
    await mount()
    expect(window.winraid.onImageDownloadRequested).not.toHaveBeenCalled()
  })

  it('does not listen while its tab is hidden', async () => {
    await mount({ playbackSuspended: true })
    await openViewer()
    expect(window.winraid.onImageDownloadRequested).not.toHaveBeenCalled()
  })

  it('ignores a request for another connection', async () => {
    await mount()
    await openViewer()
    await act(async () => { await fire({ connectionId: 'other', remotePath: IMAGE }) })
    expect(window.winraid.selectDownloadPath).not.toHaveBeenCalled()
  })

  it('shows the failure as a toast', async () => {
    window.winraid.downloads.start.mockResolvedValue({ ok: false, error: 'disk full' })
    await mount()
    await openViewer()
    await act(async () => { await fire({ connectionId: 'c1', remotePath: IMAGE }) })
    await waitFor(() => expect(toast.getSnapshot().map((item) => item.msg)).toContain('Download failed: disk full'))
  })

  it('stops listening when the viewer closes', async () => {
    await mount()
    await openViewer()
    fireEvent.keyDown(document.activeElement ?? document.body, { key: 'Escape' })
    fireEvent.contextMenu(screen.getByTestId('play-viewer'))
    await waitFor(() => expect(unsubscribe).toHaveBeenCalled())
  })
})
