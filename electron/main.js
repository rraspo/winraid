import {
  app,
  BrowserWindow,
  ipcMain,
  protocol,
  session,
  Tray,
  Menu,
  MenuItem,
  nativeImage,
  clipboard,
  dialog,
  shell,
  powerMonitor,
  net,
  systemPreferences,
  screen,
} from 'electron'
import { spawn } from 'child_process'
import { join, basename, relative, dirname, resolve, sep, extname } from 'path'
import { pathToFileURL } from 'url'
import { readFileSync, existsSync, mkdirSync, rmSync, statSync, utimesSync } from 'fs'
import { readdir as readdirAsync, stat as statAsync, mkdir as mkdirAsync, writeFile as writeFileAsync, readFile as readFileAsync, access as accessAsync, rm as rmAsync, unlink as unlinkAsync } from 'fs/promises'
import { createHash, randomUUID } from 'crypto'
import { homedir, userInfo, tmpdir } from 'os'
import { initLogger, getLogPath, clearLog, log } from './logger.js'
import { formatRendererLog } from './renderer-log.js'
import { initActivity, pushActivity, tailActivity, clearActivity, flushActivity } from './activity.js'
import { describeActivity, failureTitle } from './activity-format.js'
import { listCommand, parseListOutput, readdirEntries } from './remote-list.js'
import { entryInfoCommand, readlinkCommand, parseEntryInfoOutput } from './remote-entry-info.js'
import { validateRemotePath } from './validation.js'
import { backupWalkRemote, remoteWalkCreate, mediaWalk } from './sftp-helpers.js'
import { moveRemotePath } from './remote-move.js'
import { copyRemotePath } from './remote-copy.js'
import { createClipboardStore, shouldClearClipboardForConnectionsChange } from './clipboard.js'
import { createDownloadManager } from './downloads.js'
import { listTrash, restoreFromTrash, purgeTrash } from './remote-trash.js'
import { deleteRemote } from './remote-delete.js'
import { checkTrashFolder } from './trash-folder-check.js'
import { resolveTrashFolder, trashContextFor } from './trash-context.js'
import { execWithTimeout } from './exec-helpers.js'
import {
  pickSizeTool, sizeCommand, parseSizeKb, probeCommand, parseProbe,
  mountsCommand, parseMounts, isMountPoint, toolForPath, levelEntry,
} from './size-tools.js'
import { createLimiter } from './limiter.js'
import { shQuote } from './shell-quote.js'
import { buildRemoteTreeCommand } from './remote-tree-cmd.js'
import { isWithinBase } from './path-guard.js'
import { runTrim, shellFromArgs, probeFfmpegCommand, parseFfmpegProbe, FFMPEG_PINNED_VERSION, ffmpegStreamProbeArgs, parseVideoFrameRate } from './video-trim.js'
import { supportsDisplayRotation, parseRotation, combineRotation, probeRotationCommand, ffmpegRotateCommand, ffmpegRotateArgs } from './video-rotate.js'
import { runCrop } from './video-crop.js'
import { findLocalFfmpeg, downloadFfmpeg, validateFfmpegBinary } from './ffmpeg-local.js'
import { createWindowOpenHandler, createWillNavigateHandler } from './window-guards.js'
import { NAS_STREAM_PRIVILEGES, withCors, preflightResponse } from './nas-stream-cors.js'
import { init as initIpcBridge, sendToRenderer as sendToMainWindow, notify } from './ipc-bridge.js'
import * as watcher from './watcher.js'
import * as queue from './queue.js'
import { deletesLocalAfterUpload } from './folder-mode.js'
import { wireTrayEvents } from './tray-events.js'
import { watchableConnections } from './watchable.js'
import { planLaunchWatchers, withWatchIntent, describeBlockedWatcher } from './watcher-startup.js'
import { CONFIG_SET_ALLOWLIST } from './config-allowlist.js'
import { decideCacheAction, stampCacheMtime } from './thumb-cache-freshness.js'
import { saveVideoFrame, loadVideoFrame, removeVideoFrame } from './video-frame-cache.js'

// ---------------------------------------------------------------------------
// Process and app identity — must run synchronously before app.whenReady().
// Without these, Chromium child processes (GPU, utility, renderer) inherit
// the package.json "description" field as their Task Manager name in the
// packaged build.
//
// setAppUserModelId is skipped in dev: Windows looks up the AUMID in its
// registered apps, and without a Start Menu shortcut (which the NSIS
// installer creates in production) the lookup falls back to Electron's
// default icon — overriding BrowserWindow.icon. In dev we want Electron's
// own binary identity for Task Manager (unavoidable anyway) but the
// WinRaid icon on the taskbar entry, which the BrowserWindow.icon option
// provides as long as AUMID isn't redirecting it elsewhere.
// ---------------------------------------------------------------------------
app.setName('WinRaid')
if (app.isPackaged) {
  app.setAppUserModelId('com.winraid.app')
}

// ---------------------------------------------------------------------------
// Custom protocol scheme declaration — must happen synchronously before
// app.whenReady(), before any BrowserWindow is created.
// ---------------------------------------------------------------------------
protocol.registerSchemesAsPrivileged([
  { scheme: 'nas-stream', privileges: NAS_STREAM_PRIVILEGES },
])

// ---------------------------------------------------------------------------
// Single-instance lock
// ---------------------------------------------------------------------------
if (!app.requestSingleInstanceLock()) {
  app.quit()
  process.exit(0)
}

// ---------------------------------------------------------------------------
// Module-level state
// ---------------------------------------------------------------------------
let mainWindow  = null
let tray        = null
let isQuitting  = false  // set before app.quit() so the close handler lets the window close instead of hiding to tray
let _backupCurrentToken = null  // per-run cancellation token for backup:run
let _backupCurrentConn  = null  // active SSH Client during backup:run — used to interrupt fastGet

// The tray flyout window, created lazily on first open — see
// createTrayFlyoutWindow() below.
let trayFlyoutWindow = null
// Whether the current trayFlyoutWindow has painted its first frame yet —
// showTrayFlyout() waits for that on the window's first open so it never
// reveals an unpainted frame; a later reopen shows it straight away.
let trayFlyoutPainted = false

// Forwards to the main window (via ipc-bridge) and, when it is open, the
// tray flyout window too — the flyout subscribes to the same watcher/queue
// channels the main window does, so every existing sendToRenderer call
// site reaches it for free.
function sendToRenderer(channel, payload) {
  sendToMainWindow(channel, payload)
  if (trayFlyoutWindow?.webContents && !trayFlyoutWindow.webContents.isDestroyed()) {
    trayFlyoutWindow.webContents.send(channel, payload)
  }
}

/** Active size scans: connectionId → { cancelled: boolean } */
const _sizeScans = new Map()

/** Active media scans: connectionId → AbortController */
const _mediaScans = new Map()

// Names skipped during size scans (NAS metadata that inflates/clutters sizes).
const _SIZE_IGNORE = new Set(['@eaDir', '#recycle', '.@__thumb'])

// Detected sizing tool per connection (diskus if present, else du). Cached so
// detection runs once per connection rather than per scan.
const _sizeToolCache = new Map()

async function _detectSizeTool(connId, client) {
  if (_sizeToolCache.has(connId)) return _sizeToolCache.get(connId)
  let tool = 'du'
  try {
    const { stdout } = await execWithTimeout(client, probeCommand(), 15_000)
    tool = pickSizeTool(parseProbe(stdout))
  } catch {
    // probe failed — du is the safe default
  }
  _sizeToolCache.set(connId, tool)
  log('info', `[size-scan] sizing tool for ${connId}: ${tool}`)
  return tool
}

const _ffmpegCache = new Map()

// Detect whether ffmpeg is on PATH for this connection. Cached per connection,
// mirroring _detectSizeTool. Returns { available, version? }.
async function _detectFfmpeg(connId, client) {
  if (_ffmpegCache.has(connId)) return _ffmpegCache.get(connId)
  let probe = { available: false }
  try {
    const { stdout } = await execWithTimeout(client, probeFfmpegCommand(), 15_000)
    probe = parseFfmpegProbe(stdout)
  } catch {
    probe = { available: false }
  }
  _ffmpegCache.set(connId, probe)
  return probe
}

// List immediate children of dirPath with type + (file) size, via SFTP readdir.
function _readChildren(sftp, dirPath) {
  return new Promise((resolve, reject) => {
    sftp.readdir(dirPath, (err, list) => {
      if (err) return reject(err)
      const base = dirPath.replace(/\/+$/, '')
      const out = []
      for (const e of list ?? []) {
        const name = e.filename
        if (!name || name.startsWith('.') || _SIZE_IGNORE.has(name)) continue
        const mode = e.attrs?.mode ?? 0
        const isDir = (mode & 0o170000) === 0o040000
        out.push({
          name,
          path: `${base}/${name}`,
          type: isDir ? 'dir' : 'file',
          sizeBytes: e.attrs?.size ?? 0,
        })
      }
      resolve(out)
    })
  })
}

// Mount targets on the remote, read once per scan. A remote without
// /proc/mounts yields [] and sizing falls back to du -x alone.
async function _readMounts(client) {
  try {
    const { stdout } = await execWithTimeout(client, mountsCommand(), 15_000)
    return parseMounts(stdout)
  } catch {
    return []
  }
}

// Every size command on a connection shares one pooled SSH client, and sshd
// refuses channels past MaxSessions (10 by default) — the SFTP channel,
// browsing, overlapping scans and drills all count. One limiter per
// connection keeps sizing under that ceiling however many scans overlap.
const _SIZE_SLOTS = 4
const _sizeLimiters = new Map()

function _sizeLimiter(connId) {
  if (!_sizeLimiters.has(connId)) _sizeLimiters.set(connId, createLimiter(_SIZE_SLOTS))
  return _sizeLimiters.get(connId)
}

// Recursive size (KB) of a single path using the detected tool, or null when
// sizing failed. If a fast tool's output does not parse, fall back to du so
// results stay correct.
async function _sizeOne(client, tool, path) {
  try {
    const { stdout } = await execWithTimeout(client, sizeCommand(tool, path), 300_000)
    let kb = parseSizeKb(tool, stdout)
    if (kb == null && tool !== 'du') {
      const du = await execWithTimeout(client, sizeCommand('du', path), 300_000)
      kb = parseSizeKb('du', du.stdout)
    }
    return kb ?? 0
  } catch (err) {
    log('warn', `[size-scan] size failed: ${path} — ${err?.message ?? err}`)
    return null
  }
}

/**
 * Scan ONE directory level and stream results: list children immediately
 * (files sized from the listing, directories pending at 0), then size each
 * subdirectory with the detected tool through the connection's limiter,
 * emitting each as it resolves. A subdirectory that is another filesystem's
 * mount point is reported with status 'mount' and not walked; one whose
 * sizing fails is reported with status 'failed'. The renderer upserts by
 * path so sizes fill in live. Returns the child count for this level.
 */
async function _scanSizeLevel({ client, sftp, connectionId, dirPath, tool, mounts, isCancelled, isActive, onProgress }) {
  const children = await _readChildren(sftp, dirPath)
  if (isCancelled?.()) return 0

  const isForeignMount = (child) => child.type === 'dir' && isMountPoint(child.path, mounts)

  if (isActive?.() !== false) {
    sendToRenderer('size:level', {
      connectionId,
      parentPath: dirPath,
      entries: children.map((c) => levelEntry(c, mounts)),
    })
  }
  onProgress?.(dirPath, children.length)

  const limiter = _sizeLimiter(connectionId)
  const dirs = children.filter((c) => c.type === 'dir' && !isForeignMount(c))
  await Promise.all(dirs.map((dir) => limiter.run(async () => {
    if (isCancelled?.()) return
    _poolTouch(connectionId)
    const sizeKb = await _sizeOne(client, toolForPath(tool, dir.path, mounts), dir.path)
    if (isCancelled?.()) return
    if (isActive?.() !== false) {
      sendToRenderer('size:level', {
        connectionId,
        parentPath: dirPath,
        entries: [sizeKb == null
          ? { name: dir.name, path: dir.path, type: 'dir', sizeKb: 0, status: 'failed' }
          : { name: dir.name, path: dir.path, type: 'dir', sizeKb }],
      })
    }
    onProgress?.(dir.path, children.length)
  })))

  return children.length
}

// ---------------------------------------------------------------------------
// IPC input validation helpers
// ---------------------------------------------------------------------------

/**
 * Validates a cfg object received from the renderer before passing it to
 * any SSH/SFTP operation. Throws a TypeError with a descriptive message if
 * any required field is missing or malformed.
 *
 * @param {unknown} cfg
 * @throws {TypeError}
 */
function validateCfg(cfg) {
  if (cfg === null || typeof cfg !== 'object' || Array.isArray(cfg)) {
    throw new TypeError('cfg must be a plain object')
  }
  if (typeof cfg.host !== 'string' || cfg.host.trim() === '') {
    throw new TypeError('cfg.host must be a non-empty string')
  }
  const port = Number(cfg.port)
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new TypeError('cfg.port must be an integer between 1 and 65535')
  }
  if (typeof cfg.username !== 'string' || cfg.username.trim() === '') {
    throw new TypeError('cfg.username must be a non-empty string')
  }
}

// ---------------------------------------------------------------------------
// SSH config parser — used by the ssh:scan-configs IPC handler
// ---------------------------------------------------------------------------
function parseSshConfig(content, homeDir) {
  const entries = []
  // currentGroup holds one entry per non-wildcard token on the Host line.
  // Subsequent option lines (Hostname, Port, User, IdentityFile) are applied
  // to every entry in the group so that multi-pattern Host lines like
  //   Host foo bar baz
  // produce three separate entries that all share the same options.
  let currentGroup = []

  for (let line of content.split('\n')) {
    line = line.trim()
    if (!line || line.startsWith('#')) continue

    const spaceIdx = line.search(/\s/)
    if (spaceIdx === -1) continue
    const key = line.slice(0, spaceIdx).toLowerCase()
    const val = line.slice(spaceIdx).trim()

    if (key === 'host') {
      // Flush previous group
      for (const entry of currentGroup) entries.push(entry)
      currentGroup = []

      // Split on whitespace to support multi-value Host lines (e.g. "Host foo bar")
      const tokens = val.split(/\s+/).filter(Boolean)
      for (const token of tokens) {
        // Skip wildcard-only patterns (*, ?)
        if (!token.includes('*') && !token.includes('?')) {
          currentGroup.push({ hostPattern: token, host: token, port: 22, username: '', keyPath: '' })
        }
      }
    } else if (currentGroup.length > 0) {
      for (const current of currentGroup) {
        if (key === 'hostname')      current.host = val
        else if (key === 'port')     current.port = parseInt(val, 10) || 22
        else if (key === 'user')     current.username = val
        else if (key === 'identityfile') {
          // Expand leading ~ to the home directory
          current.keyPath = val.startsWith('~')
            ? join(homeDir, val.slice(1).replace(/^[/\\]/, ''))
            : val
        }
      }
    }
  }
  // Flush final group
  for (const entry of currentGroup) entries.push(entry)

  return entries
    .filter((e) => e.host && !e.host.includes('*'))
    .map((e) => ({
      host:     e.host,
      port:     e.port,
      username: e.username,
      keyPath:  e.keyPath,
      label:    [
        e.hostPattern !== e.host ? `${e.hostPattern} → ` : '',
        e.host,
        e.port !== 22 ? `:${e.port}` : '',
        e.username ? `  (${e.username})` : '',
      ].join(''),
    }))
}

// ---------------------------------------------------------------------------
// BrowserWindow
// ---------------------------------------------------------------------------

// The single URL every BrowserWindow in this app is allowed to load/navigate
// within — the dev server root in `electron-vite dev`, or the packaged
// index.html in the built .exe. Shared by the will-navigate guard on both
// the main window and the What's New window (both load the same renderer
// bundle, optionally with a `#whatsnew` hash).
function appEntryUrl() {
  return app.isPackaged
    ? pathToFileURL(join(__dirname, '../renderer/index.html')).toString()
    : 'http://localhost:5173/'
}

function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1080,
    height: 700,
    minWidth: 860,
    minHeight: 520,
    backgroundColor: '#0F1419',
    icon: join(__dirname, '../../assets/winraid_icon.ico'),
    // show: true so the window appears immediately — no dependency on
    // ready-to-show which can deadlock if the renderer errors before paint.
    show: true,
    // The renderer draws its own title bar (src/components/shell/TitleBar);
    // this hides the OS one while keeping native snap/resize behavior.
    titleBarStyle: 'hidden',
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
      // Enables Chromium's built-in PDF viewer so QuickLook can render PDFs in
      // an <iframe>. Safe alongside sandbox + contextIsolation (NPAPI is long
      // gone; this only turns on the bundled PDFium viewer).
      plugins: true,
    },
  })

  initIpcBridge(mainWindow)
  initLogger(sendToRenderer)
  initActivity(sendToRenderer, { filePath: join(app.getPath('userData'), 'activity.json') })

  // Minimize to tray on close, unless a real quit is in progress (tray
  // flyout's Quit, or any other app.quit() path that sets isQuitting first).
  mainWindow.on('close', (e) => {
    if (isQuitting) return
    e.preventDefault()
    mainWindow.hide()
  })

  // The custom title bar tracks maximize/restore state to swap its button.
  mainWindow.on('maximize',   () => sendToRenderer('window:maximized-changed', true))
  mainWindow.on('unmaximize', () => sendToRenderer('window:maximized-changed', false))

  // Log renderer load failures so they surface in the terminal
  mainWindow.webContents.on('did-fail-load', (_e, code, desc, url) => {
    console.error(`[main] Renderer failed to load: ${desc} (${code}) — ${url}`)
  })

  // Renderer-side failures otherwise leave no trace: nothing writes them to the
  // log file, so a preview that won't load or a worker that won't start can only
  // be diagnosed with DevTools open at the time. Warnings and errors only —
  // info/verbose would drown the log.
  mainWindow.webContents.on('console-message', (_e, details) => {
    const level = details?.level ?? 0   // 0 verbose, 1 info, 2 warning, 3 error
    if (level < 2) return
    const origin = details?.sourceId ? ` (${details.sourceId}:${details.lineNumber ?? 0})` : ''
    log(level >= 3 ? 'error' : 'warn', `[renderer] ${details.message}${origin}`)
  })

  // If the renderer process crashes (e.g. GPU context lost after sleep), reload it.
  mainWindow.webContents.on('render-process-gone', (_e, { reason }) => {
    if (reason !== 'clean-exit') {
      console.warn(`[main] Renderer gone (${reason}) — reloading`)
      mainWindow.webContents.reload()
    }
  })

  // Navigation guards — renderer or NAS-sourced content (a crafted filename
  // rendered into a link, the CSP-whitelisted CDN content) must never be
  // able to spawn new windows or navigate this window away from the app's
  // own page. Legitimate external links are opened via shell.openExternal
  // from the renderer/IPC layer instead of window.open.
  mainWindow.webContents.setWindowOpenHandler(createWindowOpenHandler())
  mainWindow.webContents.on('will-navigate', createWillNavigateHandler(appEntryUrl()))

  // Native right-click context menu for nas-stream:// images.
  // Mirrors Chrome's image right-click behaviour (Copy image, Copy address).
  function popupImageContextMenu(connId, remotePath) {
    if (!connId || !validateRemotePath(remotePath)) return
    const menu = new Menu()
    menu.append(new MenuItem({
      label: 'Copy image',
      click: async () => {
        try {
          const sftp = await _poolGet(connId)
          if (!sftp) return
          _poolTouch(connId)
          const buf = await new Promise((resolve, reject) => {
            const chunks = []
            const stream = sftp.createReadStream(remotePath)
            stream.on('data', (c) => chunks.push(c))
            stream.on('end',  () => resolve(Buffer.concat(chunks)))
            stream.on('error', reject)
          })
          const img = nativeImage.createFromBuffer(buf)
          if (img.isEmpty()) {
            log('warn', `Copy image: nativeImage failed to decode ${remotePath}`)
            return
          }
          clipboard.writeImage(img)
          log('info', `Copied image to clipboard [${connId}]: ${remotePath}`)
        } catch (err) {
          log('error', `Copy image failed [${connId}] ${remotePath}: ${err.message}`)
        }
      },
    }))
    menu.append(new MenuItem({
      label: 'Copy image address',
      click: () => clipboard.writeText(remotePath),
    }))
    menu.popup({ window: mainWindow })
  }

  // Fires automatically for thumbnails — the img src is a real nas-stream:// URL.
  mainWindow.webContents.on('context-menu', (_e, params) => {
    if (params.mediaType !== 'image') return
    const srcURL = params.srcURL || ''
    if (!srcURL.startsWith('nas-stream://')) return
    const url = new URL(srcURL)
    popupImageContextMenu(url.hostname, decodeURIComponent(url.pathname))
  })

  // Fallback for cases where the img.src is a blob: URL (e.g. QuickLook's
  // ImagePreview swaps to a blob URL after streaming the response). The
  // renderer calls this directly with the canonical connId + remotePath.
  ipcMain.handle('image:context-menu', (_e, connectionId, remotePath) => {
    popupImageContextMenu(connectionId, remotePath)
    return { ok: true }
  })

  // app.isPackaged is false during `electron-vite dev`, true in built .exe
  if (!app.isPackaged) {
    mainWindow.loadURL('http://localhost:5173/')
    mainWindow.webContents.openDevTools()
  } else {
    mainWindow.loadFile(join(__dirname, '../renderer/index.html'))
  }
}

// ---------------------------------------------------------------------------
// What's New — a standalone window (not a modal) shown after an update.
// Loads the same renderer bundle with a #whatsnew hash so it renders only
// the WhatsNew view. Idempotency (show once per version) is handled by the
// caller; this just opens/closes the window.
// ---------------------------------------------------------------------------
let whatsNewWindow = null

function createWhatsNewWindow() {
  if (whatsNewWindow && !whatsNewWindow.isDestroyed()) {
    whatsNewWindow.focus()
    return
  }
  whatsNewWindow = new BrowserWindow({
    width: 560,
    height: 680,
    resizable: false,
    minimizable: false,
    maximizable: false,
    fullscreenable: false,
    backgroundColor: '#0F1419',
    title: 'What’s New',
    icon: join(__dirname, '../../assets/winraid_icon.ico'),
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
    },
  })
  whatsNewWindow.setMenuBarVisibility(false)
  whatsNewWindow.on('closed', () => { whatsNewWindow = null })

  // Same navigation guards as the main window — see createWindow().
  whatsNewWindow.webContents.setWindowOpenHandler(createWindowOpenHandler())
  whatsNewWindow.webContents.on('will-navigate', createWillNavigateHandler(appEntryUrl()))

  if (!app.isPackaged) {
    whatsNewWindow.loadURL('http://localhost:5173/#whatsnew')
  } else {
    whatsNewWindow.loadFile(join(__dirname, '../renderer/index.html'), { hash: 'whatsnew' })
  }
}

// ---------------------------------------------------------------------------
// Tray flyout — a small frameless window anchored near the tray icon that
// replaces the tray's right-click context menu. Created once and reused:
// shown near the icon and hidden (not destroyed) on blur, so a reopen after
// the first one sends 'tray:opened' to let the renderer refresh its state
// (config/watcher/queue may have changed while it was hidden).
// ---------------------------------------------------------------------------
function createTrayFlyoutWindow() {
  if (trayFlyoutWindow && !trayFlyoutWindow.isDestroyed()) return trayFlyoutWindow

  trayFlyoutWindow = new BrowserWindow({
    width: 330,
    height: 300,
    show: false,
    frame: false,
    resizable: false,
    minimizable: false,
    maximizable: false,
    fullscreenable: false,
    skipTaskbar: true,
    alwaysOnTop: true,
    transparent: true,
    backgroundColor: '#00000000',
    icon: join(__dirname, '../../assets/winraid_icon.ico'),
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
    },
  })
  trayFlyoutPainted = false
  trayFlyoutWindow.once('ready-to-show', () => { trayFlyoutPainted = true })
  trayFlyoutWindow.setMenuBarVisibility(false)
  trayFlyoutWindow.on('closed', () => { trayFlyoutWindow = null; trayFlyoutPainted = false })
  // Acts like a menu: dismiss as soon as it loses focus.
  trayFlyoutWindow.on('blur', () => {
    if (trayFlyoutWindow && !trayFlyoutWindow.isDestroyed()) trayFlyoutWindow.hide()
  })

  // Same navigation guards as the main window — see createWindow().
  trayFlyoutWindow.webContents.setWindowOpenHandler(createWindowOpenHandler())
  trayFlyoutWindow.webContents.on('will-navigate', createWillNavigateHandler(appEntryUrl()))

  if (!app.isPackaged) {
    trayFlyoutWindow.loadURL('http://localhost:5173/#tray')
  } else {
    trayFlyoutWindow.loadFile(join(__dirname, '../renderer/index.html'), { hash: 'tray' })
  }
  return trayFlyoutWindow
}

// Anchors the flyout just above the tray icon, nudging it below when the
// icon sits at the top of the screen, and clamps it inside the work area of
// the display the icon is on so it never lands off-screen near an edge.
function positionTrayFlyout(win) {
  if (!tray) return
  const trayBounds   = tray.getBounds()
  const windowBounds = win.getBounds()
  const workArea     = screen.getDisplayNearestPoint({ x: trayBounds.x, y: trayBounds.y }).workArea

  let x = Math.round(trayBounds.x + trayBounds.width / 2 - windowBounds.width / 2)
  let y = Math.round(trayBounds.y - windowBounds.height)
  if (y < workArea.y) y = trayBounds.y + trayBounds.height

  x = Math.min(Math.max(x, workArea.x), workArea.x + workArea.width - windowBounds.width)
  y = Math.min(Math.max(y, workArea.y), workArea.y + workArea.height - windowBounds.height)

  win.setBounds({ x, y, width: windowBounds.width, height: windowBounds.height })
}

function showTrayFlyout() {
  const isReopen = !!(trayFlyoutWindow && !trayFlyoutWindow.isDestroyed())
  const win = createTrayFlyoutWindow()

  const reveal = () => {
    positionTrayFlyout(win)
    win.show()
    win.focus()
    if (isReopen) win.webContents.send('tray:opened')
  }

  // First open: the renderer hasn't painted yet, so wait for ready-to-show
  // rather than revealing an empty frame. A reopen has already painted, so
  // it can be positioned and shown right away.
  if (trayFlyoutPainted) {
    reveal()
  } else {
    win.once('ready-to-show', reveal)
  }
}

// ---------------------------------------------------------------------------
// System tray — optional; skipped gracefully if no icon asset is found
// ---------------------------------------------------------------------------
function createTray() {
  const assetsDir = join(__dirname, '../../assets')

  // Build a multi-resolution nativeImage from the tray-specific assets.
  // 16px @ 1x for standard DPI, 32px @ 2x for HiDPI / 200% scaling.
  let icon = nativeImage.createEmpty()
  for (const { file, scale } of [
    { file: 'winraid_icon_16x16.png', scale: 1.0 },
    { file: 'winraid_icon_32x32.png', scale: 2.0 },
  ]) {
    const img = nativeImage.createFromPath(join(assetsDir, file))
    if (!img.isEmpty()) icon.addRepresentation({ scaleFactor: scale, dataURL: img.toDataURL() })
  }

  // Fall back to the full ICO if the sized PNGs are missing
  if (icon.isEmpty()) {
    const img = nativeImage.createFromPath(join(assetsDir, 'winraid_icon.ico'))
    if (!img.isEmpty()) icon = img
  }

  if (icon.isEmpty()) {
    console.warn('[main] No tray icon found in assets/ — tray disabled.')
    return
  }

  tray = new Tray(icon)
  tray.setToolTip('WinRaid')
  wireTrayEvents(tray, {
    showFlyout: () => { showTrayFlyout() },
    showMain:   () => { mainWindow.show(); mainWindow.focus() },
  })
}

// ---------------------------------------------------------------------------
// Remote browser helpers
// ---------------------------------------------------------------------------

// Recursively walk a local directory and collect file paths (async to avoid
// blocking the main-process event loop on large directory trees).
async function walkLocal(dir, results = []) {
  for (const name of await readdirAsync(dir)) {
    const full = join(dir, name)
    if ((await statAsync(full)).isDirectory()) {
      await walkLocal(full, results)
    } else {
      results.push(full)
    }
  }
  return results
}

// ---------------------------------------------------------------------------
// Backup helpers — NAS → local recursive download
// ---------------------------------------------------------------------------

// backupWalkRemote is imported from ./sftp-helpers.js.

// Recursively sum the size of all files under a local directory.
async function calcDirSize(dirPath) {
  let total = 0
  try {
    for (const entry of await readdirAsync(dirPath, { withFileTypes: true })) {
      const full = join(dirPath, entry.name)
      if (entry.isDirectory()) {
        total += await calcDirSize(full)
      } else {
        try { total += (await statAsync(full)).size } catch { /* skip inaccessible */ }
      }
    }
  } catch { /* dir may not exist yet */ }
  return total
}

// Download a single file from the NAS to a local path, creating parent dirs.
async function backupDownloadFile(sftp, remotePath, localPath) {
  await mkdirAsync(dirname(localPath), { recursive: true })
  return new Promise((resolve, reject) => {
    sftp.fastGet(remotePath, localPath, { concurrency: 4, chunkSize: 256 * 1024 },
      (err) => err ? reject(err) : resolve()
    )
  })
}

// ---------------------------------------------------------------------------
// IPC handlers
// ---------------------------------------------------------------------------
function registerIPC() {
  ipcMain.handle('app:version', () => app.getVersion())

  // -- Window controls (custom frameless title bar) --------------------------
  ipcMain.handle('window:minimize', () => {
    mainWindow.minimize()
  })

  ipcMain.handle('window:toggle-maximize', () => {
    if (mainWindow.isMaximized()) mainWindow.unmaximize()
    else mainWindow.maximize()
  })

  ipcMain.handle('window:close', () => {
    // Goes through the same 'close' handler as the OS close button, which
    // hides to tray instead of quitting.
    mainWindow.close()
  })

  ipcMain.handle('window:is-maximized', () => mainWindow.isMaximized())

  ipcMain.handle('dialog:selectFolder', async () => {
    const result = await dialog.showOpenDialog(mainWindow, {
      properties: ['openDirectory'],
    })
    return result.canceled ? null : result.filePaths[0]
  })

  ipcMain.handle('dialog:select-download-path', async (_e, defaultName, isDir) => {
    if (isDir) {
      const result = await dialog.showOpenDialog(mainWindow, {
        title: 'Choose download destination',
        properties: ['openDirectory', 'createDirectory'],
      })
      return result.canceled ? null : result.filePaths[0]
    } else {
      const result = await dialog.showSaveDialog(mainWindow, {
        defaultPath: defaultName,
      })
      return result.canceled ? null : result.filePath
    }
  })

  ipcMain.handle('config:get', async (_e, key) => {
    const { getConfig } = await import('./config.js')
    return key != null ? getConfig(key) : getConfig()
  })

  ipcMain.handle('whatsnew:open', () => {
    createWhatsNewWindow()
    return { ok: true }
  })

  ipcMain.handle('whatsnew:close', () => {
    if (whatsNewWindow && !whatsNewWindow.isDestroyed()) whatsNewWindow.close()
    return { ok: true }
  })

  ipcMain.handle('config:set', async (_e, key, value) => {
    const topKey = String(key).split('.')[0]
    if (!CONFIG_SET_ALLOWLIST.includes(topKey)) {
      // Logged rather than dropped in silence: the return value has no
      // caller, so a setting whose key was never allowlisted looks like it
      // saved and is simply gone on restart.
      log('warn', `Refused config write to "${key}" — not in the allowlist`)
      return { error: 'forbidden key' }
    }
    const { setConfig, getConfig } = await import('./config.js')
    if (topKey === 'connections') {
      // A cut/copy pointer only means anything while the connection it
      // targets still resolves to the same host/user/root — an edit or a
      // deletion here can invalidate it.
      if (shouldClearClipboardForConnectionsChange(clipboardStore.get(), getConfig().connections, value)) {
        clipboardStore.clear()
      }
    }
    return setConfig(key, value)
  })

  // -- System accent color (Settings > Appearance "System accent") ---------
  // systemPreferences.getAccentColor() returns RRGGBBAA on Windows; the
  // renderer only ever deals in opaque #RRGGBB, so the alpha channel is
  // dropped here at the source.
  function normalizeSystemAccent(color) {
    if (typeof color !== 'string' || color.length < 6) return null
    return `#${color.slice(0, 6).toUpperCase()}`
  }

  ipcMain.handle('system:accent-color', () => {
    if (process.platform !== 'win32') return null
    try {
      return normalizeSystemAccent(systemPreferences.getAccentColor())
    } catch {
      return null
    }
  })

  systemPreferences.on('accent-color-changed', (_event, color) => {
    sendToRenderer('system:accent-color-changed', normalizeSystemAccent(color))
  })

  ipcMain.handle('watcher:start', async (_e, connectionId) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false, error: 'Invalid connectionId' }
    }
    const { getConfig } = await import('./config.js')
    const cfg  = getConfig()
    const conn = (cfg.connections ?? []).find((c) => c.id === connectionId)
    if (!conn) return { ok: false, error: 'connection not found' }
    const folder = conn.localFolder
    if (!folder || typeof folder !== 'string') return { ok: false, error: 'no local folder configured' }
    try {
      if (!existsSync(folder) || !statSync(folder).isDirectory()) {
        return { ok: false, error: 'local folder does not exist or is not a directory' }
      }
    } catch {
      return { ok: false, error: 'cannot access local folder' }
    }
    const w = watcher
    w.startWatcher(
      connectionId,
      folder,
      makeFileDetectedCallback(connectionId),
      () => sendToRenderer('watcher:status', w.listWatcherStates()),
    )
    const { setConfig } = await import('./config.js')
    setConfig('stoppedWatchers', withWatchIntent(cfg.stoppedWatchers, connectionId, true))
    sendToRenderer('watcher:status', w.listWatcherStates())
    // Kick the worker for any PENDING jobs that were skipped by hasActiveJob
    const q = queue
    if (q.listJobs().some((j) => j.status === 'PENDING')) {
      const { ensureWorkerRunning } = await import('./worker.js')
      ensureWorkerRunning()
    }
    return { ok: true }
  })

  ipcMain.handle('watcher:stop', async (_e, connectionId) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false, error: 'Invalid connectionId' }
    }
    const w = watcher
    w.stopWatcher(connectionId)
    const { getConfig, setConfig } = await import('./config.js')
    setConfig('stoppedWatchers', withWatchIntent(getConfig('stoppedWatchers'), connectionId, false))
    sendToRenderer('watcher:status', w.listWatcherStates())
    return { ok: true }
  })

  ipcMain.handle('watcher:list', async () => {
    const w = watcher
    return w.listWatcherStates()
  })

  // Soft pause -- leaves the interval running but stops dequeuing.
  // Called alongside watcher:pause-all (which does a hard stop via stopWorker)
  // so that the queue resumes correctly when watcher:resume-all restarts the interval.
  ipcMain.handle('queue:pause', async () => {
    const { pauseWorker } = await import('./worker.js')
    pauseWorker()
  })

  ipcMain.handle('queue:resume', async () => {
    const { resumeWorker } = await import('./worker.js')
    resumeWorker()
  })

  ipcMain.handle('watcher:pause-all', async () => {
    const w = watcher
    w.stopAllWatchers()
    const { stopWorker } = await import('./worker.js')
    stopWorker()
    sendToRenderer('watcher:status', w.listWatcherStates())
    return { ok: true }
  })

  // Starts every connection that can be watched, rather than only the ones
  // running when pause-all was last pressed — a connection stopped at that
  // moment was never in that set, so nothing could bring it back. Connections
  // that cannot be watched come back with a reason so the caller can say so.
  ipcMain.handle('watcher:resume-all', async () => {
    const { getConfig } = await import('./config.js')
    const cfg = getConfig()
    const w = watcher
    const { startable, blocked } = watchableConnections(
      cfg.connections,
      (folder) => existsSync(folder) && statSync(folder).isDirectory(),
    )
    for (const conn of startable) {
      w.startWatcher(
        conn.id,
        conn.localFolder,
        makeFileDetectedCallback(conn.id),
        () => sendToRenderer('watcher:status', w.listWatcherStates()),
      )
    }
    for (const entry of blocked) log('warn', describeBlockedWatcher(entry))
    const started = new Set(startable.map((conn) => conn.id))
    const { setConfig } = await import('./config.js')
    setConfig('stoppedWatchers', (cfg.stoppedWatchers ?? []).filter((id) => !started.has(id)))
    const { ensureWorkerRunning } = await import('./worker.js')
    ensureWorkerRunning()
    sendToRenderer('watcher:status', w.listWatcherStates())
    return { ok: true, started: startable.map((c) => c.id), blocked }
  })

  // -- Tray flyout -----------------------------------------------------------
  ipcMain.handle('tray:open-flyout', () => {
    showTrayFlyout()
    return { ok: true }
  })

  ipcMain.handle('tray:show-main', () => {
    mainWindow.show()
    mainWindow.focus()
    if (trayFlyoutWindow && !trayFlyoutWindow.isDestroyed()) trayFlyoutWindow.hide()
    return { ok: true }
  })

  // The flyout's per-connection "Browse" shortcut — raises the main window
  // and tells its renderer which connection to open, rather than routing
  // the browse tab through the flyout's own (much smaller) window.
  ipcMain.handle('tray:open-connection', (_e, connectionId) => {
    mainWindow.show()
    mainWindow.focus()
    if (trayFlyoutWindow && !trayFlyoutWindow.isDestroyed()) trayFlyoutWindow.hide()
    sendToMainWindow('tray:open-connection', connectionId)
    return { ok: true }
  })

  ipcMain.handle('tray:quit', () => {
    isQuitting = true
    app.quit()
    return { ok: true }
  })

  ipcMain.handle('queue:list', async () => {
    const q = queue
    return q.listJobs()
  })

  ipcMain.handle('queue:stats', async () => {
    const q = queue
    return { lifetimeCompleted: q.getLifetimeCompleted() }
  })

  ipcMain.handle('queue:reduce-completed', async (_e, n) => {
    const q = queue
    const lifetimeCompleted = q.reduceLifetimeCompleted(Number(n) || 0)
    sendToRenderer('queue:updated', { type: 'stats' })
    return { lifetimeCompleted }
  })

  ipcMain.handle('queue:retry', async (_e, jobId) => {
    const q = queue
    q.retryJob(jobId)
    sendToRenderer('queue:updated', { type: 'retry', jobId })
  })

  ipcMain.handle('queue:remove', async (_e, jobId) => {
    const q = queue
    q.removeJob(jobId)
    sendToRenderer('queue:updated', { type: 'removed', jobId })
  })

  ipcMain.handle('queue:clear-done', async () => {
    const q = queue
    q.clearDone()
    sendToRenderer('queue:updated', { type: 'cleared' })
  })

  ipcMain.handle('queue:clear-stale', async () => {
    const q = queue
    const removedIds = q.clearStale()
    for (const jobId of removedIds) {
      sendToRenderer('queue:updated', { type: 'removed', jobId })
    }
    return { removed: removedIds.length }
  })

  ipcMain.handle('queue:cancel', async (_e, jobId) => {
    const q = queue
    const jobs = q.listJobs()
    const job = jobs.find((j) => j.id === jobId)
    if (!job) return { ok: false, error: 'job not found' }

    if (job.status === q.STATUS.PENDING) {
      // Remove the job from the queue entirely.
      q.updateJob(jobId, { status: q.STATUS.ERROR, errorMsg: 'Cancelled' })
      q.removeJob(jobId)
      sendToRenderer('queue:updated', { type: 'removed', jobId })
    } else if (job.status === q.STATUS.TRANSFERRING) {
      // No active transfer abort mechanism — mark ERROR as best-effort cancel.
      q.updateJob(jobId, { status: q.STATUS.ERROR, errorMsg: 'Cancelled' })
      sendToRenderer('queue:updated', {
        type: 'updated',
        job: { ...job, status: q.STATUS.ERROR, errorMsg: 'Cancelled' },
      })
    }
    return { ok: true }
  })

  ipcMain.handle('queue:enqueue-batch', async (_e, connectionId, localFolder, relPaths) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false, error: 'Invalid connectionId' }
    }
    const { getConfig } = await import('./config.js')
    const cfg  = getConfig()
    const conn = (cfg.connections ?? []).find((c) => c.id === connectionId)
    if (!conn) return { ok: false, error: 'connection not found' }
    if (!Array.isArray(relPaths)) return { ok: false, error: 'invalid relPaths' }
    const q = queue
    for (const rel of relPaths) {
      if (typeof rel !== 'string' || rel.includes('..')) continue
      const filePath = join(localFolder, ...rel.split('/'))
      if (!isWithinBase(conn.localFolder, filePath)) continue
      if (isExtensionBlocked(filePath, conn)) continue
      const relPath  = conn.folderMode === 'flat' ? basename(filePath) : rel
      let fileSize = null
      try { fileSize = statSync(filePath).size } catch { /* file may have been removed */ }
      const jobId    = q.enqueue(filePath, { relPath, operation: conn.operation, connectionId, size: fileSize })
      sendToRenderer('queue:updated', { type: 'added', jobId })
    }
    try {
      const { ensureWorkerRunning } = await import('./worker.js')
      ensureWorkerRunning()
    } catch { /* worker may already be running */ }
    return { ok: true, count: relPaths.length }
  })

  ipcMain.handle('queue:drop-upload', async (_e, connectionId, remoteDest, localPaths) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false, error: 'Invalid connectionId' }
    }
    if (!validateRemotePath(remoteDest)) {
      return { ok: false, error: 'Invalid remoteDest' }
    }
    if (!Array.isArray(localPaths) || localPaths.length === 0) {
      return { ok: false, error: 'Invalid localPaths' }
    }

    const { getConfig } = await import('./config.js')
    const cfg  = getConfig()
    const conn = (cfg.connections ?? []).find((c) => c.id === connectionId)
    if (!conn) return { ok: false, error: 'Connection not found' }

    async function collectFiles(dirPath, relPrefix) {
      const results = []
      const dirEntries = await readdirAsync(dirPath, { withFileTypes: true })
      for (const entry of dirEntries) {
        const fullPath = join(dirPath, entry.name)
        const relPath  = relPrefix ? `${relPrefix}/${entry.name}` : entry.name
        if (entry.isDirectory()) {
          results.push(...await collectFiles(fullPath, relPath))
        } else if (entry.isFile()) {
          results.push({ fullPath, relPath })
        }
      }
      return results
    }

    const q = queue
    let count = 0

    for (const localPath of localPaths) {
      if (typeof localPath !== 'string') continue
      let s
      try { s = await statAsync(localPath) } catch { continue }

      if (s.isFile()) {
        if (isExtensionBlocked(localPath, conn)) continue
        const jobId = q.enqueue(localPath, {
          relPath:      basename(localPath),
          remoteDest,
          operation:    conn.operation,
          connectionId,
          size:         s.size,
        })
        sendToRenderer('queue:updated', { type: 'added', jobId })
        count++
      } else if (s.isDirectory()) {
        const dirName = basename(localPath)
        const files   = await collectFiles(localPath, dirName)
        for (const { fullPath, relPath } of files) {
          if (isExtensionBlocked(fullPath, conn)) continue
          let fileSize = null
          try { fileSize = (await statAsync(fullPath)).size } catch { /* file removed */ }
          const jobId = q.enqueue(fullPath, {
            relPath,
            remoteDest,
            operation:    conn.operation,
            connectionId,
            size:         fileSize,
          })
          sendToRenderer('queue:updated', { type: 'added', jobId })
          count++
        }
      }
    }

    try {
      const { ensureWorkerRunning, isWorkerRunning } = await import('./worker.js')
      const wasRunning = isWorkerRunning()
      ensureWorkerRunning()
      log('info', `drop-upload: ${count} job(s) queued — worker was ${wasRunning ? 'already running' : 'started now'}`)
    } catch (err) {
      log('warn', `drop-upload: worker start failed: ${err.message}`)
    }

    return { ok: true, count }
  })

  // -- Activity feed ---------------------------------------------------------
  ipcMain.handle('activity:tail', (_e, n = 50) => tailActivity(Number(n) || 50))

  ipcMain.handle('activity:clear', () => {
    clearActivity()
    return { ok: true }
  })

  ipcMain.handle('activity:reveal', (_e, localPath) => {
    if (typeof localPath !== 'string' || !localPath.trim()) return { ok: false }
    shell.showItemInFolder(localPath)
    return { ok: true }
  })

  // -- Logs ------------------------------------------------------------------
  ipcMain.handle('log:get-path', () => getLogPath())

  ipcMain.handle('log:tail', (_e, n = 300) => {
    const p = getLogPath()
    if (!p) return []
    try {
      const lines = readFileSync(p, 'utf8').split('\n').filter(Boolean)
      return lines.slice(-n).map((line, i) => {
        const m = line.match(/^\[(\d{2}:\d{2}:\d{2})] \[(\w+)\s*] (.+)$/)
        if (!m) return { level: 'info', message: line, ts: 0, key: `tail-${i}` }
        const [, time, level, message] = m
        const ts = new Date(`${new Date().toDateString()} ${time}`).getTime()
        return { level: level.toLowerCase(), message, ts, key: `tail-${i}-${ts}` }
      })
    } catch {
      return []
    }
  })

  // -- Local filesystem -------------------------------------------------------
  ipcMain.handle('local:clear-folder', (_e, folderPath) => {
    try {
      const homeDir     = app.getPath('home')
      const resolved    = resolve(folderPath)
      const homePrefix  = homeDir.endsWith(sep) ? homeDir : homeDir + sep
      if (resolved === homeDir || !resolved.startsWith(homePrefix)) {
        return { ok: false, error: 'Path is outside the user home directory.' }
      }
      rmSync(resolved, { recursive: true, force: true })
      mkdirSync(resolved, { recursive: true })
      return { ok: true }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // Whether a local path currently exists — used to gate the browse view's
  // "Reveal in Explorer" action so it only shows when a mirrored copy is present.
  ipcMain.handle('local:exists', (_e, p) => {
    if (typeof p !== 'string' || !p.trim()) return false
    try { return existsSync(resolve(p)) } catch { return false }
  })

  // Stat a local path for the Properties dialog's mirror-status comparison —
  // whether a mirrored copy exists, and its size/mtime against the remote
  // entry's. Absent path is reported as { ok: true, exists: false }, not an
  // error: "no local copy yet" is an expected, not exceptional, outcome.
  ipcMain.handle('local:stat', (_e, p) => {
    if (typeof p !== 'string' || !p.trim()) return { ok: false, exists: false, error: 'Invalid path' }
    try {
      const resolved = resolve(p)
      if (!existsSync(resolved)) return { ok: true, exists: false }
      const st = statSync(resolved)
      return { ok: true, exists: true, size: st.size, mtime: st.mtimeMs, isDirectory: st.isDirectory() }
    } catch (err) {
      return { ok: false, exists: false, error: err.message }
    }
  })

  // Reveal a local folder/file in the OS file manager (no-op if it's gone).
  ipcMain.handle('local:reveal', (_e, p) => {
    if (typeof p !== 'string' || !p.trim()) return { ok: false }
    const resolved = resolve(p)
    if (!existsSync(resolved)) return { ok: false, error: 'Local path no longer exists.' }
    shell.showItemInFolder(resolved)
    return { ok: true }
  })

  ipcMain.handle('log:reveal', () => {
    const p = getLogPath()
    if (p) shell.showItemInFolder(p)
  })

  ipcMain.handle('log:clear', () => {
    clearLog()
  })

  ipcMain.handle('log:write', (_e, entry) => {
    const formatted = formatRendererLog(entry)
    if (formatted) log(formatted.level, formatted.message)
  })

  // -- Thumbnail cache --------------------------------------------------------
  ipcMain.handle('cache:thumb-size', async () => {
    const thumbsDir = join(app.getPath('userData'), 'thumbs')

    async function sumDir(dir) {
      let total = 0
      let entries
      try {
        entries = await readdirAsync(dir, { withFileTypes: true })
      } catch {
        return 0
      }
      for (const entry of entries) {
        const full = join(dir, entry.name)
        if (entry.isDirectory()) {
          total += await sumDir(full)
        } else {
          try {
            const st = await statAsync(full)
            total += st.size
          } catch {
            // inaccessible — skip
          }
        }
      }
      return total
    }

    const bytes = await sumDir(thumbsDir)
    return { bytes }
  })

  ipcMain.handle('cache:clear-thumbs', async () => {
    const thumbsDir = join(app.getPath('userData'), 'thumbs')
    try {
      await rmAsync(thumbsDir, { recursive: true, force: true })
      return { ok: true }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Fetch a remote URL (http/https) and return its bytes + content-type ----
  // Used by the paste-from-URL flow so the renderer can preview and save
  // arbitrary remote content (images, videos, generic files) without dealing
  // with CORS in the renderer.
  ipcMain.handle('url:fetch', async (_e, url) => {
    if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) {
      return { ok: false, error: 'Only http(s) URLs are supported' }
    }
    try {
      const res = await fetch(url, { redirect: 'follow' })
      if (!res.ok) return { ok: false, error: `HTTP ${res.status} ${res.statusText}` }

      const ab = await res.arrayBuffer()
      if (ab.byteLength > 100 * 1024 * 1024) return { ok: false, error: 'Payload too large (max 100 MB)' }

      const rawMime = res.headers.get('content-type') ?? 'application/octet-stream'
      const mime    = rawMime.split(';')[0].trim()

      let filename = ''
      const cd = res.headers.get('content-disposition')
      if (cd) {
        const m = cd.match(/filename\*?=(?:UTF-8'')?"?([^";]+)"?/i)
        if (m) { try { filename = decodeURIComponent(m[1]) } catch { filename = m[1] } }
      }
      if (!filename) {
        try {
          const u = new URL(url)
          filename = decodeURIComponent(u.pathname.split('/').filter(Boolean).pop() ?? '')
        } catch { /* not a valid URL — leave filename empty */ }
      }

      return { ok: true, mime, filename, bytes: ab }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Invalidate the on-disk full + thumb cache for a single remote path -----
  // Used after a remote-mutating operation (e.g. crop save) so the next
  // request streams fresh bytes from SFTP rather than serving the stale copy.
  ipcMain.handle('cache:invalidate-file', async (_e, connectionId, remotePath) => {
    if (typeof connectionId !== 'string' || !connectionId) return { ok: false, error: 'Invalid connection' }
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    await unlinkAsync(fullCachePath(connectionId, remotePath)).catch(() => {})
    await unlinkAsync(thumbCachePath(connectionId, remotePath)).catch(() => {})
    removeVideoFrame({ baseDir: thumbsBaseDir(), connId: connectionId, remotePath })
    return { ok: true }
  })

  // -- Video frame cache: one captured still per remote video ------------------
  // A hit means the renderer shows a still image and never starts a decoder.
  ipcMain.handle('cache:video-frame-get', async (_e, connectionId, remotePath, modified) => {
    if (typeof connectionId !== 'string' || !connectionId || !validateRemotePath(remotePath)) return { hit: false }
    return loadVideoFrame({ baseDir: thumbsBaseDir(), connId: connectionId, remotePath, modified })
  })

  ipcMain.handle('cache:video-frame-save', async (_e, connectionId, remotePath, modified, bytes, meta) => {
    if (typeof connectionId !== 'string' || !connectionId) return { ok: false, error: 'Invalid connection' }
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      return saveVideoFrame({ baseDir: thumbsBaseDir(), connId: connectionId, remotePath, modified, bytes, meta })
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- SSH: test connection ---------------------------------------------------
  ipcMain.handle('ssh:test', async (_e, cfg) => {
    try {
      validateCfg(cfg)
      const { createSshConnection } = await import('./ssh-connection.js')
      const conn = await createSshConnection(cfg, { readyTimeout: 10_000 })
      conn.end()
      return { ok: true }
    } catch (err) {
      // Covers validation, the tagged "Cannot read key file: ..." message, and
      // ssh2 connect errors — all surfaced verbatim as before. `code` lets the
      // renderer tell a changed host key from an ordinary failure and offer the
      // one action that resolves it, without matching on the message text.
      return { ok: false, error: err.message, code: err.code }
    }
  })

  // -- SSH: drop a pinned host key so the next connect trusts what it finds ---
  // Deliberate and per host: a changed key is either the admin's own doing or
  // an attack, and only the user can tell which.
  ipcMain.handle('ssh:forget-host-key', async (_e, host, port) => {
    if (typeof host !== 'string' || !host.trim()) return { ok: false, error: 'Invalid host' }
    const { forgetHostKey } = await import('./known-hosts.js')
    forgetHostKey(host, Number(port) || 22)
    log('warn', `Pinned SSH host key forgotten for ${host}:${Number(port) || 22} — the next connect will trust the key it is offered`)
    return { ok: true }
  })

  // -- SSH: scan ~/.ssh/config + WSL ------------------------------------------
  ipcMain.handle('ssh:scan-configs', async () => {
    const home = homedir()
    const candidates = [join(home, '.ssh', 'config')]

    // Add WSL distro paths if accessible
    try {
      const username = userInfo().username
      for (const distro of ['Ubuntu', 'Ubuntu-22.04', 'Ubuntu-24.04', 'Debian']) {
        candidates.push(`\\\\wsl.localhost\\${distro}\\home\\${username}\\.ssh\\config`)
      }
    } catch { /* userInfo() unavailable on some systems */ }

    const results = []
    const seen = new Set()

    for (const cfgPath of candidates) {
      if (!existsSync(cfgPath)) continue
      try {
        const content = readFileSync(cfgPath, 'utf8')
        for (const e of parseSshConfig(content, home)) {
          const key = `${e.host}:${e.port}:${e.username}`
          if (!seen.has(key)) {
            seen.add(key)
            results.push(e)
          }
        }
      } catch { /* malformed SSH config file — skip */ }
    }

    return results
  })

  // -- Remote browser: list directory ----------------------------------------
  ipcMain.handle('remote:list', async (_e, connectionId, remotePath) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const poolEntry = _sftpPool.get(connectionId)
      const client = poolEntry?.client

      const sortEntries = (entries) => entries
        .filter((e) => !e.name.startsWith('.'))
        .sort((a, b) => {
          if (a.type !== b.type) return a.type === 'dir' ? -1 : 1
          return a.name.localeCompare(b.name)
        })

      // Try a single `find -printf` — one process for the whole directory,
      // regardless of size. Falls through to sftp.readdir if find/-printf is
      // unavailable (busybox / restricted shells → non-zero exit).
      // [perf] timing logs are temporary diagnostics for the large-folder probe.
      if (client) {
        const t0 = Date.now()
        try {
          const { code, stdout } = await execWithTimeout(client, listCommand(remotePath), 60_000)
          // The exec channel itself opened and ran — this connection can run
          // server-side commands (cp included), whatever this particular
          // command's exit code was. Cached on the pool entry so the
          // clipboard's Copy button can reflect it without a fresh probe.
          poolEntry.execCapable = true
          if (code === 0 && stdout.trim()) {
            const entries = sortEntries(parseListOutput(stdout))
            log('info', `[perf] list via find: ${entries.length} entries in ${Date.now() - t0}ms — ${remotePath}`)
            return { ok: true, entries }
          }
          log('warn', `[perf] list find unusable (exit ${code}) after ${Date.now() - t0}ms, falling back to readdir — ${remotePath}`)
        } catch (e) {
          // The exec channel itself was refused (a restricted / internal-sftp
          // shell) rather than a command failing inside it — this connection
          // cannot run cp either.
          poolEntry.execCapable = false
          log('warn', `[perf] list find errored after ${Date.now() - t0}ms (${e.message}), falling back to readdir — ${remotePath}`)
        }
      }

      // Fallback: sftp.readdir (compatible with restricted shells / busybox)
      const tReaddir = Date.now()
      return new Promise((resolve) => {
        sftp.readdir(remotePath, (err, list) => {
          if (err) return resolve({ ok: false, error: err.message })
          const entries = sortEntries(readdirEntries(list))
          log('info', `[perf] list via readdir: ${entries.length} entries in ${Date.now() - tReaddir}ms — ${remotePath}`)
          resolve({ ok: true, entries })
        })
      })
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('remote:tree', async (_e, connectionId, rootPath) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
    if (!validateRemotePath(rootPath)) return { ok: false, error: 'Invalid remote path' }
    try {
      await _poolGet(connectionId)
      const poolEntry = _sftpPool.get(connectionId)
      if (!poolEntry) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const { client } = poolEntry

      const rootNorm = rootPath.replace(/\/+$/, '') || '/'

      // Throws on characters that cannot be safely put in a command line;
      // validateRemotePath deliberately stays permissive for navigation.
      let pipeline
      try {
        pipeline = buildRemoteTreeCommand(rootPath)
      } catch {
        return { ok: false, error: 'Invalid remote path' }
      }

      let stdout, code
      try {
        ;({ code, stdout } = await execWithTimeout(client, pipeline, 60_000))
        // Same exec-capability signal remote:list caches — the channel ran.
        poolEntry.execCapable = true
      } catch (err) {
        poolEntry.execCapable = false
        return { ok: false, error: err.message }
      }

      // Treat non-zero exit as partial success (Synology @eaDir / permission denied)
      const dirMap = {}
      for (const line of stdout.split('\n')) {
        if (!line) continue
        const t1 = line.indexOf('\t')
        const t2 = line.indexOf('\t', t1 + 1)
        const t3 = line.indexOf('\t', t2 + 1)
        if (t3 === -1) continue
        const type    = line.slice(0, t1)
        const sizeStr = line.slice(t1 + 1, t2)
        const mtStr   = line.slice(t2 + 1, t3)
        const relPath = line.slice(t3 + 1)
        if (!relPath) continue
        const parts      = relPath.split('/')
        const name       = parts.at(-1)
        const parentRel  = parts.slice(0, -1).join('/')
        const parentPath = parentRel
          ? (rootNorm === '/' ? '/' + parentRel : rootNorm + '/' + parentRel)
          : rootNorm
        if (!dirMap[parentPath]) dirMap[parentPath] = []
        dirMap[parentPath].push({
          name,
          type:     type === 'd' ? 'dir' : 'file',
          size:     parseInt(sizeStr, 10) || 0,
          modified: parseInt(mtStr, 10) * 1000,
        })
      }
      for (const arr of Object.values(dirMap)) {
        arr.sort((a, b) => {
          if (a.type !== b.type) return a.type === 'dir' ? -1 : 1
          return a.name.localeCompare(b.name)
        })
      }
      if (code !== 0) log('warn', `remote:tree exited ${code} for ${rootPath} — returning partial results`)
      return { ok: true, partial: code !== 0, dirMap }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: check out folder structure locally --------------------
  ipcMain.handle('remote:checkout', async (_e, connectionId, remotePath, localRoot) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const conn = await _getConnConfig(connectionId)
      const remoteBase = (conn?.sftp?.remotePath || '').replace(/\/+$/, '')
      const rel = remotePath.startsWith(remoteBase)
        ? remotePath.slice(remoteBase.length).replace(/^\/+/, '')
        : remotePath.replace(/^\/+/, '')
      const localTarget = rel
        ? join(localRoot, ...rel.split('/').filter(Boolean))
        : localRoot
      const created = []
      await remoteWalkCreate(sftp, remotePath, localTarget, created)
      log('info', `Remote checkout [${await _connLabel(connectionId)}]: ${remotePath} -> ${localTarget} (${created.length} files)`)
      emitActivity({ type: 'checkout', connectionId, payload: { count: created.length, localDir: localTarget } })
      return { ok: true, created }
    } catch (err) {
      log('error', `Remote checkout failed [${await _connLabel(connectionId)}]: ${remotePath} — ${err.message}`)
      emitActivity({ type: 'checkout', connectionId, level: 'error', error: err.message })
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: downloads run as background jobs (see downloads.js) --
  // start answers with the job id at once; the renderer follows the job
  // through downloads:update and can cancel it.
  ipcMain.handle('downloads:start', async (_e, connectionId, items, destination) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
    if (!Array.isArray(items) || items.length === 0) return { ok: false, error: 'Nothing to download' }
    for (const item of items) {
      if (!validateRemotePath(item?.remotePath)) return { ok: false, error: 'Invalid remote path' }
      if (typeof item.localPath !== 'string' || !item.localPath) return { ok: false, error: 'Invalid local path' }
    }
    if (typeof destination !== 'string' || !destination) return { ok: false, error: 'Invalid destination' }
    const id = downloads.start(connectionId, items.map(({ remotePath, localPath, isDir }) => ({ remotePath, localPath, isDir: Boolean(isDir) })), destination)
    return { ok: true, id }
  })

  ipcMain.handle('downloads:cancel', (_e, id) => ({ ok: downloads.cancel(id) }))
  ipcMain.handle('downloads:dismiss', (_e, id) => ({ ok: downloads.dismiss(id) }))
  ipcMain.handle('downloads:list', () => downloads.list())

  // -- Remote browser: read file content ------------------------------------
  ipcMain.handle('remote:read-file', async (_e, connectionId, remotePath) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    const MAX_READ_BYTES = 50 * 1024 * 1024
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const stat = await new Promise((resolve, reject) =>
        sftp.stat(remotePath, (err, s) => err ? reject(err) : resolve(s))
      )
      if ((stat.size ?? 0) > MAX_READ_BYTES) {
        return { ok: false, error: `File too large for editor (${Math.round(stat.size / 1024 / 1024)} MB, max 50 MB)` }
      }
      return new Promise((resolve) => {
        sftp.readFile(remotePath, 'utf8', (err, content) => {
          if (err) return resolve({ ok: false, error: err.message })
          resolve({ ok: true, content })
        })
      })
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: delete file or directory tree ------------------------
  // A delete moves the item into the connection's own trash folder when one
  // is configured; without one it is unlinked (or rm -rf'd) for good.
  ipcMain.handle('remote:delete', async (_e, connectionId, remotePath, isDir) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const { error, deps } = await _connWriteDeps(connectionId)
      if (error) return { ok: false, error }
      const trashFolder = await _configuredTrashFolder(connectionId)
      const result = await deleteRemote(deps, { trashFolder, path: remotePath, isDir })
      const label = await _connLabel(connectionId)
      if (result.trashed) {
        log('info', `Remote ${isDir ? 'directory' : 'file'} moved to trash [${label}]: ${remotePath} -> ${result.trashPath}`)
      } else {
        log('info', `Remote ${isDir ? 'directory' : 'file'} deleted [${label}]: ${remotePath}`)
      }
      emitActivity({
        type: 'delete', connectionId,
        payload: { name: remotePath.split('/').pop(), parentDir: remotePath.slice(0, remotePath.lastIndexOf('/')) || '/' },
      })
      return result
    } catch (err) {
      log('error', `Remote delete failed [${await _connLabel(connectionId)}]: ${remotePath} — ${err.message}`)
      emitActivity({ type: 'delete', connectionId, level: 'error', error: err.message })
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: check a candidate trash folder before it is saved -----
  ipcMain.handle('remote:trashCheck', async (_e, connectionId, folder) => {
    try {
      const { error, deps } = await _connWriteDeps(connectionId)
      if (error) return { ok: false, error }
      const conn = await _getConnConfig(connectionId)
      const root = conn?.sftp?.remotePath
      if (!validateRemotePath(root)) return { ok: false, error: 'This connection has no remote folder to check against.' }
      return await checkTrashFolder(deps, { root, folder })
    } catch (err) {
      log('error', `Trash folder check failed [${await _connLabel(connectionId)}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: move / rename ----------------------------------------
  ipcMain.handle('remote:move', async (_e, connectionId, srcPath, dstPath) => {
    if (!validateRemotePath(srcPath) || !validateRemotePath(dstPath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      const label = await _connLabel(connectionId)
      const result = await remoteMove(connectionId, srcPath, dstPath)
      if (result.ok) {
        log('info', `Remote move [${label}] (${result.via}): ${srcPath} -> ${dstPath}`)
        const name   = dstPath.split('/').pop()
        const dstDir = dstPath.slice(0, dstPath.lastIndexOf('/')) || '/'
        const srcDir = srcPath.slice(0, srcPath.lastIndexOf('/')) || '/'
        if (srcDir === dstDir) {
          emitActivity({ type: 'rename', connectionId, payload: { oldName: srcPath.split('/').pop(), newName: name, dir: dstDir } })
        } else {
          emitActivity({ type: 'move', connectionId, payload: { name, srcDir, dstDir } })
        }
      } else {
        log('error', `Remote move failed [${label}] from: ${srcPath}`)
        log('error', `Remote move failed [${label}]   to: ${dstPath} — ${result.error}`)
        emitActivity({ type: 'move', connectionId, level: 'error', error: result.error })
      }
      return result.ok ? { ok: true } : { ok: false, error: result.error }
    } catch (err) {
      const label = await _connLabel(connectionId)
      log('error', `Remote move/rename failed [${label}] from: ${srcPath}`)
      log('error', `Remote move/rename failed [${label}]   to: ${dstPath} — ${err.message}`)
      emitActivity({ type: 'move', connectionId, level: 'error', error: err.message })
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: copy (server-side `cp -r`, no SFTP fallback exists) --
  ipcMain.handle('remote:copy', async (_e, connectionId, srcPath, dstPath) => {
    if (!validateRemotePath(srcPath) || !validateRemotePath(dstPath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const client = _sftpPool.get(connectionId)?.client
      const label = await _connLabel(connectionId)
      const warn = (message) => log('warn', `Remote copy [${label}]: ${message}`)
      const result = await copyRemotePath({ client, warn }, srcPath, dstPath)
      if (result.ok) {
        log('info', `Remote copy [${label}] (${result.via}): ${srcPath} -> ${dstPath}`)
        const name   = dstPath.split('/').pop()
        const dstDir = dstPath.slice(0, dstPath.lastIndexOf('/')) || '/'
        emitActivity({ type: 'copy', connectionId, payload: { name, dstDir } })
      } else {
        log('error', `Remote copy failed [${label}] from: ${srcPath}`)
        log('error', `Remote copy failed [${label}]   to: ${dstPath} — ${result.error}`)
        emitActivity({ type: 'copy', connectionId, level: 'error', error: result.error })
      }
      return result
    } catch (err) {
      log('error', `Remote copy failed [${await _connLabel(connectionId)}]: ${err.message}`)
      emitActivity({ type: 'copy', connectionId, level: 'error', error: err.message })
      return { ok: false, error: err.message }
    }
  })

  // Whether this connection has server-side exec at all — a byproduct of the
  // exec probe remote:list and remote:tree already run, cached on the pool
  // entry. `capable: null` means not yet known (no listing has happened on
  // this connection this session); the caller treats that as "don't know
  // yet" rather than as a hard no.
  ipcMain.handle('remote:exec-capable', (_e, connectionId) => {
    const poolEntry = _sftpPool.get(connectionId)
    return { ok: true, capable: poolEntry?.execCapable ?? null }
  })

  // -- Clipboard: cut/copy pointer + paste ----------------------------------
  // The clipboard itself holds only { mode, connectionId, paths }, set by the
  // toolbar's Cut/Copy buttons — see clipboard.js. Paste is a per-file
  // client-side loop (window.winraid.remote.move / .copy) so it reports
  // partial failure per file, the same shape the bulk delete/move operations
  // already use; there is no separate clipboard:paste IPC call.
  ipcMain.handle('clipboard:set', (_e, mode, connectionId, paths) => {
    if (mode !== 'cut' && mode !== 'copy') return { ok: false, error: 'Invalid clipboard mode' }
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
    if (!Array.isArray(paths) || paths.length === 0 || !paths.every((p) => validateRemotePath(p))) {
      return { ok: false, error: 'Invalid clipboard paths' }
    }
    clipboardStore.set(mode, connectionId, paths)
    return { ok: true }
  })

  ipcMain.handle('clipboard:get', () => clipboardStore.get())

  ipcMain.handle('clipboard:clear', () => {
    clipboardStore.clear()
    return { ok: true }
  })

  // -- Remote trash: list, restore, purge ------------------------------------
  // Returns { ok, entries: [{ id, originalPath, name, deletedAt, size, isDir, restorable }] }.
  // An entry whose record is unreadable lists with restorable: false and a null
  // originalPath; it can still be purged.
  ipcMain.handle('remote:trashList', async (_e, connectionId) => {
    try {
      const trash = await _trashContext(connectionId)
      if (trash.error) return { ok: false, error: trash.error }
      if (trash.noFolder) return { ok: true, entries: [] }
      return { ok: true, entries: await listTrash(trash.deps, trash.root) }
    } catch (err) {
      log('error', `Trash list failed [${await _connLabel(connectionId)}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // Returns { ok, restoredPath, renamed } — renamed is true when the original
  // name was taken and the entry landed beside it instead of overwriting it.
  ipcMain.handle('remote:trashRestore', async (_e, connectionId, entryId) => {
    try {
      const trash = await _trashContext(connectionId)
      if (trash.error) return { ok: false, error: trash.error }
      if (trash.noFolder) return { ok: false, error: 'This connection has no trash folder configured.' }
      const { restoredPath, renamed } = await restoreFromTrash(trash.deps, trash.root, entryId)
      log('info', `Restored from trash [${await _connLabel(connectionId)}]: ${restoredPath}${renamed ? ' (renamed, original name was taken)' : ''}`)
      return { ok: true, restoredPath, renamed }
    } catch (err) {
      log('error', `Trash restore failed [${await _connLabel(connectionId)}]: ${entryId} — ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // Permanently deletes one entry, or the whole trash when entryId is omitted.
  // Returns { ok, purged } plus an error when any entry could not be removed.
  ipcMain.handle('remote:trashPurge', async (_e, connectionId, entryId) => {
    try {
      const trash = await _trashContext(connectionId)
      if (trash.error) return { ok: false, error: trash.error }
      if (trash.noFolder) return { ok: false, error: 'This connection has no trash folder configured.' }
      const { purged, errors } = await purgeTrash(trash.deps, trash.root, entryId)
      const label = await _connLabel(connectionId)
      log('info', `Trash purged [${label}]: ${entryId ?? 'all entries'} (${purged} removed)`)
      if (errors.length) {
        for (const failure of errors) log('error', `Trash purge failed [${label}]: ${failure.id} — ${failure.error}`)
        return { ok: false, purged, error: `${errors.length} item${errors.length === 1 ? '' : 's'} could not be deleted: ${errors[0].error}` }
      }
      return { ok: true, purged }
    } catch (err) {
      log('error', `Trash purge failed [${await _connLabel(connectionId)}]: ${entryId ?? 'all entries'} — ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('remote:mkdir', async (_e, connectionId, remotePath) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const result = await new Promise((resolve) => {
        sftp.mkdir(remotePath, (err) => {
          if (err) return resolve({ ok: false, error: err.message })
          resolve({ ok: true })
        })
      })
      if (result.ok) {
        log('info', `Remote directory created [${await _connLabel(connectionId)}]: ${remotePath}`)
        emitActivity({
          type: 'mkdir', connectionId,
          payload: { name: remotePath.split('/').pop(), parentDir: remotePath.slice(0, remotePath.lastIndexOf('/')) || '/' },
        })
      } else {
        log('error', `Remote mkdir failed [${await _connLabel(connectionId)}]: ${remotePath} — ${result.error}`)
        emitActivity({ type: 'mkdir', connectionId, level: 'error', error: result.error })
      }
      return result
    } catch (err) {
      log('error', `Remote mkdir failed [${await _connLabel(connectionId)}]: ${remotePath} — ${err.message}`)
      emitActivity({ type: 'mkdir', connectionId, level: 'error', error: err.message })
      return { ok: false, error: err.message }
    }
  })

  // -- Remote: check which local files exist on NAS (no deletion) -------------
  ipcMain.handle('remote:verify-clean', async (_e, connectionId, localFolder) => {
    try {
      let localFiles
      try {
        localFiles = await walkLocal(localFolder)
      } catch (e) {
        return { ok: false, error: `Cannot read local folder: ${e.message}` }
      }

      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)

      const conn = await _getConnConfig(connectionId)
      const remoteBase = (conn?.sftp?.remotePath || '').replace(/\/+$/, '')

      const confirmed = []
      const notFound  = []

      for (const localFile of localFiles) {
        const rel = relative(localFolder, localFile).replace(/\\/g, '/')
        const remotePath = remoteBase ? `${remoteBase}/${rel}` : `/${rel}`
        try {
          await new Promise((res, rej) =>
            sftp.stat(remotePath, (e) => e ? rej(e) : res())
          )
          confirmed.push(rel)
        } catch {
          notFound.push(rel)
        }
      }

      return { ok: true, total: localFiles.length, confirmed, notFound }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Remote: delete a list of local files after user confirmation ----------
  ipcMain.handle('remote:verify-delete', async (_e, localFolder, relPaths) => {
    try {
      if (!localFolder) return { ok: false, error: 'No local folder specified.' }
      const resolvedLF = resolve(localFolder)
      // Block drive roots (e.g. C:\, D:\, /)
      if (/^[A-Za-z]:\\?$/.test(resolvedLF) || resolvedLF === '/') {
        return { ok: false, error: 'Refusing to delete from a drive root.' }
      }

      let deleted = 0
      const errors = []
      for (const rel of relPaths) {
        const abs = join(resolvedLF, rel)
        // Path traversal guard
        if (!isWithinBase(resolvedLF, abs)) {
          errors.push({ file: rel, error: 'Path traversal blocked.' })
          continue
        }
        try {
          rmSync(abs)
          deleted++
          log('info', `Local file deleted: ${abs}`)
        } catch (e) {
          log('error', `Local delete failed: ${abs} — ${e.message}`)
          errors.push({ file: rel, error: e.message })
        }
      }
      return { ok: true, deleted, errors }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: write file content -----------------------------------
  ipcMain.handle('remote:write-file', async (_e, connectionId, remotePath, content) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const result = await new Promise((resolve) => {
        sftp.writeFile(remotePath, content, (err) => {
          if (err) return resolve({ ok: false, error: err.message })
          resolve({ ok: true })
        })
      })
      if (result.ok) {
        log('info', `Remote file written [${await _connLabel(connectionId)}]: ${remotePath}`)
      } else {
        log('error', `Remote write failed [${await _connLabel(connectionId)}]: ${remotePath} — ${result.error}`)
      }
      return result
    } catch (err) {
      log('error', `Remote write failed [${await _connLabel(connectionId)}]: ${remotePath} — ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // -- Remote browser: write binary file content (e.g. cropped image) --------
  ipcMain.handle('remote:write-file-binary', async (_e, connectionId, remotePath, data, opts = {}) => {
    if (typeof connectionId !== 'string' || !connectionId) return { ok: false, error: 'Invalid connection' }
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    const buf = Buffer.isBuffer(data) ? data
              : data instanceof Uint8Array ? Buffer.from(data.buffer, data.byteOffset, data.byteLength)
              : data instanceof ArrayBuffer ? Buffer.from(data)
              : null
    if (!buf) return { ok: false, error: 'Invalid payload' }
    if (buf.length === 0) return { ok: false, error: 'Empty payload' }
    if (buf.length > 100 * 1024 * 1024) return { ok: false, error: 'Payload too large (max 100 MB)' }

    try {
      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)

      const writeOpts = { flag: 'w', mode: 0o644 }
      const target = opts?.atomic ? `${remotePath}.winraid-tmp-${process.pid}-${Date.now()}` : remotePath

      const written = await new Promise((resolve) => {
        sftp.writeFile(target, buf, writeOpts, (err) => {
          if (err) return resolve({ ok: false, error: err.message })
          resolve({ ok: true })
        })
      })
      if (!written.ok) {
        if (opts?.atomic) sftp.unlink(target, () => {})
        log('error', `Remote binary write failed [${await _connLabel(connectionId)}]: ${remotePath} — ${written.error}`)
        return written
      }

      if (opts?.atomic) {
        const renamed = await new Promise((resolve) => {
          sftp.rename(target, remotePath, (err) => {
            if (!err) return resolve({ ok: true })
            // Some servers reject rename when target exists — unlink + rename
            sftp.unlink(remotePath, (unlinkErr) => {
              if (unlinkErr) {
                sftp.unlink(target, () => {})
                return resolve({ ok: false, error: unlinkErr.message })
              }
              sftp.rename(target, remotePath, (err2) => {
                if (err2) {
                  sftp.unlink(target, () => {})
                  return resolve({ ok: false, error: err2.message })
                }
                resolve({ ok: true })
              })
            })
          })
        })
        if (!renamed.ok) {
          log('error', `Remote binary rename failed [${await _connLabel(connectionId)}]: ${remotePath} — ${renamed.error}`)
          return renamed
        }
      }

      _poolTouch(connectionId)
      log('info', `Remote binary written [${await _connLabel(connectionId)}]: ${remotePath} (${buf.length} bytes)`)
      return { ok: true }
    } catch (err) {
      log('error', `Remote binary write failed [${await _connLabel(connectionId)}]: ${remotePath} — ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // -- Remote: disk usage via `df -P -k` over SSH exec -----------------------
  ipcMain.handle('remote:disk-usage', async (_e, connectionId) => {
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Disk usage only available for SFTP connections' }

      await _poolGet(connectionId)   // ensure connection is established
      _poolTouch(connectionId)

      const poolEntry = _sftpPool.get(connectionId)
      if (!poolEntry) return { ok: false, error: 'Connection unavailable' }

      const remotePath = conn.sftp?.remotePath || '/'

      let dfOutput
      try {
        const { stdout } = await execWithTimeout(poolEntry.client, `df -P -k -- ${shQuote(remotePath)}`, 60_000)
        dfOutput = stdout
      } catch (err) {
        const label = await _connLabel(connectionId)
        log('error', `Remote disk usage failed [${label}]: ${err.message}`)
        return { ok: false, error: err.message }
      }

      // df -P output: one header line then one data line per filesystem
      // Columns: Filesystem  1024-blocks  Used  Available  Capacity%  Mounted-on
      const lines = dfOutput.trim().split('\n').filter(Boolean)
      const dataLine = lines[lines.length - 1]
      if (!dataLine) return { ok: false, error: 'Empty df output' }
      const parts = dataLine.trim().split(/\s+/)
      if (parts.length < 5) return { ok: false, error: 'Unexpected df output format' }
      const total = parseInt(parts[1], 10) * 1024
      const used  = parseInt(parts[2], 10) * 1024
      const free  = parseInt(parts[3], 10) * 1024
      if (isNaN(total) || isNaN(used) || isNaN(free)) {
        return { ok: false, error: 'Could not parse df output' }
      }
      const label = await _connLabel(connectionId)
      log('info', `Remote disk usage [${label}]: ${(free / 1024 ** 3).toFixed(1)} GB free of ${(total / 1024 ** 3).toFixed(1)} GB`)
      return { ok: true, total, used, free }
    } catch (err) {
      log('error', `Remote disk usage failed [${connectionId}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // -- Trim engine: NAS ffmpeg, local ffmpeg, or none ------------------------
  // 'server' trims on the NAS over SSH (no data transfer); 'local' downloads
  // the file, cuts it on this PC and uploads the result; 'none' means the
  // renderer should offer to download or locate a local ffmpeg.
  let _localFfmpegPath = null
  // 'custom' | 'downloaded' | 'path', from findLocalFfmpeg — only the
  // downloaded binary is the pinned build, so only its era is known without
  // probing. A user-located or PATH binary can be any vintage.
  let _localFfmpegSource = null
  let _ffmpegDownloadPromise = null
  let _ffmpegDownloadController = null

  async function _resolveLocalFfmpeg() {
    if (_localFfmpegPath) return _localFfmpegPath
    const { getConfig } = await import('./config.js')
    const local = await findLocalFfmpeg({
      dataDir: app.getPath('userData'),
      customPath: getConfig('trimFfmpegPath'),
    })
    if (local) {
      _localFfmpegPath = local.path
      _localFfmpegSource = local.source
    }
    return local ? local.path : null
  }

  ipcMain.handle('trim:capability', async (_e, connectionId) => {
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Trim is only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const client = _sftpPool.get(connectionId)?.client
      if (!client) return { ok: false, error: 'Connection unavailable' }

      // A cached negative would outlive an ffmpeg install on the NAS; the
      // probe only runs on a Trim click, so re-checking negatives is cheap.
      if (_ffmpegCache.get(connectionId)?.available === false) _ffmpegCache.delete(connectionId)

      const probe = await _detectFfmpeg(connectionId, client)
      if (probe.available) return { ok: true, mode: 'server', version: probe.version }

      // `source` lets the renderer tell an ffmpeg the user deliberately
      // installed from one it merely found on PATH — the former already
      // carries their consent to spend this PC's time on the work.
      const localPath = await _resolveLocalFfmpeg()
      if (localPath) return { ok: true, mode: 'local', source: _localFfmpegSource }
      return { ok: true, mode: 'none' }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('trim:download-ffmpeg', async () => {
    if (!_ffmpegDownloadPromise) {
      _ffmpegDownloadController = new AbortController()
      _ffmpegDownloadPromise = downloadFfmpeg({
        dataDir: app.getPath('userData'),
        request: (url) => net.request(url),
        onProgress: (pct) => mainWindow?.webContents.send('trim:download-progress', pct),
        signal: _ffmpegDownloadController.signal,
      })
      _ffmpegDownloadPromise.finally(() => {
        _ffmpegDownloadPromise = null
        _ffmpegDownloadController = null
      })
    }
    const res = await _ffmpegDownloadPromise
    if (res.ok) {
      _localFfmpegPath = res.path
      _localFfmpegSource = 'downloaded'
      // Log the winning source: with a fallback chain, which candidate
      // actually served the file is the first thing worth knowing when a
      // download behaves unexpectedly.
      log('info', `ffmpeg downloaded for local trims: ${res.path} (${res.version}) from ${res.source}`)
    } else if (res.canceled) {
      log('info', 'ffmpeg download canceled')
    } else {
      log('error', `ffmpeg download failed: ${res.error}`)
    }
    return res
  })

  ipcMain.handle('trim:cancel-ffmpeg-download', async () => {
    _ffmpegDownloadController?.abort()
    return { ok: true }
  })

  ipcMain.handle('trim:locate-ffmpeg', async () => {
    const result = await dialog.showOpenDialog(mainWindow, {
      title: 'Locate ffmpeg',
      properties: ['openFile'],
      filters: [{ name: 'ffmpeg', extensions: ['exe'] }],
    })
    if (result.canceled || !result.filePaths[0]) return { ok: true, canceled: true }

    const chosen = result.filePaths[0]
    const probe = await validateFfmpegBinary(chosen)
    if (!probe.available) return { ok: false, error: 'That file did not run as ffmpeg' }

    const { setConfig } = await import('./config.js')
    setConfig('trimFfmpegPath', chosen)
    _localFfmpegPath = chosen
    _localFfmpegSource = 'custom'
    log('info', `ffmpeg located by user for local trims: ${chosen} (${probe.version})`)
    return { ok: true, path: chosen, version: probe.version }
  })

  // Local-fallback trim: pull the source down, stream-copy on this PC with
  // the resolved local ffmpeg, push the cut back up, then finalize with the
  // same atomic sibling-move the server path uses.
  async function _localTrim({ connectionId, sftp, client, label, path, outPath, start, end }) {
    const slash = outPath.lastIndexOf('/')
    const dir   = slash > 0 ? outPath.slice(0, slash) : ''
    const dot   = outPath.lastIndexOf('.')
    const ext   = dot > slash ? outPath.slice(dot) : ''
    const remoteTmp = `${dir}/.winraid-trim-${Date.now()}${ext}`

    const workDir = join(tmpdir(), 'winraid-trim')
    mkdirSync(workDir, { recursive: true })
    const localIn  = join(workDir, `in-${Date.now()}${ext}`)
    const localOut = join(workDir, `out-${Date.now()}${ext}`)

    try {
      await new Promise((resolve, reject) => sftp.fastGet(path, localIn, (err) => (err ? reject(err) : resolve())))

      const cut = await runTrim({
        input: localIn, output: localOut, start, end,
        exec: (args) => new Promise((resolve, reject) => {
          const proc = spawn(_localFfmpegPath, args, { windowsHide: true })
          // Kept whole, not tailed: the keyframe probe's answer is in the
          // early lines. The cap only guards against a runaway progress log.
          let stderr = ''
          proc.stderr?.on('data', (chunk) => { stderr = (stderr + chunk).slice(-1_000_000) })
          proc.on('error', reject)
          proc.on('close', (code) => resolve({ code, stdout: '', stderr }))
        }),
        remove: async (target) => rmSync(target, { force: true }),
        log: (level, msg) => log(level, `${msg} [${label}]`),
      })
      if (!cut.ok) throw new Error(cut.error)

      await new Promise((resolve, reject) => sftp.fastPut(localOut, remoteTmp, (err) => (err ? reject(err) : resolve())))

      const mv = await execWithTimeout(client, `mv -f -- ${shQuote(remoteTmp)} ${shQuote(outPath)}`, 60_000)
      if (mv.code !== 0) {
        client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
        return { ok: false, error: (mv.stderr || 'Could not finalize trimmed file').trim() }
      }

      log('info', `Video trimmed locally [${label}]: ${path} -> ${outPath} (${(end - start).toFixed(2)}s, ${cut.mode} cut)`)
      emitActivity({
        type: 'upload', connectionId,
        payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
      })
      return { ok: true, outPath, exact: !cut.degraded }
    } catch (err) {
      client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
      log('error', `Local video trim failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    } finally {
      rmSync(localIn, { force: true })
      rmSync(localOut, { force: true })
    }
  }

  // -- Remote: trim a video via ffmpeg stream-copy over SSH exec -------------
  // Frame rate of a remote video, for stepping the trim handles one frame at
  // a time. Read from the NAS ffmpeg's stream table; without one (or on any
  // failure) it is null and the trim bar steps at an assumed rate, which only
  // affects stepping: the cut itself snaps to the real frames.
  ipcMain.handle('remote:video-frame-rate', async (_e, connectionId, remotePath) => {
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const conn = await _getConnConfig(connectionId)
      if (conn?.type !== 'sftp') return { ok: true, fps: null }
      const sftp = await _poolGet(connectionId)
      const client = sftp ? _sftpPool.get(connectionId)?.client : null
      if (!client) return { ok: true, fps: null }
      _poolTouch(connectionId)
      const probe = await _detectFfmpeg(connectionId, client)
      if (!probe.available) return { ok: true, fps: null }
      const { stderr } = await execWithTimeout(client, shellFromArgs(ffmpegStreamProbeArgs({ input: remotePath })), 15_000)
      return { ok: true, fps: parseVideoFrameRate(stderr) }
    } catch (err) {
      log('warn', `Frame rate probe failed: ${remotePath} — ${err.message}`)
      return { ok: true, fps: null }
    }
  })

  ipcMain.handle('remote:trim-video', async (_e, connectionId, opts) => {
    const { path, outPath, start, end } = opts ?? {}
    if (!validateRemotePath(path) || !validateRemotePath(outPath)) return { ok: false, error: 'Invalid remote path' }
    if (typeof start !== 'number' || typeof end !== 'number' || start < 0 || end <= start) {
      return { ok: false, error: 'Invalid trim range' }
    }
    const label = await _connLabel(connectionId)
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Trim is only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const client = _sftpPool.get(connectionId)?.client
      if (!client) return { ok: false, error: 'Connection unavailable' }

      const probe = await _detectFfmpeg(connectionId, client)
      if (!probe.available) {
        // No NAS ffmpeg: fall back to trimming on this PC. Join an in-flight
        // download if the user kicked one off from the trim-entry prompt.
        if (_ffmpegDownloadPromise) await _ffmpegDownloadPromise
        const localPath = await _resolveLocalFfmpeg()
        if (!localPath) return { ok: false, error: 'ffmpeg is not available on the NAS or this PC.' }
        return await _localTrim({ connectionId, sftp, client, label, path, outPath, start, end })
      }

      // Output to a temp sibling first — ffmpeg must not write the file it reads,
      // and a temp lets the final move be atomic.
      const slash = outPath.lastIndexOf('/')
      const dir   = slash > 0 ? outPath.slice(0, slash) : ''
      const dot   = outPath.lastIndexOf('.')
      const ext   = dot > slash ? outPath.slice(dot) : ''
      const tmp   = `${dir}/.winraid-trim-${Date.now()}${ext}`

      const duration = end - start

      try {
        const cut = await runTrim({
          input: path, output: tmp, start, end,
          exec: (args) => execWithTimeout(client, shellFromArgs(args), 600_000),
          remove: (target) => new Promise((resolve) => client.exec(`rm -f -- ${shQuote(target)}`, () => resolve())),
          log: (level, msg) => log(level, `${msg} [${label}]`),
        })
        if (!cut.ok) {
          log('error', `Video trim failed [${label}]: ${cut.error}`)
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: cut.error }
        }

        // Move temp -> final. mv -f overwrites (SFTP rename does not, by spec),
        // and tmp is a sibling so the move stays on one filesystem (atomic).
        const mv = await execWithTimeout(client, `mv -f -- ${shQuote(tmp)} ${shQuote(outPath)}`, 60_000)
        if (mv.code !== 0) {
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: (mv.stderr || 'Could not finalize trimmed file').trim() }
        }

        log('info', `Video trimmed [${label}]: ${path} -> ${outPath} (${duration.toFixed(2)}s, ${cut.mode} cut)`)
        emitActivity({
          type: 'upload', connectionId,
          payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
        })
        return { ok: true, outPath, exact: !cut.degraded }
      } catch (err) {
        client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
        throw err
      }
    } catch (err) {
      log('error', `Video trim failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // Local-fallback rotate: pull the source down, probe its current rotation,
  // rewrite it on this PC, push the result back up, then finalize with the
  // same atomic sibling-move the server path uses. The local ffmpeg's era is
  // re-probed unless the binary is the one we downloaded ourselves, whose
  // version is pinned and therefore already known.
  async function _localRotate({ connectionId, sftp, client, label, path, outPath, degrees }) {
    const slash = outPath.lastIndexOf('/')
    const dir   = slash > 0 ? outPath.slice(0, slash) : ''
    const dot   = outPath.lastIndexOf('.')
    const ext   = dot > slash ? outPath.slice(dot) : ''
    const remoteTmp = `${dir}/.winraid-rotate-${Date.now()}${ext}`

    const workDir = join(tmpdir(), 'winraid-rotate')
    mkdirSync(workDir, { recursive: true })
    const localIn  = join(workDir, `in-${Date.now()}${ext}`)
    const localOut = join(workDir, `out-${Date.now()}${ext}`)

    try {
      await new Promise((resolve, reject) => sftp.fastGet(path, localIn, (err) => (err ? reject(err) : resolve())))

      // ffmpeg -i with no output always exits non-zero; the rotation side
      // data / metadata we need is in stderr regardless of that exit code.
      const probeOut = await new Promise((resolve, reject) => {
        const proc = spawn(_localFfmpegPath, ['-nostdin', '-hide_banner', '-i', localIn], { windowsHide: true })
        let errOut = ''
        proc.stderr?.on('data', (chunk) => { errOut += chunk })
        proc.on('error', reject)
        proc.on('close', () => resolve(errOut))
      })
      const currentRotation = parseRotation(probeOut)
      // A rotation the probe cannot see reads as 0 and silently rotates from
      // the wrong origin, so record what the probe actually saw when it finds
      // nothing: the local copy's size against the remote's, and the stream
      // lines ffmpeg did print.
      if (currentRotation === 0) {
        const localSize = statSync(localIn).size
        const streamLines = probeOut.split('\n').filter((line) => /Stream #|displaymatrix|rotate|Invalid|moov|Duration/i.test(line))
        log('info', `Rotate probe found no rotation [${label}]: localBytes=${localSize} lines=${JSON.stringify(streamLines.slice(0, 6))}`)
      }

      const modern = _localFfmpegSource === 'downloaded'
        ? supportsDisplayRotation(FFMPEG_PINNED_VERSION)
        : supportsDisplayRotation((await validateFfmpegBinary(_localFfmpegPath)).version)
      const target = combineRotation(currentRotation, degrees)

      const args = ffmpegRotateArgs({ input: localIn, output: localOut, degrees: target, modern })
      await new Promise((resolve, reject) => {
        const proc = spawn(_localFfmpegPath, args, { windowsHide: true })
        let errTail = ''
        proc.stderr?.on('data', (chunk) => { errTail = (errTail + chunk).slice(-800) })
        proc.on('error', reject)
        proc.on('close', (code) => {
          if (code === 0) return resolve()
          const tail = errTail.trim().split('\n').slice(-3).join(' ').slice(0, 400)
          reject(new Error(tail || `ffmpeg exited ${code}`))
        })
      })

      await new Promise((resolve, reject) => sftp.fastPut(localOut, remoteTmp, (err) => (err ? reject(err) : resolve())))

      const mv = await execWithTimeout(client, `mv -f -- ${shQuote(remoteTmp)} ${shQuote(outPath)}`, 60_000)
      if (mv.code !== 0) {
        client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
        return { ok: false, error: (mv.stderr || 'Could not finalize rotated file').trim() }
      }

      // Record the rotation actually read off the file and the absolute target
      // written, not just the requested delta — a rotate that lands wrong is
      // almost always a misread starting angle, which the delta alone hides.
      log('info', `Video rotated locally [${label}]: ${path} -> ${outPath} (${currentRotation}deg +${degrees}deg -> ${target}deg, modern=${modern})`)
      emitActivity({
        type: 'upload', connectionId,
        payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
      })
      return { ok: true, outPath }
    } catch (err) {
      client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
      log('error', `Local video rotate failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    } finally {
      rmSync(localIn, { force: true })
      rmSync(localOut, { force: true })
    }
  }

  // -- Remote: rotate a video losslessly (display-matrix rewrite or legacy
  // metadata tag, chosen by the ffmpeg era) over SSH exec -------------------
  ipcMain.handle('remote:rotate-video', async (_e, connectionId, opts) => {
    const { path, outPath, degrees } = opts ?? {}
    if (!validateRemotePath(path) || !validateRemotePath(outPath)) return { ok: false, error: 'Invalid remote path' }
    if (degrees !== 90 && degrees !== 180 && degrees !== 270) return { ok: false, error: 'Invalid rotation' }
    const label = await _connLabel(connectionId)
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Rotation is only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const client = _sftpPool.get(connectionId)?.client
      if (!client) return { ok: false, error: 'Connection unavailable' }

      const probe = await _detectFfmpeg(connectionId, client)
      if (!probe.available) {
        // No NAS ffmpeg: fall back to rotating on this PC. Join an in-flight
        // download if the user kicked one off from the trim-entry prompt.
        if (_ffmpegDownloadPromise) await _ffmpegDownloadPromise
        const localPath = await _resolveLocalFfmpeg()
        if (!localPath) return { ok: false, error: 'ffmpeg is not available on the NAS or this PC.' }
        return await _localRotate({ connectionId, sftp, client, label, path, outPath, degrees })
      }

      // Output to a temp sibling first — ffmpeg must not write the file it reads,
      // and a temp lets the final move be atomic.
      const slash = outPath.lastIndexOf('/')
      const dir   = slash > 0 ? outPath.slice(0, slash) : ''
      const dot   = outPath.lastIndexOf('.')
      const ext   = dot > slash ? outPath.slice(dot) : ''
      const tmp   = `${dir}/.winraid-rotate-${Date.now()}${ext}`

      try {
        // ffmpeg -i with no output always exits non-zero; the rotation side
        // data / metadata we need is in stderr regardless of that exit code.
        const { stderr: probeStderr } = await execWithTimeout(client, probeRotationCommand(path), 30_000)
        const currentRotation = parseRotation(probeStderr)
        const target = combineRotation(currentRotation, degrees)
        const modern = supportsDisplayRotation(probe.version)
        const cmd = ffmpegRotateCommand({ input: path, output: tmp, degrees: target, modern })

        const { code, stderr } = await execWithTimeout(client, cmd, 600_000)
        if (code !== 0) {
          const tail = (stderr || '').trim().split('\n').slice(-3).join(' ').slice(0, 400)
          log('error', `Video rotate failed [${label}]: ffmpeg exited ${code} — ${tail}`)
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: tail || `ffmpeg exited ${code}` }
        }

        // Move temp -> final. mv -f overwrites (SFTP rename does not, by spec),
        // and tmp is a sibling so the move stays on one filesystem (atomic).
        const mv = await execWithTimeout(client, `mv -f -- ${shQuote(tmp)} ${shQuote(outPath)}`, 60_000)
        if (mv.code !== 0) {
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: (mv.stderr || 'Could not finalize rotated file').trim() }
        }

        log('info', `Video rotated [${label}]: ${path} -> ${outPath} (${currentRotation}deg +${degrees}deg -> ${target}deg, modern=${modern})`)
        emitActivity({
          type: 'upload', connectionId,
          payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
        })
        return { ok: true, outPath }
      } catch (err) {
        client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
        throw err
      }
    } catch (err) {
      log('error', `Video rotate failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // A crop rect is only ever built from a paused video frame's own dimensions,
  // so anything else (negative, non-integer, too small to encode) is a bug on
  // the caller's side, not a user mistake worth a nuanced message.
  function validCropRect(rect) {
    if (!rect || typeof rect !== 'object') return false
    const { x, y, width, height } = rect
    return [x, y, width, height].every((n) => Number.isInteger(n) && n >= 0) && width >= 2 && height >= 2
  }

  // Local-fallback crop: pull the source down, re-encode with the crop filter
  // on this PC with the resolved local ffmpeg, push the result back up, then
  // finalize with the same atomic sibling-move the server path uses.
  async function _localCrop({ connectionId, sftp, client, label, path, outPath, rect }) {
    const slash = outPath.lastIndexOf('/')
    const dir   = slash > 0 ? outPath.slice(0, slash) : ''
    const dot   = outPath.lastIndexOf('.')
    const ext   = dot > slash ? outPath.slice(dot) : ''
    const remoteTmp = `${dir}/.winraid-crop-${Date.now()}${ext}`

    const workDir = join(tmpdir(), 'winraid-crop')
    mkdirSync(workDir, { recursive: true })
    const localIn  = join(workDir, `in-${Date.now()}${ext}`)
    const localOut = join(workDir, `out-${Date.now()}${ext}`)

    try {
      await new Promise((resolve, reject) => sftp.fastGet(path, localIn, (err) => (err ? reject(err) : resolve())))

      const cropped = await runCrop({
        input: localIn, output: localOut, rect,
        exec: (args) => new Promise((resolve, reject) => {
          const proc = spawn(_localFfmpegPath, args, { windowsHide: true })
          let stderr = ''
          proc.stderr?.on('data', (chunk) => { stderr = (stderr + chunk).slice(-1_000_000) })
          proc.on('error', reject)
          proc.on('close', (code) => resolve({ code, stdout: '', stderr }))
        }),
        log: (level, msg) => log(level, `${msg} [${label}]`),
      })
      if (!cropped.ok) throw new Error(cropped.error)

      await new Promise((resolve, reject) => sftp.fastPut(localOut, remoteTmp, (err) => (err ? reject(err) : resolve())))

      const mv = await execWithTimeout(client, `mv -f -- ${shQuote(remoteTmp)} ${shQuote(outPath)}`, 60_000)
      if (mv.code !== 0) {
        client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
        return { ok: false, error: (mv.stderr || 'Could not finalize cropped file').trim() }
      }

      log('info', `Video cropped locally [${label}]: ${path} -> ${outPath} (${rect.width}x${rect.height})`)
      emitActivity({
        type: 'upload', connectionId,
        payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
      })
      return { ok: true, outPath }
    } catch (err) {
      client.exec(`rm -f -- ${shQuote(remoteTmp)}`, () => {})
      log('error', `Local video crop failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    } finally {
      rmSync(localIn, { force: true })
      rmSync(localOut, { force: true })
    }
  }

  // -- Remote: crop a video spatially via ffmpeg re-encode over SSH exec ----
  ipcMain.handle('remote:crop-video', async (_e, connectionId, opts) => {
    const { path, outPath, rect } = opts ?? {}
    if (!validateRemotePath(path) || !validateRemotePath(outPath)) return { ok: false, error: 'Invalid remote path' }
    if (!validCropRect(rect)) return { ok: false, error: 'Invalid crop rectangle' }
    const label = await _connLabel(connectionId)
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Crop is only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      if (!sftp) return { ok: false, error: 'Connection unavailable' }
      _poolTouch(connectionId)
      const client = _sftpPool.get(connectionId)?.client
      if (!client) return { ok: false, error: 'Connection unavailable' }

      const probe = await _detectFfmpeg(connectionId, client)
      if (!probe.available) {
        // No NAS ffmpeg: fall back to cropping on this PC. Join an in-flight
        // download if the user kicked one off from the trim-entry prompt.
        if (_ffmpegDownloadPromise) await _ffmpegDownloadPromise
        const localPath = await _resolveLocalFfmpeg()
        if (!localPath) return { ok: false, error: 'ffmpeg is not available on the NAS or this PC.' }
        return await _localCrop({ connectionId, sftp, client, label, path, outPath, rect })
      }

      // Output to a temp sibling first — ffmpeg must not write the file it reads,
      // and a temp lets the final move be atomic.
      const slash = outPath.lastIndexOf('/')
      const dir   = slash > 0 ? outPath.slice(0, slash) : ''
      const dot   = outPath.lastIndexOf('.')
      const ext   = dot > slash ? outPath.slice(dot) : ''
      const tmp   = `${dir}/.winraid-crop-${Date.now()}${ext}`

      try {
        const cropped = await runCrop({
          input: path, output: tmp, rect,
          exec: (args) => execWithTimeout(client, shellFromArgs(args), 600_000),
          log: (level, msg) => log(level, `${msg} [${label}]`),
        })
        if (!cropped.ok) {
          log('error', `Video crop failed [${label}]: ${cropped.error}`)
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: cropped.error }
        }

        // Move temp -> final. mv -f overwrites (SFTP rename does not, by spec),
        // and tmp is a sibling so the move stays on one filesystem (atomic).
        const mv = await execWithTimeout(client, `mv -f -- ${shQuote(tmp)} ${shQuote(outPath)}`, 60_000)
        if (mv.code !== 0) {
          client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
          return { ok: false, error: (mv.stderr || 'Could not finalize cropped file').trim() }
        }

        log('info', `Video cropped [${label}]: ${path} -> ${outPath} (${rect.width}x${rect.height})`)
        emitActivity({
          type: 'upload', connectionId,
          payload: { name: outPath.split('/').pop(), destDir: dir || '/' },
        })
        return { ok: true, outPath }
      } catch (err) {
        client.exec(`rm -f -- ${shQuote(tmp)}`, () => {})
        throw err
      }
    } catch (err) {
      log('error', `Video crop failed [${label}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // ---------------------------------------------------------------------------
  // Remote: folder size scan — shallow (top level), parallel, streaming.
  // Children appear immediately; each subfolder's recursive size streams in as
  // the detected sizing tool (diskus if present, else du) returns. Deeper
  // levels load on demand via remote:size-scan-subtree.
  // ---------------------------------------------------------------------------

  ipcMain.handle('remote:size-scan', async (_e, connectionId) => {
    try {
      if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
      const existing = _sizeScans.get(connectionId)
      if (existing) existing.cancelled = true
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Size scan only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      _poolTouch(connectionId)
      const poolEntry = _sftpPool.get(connectionId)
      if (!poolEntry || !sftp) return { ok: false, error: 'Connection unavailable' }

      const scanState = { cancelled: false }
      _sizeScans.set(connectionId, scanState)
      const isActive = () => _sizeScans.get(connectionId) === scanState
      const isCancelled = () => scanState.cancelled

      const rootPath  = (conn.sftp?.remotePath || '/').replace(/\/+$/, '') || '/'
      const startTime = Date.now()
      const tool = await _detectSizeTool(connectionId, poolEntry.client)
      const mounts = await _readMounts(poolEntry.client)

      // Liveness heartbeat so the renderer's no-progress watchdog measures
      // "still working" rather than "level completed".
      let lastCount = 0
      let lastPath  = rootPath
      const keepAlive = setInterval(() => {
        _poolTouch(connectionId)
        if (isActive() && !isCancelled()) {
          sendToRenderer('size:progress', { connectionId, path: lastPath, count: lastCount, elapsedMs: Date.now() - startTime })
        }
      }, 10_000)

      try {
        const totalFolders = await _scanSizeLevel({
          client: poolEntry.client,
          sftp,
          connectionId,
          dirPath: rootPath,
          tool,
          mounts,
          isCancelled,
          isActive,
          onProgress: (path, count) => {
            lastCount = count
            lastPath  = path
            sendToRenderer('size:progress', { connectionId, path, count, elapsedMs: Date.now() - startTime })
          },
        })

        if (!scanState.cancelled && isActive()) {
          sendToRenderer('size:done', { connectionId, totalFolders, elapsedMs: Date.now() - startTime })
        }
      } finally {
        clearInterval(keepAlive)
      }

      _sizeScans.delete(connectionId)
      return { ok: true }
    } catch (err) {
      _sizeScans.delete(connectionId)
      sendToRenderer('size:error', { connectionId, error: err.message })
      log('error', `Size scan failed [${connectionId}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // On-demand drill: scans a single subtree without touching the existing
  // scan state, so the renderer can lazily expand a node the user just
  // clicked. The size:level events merge into the existing tree on the
  // renderer side via the parentPath key. No size:done is emitted —
  // the renderer is already in RESULTS phase.
  ipcMain.handle('remote:size-scan-subtree', async (_e, connectionId, subRoot) => {
    try {
      if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
      if (typeof subRoot !== 'string' || !subRoot.trim()) return { ok: false, error: 'Invalid subRoot' }
      if (!validateRemotePath(subRoot)) return { ok: false, error: 'Invalid remote path' }
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Only SFTP supported' }

      const sftp = await _poolGet(connectionId)
      _poolTouch(connectionId)
      const poolEntry = _sftpPool.get(connectionId)
      if (!poolEntry || !sftp) return { ok: false, error: 'Connection unavailable' }

      const tool = await _detectSizeTool(connectionId, poolEntry.client)
      const mounts = await _readMounts(poolEntry.client)
      const keepAlive = setInterval(() => _poolTouch(connectionId), 10_000)
      try {
        await _scanSizeLevel({
          client: poolEntry.client,
          sftp,
          connectionId,
          dirPath: subRoot.replace(/\/+$/, '') || '/',
          tool,
          mounts,
          isCancelled: () => false,
        })
      } finally {
        clearInterval(keepAlive)
      }
      return { ok: true }
    } catch (err) {
      log('error', `[size-scan-subtree] failed: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('remote:size-cancel', (_e, connectionId) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false }
    }
    const scanState = _sizeScans.get(connectionId)
    if (scanState) scanState.cancelled = true
    return { ok: true }
  })

  // ---------------------------------------------------------------------------
  // Remote: single-entry attributes — permission mode, owner, group, birth
  // time where reported, and symlink target. The listing command follows
  // symlinks and never carries this, so Properties asks for it on demand,
  // one entry at a time (never a directory walk).
  // ---------------------------------------------------------------------------

  ipcMain.handle('remote:entry-info', async (_e, connectionId, remotePath) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }
    try {
      const conn = await _getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Entry attributes only available for SFTP connections' }

      const sftp = await _poolGet(connectionId)
      _poolTouch(connectionId)
      const poolEntry = _sftpPool.get(connectionId)
      if (!poolEntry || !sftp) return { ok: false, error: 'Connection unavailable' }

      const { stdout } = await execWithTimeout(poolEntry.client, entryInfoCommand(remotePath), 15_000)
      const info = parseEntryInfoOutput(stdout)
      if (!info) return { ok: false, error: 'Could not read entry attributes' }

      let symlinkTarget = null
      if (info.isSymlink) {
        try {
          const link = await execWithTimeout(poolEntry.client, readlinkCommand(remotePath), 15_000)
          symlinkTarget = link.stdout.split('\n')[0]?.trim() || null
        } catch { /* target unreadable — still report the rest of the attributes */ }
      }

      return { ok: true, ...info, symlinkTarget }
    } catch (err) {
      log('error', `[entry-info] failed: ${remotePath} — ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  // ---------------------------------------------------------------------------
  // Remote: media scan — BFS walk emitting image/video paths
  // ---------------------------------------------------------------------------

  ipcMain.handle('remote:media-scan', async (_e, connectionId, remotePath, opts) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) {
      return { ok: false, error: 'Invalid connectionId' }
    }
    if (!validateRemotePath(remotePath)) return { ok: false, error: 'Invalid remote path' }

    const recursive = opts?.recursive !== false

    const existing = _mediaScans.get(connectionId)
    if (existing) existing.abort()

    const ac = new AbortController()
    _mediaScans.set(connectionId, ac)

    const sftp = await _poolGet(connectionId)
    if (!sftp) {
      _mediaScans.delete(connectionId)
      return { ok: false, error: 'Connection unavailable' }
    }
    _poolTouch(connectionId)

    const startTime = Date.now()
    let totalMatches = 0

    try {
      await mediaWalk(sftp, remotePath, {
        recursive,
        signal: ac.signal,
        onBatch(files) {
          if (_mediaScans.get(connectionId) !== ac) return
          totalMatches += files.length
          sendToRenderer('media:found', { files })
        },
        onError({ path, code, msg }) {
          if (_mediaScans.get(connectionId) !== ac) return
          sendToRenderer('media:error', { path, code, msg })
          log('warn', `media:scan dir error [${connectionId}] ${path}: ${msg}`)
        },
      })

      if (_mediaScans.get(connectionId) === ac) {
        sendToRenderer('media:done', { totalMatches, durationMs: Date.now() - startTime })
        _mediaScans.delete(connectionId)
      }
      return { ok: true }
    } catch (err) {
      if (_mediaScans.get(connectionId) === ac) _mediaScans.delete(connectionId)
      sendToRenderer('media:error', { path: remotePath, code: err.code, msg: err.message })
      log('error', `media:scan failed [${connectionId}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('remote:media-cancel', (_e, connectionId) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false }
    const ac = _mediaScans.get(connectionId)
    if (ac) ac.abort()
    return { ok: true }
  })

  // -- Size scan cache (persist results across restarts) ---------------------
  const _sizeCacheFile = join(app.getPath('userData'), 'size-cache.json')

  function _readSizeCache() {
    try { return JSON.parse(readFileSync(_sizeCacheFile, 'utf8')) } catch { return {} }
  }

  ipcMain.handle('size:load-cache', (_e, connectionId) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return null
    return _readSizeCache()[connectionId] ?? null
  })

  ipcMain.handle('size:save-cache', (_e, connectionId, data) => {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false }
    try {
      const all = _readSizeCache()
      all[connectionId] = data
      writeFileAsync(_sizeCacheFile, JSON.stringify(all)).catch((e) =>
        log('warn', `size cache write failed: ${e.message}`)
      )
      return { ok: true }
    } catch (e) {
      log('warn', `size cache save failed: ${e.message}`)
      return { ok: false }
    }
  })

  // -- Backup: NAS → local SFTP download -------------------------------------
  ipcMain.handle('backup:run', async (_e, cfg) => {
    // Per-run token: if a second run starts while one is in flight, the first
    // is superseded and will abort itself when it next checks the token.
    const myToken = {}
    if (_backupCurrentToken) _backupCurrentToken.cancelled = true
    _backupCurrentToken = myToken
    myToken.cancelled = false
    const stats = { files: 0, skipped: 0, bytes: 0, totalBytes: 0, errors: [] }

    // Validate the renderer-supplied localDest against the user home directory.
    // A renderer passing a broad path (e.g. C:\) would make the per-file
    // traversal guard inside the loop trivially pass for any file, so we
    // require localDest to be a subdirectory of home before proceeding.
    if (typeof cfg.localDest !== 'string' || !cfg.localDest.trim()) {
      return { ok: false, error: 'invalid destination' }
    }
    const homeDir      = app.getPath('home')
    const homePrefix   = homeDir.endsWith(sep) ? homeDir : homeDir + sep
    const resolvedDest = resolve(cfg.localDest)
    if (resolvedDest === homeDir || !resolvedDest.startsWith(homePrefix)) {
      return { ok: false, error: 'invalid destination' }
    }

    // Resolve the connection from the renderer-supplied connectionId
    const { connectionId } = cfg
    if (!connectionId || typeof connectionId !== 'string') {
      return { ok: false, error: 'connectionId is required.' }
    }
    const { getConfig } = await import('./config.js')
    const appCfg = getConfig()
    const activeConn = (appCfg.connections ?? []).find((c) => c.id === connectionId)
    if (!activeConn || activeConn.type !== 'sftp') {
      return { ok: false, error: 'No active SFTP connection configured.' }
    }
    const sftpCfg = activeConn.sftp

    let conn, sftp
    try {
      const { createSshConnection } = await import('./ssh-connection.js')
      conn = await createSshConnection(sftpCfg, { readyTimeout: 15_000 })
      sftp = await new Promise((resolve, reject) => {
        conn.sftp((err, s) => { if (err) { conn.end(); reject(err) } else resolve(s) })
      })
    } catch (err) {
      // A key-read failure keeps its own message (no "SSH connection failed"
      // prefix, no log) exactly as before; connect/sftp errors are wrapped.
      if (err.code === 'KEY_READ_FAILED') return { ok: false, error: err.message }
      log('error', `Backup: SSH connection failed — ${err.message}`)
      return { ok: false, error: `SSH connection failed: ${err.message}` }
    }

    _backupCurrentConn = conn
    log('info', `Backup started — ${cfg.sources.length} source(s) → ${cfg.localDest}`)

    try {
      for (const sourcePath of cfg.sources) {
        if (myToken.cancelled) break

        log('info', `Backup: walking ${sourcePath}`)
        const baseName = sourcePath.split('/').filter(Boolean).pop() || 'backup'
        let files
        try {
          files = await backupWalkRemote(sftp, sourcePath, baseName)
          log('info', `Backup: ${files.length} file(s) found under ${sourcePath}`)
        } catch (e) {
          log('error', `Backup: failed to walk ${sourcePath} — ${e.message}`)
          stats.errors.push({ source: sourcePath, error: e.message })
          sendToRenderer('backup:progress', { file: null, stats })
          continue
        }

        for (const { remotePath, size, mtime, relPath } of files) {
          if (myToken.cancelled) break

          const localPath = join(cfg.localDest, ...relPath.split('/').filter(Boolean))

          // Guard against path traversal — resolved path must stay inside localDest
          if (!isWithinBase(cfg.localDest, localPath)) {
            log('warn', `Backup: blocked path traversal attempt: ${relPath}`)
            stats.errors.push({ file: relPath, error: 'Path outside destination — skipped.' })
            continue
          }

          // Incremental: skip files where local size and mtime both match remote.
          // When the server omits mtime (returns 0), fall back to size-only comparison.
          // Use 1-second tolerance for servers/filesystems that round mtime to 2s boundaries.
          try {
            const st = await statAsync(localPath)
            const localSec  = Math.floor(st.mtimeMs / 1000)
            const sizeMatch  = st.size === size
            const mtimeMatch = mtime === 0 || Math.abs(localSec - mtime) <= 1
            if (sizeMatch && mtimeMatch) {
              stats.skipped++
              sendToRenderer('backup:progress', { file: relPath, status: 'skipped', stats })
              continue
            }
            log('info', `Backup: re-downloading ${relPath} — local(size=${st.size} mtime=${localSec}) remote(size=${size} mtime=${mtime})`)
          } catch { /* file doesn't exist locally — proceed to download */ }

          try {
            await backupDownloadFile(sftp, remotePath, localPath)
            // Preserve remote mtime so the incremental skip logic works on the next run
            try { utimesSync(localPath, new Date(), new Date(mtime * 1000)) } catch { /* best effort */ }
            stats.files++
            stats.bytes += size
            log('info', `Backup: downloaded ${relPath}`)
            sendToRenderer('backup:progress', { file: relPath, status: 'done', stats })
          } catch (e) {
            log('error', `Backup: failed to download ${relPath} — ${e.message}`)
            stats.errors.push({ file: relPath, error: e.message })
            sendToRenderer('backup:progress', { file: relPath, status: 'error', stats })
            if (myToken.cancelled) {
              // Remove partial file left by interrupted fastGet
              await unlinkAsync(localPath).catch(() => {})
            }
          }
        }
      }
    } finally {
      _backupCurrentConn = null
      conn.end()
    }

    stats.totalBytes = await calcDirSize(cfg.localDest)
    sendToRenderer('backup:progress', { file: null, stats })

    if (myToken.cancelled) {
      log('warn', `Backup cancelled — ${stats.files} downloaded, ${stats.skipped} skipped, ${stats.errors.length} error(s)`)
    } else {
      log('info', `Backup complete — ${stats.files} downloaded, ${stats.skipped} skipped, ${stats.errors.length} error(s)`)
    }
    return { ok: true, stats }
  })

  ipcMain.handle('backup:cancel', () => {
    if (_backupCurrentToken) _backupCurrentToken.cancelled = true
    if (_backupCurrentConn) {
      try { _backupCurrentConn.end() } catch { /* already closed */ }
      _backupCurrentConn = null
    }
    return { ok: true }
  })

  // -- SSH: create remote directory (for the remote-path browser) -------------
  ipcMain.handle('ssh:mkdir', async (_e, cfg, dirPath) => {
    if (!dirPath || typeof dirPath !== 'string') return { ok: false, error: 'Invalid path' }
    try {
      validateCfg(cfg)
    } catch (err) {
      return { ok: false, error: err.message }
    }
    try {
      const { createSshConnection } = await import('./ssh-connection.js')
      const conn = await createSshConnection(cfg, { readyTimeout: 10_000 })
      return await new Promise((resolve) => {
        conn.sftp((err, sftp) => {
          if (err) { conn.end(); return resolve({ ok: false, error: err.message }) }
          sftp.mkdir(dirPath, (err2) => {
            conn.end()
            if (err2) return resolve({ ok: false, error: err2.message })
            resolve({ ok: true })
          })
        })
      })
    } catch (err) {
      // key-read ("Cannot read key file: ...") and connect errors, verbatim
      return { ok: false, error: err.message }
    }
  })

  // -- SSH: list remote directory (for the remote-path browser) ---------------
  ipcMain.handle('ssh:list-dir', async (_e, cfg) => {
    try {
      validateCfg(cfg)
    } catch (err) {
      return { ok: false, error: err.message }
    }
    try {
      const { createSshConnection } = await import('./ssh-connection.js')
      const conn = await createSshConnection(cfg, { readyTimeout: 10_000 })
      return await new Promise((resolve) => {
        conn.sftp((err, sftp) => {
          if (err) { conn.end(); return resolve({ ok: false, error: err.message }) }

          const dirPath = cfg.remotePath || '/'
          sftp.readdir(dirPath, (err, list) => {
            conn.end()
            if (err) return resolve({ ok: false, error: err.message })

            const entries = list
              .map((e) => ({
                name: e.filename,
                type: ((e.attrs.mode ?? 0) & 0o170000) === 0o040000 ? 'dir' : 'file',
              }))
              .filter((e) => !e.name.startsWith('.'))   // hide dotfiles
              .sort((a, b) => {
                if (a.type !== b.type) return a.type === 'dir' ? -1 : 1
                return a.name.localeCompare(b.name)
              })

            resolve({ ok: true, entries })
          })
        })
      })
    } catch (err) {
      // key-read ("Cannot read key file: ...") and connect errors, verbatim
      return { ok: false, error: err.message }
    }
  })
}

// ---------------------------------------------------------------------------
// File-detected callback factory
// ---------------------------------------------------------------------------

/**
 * Returns a callback for the watcher that enqueues detected files under
 * the given connectionId. Each connection gets its own closure so that
 * the connectionId is baked in and not looked up at call time.
 *
 * @param {string} connectionId
 * @returns {(filePath: string, opts: { isInitial: boolean }) => Promise<void>}
 */
function isExtensionBlocked(filePath, conn) {
  const ext = extname(filePath).toLowerCase()
  if (conn.extensions?.length > 0 && !conn.extensions.includes(ext)) return true
  if (conn.ignoredExtensions?.length > 0 && conn.ignoredExtensions.includes(ext)) return true
  return false
}

function makeFileDetectedCallback(connectionId) {
  // Lazy-opened once per watcher start: a checker that probes individual
  // remote paths over a single persistent connection (SFTP) or UNC stat (SMB).
  let _checker = undefined  // undefined = not opened, null = open failed

  return async function onFileDetected(filePath, { isInitial = false } = {}) {
    const { getConfig } = await import('./config.js')
    const cfg  = getConfig()
    const conn = (cfg.connections ?? []).find((c) => c.id === connectionId)
    if (!conn) {
      log('warn', `File detected for unknown connection ${connectionId} — skipping`)
      return
    }

    if (isExtensionBlocked(filePath, conn)) {
      log('info', `Skipping (extension filtered) [${connectionId}]: ${filePath}`)
      return
    }

    const relPath = conn.folderMode === 'flat'
      ? basename(filePath)
      : relative(conn.localFolder, filePath).replace(/\\/g, '/')

    const q = queue

    // During the initial folder scan, skip files that are already in the
    // local queue OR already present on the remote (covers wiped queues).
    // The remote-exists shortcut only applies to connections that keep their
    // local files: on a delete-local connection (move / mirror_clean) a
    // surviving local file is by definition NOT one we transferred, so a
    // same-named remote file is a conflict the worker must surface (or rename
    // past), never a reason to silently leave the file behind.
    if (isInitial) {
      if (q.shouldSkipOnRescan(filePath, connectionId)) return

      if (!deletesLocalAfterUpload(conn)) {
        // Open remote checker once per scan (lazy, per-connection)
        if (_checker === undefined) {
          _checker = await openRemoteCheckerForConn(conn)
          const { setWatcherChecker } = await import('./watcher.js')
          setWatcherChecker(connectionId, _checker ?? null)
        }
        if (_checker) {
          try {
            if (await _checker.exists(relPath)) {
              log('info', `Skipping (exists on remote) [${connectionId}]: ${relPath}`)
              return
            }
          } catch {
            // Connection dropped mid-scan — stop checking, let files queue normally
            _checker.close()
            _checker = null
            const { setWatcherChecker } = await import('./watcher.js')
            setWatcherChecker(connectionId, null)
          }
        }
      }
    } else if (_checker) {
      // Initial scan is over — close the checker
      _checker.close()
      _checker = null
      const { setWatcherChecker } = await import('./watcher.js')
      setWatcherChecker(connectionId, null)
    }

    let fileSize = null
    try { fileSize = statSync(filePath).size } catch { /* file may have been removed */ }
    const jobId = q.enqueue(filePath, { relPath, operation: conn.operation, connectionId, size: fileSize })
    sendToRenderer('queue:updated', { type: 'added', jobId })

    try {
      const { ensureWorkerRunning } = await import('./worker.js')
      ensureWorkerRunning()
    } catch { /* worker may already be running */ }
  }
}

/**
 * Open a remote checker for a connection (single SFTP session or UNC stat).
 * Returns { exists(relPath): Promise<boolean>, close() } or null on failure.
 */
async function openRemoteCheckerForConn(conn) {
  try {
    if (conn.type === 'sftp') {
      const sftpCfg = { ...conn.sftp }
      // Decrypt password stored as enc:<base64> before opening the checker connection
      if (typeof sftpCfg.password === 'string' && sftpCfg.password.startsWith('enc:')) {
        const { safeStorage } = await import('electron')
        try {
          sftpCfg.password = safeStorage.decryptString(Buffer.from(sftpCfg.password.slice(4), 'base64'))
        } catch {
          sftpCfg.password = ''
        }
      }
      const { openRemoteChecker } = await import('./backends/sftp.js')
      return await openRemoteChecker(sftpCfg)
    }
    if (conn.type === 'smb') {
      const { openRemoteChecker } = await import('./backends/smb.js')
      return await openRemoteChecker(conn.smb)
    }
  } catch (err) {
    log('warn', `Could not open remote checker for [${conn.id}]: ${err.message}`)
  }
  return null
}

// sendToRenderer / notify now live in ipc-bridge.js — imported at the
// top and re-used by main.js's own IPC handlers. main.js wires the bridge to
// the BrowserWindow via initIpcBridge() in createWindow().

// ---------------------------------------------------------------------------
// Auto-updater (production only)
// ---------------------------------------------------------------------------
let _autoUpdater = null
let _updaterUnavailableReason = null

function _sendUpdateStatus(status, info) {
  mainWindow?.webContents?.send('update:status', { status, ...info })
}

async function initAutoUpdater() {
  if (!app.isPackaged) {
    _updaterUnavailableReason = 'Not available in development mode'
    return
  }

  try {
    const mod = await import('electron-updater')
    const autoUpdater = mod.autoUpdater ?? mod.default?.autoUpdater ?? mod.default
    if (!autoUpdater || typeof autoUpdater.checkForUpdates !== 'function') {
      throw new Error('electron-updater did not export autoUpdater')
    }
    _autoUpdater = autoUpdater
    autoUpdater.autoDownload = true
    autoUpdater.autoInstallOnAppQuit = true

    autoUpdater.on('checking-for-update', () => {
      _sendUpdateStatus('checking')
      log('info', 'Updater: checking for updates...')
    })
    autoUpdater.on('update-available', (info) => {
      _sendUpdateStatus('available', { version: info.version })
      log('info', `Updater: update available — v${info.version}`)
    })
    autoUpdater.on('update-not-available', (info) => {
      _sendUpdateStatus('up-to-date', { version: info.version })
      log('info', 'Updater: already up to date.')
    })
    autoUpdater.on('download-progress', (progress) => {
      _sendUpdateStatus('downloading', { percent: Math.round(progress.percent) })
    })
    autoUpdater.on('update-downloaded', (info) => {
      _sendUpdateStatus('ready', { version: info.version })
      notify('WinRaid update ready', `v${info.version} — restart to apply.`)
      log('info', `Update downloaded: v${info.version}`)
    })
    autoUpdater.on('error', (err) => {
      _sendUpdateStatus('error', { error: err.message })
      log('error', `Updater: ${err.message}`)
    })

    autoUpdater.checkForUpdatesAndNotify()
  } catch (err) {
    _updaterUnavailableReason = `Updater failed to initialize: ${err.message}`
    log('error', `Auto-updater init failed: ${err.message}`)
  }
}

// IPC: manual update check + install
function registerUpdateIPC() {
  ipcMain.handle('update:check', async () => {
    if (!_autoUpdater) return { ok: false, error: _updaterUnavailableReason ?? 'Updater not available' }
    try {
      const result = await _autoUpdater.checkForUpdates()
      return { ok: true, version: result?.updateInfo?.version ?? null }
    } catch (err) {
      return { ok: false, error: err.message }
    }
  })

  ipcMain.handle('update:install', () => {
    if (!_autoUpdater) return
    _autoUpdater.quitAndInstall(true, true)
  })
}


// ---------------------------------------------------------------------------
// nas-stream:// custom protocol — streams SFTP files to the renderer
// ---------------------------------------------------------------------------

// Map of file extension -> MIME type used in Content-Type headers.
const MIME_BY_EXT = {
  // Images
  jpg:  'image/jpeg',
  jpeg: 'image/jpeg',
  png:  'image/png',
  gif:  'image/gif',
  webp: 'image/webp',
  svg:  'image/svg+xml',
  bmp:  'image/bmp',
  // Video
  mp4:  'video/mp4',
  m4v:  'video/mp4',
  webm: 'video/webm',
  mov:  'video/quicktime',
  mkv:  'video/x-matroska',
  // Audio
  mp3:  'audio/mpeg',
  flac: 'audio/flac',
  wav:  'audio/wav',
  aac:  'audio/aac',
  ogg:  'audio/ogg',
  m4a:  'audio/mp4',
  opus: 'audio/ogg; codecs=opus',
  // Documents
  pdf:  'application/pdf',
  // Text / code
  txt:  'text/plain; charset=utf-8',
  json: 'application/json',
  xml:  'application/xml',
}

function mimeForPath(filePath) {
  const dot = filePath.lastIndexOf('.')
  if (dot === -1) return 'application/octet-stream'
  const ext = filePath.slice(dot + 1).toLowerCase()
  return MIME_BY_EXT[ext] ?? 'application/octet-stream'
}

// SFTP connection pool — reuses live connections for all remote operations.
// Entry shape: { client: Client, sftp: SFTPWrapper, timer: NodeJS.Timeout }
const _sftpPool = new Map()
const _sftpPoolPending = new Map()  // concurrency guard: connId → Promise
const SFTP_POOL_TTL = 30_000  // 30 s idle before closing

// The single cut/copy clipboard, shared across every tab and connection —
// see clipboard.js for the pointer-not-bytes design.
const clipboardStore = createClipboardStore()

const downloads = createDownloadManager({
  getSftp: _poolGet,
  touch: _poolTouch,
  onUpdate: (snapshot) => sendToRenderer('downloads:update', snapshot),
  onFinish: async ({ connectionId, label, destination, state, filesDone, error }) => {
    const connectionLabel = await _connLabel(connectionId)
    if (state === 'done') {
      log('info', `Download [${connectionLabel}]: ${label} -> ${destination} (${filesDone} file(s))`)
      emitActivity({ type: 'download', connectionId, payload: { name: label, localDir: destination } })
    } else if (state === 'failed') {
      log('error', `Download failed [${connectionLabel}]: ${label}: ${error}`)
      emitActivity({ type: 'download', connectionId, level: 'error', error })
    } else {
      log('info', `Download canceled [${connectionLabel}]: ${label} after ${filesDone} file(s)`)
    }
  },
})

function _poolTouch(connId) {
  const entry = _sftpPool.get(connId)
  if (!entry) return
  clearTimeout(entry.timer)
  entry.timer = setTimeout(() => {
    const e = _sftpPool.get(connId)
    if (e) {
      try { e.client.end() } catch { /* best effort */ }
      _sftpPool.delete(connId)
    }
  }, SFTP_POOL_TTL)
}

async function _poolGet(connId) {
  const existing = _sftpPool.get(connId)
  if (existing) {
    _poolTouch(connId)
    return existing.sftp
  }

  // Concurrency guard — if another call is already connecting, wait for it
  const pending = _sftpPoolPending.get(connId)
  if (pending) {
    await pending
    const entry = _sftpPool.get(connId)
    if (entry) { _poolTouch(connId); return entry.sftp }
    return null
  }

  const connectPromise = _poolConnect(connId)
  _sftpPoolPending.set(connId, connectPromise)
  try {
    return await connectPromise
  } finally {
    _sftpPoolPending.delete(connId)
  }
}

async function _poolConnect(connId) {
  // Look up connection config
  const { getConfig } = await import('./config.js')
  const appCfg = getConfig()
  const conn = (appCfg.connections ?? []).find((c) => c.id === connId)
  if (!conn || conn.type !== 'sftp') return null

  const sftpCfg = conn.sftp

  // Decrypt password if stored encrypted (pool-specific: it reads persisted
  // config, unlike the renderer-supplied cfgs the other handlers receive).
  let password = sftpCfg?.password ?? ''
  if (typeof password === 'string' && password.startsWith('enc:')) {
    const { safeStorage } = await import('electron')
    try {
      password = safeStorage.decryptString(Buffer.from(password.slice(4), 'base64'))
    } catch {
      password = ''
    }
  }

  const { createSshConnection } = await import('./ssh-connection.js')
  let client
  try {
    client = await createSshConnection(sftpCfg, { readyTimeout: 15_000, password })
  } catch {
    // key-read failure or connect error — the pool simply has no connection
    return null
  }

  return new Promise((resolve) => {
    client.sftp((err, sftpHandle) => {
      if (err) {
        client.end()
        return resolve(null)
      }
      const timer = setTimeout(() => {
        try { client.end() } catch { /* best effort */ }
        _sftpPool.delete(connId)
      }, SFTP_POOL_TTL)
      _sftpPool.set(connId, { client, sftp: sftpHandle, timer })
      client.on('close', () => _sftpPool.delete(connId))
      client.on('error', () => _sftpPool.delete(connId))
      resolve(sftpHandle)
    })
  })
}

/** Look up a connection's config from the config store. */
async function _getConnConfig(connId) {
  const { getConfig } = await import('./config.js')
  return (getConfig().connections ?? []).find((c) => c.id === connId) ?? null
}

// The app's single remote move over a pooled connection: SSH `mv` with an SFTP
// rename fallback. Resolves { ok, via } or { ok: false, error }; callers own
// logging the outcome and emitting activity.
async function remoteMove(connectionId, srcPath, dstPath) {
  const sftp = await _poolGet(connectionId)
  if (!sftp) return { ok: false, error: 'Connection unavailable' }
  _poolTouch(connectionId)
  const client = _sftpPool.get(connectionId)?.client
  const label = await _connLabel(connectionId)
  const warn = (message) => log('warn', `Remote move [${label}]: ${message}`)
  return moveRemotePath({ client, sftp, warn }, srcPath, dstPath)
}

// Resolves the pooled primitives any remote write against a connection
// needs — permanent delete included, which never touches the trash folder
// at all — or { error } to hand back to the renderer.
async function _connWriteDeps(connectionId) {
  if (typeof connectionId !== 'string' || !connectionId.trim()) return { error: 'Invalid connectionId' }
  const conn = await _getConnConfig(connectionId)
  if (!conn) return { error: 'Connection not found' }
  if (conn.type !== 'sftp') return { error: 'This operation is only available for SFTP connections' }
  const sftp = await _poolGet(connectionId)
  if (!sftp) return { error: 'Connection unavailable' }
  _poolTouch(connectionId)
  const client = _sftpPool.get(connectionId)?.client
  return {
    deps: {
      sftp,
      // Sizing a large folder must not hold a delete hostage; a timeout records 0.
      exec: client ? (command) => execWithTimeout(client, command, 30_000) : null,
      move: (src, dst) => remoteMove(connectionId, src, dst),
      newId: randomUUID,
      now: Date.now,
      warn: (message) => log('warn', `Trash [${connectionId}]: ${message}`),
    },
  }
}

// A connection's own trash folder, chosen by the user in Settings — blank or
// unset means deletes on that connection stay permanent.
async function _configuredTrashFolder(connectionId) {
  const { getConfig } = await import('./config.js')
  return resolveTrashFolder(getConfig('trashByConnection')?.[connectionId]?.folder)
}

// Resolves what a trash operation (list/restore/purge) needs for a
// connection — the configured folder and the pooled primitives — or
// { error } for an invalid connection, or { noFolder: true } for a valid SFTP
// connection with no trash folder configured yet.
async function _trashContext(connectionId) {
  const base = await _connWriteDeps(connectionId)
  const folder = base.error ? null : await _configuredTrashFolder(connectionId)
  return trashContextFor(base, folder)
}

async function _connLabel(connId) {
  try {
    const { getConfig } = await import('./config.js')
    const conn = (getConfig().connections ?? []).find((c) => c.id === connId)
    return conn?.name ?? connId
  } catch {
    return connId
  }
}

// Push a structured activity entry for a user-facing op. Success uses the
// describeActivity mapping; failure uses a short failure title + the error text
// and is never clickable. connectionId travels raw — the renderer resolves the
// connection name/icon for the pill.
function emitActivity({ type, connectionId, payload = {}, level = 'info', error }) {
  if (level === 'error') {
    pushActivity({ type, level, connectionId, title: failureTitle(type), detail: error, nav: null })
  } else {
    const { title, detail, nav } = describeActivity(type, payload)
    pushActivity({ type, level, connectionId, title, detail, nav })
  }
}

// Parse a Range header value like "bytes=0-1023".
// Returns { start, end } or null if the header is absent or unparseable.
function parseRange(rangeHeader, fileSize) {
  if (!rangeHeader) return null
  const m = rangeHeader.match(/^bytes=(\d*)-(\d*)$/)
  if (!m) return null
  const start = m[1] ? parseInt(m[1], 10) : 0
  const end   = m[2] ? parseInt(m[2], 10) : fileSize - 1
  if (isNaN(start) || isNaN(end) || start > end || end >= fileSize) return null
  return { start, end }
}

// Wraps a Node.js Readable into a Web ReadableStream safe for use in
// Electron protocol handlers. The `cancelled` flag prevents controller calls
// (enqueue / close / error) after Chromium cancels the request — calling any
// controller method on a cancelled stream throws a TypeError that crosses the
// JS/C++ boundary and causes a dangling raw_ptr crash in the renderer process.
function nodeStreamToReadable(nodeStream) {
  let cancelled = false
  return new ReadableStream({
    start(controller) {
      nodeStream.on('data',  (chunk) => { if (!cancelled) controller.enqueue(chunk) })
      nodeStream.on('end',   ()      => { if (!cancelled) controller.close() })
      nodeStream.on('error', (err)   => { if (!cancelled) controller.error(err) })
    },
    cancel() { cancelled = true; nodeStream.destroy() },
  })
}

/**
 * Wraps a Node.js readable stream in a WHATWG ReadableStream, forwarding
 * chunks to the controller immediately (so the browser gets bytes as they
 * arrive), while simultaneously collecting chunks for a side-effect cache
 * write that fires after the stream ends.
 *
 * onCached(buf) is called once with the full buffer when the stream ends.
 * It is NOT called if the stream is cancelled or errors.
 */
function nodeStreamToReadableWithCache(nodeStream, onCached) {
  let cancelled = false
  const chunks  = []
  return new ReadableStream({
    start(controller) {
      nodeStream.on('data', (chunk) => {
        if (cancelled) return
        chunks.push(chunk)
        controller.enqueue(chunk)
      })
      nodeStream.on('end', () => {
        if (cancelled) return
        controller.close()
        onCached(Buffer.concat(chunks))
      })
      nodeStream.on('error', (err) => {
        if (!cancelled) controller.error(err)
      })
    },
    cancel() {
      cancelled = true
      nodeStream.destroy()
    },
  })
}

function thumbsBaseDir() {
  return join(app.getPath('userData'), 'thumbs')
}

// Returns the absolute path where a thumbnail JPEG for remotePath should be
// stored under userData/thumbs/{connId}/{sha256(remotePath)}.jpg
function thumbCachePath(connId, remotePath) {
  const hash = createHash('sha256').update(remotePath).digest('hex')
  return join(app.getPath('userData'), 'thumbs', connId, hash + '.jpg')
}

// Returns the absolute path for the full-resolution cached copy of remotePath,
// stored under userData/thumbs/{connId}/full/{sha256(remotePath)}.{ext}
function fullCachePath(connId, remotePath) {
  const hash = createHash('sha256').update(remotePath).digest('hex')
  const ext  = extname(remotePath) || ''
  return join(app.getPath('userData'), 'thumbs', connId, 'full', hash + ext)
}

// The `v` query param carries the remote file's modified time (ms since
// epoch, matching the `modified` field from the directory listing) so the
// disk cache can prove it still matches the file it was made from. Missing
// or non-numeric means the caller can't state what it expects — treated as
// "no freshness signal" by decideCacheAction, never as a pass.
function parseRequestedModified(url) {
  const raw = url.searchParams.get('v')
  if (raw === null) return null
  const parsed = Number(raw)
  return Number.isFinite(parsed) ? parsed : null
}

// Stats a cache file for decideCacheAction's inputs. Any stat failure —
// the file is absent, or exists but couldn't be read — collapses to
// cachedMtime: null, which decideCacheAction always regenerates on; the
// ENOENT/other distinction only sharpens cacheExists for readability.
async function statCacheForFreshness(cachePath) {
  try {
    const { mtimeMs } = await statAsync(cachePath)
    return { cacheExists: true, cachedMtime: mtimeMs }
  } catch (err) {
    return { cacheExists: err?.code !== 'ENOENT', cachedMtime: null }
  }
}

// Thumbnail concurrency semaphore — cap simultaneous SFTP thumbnail downloads
// so the SSH connection isn't saturated by 20+ parallel reads when a large
// image folder is opened.
class _Semaphore {
  constructor(n) { this._n = n; this._q = [] }
  acquire() {
    if (this._n > 0) { this._n--; return Promise.resolve() }
    return new Promise((r) => this._q.push(r))
  }
  release() { if (this._q.length > 0) this._q.shift()(); else this._n++ }
}
const _thumbSem = new _Semaphore(4)

// Run the synchronous nativeImage decode → resize → JPEG encode in the next
// iteration of the event loop so that IPC and other async work can interleave
// between thumbnail processing steps.
function _nativeImageToJpeg(buf) {
  return new Promise((resolve) => {
    setImmediate(() => {
      try {
        const img = nativeImage.createFromBuffer(buf)
        if (img.isEmpty()) return resolve(null)
        resolve(img.resize({ width: 240 }).toJPEG(80))
      } catch {
        // Undecodable by nativeImage (e.g. webp/svg on platforms it can't
        // rasterize, which can throw rather than return empty). Signal "no
        // thumbnail" so the caller serves the original bytes — the renderer's
        // <img> handles webp/gif/svg natively — instead of failing with a 500.
        resolve(null)
      }
    })
  })
}

function registerNasStreamProtocol() {
  // Privilege must be declared before app.whenReady() — done in the
  // protocol.registerSchemesAsPrivileged call below at module level.
  protocol.handle('nas-stream', async (request) => {
    if (request.method === 'OPTIONS') return preflightResponse()
    return withCors(await serveNasStream(request))
  })
}

async function serveNasStream(request) {
  try {
    const url = new URL(request.url)
    // hostname is the connectionId; pathname is the remote file path
    const connId     = url.hostname
    const remotePath = decodeURIComponent(url.pathname)

    if (!connId || !validateRemotePath(remotePath)) {
      return new Response('Bad Request', { status: 400 })
    }

    // Renderer cancelled (e.g. the row scrolled out of the virtualized grid).
    // Bail before doing any SFTP work so we don't waste a thumbnail slot.
    if (request.signal?.aborted) return new Response(null, { status: 499 })

    const sftp = await _poolGet(connId)
    if (!sftp) {
      return new Response('Connection not found or unavailable', { status: 404 })
    }
    _poolTouch(connId)

    const mime        = mimeForPath(remotePath)
    const rangeHeader = request.headers.get('range')
    const isThumb     = url.searchParams.get('thumb') === '1'
    const requestedModified = parseRequestedModified(url)
    const CACHE       = 'private, max-age=300'

    // Range request — stat first to validate bounds and build Content-Range
    if (rangeHeader) {
      const attrs = await new Promise((res, rej) =>
        sftp.stat(remotePath, (err, a) => err ? rej(err) : res(a))
      ).catch(() => null)

      if (!attrs) return new Response('File not found', { status: 404 })

      const fileSize = attrs.size ?? 0
      const range    = parseRange(rangeHeader, fileSize)
      if (!range) {
        return new Response('Range Not Satisfiable', {
          status: 416,
          headers: { 'Content-Range': `bytes */${fileSize}` },
        })
      }
      const { start, end } = range
      const chunkSize = end - start + 1

      const stream = sftp.createReadStream(remotePath, { start, end })
      const body   = nodeStreamToReadable(stream)

      return new Response(body, {
        status: 206,
        headers: {
          'Content-Type':   mime,
          'Content-Length': String(chunkSize),
          'Content-Range':  `bytes ${start}-${end}/${fileSize}`,
          'Accept-Ranges':  'bytes',
          'Cache-Control':  CACHE,
        },
      })
    }

    // No Range + image thumbnail — serve from disk cache (resize on first hit)
    if (mime.startsWith('image/') && isThumb) {
      const cachePath = thumbCachePath(connId, remotePath)

      // Cache hit — serve without touching SFTP, but only when the cache's
      // stamped mtime proves it still matches the requested modified time.
      // Any uncertainty (unreadable stat, no v= on the request) falls
      // through to regeneration rather than risking stale bytes.
      const freshness = await statCacheForFreshness(cachePath)
      if (decideCacheAction({ ...freshness, requestedModified }) === 'serve') {
        const cached = await readFileAsync(cachePath).catch(() => null)
        if (cached) {
          return new Response(cached, {
            status: 200,
            headers: {
              'Content-Type':  'image/jpeg',
              'Cache-Control': CACHE,
            },
          })
        }
      }

      // Cache miss — limit to 4 concurrent SFTP thumbnail downloads so the
      // SSH connection isn't overwhelmed by large folders.
      await _thumbSem.acquire()
      let buf
      try {
        // If the request was cancelled while queued (fast scroll), skip the
        // download so the freed slot goes to a thumbnail that's still on screen.
        if (request.signal?.aborted) return new Response(null, { status: 499 })

        const stream = sftp.createReadStream(remotePath)
        const chunks = []
        await new Promise((resolve, reject) => {
          const onAbort = () => { stream.destroy(); reject(new Error('aborted')) }
          request.signal?.addEventListener('abort', onAbort, { once: true })
          const cleanup = () => request.signal?.removeEventListener('abort', onAbort)
          stream.on('data',  (chunk) => chunks.push(chunk))
          stream.on('end',   () => { cleanup(); resolve() })
          stream.on('error', (e) => { cleanup(); reject(e) })
        })
        buf = Buffer.concat(chunks)
      } finally {
        _thumbSem.release()
      }

      // Save full-res copy so QuickLook can serve it without re-fetching
      const fcp     = fullCachePath(connId, remotePath)
      const fullDir = join(app.getPath('userData'), 'thumbs', connId, 'full')
      await mkdirAsync(fullDir, { recursive: true })
      await writeFileAsync(fcp, buf).catch(() => {})
      if (requestedModified !== null) {
        try { stampCacheMtime(fcp, requestedModified) } catch { /* best effort */ }
      }

      // nativeImage decode + resize runs in the next event-loop tick so IPC
      // and other work can interleave between thumbnail processing steps.
      const jpegBuf = await _nativeImageToJpeg(buf)
      if (!jpegBuf) {
        // nativeImage could not rasterize this format (e.g. webp/svg) — serve
        // the original bytes as-is; the renderer's <img> handles them natively.
        log('info', `[thumb] nativeImage could not rasterize ${mime}, serving original — ${remotePath}`)
        return new Response(buf, {
          status: 200,
          headers: {
            'Content-Type':  mime,
            'Cache-Control': CACHE,
          },
        })
      }

      const cacheDir = join(app.getPath('userData'), 'thumbs', connId)
      await mkdirAsync(cacheDir, { recursive: true })
      await writeFileAsync(cachePath, jpegBuf).catch(() => {})
      if (requestedModified !== null) {
        try { stampCacheMtime(cachePath, requestedModified) } catch { /* best effort */ }
      }

      return new Response(jpegBuf, {
        status: 200,
        headers: {
          'Content-Type':  'image/jpeg',
          'Cache-Control': CACHE,
        },
      })
    }

    // No Range + full file (full-res image or non-image)
    // Check the full-res disk cache first; on a miss, buffer from SFTP,
    // persist both the full-res copy and (if absent) the thumbnail, then serve.
    // If the request URL has ?bust=..., invalidate the disk cache so we read
    // fresh bytes (used after overwrite-saves like the crop feature).
    const bustRequest = url.searchParams.has('bust')
    const fcp    = fullCachePath(connId, remotePath)
    if (bustRequest) {
      await unlinkAsync(fcp).catch(() => {})
    }
    // Same freshness decision as the thumbnail branch above — bust already
    // unlinked the cache, so statting it here reports cacheExists: false
    // and decideCacheAction regenerates without needing a separate check.
    const fullFreshness = await statCacheForFreshness(fcp)
    if (decideCacheAction({ ...fullFreshness, requestedModified }) === 'serve') {
      const cached = await readFileAsync(fcp).catch(() => null)
      if (cached) {
        return new Response(cached, {
          status: 200,
          headers: {
            'Content-Type':   mime,
            'Content-Length': String(cached.length),
            'Accept-Ranges':  'bytes',
            'Cache-Control':  CACHE,
          },
        })
      }
    }

    const readStream = sftp.createReadStream(remotePath)
    const body = nodeStreamToReadableWithCache(readStream, async (buf) => {
      try {
        const fullDir = join(app.getPath('userData'), 'thumbs', connId, 'full')
        await mkdirAsync(fullDir, { recursive: true })
        await writeFileAsync(fcp, buf).catch(() => {})
        if (requestedModified !== null) {
          try { stampCacheMtime(fcp, requestedModified) } catch { /* best effort */ }
        }

        // Populate thumbnail cache if this is an image and the thumb is missing
        if (mime.startsWith('image/')) {
          const tcp = thumbCachePath(connId, remotePath)
          const hasThumb = await accessAsync(tcp).then(() => true).catch(() => false)
          if (!hasThumb) {
            const img = nativeImage.createFromBuffer(buf)
            if (!img.isEmpty()) {
              const thumbDir = join(app.getPath('userData'), 'thumbs', connId)
              await mkdirAsync(thumbDir, { recursive: true })
              await writeFileAsync(tcp, img.resize({ width: 240 }).toJPEG(80)).catch(() => {})
              if (requestedModified !== null) {
                try { stampCacheMtime(tcp, requestedModified) } catch { /* best effort */ }
              }
            }
          }
        }
      } catch { /* cache write failure is non-fatal */ }
    })

    return new Response(body, {
      status: 200,
      headers: {
        'Content-Type':  mime,
        'Accept-Ranges': 'bytes',
        'Cache-Control': CACHE,
      },
    })
  } catch (err) {
    // Cancelled requests (scrolled-past thumbnails) are expected — not errors.
    if (request.signal?.aborted || err?.message === 'aborted') {
      return new Response(null, { status: 499 })
    }
    const url2 = new URL(request.url)
    log('error', `nas-stream error [${url2.hostname}] ${decodeURIComponent(url2.pathname)} — ${err.message}`)
    return new Response('Internal Server Error', { status: 500 })
  }
}

// ---------------------------------------------------------------------------
// App lifecycle
// ---------------------------------------------------------------------------
app.whenReady().then(async () => {
  // Inject a Content Security Policy for the renderer via the session layer.
  // Production uses a strict policy; dev relaxes script-src so Vite HMR works.
  // The dashboard-icons feature (ConnectionIcon.jsx / IconPicker.jsx) is the
  // only thing that needs external hosts: <img> tags load SVGs from the
  // jsdelivr CDN, and IconPicker fetches the icon metadata JSON from
  // raw.githubusercontent.com. Both are pinned to their exact path/prefix
  // rather than whitelisting the bare host, and scoped to the directive the
  // feature actually uses (img-src for the CDN images, connect-src for the
  // metadata fetch) — neither host is needed in the other directive.
  const DASHBOARD_ICONS_CDN_PREFIX = 'https://cdn.jsdelivr.net/gh/homarr-labs/dashboard-icons/svg/'
  const DASHBOARD_ICONS_METADATA_URL = 'https://raw.githubusercontent.com/homarr-labs/dashboard-icons/main/metadata.json'

  const csp = app.isPackaged
    ? "default-src 'self' nas-stream:; " +
      // pdf.js compiles its JPX/JBIG2/ICC decoders from wasm in the worker.
      "script-src 'self' 'wasm-unsafe-eval'; " +
      "style-src 'self' 'unsafe-inline'; " +
      `img-src 'self' data: blob: nas-stream: ${DASHBOARD_ICONS_CDN_PREFIX}; ` +
      "media-src 'self' nas-stream:; " +
      // frame-src/object-src don't inherit reliably for the PDF viewer iframe,
      // so allow nas-stream: explicitly (QuickLook PDF preview).
      "frame-src 'self' nas-stream:; " +
      "object-src 'self' nas-stream:; " +
      "worker-src 'self' blob:; " +
      `connect-src 'self' nas-stream: ${DASHBOARD_ICONS_METADATA_URL}`
    : "default-src 'self' 'unsafe-inline' 'unsafe-eval' ws: nas-stream:; " +
      `img-src 'self' data: blob: nas-stream: ${DASHBOARD_ICONS_CDN_PREFIX}; ` +
      "media-src 'self' blob: nas-stream:; " +
      "frame-src 'self' nas-stream:; " +
      "object-src 'self' nas-stream:; " +
      "worker-src 'self' blob:; " +
      `connect-src 'self' nas-stream: ws: wss: ${DASHBOARD_ICONS_METADATA_URL}`

  session.defaultSession.webRequest.onHeadersReceived((details, callback) => {
    const headers = { ...details.responseHeaders }
    // Remove any existing CSP header regardless of case before injecting ours
    for (const key of Object.keys(headers)) {
      if (key.toLowerCase() === 'content-security-policy') delete headers[key]
    }
    headers['Content-Security-Policy'] = [csp]
    callback({ responseHeaders: headers })
  })

  // Register the nas-stream:// protocol before creating the window so the
  // renderer can use it as soon as it loads.
  registerNasStreamProtocol()

  createWindow()

  // Tray is optional — a missing icon asset must not crash the app
  try {
    createTray()
  } catch (err) {
    console.error('[main] Tray creation failed:', err.message)
  }

  registerIPC()
  registerUpdateIPC()
  await initAutoUpdater()

  // After the system wakes from sleep the GPU compositor can go stale,
  // leaving the window black. invalidate() forces a repaint without a full reload.
  powerMonitor.on('resume', async () => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.invalidate()
    }
    // Sleep kills the connection an upload was using without anything noticing;
    // restart it at once rather than wait for keepalives to time it out.
    const { interruptTransfer } = await import('./worker.js')
    interruptTransfer('system resumed from sleep')
  })

  // Auto-start watchers for all configured connections that have a local folder
  try {
    const { getConfig } = await import('./config.js')
    const cfg = getConfig()
    const w = watcher
    const { startable, blocked } = planLaunchWatchers(
      cfg.connections,
      cfg.stoppedWatchers,
      (folder) => existsSync(folder) && statSync(folder).isDirectory(),
    )
    for (const conn of startable) {
      w.startWatcher(
        conn.id,
        conn.localFolder,
        makeFileDetectedCallback(conn.id),
        () => sendToRenderer('watcher:status', w.listWatcherStates()),
      )
    }
    for (const entry of blocked) log('warn', describeBlockedWatcher(entry))
    sendToRenderer('watcher:status', w.listWatcherStates())

    // Kick the worker in case there are PENDING jobs left from a previous session.
    // onFileDetected only calls ensureWorkerRunning for newly detected files, so
    // jobs that were already PENDING when the app restarted would otherwise sit idle.
    const q = queue
    if (q.listJobs().some((j) => j.status === 'PENDING')) {
      const { ensureWorkerRunning } = await import('./worker.js')
      ensureWorkerRunning()
    }
  } catch { /* config not set — watchers will not auto-start */ }
})

app.on('second-instance', () => {
  if (mainWindow) {
    if (mainWindow.isMinimized()) mainWindow.restore()
    mainWindow.show()
    mainWindow.focus()
  }
})

app.on('before-quit', () => {
  flushActivity()
  for (const entry of _sftpPool.values()) {
    clearTimeout(entry.timer)
    try { entry.client.end() } catch { /* best effort */ }
  }
  _sftpPool.clear()
})

app.on('window-all-closed', () => {
  // Stay alive in the tray
})
