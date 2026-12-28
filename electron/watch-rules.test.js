import { describe, it, expect } from 'vitest'
import { isIgnoredName, isExtensionBlocked } from './watch-rules.js'

describe('isIgnoredName', () => {
  it('ignores dotfiles and dot-folders', () => {
    expect(isIgnoredName('.hidden')).toBe(true)
    expect(isIgnoredName('.git')).toBe(true)
    expect(isIgnoredName('.')).toBe(true)
  })

  it('ignores names ending in .tmp or .part', () => {
    expect(isIgnoredName('movie.mkv.tmp')).toBe(true)
    expect(isIgnoredName('movie.mkv.part')).toBe(true)
    expect(isIgnoredName('.tmp')).toBe(true)
  })

  it('keeps ordinary names, including ones that only contain those words', () => {
    expect(isIgnoredName('movie.mkv')).toBe(false)
    expect(isIgnoredName('a.tmp.mkv')).toBe(false)
    expect(isIgnoredName('notes.partial')).toBe(false)
    expect(isIgnoredName('tmp')).toBe(false)
    expect(isIgnoredName('part')).toBe(false)
    expect(isIgnoredName('Season 1')).toBe(false)
  })

  it('matches the suffixes case-sensitively', () => {
    expect(isIgnoredName('movie.TMP')).toBe(false)
    expect(isIgnoredName('movie.Part')).toBe(false)
  })
})

describe('isExtensionBlocked', () => {
  it('blocks nothing when neither list is set or both are empty', () => {
    expect(isExtensionBlocked('/home/user/Videos/a.exe', {})).toBe(false)
    expect(isExtensionBlocked('/home/user/Videos/a.exe', { extensions: [], ignoredExtensions: [] })).toBe(false)
  })

  it('treats a non-empty extensions list as an allow list', () => {
    const conn = { extensions: ['.mkv', '.mp4'] }
    expect(isExtensionBlocked('/home/user/Videos/a.mkv', conn)).toBe(false)
    expect(isExtensionBlocked('/home/user/Videos/a.exe', conn)).toBe(true)
  })

  it('blocks anything in ignoredExtensions', () => {
    const conn = { ignoredExtensions: ['.crdownload'] }
    expect(isExtensionBlocked('/home/user/Downloads/a.crdownload', conn)).toBe(true)
    expect(isExtensionBlocked('/home/user/Downloads/a.mkv', conn)).toBe(false)
  })

  it('applies ignoredExtensions after the allow list, so it wins', () => {
    const conn = { extensions: ['.mkv'], ignoredExtensions: ['.mkv'] }
    expect(isExtensionBlocked('/home/user/Videos/a.mkv', conn)).toBe(true)
  })

  it('lower-cases the file extension but compares the lists as stored', () => {
    expect(isExtensionBlocked('/home/user/Videos/A.MKV', { extensions: ['.mkv'] })).toBe(false)
    expect(isExtensionBlocked('/home/user/Videos/a.mkv', { extensions: ['.MKV'] })).toBe(true)
  })

  it('uses only the last extension', () => {
    expect(isExtensionBlocked('/home/user/Videos/a.tar.gz', { extensions: ['.tar.gz'] })).toBe(true)
    expect(isExtensionBlocked('/home/user/Videos/a.tar.gz', { extensions: ['.gz'] })).toBe(false)
  })

  it('gives a file with no extension the empty extension: blocked by any allow list unless it lists ""', () => {
    expect(isExtensionBlocked('/home/user/Videos/README', { extensions: ['.mkv'] })).toBe(true)
    expect(isExtensionBlocked('/home/user/Videos/README', { extensions: [''] })).toBe(false)
    expect(isExtensionBlocked('/home/user/Videos/README', { ignoredExtensions: ['.mkv'] })).toBe(false)
  })
})
