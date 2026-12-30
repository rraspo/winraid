import { useEffect } from 'react'

// The native image menu's Download item arrives as an event. Whoever hosts
// the open preview answers it, and only for its own connection; `enabled`
// must be true for exactly one host at a time so no two views each open a
// Save dialog. `onDownload(remotePath, name)` runs the host's download flow.
export function useImageDownloadRequest({ enabled, connectionId, onDownload }) {
  useEffect(() => {
    if (!enabled || !connectionId) return undefined
    return window.winraid?.onImageDownloadRequested?.((request) => {
      const { connectionId: requested, remotePath } = request ?? {}
      if (requested !== connectionId || typeof remotePath !== 'string') return undefined
      return onDownload(remotePath, remotePath.split('/').pop())
    })
  }, [enabled, connectionId, onDownload])
}
