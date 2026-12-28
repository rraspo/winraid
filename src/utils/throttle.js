// Runs `fn` at most once per `intervalMs`: the first call after a quiet spell
// at once, any later calls in a single run when the interval ends.
// cancel() drops a pending run.
export function throttle(fn, intervalMs) {
  let timer = null
  let lastRunAt = -Infinity
  const run = () => {
    timer = null
    lastRunAt = Date.now()
    fn()
  }
  const call = () => {
    if (timer !== null) return
    const wait = lastRunAt + intervalMs - Date.now()
    if (wait <= 0) run()
    else timer = setTimeout(run, wait)
  }
  call.cancel = () => {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }
  return call
}
