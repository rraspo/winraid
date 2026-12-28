import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { renderHook } from '@testing-library/react'
import { createWinraidMock } from '../__mocks__/winraid'
import { useQueueChanges } from './useQueueChanges'

describe('useQueueChanges', () => {
  let emit

  beforeEach(() => {
    vi.useFakeTimers()
    window.winraid = createWinraidMock()
    window.winraid.queue.onUpdated = vi.fn((listener) => { emit = listener; return vi.fn() })
  })

  afterEach(() => {
    vi.useRealTimers()
    delete window.winraid
  })

  it('reacts to the first change at once', () => {
    const onChange = vi.fn()
    renderHook(() => useQueueChanges(onChange, 250))

    emit({ type: 'updated', job: { id: 'a' } })

    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('folds a burst of changes into one more call when the interval ends', () => {
    const onChange = vi.fn()
    renderHook(() => useQueueChanges(onChange, 250))

    for (let index = 0; index < 100; index++) emit({ type: 'updated', job: { id: `j${index}` } })
    expect(onChange).toHaveBeenCalledTimes(1)

    vi.advanceTimersByTime(250)
    expect(onChange).toHaveBeenCalledTimes(2)
    vi.advanceTimersByTime(1000)
    expect(onChange).toHaveBeenCalledTimes(2)
  })

  it('stops listening and drops a pending call on unmount', () => {
    const onChange = vi.fn()
    const { unmount } = renderHook(() => useQueueChanges(onChange, 250))
    emit({ type: 'updated' })
    emit({ type: 'updated' })

    unmount()
    vi.advanceTimersByTime(1000)

    expect(onChange).toHaveBeenCalledTimes(1)
    expect(window.winraid.queue.onUpdated.mock.results[0].value).toHaveBeenCalled()
  })
})
