import { describe, expect, it } from 'vitest'

import { searchSettings } from './settings-catalog'

const search = (query: string, platform: string) =>
  searchSettings(
    query,
    platform,
    (key) => key,
    () => '',
  ).map(({ id }) => id)

describe('Meow settings availability', () => {
  it.each(['linux', 'windows', 'macos'])(
    'does not offer a core switch, core updater, or privileged TUN flow on %s',
    (platform) => {
      const ids = search('settings', platform)
      expect(ids).not.toContain('core-variants')
      expect(ids).not.toContain('core-upgrade')
      expect(ids).not.toContain('service-uninstall')
      expect(ids).not.toContain('tun-viewer-reset')
      expect(ids).not.toContain('settings.sections.system.toggles.tunMode')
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
