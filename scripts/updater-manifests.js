// Writes the two update feeds a release publishes next to the installer:
//   latest.json  the Tauri updater's feed (installed 4.x builds read it; the
//                installer's minisign signature travels inside it)
//   latest.yml   the electron-updater feed (installed 3.x builds read it; it
//                carries the installer's sha512 and size, which that updater
//                checks before it runs the file)
// Both name the installer the way users already know it, WinRaid-Setup-X.Y.Z.exe.
//
// Usage: node scripts/updater-manifests.js <tag> <installer> <notes-file> <out-dir> [repo]
// The installer's detached signature is read from "<installer>.sig".

const { createHash } = require('crypto')
const fs = require('fs')
const path = require('path')

const DEFAULT_REPO = 'rraspo/winraid'

function installerFileName(version) {
  return `WinRaid-Setup-${version}.exe`
}

function buildLatestJson({ version, repo = DEFAULT_REPO, notes, pubDate, signature }) {
  if (typeof signature !== 'string' || signature.trim() === '') {
    throw new Error('latest.json needs the installer signature; refusing to describe an unsigned update')
  }
  return {
    version,
    notes,
    pub_date: pubDate,
    platforms: {
      'windows-x86_64': {
        signature: signature.trim(),
        url: `https://github.com/${repo}/releases/download/v${version}/${installerFileName(version)}`,
      },
    },
  }
}

function buildLatestYml({ version, pubDate, sha512, size }) {
  if (!sha512) throw new Error('latest.yml needs the installer sha512')
  if (!Number.isInteger(size) || size <= 0) throw new Error('latest.yml needs the installer size in bytes')
  const file = installerFileName(version)
  return [
    `version: ${version}`,
    'files:',
    `  - url: ${file}`,
    `    sha512: ${sha512}`,
    `    size: ${size}`,
    `path: ${file}`,
    `sha512: ${sha512}`,
    `releaseDate: '${pubDate}'`,
    '',
  ].join('\n')
}

function writeManifests({ version, repo, notes, pubDate, installer, outDir }) {
  const bytes = fs.readFileSync(installer)
  const signature = fs.readFileSync(`${installer}.sig`, 'utf8')
  const sha512 = createHash('sha512').update(bytes).digest('base64')

  const json = buildLatestJson({ version, repo, notes, pubDate, signature })
  const yml = buildLatestYml({ version, pubDate, sha512, size: bytes.length })
  fs.writeFileSync(path.join(outDir, 'latest.json'), JSON.stringify(json, null, 2) + '\n')
  fs.writeFileSync(path.join(outDir, 'latest.yml'), yml)
}

module.exports = { installerFileName, buildLatestJson, buildLatestYml, writeManifests }

if (require.main === module) {
  const [tag, installer, notesFile, outDir, repo] = process.argv.slice(2)
  if (!/^v\d+\.\d+\.\d+$/.test(tag || '') || !installer || !notesFile || !outDir) {
    console.error('usage: node scripts/updater-manifests.js <vX.Y.Z> <installer> <notes-file> <out-dir> [owner/repo]')
    process.exit(1)
  }
  writeManifests({
    version: tag.slice(1),
    repo,
    notes: fs.readFileSync(notesFile, 'utf8'),
    pubDate: new Date().toISOString(),
    installer,
    outDir,
  })
}
