import { describe, expect, it, vi } from 'vitest'

import type { RunState } from './cmds'
import {
  nativeServiceAvailability,
  nativeTunPresentation,
  runNativeServiceAction,
  runtimeReportsActiveTun,
  separateTunIntentAndActivity,
} from './native-service-ui'

const state = (
  service: RunState['service'],
  patch?: Partial<RunState>,
): RunState => ({
  service,
  mode: 'Sidecar',
  serviceUnavailableReason: null,
  pendingAction: null,
  sidecarAllowed: true,
  isAdmin: false,
  opInFlight: false,
  coreConnectionGeneration: null,
  tunCapable: false,
  serviceUsable: false,
  serviceNeedsAttention: false,
  ...patch,
})

describe('native Linux and Windows Service controls', () => {
  it.each([
    null,
    state('unknown'),
    state('unavailable', { isAdmin: true, tunCapable: true }),
  ])('fails closed without affirmative helper capability (%j)', (snapshot) => {
    expect(nativeServiceAvailability('linux', snapshot)).toEqual({
      visible: true,
      supported: false,
      canToggleTun: false,
      install: false,
      reinstall: false,
      remove: false,
    })
  })

  it('offers Windows install only for a trusted package reported by the backend', () => {
    const portable = state('unavailable', {
      isAdmin: true,
      tunCapable: true,
    })
    expect(nativeServiceAvailability('windows', portable)).toMatchObject({
      supported: false,
      canToggleTun: false,
      install: false,
      reinstall: false,
      remove: false,
    })
    expect(
      nativeServiceAvailability('windows', state('notInstalled')),
    ).toMatchObject({
      supported: true,
      canToggleTun: false,
      install: true,
    })
    expect(
      nativeServiceAvailability(
        'windows',
        state('ready', {
          serviceUsable: true,
          tunCapable: true,
          sidecarAllowed: false,
        }),
      ),
    ).toMatchObject({ supported: true, canToggleTun: true, remove: true })
    expect(
      nativeServiceAvailability(
        'windows',
        state('ready', {
          serviceUsable: true,
          tunCapable: true,
          sidecarAllowed: true,
        }),
      ),
    ).toMatchObject({ supported: true, canToggleTun: false, remove: true })
  })

  it('offers only the matching explicit action and trusts backend TUN capability', () => {
    expect(
      nativeServiceAvailability('linux', state('notInstalled')),
    ).toMatchObject({
      supported: true,
      install: true,
      remove: false,
      canToggleTun: false,
    })
    expect(
      nativeServiceAvailability(
        'linux',
        state('versionMismatch', { pendingAction: 'reinstall' }),
      ),
    ).toMatchObject({
      supported: true,
      reinstall: true,
      install: false,
      canToggleTun: false,
    })
    expect(
      nativeServiceAvailability(
        'linux',
        state('ready', { serviceUsable: true, tunCapable: true }),
      ),
    ).toMatchObject({
      supported: true,
      remove: true,
      install: false,
      canToggleTun: true,
    })
    expect(
      nativeServiceAvailability(
        'linux',
        state('ready', { opInFlight: true, tunCapable: true }),
      ),
    ).toMatchObject({ supported: true, remove: false, canToggleTun: false })
    expect(
      nativeServiceAvailability('macos', state('ready', { tunCapable: true })),
    ).toMatchObject({
      supported: false,
      canToggleTun: false,
    })
  })

  it('separates visibility and actual ownership as run-state snapshots advance', () => {
    const ready = state('ready', { serviceUsable: true, tunCapable: true })
    expect(nativeServiceAvailability('linux', null).visible).toBe(true)
    expect(nativeServiceAvailability('windows', ready).visible).toBe(true)
    for (const bootCorePhase of [
      'recovering',
      'recoveredUnmanaged',
      'unavailable',
    ] as const) {
      const pending = { ...ready, mode: 'NotRunning', bootCorePhase } as const
      expect(nativeTunPresentation('linux', pending)).toMatchObject({
        canToggle: false,
        ownedCoreReady: false,
        observedServiceTunActive: false,
        status: 'settings.sections.proxyControl.bootCore.' + bootCorePhase,
      })
    }
    const coreWaiting = { ...ready, mode: 'NotRunning' } as const
    expect(nativeTunPresentation('linux', coreWaiting)).toMatchObject({
      canToggle: false,
      ownedCoreReady: false,
      status: 'settings.sections.proxyControl.bootCore.coreNotReady',
    })
    expect(
      nativeTunPresentation('linux', {
        ...ready,
        mode: 'Service',
        coreConnectionGeneration: '10',
      }),
    ).toEqual({
      canToggle: true,
      canTurnOffOffline: false,
      ownedCoreReady: true,
      observedServiceTunActive: false,
      status: null,
    })
  })

  const commands = (current: RunState | null) => ({
    read: vi.fn(async () => current),
    install: vi.fn(async () => ({ status: 'installed' }) as const),
    reinstall: vi.fn(async () => ({ status: 'installed' }) as const),
    remove: vi.fn(async () => null),
    restart: vi.fn(async () => null),
  })

  it('rechecks state on the explicit action and never elevates if helpers disappear', async () => {
    const ops = commands(state('unavailable'))
    await expect(runNativeServiceAction('linux', 'install', ops)).resolves.toBe(
      'unavailable',
    )
    expect(ops.read).toHaveBeenCalledOnce()
    expect(ops.install).not.toHaveBeenCalled()
    expect(ops.reinstall).not.toHaveBeenCalled()
    expect(ops.remove).not.toHaveBeenCalled()
    expect(ops.restart).not.toHaveBeenCalled()
  })

  it('installs before restarting and only removes explicitly', async () => {
    const install = commands(
      state('notInstalled', { pendingAction: 'install' }),
    )
    await expect(
      runNativeServiceAction('linux', 'install', install),
    ).resolves.toBe('installed')
    expect(install.install).toHaveBeenCalledOnce()
    expect(install.restart).toHaveBeenCalledOnce()
    expect(install.install).toHaveBeenCalledBefore(install.restart)
    expect(install.remove).not.toHaveBeenCalled()

    const remove = commands(state('ready', { serviceUsable: true }))
    await expect(
      runNativeServiceAction('linux', 'remove', remove),
    ).resolves.toBe('removed')
    expect(remove.remove).toHaveBeenCalledOnce()
    expect(remove.restart).not.toHaveBeenCalled()
  })

  it('does not restart when native installation reports a Sidecar fallback', async () => {
    const ops = commands(state('versionMismatch'))
    const fallback = { status: 'sidecar', reason: 'rejected fixture' } as const
    const reinstall = vi.fn(async () => fallback)
    await expect(
      runNativeServiceAction('linux', 'reinstall', { ...ops, reinstall }),
    ).resolves.toEqual(fallback)
    expect(reinstall).toHaveBeenCalledOnce()
    expect(ops.restart).not.toHaveBeenCalled()
  })
  it.each([
    ['install', 'notInstalled'],
    ['reinstall', 'versionMismatch'],
  ] as const)(
    'uses only the TUN patch after %s and fresh service readiness',
    async (action, status) => {
      const ops = commands(state(status))
      ops.read
        .mockResolvedValueOnce(state(status))
        .mockResolvedValueOnce(
          state('ready', { serviceUsable: true, tunCapable: true }),
        )
      const enableTun = vi.fn(async () => {})

      await expect(
        runNativeServiceAction('linux', action, ops, {
          kind: 'enable-tun',
          enableTun,
        }),
      ).resolves.toBe('installed')
      expect(ops[action]).toHaveBeenCalledOnce()
      expect(ops.read).toHaveBeenCalledTimes(2)
      const [beforeInstall, afterInstall] = ops.read.mock.invocationCallOrder
      const [installCall] = ops[action].mock.invocationCallOrder
      const [patchCall] = enableTun.mock.invocationCallOrder
      const ordering = [beforeInstall, installCall, afterInstall, patchCall]
      expect(ordering).toEqual([...ordering].sort((a = 0, b = 0) => a - b))
      expect(enableTun).toHaveBeenCalledOnce()
      expect(ops.restart).not.toHaveBeenCalled()
    },
  )

  it.each([
    null,
    state('unavailable'),
    state('notInstalled', { isAdmin: true, tunCapable: true }),
    state('ready', { isAdmin: true, tunCapable: true }),
    state('ready', { serviceUsable: true, tunCapable: true, opInFlight: true }),
    state('ready', {
      serviceUsable: true,
      tunCapable: true,
      pendingAction: 'reinstall',
    }),
  ])(
    'does not activate after install without a fresh available service (%j)',
    async (fresh) => {
      const ops = commands(state('notInstalled'))
      ops.read
        .mockResolvedValueOnce(state('notInstalled'))
        .mockResolvedValueOnce(fresh)
      const enableTun = vi.fn(async () => {})

      await expect(
        runNativeServiceAction('linux', 'install', ops, {
          kind: 'enable-tun',
          enableTun,
        }),
      ).resolves.toBe('unavailable')
      expect(ops.install).toHaveBeenCalledOnce()
      expect(enableTun).not.toHaveBeenCalled()
      expect(ops.restart).not.toHaveBeenCalled()
    },
  )

  it('does not activate on refused elevation or explicit Sidecar fallback', async () => {
    const ops = commands(state('notInstalled'))
    const enableTun = vi.fn(async () => {})
    const intent = { kind: 'enable-tun', enableTun } as const
    const refused = new Error('permission refused')
    ops.install.mockRejectedValueOnce(refused)
    await expect(
      runNativeServiceAction('linux', 'install', ops, intent),
    ).rejects.toBe(refused)

    const fallback = { status: 'sidecar', reason: 'refused fixture' } as const
    await expect(
      runNativeServiceAction(
        'linux',
        'install',
        { ...ops, install: vi.fn(async () => fallback) },
        intent,
      ),
    ).resolves.toEqual(fallback)
    expect(ops.read).toHaveBeenCalledTimes(2)
    expect(enableTun).not.toHaveBeenCalled()
    expect(ops.restart).not.toHaveBeenCalled()
  })

  it('reports a failed TUN patch rather than restarting a second time', async () => {
    const ops = commands(state('notInstalled'))
    ops.read
      .mockResolvedValueOnce(state('notInstalled'))
      .mockResolvedValueOnce(
        state('ready', { serviceUsable: true, tunCapable: true }),
      )
    const failure = new Error('TUN patch failed')
    const enableTun = vi.fn().mockRejectedValueOnce(failure)

    await expect(
      runNativeServiceAction('linux', 'install', ops, {
        kind: 'enable-tun',
        enableTun,
      }),
    ).rejects.toBe(failure)
    expect(enableTun).toHaveBeenCalledOnce()
    expect(ops.restart).not.toHaveBeenCalled()
  })
})

describe('offline TUN OFF offer', () => {
  it('enables only OFF for qualified Linux recovery without claiming readiness', () => {
    const pending = state('ready', {
      mode: 'NotRunning',
      bootCorePhase: 'recovering',
      scopedOfflineTunOffer: 'a'.repeat(64),
    })
    expect(nativeTunPresentation('linux', pending)).toMatchObject({
      canTurnOffOffline: true,
      canToggle: false,
      ownedCoreReady: false,
      observedServiceTunActive: false,
    })
    for (const patch of [
      { scopedOfflineTunOffer: undefined },
      { opInFlight: true },
      { bootCorePhase: 'recoveredUnmanaged' as const },
    ]) {
      expect(
        nativeTunPresentation('linux', { ...pending, ...patch })
          .canTurnOffOffline,
      ).toBe(false)
    }
    expect(nativeTunPresentation('win32', pending).canTurnOffOffline).toBe(
      false,
    )
  })
})

it('keeps requested and runtime-observed TUN state independent in either mismatch', () => {
  expect(
    separateTunIntentAndActivity(
      false,
      runtimeReportsActiveTun({ tun: { enable: true } }),
    ),
  ).toEqual({ checked: false, highlighted: true })
  expect(
    separateTunIntentAndActivity(
      true,
      runtimeReportsActiveTun({ tun: { enable: false } }),
    ),
  ).toEqual({ checked: true, highlighted: false })
  expect(runtimeReportsActiveTun({})).toBe(false)
  expect(runtimeReportsActiveTun({ tun: { enable: 'true' } })).toBe(false)
})
