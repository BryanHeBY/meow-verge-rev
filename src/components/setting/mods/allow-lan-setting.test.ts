import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it, vi } from 'vitest'

import { AllowLanSetting } from './allow-lan-setting'

const state = vi.hoisted(() => ({
  change: undefined as ((event: unknown, checked: boolean) => void) | undefined,
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

vi.mock('@/components/base', async (importOriginal) => {
  const base = await importOriginal<typeof import('@/components/base')>()
  return {
    ...base,
    Switch: (props: Parameters<typeof base.Switch>[0]) => {
      state.change = props.onChange as typeof state.change
      return createElement(base.Switch, props)
    },
  }
})

const field = 'settings.sections.clash.form.fields.allowLan'

it.each([
  [undefined, false, true],
  [false, false, false],
  [true, true, false],
] as const)(
  'only shows the current core state: %s',
  (effective, checked, disabled) => {
    const patchClash = vi.fn(async () => {})
    const html = renderToStaticMarkup(
      createElement(AllowLanSetting, {
        effective,
        patchClash,
        refresh: vi.fn(),
        onError: vi.fn(),
      }),
    )
    expect(html).toContain('data-setting-target="' + field + '"')
    const input = html.match(/<input\b[^>]*>/)?.[0] ?? ''
    expect(input).toContain('role="switch"')
    expect(input).toContain('aria-label="' + field + '"')
    expect(input.includes('checked=""')).toBe(checked)
    expect(input.includes('disabled=""')).toBe(disabled)
    expect(html).not.toContain('<select')
    expect(html).not.toContain('allowLanMode.')
    expect(patchClash).not.toHaveBeenCalled()
  },
)

it.each([false, true])(
  'persists an explicit choice opposite to %s and rereads the core',
  async (effective) => {
    const patchClash = vi.fn(async () => {})
    const refresh = vi.fn(async () => undefined)
    renderToStaticMarkup(
      createElement(AllowLanSetting, {
        effective,
        patchClash,
        refresh,
        onError: vi.fn(),
      }),
    )
    state.change?.(null, !effective)
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce())
    expect(patchClash).toHaveBeenCalledExactlyOnceWith({
      'allow-lan': !effective,
    })
  },
)

it('reports a rejected change and rereads the core', async () => {
  const error = new Error('restart failed')
  const patchClash = vi.fn(async () => {
    throw error
  })
  const refresh = vi.fn(async () => undefined)
  const onError = vi.fn()
  renderToStaticMarkup(
    createElement(AllowLanSetting, {
      effective: false,
      patchClash,
      refresh,
      onError,
    }),
  )
  state.change?.(null, true)
  await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce())
  expect(onError).toHaveBeenCalledExactlyOnceWith(error)
})
