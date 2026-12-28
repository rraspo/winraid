// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { electronPlayabilityReply } from './media-replies.js'

describe('Electron media replies', () => {
  it('gives no playability verdict, so the player decides', () => {
    expect(electronPlayabilityReply()).toEqual({ ok: true, status: 'unknown' })
  })
})
