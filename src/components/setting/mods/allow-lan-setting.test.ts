import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'

import { AllowLanSetting } from './allow-lan-setting'

const testState = vi.hoisted(() => ({
  toggle: undefined as
    | ((event: unknown, checked: boolean) => Promise<void>)
    | undefined,
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

vi.mock('@/components/base', async (importOriginal) => {
  const base = await importOriginal<typeof import('@/components/base')>()
  return {
    ...base,
    Switch: (props: Parameters<typeof base.Switch>[0]) => {
      testState.toggle = props.onChange as typeof testState.toggle
      return createElement(base.Switch, props)
    },
  }
})

it.each([undefined, false, true])(
  'shows only the confirmed Allow LAN value (%s)',
  (value) => {
    const patchClash = vi.fn(async () => {})
    const html = renderToStaticMarkup(
      createElement(AllowLanSetting, {
        value,
        patchClash,
        refresh: vi.fn(),
        onError: vi.fn(),
      }),
    )
    expect(html).toContain(
      'data-setting-target="settings.sections.clash.form.fields.allowLan"',
    )
    const input = html.match(
      /<input[^>]*aria-label="settings\.sections\.clash\.form\.fields\.allowLan"[^>]*>/,
    )?.[0]
    expect(input).toBeDefined()
    expect(input?.includes('checked=""')).toBe(value === true)
    expect(input?.includes('disabled=""')).toBe(value === undefined)
    expect(patchClash).not.toHaveBeenCalled()
  },
)

it('persists only allow-lan and rereads runtime after an error', async () => {
  const error = new Error('reload failed')
  const patchClash = vi.fn(async () => {
    throw error
  })
  const refresh = vi.fn(async () => undefined)
  const onError = vi.fn()
  renderToStaticMarkup(
    createElement(AllowLanSetting, {
      value: false,
      patchClash,
      refresh,
      onError,
    }),
  )
  expect(testState.toggle).toBeDefined()
  await testState.toggle?.({}, true)
  expect(patchClash).toHaveBeenCalledExactlyOnceWith({ 'allow-lan': true })
  expect(onError).toHaveBeenCalledExactlyOnceWith(error)
  expect(refresh).toHaveBeenCalledOnce()
})
