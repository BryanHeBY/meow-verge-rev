import { createElement, type ReactNode } from 'react'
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

const { verge, consent } = vi.hoisted(() => ({
  verge: { enable_tun_mode: false },
  consent: { action: null as 'install' | 'reinstall' | null },
}))

vi.mock('react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('react')>()
  return {
    ...actual,
    useState: (initial: unknown) => {
      const [state, setState] = actual.useState(
        initial === null ? consent.action : initial,
      )
      return [state, setState]
    },
  }
})

vi.mock('@/components/base', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/components/base')>()
  return {
    ...actual,
    BaseDialog: ({
      open,
      title,
      okBtn,
    }: {
      open: boolean
      title: ReactNode
      okBtn: ReactNode
    }) =>
      open
        ? createElement(
            'div',
            { role: 'dialog' },
            createElement('h2', null, title),
            createElement('button', { type: 'button' }, okBtn),
          )
        : null,
  }
})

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
  ['unknown', false, false, false, 'NotRunning', null, false],
  ['unavailable', false, false, true, 'NotRunning', null, false],
  ['notInstalled', false, false, false, 'Sidecar', null, false],
  ['versionMismatch', false, false, false, 'Sidecar', null, false],
  ['ready', true, true, true, 'NotRunning', null, false],
  ['ready', true, true, true, 'NotRunning', 'recovering', false],
  ['ready', true, true, true, 'NotRunning', 'recoveredUnmanaged', false],
  ['ready', true, true, false, 'Service', null, false],
  ['ready', true, true, true, 'Service', null, false],
  ['ready', true, true, true, 'NotRunning', 'recoveredUnmanaged', true],
  ['ready', true, true, true, 'NotRunning', 'recovering', true],
  ['ready', true, true, false, 'NotRunning', 'recoveredUnmanaged', true],
  [
    'ready',
    true,
    true,
    true,
    'NotRunning',
    'recovering',
    false,
    'a'.repeat(64),
  ],
  [
    'ready',
    true,
    true,
    false,
    'NotRunning',
    'recovering',
    false,
    'a'.repeat(64),
  ],
] as const)(
  'renders the single CVR TUN row for %s without invoking a privileged command',
  (service, serviceUsable, tunCapable, enabled, mode, bootCorePhase, serviceTunObserved, scopedOfflineTunOffer?: string) => {
    verge.enable_tun_mode = enabled
    const runState = {
      mode,
      ...(bootCorePhase ? { bootCorePhase } : {}),
      serviceTunObserved,
      ...(scopedOfflineTunOffer ? { scopedOfflineTunOffer } : {}),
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
      service === 'versionMismatch' ||
      (enabled && Boolean(scopedOfflineTunOffer))
    // The switch reports saved intent. Physical activity is verified separately.
    const checked = enabled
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
    const toggle = markup.indexOf(input?.[0] ?? '')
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

it.each([
  [
    'install',
    'notInstalled',
    'settings.sections.proxyControl.actions.installService',
  ],
  [
    'reinstall',
    'versionMismatch',
    'layout.components.serviceMigration.reinstall',
  ],
] as const)(
  'labels the %s consent with its requested action',
  (action, service, label) => {
    const runState = {
      mode: 'Sidecar',
      coreConnectionGeneration: null,
      service,
      serviceUnavailableReason: null,
      pendingAction: null,
      sidecarAllowed: true,
      isAdmin: true,
      opInFlight: false,
      serviceUsable: false,
      tunCapable: false,
      serviceNeedsAttention: false,
    } as const
    vi.mocked(useLinuxNativeService).mockReturnValue({
      platform: 'windows',
      runState,
      runningMode: runState.mode,
      isAdminMode: true,
      isServiceMode: false,
      isSidecarMode: true,
      isTunModeAvailable: false,
      serviceNeedsAttention: false,
      mutateSystemState: vi.fn(async () => runState),
      isLoading: false,
      availability: nativeServiceAvailability('windows', runState),
    })
    consent.action = action
    try {
      const markup = renderToStaticMarkup(createElement(TunServiceControls))
      expect(markup).toContain(
        `<h2>${label}</h2><button type="button">${label}</button>`,
      )
      expect(markup).not.toContain('layout.components.serviceMigration.title')
    } finally {
      consent.action = null
    }
  },
)
