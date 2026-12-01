import { NativeSelect, Stack, Typography } from '@mui/material'
import { useLockFn } from 'ahooks'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { TooltipIcon } from '@/components/base'

import { SettingItem } from './setting-comp'

type Policy = 'inherit' | 'on' | 'off'

interface Props {
  override?: boolean | null
  effective?: boolean | null
  patchClash: (patch: { 'allow-lan': boolean | null }) => Promise<void>
  refresh: () => Promise<unknown>
  onError: (error: Error) => void
}

export function AllowLanSetting({
  override,
  effective,
  patchClash,
  refresh,
  onError,
}: Props) {
  const { t } = useTranslation()
  const [updating, setUpdating] = useState(false)
  const label = t('settings.sections.clash.form.fields.allowLan')
  const hint = t('settings.sections.clash.form.tooltips.allowLan')
  const policy: Policy = override == null ? 'inherit' : override ? 'on' : 'off'

  const change = useLockFn(async (next: Policy) => {
    if (override === undefined || next === policy) return
    setUpdating(true)
    try {
      // Keep the read-back selection until the owned apply has completed.
      await patchClash({
        'allow-lan': next === 'inherit' ? null : next === 'on',
      })
    } catch (error) {
      onError(error instanceof Error ? error : new Error(String(error)))
      await refresh().catch(() => undefined)
    } finally {
      setUpdating(false)
    }
  })

  return (
    <SettingItem
      data-setting-target="settings.sections.clash.form.fields.allowLan"
      label={label}
      extra={<TooltipIcon title={hint} sx={{ opacity: '0.7' }} />}
    >
      <Stack direction="column" sx={{ py: 0.5, alignItems: 'end' }}>
        <NativeSelect
          value={override === undefined ? '' : policy}
          disabled={override === undefined || updating}
          inputProps={{ 'aria-label': label }}
          onChange={({ target }) => {
            const next = target.value
            if (next === 'inherit' || next === 'on' || next === 'off') {
              void change(next)
            }
          }}
        >
          {override === undefined && <option value="">—</option>}
          <option value="inherit">
            {t('settings.sections.clash.form.allowLanMode.inherit')}
          </option>
          <option value="on">
            {t('settings.sections.clash.form.allowLanMode.on')}
          </option>
          <option value="off">
            {t('settings.sections.clash.form.allowLanMode.off')}
          </option>
        </NativeSelect>
        <Typography variant="caption" color="text.secondary">
          {effective === true
            ? t('settings.sections.clash.form.allowLanMode.effectiveOn')
            : effective === false
              ? t('settings.sections.clash.form.allowLanMode.effectiveOff')
              : t('settings.sections.clash.form.allowLanMode.unavailable')}
        </Typography>
      </Stack>
    </SettingItem>
  )
}
