import type { RunState, ServiceInstallOutcome } from './cmds'

export type NativeServiceAction = 'install' | 'reinstall' | 'remove'

export function nativeServiceAvailability(
  platform: string,
  state?: RunState | null,
) {
  const supported =
    (platform === 'linux' || platform === 'windows') &&
    (state?.service === 'notInstalled' ||
      state?.service === 'versionMismatch' ||
      state?.service === 'ready')
  const idle = supported && !state?.opInFlight
  const pending = state?.pendingAction
  return {
    supported,
    canToggleTun:
      idle &&
      !pending &&
      Boolean(state?.tunCapable) &&
      (platform !== 'windows' ||
        (state?.serviceUsable === true && !state.sidecarAllowed)),
    install:
      idle &&
      (!pending || pending === 'install') &&
      state?.service === 'notInstalled',
    reinstall:
      idle &&
      (!pending || pending === 'reinstall') &&
      state?.service === 'versionMismatch',
    remove:
      idle &&
      (!pending || pending === 'uninstall') &&
      state?.service === 'ready' &&
      state.serviceUsable,
  }
}

interface NativeServiceCommands {
  read: () => Promise<RunState | null | undefined>
  install: () => Promise<ServiceInstallOutcome>
  reinstall: () => Promise<ServiceInstallOutcome>
  remove: () => Promise<unknown>
  restart: () => Promise<unknown>
}

export async function runNativeServiceAction(
  platform: string,
  action: NativeServiceAction,
  ops: NativeServiceCommands,
) {
  // The OS can lose helpers or the service between rendering and clicking.
  // Re-read before elevation, and never substitute a different action.
  if (!nativeServiceAvailability(platform, await ops.read())[action]) {
    return 'unavailable'
  }
  if (action === 'remove') {
    await ops.remove()
    return 'removed'
  }
  const outcome = await ops[action]()
  if (outcome.status === 'sidecar') return outcome
  await ops.restart()
  return 'installed'
}
