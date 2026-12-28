// Renderer-only Vite build for the Tauri shell. Same src/, index.html, alias
// and plugins as the renderer section of electron.vite.config.js; only the
// output folder, the dev-server address and the CSP differ.
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { fileURLToPath } from 'url'
import { dirname, resolve } from 'path'
import { pdfjsAssets } from './scripts/pdfjsAssetsPlugin.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

// Tauri's invoke() reaches the backend over ipc: / http://ipc.localhost, which
// the Electron CSP in index.html does not list under connect-src. WebView2
// serves the nas-stream protocol from http://nas-stream.localhost, so every
// directive that lists the Electron scheme lists that origin too.
const NAS_STREAM_ORIGIN = 'http://nas-stream.localhost'

function tauriCsp() {
  return {
    name: 'winraid-tauri-csp',
    transformIndexHtml(html) {
      const widened = html
        .replace(/connect-src 'self' nas-stream:;/, `connect-src 'self' nas-stream: ${NAS_STREAM_ORIGIN} ipc: http://ipc.localhost;`)
        .replace(/(img-src|media-src|frame-src|object-src)(\s+[^;]*?) nas-stream:;/g, `$1$2 nas-stream: ${NAS_STREAM_ORIGIN};`)
      if (!widened.includes(`connect-src 'self' nas-stream: ${NAS_STREAM_ORIGIN}`)) {
        throw new Error('[tauri] connect-src not found in index.html CSP')
      }
      return widened
    },
  }
}

export default defineConfig({
  root: __dirname,
  base: './',
  clearScreen: false,
  plugins: [react(), pdfjsAssets(), tauriCsp()],
  build: {
    outDir: 'out/renderer-tauri',
    emptyOutDir: true,
    rollupOptions: {
      input: { index: resolve(__dirname, 'index.html') },
    },
  },
  resolve: {
    alias: { '@': resolve(__dirname, 'src') },
  },
  server: {
    port: 5173,
    strictPort: true,
  },
})
