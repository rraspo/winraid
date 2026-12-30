// Renderer-only Vite build: the bundle the Tauri shell embeds (frontendDist in
// src-tauri/tauri.conf.json) and the dev server it loads (devUrl).
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import { fileURLToPath } from 'url'
import { dirname, resolve } from 'path'
import { pdfjsAssets } from './scripts/pdfjsAssetsPlugin.js'

const __dirname = dirname(fileURLToPath(import.meta.url))

export default defineConfig({
  root: __dirname,
  base: './',
  clearScreen: false,
  plugins: [react(), pdfjsAssets()],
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
