import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, screen, fireEvent, act, waitFor } from '@testing-library/react'
import { createWinraidMock } from '../__mocks__/winraid'
import BrowseView from './BrowseView'
import * as remoteFS from '../services/remoteFS'
import * as toast from '../services/toast'

vi.mock('../components/PlayOverlay', () => ({ default: () => <div data-testid="play-overlay" /> }))
vi.mock('../components/QuickLookOverlay', () => ({ default: () => <div data-testid="quicklook" /> }))

// The native image menu's Download item reaches the window as an event; the
// browse tab showing that image runs its own Download flow for it.

const CONN_ID = 'conn-1'
const CONNECTIONS = [
  { id: CONN_ID, name: 'Atlas', localFolder: 'C:\\sync', sftp: { host: '10.0.0.1', remotePath: '/mnt/user/data' } },
]
const ENTRIES = [{ name: 'cat.png', type: 'file', size: 1024, modified: Date.now() }]
const IMAGE = '/mnt/user/data/pics/cat.png'

let fire
let unsubscribe

beforeEach(() => {
  unsubscribe = vi.fn()
  fire = null
  window.winraid = {
    ...createWinraidMock({
      config: {
        get: vi.fn().mockImplementation((key) => {
          if (key === 'connections') return Promise.resolve(CONNECTIONS)
          if (key === 'activeConnectionId') return Promise.resolve(CONN_ID)
          return Promise.resolve({ connections: CONNECTIONS, activeConnectionId: CONN_ID })
        }),
      },
      remote: { list: vi.fn().mockResolvedValue({ ok: true, entries: ENTRIES }) },
      downloads: { start: vi.fn().mockResolvedValue({ ok: true }) },
    }),
    selectDownloadPath: vi.fn().mockResolvedValue('C:\\Users\\test\\Downloads\\cat.png'),
    onImageDownloadRequested: vi.fn((callback) => {
      fire = callback
      return unsubscribe
    }),
  }
  vi.spyOn(Storage.prototype, 'getItem').mockReturnValue('list')
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {})
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, value: 800 })
  Object.defineProperty(HTMLElement.prototype, 'scrollHeight', { configurable: true, value: 800 })
})

afterEach(() => {
  remoteFS.clearAll()
  toast.clearAll()
  delete window.winraid
  vi.restoreAllMocks()
})

async function mountWithPreviewOpen(props = {}) {
  render(<BrowseView onHistoryPush={() => {}} connectionId={CONN_ID} {...props} />)
  fireEvent.click(await screen.findByText('cat.png'))
  await screen.findByTestId('quicklook')
}

describe('Download from the image preview menu', () => {
  it('opens the Save dialog and starts the download job for the picked image', async () => {
    await mountWithPreviewOpen()

    await act(async () => { await fire({ connectionId: CONN_ID, remotePath: IMAGE }) })

    expect(window.winraid.selectDownloadPath).toHaveBeenCalledWith('cat.png', false)
    await waitFor(() => expect(window.winraid.downloads.start).toHaveBeenCalledWith(
      CONN_ID,
      [{ remotePath: IMAGE, localPath: 'C:\\Users\\test\\Downloads\\cat.png', isDir: false }],
      'C:\\Users\\test\\Downloads\\cat.png',
    ))
  })

  it('does nothing when the Save dialog is cancelled', async () => {
    window.winraid.selectDownloadPath.mockResolvedValue(null)
    await mountWithPreviewOpen()

    await act(async () => { await fire({ connectionId: CONN_ID, remotePath: IMAGE }) })

    expect(window.winraid.downloads.start).not.toHaveBeenCalled()
  })

  it('ignores a request for another connection', async () => {
    await mountWithPreviewOpen()

    await act(async () => { await fire({ connectionId: 'other', remotePath: IMAGE }) })

    expect(window.winraid.selectDownloadPath).not.toHaveBeenCalled()
  })

  it('ignores a request while no preview is open in this tab', async () => {
    render(<BrowseView onHistoryPush={() => {}} connectionId={CONN_ID} />)
    await screen.findByText('cat.png')

    await act(async () => { await fire?.({ connectionId: CONN_ID, remotePath: IMAGE }) })

    expect(window.winraid.selectDownloadPath).not.toHaveBeenCalled()
  })

  it('shows the failure when the job cannot start', async () => {
    window.winraid.downloads.start.mockResolvedValue({ ok: false, error: 'disk full' })
    await mountWithPreviewOpen()

    await act(async () => { await fire({ connectionId: CONN_ID, remotePath: IMAGE }) })

    await waitFor(() => expect(toast.getSnapshot().map((item) => item.msg)).toContain('Download failed: disk full'))
  })

  it('unsubscribes on unmount', async () => {
    const { unmount } = render(<BrowseView onHistoryPush={() => {}} connectionId={CONN_ID} />)
    fireEvent.click(await screen.findByText('cat.png'))
    await screen.findByTestId('quicklook')
    unmount()
    expect(unsubscribe).toHaveBeenCalled()
  })
})
