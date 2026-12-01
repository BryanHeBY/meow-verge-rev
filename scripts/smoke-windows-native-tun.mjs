// Run only on an ephemeral, administrator GitHub-hosted Windows x64 runner.
// This is an installed-app test, not a code-path shortcut through the core CLI.
import { spawn, execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, readFile, readdir, writeFile, access } from 'node:fs/promises'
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
const SWITCH = '[data-setting-target="settings.sections.system.toggles.tunMode"] input[role="switch"]'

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

async function webviewDiagnostics(app, directory, expectedPort, browserLog, output) {
  const snapshot = await ps(String.raw`
    $appProcess = Get-CimInstance Win32_Process -Filter "ProcessId=${app.pid ?? 0}";
    $runner = Get-CimInstance Win32_Process -Filter "ProcessId=${process.pid}";
    $runtime = @(Get-ChildItem 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients','HKCU:\SOFTWARE\Microsoft\EdgeUpdate\Clients' -ErrorAction SilentlyContinue |
      Get-ItemProperty -ErrorAction SilentlyContinue | Where-Object { $_.name -match 'WebView2' } | ForEach-Object pv | Sort-Object -Unique);
    $related = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" |
      Where-Object { $_.ParentProcessId -eq ${app.pid ?? 0} -or $_.CommandLine -match '--remote-debugging-port=${expectedPort}(\s|$)' } |
      ForEach-Object { @{pid=$_.ProcessId; parent=$_.ParentProcessId; session=$_.SessionId;
        requestedPort=($_.CommandLine -match '--remote-debugging-port=${expectedPort}(\s|$)')} });
    $listeners = @(Get-NetTCPConnection -State Listen -LocalPort ${expectedPort} -ErrorAction SilentlyContinue |
      ForEach-Object { @{address=$_.LocalAddress; pid=$_.OwningProcess} });
    @{ child=$appProcess.ProcessId; childSession=$appProcess.SessionId; runnerSession=$runner.SessionId;
       webviewRuntime=$runtime; browsers=$related; listeners=$listeners } | ConvertTo-Json -Compress -Depth 5
  `).catch((error) => `Process snapshot failed: ${error.code ?? error.name}`)
  console.error('Installed desktop launch evidence:', JSON.stringify({
    exitCode: app.exitCode, signal: app.signalCode, snapshot,
    output: output.replace(/(secret|token|authorization|password)\s*[:=]\s*\S+/gi, '$1=[redacted]'),
    appLog: await privateDiagnosticTail(join(directory, 'logs', 'latest.log')),
    browserLog: await privateDiagnosticTail(browserLog),
  }))
}

async function waitForInstalledWebview(app, port, launchFailure) {
  const deadline = Date.now() + 90_000
  let observation = 'no listener response'
  while (Date.now() < deadline) {
    if (launchFailure()) throw new Error(`Installed app could not launch: ${launchFailure().code ?? launchFailure().name}`)
    if (app.exitCode !== null || app.signalCode !== null) {
      throw new Error(`Installed app exited before WebView2 connected: ${app.exitCode ?? app.signalCode}`)
    }
    try {
      const endpoint = `http://127.0.0.1:${port}`
      const result = await fetch(`${endpoint}/json/list`, { signal: AbortSignal.timeout(1500) })
      if (!result.ok) {
        observation = `DevTools target list returned HTTP ${result.status}`
      } else {
        const targets = await result.json()
        const page = targets.find((target) => target.type === 'page' &&
          /^(?:https?:\/\/tauri\.localhost|tauri:\/\/localhost)(?:[/:]|$)/.test(target.url))
        if (page?.webSocketDebuggerUrl) return page.webSocketDebuggerUrl
        observation = `CDP connected; ${targets.length} target(s), no installed Tauri page`
      }
    } catch (error) {
      observation = `DevTools loopback unavailable: ${error.cause?.code ?? error.code ?? error.name}`
    }
    await delay(350)
  }
  throw new Error(`Timed out waiting for installed WebView2: ${observation}`)
}

function cdp(url) {
  const ws = new WebSocket(url)
  let serial = 0
  const pending = new Map()
  ws.addEventListener('message', (event) => {
    const message = JSON.parse(event.data)
    if (!message.id || !pending.has(message.id)) return
    const { resolve, reject, timer } = pending.get(message.id)
    pending.delete(message.id)
    clearTimeout(timer)
    if (message.error) reject(new Error(message.error.message))
    else resolve(message.result)
  })
  const opened = new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true })
    ws.addEventListener('error', () => reject(new Error('WebView2 devtools socket unavailable')), { once: true })
  })
  const call = async (method, params) => {
    await opened
    const id = ++serial
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id)
        reject(new Error(`WebView2 command timed out: ${method}`))
      }, 4_000)
      pending.set(id, { resolve, reject, timer })
      ws.send(JSON.stringify({ id, method, params }))
    })
  }
  return {
    async evaluate(expression, awaitPromise = true) {
      const result = await call('Runtime.evaluate', { expression, awaitPromise, returnByValue: true })
      if (result.exceptionDetails) throw new Error('The installed application rejected the UI operation')
      return result.result.value
    },
    close() { ws.close() },
  }
}

async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', resolve)
  })
  return server.address().port
}

async function loopbackPort() {
  const server = createServer()
  const port = await listen(server)
  await new Promise((resolve) => server.close(resolve))
  return port
}

async function writeFixture(dataRoot, peer) {
  await mkdir(join(dataRoot, 'profiles'), { recursive: true })
  await writeFile(join(dataRoot, 'verge.yaml'),
    'language: en\nenable_system_proxy: false\nenable_proxy_guard: false\n' +
    'enable_tun_mode: false\nenable_auto_launch: false\nenable_silent_start: false\nauto_check_update: false\n')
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
  console.log('VERIFIED opt-in system-wide installer and exact packaged core', packagedDigest)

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
  let ui
  try {
    await writeFixture(dataDir, await listen(proxy))
    const port = await loopbackPort()
    const browserDir = await mkdtemp(join(process.env.RUNNER_TEMP, 'mvr-webview2-'))
    const browserLog = join(browserDir, 'chromium.log')
    const appEnv = Object.fromEntries(Object.entries(process.env).filter(([name]) =>
      !name.toLowerCase().endsWith('_proxy') && !name.toUpperCase().startsWith('WEBVIEW2_')))
    // Separate browser profile: no reused WebView process or locked inherited
    // UDF can hide the per-launch CDP port on the disposable native runner.
    appEnv.WEBVIEW2_USER_DATA_FOLDER = browserDir
    appEnv.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = `--remote-debugging-port=${port} --enable-logging --log-file="${browserLog}"`
    app = spawn(executable, [], { cwd: installDir, env: appEnv, stdio: ['ignore', 'pipe', 'pipe'] })
    let launchError
    let appOutput = ''
    for (const output of [app.stdout, app.stderr]) {
      output.on('data', (bytes) => {
        appOutput = (appOutput + bytes.toString('utf8')).slice(-1600)
      })
    }
    app.on('error', (error) => { launchError = error })
    console.log('Launched installed app process', app.pid ?? 'pending')
    let endpoint
    try {
      endpoint = await waitForInstalledWebview(app, port, () => launchError)
    } catch (error) {
      await webviewDiagnostics(app, dataDir, port, browserLog, appOutput)
      throw error
    }
    console.log('VERIFIED installed WebView2 renderer attached')
    ui = cdp(endpoint)
    const evaluate = (...args) => ui.evaluate(...args)
    const target = `document.querySelector(${JSON.stringify(SWITCH)})`
    const runtime = () => evaluate("window.__TAURI_INTERNALS__.invoke('get_runtime_state')")
    await poll('Home TUN tab', () => evaluate(
      "(() => { const tab = document.querySelector('[role=tab][id$=\"-tun\"]'); if (!tab) return false; tab.click(); return true })()"))
    await poll('visible enabled TUN/service entry', () => evaluate(`Boolean(${target} && !${target}.disabled)`))
    assert.equal(await evaluate(`${target}.checked`), false)
    if (!(await runtime()).serviceUsable) {
      await evaluate(`${target}.click()`)
      await poll('explicit service-install consent dialog', () => evaluate(
        "(() => { const button = [...document.querySelectorAll('[role=dialog] button')].find((button) => button.textContent.trim() === 'Install Service'); if (!button || button.disabled) return false; button.click(); return true })()"))
      await poll('trusted Windows service', async () => (await runtime()).serviceUsable, 100_000)
      if (!(await evaluate(`${target}.checked`))) {
        // Candidate builds that finish service installation before enabling TUN.
        await poll('enabled TUN switch after service install', () => evaluate(`Boolean(${target} && !${target}.disabled)`))
        await evaluate(`${target}.click()`)
      }
    } else {
      await evaluate(`${target}.click()`)
    }

    const owned = await poll('verified service core, TUN adapter and route', async () => {
      const result = await capture()
      const state = await runtime()
      if (state.mode !== 'Service' || !state.serviceUsable || !state.coreConnectionGeneration ||
          !result.servicePid || result.tun.length !== 1 || !(await evaluate(`${target}.checked`))) return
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
    // Native app exit action (same application command as Quit), not a forced process stop.
    await evaluate("(window.__TAURI_INTERNALS__.invoke('exit_app'), true)", false)
    await poll('native application and TUN cleanup', async () => {
      const result = await capture()
      return app.exitCode === 0 && result.tun.length === 0 &&
        result.core.length === 0 && JSON.stringify(result.routes) === JSON.stringify(baseline.routes)
    }, 60_000)
    console.log('VERIFIED application quit retired the owned core, adapter and routes')
  } finally {
    ui?.close()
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
