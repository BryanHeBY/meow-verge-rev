import { Box, Button, Stack } from '@mui/material'
import { useLockFn } from 'ahooks'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useLinuxNativeService } from '@/hooks/use-linux-native-service'
import { useVerge } from '@/hooks/use-verge'
import {
  installService,
  reinstallService,
  restartCore,
  uninstallService,
} from '@/services/cmds'
import { mutate } from '@/services/mutate'
import {
  type NativeServiceAction,
  runNativeServiceAction,
} from '@/services/native-service-ui'
import { showNotice } from '@/services/notice-service'
import type { TranslationKey } from '@/types/generated/i18n-keys'

import { SwitchRow } from './proxy-control-switches'

const actionLabels: Record<NativeServiceAction, TranslationKey> = {
  install: 'settings.sections.proxyControl.actions.installService',
  reinstall: 'layout.components.serviceMigration.reinstall',
  remove: 'settings.sections.proxyControl.actions.uninstallService',
}

export const TunServiceControls = ({
  onError,
}: {
  onError?: (err: Error) => void
}) => {
  const { t } = useTranslation()
  const { platform, availability, isTunModeAvailable, mutateSystemState } =
    useLinuxNativeService()
  const { verge, patchVerge } = useVerge()
  const [working, setWorking] = useState(false)
  const reportError = (err: unknown) => {
    if (onError && err instanceof Error) onError(err)
    else showNotice.error(err)
  }

  const changeService = useLockFn(async (action: NativeServiceAction) => {
    setWorking(true)
    try {
      const result = await mutate(
        () =>
          runNativeServiceAction(platform, action, {
            read: mutateSystemState,
            install: installService,
            reinstall: reinstallService,
            remove: uninstallService,
            restart: restartCore,
          }),
        { id: 'native-service-action', errorNotice: false },
      )
      if (!result.ok) return
      if (result.value === 'installed') {
        showNotice.success(
          'settings.feedback.notifications.clashService.installSuccess',
        )
      } else if (result.value === 'removed') {
        showNotice.success(
          'settings.feedback.notifications.clashService.uninstallSuccess',
        )
      } else if (result.value === 'unavailable') {
        showNotice.warning(
          'settings.sections.proxyControl.tooltips.tunUnavailable',
        )
      } else {
        showNotice.warning(
          'settings.feedback.notifications.clashService.permissionFallback',
          {
            reason: result.value.reason,
          },
          0,
        )
      }
    } catch (err) {
      reportError(err)
    } finally {
      try {
        await mutateSystemState()
      } catch (err) {
        reportError(err)
      } finally {
        setWorking(false)
      }
    }
  })

  if (!availability.supported) return null
  const active = Boolean(verge?.enable_tun_mode && isTunModeAvailable)

  return (
    <Box data-setting-target="settings.sections.system.toggles.tunMode">
      <SwitchRow
        label={t('settings.sections.proxyControl.fields.tunMode')}
        active={active}
        highlight={active}
        disabled={working || !availability.canToggleTun || !verge}
        infoTitle={t(
          availability.canToggleTun
            ? 'settings.sections.proxyControl.tooltips.tunMode'
            : 'settings.sections.proxyControl.tooltips.tunUnavailable',
        )}
        onToggle={async (enabled) => {
          if (working || !availability.canToggleTun || !verge) return false
          await patchVerge({ enable_tun_mode: enabled })
        }}
        onError={reportError}
      />
      <Stack direction="row" sx={{ justifyContent: 'flex-end', px: 2, pb: 1 }}>
        {(Object.keys(actionLabels) as NativeServiceAction[]).map((action) =>
          availability[action] ? (
            <Button
              key={action}
              size="small"
              color={action === 'remove' ? 'secondary' : 'primary'}
              disabled={working}
              data-setting-target={'service-' + action}
              onClick={() => void changeService(action)}
            >
              {t(actionLabels[action])}
            </Button>
          ) : null,
        )}
      </Stack>
    </Box>
  )
}
