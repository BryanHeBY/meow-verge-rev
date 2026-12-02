import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'

import ProxyControlSwitches from './proxy-control-switches'

const { state } = vi.hoisted(() => ({
  state: { requested: false, indicator: false },
}))

vi.mock('@/hooks/use-system-proxy-state', () => ({
  useSystemProxyState: () => ({ ...state, toggleSystemProxy: vi.fn() }),
}))
vi.mock('@/hooks/use-system-state', () => ({
  useSystemState: () => ({
    runState: { mode: 'NotRunning' },
    isLoading: false,
  }),
}))
vi.mock('@/components/setting/mods/sysproxy-viewer', () => ({
  SysproxyViewer: () => null,
}))
vi.mock('@/services/notice-service', () => ({ showNotice: {} }))
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

describe('system proxy switch', () => {
  it('keeps the saved ON choice visible while the offline core starts and after the OS proxy restores', () => {
    state.requested = true
    state.indicator = false
    const offline = renderToStaticMarkup(createElement(ProxyControlSwitches))
    expect(offline).toMatch(/<input[^>]*checked=""/)
    expect(offline).toContain('PauseCircleOutlineRoundedIcon')

    state.indicator = true
    const restored = renderToStaticMarkup(createElement(ProxyControlSwitches))
    expect(restored).toMatch(/<input[^>]*checked=""/)
    expect(restored).toContain('PlayCircleOutlineRoundedIcon')
  })

  it('keeps the saved OFF choice even when the previous OS reading is still ON', () => {
    state.requested = false
    state.indicator = true
    const closing = renderToStaticMarkup(createElement(ProxyControlSwitches))
    expect(closing).not.toMatch(/<input[^>]* checked=""/)
    expect(closing).toContain('PlayCircleOutlineRoundedIcon')
  })
})
