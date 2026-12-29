// Start-with-Windows login item. Kept out of main.js so the decisions are testable.

/** Launch argument that makes the app start hidden in the tray; shared by the login item and the startup check. */
export const START_HIDDEN_ARG = '--minimized'

/** True when the process was launched with the start-hidden argument. */
export function startsHidden(argv) {
  return Array.isArray(argv) && argv.includes(START_HIDDEN_ARG)
}

/** Whether this build is registered to start with Windows. */
export function getAutostart(app) {
  return app.getLoginItemSettings({ args: [START_HIDDEN_ARG] }).openAtLogin === true
}

/** Registers or removes the login item and returns the state the system reports afterwards. */
export function setAutostart(app, enabled) {
  app.setLoginItemSettings({ openAtLogin: Boolean(enabled), args: [START_HIDDEN_ARG] })
  return getAutostart(app)
}
