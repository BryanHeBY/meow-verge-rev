// Run only on an ephemeral, administrator GitHub-hosted Windows x64 runner.
// This is an installed-app test, not a code-path shortcut through the core CLI.
import { spawn, execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, readFile, readdir, writeFile, access } from 'node:fs/promises'
import { createServer, createConnection } from 'node:net'
import { join } from 'node:path'
import { promisify } from 'node:util'
import assert from 'node:assert/strict'

const run = promisify(execFile)
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const DEST = '192.0.2.42' // RFC 5737 fixture; never connected without owned route proof.
const DEVICE = 'MvrCiTun'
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
    $routes = @(Get-NetRoute -ErrorAction SilentlyContinue | Where-Object {
      $_.InterfaceIndex -in $index -or $_.DestinationPrefix -in @('0.0.0.0/1','128.0.0.0/1','${DEST}/32')
    } | ForEach-Object { "$($_.InterfaceIndex) $($_.DestinationPrefix) $($_.NextHop)" } | Sort-Object -Unique);
    $core = @(Get-CimInstance Win32_Process -Filter "Name='verge-meow.exe'" |
      ForEach-Object { @{owner = $_.ParentProcessId; path = $_.ExecutablePath} });
    @{ servicePid = $(if ($service) { $service.ProcessId } else { 0 });
       serviceExists = [bool]$service; tun = $index; routes = $routes; core = $core } |
        ConvertTo-Json -Compress -Depth 5
  `))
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

async function writeFixture(dataRoot, peer) {
  await mkdir(join(dataRoot, 'profiles'), { recursive: true })
  await writeFile(join(dataRoot, 'verge.yaml'),
    'language: en\nenable_system_proxy: false\nenable_proxy_guard: false\n' +
    'enable_tun_mode: false\nenable_auto_launch: false\nenable_silent_start: false\nauto_check_update: false\nenable_global_hotkey: true\nhotkeys: ["quit,Ctrl+Shift+F9"]\n')
  await writeFile(join(dataRoot, 'profiles.yaml'),
    'current: Lfixture\nitems:\n- uid: Lfixture\n  type: local\n  name: Native-Fixture.yaml\n  file: fixture.yaml\n  updated: 1795840000\n')
  await writeFile(join(dataRoot, 'profiles', 'fixture.yaml'), JSON.stringify({
    mode: 'rule', 'allow-lan': false, 'log-level': 'warning',
    proxies: [{ name: 'CI-local-proxy', type: 'http', server: '127.0.0.1', port: peer }],
    'proxy-groups': [{ name: 'CI-fixture', type: 'select', proxies: ['CI-local-proxy'] }],
    rules: ['MATCH,CI-fixture'],
    tun: { device: DEVICE, stack: 'system', 'auto-route': true, 'dns-hijack': [] },
  }))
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


  let receipts = 0
  const proxy = createServer((socket) => {
    let request = ''
    socket.setTimeout(3000, () => socket.destroy())
    socket.on('error', () => {})
    socket.on('data', (data) => {
      request += data.toString('ascii')
      if (request.length > 8192) return socket.destroy()
      if (!request.includes('\r\n\r\n')) return
      if (!request.startsWith(`GET http://${DEST}${PROOF} HTTP/`)) return socket.destroy()
      receipts += 1
      socket.end('HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
    })
  })
  let app
  let appOutput = ''
  try {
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
    assert.equal((await capture()).serviceExists, false, 'fixture must start before explicit service consent')
    await recordUiEvidence(app, 'before-consent')
    await poll('open installed TUN consent via Windows accessibility', async () => (await act('enable')) === 'ok')
    await recordUiEvidence(app, 'after-toggle')
    await poll('activate visible Install Service button', async () => (await act('install')) === 'ok')
    await poll('Windows service after UI consent', async () => (await capture()).servicePid, 100_000)
    if (!(await readSwitch())?.checked) {
      const switchState = await poll('enabled TUN switch after service install', async () => {
        const state = await readSwitch()
        return state?.enabled && state
      })
      if (!switchState.checked) {
        await poll('enable TUN from the installed switch', async () => (await act('enable')) === 'ok')
      }
    }

    const owned = await poll('verified service core, TUN adapter and route', async () => {
      const result = await capture()
      if (!result.servicePid || result.tun.length !== 1 || !(await readSwitch())?.checked) return
      const core = result.core.find((item) => item.path && item.owner === result.servicePid)
      if (!core || (await digest(core.path)) !== packagedDigest) return
      if ((await fixtureRouteIndex()) !== result.tun[0]) return
      return result.tun[0]
    })
    await poll('synthetic HTTP from Windows TCP through owned TUN', async () => {
      if ((await fixtureRouteIndex()) !== owned) return false
      return directFixtureRequest()
    })
    assert.ok(receipts >= 1, 'local synthetic proxy must see the requested fixture')
    console.log('VERIFIED Windows TUN UI, approved service-owned binary, owned route and local HTTP 204')
    // Use the configured application Quit shortcut, not debugger IPC or a forced exit.
    await poll('installed app accepts native Quit shortcut', async () => (await act('quit')) === 'ok')
    await poll('native application and TUN cleanup', async () => {
      const result = await capture()
      return app.exitCode === 0 && result.tun.length === 0 &&
        result.core.length === 0 && JSON.stringify(result.routes) === JSON.stringify(baseline.routes)
    }, 60_000)
    console.log('VERIFIED application quit retired the owned core, adapter and routes')
  } catch (error) {
    if (app) await recordUiEvidence(app, 'failure')
    console.error('Installed desktop UI Automation evidence:', JSON.stringify({
      pid: app?.pid, exitCode: app?.exitCode,
      namedControls: app ? await nativeUi(app, 'snapshot').catch(() => null) : null,
      appLog: await privateDiagnosticTail(join(dataDir, 'logs', 'latest.log')),
      output: appOutput.replace(/(secret|token|authorization|password)\s*[:=]\s*\S+/gi, '$1=[redacted]'),
    }))
    throw error
  } finally {
    app?.kill()
    proxy.close()
    if ((await capture()).serviceExists) {
      // The test explicitly installed the service from the UI; remove it via
      // the matching packaged helper, not a generic delete-service command.
      await run(join(installDir, 'resources', 'meow-verge-service-uninstall.exe'), [], { timeout: 90_000 })
      await poll('test service removed by its packaged helper', async () => !(await capture()).serviceExists)
    }
    await run(join(installDir, 'uninstall.exe'), ['/S'], { timeout: 120_000 })
  }
}

main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
