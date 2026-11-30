import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  connect: vi.fn(),
  setCache: vi.fn(),
  append: vi.fn(),
  snapshot: null as {
    mode: 'Service' | 'Sidecar' | 'NotRunning'
    coreConnectionGeneration: string | null
  } | null,
  previousDeps: undefined as unknown[] | undefined,
  cleanup: undefined as (() => void) | undefined,
  ref: { current: null },
}))

vi.mock('react', () => ({
  useCallback: <T>(fn: T) => fn,
  useRef: () => harness.ref,
  useState: <T>(value: T) => [value, vi.fn()],
  useEffect(effect: () => (() => void) | undefined, deps: unknown[]) {
    if (harness.previousDeps?.every((value, index) => value === deps[index]))
      return
    harness.cleanup?.()
    harness.previousDeps = deps
    harness.cleanup = effect()
  },
}))
vi.mock('tauri-plugin-mihomo-api', () => ({
  MihomoWebSocket: { connect_traffic: harness.connect },
}))
vi.mock('@/services/query-client', () => ({
  useQuery: () => ({}),
  setCacheData: harness.setCache,
}))
vi.mock('@/store/app-store-context', () => ({
  useRunState: () => harness.snapshot,
}))
vi.mock('./use-traffic-monitor', () => ({
  useTrafficMonitorEnhanced: () => ({
    graphData: { appendData: harness.append },
  }),
}))

import { useTrafficData } from './use-traffic-data'

function socket() {
  let listener: ((frame: { type: 'Text'; data: string }) => void) | undefined
  return {
    close: vi.fn(async () => {}),
    addListener: vi.fn((receive: typeof listener) => {
      listener = receive
    }),
    publish(up: number) {
      listener?.({
        type: 'Text',
        data: JSON.stringify({ up, down: 0, upTotal: up, downTotal: 0 }),
      })
    },
  }
}

function TrafficConsumer() {
  useTrafficData()
  return null
}

function render(
  mode: NonNullable<typeof harness.snapshot>['mode'],
  generation: string | null,
) {
  harness.snapshot = { mode, coreConnectionGeneration: generation }
  TrafficConsumer()
}

const settle = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve()
}

describe('managed traffic generation', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    harness.connect.mockReset()
    harness.setCache.mockClear()
    harness.append.mockClear()
    harness.previousDeps = undefined
    harness.ref.current = null
  })
  afterEach(() => {
    harness.cleanup?.()
    harness.cleanup = undefined
    vi.useRealTimers()
  })

  it('closes a late handshake and reconnects after a same-mode restart without remount', async () => {
    const old = socket()
    const next = socket()
    let finishOld = (_value: typeof old) => {}
    harness.connect
      .mockReturnValueOnce(
        new Promise<typeof old>((resolve) => {
          finishOld = resolve
        }),
      )
      .mockResolvedValueOnce(next)
    render('Service', '1')
    render('Service', '3') // intermediate unready state can be React-batched
    await settle()
    finishOld(old)
    await settle()
    expect(harness.connect).toHaveBeenCalledTimes(2)
    expect(old.close).toHaveBeenCalledTimes(1)
    expect(old.addListener).not.toHaveBeenCalled()
    next.publish(31)
    expect(harness.append).toHaveBeenLastCalledWith(
      expect.objectContaining({ up: 31 }),
    )
  })

  it('suspends unready traffic and reconnects to the ready Sidecar after a silent Service close', async () => {
    const service = socket()
    const sidecar = socket()
    service.close.mockRejectedValueOnce(new Error('already closed by native'))
    harness.connect
      .mockResolvedValueOnce(service)
      .mockResolvedValueOnce(sidecar)
    render('NotRunning', null)
    expect(harness.connect).not.toHaveBeenCalled()
    render('Service', '5')
    await settle()
    service.publish(52)
    render('NotRunning', null)
    await settle()
    expect(service.close).toHaveBeenCalledTimes(1)
    expect(harness.connect).toHaveBeenCalledTimes(1)
    service.publish(53) // callback queued before retirement must not republish
    expect(harness.append).toHaveBeenCalledTimes(1)
    render('Sidecar', '7')
    await settle()
    sidecar.publish(71)
    expect(harness.connect).toHaveBeenCalledTimes(2)
    expect(harness.append).toHaveBeenLastCalledWith(
      expect.objectContaining({ up: 71 }),
    )
  })
})
