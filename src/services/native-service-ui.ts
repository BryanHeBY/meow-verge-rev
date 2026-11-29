import type { RunState, ServiceInstallOutcome } from './cmds'

export type NativeServiceAction = 'install' | 'reinstall' | 'remove'

export function nativeServiceAvailability(
  platform: string,
  state?: RunState | null,
) {
  const supported =
    platform === 'linux' &&
    (state?.service === 'notInstalled' ||
      state?.service === 'versionMismatch' ||
      state?.service === 'ready')
  const idle = supported && !state?.opInFlight
  const pending = state?.pendingAction
  return {
    supported,
    canToggleTun: idle && !pending && Boolean(state?.tunCapable),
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

type NativeServiceIntent =
  | { kind: 'service-only' }
  | { kind: 'enable-tun'; enableTun: () => Promise<void> }

export async function runNativeServiceAction(
  platform: string,
  action: NativeServiceAction,
  ops: NativeServiceCommands,
  intent: NativeServiceIntent = { kind: 'service-only' },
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
  if (intent.kind === 'enable-tun') {
    // Installation waits for service IPC, so an ordinary core restart is not
    // needed before the TUN patch. Recheck before the patch that owns activation.
    const fresh = await ops.read()
    if (
      fresh?.service !== 'ready' ||
      !fresh.serviceUsable ||
      !nativeServiceAvailability(platform, fresh).canToggleTun
    ) {
      return 'unavailable'
    }
    await intent.enableTun()
  } else {
    await ops.restart()
  }
  return 'installed'
}
