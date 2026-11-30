import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'

import { useLinuxNativeService } from '@/hooks/use-linux-native-service'
import {
  installService,
  reinstallService,
  restartCore,
  uninstallService,
} from '@/services/cmds'
import { nativeServiceAvailability } from '@/services/native-service-ui'

import { TunServiceControls } from './tun-service-controls'

const { verge } = vi.hoisted(() => ({ verge: { enable_tun_mode: false } }))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))
vi.mock('@/components/setting/mods/sysproxy-viewer', () => ({
  SysproxyViewer: () => null,
}))
vi.mock('@/components/setting/mods/tun-viewer', () => ({
  TunViewer: () => null,
}))
vi.mock('@/hooks/use-linux-native-service', () => ({
  useLinuxNativeService: vi.fn(),
}))
vi.mock('@/hooks/use-verge', () => ({
  useVerge: () => ({ verge, patchVerge: vi.fn() }),
}))
vi.mock('@/services/cmds', () => ({
  installService: vi.fn(),
  reinstallService: vi.fn(),
  uninstallService: vi.fn(),
  restartCore: vi.fn(),
}))

it.each([
  ['unknown', false, false, false, 'NotRunning', null],
  ['unavailable', false, false, true, 'NotRunning', null],
  ['notInstalled', false, false, false, 'Sidecar', null],
  ['versionMismatch', false, false, false, 'Sidecar', null],
  ['ready', true, true, true, 'NotRunning', null],
  ['ready', true, true, true, 'NotRunning', 'recovering'],
  ['ready', true, true, true, 'NotRunning', 'recoveredUnmanaged'],
  ['ready', true, true, false, 'Service', null],
  ['ready', true, true, true, 'Service', null],
] as const)(
  'renders the single CVR TUN row for %s without invoking a privileged command',
  (service, serviceUsable, tunCapable, enabled, mode, bootCorePhase) => {
    verge.enable_tun_mode = enabled
    const runState = {
      mode,
      ...(bootCorePhase ? { bootCorePhase } : {}),
      coreConnectionGeneration: mode === 'NotRunning' ? null : '123',
      service,
      serviceUnavailableReason: null,
      pendingAction: null,
      sidecarAllowed: true,
      isAdmin: false,
      opInFlight: false,
      serviceUsable,
      tunCapable,
      serviceNeedsAttention: false,
    } as const
    const readRunState = vi.fn(async () => runState)
    vi.mocked(useLinuxNativeService).mockReturnValue({
      platform: 'linux',
      runState,
      runningMode: runState.mode,
      isAdminMode: false,
      isServiceMode: mode === 'Service',
      isSidecarMode: mode === 'Sidecar',
      isTunModeAvailable: tunCapable,
      serviceNeedsAttention: false,
      mutateSystemState: readRunState,
      isLoading: service === 'unknown',
      availability: nativeServiceAvailability('linux', runState),
    })
    const markup = renderToStaticMarkup(createElement(TunServiceControls))
    const interactive =
      mode === 'Service' ||
      service === 'notInstalled' ||
      service === 'versionMismatch'
    const checked = mode === 'Service' && enabled
    const availability = nativeServiceAvailability('linux', runState)
    const gearIcon =
      availability.supported && !bootCorePhase
        ? 'SettingsRoundedIcon'
        : 'HelpOutlineRoundedIcon'
    expect(markup).toContain(gearIcon)
    expect(markup.includes('DeleteForeverRoundedIcon')).toBe(
      availability.remove,
    )
    expect(markup.includes('WarningRoundedIcon')).toBe(mode !== 'Service')
    expect(markup).not.toContain('data-setting-target="service-install"')
    expect(markup).not.toContain('data-setting-target="service-reinstall"')
    expect(markup).toContain('settings.sections.system.toggles.tunMode')
    const input = markup.match(
      /<input[^>]*aria-label="settings\.sections\.proxyControl\.fields\.tunMode"[^>]*>/,
    )
    expect(input).not.toBeNull()
    expect(input?.[0].includes('disabled=""')).toBe(!interactive)
    expect(input?.[0].includes('checked=""')).toBe(checked)
    if (bootCorePhase) expect(markup).toContain('bootCore.' + bootCorePhase)
    const status = markup.indexOf(
      checked
        ? 'PlayCircleOutlineRoundedIcon'
        : 'PauseCircleOutlineRoundedIcon',
    )
    const title = markup.indexOf(
      'settings.sections.proxyControl.fields.tunMode',
    )
    const gear = markup.indexOf(gearIcon)
    const toggle = markup.indexOf(input![0])
    expect(status).toBeGreaterThan(-1)
    expect(status).toBeLessThan(title)
    expect(title).toBeLessThan(gear)
    expect(gear).toBeLessThan(toggle)
    expect(readRunState).not.toHaveBeenCalled()
    for (const command of [
      installService,
      reinstallService,
      uninstallService,
      restartCore,
    ]) {
      expect(command).not.toHaveBeenCalled()
    }
  },
)
