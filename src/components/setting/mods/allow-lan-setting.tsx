import { useLockFn } from 'ahooks'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { Switch, TooltipIcon } from '@/components/base'

import { SettingItem } from './setting-comp'

interface Props {
  value?: boolean
  patchClash: (patch: { 'allow-lan': boolean }) => Promise<void>
  refresh: () => Promise<unknown>
  onError: (error: Error) => void
}

export function AllowLanSetting({
  value,
  patchClash,
  refresh,
  onError,
}: Props) {
  const { t } = useTranslation()
  const [updating, setUpdating] = useState(false)
  const label = t('settings.sections.clash.form.fields.allowLan')
  const hint = t('settings.sections.clash.form.tooltips.allowLan')

  const change = useLockFn(async (checked: boolean) => {
    setUpdating(true)
    try {
      // Keep showing the confirmed runtime value until the persisted patch
      // succeeds and the existing runtime query revalidates.
      await patchClash({ 'allow-lan': checked })
    } catch (error) {
      onError(error instanceof Error ? error : new Error(String(error)))
      // Recover the authoritative value even if the patch failed after a reload.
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
      <Switch
        edge="end"
        checked={value === true}
        disabled={value === undefined || updating}
        slotProps={{ input: { 'aria-label': label } }}
        onChange={(_, checked) => change(checked)}
      />
    </SettingItem>
  )
}
