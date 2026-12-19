import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, screen, cleanup, fireEvent, act } from '@testing-library/react'
import { createWinraidMock } from '../__mocks__/winraid'
import * as remoteFS from '../services/remoteFS'
import QuickLookOverlay from './QuickLookOverlay'

// nas-stream:// is cross-origin to the renderer page. A NAS image or video that
// will be drawn into a canvas and exported (video snapshot, image crop, image
// rotate) must be requested in CORS mode, or Chromium taints the canvas and
// toBlob throws "Tainted canvases may not be exported".

vi.mock('react-image-crop', () => ({
  default: ({ children }) => <div data-testid="react-crop">{children}</div>,
}))
vi.mock('react-image-crop/dist/ReactCrop.css', () => ({}))

beforeEach(() => { window.winraid = createWinraidMock() })
afterEach(() => { cleanup(); remoteFS.clearAll?.(); delete window.winraid })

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

describe('QuickLookOverlay — media that is exported from a canvas loads in CORS mode', () => {
  it('requests the previewed video anonymously so snapshots can export its frame', () => {
    render(<QuickLookOverlay {...baseProps} file={videoFile} files={[videoFile]} />)
    expect(document.querySelector('video').getAttribute('crossorigin')).toBe('anonymous')
  })

  it('requests the crop source image anonymously so the crop can export', async () => {
    render(<QuickLookOverlay {...baseProps} file={imageFile} files={[imageFile]} />)
    await act(async () => {})
    fireEvent.click(screen.getByLabelText('Crop image'))
    await act(async () => {})
    const cropImage = screen.getByTestId('react-crop').querySelector('img')
    expect(cropImage.getAttribute('crossorigin')).toBe('anonymous')
  })

  it('requests the rotate source image anonymously so the rotation can export', async () => {
    const { container } = render(<QuickLookOverlay {...baseProps} file={imageFile} files={[imageFile]} />)
    await act(async () => {})
    const before = new Set(container.querySelectorAll('img'))
    fireEvent.click(screen.getByLabelText('Rotate image'))
    await act(async () => {})
    const rotateSource = [...container.querySelectorAll('img')].find((image) => !before.has(image))
    expect(rotateSource).toBeTruthy()
    expect(rotateSource.getAttribute('crossorigin')).toBe('anonymous')
  })
})
