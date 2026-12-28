import { useEffect, useRef } from 'react'
import { throttle } from '../utils/throttle'

// How often a view re-reads the whole queue while it keeps changing. A busy
// queue sends many changes a second, and every re-read makes the main process
// serialise the full job list, which slows the transfers themselves.
export const QUEUE_REFRESH_MS = 250

// Calls `onChange` when the transfer queue changes, at most once per
// `intervalMs` (the first change at once, the rest folded into one call).
export function useQueueChanges(onChange, intervalMs = QUEUE_REFRESH_MS) {
  const onChangeRef = useRef(onChange)
  onChangeRef.current = onChange

  useEffect(() => {
    const changed = throttle(() => onChangeRef.current(), intervalMs)
    const unsubscribe = window.winraid?.queue.onUpdated(changed)
    return () => {
      unsubscribe?.()
      changed.cancel()
    }
  }, [intervalMs])
}
