// Run only on an ephemeral, administrator GitHub-hosted Windows x64 runner.
// This is an installed-app test, not a code-path shortcut through the core CLI.
import { spawn, execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, readdir, writeFile, access } from 'node:fs/promises'
import { createServer, createConnection } from 'node:net'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import assert from 'node:assert/strict'

const run = promisify(execFile)
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const DEST = '192.0.2.42' // RFC 5737 fixture; never connected without owned route proof.
const FIXTURE_PREFIX = DEST + '/32'
const DEVICE = 'MvrCiTun'
const FIXTURE_MIXED_PORT = 17890
const CONTROL_PLANE_PREFIXES = [
  '0.0.0.0/0', '0.0.0.0/1', '128.0.0.0/1', '::/0', '::/1', '8000::/1',
]
const SERVICE = 'meow_verge_service'
const PROOF = '/mvr-native-tun-fixture'

async function poll(label, attempt, timeout = 45_000) {
  const deadline = Date.now() + timeout
  let detail
  while (Date.now() < deadline) {
    try {
      const result = await attempt()
      if (result) return result
    } catch (error) {
      if (error.code === 'ERR_ASSERTION') throw error
      detail = error.message
    }
    await delay(350)
  }
  throw new Error(`Timed out waiting for ${label}${detail ? `: ${detail}` : ''}`)
}

async function ps(code) {
  const { stdout } = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command',
    "$ErrorActionPreference = 'Stop'; " + code], { timeout: 15_000 })
  return stdout.trim()
}

async function capture() {
  return JSON.parse(await ps(`
    $service = Get-CimInstance Win32_Service -Filter "Name='${SERVICE}'";
    $tun = @(Get-NetAdapter -IncludeHidden | Where-Object { $_.Name -eq '${DEVICE}' });
    $index = @($tun | ForEach-Object ifIndex);
    $allRoutes = @(Get-NetRoute -PolicyStore ActiveStore);
    $controlPlane = @($allRoutes | Where-Object {
      $_.DestinationPrefix -in @(${CONTROL_PLANE_PREFIXES.map((prefix) => "'" + prefix + "'").join(',')})
    } | ForEach-Object { "$($_.InterfaceIndex) $($_.DestinationPrefix) $($_.NextHop) $($_.RouteMetric)" } |
      Sort-Object -Unique);
    $fixture = @($allRoutes | Where-Object DestinationPrefix -eq '${FIXTURE_PREFIX}' |
      ForEach-Object { @{ index = $_.InterfaceIndex; nextHop = $_.NextHop } });
    $tunCatchAll = @($allRoutes | Where-Object {
      $_.InterfaceIndex -in $index -and $_.DestinationPrefix -in @(${CONTROL_PLANE_PREFIXES.map((prefix) => "'" + prefix + "'").join(',')})
    });
    $core = @(Get-CimInstance Win32_Process -Filter "Name='verge-meow.exe'" |
      ForEach-Object { @{pid = $_.ProcessId; owner = $_.ParentProcessId; path = $_.ExecutablePath} });
    @{ servicePid = $(if ($service) { $service.ProcessId } else { 0 });
       serviceExists = [bool]$service; tun = $index; controlPlane = $controlPlane;
       fixture = $fixture; tunCatchAll = $tunCatchAll.Count; core = $core } |
        ConvertTo-Json -Compress -Depth 5
  `))
}

export function assertFixtureRouteIsolation(baseline, observed, owned = null) {
  assert.ok(baseline.controlPlane.some((row) => row.includes(' 0.0.0.0/0 ')),
    'a physical IPv4 default route snapshot is required')
  assert.deepEqual(observed.controlPlane, baseline.controlPlane, 'default/split route sentinel changed')
  assert.equal(observed.tunCatchAll, 0, 'the test adapter must not own a default or split route')
  assert.deepEqual(observed.fixture, owned == null ? [] : [{ index: owned, nextHop: '0.0.0.0' }],
    'the exact fixture host route is reserved for the test-owned adapter')
}

// On a core restart the adapter can change, or Windows can reuse its
// interface index. Never reuse a surviving route unless it is still owned.
export function fixtureRouteAction(baseline, snapshot, index) {
  assert.ok(Number.isSafeInteger(index) && index > 0, 'verified Windows adapter index required')
  assertFixtureRouteIsolation(baseline, snapshot, snapshot.fixture.length ? index : null)
  return snapshot.fixture.length ? 'reuse' : 'create'
}

function combineFailures(primary, cleanup) {
  if (!primary) return cleanup
  return new AggregateError([primary, cleanup], `${primary.message}; cleanup also failed: ${cleanup.message}`)
}

async function configureFixtureRoute(index) {
  assert.ok(Number.isSafeInteger(index) && index > 0, 'verified Windows adapter index required')
  await ps(`New-NetRoute -DestinationPrefix '${FIXTURE_PREFIX}' -InterfaceIndex ${index}
    -NextHop '0.0.0.0' -PolicyStore ActiveStore | Out-Null`.replace(/\n\s*/g, ' '))
}

async function removeFixtureRoute(index) {
  assert.ok(Number.isSafeInteger(index) && index > 0, 'verified Windows adapter index required')
  await ps(`$route = @(Get-NetRoute -PolicyStore ActiveStore | Where-Object {
      $_.DestinationPrefix -eq '${FIXTURE_PREFIX}' -and $_.InterfaceIndex -eq ${index} -and $_.NextHop -eq '0.0.0.0'
    });
    if ($route) {
      try { $route | Remove-NetRoute -Confirm:$false }
      catch {
        $stillPresent = @(Get-NetRoute -PolicyStore ActiveStore | Where-Object {
          $_.DestinationPrefix -eq '${FIXTURE_PREFIX}' -and $_.InterfaceIndex -eq ${index} -and $_.NextHop -eq '0.0.0.0'
        });
        if ($stillPresent.Count -ne 0) { throw }
      }
    }`.replace(/\n\s*/g, ' '))
}

async function fixtureRouteIndex() {
  return Number(await ps(`(Find-NetRoute -RemoteIPAddress '${DEST}' | Where-Object DestinationPrefix | Select-Object -First 1).InterfaceIndex`))
}

async function privateDiagnosticTail(file) {
  try {
    const text = await readFile(file, 'utf8')
    return text.split(/\r?\n/).filter((line) =>
      /failed|error|panic|webview|Edge|singleton|启动|窗口/i.test(line))
      .slice(-8).map((line) => line.replace(/(secret|token|authorization|password)\s*[:=]\s*\S+/gi, '$1=[redacted]').slice(0, 260))
  } catch {
    return []
  }
}

// Store only a bounded tree for the owned synthetic app (never browser/desktop contents).
async function recordUiEvidence(app, phase) {
  try {
    const root = join(process.env.RUNNER_TEMP, 'mvr-native-tun-evidence')
    const value = await nativeUi(app, 'snapshot')
    await mkdir(root, { recursive: true })
    await writeFile(join(root, phase + '.json'), JSON.stringify({
      phase, pid: app.pid, observed: value ? JSON.parse(value) : null,
    }, null, 2))
  } catch (error) {
    console.warn(`Owned native UI evidence unavailable at ${phase}: ${error.code ?? error.name}`)
  }
}

async function nativeUi(app, action) {
  if (app.exitCode !== null || app.signalCode !== null) {
    throw new Error(`Installed app exited before native UI action ${action}: ${app.exitCode ?? app.signalCode}`)
  }
  const { stdout } = await run(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-Sta', '-File',
      join(process.cwd(), 'scripts', 'windows-native-tun-uia.ps1'),
      '-AppProcessId', String(app.pid), '-Action', action],
    { timeout: 10_000 },
  )
  return stdout.trim()
}

async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', resolve)
  })
  return server.address().port
}

export function isolatedFixtureConfig(peer) {
  const tun = { device: DEVICE, stack: 'system', 'auto-route': false, 'dns-hijack': [] }
  return {
    gui: { mode: 'rule', ipv6: false, 'mixed-port': FIXTURE_MIXED_PORT, 'allow-lan': false, tun },
    profile: {
      mode: 'rule', 'log-level': 'warning', 'mixed-port': FIXTURE_MIXED_PORT,
      proxies: [{ name: 'CI-local-proxy', type: 'http', server: '127.0.0.1', port: peer }],
      'proxy-groups': [{ name: 'CI-fixture', type: 'select', proxies: ['CI-local-proxy'] }],
      rules: [`IP-CIDR,${FIXTURE_PREFIX},CI-fixture,no-resolve`, 'MATCH,DIRECT'],
      tun,
    },
  }
}

async function writeFixture(dataRoot, peer) {
  await mkdir(join(dataRoot, 'profiles'), { recursive: true })
  await writeFile(join(dataRoot, 'verge.yaml'),
    'language: en\nenable_system_proxy: false\nenable_proxy_guard: false\n' +
    'enable_tun_mode: false\nenable_auto_launch: false\nenable_silent_start: false\nauto_check_update: false\nenable_global_hotkey: true\nhotkeys: ["quit,Ctrl+Shift+F9"]\n')
  await writeFile(join(dataRoot, 'profiles.yaml'),
    'current: Lfixture\nitems:\n- uid: Lfixture\n  type: local\n  name: Native-Fixture.yaml\n  file: fixture.yaml\n  updated: 1795840000\n')
  const { gui, profile } = isolatedFixtureConfig(peer)
  // MVR overlays saved config.yaml TUN fields over the profile. Seed both
  // explicitly: an absent config.yaml would make the default globally route.
  await writeFile(join(dataRoot, 'config.yaml'), JSON.stringify(gui))
  await writeFile(join(dataRoot, 'profiles', 'fixture.yaml'), JSON.stringify(profile))
}

export function parseSavedAllowLan(source) {
  try {
    return JSON.parse(source)?.['allow-lan']
  } catch {
    // Runtime settings are a YAML mapping. Only a single top-level boolean is evidence.
    const matches = [...source.matchAll(/^allow-lan: *(true|false) *(?:#.*)?\r?$/gm)]
    if (matches.length === 1) return matches[0][1] === 'true'
  }
}

async function readSavedAllowLan(path) {
  return parseSavedAllowLan(await readFile(path, 'utf8'))
}

async function mixedListenerOwners() {
  return JSON.parse(await ps(`
    $rows = @(Get-NetTCPConnection -State Listen -LocalPort ${FIXTURE_MIXED_PORT} -ErrorAction SilentlyContinue |
      ForEach-Object { @{ address = $_.LocalAddress; pid = $_.OwningProcess } });
    ConvertTo-Json -InputObject $rows -Compress
  `))
}

export function assertLoopbackOnlyFixtureListener(rows, corePid) {
  assert.ok(Number.isSafeInteger(corePid) && corePid > 0, 'a proven service core PID is required')
  assert.ok(rows.length > 0, 'the test-owned mixed port must actually be listening')
  assert.ok(rows.every(({ pid, address }) =>
    pid === corePid && ['127.0.0.1', '::1'].includes(address)),
  'the test-owned mixed port must belong to the proven core and listen on loopback only')
}

export function createFixturePeer() {
  const receipts = { connections: 0, connect: 0, request: 0, rejected: 0 }
  const proxy = createServer((socket) => {
    receipts.connections += 1
    let pending = ''
    let stage = 'connect'
    socket.setTimeout(3000, () => socket.destroy())
    socket.on('error', () => {})
    const reject = () => {
      receipts.rejected += 1
      socket.destroy()
    }
    socket.on('data', (data) => {
      pending += data.toString('latin1')
      if (pending.length > 8192) return reject()
      for (let end; (end = pending.indexOf('\r\n\r\n')) !== -1;) {
        const [line, ...headers] = pending.slice(0, end).split('\r\n')
        pending = pending.slice(end + 4)
        if (stage === 'connect') {
          const authority = `${DEST}:80`
          if (line !== `CONNECT ${authority} HTTP/1.1` ||
              !headers.some((header) => header.toLowerCase() === `host: ${authority}`)) return reject()
          receipts.connect += 1
          stage = 'request'
          socket.write('HTTP/1.1 200 Connection Established\r\n\r\n')
        } else if (stage === 'request') {
          if (line !== `GET ${PROOF} HTTP/1.1` ||
              !headers.some((header) => header.toLowerCase() === `host: ${DEST}`)) return reject()
          receipts.request += 1
          stage = 'done'
          socket.end('HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
          return
        } else {
          return reject()
        }
      }
    })
  })
  return { proxy, receipts }
}

function directFixtureRequest() {
  return new Promise((resolve, reject) => {
    const socket = createConnection({ host: DEST, port: 80 })
    let response = ''
    socket.setTimeout(2500, () => socket.destroy(new Error('Captured request timed out')))
    socket.on('error', reject)
    socket.on('connect', () => socket.write(`GET ${PROOF} HTTP/1.1\r\nHost: ${DEST}\r\nConnection: close\r\n\r\n`))
    socket.on('data', (data) => { response += data.toString('ascii') })
    socket.on('end', () => resolve(response.startsWith('HTTP/1.1 204 ')))
  })
}

async function digest(path) {
  return createHash('sha256').update(await readFile(path)).digest('hex')
}

async function main() {
  assert.equal(process.platform, 'win32')
  assert.equal(process.arch, 'x64')
  assert.equal(process.env.GITHUB_ACTIONS, 'true')
  assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted')
  assert.ok(process.env.RUNNER_TEMP, 'isolated runner temp must exist')
  assert.equal(await ps('[bool]([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)'), 'True', 'the fresh runner must be elevated')
  const baseline = await capture()
  assert.equal(baseline.serviceExists, false)
  assert.equal(baseline.tun.length + baseline.core.length, 0)
  assertFixtureRouteIsolation(baseline, baseline)
  assert.deepEqual(await mixedListenerOwners(), [], 'fixture mixed port must start unused')
  console.log('VERIFIED clean baseline and physical default/split route sentinel')
  const installDir = join(process.env.ProgramFiles, 'Meow Verge Rev')
  const dataDir = join(process.env.APPDATA, 'io.github.bryanheby.meow-verge-rev')
  for (const path of [installDir, dataDir]) {
    assert.equal(await access(path).then(() => true, () => false), false, 'runner storage must start clean')
  }
  const release = join('target', 'x86_64-pc-windows-msvc', 'release', 'bundle', 'nsis')
  const files = (await readdir(release)).filter((file) => file.endsWith('.exe'))
  assert.equal(files.length, 1, 'exactly one opt-in NSIS package is expected')
  await run(join(process.cwd(), release, files[0]), ['/S'], { timeout: 180_000 })
  const executable = join(installDir, 'meow-verge-rev.exe')
  const packagedDigest = await digest(join(installDir, 'verge-meow.exe'))
  const expectedAppDigest = process.env.MVR_EXPECTED_PACKAGED_APP_SHA256 ?? ''


  const { proxy, receipts } = createFixturePeer()
  let app
  let fixtureRouteOwner
  let appOutput = ''
  let failure
  try {
    assert.match(expectedAppDigest, /^[a-f0-9]{64}$/, 'expected exact packaged application digest')
    assert.equal(await digest(executable), expectedAppDigest, 'installed app matches the NSIS payload')
    if (process.env.MVR_EXPECTED_PACKAGED_CORE_SHA256) {
      assert.equal(packagedDigest, process.env.MVR_EXPECTED_PACKAGED_CORE_SHA256,
        'the installed core must match the archived package evidence')
    }
    console.log('VERIFIED opt-in system-wide installer and exact packaged core', packagedDigest)
    await writeFixture(dataDir, await listen(proxy))
    const appEnv = Object.fromEntries(Object.entries(process.env).filter(([name]) =>
      !name.toLowerCase().endsWith('_proxy') && !name.toUpperCase().startsWith('WEBVIEW2_')))
    app = spawn(executable, [], { cwd: installDir, env: appEnv, stdio: ['ignore', 'pipe', 'pipe'] })
    let launchError
    for (const output of [app.stdout, app.stderr]) {
      output.on('data', (bytes) => {
        appOutput = (appOutput + bytes.toString('utf8')).slice(-1600)
      })
    }
    app.on('error', (error) => { launchError = error })
    console.log('Launched installed app process', app.pid ?? 'pending')
    const act = (action) => {
      if (launchError) throw launchError
      return nativeUi(app, action)
    }
    const readSwitch = async () => {
      const result = await act('switch')
      return result ? JSON.parse(result) : null
    }
    await poll('Home TUN tab via Windows accessibility', async () => (await act('tab')) === 'ok')
    const initialSwitch = await poll('enabled TUN/service entry via Windows accessibility', async () => {
      const state = await readSwitch()
      return state?.enabled && state
    })
    assert.equal(initialSwitch.checked, false)
    const beforeConsent = await capture()
    assert.equal(beforeConsent.serviceExists, false, 'fixture must start before explicit service consent')
    assertFixtureRouteIsolation(baseline, beforeConsent)
    await recordUiEvidence(app, 'before-consent')
    await poll('open installed TUN consent via Windows accessibility', async () => (await act('enable')) === 'ok')
    await recordUiEvidence(app, 'after-toggle')
    await poll('activate visible Install Service button', async () => (await act('install')) === 'ok')
    console.log('VERIFIED installed app submitted its visible service consent action')
    await poll('Windows service after UI consent', async () => (await capture()).servicePid, 100_000)
    console.log('VERIFIED service registered and running after explicit consent')
    if (!(await readSwitch())?.checked) {
      const switchState = await poll('enabled TUN switch after service install', async () => {
        const state = await readSwitch()
        return state?.enabled && state
      })
      if (!switchState.checked) {
        await poll('enable TUN from the installed switch', async () => (await act('enable')) === 'ok')
      }
    }

    const owned = await poll('verified service core and TUN adapter', async () => {
      const result = await capture()
      assertFixtureRouteIsolation(baseline, result)
      if (!result.servicePid || result.tun.length !== 1 || !(await readSwitch())?.checked) return
      const core = result.core.find((item) => item.path && item.owner === result.servicePid)
      if (!core || (await digest(core.path)) !== packagedDigest) return
      return result.tun[0]
    })
    console.log('VERIFIED approved service-owned core, active Wintun and unchanged default/split routes')
    // The fixture, not the product, creates this single throwaway host route.
    fixtureRouteOwner = owned
    await configureFixtureRoute(owned)
    assertFixtureRouteIsolation(baseline, await capture(), owned)
    console.log('VERIFIED test-owned 192.0.2.42/32; no default or split route change')
    await poll('synthetic HTTP from Windows TCP through owned TUN', async () => {
      assertFixtureRouteIsolation(baseline, await capture(), owned)
      if ((await fixtureRouteIndex()) !== owned) return false
      return directFixtureRequest()
    })
    assertFixtureRouteIsolation(baseline, await capture(), owned)
    assert.ok(receipts.connect >= 1 && receipts.request >= 1,
      'local synthetic peer observed CONNECT authority and tunneled origin-form request')
    console.log('VERIFIED synthetic CONNECT and origin-form request counts', JSON.stringify(receipts))
    console.log('VERIFIED Windows TCP through the test-owned host route received local HTTP 204')
    const lanState = await capture()
    assertFixtureRouteIsolation(baseline, lanState, owned)
    const lanCores = lanState.core.filter(({ owner }) => owner === lanState.servicePid)
    assert.equal(lanCores.length, 1, 'one service-owned core proves the active mixed listener')
    assert.equal(await digest(lanCores[0].path), packagedDigest)
    assertLoopbackOnlyFixtureListener(await mixedListenerOwners(), lanCores[0].pid)
    console.log('VERIFIED active packaged core listens on the test-owned mixed port only on loopback')
    // Preserve the original Home TUN flow. Visit Settings only after traffic is proved.
    async function selectLan(action, checked) {
      const { stdout } = await run('powershell.exe',
        ['-NoProfile', '-NonInteractive', '-Sta', '-File',
          join(process.cwd(), 'scripts', 'windows-installed-branding-lan.ps1'),
          '-AppProcessId', String(app.pid), '-ExpectedSha256', expectedAppDigest, '-Action', action],
        { timeout: 90_000 })
      const result = JSON.parse(stdout)
      assert.equal(result.exeSha256.toLowerCase(), expectedAppDigest)
      assert.deepEqual(result.allowLan, { checked, visible: true, enabled: true })
      assert.equal(result.launchIcon.length, 4)
      return result
    }
    async function verifyLiveAndSavedLan(expected) {
      await poll(`live service-owned mixed listener and saved allow-lan=${expected}`, async () => {
        const snapshot = await capture()
        const cores = snapshot.core.filter(({ owner }) => owner === snapshot.servicePid)
        if (!snapshot.servicePid || snapshot.tun.length !== 1 || cores.length !== 1 ||
            !cores[0].path || await digest(cores[0].path) !== packagedDigest) return false
        const adapter = snapshot.tun[0]
        const routeAction = fixtureRouteAction(baseline, snapshot, adapter)
        const rows = await mixedListenerOwners()
        if (!rows.length || !rows.every(({ pid }) => pid === cores[0].pid)) return false
        const correctBinding = expected
          ? rows.some(({ address }) => ['0.0.0.0', '::'].includes(address))
          : rows.every(({ address }) => ['127.0.0.1', '::1'].includes(address))
        if (!correctBinding || (await readSavedAllowLan(join(dataDir, 'config.yaml'))) !== expected) return false
        if (routeAction === 'create') {
          fixtureRouteOwner = adapter
          await configureFixtureRoute(adapter)
        } else {
          fixtureRouteOwner = adapter
        }
        assertFixtureRouteIsolation(baseline, await capture(), adapter)
        if ((await fixtureRouteIndex()) !== adapter || !(await directFixtureRequest())) return false
        assertFixtureRouteIsolation(baseline, await capture(), adapter)
        return true
      })
      console.log('VERIFIED native Allow LAN switch, live service listener and persisted value:', expected)
    }
    const branding = await selectLan('Inspect', false)
    console.log('VERIFIED installed Desktop icon at both shell sizes', JSON.stringify(branding.launchIcon))
    await verifyLiveAndSavedLan(false)
    let transitionFailure
    try {
      await selectLan('Enable', true)
      await verifyLiveAndSavedLan(true)
    } catch (error) {
      transitionFailure = error
    }
    try {
      await selectLan('Disable', false)
      await verifyLiveAndSavedLan(false)
    } catch (error) {
      transitionFailure = combineFailures(transitionFailure, error)
    }
    if (transitionFailure) throw transitionFailure
    assertFixtureRouteIsolation(baseline, await capture(), fixtureRouteOwner)
    // Use the configured application Quit shortcut, not debugger IPC or a forced exit.
    await poll('installed app accepts native Quit shortcut', async () => (await act('quit')) === 'ok')
    await poll('native application and TUN cleanup', async () => {
      const result = await capture()
      if (app.exitCode !== 0 || result.tun.length !== 0 || result.core.length !== 0 || result.fixture.length !== 0) return false
      assertFixtureRouteIsolation(baseline, result)
      return true
    }, 60_000)
    fixtureRouteOwner = undefined
    console.log('VERIFIED ordinary application quit removed the core, adapter and test-owned route')
  } catch (error) {
    if (app) await recordUiEvidence(app, 'failure')
    console.error('Installed desktop UI Automation evidence:', JSON.stringify({
      pid: app?.pid, exitCode: app?.exitCode, fixturePeer: receipts,
      namedControls: app ? await nativeUi(app, 'snapshot').catch(() => null) : null,
      appLog: await privateDiagnosticTail(join(dataDir, 'logs', 'latest.log')),
      output: appOutput.replace(/(secret|token|authorization|password)\s*[:=]\s*\S+/gi, '$1=[redacted]'),
    }))
    failure = error
  } finally {
    async function cleanup(step) {
      try { await step() }
      catch (error) { failure = combineFailures(failure, error) }
    }
    await cleanup(async () => {
      if (fixtureRouteOwner != null) await removeFixtureRoute(fixtureRouteOwner)
    })
    app?.kill()
    proxy.close()
    await cleanup(async () => {
      if (!(await capture()).serviceExists) return
      // Only the packaged helper should remove the service installed by the app.
      await run(join(installDir, 'resources', 'meow-verge-service-uninstall.exe'), [], { timeout: 90_000 })
      await poll('test service removed by its packaged helper', async () => !(await capture()).serviceExists)
    })
    await cleanup(async () => {
      await run(join(installDir, 'uninstall.exe'), ['/S'], { timeout: 120_000 })
      assertFixtureRouteIsolation(baseline, await capture())
      console.log('VERIFIED package uninstall and final route sentinel')
    })
  }
  if (failure) throw failure
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
