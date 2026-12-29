import { contextBridge, ipcRenderer, webUtils } from 'electron'

// ---------------------------------------------------------------------------
// Helper — registers a one-way listener and returns a cleanup function.
// Usage in React:
//   useEffect(() => window.winraid.queue.onUpdated(handler), [])
//   The effect cleanup calls the returned unsubscribe fn automatically.
// ---------------------------------------------------------------------------
function on(channel, callback) {
  const wrapped = (_event, payload) => callback(payload)
  ipcRenderer.on(channel, wrapped)
  return () => ipcRenderer.removeListener(channel, wrapped)
}

// ---------------------------------------------------------------------------
// Exposed API — available on window.winraid in the renderer
// ---------------------------------------------------------------------------
contextBridge.exposeInMainWorld('winraid', {

  // -- App -----------------------------------------------------------------
  getVersion: () => ipcRenderer.invoke('app:version'),
  /** Whether WinRaid starts with Windows (boolean). */
  getAutostart: () => ipcRenderer.invoke('app:getAutostart'),
  /** Turn start-with-Windows on or off; resolves to the state actually in effect. */
  setAutostart: (enabled) => ipcRenderer.invoke('app:setAutostart', enabled),

  // -- Window controls (custom frameless title bar) -------------------------
  window: {
    /** Minimize the window. */
    minimize: () => ipcRenderer.invoke('window:minimize'),
    /** Toggle between maximized and restored. */
    toggleMaximize: () => ipcRenderer.invoke('window:toggle-maximize'),
    /** Close the window (the main process decides whether that hides to the tray or quits). */
    close: () => ipcRenderer.invoke('window:close'),
    /** Whether the window is currently maximized. */
    isMaximized: () => ipcRenderer.invoke('window:is-maximized'),
    /** Subscribe to maximize/restore changes pushed from the main process.
     *  @returns {() => void} unsubscribe */
    onMaximizedChanged: (cb) => on('window:maximized-changed', cb),
  },

  // -- File utilities ------------------------------------------------------
  /** Returns the filesystem path for a File object from drag-and-drop. */
  getPathForFile: (file) => webUtils.getPathForFile(file),

  // -- Thumbnail cache -----------------------------------------------------
  cache: {
    /** Returns the total size of the thumbnail cache in bytes. */
    thumbSize:   () => ipcRenderer.invoke('cache:thumb-size'),
    /** Delete all cached thumbnails. */
    clearThumbs: () => ipcRenderer.invoke('cache:clear-thumbs'),
    /** Invalidate the on-disk full+thumb cache for a single remote file (after a mutation). */
    invalidateFile: (connectionId, remotePath) => ipcRenderer.invoke('cache:invalidate-file', connectionId, remotePath),
    /** Cached still of a remote video: { hit: true, bytes, meta } or { hit: false }. */
    getVideoFrame: (connectionId, remotePath, modified) => ipcRenderer.invoke('cache:video-frame-get', connectionId, remotePath, modified),
    /** Store a captured WebP still plus { duration, width, height } for a remote video. */
    saveVideoFrame: (connectionId, remotePath, modified, bytes, meta) => ipcRenderer.invoke('cache:video-frame-save', connectionId, remotePath, modified, bytes, meta),
  },

  // -- Config --------------------------------------------------------------
  config: {
    /** Returns the full config object if key is omitted, or a single value. */
    get: (key) => ipcRenderer.invoke('config:get', key ?? null),
    /** Persists a single top-level key. */
    set: (key, value) => ipcRenderer.invoke('config:set', key, value),
  },

  // -- System (OS-level appearance) -----------------------------------------
  system: {
    /** Current Windows system accent color as #RRGGBB, or null off-Windows / on failure. */
    accentColor: () => ipcRenderer.invoke('system:accent-color'),
    /** Subscribe to live system accent color changes. Payload: #RRGGBB or null.
     *  @returns {() => void} unsubscribe */
    onAccentColorChanged: (cb) => on('system:accent-color-changed', cb),
  },

  // -- Native dialogs ------------------------------------------------------
  /** Opens an OS folder-picker. Resolves to the chosen path or null. */
  selectFolder: () => ipcRenderer.invoke('dialog:selectFolder'),
  /** Opens a save dialog (for files) or folder picker (for dirs). Resolves to chosen path or null. */
  selectDownloadPath: (defaultName, isDir) => ipcRenderer.invoke('dialog:select-download-path', defaultName, isDir),
  /** Pop up the native right-click image context menu (Copy image, Copy address) for a remote path. */
  showImageContextMenu: (connectionId, remotePath) => ipcRenderer.invoke('image:context-menu', connectionId, remotePath),

  // -- URL fetch (paste-from-URL flow) -------------------------------------
  url: {
    /** Fetch an http(s) URL via the main process. Returns { ok, mime, filename, bytes }. */
    fetch: (url) => ipcRenderer.invoke('url:fetch', url),
  },

  // -- Watcher -------------------------------------------------------------
  watcher: {
    /** Start the watcher for a specific connection by connectionId. */
    start:     (connectionId) => ipcRenderer.invoke('watcher:start', connectionId),
    /** Stop the watcher for a specific connection by connectionId. */
    stop:      (connectionId) => ipcRenderer.invoke('watcher:stop', connectionId),
    /** Returns the full watcher state map keyed by connectionId. */
    list:      ()             => ipcRenderer.invoke('watcher:list'),
    /** Stop all watchers and pause the worker (global kill switch). */
    pauseAll:  ()             => ipcRenderer.invoke('watcher:pause-all'),
    /** Start every connection that can be watched and resume the worker. */
    resumeAll: ()             => ipcRenderer.invoke('watcher:resume-all'),

    /**
     * Subscribe to watcher status events.
     * Payload is the full map: Record<connectionId, { watching, folder, state, file }>.
     * @param {(statuses: Record<string, { watching: boolean, folder: string|null, state: string|null, file: string|null }>) => void} cb
     * @returns {() => void} unsubscribe
     */
    onStatus: (cb) => on('watcher:status', cb),
  },

  // -- Queue ---------------------------------------------------------------
  queue: {
    /** Returns the full job list, optionally filtered by connectionId. */
    list:      (connectionId) => ipcRenderer.invoke('queue:list', connectionId),
    /** Returns persistent queue stats: { lifetimeCompleted }. */
    stats:     () => ipcRenderer.invoke('queue:stats'),
    /** Reduce the lifetime-completed counter by n (e.g. after Verify & Clean deletes confirmed copies). */
    reduceCompleted: (n) => ipcRenderer.invoke('queue:reduce-completed', n),
    /** Re-queues a job that is in ERROR state. */
    retry:     (jobId)   => ipcRenderer.invoke('queue:retry', jobId),
    /** Removes a single ERROR job permanently. */
    remove:    (jobId)   => ipcRenderer.invoke('queue:remove', jobId),
    /** Removes all DONE jobs from the persistent store. */
    clearDone:   ()      => ipcRenderer.invoke('queue:clear-done'),
    /** Removes PENDING and ERROR jobs whose source file no longer exists on disk. */
    clearStale:  ()      => ipcRenderer.invoke('queue:clear-stale'),
    /** Enqueue a batch of files (relative paths) from a local folder for a specific connection. */
    enqueueBatch: (connectionId, localFolder, relPaths) => ipcRenderer.invoke('queue:enqueue-batch', connectionId, localFolder, relPaths),
    dropUpload: (connectionId, remoteDest, localPaths) => ipcRenderer.invoke('queue:drop-upload', connectionId, remoteDest, localPaths),
    /** Cancel a PENDING job (removes it) or a TRANSFERRING job (marks it ERROR). */
    cancel: (jobId) => ipcRenderer.invoke('queue:cancel', jobId),
    /** Pause the transfer worker — no new jobs dequeued until resume. */
    pause:  () => ipcRenderer.invoke('queue:pause'),
    /** Resume the transfer worker. */
    resume: () => ipcRenderer.invoke('queue:resume'),

    /**
     * Subscribe to queue mutation events pushed from the main process.
     * Payload shape: { type: 'added'|'updated'|'retry'|'cleared'|'removed', jobId?, job? }
     * @returns {() => void} unsubscribe
     */
    onUpdated: (cb) => on('queue:updated', cb),

    /**
     * Subscribe to per-file transfer progress.
     * Payload: { jobId, percent, bytesTransferred, totalBytes }
     * @returns {() => void} unsubscribe
     */
    onProgress: (cb) => on('transfer:progress', cb),
  },

  // -- Logs ----------------------------------------------------------------
  log: {
    /** Returns the absolute path to today's log file. */
    getPath: ()       => ipcRenderer.invoke('log:get-path'),
    /** Returns the last n parsed log entries from the file. */
    tail:    (n)      => ipcRenderer.invoke('log:tail', n),
    /** Opens the log file in Explorer. */
    reveal:  ()       => ipcRenderer.invoke('log:reveal'),
    /** Truncate today's log file. */
    clear:   ()       => ipcRenderer.invoke('log:clear'),
    /** Append a renderer-side entry ({ scope, level, message, details }) to the log file. */
    write:   (entry)  => ipcRenderer.invoke('log:write', entry),
    /** Subscribe to live log entries pushed from the main process. */
    onEntry: (cb)     => on('log:entry', cb),
  },

  // -- Activity feed -------------------------------------------------------
  activity: {
    /** Most-recent-first list of up to n structured activity entries. */
    tail:    (n)      => ipcRenderer.invoke('activity:tail', n),
    /** Subscribe to live activity entries pushed from the main process. */
    onEntry: (cb)     => on('activity:entry', cb),
    /** Erase the recorded history, in memory and on disk. */
    clear:   ()       => ipcRenderer.invoke('activity:clear'),
    /** Reveal a local folder/file in the OS file manager. */
    reveal:  (path)   => ipcRenderer.invoke('activity:reveal', path),
  },

  // -- SSH utilities -------------------------------------------------------
  ssh: {
    /** Test an SFTP connection. Returns { ok: true } or { ok: false, error: string }. */
    test: (cfg) => ipcRenderer.invoke('ssh:test', cfg),
    /** Drop the pinned host key for a host, so the next connect pins afresh. */
    forgetHostKey: (host, port) => ipcRenderer.invoke('ssh:forget-host-key', host, port),
    /** Scan ~/.ssh/config (and WSL equivalents). Returns array of host entries. */
    scanConfigs: () => ipcRenderer.invoke('ssh:scan-configs'),
    /** List a remote directory. Returns { ok, entries: [{ name, type }] } or { ok: false, error }. */
    listDir: (cfg) => ipcRenderer.invoke('ssh:list-dir', cfg),
    /** Create a remote directory. Returns { ok: true } or { ok: false, error }. */
    mkdir: (cfg, dirPath) => ipcRenderer.invoke('ssh:mkdir', cfg, dirPath),
  },

  // -- Backup (NAS → local) ------------------------------------------------
  backup: {
    /** Run a backup pull. cfg = { sftp, sources, localDest }. Returns { ok, stats }. */
    run:    (cfg) => ipcRenderer.invoke('backup:run', cfg),
    /** Abort the running backup at the next file boundary. */
    cancel: ()    => ipcRenderer.invoke('backup:cancel'),
    /**
     * Subscribe to per-file progress during a backup run.
     * Payload: { file, status, stats: { files, skipped, bytes, errors[] } }
     * @returns {() => void} unsubscribe
     */
    onProgress: (cb) => on('backup:progress', cb),
  },

  // -- Updates --------------------------------------------------------------
  update: {
    /** Manually trigger an update check. Returns { ok, version? } or { ok: false, error }. */
    check:   () => ipcRenderer.invoke('update:check'),
    /** Quit and install a downloaded update. */
    install: () => ipcRenderer.invoke('update:install'),
    /** Subscribe to update status events from the main process.
     *  Payload: { status: 'checking'|'available'|'downloading'|'ready'|'up-to-date'|'error', version?, percent?, error? }
     *  @returns {() => void} unsubscribe */
    onStatus: (cb) => on('update:status', cb),
  },

  // -- What's New window ----------------------------------------------------
  whatsNew: {
    /** Open the standalone What's New window. */
    open:  () => ipcRenderer.invoke('whatsnew:open'),
    /** Close the What's New window (called from within it). */
    close: () => ipcRenderer.invoke('whatsnew:close'),
  },

  // -- Tray flyout ------------------------------------------------------------
  tray: {
    /** Opens (or reuses) the tray flyout window, positioned near the tray icon. */
    openFlyout: () => ipcRenderer.invoke('tray:open-flyout'),
    /** Shows and focuses the main window, hiding the flyout. */
    showMain:   () => ipcRenderer.invoke('tray:show-main'),
    /** Quits the app (bypasses the close-to-tray hide). */
    quit:       () => ipcRenderer.invoke('tray:quit'),
    /** Raises the main window on a connection's browse tab — the flyout's
     *  per-row "Browse" shortcut. */
    openConnection: (connectionId) => ipcRenderer.invoke('tray:open-connection', connectionId),
    /** Subscribe to the flyout being (re)shown — it stays mounted while
     *  hidden, so this is the cue to refresh state that may be stale.
     *  @returns {() => void} unsubscribe */
    onOpened: (cb) => on('tray:opened', cb),
    /** Subscribe to a connection chosen from the flyout's "Browse" shortcut.
     *  @returns {() => void} unsubscribe */
    onOpenConnection: (cb) => on('tray:open-connection', cb),
  },

  // -- Remote browser clipboard (cut/copy pointer, not the bytes) ----------
  clipboard: {
    /** Records a cut or copy pointer, replacing whatever was there. */
    set: (mode, connectionId, paths) => ipcRenderer.invoke('clipboard:set', mode, connectionId, paths),
    /** The current entry — { mode, connectionId, paths } — or null when empty. */
    get: () => ipcRenderer.invoke('clipboard:get'),
    /** Empties the clipboard. */
    clear: () => ipcRenderer.invoke('clipboard:clear'),
  },

  // -- Local filesystem ----------------------------------------------------
  local: {
    /** Wipes all contents of a folder then recreates it empty. */
    clearFolder: (path) => ipcRenderer.invoke('local:clear-folder', path),
    /** Returns true if the given local path currently exists. */
    exists: (path) => ipcRenderer.invoke('local:exists', path),
    /** Stat a local path. Returns { ok, exists, size?, mtime?, isDirectory? }. */
    stat: (path) => ipcRenderer.invoke('local:stat', path),
    /** Reveal a local folder/file in the OS file manager. */
    reveal: (path) => ipcRenderer.invoke('local:reveal', path),
  },

  // -- Downloads (background jobs, see electron/downloads.js) -------------
  downloads: {
    /** Start a job for items [{ remotePath, localPath, isDir }]. Returns { ok, id } at once. */
    start: (connectionId, items, destination) => ipcRenderer.invoke('downloads:start', connectionId, items, destination),
    /** Stop a running job mid-file; the partial file is removed. */
    cancel: (id) => ipcRenderer.invoke('downloads:cancel', id),
    /** Forget a finished job. */
    dismiss: (id) => ipcRenderer.invoke('downloads:dismiss', id),
    /** Snapshots of every job not yet dismissed. */
    list: () => ipcRenderer.invoke('downloads:list'),
    /** Subscribe to job snapshots: { id, connectionId, label, destination, state, filesDone, filesTotal, bytesDone, bytesTotal, currentFile, error }. */
    onUpdate: (cb) => on('downloads:update', cb),
  },

  // -- Remote browser ------------------------------------------------------
  remote: {
    /** List a remote directory via SFTP (pooled connection). */
    list: (connectionId, path) => ipcRenderer.invoke('remote:list', connectionId, path),
    /** Fetch full directory tree via SSH exec find. Returns { ok, dirMap: Record<path, entry[]> } or { ok: false, error }. */
    tree: (connectionId, rootPath) => ipcRenderer.invoke('remote:tree', connectionId, rootPath),
    /** Recursively create local directories mirroring a remote folder structure. */
    checkout: (connectionId, remotePath, localRoot) =>
      ipcRenderer.invoke('remote:checkout', connectionId, remotePath, localRoot),
    /** Read a remote file as UTF-8 text. */
    readFile: (connectionId, path) => ipcRenderer.invoke('remote:read-file', connectionId, path),
    /** Write UTF-8 text content to a remote file. */
    writeFile: (connectionId, path, content) => ipcRenderer.invoke('remote:write-file', connectionId, path, content),
    /** Write binary content (ArrayBuffer/Uint8Array/Buffer) to a remote file. opts.atomic uses tmp+rename for overwrite safety. */
    writeFileBinary: (connectionId, path, data, opts) => ipcRenderer.invoke('remote:write-file-binary', connectionId, path, data, opts),
    /** Move a remote file or directory tree into the connection's trash, or delete it for good when none is configured. */
    delete: (connectionId, path, isDir) => ipcRenderer.invoke('remote:delete', connectionId, path, isDir),
    /** Check a candidate trash folder before it is saved. Returns { ok } or { ok: false, error }. */
    trashCheck: (connectionId, folder) => ipcRenderer.invoke('remote:trashCheck', connectionId, folder),
    /** List the connection's trash. Returns { ok, entries: [{ id, originalPath, name, deletedAt, size, isDir, restorable }] }. */
    trashList: (connectionId) => ipcRenderer.invoke('remote:trashList', connectionId),
    /** Restore a trash entry. Returns { ok, restoredPath, renamed } — renamed when the original name was taken. */
    trashRestore: (connectionId, entryId) => ipcRenderer.invoke('remote:trashRestore', connectionId, entryId),
    /** Permanently delete one trash entry, or all of them when entryId is omitted. Returns { ok, purged }. */
    trashPurge: (connectionId, entryId) => ipcRenderer.invoke('remote:trashPurge', connectionId, entryId),
    /** Move / rename a remote path (SSH mv, SFTP rename fallback). */
    move: (connectionId, src, dst) => ipcRenderer.invoke('remote:move', connectionId, src, dst),
    /** Copy a remote path server-side (SSH `cp -r`). No SFTP fallback exists — fails when the connection cannot exec. */
    copy: (connectionId, src, dst) => ipcRenderer.invoke('remote:copy', connectionId, src, dst),
    /** Whether this connection can run server-side commands at all. Returns { ok, capable: true | false | null }, null meaning not yet probed. */
    execCapable: (connectionId) => ipcRenderer.invoke('remote:exec-capable', connectionId),
    /** Create a remote directory. */
    mkdir: (connectionId, path) => ipcRenderer.invoke('remote:mkdir', connectionId, path),
    /** Walk localFolder, stat each file against remote. No deletion — check only. */
    verifyClean: (connectionId, localFolder) => ipcRenderer.invoke('remote:verify-clean', connectionId, localFolder),
    /** Delete a list of local files (by relative path) inside localFolder. */
    verifyDelete: (localFolder, relPaths) => ipcRenderer.invoke('remote:verify-delete', localFolder, relPaths),
    /** Get filesystem disk usage stats for a remote connection. Returns { ok, total, used, free } in bytes. */
    diskUsage: (connectionId) => ipcRenderer.invoke('remote:disk-usage', connectionId),
    /** Stat a single remote entry for its own attributes (never follows a symlink).
     *  Returns { ok, mode, owner, group, created, isSymlink, symlinkTarget } or { ok: false, error }. */
    entryInfo: (connectionId, path) => ipcRenderer.invoke('remote:entry-info', connectionId, path),
    /** Start a recursive folder-size scan. Results stream via size:* push events. */
    sizeScan:   (connectionId) => ipcRenderer.invoke('remote:size-scan', connectionId),
    /** Cancel an in-progress size scan. */
    sizeCancel: (connectionId) => ipcRenderer.invoke('remote:size-cancel', connectionId),
    /** On-demand subtree scan — populates a single subtree without resetting
     *  the existing scan or tree. size:level events still come through and
     *  the renderer merges them by parentPath. */
    sizeScanSubtree: (connectionId, subRoot) =>
      ipcRenderer.invoke('remote:size-scan-subtree', connectionId, subRoot),
    /** Subscribe to scan progress ticks. Payload: { connectionId, path, count, elapsedMs } */
    onSizeProgress: (cb) => on('size:progress', cb),
    /** Subscribe to per-level scan results. Payload: { connectionId, parentPath, entries: [{name,path,sizeKb}] } */
    onSizeLevel: (cb) => on('size:level', cb),
    /** Subscribe to scan-complete event. Payload: { connectionId, totalFolders, elapsedMs } */
    onSizeDone:  (cb) => on('size:done', cb),
    /** Subscribe to scan error event. Payload: { connectionId, error } */
    onSizeError: (cb) => on('size:error', cb),
    /** Load persisted scan result for a connection. Returns { tree, scanMeta } or null. */
    sizeLoadCache: (connectionId) => ipcRenderer.invoke('size:load-cache', connectionId),
    /** Persist scan result for a connection. */
    sizeSaveCache: (connectionId, data) => ipcRenderer.invoke('size:save-cache', connectionId, data),
    /** Start a media scan (BFS walk for images+videos). Results stream via media:* push events. */
    mediaScan:   (connectionId, path, opts) => ipcRenderer.invoke('remote:media-scan', connectionId, path, opts),
    /** Cancel an in-progress media scan. */
    mediaCancel: (connectionId) => ipcRenderer.invoke('remote:media-cancel', connectionId),
    /** Subscribe to media files found. Payload: { files: [{ path, size, mtime, type }] } */
    onMediaFound: (cb) => on('media:found', cb),
    /** Subscribe to scan-complete event. Payload: { totalMatches, durationMs } */
    onMediaDone:  (cb) => on('media:done', cb),
    /** Subscribe to per-directory scan errors (non-fatal). Payload: { path, code, msg } */
    onMediaError: (cb) => on('media:error', cb),
    /** Trim a video on the NAS via ffmpeg stream-copy. start/end in seconds. */
    trimVideo: (connId, opts) => ipcRenderer.invoke('remote:trim-video', connId, opts),
    videoFrameRate: (connId, remotePath) => ipcRenderer.invoke('remote:video-frame-rate', connId, remotePath),
    /** Which codecs a video holds and whether the webview plays them: { ok, status, codec }. */
    mediaPlayability: (connId, remotePath) => ipcRenderer.invoke('remote:media-playability', connId, remotePath),
    /** Stop the trim, rotate or crop running on a file. */
    cancelEdit: (connId, remotePath) => ipcRenderer.invoke('remote:edit-cancel', connId, remotePath),
    /** Subscribe to edit progress. Payload: { connectionId, path, phase, fraction } */
    onEditProgress: (cb) => on('edit:progress', cb),
    /** Rotate a video losslessly on the NAS. degrees is a relative clockwise delta: 90 | 180 | 270. */
    rotateVideo: (connId, opts) => ipcRenderer.invoke('remote:rotate-video', connId, opts),
    /** Crop a video spatially on the NAS via ffmpeg re-encode. rect is { x, y, width, height } in source pixels. */
    cropVideo: (connId, opts) => ipcRenderer.invoke('remote:crop-video', connId, opts),
    /** Where a trim can run: { mode: 'server' | 'local' | 'none' }. Cached probes. */
    trimCapability: (connId) => ipcRenderer.invoke('trim:capability', connId),
    /** One-time download of a static ffmpeg for local trims. */
    downloadFfmpeg: () => ipcRenderer.invoke('trim:download-ffmpeg'),
    /** Abort an in-flight ffmpeg download started by downloadFfmpeg. */
    cancelFfmpegDownload: () => ipcRenderer.invoke('trim:cancel-ffmpeg-download'),
    /** Subscribe to ffmpeg download progress (0..1). Returns unsubscribe. */
    onFfmpegDownloadProgress: (cb) => on('trim:download-progress', cb),
    /** Native picker for an existing ffmpeg.exe; validated and remembered. */
    locateFfmpeg: () => ipcRenderer.invoke('trim:locate-ffmpeg'),
  },
})
