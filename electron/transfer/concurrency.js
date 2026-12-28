// How many transfers run at once (the transferConcurrency setting).
//
// The cap stays below OpenSSH's default of 10 sessions per connection
// (MaxSessions): every running job holds one SFTP channel on its configured
// connection's single SSH connection, and a server that refuses a channel
// fails the job with "Channel open failure". 1 stays available for slow links.

export const DEFAULT_TRANSFER_CONCURRENCY = 4
export const MAX_TRANSFER_CONCURRENCY = 8

/** The setting as a whole number of transfers, 1..8; anything not a number is the default. */
export function transferConcurrency(setting) {
  if (typeof setting !== 'number' || Number.isNaN(setting)) return DEFAULT_TRANSFER_CONCURRENCY
  return Math.min(MAX_TRANSFER_CONCURRENCY, Math.max(1, Math.floor(setting)))
}
