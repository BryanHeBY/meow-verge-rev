import { RestartAltRounded } from '@mui/icons-material'
import { Button, Stack, Typography } from '@mui/material'
import { useLockFn } from 'ahooks'
import type { Ref } from 'react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BaseDialog, DialogRef } from '@/components/base'
import { useClash } from '@/hooks/use-clash'
import { restartCore } from '@/services/cmds'
import { mutate } from '@/services/mutate'

import { useSettingDialog } from '../settings-search-context'

export function ClashCoreViewer({ ref }: { ref?: Ref<DialogRef> }) {
  const { t } = useTranslation()
  const { version, mutateVersion, mutateClash } = useClash()
  const [open, setOpen] = useState(false)
  const [restarting, setRestarting] = useState(false)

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
        <Typography>{version === '-' ? 'Meow' : version}</Typography>
        <Button
          variant="contained"
          size="small"
          startIcon={<RestartAltRounded />}
          loadingPosition="start"
          loading={restarting}
          data-setting-target="core-restart"
          onClick={onRestart}
        >
          {t('shared.actions.restart')}
        </Button>
      </Stack>
    </BaseDialog>
  )
}
