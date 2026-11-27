import { ipv4, ipv6 } from 'cidr-block'
import isIP from 'validator/es/lib/isIP'
import isURL from 'validator/es/lib/isURL'

const isIpv4 = (value: string) => isIP(value, 4)
const isIpv6 = (value: string) => isIP(value, 6)

export const isValidUrl = (value: string) =>
  isURL(value.trim(), {
    protocols: ['http', 'https'],
    require_protocol: true,
    require_valid_protocol: true,
    require_host: true,
    require_tld: false,
  })

export const isValidIpCidr = (value: string): boolean => {
  const cidr = value.trim()
  const slashIndex = cidr.lastIndexOf('/')
  if (slashIndex <= 0) {
    return false
  }

  const address = cidr.slice(0, slashIndex)
  return (
    (isIpv4(address) && ipv4.isValidCIDR(cidr)) ||
    (isIpv6(address) && ipv6.isValidCIDR(cidr))
  )
}
