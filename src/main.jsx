import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import WhatsNew from './views/WhatsNew'
import TrayFlyout from './views/TrayFlyout'
import { installTauriApi } from './platform/tauriApi'
import './styles/global.css'

// The What's New window and the tray flyout load the same bundle with a
// #whatsnew / #tray hash so each renders only that view — a real separate
// OS window, not a renderer modal.
const isWhatsNew = window.location.hash === '#whatsnew'
const isTray = window.location.hash === '#tray'

async function boot() {
  // Install the window.winraid shim before anything renders. It does nothing
  // outside a Tauri webview (the preview harness brings its own bridge).
  await installTauriApi()

  ReactDOM.createRoot(document.getElementById('root')).render(
    <React.StrictMode>
      {isWhatsNew ? <WhatsNew /> : isTray ? <TrayFlyout /> : <App />}
    </React.StrictMode>
  )
}

boot()
