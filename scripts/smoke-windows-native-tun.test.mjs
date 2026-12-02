import assert from 'node:assert/strict'
import test from 'node:test'
import { once } from 'node:events'
import { createConnection } from 'node:net'

import {
  assertFixtureRouteIsolation,
  assertLoopbackOnlyFixtureListener,
  createFixturePeer,
  isolatedFixtureConfig,
  parseSavedAllowLan,
  fixtureRouteAction,
} from './smoke-windows-native-tun.mjs'

const baseline = {
  controlPlane: ['8 0.0.0.0/0 10.0.0.1 10', '8 ::/0 fe80::1 10'],
  fixture: [],
  tunCatchAll: 0,
}

test('LAN restart fixture re-arms an absent route, but rejects surviving foreign or changed default routes', () => {
  const visible = { ...baseline, fixture: [{ index: 20, nextHop: '0.0.0.0' }] }
  assert.equal(fixtureRouteAction(baseline, visible, 20), 'reuse')
  assert.equal(fixtureRouteAction(baseline, baseline, 21), 'create')
  assert.throws(() => fixtureRouteAction(baseline, visible, 21), /exact fixture host route/)
  assert.throws(() => fixtureRouteAction(baseline, { ...baseline, controlPlane: [] }, 21), /default\/split/)
})

test('native LAN evidence accepts only persisted top-level booleans', () => {
  assert.equal(parseSavedAllowLan('{"allow-lan":false}'), false)
  assert.equal(parseSavedAllowLan('allow-lan: true\r\ntun:\r\n  allow-lan: false\r\n'), true)
  assert.equal(parseSavedAllowLan('tun:\n  allow-lan: true\n'), undefined)
  assert.equal(parseSavedAllowLan('allow-lan: true\nallow-lan: false\n'), undefined)
  assert.equal(parseSavedAllowLan('allow-lan: "true"\n'), undefined)
})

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

test('the fixture starts with the persisted LAN switch Off', () => {
  const { gui, profile } = isolatedFixtureConfig(12345)
  assert.equal(gui['allow-lan'], false)
  assert.equal(Object.hasOwn(profile, 'allow-lan'), false)
})

test('socket evidence requires the live exact owner and loopback, not absence or wildcard', () => {
  const listener = { pid: 83, address: '127.0.0.1' }
  assert.doesNotThrow(() => assertLoopbackOnlyFixtureListener([listener], 83))
  assert.throws(() => assertLoopbackOnlyFixtureListener([], 83), /actually be listening/)
  assert.throws(() => assertLoopbackOnlyFixtureListener([listener], 84), /proven core/)
  for (const address of ['0.0.0.0', '::', '10.0.0.2']) {
    assert.throws(() => assertLoopbackOnlyFixtureListener([{ ...listener, address }], 83), /loopback only/)
  }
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

async function withFixturePeer(body) {
  const { proxy, receipts } = createFixturePeer()
  proxy.listen(0, '127.0.0.1')
  await once(proxy, 'listening')
  const socket = createConnection(proxy.address().port, '127.0.0.1')
  socket.setTimeout(2000, () => socket.destroy(new Error('loopback fixture timeout')))
  socket.on('error', () => {})
  try {
    await once(socket, 'connect')
    await body(socket, receipts)
  } finally {
    socket.destroy()
    await new Promise((resolve) => proxy.close(resolve))
  }
}

test('fixture peer accepts CONNECT then unchanged origin-form HTTP over a loopback tunnel', async () => {
  await withFixturePeer(async (socket, receipts) => {
    const response = once(socket, 'data')
    socket.write('CONNECT 192.0.2.')
    socket.write('42:80 HTTP/1.1\r\nHost: 192.0.2.42:80\r\n\r\n')
    assert.equal((await response)[0].toString(), 'HTTP/1.1 200 Connection Established\r\n\r\n')
    const received = []
    socket.on('data', (data) => received.push(data))
    const end = once(socket, 'end')
    socket.write('GET /mvr-native-tun-fixture HTTP/1.1\r\nHost: 192.0.2.42\r\nConnection: close\r\n\r\n')
    await end
    assert.match(Buffer.concat(received).toString(), /^HTTP\/1\.1 204 No Content\r\n/)
    assert.deepEqual(receipts, { connections: 1, connect: 1, request: 1, rejected: 0 })
  })
})

test('fixture peer rejects unexpected authority and the obsolete absolute-GET exchange', async () => {
  for (const request of [
    'CONNECT 192.0.2.43:80 HTTP/1.1\r\nHost: 192.0.2.43:80\r\n\r\n',
    'GET http://192.0.2.42/mvr-native-tun-fixture HTTP/1.1\r\nHost: 192.0.2.42\r\n\r\n',
  ]) {
    await withFixturePeer(async (socket, receipts) => {
      const closed = new Promise((resolve) => socket.once('close', resolve))
      const chunks = []
      socket.on('data', (data) => chunks.push(data))
      socket.write(request)
      await closed
      assert.equal(chunks.length, 0)
      assert.deepEqual(receipts, { connections: 1, connect: 0, request: 0, rejected: 1 })
    })
  }
})
