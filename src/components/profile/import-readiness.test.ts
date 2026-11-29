import { afterEach, expect, it, vi } from 'vitest'

import type { ProxyViewV1_Serialize as ProxyViewV1 } from '@/services/bindings'

import { waitForImportedNodes } from './import-readiness'

function view(type: string): ProxyViewV1 {
  const name = 'fixture'
  return {
    schemaVersion: 1,
    orderSource: 'runtime',
    providerState: 'ready',
    global: null,
    direct: null,
    groups: [],
    standalone: [name],
    providers: [],
    records: {
      [name]: {
        recordId: name,
        name,
        type,
        history: [],
        source: { kind: 'core', proxyName: name },
        udp: false,
        xudp: false,
        tfo: false,
        mptcp: false,
        smux: false,
      },
    },
  }
}

afterEach(() => vi.useRealTimers())

it('waits past a transient controller error and built-ins for actual subscription nodes', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
  const loaded = view('Shadowsocks')
  const readView = vi
    .fn<() => Promise<ProxyViewV1>>()
    .mockRejectedValueOnce(new Error('Controller reloading'))
    .mockResolvedValueOnce(view('Direct'))
    .mockResolvedValue(loaded)

  const result = waitForImportedNodes(readView, 300, 50)
  await vi.advanceTimersByTimeAsync(100)
  expect(await result).toBe(loaded)
  expect(readView).toHaveBeenCalledTimes(3)
})

it('does not hang or report success on a stalled controller request', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
  const readView = vi.fn(() => new Promise<ProxyViewV1>(() => {}))
  const result = waitForImportedNodes(readView, 100, 25)
  await vi.advanceTimersByTimeAsync(100)
  expect(await result).toBeUndefined()
  expect(readView).toHaveBeenCalledTimes(1)
})
