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
// the Electron CSP in index.html does not list under connect-src.
function tauriCsp() {
  return {
    name: 'winraid-tauri-csp',
    transformIndexHtml(html) {
      const widened = html.replace(
        /connect-src 'self' nas-stream:;/,
        "connect-src 'self' nas-stream: ipc: http://ipc.localhost;",
      )
      if (widened === html) throw new Error('[tauri] connect-src not found in index.html CSP')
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
