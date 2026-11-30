import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const harness = vi.hoisted(() => ({
  connect: vi.fn(),
  setCache: vi.fn(),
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
  MihomoWebSocket: { connect_memory: harness.connect },
}))
vi.mock('@/services/query-client', () => ({
  useQuery: () => ({}),
  setCacheData: harness.setCache,
}))
vi.mock('@/store/app-store-context', () => ({
  useRunState: () => harness.snapshot,
}))
import { useMemoryData } from './use-memory-data'

function socket() {
  let listener: ((frame: { type: 'Text'; data: string }) => void) | undefined
  return {
    close: vi.fn(async () => {}),
    addListener: vi.fn((receive: typeof listener) => {
      listener = receive
    }),
    publish(inuse: number) {
      listener?.({
        type: 'Text',
        data: JSON.stringify({ inuse }),
      })
    },
  }
}

function MemoryConsumer() {
  useMemoryData()
  return null
}

function render(
  mode: NonNullable<typeof harness.snapshot>['mode'],
  generation: string | null,
) {
  harness.snapshot = { mode, coreConnectionGeneration: generation }
  MemoryConsumer()
}

const settle = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve()
}

describe('managed memory generation', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    harness.connect.mockReset()
    harness.setCache.mockClear()
    harness.previousDeps = undefined
    harness.ref.current = null
  })

  afterEach(() => {
    harness.cleanup?.()
    harness.cleanup = undefined
    vi.useRealTimers()
  })

  it('replaces the same-mode socket, cancels old queued memory and suspends when unready', async () => {
    const first = socket()
    const second = socket()
    harness.connect.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
    render('NotRunning', null)
    expect(harness.connect).not.toHaveBeenCalled()
    render('Service', 'memory-1')
    await settle()
    first.publish(111) // first frame publishes immediately
    first.publish(212) // next frame is queued by the throttle
    const publishedSamples = () =>
      harness.setCache.mock.calls
        .map(([, snapshot]) => snapshot.data.inuse)
        .filter(Boolean)
    expect(publishedSamples()).toEqual([111])
    render('Service', 'memory-2')
    await settle()
    expect(first.close).toHaveBeenCalledTimes(1)
    expect(harness.connect).toHaveBeenCalledTimes(2)
    first.publish(313)
    second.publish(212) // identical to the last received A sample
    await vi.advanceTimersByTimeAsync(500)
    expect(publishedSamples()).toEqual([111, 212])
    render('NotRunning', null)
    await settle()
    expect(second.close).toHaveBeenCalledTimes(1)
    second.publish(515)
    await vi.advanceTimersByTimeAsync(1500)
    expect(publishedSamples()).toEqual([111, 212])
  })
})
