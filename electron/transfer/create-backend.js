// Backend factory: picks the protocol client for a connection. The clients are
// loaded on first use so an app that only ever uses one protocol never pays
// for the other.
//
// `connections` is the transfer engine's connection pool. SFTP runs every job
// of a configured connection over the one SSH connection it keeps there; SMB
// needs none (Windows caches the UNC session itself).
export async function createBackend(conn, { connections }) {
  switch (conn.type) {
    case 'sftp': {
      const { createSftpBackend } = await import('../backends/sftp.js')
      return createSftpBackend(conn.sftp, { pool: connections, key: conn.id })
    }
    case 'smb': {
      const { createSmbBackend } = await import('../backends/smb.js')
      return createSmbBackend(conn.smb)
    }
    default:
      throw new Error(`Unknown connection type: "${conn.type}"`)
  }
}
