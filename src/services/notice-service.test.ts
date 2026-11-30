import { afterEach, describe, expect, it } from 'vitest'

import {
  boundNoticeText,
  errorDetail,
  getSnapshotNotices,
  hideNotice,
  showNotice,
} from './notice-service'

afterEach(() => {
  for (const notice of getSnapshotNotices()) hideNotice(notice.id)
})

describe('notice display content', () => {
  it('bounds text by Unicode code points without splitting a cat', () => {
    const limit = '🐱'.repeat(500)
    expect(boundNoticeText(limit)).toBe(limit)
    expect(boundNoticeText(`${limit}!`)).toBe(`${limit}…`)
    expect(boundNoticeText(`${'🐱'.repeat(499)} !`)).toBe(
      `${'🐱'.repeat(499)}…`,
    )
  })

  it('extracts a readable fallback from errors, object messages and circular values', () => {
    const circular: { self?: unknown } = {}
    circular.self = circular
    expect(errorDetail(new Error('details'))).toBe('details')
    expect(errorDetail({ message: 'fallback' })).toBe('fallback')
    expect(errorDetail(circular)).toBe('[object Object]')
    expect(errorDetail(false)).toBe('false')
    expect(errorDetail(undefined)).toBe('')
  })

  it('shows a literal string prefix with readable raw error details', () => {
    const id = showNotice.info('Could not proceed', new Error('details'), 0)
    expect(
      getSnapshotNotices().find((notice) => notice.id === id)?.i18n,
    ).toEqual({
      key: 'shared.feedback.notices.prefixedRaw',
      params: { prefix: 'Could not proceed', message: 'details' },
    })
  })

  it('prefers a mapped command failure over a translation key naming the operation', () => {
    const id = showNotice.info(
      'settings.feedback.errors.clash.configUpdateFailed',
      { code: 'CORE_START_FAILED', detail: '  details  ' },
      0,
    )
    expect(
      getSnapshotNotices().find((notice) => notice.id === id)?.i18n,
    ).toEqual({
      key: 'shared.feedback.notices.prefixedRaw',
      params: {
        prefixKey: 'settings.feedback.errors.clash.startFailed',
        message: 'details',
      },
    })
  })
})
