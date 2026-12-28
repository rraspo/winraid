import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { render, screen, fireEvent, cleanup, waitFor, within } from '@testing-library/react'
import { VerifyResultDialog } from './ConnectionView'

// jsdom has no layout: this checks which groups are listed and which actions
// are offered, not how the sections paint.

beforeEach(() => {
  window.winraid = { queue: { reduceCompleted: vi.fn().mockResolvedValue({ lifetimeCompleted: 0 }) } }
})

afterEach(() => { cleanup(); delete window.winraid })

const RESULT = {
  total: 5,
  confirmed: ['ok.txt'],
  notFound: [],
  mismatched: ['short.mkv', 'empty.bin'],
  unverified: [{ file: 'locked.txt', error: 'Permission denied' }],
}

function mount(result = RESULT) {
  const onEnqueue = vi.fn().mockResolvedValue(undefined)
  const onDelete = vi.fn().mockResolvedValue({ deleted: 1, errors: [] })
  render(<VerifyResultDialog result={result} onEnqueue={onEnqueue} onDelete={onDelete} onClose={vi.fn()} />)
  return { onEnqueue, onDelete }
}

describe('VerifyResultDialog — files that are not safely on the NAS', () => {
  it('lists the files whose NAS copy differs in size, by name', () => {
    mount()
    expect(screen.getByText('short.mkv')).toBeTruthy()
    expect(screen.getByText('empty.bin')).toBeTruthy()
    expect(screen.getByText(/size differs on nas — 2 files/i)).toBeTruthy()
  })

  it('lists the files that could not be verified with the reason', () => {
    mount()
    expect(screen.getByText(/locked\.txt/)).toBeTruthy()
    expect(screen.getByText(/Permission denied/)).toBeTruthy()
  })

  it('counts them in the stat strip', () => {
    mount()
    expect(within(screen.getByRole('article', { name: 'Size differs on NAS' })).getByText('2')).toBeTruthy()
    expect(within(screen.getByRole('article', { name: 'Could not verify' })).getByText('1')).toBeTruthy()
  })

  it('never offers to delete a mismatched or unverified file', async () => {
    const { onDelete } = mount()
    // The only delete action is the confirmed group's, for exactly its files.
    const deleteButtons = screen.getAllByRole('button', { name: /delete/i })
    expect(deleteButtons).toHaveLength(1)
    fireEvent.click(deleteButtons[0])
    await waitFor(() => expect(onDelete).toHaveBeenCalledWith(['ok.txt']))
  })

  it('offers to re-upload the mismatched files', async () => {
    const { onEnqueue } = mount()
    fireEvent.click(screen.getByRole('button', { name: /re-upload 2 files/i }))
    await waitFor(() => expect(onEnqueue).toHaveBeenCalledWith(['short.mkv', 'empty.bin']))
  })

  it('does not say all files match while anything is mismatched or unverified', () => {
    mount({ total: 1, confirmed: [], notFound: [], mismatched: ['a'], unverified: [] })
    expect(screen.queryByText(/all files match/i)).toBeNull()
  })

  it('still reads a result that carries neither new group', () => {
    mount({ total: 1, confirmed: ['a.txt'], notFound: [] })
    expect(screen.getByText('a.txt')).toBeTruthy()
    expect(screen.queryByRole('article', { name: 'Size differs on NAS' })).toBeNull()
  })
})
