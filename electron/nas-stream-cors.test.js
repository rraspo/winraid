import { describe, it, expect } from 'vitest'
import { NAS_STREAM_PRIVILEGES, withCors, preflightResponse } from './nas-stream-cors.js'

describe('NAS_STREAM_PRIVILEGES', () => {
  it('marks the scheme CORS-enabled so pages can read nas-stream media into a canvas or fetch', () => {
    expect(NAS_STREAM_PRIVILEGES.corsEnabled).toBe(true)
  })

  it('keeps the existing streaming privileges and does not bypass CSP', () => {
    expect(NAS_STREAM_PRIVILEGES).toMatchObject({
      standard: true,
      supportFetchAPI: true,
      stream: true,
      bypassCSP: false,
    })
  })
})

describe('withCors', () => {
  it('allows any origin, since requests carry no credentials', () => {
    const response = withCors(new Response('x', { status: 200 }))
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*')
  })

  it('exposes the range headers the PDF and video loaders read', () => {
    const response = withCors(new Response('x', { status: 206 }))
    const exposed = response.headers.get('Access-Control-Expose-Headers').split(/,\s*/)
    expect(exposed).toEqual(expect.arrayContaining(['Content-Range', 'Content-Length', 'Accept-Ranges']))
  })

  it('keeps the status and the headers already set', () => {
    const response = withCors(new Response('x', { status: 206, headers: { 'Content-Range': 'bytes 0-0/10' } }))
    expect(response.status).toBe(206)
    expect(response.headers.get('Content-Range')).toBe('bytes 0-0/10')
  })

  it('applies to error responses too, so the page can read why a load failed', () => {
    const response = withCors(new Response('File not found', { status: 404 }))
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*')
  })

  it('passes a missing response through untouched', () => {
    expect(withCors(undefined)).toBeUndefined()
  })
})

describe('preflightResponse', () => {
  it('answers a CORS preflight for ranged GETs without touching the NAS', () => {
    const response = preflightResponse()
    expect(response.status).toBe(204)
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*')
    expect(response.headers.get('Access-Control-Allow-Methods')).toMatch(/GET/)
    expect(response.headers.get('Access-Control-Allow-Headers')).toMatch(/Range/i)
  })
})
