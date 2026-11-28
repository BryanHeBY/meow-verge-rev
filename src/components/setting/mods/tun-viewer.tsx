import {
  Alert,
  Box,
  Button,
  ButtonGroup,
  List,
  ListItem,
  ListItemText,
  TextField,
  Typography,
} from '@mui/material'
import { useLockFn } from 'ahooks'
import { type Ref, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BaseDialog, type DialogRef, Switch } from '@/components/base'
import { useClash } from '@/hooks/use-clash'
import { showNotice } from '@/services/notice-service'

import { useSettingDialog } from '../settings-search-context'

import {
  changedTunFields,
  invalidTunDnsHijack,
  invalidTunMtu,
  readTunSettings,
  tunEditDefaults,
  type TunEditValues,
} from './tun-settings'

const row = { padding: '5px 2px' }

export function TunViewer({ ref }: { ref?: Ref<DialogRef> }) {
  const { t } = useTranslation()
  const { clash, patchClash } = useClash()
  const [open, setOpen] = useState(false)
  const [saving, setSaving] = useState(false)
  const [original, setOriginal] = useState(tunEditDefaults)
  const [values, setValues] = useState(tunEditDefaults)
  const errorMtu = values.mtu !== original.mtu && invalidTunMtu(values.mtu)
  const errorDns =
    values.dnsHijack !== original.dnsHijack &&
    invalidTunDnsHijack(values.dnsHijack)

  useSettingDialog(ref, 'tun-viewer', open, () => ({
    open: () => {
      if (!clash) {
        showNotice.warning('layout.components.serviceMigration.checkingMessage')
        return
      }
      const current = readTunSettings(clash.tun)
      setOriginal(current)
      setValues(current)
      setOpen(true)
    },
    close: () => {
      if (!saving) setOpen(false)
    },
  }))

  const apply = useLockFn(async (draft: TunEditValues, reset: boolean) => {
    if (!clash || (!reset && (errorMtu || errorDns))) return
    const tun = changedTunFields(original, draft, reset)
    setSaving(true)
    try {
      if (Object.keys(tun).length) {
        await patchClash({ tun })
        showNotice.success('settings.modals.tun.messages.applied')
      }
      setOriginal(draft)
      setValues(draft)
      if (!reset) setOpen(false)
    } catch (error) {
      showNotice.error(error)
    } finally {
      setSaving(false)
    }
  })

  const close = () => {
    if (!saving) setOpen(false)
  }

  return (
    <BaseDialog
      open={open}
      title={
        <Box sx={{ display: 'flex', justifyContent: 'space-between', gap: 1 }}>
          <Typography variant="h6">{t('settings.modals.tun.title')}</Typography>
          <Button
            data-setting-target="tun-viewer-reset"
            variant="outlined"
            size="small"
            disabled={!clash || saving}
            onClick={() => void apply(tunEditDefaults, true)}
          >
            {t('shared.actions.resetToDefault')}
          </Button>
        </Box>
      }
      contentSx={{ width: 450, maxWidth: '100%' }}
      okBtn={t('shared.actions.save')}
      cancelBtn={t('shared.actions.cancel')}
      disableOk={!clash || errorMtu || errorDns}
      disableCancel={saving}
      loading={saving}
      onClose={close}
      onCancel={close}
      onOk={() => void apply(values, false)}
    >
      <span data-settings-dialog="tun-viewer" />
      <List>
        <ListItem
          data-setting-target="settings.modals.tun.fields.stack"
          sx={row}
        >
          <ListItemText primary={t('settings.modals.tun.fields.stack')} />
          <ButtonGroup
            size="small"
            sx={{ my: '4px' }}
            aria-label={t('settings.modals.tun.fields.stack')}
          >
            {(['system', 'lwip'] as const).map((stack) => (
              <Button
                key={stack}
                variant={values.stack === stack ? 'contained' : 'outlined'}
                aria-pressed={values.stack === stack}
                disabled={saving}
                onClick={() => setValues((v) => ({ ...v, stack }))}
                sx={{ textTransform: 'none' }}
              >
                {stack === 'system' ? 'System' : 'lwIP'}
              </Button>
            ))}
          </ButtonGroup>
        </ListItem>
        <ListItem
          data-setting-target="settings.modals.tun.fields.device"
          sx={row}
        >
          <ListItemText primary={t('settings.modals.tun.fields.device')} />
          <TextField
            size="small"
            sx={{ width: 250 }}
            value={values.device}
            disabled={saving}
            slotProps={{
              htmlInput: {
                'aria-label': t('settings.modals.tun.fields.device'),
                spellCheck: false,
              },
            }}
            onChange={(e) =>
              setValues((v) => ({ ...v, device: e.target.value }))
            }
          />
        </ListItem>
        <ListItem
          data-setting-target="settings.modals.tun.fields.autoRoute"
          sx={row}
        >
          <ListItemText primary={t('settings.modals.tun.fields.autoRoute')} />
          <Switch
            edge="end"
            checked={values.autoRoute}
            disabled={saving}
            slotProps={{
              input: {
                'aria-label': t('settings.modals.tun.fields.autoRoute'),
              },
            }}
            onChange={(_, autoRoute) => setValues((v) => ({ ...v, autoRoute }))}
          />
        </ListItem>
        <ListItem
          data-setting-target="settings.modals.tun.fields.dnsHijack"
          sx={row}
        >
          <ListItemText primary={t('settings.modals.tun.fields.dnsHijack')} />
          <TextField
            size="small"
            sx={{ width: 250 }}
            value={values.dnsHijack}
            disabled={saving}
            placeholder="any:53"
            error={errorDns}
            helperText={
              errorDns
                ? t('settings.modals.tun.messages.meowDnsHijack')
                : undefined
            }
            slotProps={{
              htmlInput: {
                'aria-label': t('settings.modals.tun.fields.dnsHijack'),
                spellCheck: false,
              },
            }}
            onChange={(e) =>
              setValues((v) => ({ ...v, dnsHijack: e.target.value }))
            }
          />
        </ListItem>
        <ListItem data-setting-target="settings.modals.tun.fields.mtu" sx={row}>
          <ListItemText primary={t('settings.modals.tun.fields.mtu')} />
          <TextField
            size="small"
            type="number"
            sx={{ width: 250 }}
            value={values.mtu}
            disabled={saving}
            error={errorMtu}
            helperText={
              errorMtu ? t('settings.modals.tun.messages.meowMtu') : undefined
            }
            slotProps={{
              htmlInput: {
                'aria-label': t('settings.modals.tun.fields.mtu'),
                min: 1280,
                max: 65535,
              },
            }}
            onChange={(e) => setValues((v) => ({ ...v, mtu: e.target.value }))}
          />
        </ListItem>
      </List>
      <Alert severity="info">
        {t('settings.modals.tun.messages.meowLimitedOptions')}
      </Alert>
    </BaseDialog>
  )
}
