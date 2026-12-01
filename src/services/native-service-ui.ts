import type { RunState, ServiceInstallOutcome } from './cmds'

export type NativeServiceAction = 'install' | 'reinstall' | 'remove'

export function runtimeReportsActiveTun(config: unknown): boolean {
  if (typeof config !== 'object' || config === null || !('tun' in config))
    return false
  const { tun } = config
  return (
    typeof tun === 'object' &&
    tun !== null &&
    'enable' in tun &&
    tun.enable === true
  )
}

export function separateTunIntentAndActivity(
  desired: boolean,
  observed: boolean,
) {
  return { checked: desired, highlighted: observed }
}

export function nativeTunPresentation(
  platform: string,
  state?: RunState | null,
) {
  const availability = nativeServiceAvailability(platform, state)
  const activeCore =
    state != null &&
    state.mode !== 'NotRunning' &&
    state.coreConnectionGeneration != null
  let status = null
  switch (state?.bootCorePhase) {
    case 'recovering':
      status = 'settings.sections.proxyControl.bootCore.recovering' as const
      break
    case 'recoveredUnmanaged':
      status =
        'settings.sections.proxyControl.bootCore.recoveredUnmanaged' as const
      break
    case 'unavailable':
      status = 'settings.sections.proxyControl.bootCore.unavailable' as const
      break
    default:
      if (!state || state.service === 'unknown' || state.opInFlight) {
        status =
          'settings.sections.proxyControl.bootCore.checkingService' as const
      } else if (availability.canToggleTun && !activeCore) {
        status = 'settings.sections.proxyControl.bootCore.coreNotReady' as const
      } else if (!availability.canToggleTun) {
        status =
          'settings.sections.proxyControl.tooltips.tunUnavailable' as const
      }
  }
  return {
    canToggle: availability.canToggleTun && activeCore,
    canTurnOffOffline:
      platform === 'linux' &&
      state?.bootCorePhase === 'recovering' &&
      state.mode === 'NotRunning' &&
      !state.opInFlight &&
      typeof state.scopedOfflineTunOffer === 'string' &&
      state.scopedOfflineTunOffer.length === 64,
    ownedCoreReady:
      availability.canToggleTun && activeCore && state?.mode === 'Service',
    // A recovered service can forward traffic before this app owns a
    // session. Show that read-only fact without granting the switch actions.
    observedServiceTunActive:
      platform === 'linux' &&
      state?.bootCorePhase === 'recoveredUnmanaged' &&
      state.mode === 'NotRunning' &&
      !state.opInFlight &&
      state.serviceTunObserved === true,
    status,
  }
}

export function nativeServiceAvailability(
  platform: string,
  state?: RunState | null,
) {
  const supported =
    (platform === 'linux' || platform === 'windows') &&
    (state?.service === 'notInstalled' ||
      state?.service === 'versionMismatch' ||
      state?.service === 'ready')
  const idle = supported && !state?.opInFlight && !state?.bootCorePhase
  const pending = state?.pendingAction
  return {
    visible: platform === 'linux' || platform === 'windows',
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
