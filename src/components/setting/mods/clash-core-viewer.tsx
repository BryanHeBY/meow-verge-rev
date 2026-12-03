import { RestartAltRounded, SystemUpdateAltRounded } from '@mui/icons-material'
import { Button, Stack, Typography } from '@mui/material'
import { useLockFn } from 'ahooks'
import type { Ref } from 'react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BaseDialog, DialogRef } from '@/components/base'
import { useClash } from '@/hooks/use-clash'
import { restartCore, upgradeClashCore } from '@/services/cmds'
import { mutate } from '@/services/mutate'
import { showNotice } from '@/services/notice-service'
import { useRunState } from '@/store/app-store-context'

import { useSettingDialog } from '../settings-search-context'

export function ClashCoreViewer({ ref }: { ref?: Ref<DialogRef> }) {
  const { t } = useTranslation()
  const { version, mutateVersion, mutateClash } = useClash()
  const runState = useRunState()
  const [open, setOpen] = useState(false)
  const [restarting, setRestarting] = useState(false)
  const [upgrading, setUpgrading] = useState(false)

  useSettingDialog(ref, 'clash-core-viewer', open, () => ({
    open: () => setOpen(true),
    close: () => setOpen(false),
  }))

  const onRestart = useLockFn(async () => {
    setRestarting(true)
    try {
      const result = await mutate(() => restartCore(), {
        id: 'restart-core',
        successNotice: t(
          'settings.feedback.notifications.clash.restartSuccess',
        ),
      })
      if (result.ok) void Promise.all([mutateVersion(), mutateClash()])
    } finally {
      setRestarting(false)
    }
  })

  const onUpgrade = useLockFn(async () => {
    setUpgrading(true)
    try {
      await mutate(upgradeClashCore, {
        id: 'restart-core',
        onFulfilled: (report) => {
          showNotice.success(
            report.upgraded
              ? t('settings.feedback.notifications.clash.versionUpdated')
              : t('settings.feedback.notifications.clash.alreadyLatestVersion'),
          )
        },
      })
    } catch {
      // The shared mutation handler reports the error.
    } finally {
      setUpgrading(false)
    }
  })

  return (
    <BaseDialog
      open={open}
      title={t('settings.sections.clash.form.fields.clashCore')}
      contentSx={{ width: { xs: 260, sm: 400 }, userSelect: 'text' }}
      disableOk
      cancelBtn={t('shared.actions.close')}
      onClose={() => setOpen(false)}
      onCancel={() => setOpen(false)}
    >
      <Stack
        direction="row"
        sx={{ alignItems: 'center', justifyContent: 'space-between' }}
        data-settings-dialog="clash-core-viewer"
      >
        <Typography>{version === '-' ? 'MeowZ' : version}</Typography>
        {runState?.mode === 'Sidecar' && !runState.isAdmin && (
          <Button
            variant="contained"
            size="small"
            startIcon={<SystemUpdateAltRounded />}
            loadingPosition="start"
            loading={upgrading}
            disabled={restarting || runState.opInFlight}
            data-setting-target="core-upgrade"
            onClick={onUpgrade}
          >
            {t('shared.actions.upgrade')}
          </Button>
        )}
        <Button
          variant="contained"
          size="small"
          startIcon={<RestartAltRounded />}
          loadingPosition="start"
          loading={restarting}
          disabled={upgrading}
          data-setting-target="core-restart"
          onClick={onRestart}
        >
          {t('shared.actions.restart')}
        </Button>
      </Stack>
    </BaseDialog>
  )
}
