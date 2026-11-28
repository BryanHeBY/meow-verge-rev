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

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))
vi.mock('@/components/setting/mods/sysproxy-viewer', () => ({
  SysproxyViewer: () => null,
}))
vi.mock('@/hooks/use-linux-native-service', () => ({
  useLinuxNativeService: vi.fn(),
}))
vi.mock('@/hooks/use-verge', () => ({
  useVerge: () => ({ verge: { enable_tun_mode: false }, patchVerge: vi.fn() }),
}))
vi.mock('@/services/cmds', () => ({
  installService: vi.fn(),
  reinstallService: vi.fn(),
  uninstallService: vi.fn(),
  restartCore: vi.fn(),
}))

it.each([
  ['unknown', false, false, ''],
  ['unavailable', false, false, ''],
  ['notInstalled', false, false, 'service-install'],
  ['versionMismatch', false, false, 'service-reinstall'],
  ['ready', true, true, 'service-remove'],
] as const)(
  'renders %s without invoking a privileged command',
  (service, serviceUsable, tunCapable, label) => {
    const runState = {
      mode: 'Sidecar',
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
    if (label) {
      expect(markup).toContain(label)
      expect(markup).toContain('settings.sections.system.toggles.tunMode')
      const input = markup.match(
        /<input[^>]*aria-label="settings\.sections\.proxyControl\.fields\.tunMode"[^>]*>/,
      )
      expect(input).not.toBeNull()
      expect(input?.[0].includes('disabled=""')).toBe(!tunCapable)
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
