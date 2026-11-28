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
  ['unknown', false, false, false],
  ['unavailable', false, false, false],
  ['notInstalled', false, false, false],
  ['versionMismatch', false, false, false],
  ['ready', true, true, false],
  ['ready', true, true, true],
] as const)(
  'renders the single CVR TUN row for %s without invoking a privileged command',
  (service, serviceUsable, tunCapable, enabled) => {
    verge.enable_tun_mode = enabled
    const runState = {
      mode: 'Sidecar',
      coreConnectionGeneration: null,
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
      isServiceMode: false,
      isSidecarMode: true,
      isTunModeAvailable: tunCapable,
      serviceNeedsAttention: false,
      mutateSystemState: readRunState,
      isLoading: service === 'unknown',
      availability: nativeServiceAvailability('linux', runState),
    })
    const markup = renderToStaticMarkup(createElement(TunServiceControls))
    if (nativeServiceAvailability('linux', runState).supported) {
      expect(markup).toContain('SettingsRoundedIcon')
      expect(markup.includes('DeleteForeverRoundedIcon')).toBe(serviceUsable)
      expect(markup.includes('WarningRoundedIcon')).toBe(!tunCapable)
      expect(markup).not.toContain('data-setting-target="service-install"')
      expect(markup).not.toContain('data-setting-target="service-reinstall"')
      expect(markup).toContain('settings.sections.system.toggles.tunMode')
      const input = markup.match(
        /<input[^>]*aria-label="settings\.sections\.proxyControl\.fields\.tunMode"[^>]*>/,
      )
      expect(input).not.toBeNull()
      expect(input?.[0]).not.toContain('disabled=""')
      expect(input?.[0].includes('checked=""')).toBe(enabled)
      const status = markup.indexOf(
        enabled
          ? 'PlayCircleOutlineRoundedIcon'
          : 'PauseCircleOutlineRoundedIcon',
      )
      const title = markup.indexOf(
        'settings.sections.proxyControl.fields.tunMode',
      )
      const gear = markup.indexOf('SettingsRoundedIcon')
      const toggle = markup.indexOf(input![0])
      expect(status).toBeGreaterThan(-1)
      expect(status).toBeLessThan(title)
      expect(title).toBeLessThan(gear)
      if (serviceUsable) {
        const trash = markup.indexOf('DeleteForeverRoundedIcon')
        expect(trash).toBeGreaterThan(gear)
        expect(trash).toBeLessThan(toggle)
      } else {
        expect(gear).toBeLessThan(toggle)
      }
    } else {
      expect(markup).toBe('')
    }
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
