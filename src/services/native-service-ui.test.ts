import { describe, expect, it, vi } from 'vitest'

import type { RunState } from './cmds'
import {
  nativeServiceAvailability,
  runNativeServiceAction,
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
      nativeServiceAvailability(
        'windows',
        state('notInstalled', { isAdmin: true, tunCapable: true }),
      ),
    ).toMatchObject({
      supported: true,
      canToggleTun: false,
      install: true,
    })
    expect(
      nativeServiceAvailability(
        'windows',
        state('ready', { serviceUsable: true, tunCapable: true, sidecarAllowed: false }),
      ),
    ).toMatchObject({ supported: true, canToggleTun: true, remove: true })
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

  const commands = (current: RunState) => ({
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
})
