import { afterEach, expect, it, vi } from 'vitest'

import type { InteractableProxyMember } from '@/types/proxy-view'

import { measureProxyDelay } from './cmds'
import delayManager from './delay'

vi.mock('./cmds', () => ({ measureProxyDelay: vi.fn() }))

const measure = vi.mocked(measureProxyDelay)
const member: InteractableProxyMember = {
  kind: 'node',
  ref: { kind: 'node', name: 'Fixture node', recordId: 'fixture' },
  node: {
    source: {
      kind: 'provider',
      proxyName: 'Original node',
      providerName: 'Provider',
    },
    recordId: 'fixture',
    name: 'Fixture node',
    type: 'Direct',
    history: [],
    udp: false,
    xudp: false,
    tfo: false,
    mptcp: false,
    smux: false,
  },
}

afterEach(() => {
  measure.mockReset()
  vi.useRealTimers()
})

it('does not retry or cache a controller error as a timeout', async () => {
  vi.useFakeTimers()
  measure.mockRejectedValue({ code: 'proxy_delay_unavailable' })

  const result = delayManager.checkDelay(member, 'failure', 3000)
  await vi.runAllTimersAsync()
  const { delay } = await result

  expect(delayManager.formatDelay(delay, 3000)).toBe('Error')
  expect(measure).toHaveBeenCalledExactlyOnceWith(
    'Original node',
    expect.any(String),
    3000,
    'Provider',
  )
})

it('keeps an unavailable group member separate from a genuine timeout', async () => {
  vi.useFakeTimers()
  const nested: InteractableProxyMember = {
    kind: 'group',
    ref: { kind: 'group', name: 'Nested group' },
    group: {
      name: 'Nested group',
      type: 'Selector',
      history: [],
      members: [],
      udp: false,
      xudp: false,
      tfo: false,
      mptcp: false,
      smux: false,
    },
  }
  measure.mockImplementation(async (name) => {
    if (name === nested.ref.name) throw new Error('Unavailable')
    return 0
  })

  const result = delayManager.checkListDelay([member, nested], 'batch', 3000)
  await vi.runAllTimersAsync()
  await result

  expect(
    measure.mock.calls.filter(([name]) => name === 'Original node'),
  ).toHaveLength(2)
  expect(
    measure.mock.calls.filter(([name]) => name === 'Nested group'),
  ).toEqual([['Nested group', expect.any(String), 3000, null]])
  expect(
    delayManager.formatDelay(delayManager.getDelayFix(member, 'batch'), 3000),
  ).toBe('Timeout')
  expect(
    delayManager.formatDelay(delayManager.getDelayFix(nested, 'batch'), 3000),
  ).toBe('Error')
})
