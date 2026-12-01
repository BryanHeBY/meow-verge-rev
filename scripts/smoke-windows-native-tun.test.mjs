import assert from 'node:assert/strict'
import test from 'node:test'

import {
  assertFixtureRouteIsolation,
  isolatedFixtureConfig,
} from './smoke-windows-native-tun.mjs'

const baseline = {
  controlPlane: ['8 0.0.0.0/0 10.0.0.1 10', '8 ::/0 fe80::1 10'],
  fixture: [],
  tunCatchAll: 0,
}

test('the saved MVR overlay and synthetic profile disable automatic route and DNS hijack', () => {
  const { gui, profile } = isolatedFixtureConfig(12345)
  for (const config of [gui, profile]) {
    assert.equal(config.tun['auto-route'], false)
    assert.deepEqual(config.tun['dns-hijack'], [])
    assert.equal(Object.hasOwn(config.tun, 'route-address'), false)
  }
  assert.equal(profile.proxies[0].server, '127.0.0.1')
  assert.deepEqual(profile.rules, [
    'IP-CIDR,192.0.2.42/32,CI-fixture,no-resolve', 'MATCH,DIRECT',
  ])
})

test('only the exact fixture route to the verified adapter is accepted during traffic', () => {
  const fixture = [{ index: 101, nextHop: '0.0.0.0' }]
  assert.doesNotThrow(() => assertFixtureRouteIsolation(baseline, baseline))
  assert.doesNotThrow(() => assertFixtureRouteIsolation(baseline, { ...baseline, fixture }, 101))
  assert.throws(() => assertFixtureRouteIsolation(baseline, { ...baseline, fixture }, 102))
  assert.throws(() => assertFixtureRouteIsolation(baseline, { ...baseline, fixture }))
  assert.throws(() => assertFixtureRouteIsolation(baseline, { ...baseline, fixture: [...fixture, ...fixture] }, 101))
})

test('a changed physical default, added IPv4 or IPv6 split, or owned catch-all fails closed', () => {
  for (const controlPlane of [
    ['9 0.0.0.0/0 10.0.0.1 10', baseline.controlPlane[1]],
    [...baseline.controlPlane, '101 128.0.0.0/1 0.0.0.0 1'],
    [...baseline.controlPlane, '101 8000::/1 :: 1'],
  ]) {
    assert.throws(() => assertFixtureRouteIsolation(baseline, { ...baseline, controlPlane }))
  }
  assert.throws(() => assertFixtureRouteIsolation(baseline, { ...baseline, tunCatchAll: 1 }))
})
