import { HelpOutlineRounded } from '@mui/icons-material'
import {
  Box,
  Tab,
  Tabs,
  Typography,
  Tooltip,
  alpha,
  useTheme,
  Fade,
} from '@mui/material'
import { memo, useId, useState, FC } from 'react'
import { useTranslation } from 'react-i18next'

import ProxyControlSwitches from '@/components/shared/proxy-control-switches'
import { TunServiceControls } from '@/components/shared/tun-service-controls'
import { useLinuxNativeService } from '@/hooks/use-linux-native-service'
import { useSystemProxyState } from '@/hooks/use-system-proxy-state'
import { useVerge } from '@/hooks/use-verge'
import { showNotice } from '@/services/notice-service'

interface TabDescriptionProps {
  description: string
  tooltipTitle: string
}

// 描述文本组件
const TabDescription: FC<TabDescriptionProps> = memo(
  ({ description, tooltipTitle }) => (
    <Fade in={true} timeout={200}>
      <Typography
        variant="caption"
        component="div"
        sx={{
          width: '95%',
          textAlign: 'center',
          color: 'text.secondary',
          p: 0.8,
          borderRadius: 1,
          borderColor: 'primary.main',
          borderWidth: 1,
          borderStyle: 'solid',
          backgroundColor: 'background.paper',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          gap: 0.5,
          wordBreak: 'break-word',
          hyphens: 'auto',
        }}
      >
        {description}
        <Tooltip title={tooltipTitle}>
          <HelpOutlineRounded
            sx={{ fontSize: 14, opacity: 0.7, flexShrink: 0 }}
          />
        </Tooltip>
      </Typography>
    </Fade>
  ),
)

export const ProxyTunCard: FC = () => {
  const { t } = useTranslation()
  const theme = useTheme()
  const { indicator: systemProxyIndicator } = useSystemProxyState()
  const { availability, isTunModeAvailable } = useLinuxNativeService()
  const { verge } = useVerge()
  const tabGroupId = useId()
  const [selectedTab, setSelectedTab] = useState<'system' | 'tun'>('system')
  const activeTab = availability.supported ? selectedTab : 'system'
  const isTun = activeTab === 'tun'
  const help = isTun
    ? t('home.components.proxyTun.tooltips.tunMode')
    : t('home.components.proxyTun.tooltips.systemProxy')
  const status = isTun
    ? !isTunModeAvailable
      ? t('settings.sections.proxyControl.tooltips.tunUnavailable')
      : verge?.enable_tun_mode
        ? t('home.components.proxyTun.status.tunModeEnabled')
        : t('home.components.proxyTun.status.tunModeDisabled')
    : systemProxyIndicator
      ? t('home.components.proxyTun.status.systemProxyEnabled')
      : t('home.components.proxyTun.status.systemProxyDisabled')

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', width: '100%' }}>
      {availability.supported && (
        <Tabs
          value={activeTab}
          onChange={(_, tab: 'system' | 'tun') => setSelectedTab(tab)}
          variant="fullWidth"
          aria-label={t('settings.sections.system.title')}
        >
          <Tab
            value="system"
            id={tabGroupId + '-system'}
            aria-controls={tabGroupId + '-panel'}
            label={t('settings.sections.system.toggles.systemProxy')}
          />
          <Tab
            value="tun"
            id={tabGroupId + '-tun'}
            aria-controls={tabGroupId + '-panel'}
            label={t('settings.sections.system.toggles.tunMode')}
          />
        </Tabs>
      )}
      <Box sx={{ display: 'flex', justifyContent: 'center', my: 1 }}>
        <TabDescription description={status} tooltipTitle={help} />
      </Box>
      <Box
        role={availability.supported ? 'tabpanel' : undefined}
        id={availability.supported ? tabGroupId + '-panel' : undefined}
        aria-labelledby={
          availability.supported ? tabGroupId + '-' + activeTab : undefined
        }
        sx={{
          p: 1,
          bgcolor: alpha(theme.palette.primary.main, 0.04),
          borderRadius: 2,
        }}
      >
        {isTun ? (
          <TunServiceControls />
        ) : (
          <ProxyControlSwitches
            onError={(err) => showNotice.error(err)}
            noRightPadding
          />
        )}
      </Box>
    </Box>
  )
}
