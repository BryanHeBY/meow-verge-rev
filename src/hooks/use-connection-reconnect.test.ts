import { afterEach, expect, it, vi } from 'vitest'

const h = vi.hoisted(() => ({
  generation: null as string | null,
  details: vi.fn(),
  counts: vi.fn(),
  dispose: [] as (() => void)[],
}))

vi.mock('react', () => ({
  useCallback: <T>(fn: T) => fn,
  useMemo: <T>(fn: () => T) => fn(),
  useSyncExternalStore: <T>(
    subscribe: (fn: () => void) => () => void,
    read: () => T,
  ) => {
    h.dispose.push(subscribe(() => {}))
    return read()
  },
}))
vi.mock('@/store/app-store-context', () => ({
  useRunState: () => ({ coreConnectionGeneration: h.generation }),
}))
vi.mock('tauri-plugin-mihomo-api', () => ({
  MihomoWebSocket: {
    connect_connections: h.details,
    connect_connections_count: h.counts,
  },
}))

import {
  useConnectionData,
  useConnectionSummaryData,
} from './use-connection-data'

function socket() {
  let receive: ((msg: { type: 'Text'; data: string }) => void) | undefined
  return {
    close: vi.fn(async () => {}),
    addListener(listener: typeof receive) {
      receive = listener
    },
    send(payload: object) {
      receive?.({ type: 'Text', data: JSON.stringify(payload) })
    },
  }
}

function ConnectionConsumer() {
  const current = h.dispose.splice(0)
  const totals = useConnectionData().response.data
  const summary = useConnectionSummaryData().response.data
  current.forEach((release) => release())
  return [totals.uploadTotal, summary.activeConnectionCount]
}

afterEach(() => {
  h.dispose.splice(0).forEach((release) => release())
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

it('retires queued details and old count callbacks on same-mode replacement', async () => {
  vi.useFakeTimers()
  vi.stubGlobal('window', globalThis)
  const first = socket()
  const firstCount = socket()
  const second = socket()
  const secondCount = socket()
  h.details.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
  h.counts.mockResolvedValueOnce(firstCount).mockResolvedValueOnce(secondCount)
  h.generation = 'service-1'
  expect(ConnectionConsumer()).toEqual([0, 0])
  await Promise.resolve()
  first.send({ uploadTotal: 12 })
  first.send({ uploadTotal: 34 })
  firstCount.send({ count: 2 })
  expect(ConnectionConsumer()).toEqual([12, 2])
  h.generation = 'service-2'
  expect(ConnectionConsumer()).toEqual([0, 0])
  await Promise.resolve()
  expect(first.close).toHaveBeenCalledTimes(1)
  expect(firstCount.close).toHaveBeenCalledTimes(1)
  second.send({ uploadTotal: 56 })
  secondCount.send({ count: 3 })
  first.send({ uploadTotal: 78 })
  firstCount.send({ count: 5 })
  await vi.advanceTimersByTimeAsync(600)
  expect(ConnectionConsumer()).toEqual([56, 3])
  h.generation = null
  expect(ConnectionConsumer()).toEqual([0, 0])
  expect(second.close).toHaveBeenCalledTimes(1)
  expect(secondCount.close).toHaveBeenCalledTimes(1)
})
