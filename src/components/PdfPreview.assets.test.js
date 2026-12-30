import { describe, it, expect } from 'vitest'
import { readFileSync } from 'fs'
import { resolve } from 'path'

const read = (relative) => readFileSync(resolve(import.meta.dirname, '../..', relative), 'utf8')

// pdf.js fetches its fonts/cmaps/wasm at run time, so the renderer build must
// ship them and the packaged CSP must let the worker run the wasm decoders.
describe('pdf.js assets in the build', () => {
  it('registers the asset plugin in the renderer build', () => {
    const config = read('vite.tauri.config.js')
    expect(config).toContain('pdfjsAssets')
    expect(config).toMatch(/plugins:\s*\[react\(\),\s*pdfjsAssets\(\)\]/)
  })

  it('allows wasm compilation in the CSP', () => {
    const scriptSrc = /script-src\s+([^;]*);/.exec(read('index.html'))[1]
    expect(scriptSrc).toMatch(/'wasm-unsafe-eval'|'unsafe-eval'/)
  })
})
