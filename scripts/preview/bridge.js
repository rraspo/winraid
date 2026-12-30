// Installs a browser-only stand-in for window.winraid (the Tauri bridge,
// see src/platform/tauriApi.js) plus the screen-driving logic that puts
// the app on the screen named by the ?screen= query param. Loaded via a
// <script type="module"> injected before /src/main.jsx (see vite.config.js)
// so the bridge exists before React mounts.
//
// This is a plain implementation, not the vitest mock (src/__mocks__/winraid.js
// depends on `vi` and cannot run in a browser) — but it mirrors the same
// method surface so the two stay easy to compare.
//
// Image bytes: nas-stream:// is a custom URL scheme. A browser refuses it
// (net::ERR_UNKNOWN_URL_SCHEME) before any page script — including this
// bridge — ever sees the request, so there is no way to serve pixels for it
// from here. scripts/preview/shoot.mjs fulfills those requests instead, via
// a Playwright network route registered before navigation. window.winraid
// still exposes __winraidPreview.streamUrl below as the documented override
// point, for whenever src/utils/nasStream.js is wired to consult it.
import {
  CONFIG, WATCHER_STATUS, QUEUE_JOBS, QUEUE_STATS,
  ACTIVITY_ENTRIES, LOG_ENTRIES, REMOTE_ENTRIES, DISK_USAGE,
  SIZE_TREES, SIZE_META, MEDIA_FILES, SYSTEM_ACCENT_COLOR, DOWNLOAD_JOBS,
} from './fixtures.js'
import { SCREEN_NAMES } from './screens.js'
import { CONFIG_SET_ALLOWLIST } from '../../src/platform/configAllowlist.js'

function clone(value) {
  return value === undefined ? value : JSON.parse(JSON.stringify(value))
}

function getByPath(source, path) {
  return path.split('.').reduce((value, segment) => (value == null ? undefined : value[segment]), source)
}

function setByPath(target, path, value) {
  const segments = path.split('.')
  let node = target
  for (let i = 0; i < segments.length - 1; i++) {
    const segment = segments[i]
    if (typeof node[segment] !== 'object' || node[segment] === null) node[segment] = {}
    node = node[segment]
  }
  node[segments[segments.length - 1]] = value
}

function createChannel() {
  const subscribers = new Set()
  return {
    subscribe(callback) {
      subscribers.add(callback)
      return () => subscribers.delete(callback)
    },
    emit(payload) {
      subscribers.forEach((callback) => callback(payload))
    },
  }
}

const configStore = clone(CONFIG)
// ?theme=light|dark overrides the fixture's theme, so a screen can be checked
// in both without a second fixture set.
const requestedTheme = new URLSearchParams(location.search).get('theme')
if (requestedTheme === 'light' || requestedTheme === 'dark') configStore.appearance.theme = requestedTheme
const queueJobs = clone(QUEUE_JOBS)
// { mode, connectionId, paths } | null — the harness's stand-in for the main
// process's single clipboard buffer (src-tauri/src/remote/clipboard.rs).
let clipboardState = null

const channels = {
  watcherStatus: createChannel(),
  queueUpdated: createChannel(),
  queueProgress: createChannel(),
  logEntry: createChannel(),
  activityEntry: createChannel(),
  backupProgress: createChannel(),
  updateStatus: createChannel(),
  downloadsUpdate: createChannel(),
  sizeProgress: createChannel(),
  sizeLevel: createChannel(),
  sizeDone: createChannel(),
  sizeError: createChannel(),
  mediaFound: createChannel(),
  mediaDone: createChannel(),
  mediaError: createChannel(),
  ffmpegDownloadProgress: createChannel(),
}

window.winraid = {
  getVersion: () => Promise.resolve('0.0.0-preview'),
  getPathsForFiles: (files) => Promise.resolve(Array.from(files ?? []).map((file) => file?.name ?? '').filter(Boolean)),
  selectFolder: () => Promise.resolve(null),
  selectDownloadPath: () => Promise.resolve(null),
  showImageContextMenu: () => Promise.resolve({ ok: true }),
  onImageDownloadRequested: () => () => {},

  url: {
    fetch: () => Promise.resolve({ ok: false, error: 'URL fetch is not available in the preview harness' }),
  },

  cache: {
    thumbSize: () => Promise.resolve({ bytes: 42 * 1024 * 1024 }),
    clearThumbs: () => Promise.resolve(undefined),
    invalidateFile: () => Promise.resolve({ ok: true }),
    getVideoFrame: () => Promise.resolve({ hit: false }),
    saveVideoFrame: () => Promise.resolve({ ok: true }),
  },

  config: {
    get: (key) => Promise.resolve(key == null ? clone(configStore) : clone(getByPath(configStore, key))),
    // The real main process refuses a write to a key that is not allowlisted.
    // The harness has to refuse it too, or it verifies a setting the built
    // app cannot save — which is exactly how the default-connection setting
    // passed here and failed on Windows.
    set: (key, value) => {
      const topKey = String(key).split('.')[0]
      if (!CONFIG_SET_ALLOWLIST.includes(topKey)) {
        console.error(`[preview] refused config write to "${key}" — not in src/platform/configAllowlist.js`)
        return Promise.resolve({ error: 'forbidden key' })
      }
      setByPath(configStore, key, value)
      return Promise.resolve(undefined)
    },
  },

  watcher: {
    start: () => Promise.resolve(undefined),
    stop: () => Promise.resolve(undefined),
    list: () => Promise.resolve(clone(WATCHER_STATUS)),
    pauseAll: () => Promise.resolve(undefined),
    resumeAll: () => Promise.resolve(undefined),
    onStatus: (callback) => channels.watcherStatus.subscribe(callback),
  },

  queue: {
    list: (connectionId) => Promise.resolve(
      clone(connectionId ? queueJobs.filter((job) => job.connectionId === connectionId) : queueJobs),
    ),
    stats: () => Promise.resolve(clone(QUEUE_STATS)),
    reduceCompleted: () => Promise.resolve(clone(QUEUE_STATS)),
    retry: () => Promise.resolve(undefined),
    remove: () => Promise.resolve(undefined),
    clearDone: () => Promise.resolve(undefined),
    clearStale: () => Promise.resolve({ removed: 0 }),
    enqueueBatch: () => Promise.resolve(undefined),
    dropUpload: () => Promise.resolve({ ok: true, count: 0 }),
    cancel: () => Promise.resolve(undefined),
    pause: () => Promise.resolve(undefined),
    resume: () => Promise.resolve(undefined),
    onUpdated: (callback) => channels.queueUpdated.subscribe(callback),
    onProgress: (callback) => channels.queueProgress.subscribe(callback),
  },

  log: {
    getPath: () => Promise.resolve('C:\\Users\\user\\AppData\\Roaming\\WinRaid\\logs\\winraid.log'),
    tail: () => Promise.resolve(clone(LOG_ENTRIES)),
    reveal: () => Promise.resolve(undefined),
    clear: () => Promise.resolve(undefined),
    write: () => Promise.resolve(undefined),
    onEntry: (callback) => channels.logEntry.subscribe(callback),
  },

  activity: {
    tail: () => Promise.resolve(clone(ACTIVITY_ENTRIES)),
    onEntry: (callback) => channels.activityEntry.subscribe(callback),
    reveal: () => Promise.resolve({ ok: true }),
  },

  ssh: {
    test: () => Promise.resolve({ ok: true }),
    forgetHostKey: () => Promise.resolve({ ok: true }),
    scanConfigs: () => Promise.resolve([]),
    listDir: () => Promise.resolve({ ok: true, entries: [] }),
    mkdir: () => Promise.resolve({ ok: true }),
  },

  backup: {
    run: () => Promise.resolve({ ok: true, stats: {} }),
    cancel: () => Promise.resolve(undefined),
    onProgress: (callback) => channels.backupProgress.subscribe(callback),
  },

  update: {
    check: () => Promise.resolve({ ok: true, version: '0.0.0-preview' }),
    install: () => {},
    onStatus: (callback) => channels.updateStatus.subscribe(callback),
  },

  whatsNew: {
    open: () => Promise.resolve({ ok: true }),
    close: () => Promise.resolve({ ok: true }),
  },

  tray: {
    openFlyout: () => Promise.resolve({ ok: true }),
    showMain: () => Promise.resolve({ ok: true }),
    quit: () => Promise.resolve({ ok: true }),
    onOpened: () => () => {},
  },

  clipboard: {
    set: (mode, connectionId, paths) => {
      clipboardState = { mode, connectionId, paths: [...paths] }
      return Promise.resolve({ ok: true })
    },
    get: () => Promise.resolve(clone(clipboardState)),
    clear: () => {
      clipboardState = null
      return Promise.resolve({ ok: true })
    },
  },

  local: {
    clearFolder: () => Promise.resolve({ ok: true }),
    exists: () => Promise.resolve(true),
    stat: () => Promise.resolve({ ok: true, exists: true, size: 4_200_000, mtime: Date.now() - 2 * 60_000 }),
    reveal: () => Promise.resolve({ ok: true }),
  },

  // The downloads screen shows the panel with one job in each state; every
  // other screen starts with none.
  downloads: {
    start: () => Promise.resolve({ ok: true, id: 'preview-download' }),
    cancel: () => Promise.resolve({ ok: true }),
    dismiss: () => Promise.resolve({ ok: true }),
    list: () => Promise.resolve(new URLSearchParams(location.search).get('screen') === 'downloads' ? clone(DOWNLOAD_JOBS) : []),
    onUpdate: (callback) => channels.downloadsUpdate.subscribe(callback),
  },

  remote: {
    list: (connectionId, path) => {
      const entries = REMOTE_ENTRIES[`${connectionId}:${path}`] ?? []
      return Promise.resolve({ ok: true, entries: clone(entries) })
    },
    tree: () => Promise.resolve({ ok: true, dirMap: {} }),
    checkout: () => Promise.resolve({ ok: true, created: [] }),
    readFile: () => Promise.resolve({ ok: true, content: '' }),
    writeFile: () => Promise.resolve({ ok: true }),
    writeFileBinary: () => Promise.resolve({ ok: true }),
    delete: () => Promise.resolve({ ok: true, trashed: false }),
    trashCheck: () => Promise.resolve({ ok: true }),
    trashList: () => Promise.resolve({ ok: true, entries: [] }),
    trashRestore: () => Promise.resolve({ ok: true, restoredPath: '', renamed: false }),
    trashPurge: () => Promise.resolve({ ok: true, purged: 0 }),
    move: () => Promise.resolve({ ok: true }),
    copy: () => Promise.resolve({ ok: true, via: 'ssh cp' }),
    // Every preview connection can run server-side commands — a restricted,
    // no-exec connection has no fixture data of its own to browse here.
    execCapable: () => Promise.resolve({ ok: true, capable: true }),
    mkdir: () => Promise.resolve({ ok: true }),
    verifyClean: () => Promise.resolve({ ok: true, total: 0, confirmed: [], notFound: [] }),
    verifyDelete: () => Promise.resolve({ ok: true, deleted: 0, errors: [] }),

    diskUsage: (connectionId) => Promise.resolve(clone(DISK_USAGE[connectionId] ?? { ok: false, error: 'Not supported' })),

    entryInfo: () => Promise.resolve({
      ok: true, mode: '644', owner: 'user', group: 'users', created: null, isSymlink: false, symlinkTarget: null,
    }),

    sizeScan: () => Promise.resolve({ ok: true }),
    sizeScanSubtree: () => Promise.resolve({ ok: true }),
    sizeCancel: () => Promise.resolve(undefined),
    onSizeProgress: (callback) => channels.sizeProgress.subscribe(callback),
    onSizeLevel: (callback) => channels.sizeLevel.subscribe(callback),
    onSizeDone: (callback) => channels.sizeDone.subscribe(callback),
    onSizeError: (callback) => channels.sizeError.subscribe(callback),
    sizeLoadCache: (connectionId) => {
      const tree = SIZE_TREES[connectionId]
      if (!tree) return Promise.resolve(null)
      return Promise.resolve(clone({ tree, scanMeta: SIZE_META[connectionId] ?? null }))
    },
    sizeSaveCache: () => Promise.resolve({ ok: true }),

    mediaScan: (connectionId) => {
      const files = MEDIA_FILES[connectionId] ?? []
      // Deferred so effects that subscribe to onMediaFound/onMediaDone
      // before calling mediaScan (as the real app does) see both events.
      setTimeout(() => {
        if (files.length > 0) channels.mediaFound.emit({ files: clone(files) })
        channels.mediaDone.emit({ totalMatches: files.length, durationMs: 420 })
      }, 30)
      return Promise.resolve({ ok: true })
    },
    mediaCancel: () => Promise.resolve(undefined),
    onMediaFound: (callback) => channels.mediaFound.subscribe(callback),
    onMediaDone: (callback) => channels.mediaDone.subscribe(callback),
    onMediaError: (callback) => channels.mediaError.subscribe(callback),

    trimVideo: () => Promise.resolve({ ok: true, outPath: '' }),
    videoFrameRate: () => Promise.resolve({ ok: true, fps: 30000 / 1001 }),
    rotateVideo: () => Promise.resolve({ ok: true, outPath: '' }),
    cropVideo: () => Promise.resolve({ ok: true, outPath: '' }),
    // 'nas' (server-side ffmpeg, no local-trim consent needed) rather than
    // 'none' — so the quick-look-trim preview screen reaches the actual trim
    // timeline instead of stalling on the "no engine available" setup card.
    trimCapability: () => Promise.resolve({ ok: true, mode: 'nas' }),
    downloadFfmpeg: () => Promise.resolve({ ok: true, path: '' }),
    cancelFfmpegDownload: () => Promise.resolve({ ok: true }),
    onFfmpegDownloadProgress: (callback) => channels.ffmpegDownloadProgress.subscribe(callback),
    locateFfmpeg: () => Promise.resolve({ ok: true, path: '' }),
  },

  // Not part of the real preload surface (grep across src/ turns up no
  // consumer) — included because the card asked for it explicitly. Kept
  // here as a documented, currently-inert namespace rather than left out.
  system: {
    accentColor: () => Promise.resolve(SYSTEM_ACCENT_COLOR),
    onAccentColorChanged: () => () => {},
  },

  // Window chrome for the frameless shell. A browser tab has no window
  // controls to drive, so these resolve without doing anything.
  window: {
    minimize: () => Promise.resolve(),
    toggleMaximize: () => Promise.resolve(),
    close: () => Promise.resolve(),
    isMaximized: () => Promise.resolve(false),
    onMaximizedChanged: () => () => {},
  },
}

// Documented override point for a future src/utils/nasStream.js change that
// would consult it — see the file header for why the harness does not rely
// on this today.
window.__winraidPreview = {
  streamUrl(connectionId, remotePath) {
    const encodedPath = remotePath.split('/').map(encodeURIComponent).join('/')
    return `http://nas-stream.localhost/${encodeURIComponent(connectionId)}${encodedPath}`
  },
}

// ---------------------------------------------------------------------------
// Screen driving
// ---------------------------------------------------------------------------
// Each screen is an ordered list of steps. A step finds an element (by CSS
// selector, or by accessible role + name) and acts on it, retrying for up to
// 5s so it survives the app's async loads (config fetch, directory listing,
// media scan). The app sets data-preview-ready on <html> once its steps
// finish, which shoot.mjs waits on before screenshotting.

function findByRole(role, name) {
  const candidates = Array.from(document.querySelectorAll(role === 'button' ? 'button' : `[role="${role}"]`))
  return candidates.find((el) => (el.textContent ?? '').trim() === name) ?? null
}

function findFirst(selector) {
  return document.querySelector(selector)
}

async function retryUntil(findFn, { timeoutMs = 5000, intervalMs = 100 } = {}) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const found = findFn()
    if (found) return found
    if (Date.now() >= deadline) return null
    await new Promise((resolve) => setTimeout(resolve, intervalMs))
  }
}

async function runStep(step) {
  const element = await retryUntil(step.find)
  if (!element) {
    console.warn(`[preview] step could not find its target: ${step.description}`)
    return false
  }
  step.act(element)
  return true
}

function clickNav(name) {
  return {
    description: `click nav item "${name}"`,
    find: () => findByRole('button', name),
    act: (el) => el.click(),
  }
}

function clickSelector(selector, description) {
  return {
    description: description ?? `click ${selector}`,
    find: () => findFirst(selector),
    act: (el) => el.click(),
  }
}

function clickButton(name) {
  return {
    description: `click button "${name}"`,
    find: () => findByRole('button', name),
    act: (el) => el.click(),
  }
}

// Right-clicks an element, the way EntryMenu's cursor-anchored context menu
// actually opens — distinct from clicking its own "..." button, which
// anchors to the button instead. Fires a real `contextmenu` event at the
// element's own on-screen position rather than a synthesized click.
function openContextMenu(selector, description) {
  return {
    description: description ?? `right-click ${selector}`,
    find: () => findFirst(selector),
    act: (el) => {
      const rect = el.getBoundingClientRect()
      el.dispatchEvent(new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
        clientX: rect.left + rect.width / 2,
        clientY: rect.top + rect.height / 2,
      }))
    },
  }
}

// Every screen is reached through the nav rail (Browse, Size map and
// Backup open the active connection's tab); overlays and tabs are then
// opened from inside the Browse screen.
const FIRST_IMAGE_ENTRY = '[data-entry-path$=".jpg"]'
const FIRST_VIDEO_ENTRY = '[data-entry-path$=".mp4"]'
const FIRST_TEXT_ENTRY = '[data-entry-path$=".md"], [data-entry-path$=".txt"]'
const VIEW_BUTTON = 'button[aria-label="View"]'
// EntryMenu's own "..." button — the only <button> inside a file row (a
// folder row also has its name button, so this only targets files).
const FIRST_IMAGE_ENTRY_MENU_BTN = `${FIRST_IMAGE_ENTRY} button`
// The row's selection checkbox — a plain click on its label selects that
// one entry, the same as the real ctrl-click shortcut it also serves.
const FIRST_IMAGE_ENTRY_CHECKBOX = `${FIRST_IMAGE_ENTRY} label`
// A second, distinct row's checkbox — used to reach a genuine multi-
// selection so the bulk bar's screenshot reads as plural ("2 selected"),
// not the single-entry count the 'browse-selection' screen already covers.
const SECOND_SELECT_ENTRY_CHECKBOX = '[data-entry-path$=".png"] label'

const SCREEN_STEPS = {
  dashboard: [],
  connections: [
    clickNav('Connections'),
  ],
  'connection-wizard': [
    clickNav('Connections'),
    clickButton('New connection'),
  ],
  queue: [
    clickNav('Queue'),
  ],
  browse: [
    clickNav('Browse'),
    clickSelector(VIEW_BUTTON, 'open the View dropdown'),
    clickButton('Grid view'),
  ],
  'browse-list': [
    clickNav('Browse'),
  ],
  // Row 1's Forward button, live: walk into a folder then Back out of it,
  // leaving a forward entry to step into. Up one level needs no screen of
  // its own — it is enabled on every other 'browse' screen already, since
  // none of them sit at the filesystem root.
  'browse-forward-enabled': [
    clickNav('Browse'),
    clickSelector('[data-entry-path$="/photos"]', 'open the photos folder'),
    clickSelector('button[aria-label="Back"]', 'go back to the media root, leaving Forward enabled'),
  ],
  // Row 2's "..." overflow menu, open — the two-row toolbar's command bar
  // with its grouped, divider-separated menu on screen.
  'browse-command-overflow': [
    clickNav('Browse'),
    clickSelector('button[aria-label="More options"]', 'open the row 2 overflow menu'),
  ],
  // A row checked — row 2's file-management cluster goes from its resting
  // disabled state (nothing selected) to Rename/Delete enabled.
  'browse-selection': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_CHECKBOX, 'select the first image entry'),
  ],
  // Two rows checked — the transient "Selection" toolbar (Move/Delete/Clear)
  // that floats over the list once a multi-selection exists.
  'browse-bulk-bar': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_CHECKBOX, 'select the first image entry'),
    clickSelector(SECOND_SELECT_ENTRY_CHECKBOX, 'select a second entry, opening the bulk bar'),
  ],
  // Cut pending — Paste lights up from clipboard contents alone, with
  // nothing selected in the current directory.
  'browse-clipboard-cut': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_CHECKBOX, 'select the first image entry'),
    clickSelector('button[aria-label="Cut"]', 'cut the selection, enabling Paste'),
  ],
  // Copy pending — same Paste-enabled state, reached through Copy instead.
  'browse-clipboard-copy': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_CHECKBOX, 'select the first image entry'),
    clickSelector('button[aria-label="Copy"]', 'copy the selection, enabling Paste'),
  ],
  // Row 1's connection picker menu, open — carries the cross-connection
  // favourites list below a divider under the connection list.
  'browse-connection-picker-favorites': [
    clickNav('Browse'),
    clickSelector('button[aria-label^="Connection:"]', 'open the connection picker menu'),
  ],
  'quick-look': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY, 'open the first image entry in Quick Look'),
  ],
  'quick-look-crop': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY, 'open the first image entry in Quick Look'),
    clickButton('Crop'),
  ],
  'quick-look-trim': [
    clickNav('Browse'),
    clickSelector(FIRST_VIDEO_ENTRY, 'open the first video entry in Quick Look'),
    clickButton('Trim'),
  ],
  editor: [
    clickNav('Browse'),
    clickSelector(FIRST_TEXT_ENTRY, 'open the first text entry in an editor tab'),
  ],
  play: [
    clickNav('Play wall'),
  ],
  // Opened from the Play button inside the browser toolbar rather than the
  // nav rail — the covering mode that draws over the browser instead of
  // taking a nav destination of its own.
  'play-covering': [
    clickNav('Browse'),
    clickSelector('button[aria-label="More options"]', 'open the row 2 overflow menu'),
    clickButton('Play slideshow'),
  ],
  'play-fullscreen': [
    clickNav('Play wall'),
    clickButton('Fullscreen'),
  ],
  size: [
    clickNav('Size map'),
  ],
  backup: [
    clickNav('Backup'),
  ],
  logs: [
    clickNav('Logs'),
  ],
  settings: [
    clickNav('Settings'),
  ],
  // The downloads panel over the browser, fed by DOWNLOAD_JOBS (see the
  // downloads stub above).
  downloads: [
    clickNav('Browse'),
  ],
  // The tray flyout is not a nav destination inside App — it is a separate
  // #tray hash route (see src/main.jsx), switched to below before main.jsx
  // mounts. No further driving is needed once that route is loaded.
  tray: [],
  'delete-dialog': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_MENU_BTN, "open the first image entry's menu"),
    clickButton('Delete'),
  ],
  'bulk-delete-dialog': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_CHECKBOX, 'select the first image entry'),
    clickSelector('button[aria-label="Delete selected"]', 'open the toolbar bulk-delete dialog'),
  ],
  // The folder picker opened from Move / Rename's Browse button.
  'move-picker': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_MENU_BTN, "open the first image entry's menu"),
    clickButton('Move / Rename'),
    clickButton('Browse'),
  ],
  // The standalone Favorites button and its cross-connection browsing
  // dropdown are gone from the toolbar — the add/remove toggle that
  // survives now lives in the row 2 overflow menu, so this screen opens
  // that instead.
  'favorites-menu': [
    clickNav('Browse'),
    clickSelector('button[aria-label="More options"]', 'open the row 2 overflow menu'),
  ],
  // The real trigger is a right-click, not the "..." button — a
  // cursor-anchored menu clamps to the viewport differently than a
  // button-anchored one.
  'entry-context-menu': [
    clickNav('Browse'),
    openContextMenu(FIRST_IMAGE_ENTRY, 'right-click the first image entry'),
  ],
  // The Properties modal, opened via the per-entry "..." menu (the other
  // reachable surface — the overflow menu's own Properties item — leads to
  // the same dialog).
  'properties-dialog': [
    clickNav('Browse'),
    clickSelector(FIRST_IMAGE_ENTRY_MENU_BTN, "open the first image entry's menu"),
    clickButton('Properties'),
  ],
  // The Options popover, anchored to row 2's overflow button.
  'browse-options-popover': [
    clickNav('Browse'),
    clickSelector('button[aria-label="More options"]', 'open the row 2 overflow menu'),
    clickButton('Options'),
  ],
}

// A screen whose steps could not all run never becomes "ready": the shoot
// script's wait then fails loudly instead of capturing whatever screen the
// app happened to be on. The failed step is recorded on <html> for
// diagnosis.
async function driveToScreen(screenName) {
  const steps = SCREEN_STEPS[screenName]
  if (steps === undefined) {
    console.warn(`[preview] unknown screen "${screenName}" — known screens: ${SCREEN_NAMES.join(', ')}`)
    document.documentElement.setAttribute('data-preview-error', `unknown screen "${screenName}"`)
    return
  }
  for (const step of steps) {
    // Steps are an ordered sequence (each depends on the previous one's
    // result), so they run one at a time rather than in parallel.
    const stepRan = await runStep(step)
    if (!stepRan) {
      document.documentElement.setAttribute('data-preview-error', step.description)
      return
    }
  }
  document.documentElement.setAttribute('data-preview-ready', 'true')
}

const requestedScreen = new URLSearchParams(location.search).get('screen')

// The tray flyout renders from a #tray hash route rather than a nav
// destination inside App (see src/main.jsx) — set it now, synchronously,
// so it is already in place when main.jsx's mount-time check runs.
if (requestedScreen === 'tray') {
  window.location.hash = '#tray'
}

if (requestedScreen) {
  // Wait for the app to mount before driving it — main.jsx renders
  // synchronously, but the initial config.get() round-trip is async.
  window.addEventListener('DOMContentLoaded', () => {
    driveToScreen(requestedScreen)
  })
} else {
  document.documentElement.setAttribute('data-preview-ready', 'true')
}
