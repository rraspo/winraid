import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import WhatsNew from './views/WhatsNew'
import TrayFlyout from './views/TrayFlyout'
import './styles/global.css'

// The What's New window and the tray flyout load the same bundle with a
// #whatsnew / #tray hash so each renders only that view — a real separate
// OS window, not a renderer modal.
const isWhatsNew = window.location.hash === '#whatsnew'
const isTray = window.location.hash === '#tray'

async function boot() {
  // Under Tauri there is no preload script: install the window.winraid shim
  // before anything renders. Electron already has it, so nothing loads there.
  if (window.__TAURI_INTERNALS__) {
    const { installTauriApi } = await import('./platform/tauriApi')
    await installTauriApi()
  }

  ReactDOM.createRoot(document.getElementById('root')).render(
    <React.StrictMode>
      {isWhatsNew ? <WhatsNew /> : isTray ? <TrayFlyout /> : <App />}
    </React.StrictMode>
  )
}

boot()
