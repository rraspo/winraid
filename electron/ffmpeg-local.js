// Local ffmpeg for the trim fallback: when the NAS has no ffmpeg, the cut
// runs on this PC instead (download the source, stream-copy locally, upload
// the result). The binary comes from, in order: a user-located path saved in
// config, a previously downloaded copy in userData, or the system PATH.

import { spawn } from 'child_process'
import { createWriteStream, existsSync, mkdirSync, readdirSync, renameSync, rmSync } from 'fs'
import { createHash } from 'crypto'
import { join } from 'path'
import { parseFfmpegProbe, FFMPEG_WIN64_CANDIDATES, FFMPEG_WIN64_SHA256 } from './video-trim.js'

export function downloadedFfmpegPath(dataDir) {
  return join(dataDir, 'ffmpeg', 'ffmpeg.exe')
}

// Validate a candidate by running `-version`; resolves { available, version? }.
export function validateFfmpegBinary(binPath) {
  return new Promise((resolve) => {
    let out = ''
    let proc
    try {
      proc = spawn(binPath, ['-version'], { windowsHide: true })
    } catch {
      return resolve({ available: false })
    }
    proc.on('error', () => resolve({ available: false }))
    proc.stdout?.on('data', (chunk) => { out += chunk })
    proc.on('close', (code) => {
      resolve(code === 0 ? parseFfmpegProbe(out) : { available: false })
    })
  })
}

// First working binary among: saved custom path, downloaded copy, PATH.
export async function findLocalFfmpeg({ dataDir, customPath }) {
  const downloaded = downloadedFfmpegPath(dataDir)
  const candidates = [
    customPath ? { path: customPath, source: 'custom' } : null,
    { path: downloaded, source: 'downloaded' },
    { path: 'ffmpeg', source: 'path' },
  ].filter(Boolean)

  for (const candidate of candidates) {
    if (candidate.source === 'downloaded' && !existsSync(candidate.path)) continue
    const probe = await validateFfmpegBinary(candidate.path)
    if (probe.available) return { ...candidate, version: probe.version }
  }
  return null
}

// One candidate attempt: download -> verify -> extract -> validate. The
// archive's SHA-256 must equal the publisher's pinned value before anything is
// unpacked; a candidate with no pinned value is not downloaded at all.
// Extraction uses PowerShell Expand-Archive - the app ships on Windows only,
// so it is always present and saves a zip dependency. The archive and
// destination paths reach it as environment values read by a fixed command:
// the user-data path can hold any character, and none of them is ever code. `request` is electron net.request
// (injected so this module stays importable outside Electron). `signal` is
// an optional AbortSignal letting the caller cancel an in-flight download;
// on cancel this resolves { ok: false, canceled: true } so the chain knows
// to stop rather than fall through to the next candidate.
async function downloadCandidate({ url, dataDir, request, onProgress, signal, expectedSha256 }) {
  if (!expectedSha256) {
    return { ok: false, error: 'No publisher checksum is pinned for this archive, so it was not downloaded' }
  }

  const dir = join(dataDir, 'ffmpeg')
  const zipPath = join(dir, 'download.zip')
  const extractDir = join(dir, 'extract')

  let canceled = false
  let onAbort
  const hash = createHash('sha256')

  try {
    await new Promise((resolve, reject) => {
      const req = request(url)

      onAbort = () => {
        canceled = true
        req.abort()
        reject(new Error('Download canceled'))
      }
      signal?.addEventListener('abort', onAbort)

      req.on('response', (res) => {
        if (res.statusCode !== 200) return reject(new Error(`Download failed (HTTP ${res.statusCode})`))
        const total = Number(res.headers['content-length'] ?? 0)
        let received = 0
        const out = createWriteStream(zipPath)
        res.on('data', (chunk) => {
          received += chunk.length
          hash.update(chunk)
          out.write(chunk)
          if (total) onProgress?.(received / total)
        })
        res.on('end', () => out.end(resolve))
        res.on('error', reject)
        out.on('error', reject)
      })
      req.on('error', reject)
      req.end()
    })

    const actualSha256 = hash.digest('hex')
    if (actualSha256 !== expectedSha256.toLowerCase()) {
      throw new Error('Checksum mismatch: the downloaded archive is not the one the publisher released')
    }

    rmSync(extractDir, { recursive: true, force: true })
    await new Promise((resolve, reject) => {
      const proc = spawn('powershell.exe', [
        '-NoProfile', '-NonInteractive', '-Command',
        'Expand-Archive -LiteralPath $env:WINRAID_ARCHIVE -DestinationPath $env:WINRAID_DESTINATION -Force',
      ], {
        windowsHide: true,
        env: { ...process.env, WINRAID_ARCHIVE: zipPath, WINRAID_DESTINATION: extractDir },
      })
      proc.on('error', reject)
      proc.on('close', (code) => {
        code === 0 ? resolve() : reject(new Error('Could not extract the ffmpeg archive'))
      })
    })

    const root = readdirSync(extractDir).find((name) => existsSync(join(extractDir, name, 'bin', 'ffmpeg.exe')))
    if (!root) throw new Error('ffmpeg.exe not found in the downloaded archive')
    const finalPath = downloadedFfmpegPath(dataDir)
    renameSync(join(extractDir, root, 'bin', 'ffmpeg.exe'), finalPath)

    const probe = await validateFfmpegBinary(finalPath)
    if (!probe.available) throw new Error('The downloaded ffmpeg did not run')
    return { ok: true, path: finalPath, version: probe.version, source: url }
  } catch (err) {
    return canceled ? { ok: false, canceled: true } : { ok: false, error: err.message }
  } finally {
    signal?.removeEventListener('abort', onAbort)
    rmSync(zipPath, { force: true })
    rmSync(extractDir, { recursive: true, force: true })
  }
}

// Try the pinned candidate chain in order, falling through to the next
// source on any download/extract/validate failure. A cancel stops the whole
// chain immediately rather than advancing - the user asked to stop, not to
// keep trying other mirrors. Progress and the abort signal are wired fresh
// per attempt, so a failed candidate never leaves its byte count in the next
// one's reported fraction.
export async function downloadFfmpeg({ dataDir, request, onProgress, signal, checksums = FFMPEG_WIN64_SHA256, candidates = FFMPEG_WIN64_CANDIDATES }) {
  if (signal?.aborted) return { ok: false, canceled: true }

  mkdirSync(join(dataDir, 'ffmpeg'), { recursive: true })

  const errors = []
  for (const url of candidates) {
    if (signal?.aborted) return { ok: false, canceled: true }

    const result = await downloadCandidate({ url, dataDir, request, onProgress, signal, expectedSha256: checksums[url] })
    if (result.ok || result.canceled) return result
    errors.push(`${url}: ${result.error}`)
  }
  return { ok: false, error: `Every ffmpeg download source failed:\n${errors.join('\n')}` }
}
