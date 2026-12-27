import { readFileSync, readdirSync } from 'fs'
import { join } from 'path'

// electron-builder packs every runtime "dependencies" entry into the installer's
// node_modules, while Vite already bundles whatever the renderer imports. A
// renderer-only library listed as a runtime dependency therefore ships twice,
// along with its optional native extras (pdfjs-dist drags in a ~37 MB canvas
// binary the app never uses). Only packages the main process or preload import
// at runtime belong in "dependencies".

const root = join(import.meta.dirname, '..')

function mainProcessImports() {
  const sources = readdirSync(join(root, 'electron'), { recursive: true })
    .filter((file) => file.endsWith('.js') && !file.endsWith('.test.js'))
  const packages = new Set()
  const importPattern = /(?:from\s+|import\s*\(\s*)['"]([^'"./][^'"]*)['"]/g
  for (const file of sources) {
    const text = readFileSync(join(root, 'electron', file), 'utf8')
    for (const match of text.matchAll(importPattern)) {
      const specifier = match[1]
      if (specifier.startsWith('node:')) continue
      const name = specifier.startsWith('@')
        ? specifier.split('/').slice(0, 2).join('/')
        : specifier.split('/')[0]
      packages.add(name)
    }
  }
  return packages
}

describe('installer dependencies', () => {
  it('lists only packages the main process or preload imports at runtime', () => {
    const manifest = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
    const imported = mainProcessImports()
    const rendererOnly = Object.keys(manifest.dependencies ?? {}).filter((name) => !imported.has(name))
    expect(rendererOnly).toEqual([])
  })
})
