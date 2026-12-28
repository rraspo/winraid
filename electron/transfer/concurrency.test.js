// @vitest-environment node
import { describe, it, expect } from 'vitest'
import { transferConcurrency, DEFAULT_TRANSFER_CONCURRENCY, MAX_TRANSFER_CONCURRENCY } from './concurrency.js'

describe('transferConcurrency', () => {
  it('defaults to 4 and caps at 8', () => {
    expect(DEFAULT_TRANSFER_CONCURRENCY).toBe(4)
    expect(MAX_TRANSFER_CONCURRENCY).toBe(8)
  })

  it.each([
    [1, 1], [4, 4], [8, 8], [9, 8], [Infinity, 8], [0, 1], [-2, 1], [-Infinity, 1], [2.9, 2],
  ])('clamps %s to %s', (setting, expected) => {
    expect(transferConcurrency(setting)).toBe(expected)
  })

  it.each([[undefined], [null], ['3'], ['many'], [NaN], [{}]])('treats %s as the default', (setting) => {
    expect(transferConcurrency(setting)).toBe(4)
  })
})
