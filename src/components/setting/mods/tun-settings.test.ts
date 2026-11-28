import { expect, it } from 'vitest'

import {
  changedTunFields,
  invalidTunDnsHijack,
  invalidTunMtu,
  readTunSettings,
  tunEditDefaults,
} from './tun-settings'

it('edits one TUN field without promoting profile-only data or rewriting aliases', () => {
  const authored = {
    stack: 'mixed',
    'auto-route': 'fake-ip',
    'dns-hijack': [],
    'outbound-interface': 'eth0',
    mtu: 1500,
  }
  const base = readTunSettings(
    authored as unknown as Partial<IConfigData['tun']>,
  )
  expect(base.stack).toBe('system')
  expect(base.autoRoute).toBe(true)
  expect(changedTunFields(base, { ...base, mtu: '1400' })).toEqual({
    mtu: 1400,
  })
  expect(changedTunFields(base, base)).toEqual({})
  expect(authored).toEqual({
    stack: 'mixed',
    'auto-route': 'fake-ip',
    'dns-hijack': [],
    'outbound-interface': 'eth0',
    mtu: 1500,
  })
})

it('resets supported Meow settings only and validates native ranges', () => {
  const original = readTunSettings()
  expect(changedTunFields(original, tunEditDefaults, true)).toEqual({
    stack: 'lwip',
    device: '',
    'auto-route': true,
    'dns-hijack': ['any:53'],
    mtu: 1500,
  })
  expect(changedTunFields(original, { ...original, dnsHijack: '' })).toEqual({
    'dns-hijack': [],
  })
  for (const accepted of ['', 'any:53,0.0.0.0:53, [::]:53', '*:53']) {
    expect(invalidTunDnsHijack(accepted)).toBe(false)
  }
  expect(invalidTunDnsHijack('127.0.0.1:53')).toBe(true)
  for (const bad of ['1279', '65536', '', '1280.1']) {
    expect(invalidTunMtu(bad)).toBe(true)
  }
  for (const valid of ['1280', '1500', '65535']) {
    expect(invalidTunMtu(valid)).toBe(false)
  }
})
