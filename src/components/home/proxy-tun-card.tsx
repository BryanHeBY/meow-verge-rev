import {
  ComputerRounded,
  TroubleshootRounded,
  HelpOutlineRounded,
  SvgIconComponent,
} from '@mui/icons-material'
import {
  Box,
  Typography,
  Stack,
  Paper,
  Tooltip,
  alpha,
  useTheme,
  Fade,
} from '@mui/material'
import { type FC, memo, useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import ProxyControlSwitches from '@/components/shared/proxy-control-switches'
import { TunServiceControls } from '@/components/shared/tun-service-controls'
import { useLinuxNativeService } from '@/hooks/use-linux-native-service'
import { useSystemProxyState } from '@/hooks/use-system-proxy-state'
import { useVerifiedTunActivity } from '@/hooks/use-verified-tun-activity'
import { nativeTunPresentation } from '@/services/native-service-ui'
import { showNotice } from '@/services/notice-service'

const LOCAL_STORAGE_TAB_KEY = 'meow-verge-proxy-active-tab'

type ProxyTab = 'system' | 'tun'

interface TabButtonProps {
  id: string
  panel: string
  buttonRef: React.Ref<HTMLButtonElement>
  isActive: boolean
  onKeyDown: React.KeyboardEventHandler<HTMLButtonElement>
  onClick: () => void
  icon: SvgIconComponent
  label: string
  hasIndicator?: boolean
}

// Tab组件
const TabButton: FC<TabButtonProps> = memo(
  ({
    id,
    panel,
    buttonRef,
    isActive,
    onClick,
    onKeyDown,
    icon: Icon,
    label,
    hasIndicator = false,
  }) => (
    <Paper
      component="button"
      type="button"
      role="tab"
      id={id}
      ref={buttonRef}
      tabIndex={isActive ? 0 : -1}
      aria-selected={isActive}
      aria-controls={panel}
      onKeyDown={onKeyDown}
      elevation={isActive ? 2 : 0}
      onClick={onClick}
      sx={{
        cursor: 'pointer',
        font: 'inherit',
        border: 0,
        '&:focus-visible': {
          outline: '2px solid',
          outlineColor: 'primary.dark',
        },
        px: 2,
        py: 1,
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        gap: 1,
        bgcolor: isActive ? 'primary.main' : 'background.paper',
        color: isActive ? 'primary.contrastText' : 'text.primary',
        borderRadius: 1.5,
        flex: 1,
        maxWidth: 160,
        transition: 'all 0.2s ease-in-out',
        position: 'relative',
        '&:hover': {
          transform: 'translateY(-1px)',
          boxShadow: 1,
        },
        '&:after': isActive
          ? {
              content: '""',
              position: 'absolute',
              bottom: -9,
              left: '50%',
              width: 2,
              height: 9,
              bgcolor: 'primary.main',
              transform: 'translateX(-50%)',
            }
          : {},
      }}
    >
      <Icon fontSize="small" />
      <Typography variant="body2" sx={{ fontWeight: isActive ? 600 : 400 }}>
        {label}
      </Typography>
      {hasIndicator && (
        <Box
          sx={{
            width: 8,
            height: 8,
            borderRadius: '50%',
            bgcolor: isActive ? '#fff' : 'success.main',
            position: 'absolute',
            top: 8,
            right: 8,
          }}
        />
      )}
    </Paper>
  ),
)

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
  const [preferredTab, setPreferredTab] = useState<ProxyTab>(() =>
    localStorage.getItem(LOCAL_STORAGE_TAB_KEY) === 'tun' ? 'tun' : 'system',
  )
  const { availability, platform, runState, isLoading } =
    useLinuxNativeService()
  const presentation = nativeTunPresentation(
    platform,
    isLoading ? null : runState,
  )
  const { indicator: systemProxyIndicator } = useSystemProxyState()
  const id = useId()
  const systemButtonRef = useRef<HTMLButtonElement>(null)
  const tunButtonRef = useRef<HTMLButtonElement>(null)
  const activeTab = availability.visible ? preferredTab : 'system'
  const { active: tunEnabled } = useVerifiedTunActivity(
    isLoading ? null : runState,
    presentation.ownedCoreReady,
    presentation.observedServiceTunActive,
  )

  const select = (tab: ProxyTab) => {
    setPreferredTab(tab)
    localStorage.setItem(LOCAL_STORAGE_TAB_KEY, tab)
  }
  const onTabKey = (event: React.KeyboardEvent<HTMLButtonElement>) => {
    let next: ProxyTab
    switch (event.key) {
      case 'Home':
        next = 'system'
        break
      case 'End':
        next = 'tun'
        break
      case 'ArrowLeft':
      case 'ArrowRight':
        next = activeTab === 'system' ? 'tun' : 'system'
        break
      default:
        return
    }
    event.preventDefault()
    select(next)
    const button = next === 'system' ? systemButtonRef : tunButtonRef
    button.current?.focus()
  }
  const isTun = activeTab === 'tun'
  const status = isTun
    ? presentation.status
      ? t(presentation.status)
      : tunEnabled
        ? t('home.components.proxyTun.status.tunModeEnabled')
        : t('home.components.proxyTun.status.tunModeDisabled')
    : systemProxyIndicator
      ? t('home.components.proxyTun.status.systemProxyEnabled')
      : t('home.components.proxyTun.status.systemProxyDisabled')
  const tooltip = isTun
    ? t('home.components.proxyTun.tooltips.tunMode')
    : t('home.components.proxyTun.tooltips.systemProxy')

  return (
    <Box sx={{ display: 'flex', flexDirection: 'column', width: '100%' }}>
      {availability.visible && (
        <Stack
          role="tablist"
          aria-label={t('settings.sections.system.title')}
          direction="row"
          spacing={1}
          sx={{
            display: 'flex',
            justifyContent: 'center',
            position: 'relative',
            zIndex: 2,
          }}
        >
          <TabButton
            id={id + '-system'}
            panel={id + '-panel'}
            buttonRef={systemButtonRef}
            isActive={!isTun}
            onClick={() => select('system')}
            onKeyDown={onTabKey}
            icon={ComputerRounded}
            label={t('settings.sections.system.toggles.systemProxy')}
            hasIndicator={systemProxyIndicator}
          />
          <TabButton
            id={id + '-tun'}
            panel={id + '-panel'}
            buttonRef={tunButtonRef}
            isActive={isTun}
            onClick={() => select('tun')}
            onKeyDown={onTabKey}
            icon={TroubleshootRounded}
            label={t('settings.sections.system.toggles.tunMode')}
            hasIndicator={tunEnabled}
          />
        </Stack>
      )}

      <Box
        sx={{
          width: '100%',
          my: 1,
          position: 'relative',
          display: 'flex',
          justifyContent: 'center',
          overflow: 'visible',
        }}
      >
        <TabDescription description={status} tooltipTitle={tooltip} />
      </Box>

      <Box
        role={availability.visible ? 'tabpanel' : undefined}
        id={availability.visible ? id + '-panel' : undefined}
        aria-labelledby={
          availability.visible ? id + '-' + activeTab : undefined
        }
        sx={{
          mt: 0,
          p: 1,
          bgcolor: alpha(theme.palette.primary.main, 0.04),
          borderRadius: 2,
        }}
      >
        {isTun ? (
          <TunServiceControls noRightPadding showStatus={false} />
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
