import { DeleteForeverRounded, WarningRounded } from '@mui/icons-material'
import { Alert, Box } from '@mui/material'
import { useLockFn } from 'ahooks'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BaseDialog, type DialogRef, TooltipIcon } from '@/components/base'
import { TunViewer } from '@/components/setting/mods/tun-viewer'
import { useLinuxNativeService } from '@/hooks/use-linux-native-service'
import { useVerge } from '@/hooks/use-verge'
import { useVerifiedTunActivity } from '@/hooks/use-verified-tun-activity'
import {
  installService,
  reinstallService,
  restartCore,
  uninstallService,
} from '@/services/cmds'
import { mutate } from '@/services/mutate'
import {
  type NativeServiceAction,
  nativeTunPresentation,
  runNativeServiceAction,
  separateTunIntentAndActivity,
} from '@/services/native-service-ui'
import { showNotice } from '@/services/notice-service'

import { SwitchRow } from './proxy-control-switches'

type ServiceRequest = Exclude<NativeServiceAction, 'remove'>

export const TunServiceControls = ({
  onError,
  noRightPadding = false,
  showStatus = true,
}: {
  onError?: (err: Error) => void
  noRightPadding?: boolean
  showStatus?: boolean
}) => {
  const { t } = useTranslation()
  const { platform, availability, runState, mutateSystemState, isLoading } =
    useLinuxNativeService()
  const { verge, patchVerge } = useVerge()
  const tunRef = useRef<DialogRef>(null)
  const [working, setWorking] = useState(false)
  const [requested, setRequested] = useState<ServiceRequest | null>(null)
  const consentActionLabel = t(
    requested === 'reinstall'
      ? 'layout.components.serviceMigration.reinstall'
      : 'settings.sections.proxyControl.actions.installService',
  )

  const reportError = (err: unknown) => {
    if (onError && err instanceof Error) onError(err)
    else showNotice.error(err)
  }

  const changeService = useLockFn(async (action: NativeServiceAction) => {
    setWorking(true)
    try {
      const result = await mutate(
        () =>
          runNativeServiceAction(
            platform,
            action,
            {
              read: mutateSystemState,
              install: installService,
              reinstall: reinstallService,
              remove: uninstallService,
              restart: restartCore,
            },
            action === 'remove'
              ? { kind: 'service-only' }
              : {
                  kind: 'enable-tun',
                  enableTun: () => patchVerge({ enable_tun_mode: true }),
                },
          ),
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
          { reason: result.value.reason },
          0,
        )
      }
    } catch (err) {
      reportError(err)
    } finally {
      setRequested(null)
      try {
        await mutateSystemState()
      } catch (err) {
        reportError(err)
      } finally {
        setWorking(false)
      }
    }
  })

  const presentation = nativeTunPresentation(
    platform,
    isLoading ? null : runState,
  )
  const activity = useVerifiedTunActivity(
    isLoading ? null : runState,
    presentation.ownedCoreReady,
    presentation.observedServiceTunActive,
  )
  if (!availability.visible) return null
  if (
    platform === 'windows' &&
    !isLoading &&
    runState?.service === 'unavailable'
  ) {
    return (
      <Alert severity="info">
        {t('settings.sections.proxyControl.tooltips.windowsTunPackageRequired')}
      </Alert>
    )
  }

  const { checked, highlighted } = separateTunIntentAndActivity(
    Boolean(verge?.enable_tun_mode),
    activity.active,
  )
  const canTurnOffOffline =
    presentation.canTurnOffOffline && Boolean(verge?.enable_tun_mode)
  const requestAction = availability.install
    ? 'install'
    : availability.reinstall
      ? 'reinstall'
      : null
  const unavailable = t(
    'settings.sections.proxyControl.tooltips.tunUnavailable',
  )

  return (
    <Box
      data-setting-target="settings.sections.system.toggles.tunMode"
      sx={{ width: '100%', pr: noRightPadding ? 1 : 2 }}
    >
      <SwitchRow
        label={t('settings.sections.proxyControl.fields.tunMode')}
        active={checked}
        highlight={highlighted}
        disabled={
          working ||
          !verge ||
          (!presentation.canToggle && !canTurnOffOffline && !requestAction)
        }
        infoTitle={t('settings.sections.proxyControl.tooltips.tunMode')}
        onInfoClick={
          availability.supported && !runState.bootCorePhase
            ? () => tunRef.current?.open()
            : undefined
        }
        extraIcons={
          <>
            {!presentation.canToggle && (
              <TooltipIcon
                title={
                  presentation.status ? t(presentation.status) : unavailable
                }
                icon={WarningRounded}
                sx={{ color: 'warning.main', ml: 1 }}
              />
            )}
            {availability.remove && (
              <TooltipIcon
                title={t(
                  'settings.sections.proxyControl.actions.uninstallService',
                )}
                icon={DeleteForeverRounded}
                color="secondary"
                data-setting-target="service-remove"
                onClick={() => void changeService('remove')}
                sx={{ ml: 1 }}
              />
            )}
          </>
        }
        onToggle={async (enabled) => {
          if (working || !verge) return false
          if (!enabled && canTurnOffOffline) {
            const offer = runState.scopedOfflineTunOffer
            if (!offer) return false
            await patchVerge({ enable_tun_mode: false }, offer)
            await mutateSystemState()
            return
          }
          if (!presentation.canToggle) {
            if (enabled && requestAction) setRequested(requestAction)
            return false
          }
          const fresh = await mutateSystemState()
          if (!nativeTunPresentation(platform, fresh).canToggle) return false
          await patchVerge({ enable_tun_mode: enabled })
          await activity.refresh()
        }}
        onError={reportError}
      />
      {showStatus && presentation.status && !requestAction && (
        <Alert role="status" severity="info">
          {t(presentation.status)}
        </Alert>
      )}
      <TunViewer ref={tunRef} />
      <BaseDialog
        open={requested !== null}
        title={
          platform === 'windows'
            ? consentActionLabel
            : t('layout.components.serviceMigration.title')
        }
        okBtn={consentActionLabel}
        cancelBtn={t('shared.actions.cancel')}
        disableCancel={working}
        loading={working}
        onOk={() => {
          if (requested) void changeService(requested)
        }}
        onClose={() => {
          if (!working) setRequested(null)
        }}
        onCancel={() => setRequested(null)}
      >
        <Alert severity="warning">{unavailable}</Alert>
      </BaseDialog>
    </Box>
  )
}
