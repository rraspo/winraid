// Backend factory: picks the protocol client for a connection. The clients are
// loaded on first use so an app that only ever uses one protocol never pays
// for the other.
export async function createBackend(conn) {
  switch (conn.type) {
    case 'sftp': {
      const { createSftpBackend } = await import('../backends/sftp.js')
      return createSftpBackend(conn.sftp)
    }
    case 'smb': {
      const { createSmbBackend } = await import('../backends/smb.js')
      return createSmbBackend(conn.smb)
    }
    default:
      throw new Error(`Unknown connection type: "${conn.type}"`)
  }
}
