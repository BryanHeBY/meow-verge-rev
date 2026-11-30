import { afterEach, expect, it, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  connect: vi.fn(),
  enabled: true,
  painted: [] as string[],
  cache: new Map<string, unknown>(),
  setCache: vi.fn(),
  snapshot: null as {
    mode: 'Service' | 'Sidecar' | 'NotRunning'
    coreConnectionGeneration: string | null
  } | null,
  previousDeps: undefined as unknown[] | undefined,
  cleanup: undefined as (() => void) | undefined,
  snapshotLoad: vi.fn(),
  refs: [] as { current: unknown }[],
  cursor: 0,
}))

vi.mock('react', () => ({
  useCallback: <T>(fn: T) => fn,
  useRef: (value: unknown) => {
    const index = harness.cursor++
    return (harness.refs[index] ??= { current: value })
  },
  useState: <T>(value: T) => [value, vi.fn()],
  useEffect(effect: () => (() => void) | undefined, deps: unknown[]) {
    if (deps[0] === 'INFO') return
    if (harness.previousDeps?.every((value, index) => value === deps[index]))
      return
    harness.cleanup?.()
    harness.previousDeps = deps
    harness.cleanup = effect()
  },
}))
vi.mock('tauri-plugin-mihomo-api', () => ({
  MihomoWebSocket: { connect_logs: harness.connect },
}))
vi.mock('@/services/query-client', () => ({
  useQuery: ({
    queryKey,
    initialData,
    enabled,
  }: {
    queryKey: [string]
    initialData: () => { data: { payload: string }[] }
    enabled: boolean
  }) => ({
    data: (enabled && harness.cache.get(queryKey[0])) || initialData(),
  }),
  setCacheData: (key: [string], snapshot: unknown) => {
    harness.cache.set(key[0], snapshot)
    harness.setCache(key, snapshot)
  },
}))
vi.mock('@/store/app-store-context', () => ({
  useRunState: () => harness.snapshot,
}))
vi.mock('@/services/cmds', () => ({ getClashLogs: harness.snapshotLoad }))
vi.mock('./use-clash-log', () => ({
  useClashLog: () => [{ enable: harness.enabled, logLevel: 'info' }],
}))

import { useLogData } from './use-log-data'

function socket() {
  let listener: ((frame: { type: 'Text'; data: string }) => void) | undefined
  return {
    close: vi.fn(async () => {}),
    addListener: vi.fn((receive: typeof listener) => {
      listener = receive
    }),
    publish(payload: string) {
      listener?.({
        type: 'Text',
        data: JSON.stringify({ payload, type: 'info' }),
      })
    },
  }
}

function LogConsumer() {
  return useLogData()
}

function render(
  mode: NonNullable<typeof harness.snapshot>['mode'],
  generation: string | null,
) {
  harness.snapshot = { mode, coreConnectionGeneration: generation }
  harness.cursor = 0
  const log = LogConsumer()
  harness.painted = log.response.data.map((row) => row.payload)
  return log
}

const settle = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve()
}

afterEach(() => {
  harness.cleanup?.()
  harness.cleanup = undefined
  harness.previousDeps = undefined
  harness.refs = []
  harness.cache.clear()
  harness.connect.mockReset()
  harness.setCache.mockClear()
  harness.snapshotLoad.mockReset()
  harness.enabled = true
  vi.useRealTimers()
})

it('keeps live logs during snapshot delay or failure and ignores retired snapshots', async () => {
  vi.useFakeTimers()
  const old = socket()
  const next = socket()
  let resolveOld: (logs: unknown[]) => void = () => {}
  harness.snapshotLoad
    .mockReturnValueOnce(
      new Promise((resolve) => {
        resolveOld = resolve
      }),
    )
    .mockRejectedValueOnce(new Error('unavailable snapshot'))
  harness.connect.mockResolvedValueOnce(old).mockResolvedValueOnce(next)
  render('Service', 'logs-1')
  await settle()
  expect(old.addListener).toHaveBeenCalledTimes(1)
  old.publish('queued old frame')
  render('Service', 'logs-2')
  await settle()
  expect(old.close).toHaveBeenCalledTimes(1)
  expect(next.addListener).toHaveBeenCalledTimes(1)
  resolveOld([{ payload: 'stale snapshot', type: 'info' }])
  old.publish('late old callback')
  next.publish('new frame')
  await vi.advanceTimersByTimeAsync(1050)
  const published = harness.setCache.mock.calls.flatMap(([, logs]) =>
    (logs.data as { payload: string }[]).map((log) => log.payload),
  )
  expect(published).toEqual(['new frame'])
  expect(harness.connect).toHaveBeenCalledTimes(2)
})

it('preserves historical and live rows on same-generation re-enable; a fresh generation paints empty', async () => {
  vi.useFakeTimers()
  const first = socket()
  const reopened = socket()
  const fresh = socket()
  let resolveHistory: (logs: unknown[]) => void = () => {}
  harness.snapshotLoad
    .mockReturnValueOnce(
      new Promise((resolve) => {
        resolveHistory = resolve
      }),
    )
    .mockResolvedValue([])
  harness.connect
    .mockResolvedValueOnce(first)
    .mockResolvedValueOnce(reopened)
    .mockResolvedValueOnce(fresh)
  render('Service', 'history-A')
  await settle()
  first.publish('early live')
  await vi.advanceTimersByTimeAsync(50)
  resolveHistory([{ payload: 'earlier history', type: 'info' }])
  await settle()
  render('Service', 'history-A')
  expect(harness.painted).toEqual(['earlier history', 'early live'])
  harness.enabled = false
  render('Service', 'history-A')
  expect(first.close).toHaveBeenCalledTimes(1)
  harness.enabled = true
  harness.refs = [] // remount gets fresh React refs
  render('Service', 'history-A')
  expect(harness.painted).toEqual(['earlier history', 'early live'])
  await settle()
  expect(harness.snapshotLoad).toHaveBeenCalledTimes(1)
  render('Service', 'history-B')
  expect(harness.painted).toEqual([])
  await settle()
  expect(fresh.addListener).toHaveBeenCalledTimes(1)
})

it('does not restore history that completes after manual clear', async () => {
  vi.useFakeTimers()
  let resolveHistory: (logs: unknown[]) => void = () => {}
  const live = socket()
  harness.connect.mockResolvedValueOnce(live)
  harness.snapshotLoad.mockReturnValueOnce(
    new Promise((resolve) => {
      resolveHistory = resolve
    }),
  )
  const log = render('Service', 'clear-A')
  await settle()
  live.publish('old timer only')
  log.refreshGetClashLog(true)
  await vi.advanceTimersByTimeAsync(50)
  render('Service', 'clear-A')
  expect(harness.painted).toEqual([])
  live.publish('old batch with successor')
  log.refreshGetClashLog(true)
  resolveHistory([{ payload: 'removed', type: 'info' }])
  await settle()
  live.publish('next row')
  await vi.advanceTimersByTimeAsync(50)
  render('Service', 'clear-A')
  expect(harness.painted).toEqual(['next row'])
})
