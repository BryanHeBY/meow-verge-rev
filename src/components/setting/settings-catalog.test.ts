import { describe, expect, it } from 'vitest'

import type { RunState } from '@/services/cmds'
import { nativeServiceAvailability } from '@/services/native-service-ui'

import { searchSettings } from './settings-catalog'

const search = (query: string, platform: string, state?: RunState) =>
  searchSettings(
    query,
    platform,
    (key) => key,
    () => '',
    nativeServiceAvailability(platform, state),
  ).map(({ id }) => id)

describe('Meow settings availability', () => {
  it.each(['linux', 'windows', 'macos'])(
    'does not offer a core switch, core updater, or privileged TUN flow on %s',
    (platform) => {
      const ids = search('settings', platform)
      expect(ids).not.toContain('core-variants')
      expect(ids).not.toContain('core-upgrade')
      expect(ids).not.toContain('service-remove')
      expect(ids).not.toContain('service-install')
      expect(ids).not.toContain('service-reinstall')
      expect(ids).not.toContain(
        'settings.modals.hotkey.functions.toggleTunMode',
      )
      expect(ids).not.toContain(
        'settings.components.verge.layout.fields.tunTrayIcon',
      )
      expect(ids).not.toContain('tun-viewer-reset')
      if (platform === 'linux') {
        expect(ids).toContain('settings.sections.system.toggles.tunMode')
      } else {
        expect(ids).not.toContain('settings.sections.system.toggles.tunMode')
      }
      expect(ids).not.toContain(
        'settings.sections.clash.form.fields.updateGeoData',
      )
      expect(ids).not.toContain('settings.sections.clash.form.fields.external')
      expect(ids).not.toContain('settings.sections.clash.form.fields.webUI')
      expect(ids).not.toContain('settings.modals.misc.fields.autoCheckUpdate')
      expect(ids).not.toContain(
        'settings.components.verge.advanced.fields.checkUpdates',
      )
      expect(ids).toContain('core-restart')
      expect(ids).toContain('settings.sections.system.toggles.systemProxy')
    },
  )
})

it.each([
  ['notInstalled', 'service-install'],
  ['versionMismatch', 'service-reinstall'],
  ['ready', 'service-remove'],
] as const)(
  'finds only the current native Linux service action (%s)',
  (service, action) => {
    const ids = search('settings', 'linux', {
      mode: 'Sidecar',
      service,
      serviceUnavailableReason: null,
      pendingAction: null,
      sidecarAllowed: true,
      isAdmin: false,
      opInFlight: false,
      serviceUsable: service === 'ready',
      coreConnectionGeneration: null,
      tunCapable: service === 'ready',
      serviceNeedsAttention: false,
    })
    expect(ids).toContain(action)
    expect(ids.filter((id) => id.startsWith('service-'))).toEqual([action])
    expect(ids).toContain('settings.sections.system.toggles.tunMode')
    expect(ids).toContain('tun-viewer-reset')
    expect(ids).toContain('settings.modals.tun.fields.stack')
    expect(ids).not.toContain('settings.modals.tun.fields.autoRedirect')
  },
)

it.each(['linux', 'windows', 'macos'])(
  'finds the Allow LAN switch on %s',
  (platform) => {
    expect(search('allow-lan', platform)).toContain(
      'settings.sections.clash.form.fields.allowLan',
    )
  },
)
