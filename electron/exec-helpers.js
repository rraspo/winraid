function abortError() {
  return Object.assign(new Error('Canceled'), { name: 'AbortError' })
}

// Runs a command over an SSH client with a hard timeout. An aborting `signal`
// closes the channel and rejects with an AbortError.
export function execWithTimeout(client, cmd, timeoutMs, signal) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) return reject(abortError())
    client.exec(cmd, (err, stream) => {
      if (err) return reject(err)

      let stdout = ''
      let stderr = ''
      let settled = false
      let timer = null

      const settle = (code, error) => {
        if (settled) return
        settled = true
        clearTimeout(timer)
        signal?.removeEventListener('abort', onAbort)
        if (error) return reject(error)
        resolve({ code, stdout, stderr })
      }

      const onAbort = () => {
        settle(null, abortError())
        stream.destroy()
      }
      signal?.addEventListener('abort', onAbort, { once: true })

      stream.on('data', (chunk) => { stdout += chunk.toString() })
      stream.stderr.on('data', (chunk) => { stderr += chunk.toString() })
      stream.on('close', (code) => settle(code, null))

      timer = setTimeout(() => {
        settle(null, new Error(`SSH exec timed out after ${timeoutMs}ms: ${cmd}`))
        stream.destroy()
      }, timeoutMs)
    })
  })
}
