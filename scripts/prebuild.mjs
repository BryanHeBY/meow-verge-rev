import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import fsp from 'node:fs/promises'
import path from 'node:path'

import { HttpsProxyAgent } from 'https-proxy-agent'

import {
  prepareMeowSidecar,
  rustHost,
  scopedTunPackageEnv,
  verifyMeowSource,
} from './meow-sidecar.mjs'
import { log_debug, log_error, log_info, log_success } from './utils.mjs'

/** Prepares platform resources, caching versions and unchanged files unless `--force` is used. */

const cwd = process.cwd()
const TEMP_DIR = path.join(cwd, 'node_modules/.verge')
const FORCE = process.argv.includes('--force') || process.argv.includes('-f')
const HASH_CACHE_FILE = path.join(TEMP_DIR, '.hash_cache.json')

const PLATFORM_MAP = {
  'x86_64-pc-windows-msvc': 'win32',
  'i686-pc-windows-msvc': 'win32',
  'aarch64-pc-windows-msvc': 'win32',
  'x86_64-apple-darwin': 'darwin',
  'aarch64-apple-darwin': 'darwin',
  'x86_64-unknown-linux-gnu': 'linux',
  'i686-unknown-linux-gnu': 'linux',
  'aarch64-unknown-linux-gnu': 'linux',
  'armv7-unknown-linux-gnueabihf': 'linux',
  'riscv64gc-unknown-linux-gnu': 'linux',
  'loongarch64-unknown-linux-gnu': 'linux',
}
const arg1 = process.argv.slice(2)[0]
const arg2 = process.argv.slice(2)[1]
const target = arg1 === '--force' || arg1 === '-f' ? arg2 : arg1
if (process.env.CI && !target) {
  throw new Error('prebuild requires an explicit target triple in CI')
}
const host = rustHost()
const SIDECAR_HOST = target ?? host
const windowsNativeTun = process.argv.includes('--windows-native-tun')
const platform = PLATFORM_MAP[SIDECAR_HOST]
if (!platform) throw new Error(`Unsupported prebuild target: ${SIDECAR_HOST}`)

const RESOURCES_DIR = path.join(cwd, 'src-tauri', 'resources')

// File hash cache
async function calculateFileHash(filePath) {
  try {
    const fileBuffer = await fsp.readFile(filePath)
    const hashSum = createHash('sha256')
    hashSum.update(fileBuffer)
    return hashSum.digest('hex')
  } catch (ignoreErr) {
    return null
  }
}
async function loadHashCache() {
  try {
    if (fs.existsSync(HASH_CACHE_FILE)) {
      const data = await fsp.readFile(HASH_CACHE_FILE, 'utf-8')
      return JSON.parse(data)
    }
  } catch (err) {
    log_debug('Failed to load hash cache:', err.message)
  }
  return {}
}
async function saveHashCache(cache) {
  try {
    await fsp.mkdir(TEMP_DIR, { recursive: true })
    await fsp.writeFile(HASH_CACHE_FILE, JSON.stringify(cache, null, 2))
    log_debug('Hash cache saved')
  } catch (err) {
    log_debug('Failed to save hash cache:', err.message)
  }
}
async function hasFileChanged(filePath, targetPath) {
  if (FORCE) return true
  if (!fs.existsSync(targetPath)) return true
  const hashCache = await loadHashCache()
  const sourceHash = await calculateFileHash(filePath)
  const targetHash = await calculateFileHash(targetPath)
  if (!sourceHash || !targetHash) return true
  const cacheKey = targetPath
  const cachedHash = hashCache[cacheKey]
  if (cachedHash === sourceHash && sourceHash === targetHash) {
    return false
  }
  return true
}
async function updateHashCache(targetPath) {
  const hashCache = await loadHashCache()
  const hash = await calculateFileHash(targetPath)
  if (hash) {
    hashCache[targetPath] = hash
    await saveHashCache(hashCache)
  }
}

async function downloadFile(url, outPath) {
  const options = {}
  const httpProxy =
    process.env.HTTP_PROXY ||
    process.env.http_proxy ||
    process.env.HTTPS_PROXY ||
    process.env.https_proxy
  if (httpProxy) options.agent = new HttpsProxyAgent(httpProxy)

  const response = await fetch(url, {
    ...options,
    method: 'GET',
    headers: { 'Content-Type': 'application/octet-stream' },
  })
  if (!response.ok) {
    const body = await response.text().catch(() => '')
    await fsp.mkdir(path.dirname(outPath), { recursive: true })
    await fsp.writeFile(outPath, body)
    throw new Error(`Failed to download ${url}: status ${response.status}`)
  }

  const buf = Buffer.from(await response.arrayBuffer())
  await fsp.mkdir(path.dirname(outPath), { recursive: true })

  if (url.endsWith('.gz') || url.endsWith('.tgz')) {
    if (!(buf[0] === 0x1f && buf[1] === 0x8b)) {
      await fsp.writeFile(outPath, buf)
      throw new Error(
        `Downloaded file for ${url} is not a valid gzip (magic mismatch).`,
      )
    }
  } else if (url.endsWith('.zip')) {
    if (!(buf[0] === 0x50 && buf[1] === 0x4b)) {
      await fsp.writeFile(outPath, buf)
      throw new Error(
        `Downloaded file for ${url} is not a valid zip (magic mismatch).`,
      )
    }
  }

  await fsp.writeFile(outPath, buf)
  log_success(`download finished: ${url}`)
}

async function resolveResource(binInfo) {
  const { file, downloadURL, localPath, dir } = binInfo
  const baseDir = dir ?? RESOURCES_DIR
  const targetPath = path.join(baseDir, file)

  if (!FORCE && fs.existsSync(targetPath) && !downloadURL && !localPath) {
    log_success(`"${file}" already exists, skipping`)
    return
  }

  if (downloadURL) {
    if (!FORCE && fs.existsSync(targetPath)) {
      log_success(`"${file}" already exists, skipping download`)
      return
    }
    await fsp.mkdir(baseDir, { recursive: true })
    await downloadFile(downloadURL, targetPath)
    await updateHashCache(targetPath)
  }

  if (localPath) {
    if (!(await hasFileChanged(localPath, targetPath))) {
      return
    }
    await fsp.mkdir(baseDir, { recursive: true })
    await fsp.copyFile(localPath, targetPath)
    await updateHashCache(targetPath)
    log_success(`Copied file: ${file}`)
  }

  log_success(`${file} finished`)
}

// Windows NSIS plugin
const resolveMmdb = () =>
  resolveResource({
    file: 'Country.mmdb',
    downloadURL: `https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/country.mmdb`,
  })
const resolveASNMmdb = () =>
  resolveResource({
    file: 'ASN.mmdb',
    downloadURL: `https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/GeoLite2-ASN.mmdb`,
  })
const resolveGeosite = () =>
  resolveResource({
    file: 'geosite.dat',
    downloadURL: `https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geosite.dat`,
  })
const resolveGeoIP = () =>
  resolveResource({
    file: 'geoip.dat',
    downloadURL: `https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.dat`,
  })
const resolveEnableLoopback = () =>
  resolveResource({
    file: 'enableLoopback.exe',
    downloadURL: `https://github.com/Kuingsmile/uwp-tool/releases/download/latest/enableLoopback.exe`,
  })

const resolveSetDnsScript = () =>
  resolveResource({
    file: 'set_dns.sh',
    localPath: path.join(cwd, 'scripts/set_dns.sh'),
  })
const resolveUnSetDnsScript = () =>
  resolveResource({
    file: 'unset_dns.sh',
    localPath: path.join(cwd, 'scripts/unset_dns.sh'),
  })

const LINUX_SERVICE_BINS = [
  'meow-verge-service',
  'meow-verge-service-install',
  'meow-verge-service-uninstall',
]

let preparedMeow

async function prepareLinuxService() {
  if (process.env.MEOW_BUILD_LINUX_SERVICE !== '1') return
  if (platform !== 'linux' || SIDECAR_HOST !== host) {
    throw new Error('Linux service packages require a native Linux build')
  }
  if (!preparedMeow)
    throw new Error(
      'The bundled Meow core must be prepared before the Linux service',
    )
  const { revision } = await verifyMeowSource(cwd)
  if (revision !== preparedMeow.revision)
    throw new Error('The Meow pin changed before Linux service build')
  const env = await scopedTunPackageEnv({
    revision,
    target: SIDECAR_HOST,
    sidecar: preparedMeow.sidecar,
  })
  const manifest = path.join(cwd, 'vendor/meow-verge-service-ipc/Cargo.toml')
  const targetDir = path.resolve(cwd, process.env.CARGO_TARGET_DIR ?? 'target')
  execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '--release',
      '--manifest-path',
      manifest,
      '--target',
      SIDECAR_HOST,
      '--target-dir',
      targetDir,
      '--features',
      'standalone,client',
      ...LINUX_SERVICE_BINS.flatMap((name) => ['--bin', name]),
    ],
    { cwd, env, stdio: 'inherit' },
  )
  const after = await verifyMeowSource(cwd)
  const finalEnv = await scopedTunPackageEnv({
    revision: after.revision,
    target: SIDECAR_HOST,
    sidecar: preparedMeow.sidecar,
  })
  if (
    after.revision !== revision ||
    finalEnv.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256 !==
      env.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256
  ) {
    throw new Error(
      'The bundled Meow asset changed while building the Linux service',
    )
  }
  const sidecars = path.join(cwd, 'src-tauri', 'sidecar')
  await fsp.mkdir(sidecars, { recursive: true })
  for (const name of LINUX_SERVICE_BINS) {
    const source = path.join(targetDir, SIDECAR_HOST, 'release', name)
    const destination = path.join(sidecars, `${name}-${SIDECAR_HOST}`)
    const temporary = `${destination}.${process.pid}.tmp`
    try {
      await fsp.copyFile(source, temporary)
      await fsp.chmod(temporary, 0o755)
      await fsp.rename(temporary, destination)
    } finally {
      await fsp.rm(temporary, { force: true })
    }
  }
  await fsp.mkdir(RESOURCES_DIR, { recursive: true })
  await fsp.copyFile(
    path.join(path.dirname(manifest), 'LICENSE'),
    path.join(RESOURCES_DIR, 'meow-verge-service-LICENSE.txt'),
  )
}

async function prepareWindowsService() {
  if (!windowsNativeTun) return
  if (
    SIDECAR_HOST !== 'x86_64-pc-windows-msvc' ||
    process.platform !== 'win32'
  ) {
    throw new Error(
      'Native TUN packages require Windows and the x64 MSVC target',
    )
  }
  const manifest = path.join(cwd, 'vendor/meow-verge-service-ipc/Cargo.toml')
  const targetDir = path.resolve(cwd, process.env.CARGO_TARGET_DIR ?? 'target')
  execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '--release',
      '--manifest-path',
      manifest,
      '--target',
      SIDECAR_HOST,
      '--target-dir',
      targetDir,
      '--features',
      'standalone,client',
      ...LINUX_SERVICE_BINS.flatMap((name) => ['--bin', name]),
    ],
    { cwd, stdio: 'inherit' },
  )
  const windowsResources = path.join(cwd, 'target', 'windows-native-tun')
  await fsp.mkdir(windowsResources, { recursive: true })
  for (const name of LINUX_SERVICE_BINS) {
    const filename = `${name}.exe`
    const source = path.join(targetDir, SIDECAR_HOST, 'release', filename)
    const destination = path.join(windowsResources, filename)
    const temporary = `${destination}.${process.pid}.tmp`
    try {
      await fsp.copyFile(source, temporary)
      await fsp.rename(temporary, destination)
    } finally {
      await fsp.rm(temporary, { force: true })
    }
  }
  await fsp.copyFile(
    path.join(path.dirname(manifest), 'LICENSE'),
    path.join(windowsResources, 'meow-verge-service-LICENSE.txt'),
  )
}

const tasks = [
  {
    name: 'verge-meow',
    func: async () => {
      const { revision } = await verifyMeowSource(cwd)
      const sidecar = await prepareMeowSidecar({ target: SIDECAR_HOST, host })
      if ((await verifyMeowSource(cwd)).revision !== revision) {
        throw new Error(
          'The prepared Meow asset does not match the original pin',
        )
      }
      preparedMeow = { sidecar, revision }
    },
    retry: 1,
  },
  { name: 'linux-service', func: prepareLinuxService, retry: 1 },
  { name: 'windows-service', func: prepareWindowsService, retry: 1 },
  { name: 'mmdb', func: resolveMmdb, retry: 5 },
  { name: 'asn_mmdb', func: resolveASNMmdb, retry: 5 },
  { name: 'geosite', func: resolveGeosite, retry: 5 },
  { name: 'geoip', func: resolveGeoIP, retry: 5 },
  {
    name: 'enableLoopback',
    func: resolveEnableLoopback,
    retry: 5,
    winOnly: true,
  },
  {
    name: 'set_dns_script',
    func: resolveSetDnsScript,
    retry: 5,
    macosOnly: true,
  },
  {
    name: 'unset_dns_script',
    func: resolveUnSetDnsScript,
    retry: 5,
    macosOnly: true,
  },
]

async function runTask() {
  const task = tasks.shift()
  if (!task) return
  if (task.unixOnly && platform === 'win32') return runTask()
  if (task.winOnly && platform !== 'win32') return runTask()
  if (task.macosOnly && platform !== 'darwin') return runTask()
  if (task.linuxOnly && platform !== 'linux') return runTask()

  for (let i = 0; i < task.retry; i++) {
    try {
      await task.func()
      break
    } catch (err) {
      log_error(`task::${task.name} try ${i} ==`, err.message)
      if (i === task.retry - 1) throw err
    }
  }
  return runTask()
}

runTask()
