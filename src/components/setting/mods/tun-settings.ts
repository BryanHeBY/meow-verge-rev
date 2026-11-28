type TunConfig = IConfigData['tun']

const validDnsHijacks = new Set(['any:53', '*:53', '0.0.0.0:53', '[::]:53'])

export const tunEditDefaults = {
  stack: 'lwip' as 'lwip' | 'system',
  device: '',
  autoRoute: true,
  dnsHijack: 'any:53',
  mtu: '1500',
}

export type TunEditValues = typeof tunEditDefaults

export function readTunSettings(tun?: Partial<TunConfig>): TunEditValues {
  const stack = tun?.stack?.toLowerCase()
  return {
    stack: stack === 'system' || stack === 'mixed' ? 'system' : 'lwip',
    device: tun?.device ?? tunEditDefaults.device,
    autoRoute: tun?.['auto-route'] !== false,
    dnsHijack: tun?.['dns-hijack']?.join(',') ?? tunEditDefaults.dnsHijack,
    mtu: String(tun?.mtu ?? tunEditDefaults.mtu),
  }
}

const dnsHijackEntries = (value: string) =>
  value
    .split(',')
    .map((entry) => entry.trim())
    .filter(Boolean)

export function invalidTunDnsHijack(value: string) {
  return dnsHijackEntries(value).some((entry) => !validDnsHijacks.has(entry))
}

export function invalidTunMtu(value: string) {
  return !/^\d+$/.test(value) || Number(value) < 1280 || Number(value) > 65535
}

export function changedTunFields(
  original: TunEditValues,
  draft: TunEditValues,
  reset = false,
): Partial<TunConfig> {
  const patch: Partial<TunConfig> = {}
  if (reset || draft.stack !== original.stack) patch.stack = draft.stack
  if (reset || draft.device !== original.device)
    patch.device = draft.device.trim()
  if (reset || draft.autoRoute !== original.autoRoute)
    patch['auto-route'] = draft.autoRoute
  if (reset || draft.dnsHijack !== original.dnsHijack)
    patch['dns-hijack'] = dnsHijackEntries(draft.dnsHijack)
  if (reset || draft.mtu !== original.mtu) patch.mtu = Number(draft.mtu)
  return patch
}
