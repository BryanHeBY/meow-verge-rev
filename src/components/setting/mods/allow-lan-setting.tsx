import { useLockFn } from 'ahooks'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { Switch, TooltipIcon } from '@/components/base'

import { SettingItem } from './setting-comp'

interface Props {
  effective?: boolean | null
  patchClash: (patch: { 'allow-lan': boolean }) => Promise<void>
  refresh: () => Promise<unknown>
  onError: (error: Error) => void
}

export function AllowLanSetting({
  effective,
  patchClash,
  refresh,
  onError,
}: Props) {
  const { t } = useTranslation()
  const [updating, setUpdating] = useState(false)
  const label = t('settings.sections.clash.form.fields.allowLan')
  const hint = t('settings.sections.clash.form.tooltips.allowLan')
  const change = useLockFn(async (next: boolean) => {
    if (effective == null || next === effective) return
    setUpdating(true)
    try {
      await patchClash({ 'allow-lan': next })
    } catch (error) {
      onError(error instanceof Error ? error : new Error(String(error)))
    } finally {
      await refresh().catch(() => undefined)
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
        checked={effective === true}
        disabled={effective == null || updating}
        slotProps={{ input: { role: 'switch', 'aria-label': label } }}
        onChange={(_, enabled) => void change(enabled)}
      />
    </SettingItem>
  )
}
