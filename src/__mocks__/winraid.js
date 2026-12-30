import { vi } from 'vitest'

/**
 * Creates a complete mock of the window.winraid contextBridge API.
 * Every IPC method returns a resolved promise with sensible defaults.
 * Event subscribers return no-op unsubscribe functions.
 *
 * Usage:
 *   beforeEach(() => { window.winraid = createWinraidMock() })
 *   afterEach(() => { delete window.winraid })
 */
export function createWinraidMock(overrides = {}) {
  return {
    getVersion: vi.fn().mockResolvedValue('1.1.0'),
    getAutostart: vi.fn().mockResolvedValue(false),
    setAutostart: vi.fn().mockImplementation((enabled) => Promise.resolve(Boolean(enabled))),
    getPathsForFiles: vi.fn((files) => Promise.resolve(Array.from(files ?? []).map((f) => f?.path ?? '').filter(Boolean))),
    selectFolder: vi.fn().mockResolvedValue(null),
    showImageContextMenu: vi.fn().mockResolvedValue({ ok: true }),
    onImageDownloadRequested: vi.fn().mockReturnValue(() => {}),
    url: {
      fetch: vi.fn().mockResolvedValue({ ok: true, mime: 'image/png', filename: 'fetched.png', bytes: new ArrayBuffer(4) }),
    },

    config: {
      get: vi.fn().mockResolvedValue({}),
      set: vi.fn().mockResolvedValue(undefined),
      ...overrides.config,
    },

    system: {
      accentColor: vi.fn().mockResolvedValue(null),
      onAccentColorChanged: vi.fn().mockReturnValue(() => {}),
      ...overrides.system,
    },

    window: {
      minimize: vi.fn().mockResolvedValue(undefined),
      toggleMaximize: vi.fn().mockResolvedValue(undefined),
      close: vi.fn().mockResolvedValue(undefined),
      isMaximized: vi.fn().mockResolvedValue(false),
      onMaximizedChanged: vi.fn().mockReturnValue(() => {}),
      ...overrides.window,
    },

    whatsNew: {
      open: vi.fn().mockResolvedValue(undefined),
      close: vi.fn().mockResolvedValue(undefined),
      ...overrides.whatsNew,
    },

    tray: {
      showMain: vi.fn().mockResolvedValue(undefined),
      quit: vi.fn().mockResolvedValue(undefined),
      onOpened: vi.fn().mockReturnValue(() => {}),
      openConnection: vi.fn().mockResolvedValue(undefined),
      ...overrides.tray,
    },

    cache: {
      thumbSize: vi.fn().mockResolvedValue({ bytes: 0 }),
      clearThumbs: vi.fn().mockResolvedValue(undefined),
      invalidateFile: vi.fn().mockResolvedValue({ ok: true }),
      getVideoFrame: vi.fn().mockResolvedValue({ hit: false }),
      saveVideoFrame: vi.fn().mockResolvedValue({ ok: true }),
      ...overrides.cache,
    },

    clipboard: {
      set: vi.fn().mockResolvedValue({ ok: true }),
      get: vi.fn().mockResolvedValue(null),
      clear: vi.fn().mockResolvedValue({ ok: true }),
      ...overrides.clipboard,
    },

    watcher: {
      start: vi.fn().mockResolvedValue(undefined),
      stop: vi.fn().mockResolvedValue(undefined),
      list: vi.fn().mockResolvedValue({}),
      pauseAll: vi.fn().mockResolvedValue(undefined),
      resumeAll: vi.fn().mockResolvedValue(undefined),
      onStatus: vi.fn().mockReturnValue(() => {}),
      ...overrides.watcher,
    },

    queue: {
      list: vi.fn().mockResolvedValue([]),
      stats: vi.fn().mockResolvedValue({ lifetimeCompleted: 0 }),
      reduceCompleted: vi.fn().mockResolvedValue({ lifetimeCompleted: 0 }),
      retry: vi.fn().mockResolvedValue(undefined),
      remove: vi.fn().mockResolvedValue(undefined),
      clearDone:  vi.fn().mockResolvedValue(undefined),
      clearStale: vi.fn().mockResolvedValue({ removed: 0 }),
      enqueueBatch: vi.fn().mockResolvedValue(undefined),
      dropUpload: vi.fn().mockResolvedValue({ ok: true, count: 1 }),
      cancel: vi.fn().mockResolvedValue(undefined),
      onUpdated: vi.fn().mockReturnValue(() => {}),
      onProgress: vi.fn().mockReturnValue(() => {}),
      ...overrides.queue,
    },

    log: {
      getPath: vi.fn().mockResolvedValue('/tmp/winraid.log'),
      tail: vi.fn().mockResolvedValue([]),
      reveal: vi.fn().mockResolvedValue(undefined),
      onEntry: vi.fn().mockReturnValue(() => {}),
      ...overrides.log,
    },

    activity: {
      tail: vi.fn().mockResolvedValue([]),
      onEntry: vi.fn().mockReturnValue(() => {}),
      reveal: vi.fn().mockResolvedValue({ ok: true }),
      clear: vi.fn().mockResolvedValue({ ok: true }),
      ...overrides.activity,
    },

    ssh: {
      test: vi.fn().mockResolvedValue({ ok: true }),
      forgetHostKey: vi.fn().mockResolvedValue({ ok: true }),
      scanConfigs: vi.fn().mockResolvedValue([]),
      listDir: vi.fn().mockResolvedValue({ ok: true, entries: [] }),
      ...overrides.ssh,
    },

    backup: {
      run: vi.fn().mockResolvedValue({ ok: true, stats: {} }),
      cancel: vi.fn().mockResolvedValue(undefined),
      onProgress: vi.fn().mockReturnValue(() => {}),
      ...overrides.backup,
    },

    update: {
      check: vi.fn().mockResolvedValue({ ok: true, version: '1.1.0' }),
      install: vi.fn(),
      onStatus: vi.fn().mockReturnValue(() => {}),
      ...overrides.update,
    },

    local: {
      clearFolder: vi.fn().mockResolvedValue({ ok: true }),
      exists: vi.fn().mockResolvedValue(true),
      stat: vi.fn().mockResolvedValue({ ok: true, exists: false }),
      reveal: vi.fn().mockResolvedValue({ ok: true }),
      ...overrides.local,
    },

    downloads: {
      start: vi.fn().mockResolvedValue({ ok: true, id: 'download-1' }),
      cancel: vi.fn().mockResolvedValue({ ok: true }),
      dismiss: vi.fn().mockResolvedValue({ ok: true }),
      list: vi.fn().mockResolvedValue([]),
      onUpdate: vi.fn().mockReturnValue(() => {}),
      ...overrides.downloads,
    },

    remote: {
      list: vi.fn().mockResolvedValue({ ok: true, entries: [] }),
      tree: vi.fn().mockResolvedValue({ ok: true, dirMap: {} }),
      checkout: vi.fn().mockResolvedValue({ ok: true, created: [] }),
      readFile: vi.fn().mockResolvedValue({ ok: true, content: '' }),
      writeFile: vi.fn().mockResolvedValue({ ok: true }),
      writeFileBinary: vi.fn().mockResolvedValue({ ok: true }),
      delete: vi.fn().mockResolvedValue({ ok: true, trashed: false }),
      trashCheck: vi.fn().mockResolvedValue({ ok: true }),
      trashList: vi.fn().mockResolvedValue({ ok: true, entries: [] }),
      trashRestore: vi.fn().mockResolvedValue({ ok: true, restoredPath: '', renamed: false }),
      trashPurge: vi.fn().mockResolvedValue({ ok: true, purged: 0 }),
      move: vi.fn().mockResolvedValue({ ok: true }),
      copy: vi.fn().mockResolvedValue({ ok: true, via: 'ssh cp' }),
      execCapable: vi.fn().mockResolvedValue({ ok: true, capable: true }),
      verifyClean: vi.fn().mockResolvedValue({ ok: true, total: 0, confirmed: [], notFound: [], mismatched: [], unverified: [] }),
      verifyDelete: vi.fn().mockResolvedValue({ ok: true, deleted: 0, errors: [] }),
      diskUsage: vi.fn().mockResolvedValue({ ok: true, total: 10 * 1024 ** 3, used: 4 * 1024 ** 3, free: 6 * 1024 ** 3 }),
      entryInfo: vi.fn().mockResolvedValue({ ok: true, mode: '644', owner: 'user', group: 'users', created: null, isSymlink: false, symlinkTarget: null }),
      sizeScan:       vi.fn().mockResolvedValue({ ok: true }),
      sizeCancel:     vi.fn().mockResolvedValue(undefined),
      onSizeProgress:      vi.fn().mockReturnValue(() => {}),
      onSizeLevel:         vi.fn().mockReturnValue(() => {}),
      onSizeDone:          vi.fn().mockReturnValue(() => {}),
      onSizeError:         vi.fn().mockReturnValue(() => {}),
      sizeLoadCache:       vi.fn().mockResolvedValue(null),
      sizeScanSubtree:     vi.fn().mockResolvedValue({ ok: true }),
      sizeSaveCache:       vi.fn().mockResolvedValue({ ok: true }),
      mediaScan:    vi.fn().mockResolvedValue({ ok: true }),
      mediaCancel:  vi.fn().mockResolvedValue({ ok: true }),
      onMediaFound: vi.fn().mockReturnValue(() => {}),
      onMediaDone:  vi.fn().mockReturnValue(() => {}),
      onMediaError: vi.fn().mockReturnValue(() => {}),
      trimVideo: vi.fn().mockResolvedValue({ ok: true, outPath: '/remote/clip.mp4' }),
      videoFrameRate: vi.fn().mockResolvedValue({ ok: true, fps: 30 }),
      mediaPlayability: vi.fn().mockResolvedValue({ ok: true, status: 'unknown' }),
      cancelEdit: vi.fn().mockResolvedValue({ ok: false }),
      onEditProgress: vi.fn().mockReturnValue(() => {}),
      rotateVideo: vi.fn().mockResolvedValue({ ok: true, outPath: '/remote/clip_rotated.mp4' }),
      cropVideo: vi.fn().mockResolvedValue({ ok: true, outPath: '/remote/clip_cropped.mp4' }),
      trimCapability: vi.fn().mockResolvedValue({ ok: true, mode: 'server' }),
      downloadFfmpeg: vi.fn().mockResolvedValue({ ok: true, path: 'C:/ffmpeg/ffmpeg.exe' }),
      cancelFfmpegDownload: vi.fn().mockResolvedValue({ ok: true }),
      onFfmpegDownloadProgress: vi.fn().mockReturnValue(() => {}),
      locateFfmpeg: vi.fn().mockResolvedValue({ ok: true, path: 'C:/tools/ffmpeg.exe' }),
      ...overrides.remote,
    },

    ...(overrides.getAutostart && { getAutostart: overrides.getAutostart }),
    ...(overrides.setAutostart && { setAutostart: overrides.setAutostart }),
  }
}
