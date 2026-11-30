import type { ReactNode } from 'react'

import type { FailedOperation, SidecarFailureSnapshot } from '@/services/cmds'

import {
  isCommandFailure,
  normalizeNoticeMessage,
  type NoticeContent,
  type NoticeExtra,
  type NoticeTranslationDescriptor,
  parseNoticeExtras,
} from './notice-content'

export { boundNoticeText, errorDetail } from './notice-content'

type NoticeType = 'success' | 'error' | 'info' | 'warning'

interface NoticeItem {
  readonly id: number
  readonly type: NoticeType
  readonly duration: number
  readonly message?: ReactNode
  readonly i18n?: NoticeTranslationDescriptor
  readonly code?: string
  readonly operation?: FailedOperation
  timerId?: ReturnType<typeof setTimeout>
}

const CODES_A_DIALOG_REPORTS = new Set<string>([
  'SYSPROXY_PRIVILEGE_REQUIRED',
  'SYSPROXY_SIDECAR_WHILE_SERVICE_READY',
])

const isReportedByDialog = (code: string | undefined): boolean =>
  code !== undefined && CODES_A_DIALOG_REPORTS.has(code)

type NoticeShortcut = (
  message: NoticeContent,
  ...extras: NoticeExtra[]
) => number

type ShowNotice = ((
  type: NoticeType,
  message: NoticeContent,
  ...extras: NoticeExtra[]
) => number) & {
  success: NoticeShortcut
  error: NoticeShortcut
  info: NoticeShortcut
  warning: NoticeShortcut
}

type NoticeSubscriber = () => void

const DEFAULT_DURATIONS: Readonly<Record<NoticeType, number>> = {
  success: 3000,
  info: 5000,
  warning: 6000,
  error: 8000,
}

let nextId = 0
let notices: NoticeItem[] = []
let sidecarFailureRevision = -1
const subscribers: Set<NoticeSubscriber> = new Set()

function notifySubscribers() {
  subscribers.forEach((subscriber) => subscriber())
}

function resolveDuration(type: NoticeType, override?: number) {
  return override ?? DEFAULT_DURATIONS[type]
}

function buildNotice(
  id: number,
  type: NoticeType,
  duration: number,
  payload: {
    message?: ReactNode
    i18n?: NoticeTranslationDescriptor
    code?: string
    operation?: FailedOperation
  },
  timerId?: ReturnType<typeof setTimeout>,
): NoticeItem {
  return {
    id,
    type,
    duration,
    timerId,
    ...payload,
  }
}

const baseShowNotice = (
  type: NoticeType,
  message: NoticeContent,
  ...extras: NoticeExtra[]
): number => {
  const id = nextId++
  const { params, raw, duration, nestedCode } = parseNoticeExtras(extras)
  // Accept codes from raw, direct, or interpolated failures.
  const code = failureCode(raw) ?? failureCode(message) ?? nestedCode
  const operation = failureOperation(raw) ?? failureOperation(message)
  // Suppress duplicate toasts while preserving the caller's id contract.
  // Sidecar failures come only from versioned backend state, never delayed command rejections.
  if (isReportedByDialog(code) || code === 'SERVICE_SIDECAR_FAILED') return id
  const effectiveDuration = resolveDuration(type, duration)
  const timerId =
    effectiveDuration > 0
      ? setTimeout(() => hideNotice(id), effectiveDuration)
      : undefined

  const normalizedMessage = normalizeNoticeMessage(message, params, raw)
  const notice = buildNotice(
    id,
    type,
    effectiveDuration,
    { ...normalizedMessage, code, operation },
    timerId,
  )

  // Replace older notices for the same failure code.
  if (code) {
    notices
      .filter((existing) => existing.code === code)
      .forEach((existing) => {
        if (existing.timerId) clearTimeout(existing.timerId)
      })
    notices = notices.filter((existing) => existing.code !== code)
  }

  notices = [...notices, notice]
  notifySubscribers()
  return id
}

function failureCode(input: unknown): string | undefined {
  return isCommandFailure(input) ? input.code! : undefined
}

function failureOperation(input: unknown): FailedOperation | undefined {
  return isCommandFailure(input) ? input.operation! : undefined
}

/**
 * Shows a global notice. Extras are parsed as i18n params, raw payload, then duration;
 * returns an ID accepted by `hideNotice`.
 */
export const showNotice: ShowNotice = Object.assign(baseShowNotice, {
  success: (message: NoticeContent, ...extras: NoticeExtra[]) =>
    baseShowNotice('success', message, ...extras),
  error: (message: NoticeContent, ...extras: NoticeExtra[]) =>
    baseShowNotice('error', message, ...extras),
  info: (message: NoticeContent, ...extras: NoticeExtra[]) =>
    baseShowNotice('info', message, ...extras),
  warning: (message: NoticeContent, ...extras: NoticeExtra[]) =>
    baseShowNotice('warning', message, ...extras),
})

export function hideNotice(id: number) {
  const notice = notices.find((candidate) => candidate.id === id)
  if (notice?.timerId) {
    clearTimeout(notice.timerId)
  }
  notices = notices.filter((candidate) => candidate.id !== id)
  notifySubscribers()
}

function hideNoticesByCode(code: string) {
  // One subscriber notification for the whole batch; per-notice removal
  // would notify once per item.
  const remaining: NoticeItem[] = []
  let removed = false
  for (const notice of notices) {
    if (notice.code === code) {
      removed = true
      if (notice.timerId) clearTimeout(notice.timerId)
    } else {
      remaining.push(notice)
    }
  }
  if (!removed) return
  notices = remaining
  notifySubscribers()
}

export function syncSidecarFailure(snapshot: SidecarFailureSnapshot) {
  if (snapshot.revision <= sidecarFailureRevision) return
  sidecarFailureRevision = snapshot.revision
  hideNoticesByCode('SERVICE_SIDECAR_FAILED')
  if (snapshot.detail === null) return

  const failure = { code: 'SERVICE_SIDECAR_FAILED', detail: snapshot.detail }
  notices = [
    ...notices,
    buildNotice(nextId++, 'error', 0, {
      ...normalizeNoticeMessage(failure),
      code: failure.code,
    }),
  ]
  notifySubscribers()
}

export function subscribeNotices(subscriber: NoticeSubscriber) {
  subscribers.add(subscriber)
  return () => {
    subscribers.delete(subscriber)
  }
}

export function getSnapshotNotices() {
  return notices
}
