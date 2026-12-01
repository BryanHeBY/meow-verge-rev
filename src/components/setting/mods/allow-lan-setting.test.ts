import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'

import { AllowLanSetting } from './allow-lan-setting'

const state = vi.hoisted(() => ({
  select: undefined as
    | ((event: { target: { value: string } }) => void)
    | undefined,
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

vi.mock('@mui/material', async (importOriginal) => {
  const mui = await importOriginal<typeof import('@mui/material')>()
  return {
    ...mui,
    NativeSelect: (props: Parameters<typeof mui.NativeSelect>[0]) => {
      state.select = props.onChange as typeof state.select
      return createElement(mui.NativeSelect, props)
    },
  }
})

const field = 'settings.sections.clash.form.fields.allowLan'
const mode = 'settings.sections.clash.form.allowLanMode'

it.each([
  [undefined, undefined, '', 'unavailable'],
  [null, true, 'inherit', 'effectiveOn'],
  [false, false, 'off', 'effectiveOff'],
  [true, false, 'on', 'effectiveOff'],
] as const)(
  'keeps saved policy %s distinct from effective policy %s',
  (override, effective, selected, status) => {
    const patchClash = vi.fn(async () => {})
    const html = renderToStaticMarkup(
      createElement(AllowLanSetting, {
        override,
        effective,
        patchClash,
        refresh: vi.fn(),
        onError: vi.fn(),
      }),
    )
    expect(html).toContain('data-setting-target="' + field + '"')
    expect(html).toContain('aria-label="' + field + '"')
    expect(html).toContain('<option value="' + selected + '" selected=""')
    expect(html).toContain(mode + '.' + status)
    expect(/<select\b[^>]*\bdisabled=""/.test(html)).toBe(
      override === undefined,
    )
    expect(patchClash).not.toHaveBeenCalled()
  },
)

it.each([
  [null, 'on', true],
  [null, 'off', false],
  [false, 'inherit', null],
] as const)(
  'writes an explicit policy from %s to %s',
  async (override, choice, expected) => {
    const patchClash = vi.fn(async () => {})
    renderToStaticMarkup(
      createElement(AllowLanSetting, {
        override,
        effective: false,
        patchClash,
        refresh: vi.fn(),
        onError: vi.fn(),
      }),
    )
    expect(state.select).toBeDefined()
    state.select?.({ target: { value: choice } })
    await vi.waitFor(() =>
      expect(patchClash).toHaveBeenCalledExactlyOnceWith({
        'allow-lan': expected,
      }),
    )
  },
)

it('keeps the choice unchanged on rejection and rereads saved and effective state', async () => {
  const error = new Error('restart failed')
  const patchClash = vi.fn(async () => {
    throw error
  })
  const refresh = vi.fn(async () => undefined)
  const onError = vi.fn()
  renderToStaticMarkup(
    createElement(AllowLanSetting, {
      override: false,
      effective: false,
      patchClash,
      refresh,
      onError,
    }),
  )
  state.select?.({ target: { value: 'on' } })
  await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce())
  expect(onError).toHaveBeenCalledExactlyOnceWith(error)
})
