import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, screen, cleanup, fireEvent, act, waitFor } from '@testing-library/react'
import { createWinraidMock } from '../__mocks__/winraid'
import * as remoteFS from '../services/remoteFS'
import QuickLookOverlay from './QuickLookOverlay'

// A failed snapshot, crop or rotate shows a short message in the viewer; it
// must also land in the log, or the Logs view gives no trace of what broke.

vi.mock('react-image-crop', () => ({
  default: ({ children, onComplete }) => (
    <div data-testid="react-crop" onClick={() => onComplete?.({ unit: 'px', x: 10, y: 10, width: 100, height: 50 })}>
      {children}
    </div>
  ),
}))
vi.mock('react-image-crop/dist/ReactCrop.css', () => ({}))

const TAINTED = "Failed to execute 'toBlob' on 'HTMLCanvasElement': Tainted canvases may not be exported."

let origCreateElement
let logWrite

beforeEach(() => {
  logWrite = vi.fn().mockResolvedValue(undefined)
  window.winraid = createWinraidMock({
    log: { write: logWrite },
    remote: {
      list:            vi.fn().mockResolvedValue({ ok: true, entries: [] }),
      writeFileBinary: vi.fn().mockResolvedValue({ ok: true }),
    },
  })
  const ctx = { drawImage: vi.fn(), translate: vi.fn(), rotate: vi.fn() }
  const taintedCanvas = {
    width: 0,
    height: 0,
    getContext: vi.fn(() => ctx),
    toBlob: vi.fn(() => { throw new DOMException(TAINTED, 'SecurityError') }),
  }
  origCreateElement = document.createElement.bind(document)
  document.createElement = (tag) => (tag === 'canvas' ? taintedCanvas : origCreateElement(tag))
})

afterEach(() => {
  document.createElement = origCreateElement
  cleanup()
  remoteFS.clearAll?.()
  delete window.winraid
})

const baseProps = {
  connectionId: 'c1',
  remoteBasePath: '/media',
  onNavigate: vi.fn(),
  onClose: vi.fn(),
  onDelete: vi.fn(),
  canServerEdit: true,
}

const imageFile = { name: 'photo.jpg', path: '/media/photo.jpg', size: 100, modified: 0, type: 'file' }
const videoFile = { name: 'clip.mp4', path: '/media/clip.mp4', size: 1000, modified: 0, type: 'file' }

function expectLogged(scope) {
  expect(logWrite).toHaveBeenCalledWith(expect.objectContaining({
    scope,
    level: 'error',
    message: expect.stringContaining('Tainted canvases'),
    details: expect.objectContaining({ path: expect.stringMatching(/^\/media\//) }),
  }))
}

describe('QuickLookOverlay — failed edits are written to the log', () => {
  it('logs a failed video snapshot', async () => {
    const { container } = render(<QuickLookOverlay {...baseProps} file={videoFile} files={[videoFile]} />)
    await act(async () => {})
    const video = container.querySelector('video')
    Object.defineProperty(video, 'videoWidth',  { value: 1920, configurable: true })
    Object.defineProperty(video, 'videoHeight', { value: 1080, configurable: true })
    fireEvent.click(screen.getByLabelText('Save video snapshot'))
    await waitFor(() => expectLogged('snapshot'))
  })

  it('logs a failed image crop', async () => {
    render(<QuickLookOverlay {...baseProps} file={imageFile} files={[imageFile]} />)
    await act(async () => {})
    fireEvent.click(screen.getByLabelText('Crop image'))
    await act(async () => {})
    const cropImage = screen.getByTestId('react-crop').querySelector('img')
    Object.defineProperty(cropImage, 'naturalWidth',  { configurable: true, value: 800 })
    Object.defineProperty(cropImage, 'naturalHeight', { configurable: true, value: 600 })
    Object.defineProperty(cropImage, 'width',  { configurable: true, value: 800 })
    Object.defineProperty(cropImage, 'height', { configurable: true, value: 600 })
    fireEvent.load(cropImage)
    fireEvent.click(screen.getByTestId('react-crop'))
    await act(async () => {})
    fireEvent.click(screen.getByRole('button', { name: 'Save copy' }))
    await waitFor(() => expectLogged('crop'))
  })

  it('logs a failed image rotate', async () => {
    render(<QuickLookOverlay {...baseProps} file={imageFile} files={[imageFile]} />)
    await act(async () => {})
    fireEvent.click(screen.getByLabelText('Rotate image'))
    await act(async () => {})
    const sourceImage = document.querySelector('.rotateSourceImage')
    Object.defineProperty(sourceImage, 'naturalWidth',  { configurable: true, value: 800 })
    Object.defineProperty(sourceImage, 'naturalHeight', { configurable: true, value: 600 })
    fireEvent.load(sourceImage)
    await waitFor(() => expectLogged('rotate'))
  })
})
