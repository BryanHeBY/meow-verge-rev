import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import fsp from 'node:fs/promises'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const RELEASES = 'https://github.com/BryanHeBY/MeowZ/releases'
const LATEST_VERSION = `${RELEASES}/latest/download/version.txt`
const TARGETS = new Set([
  'x86_64-pc-windows-msvc',
  'i686-pc-windows-msvc',
  'aarch64-pc-windows-msvc',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'armv7-unknown-linux-gnueabihf',
])
const TAG = /^v(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}$/
const SHA256 = /^[0-9a-f]{64}$/
const MAX_ARCHIVE = 128 * 1024 * 1024
const MAX_MANIFEST = 1024

const isWindows = (target) => target.includes('-windows-')
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex')

export function meowSidecarFilename(target) {
  if (!TARGETS.has(target))
    throw new Error(`Unsupported MeowZ target: ${target}`)
  return `verge-meow-${target}${isWindows(target) ? '.exe' : ''}`
}

export function rustHost() {
  const host = execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(
    /^host: (\S+)/m,
  )?.[1]
  if (!host) throw new Error('Cannot determine the Rust target triple')
  return host
}

function stableMeowTag(version) {
  const tag = `v${version.trim().replace(/^v/, '')}`
  if (!TAG.test(tag)) throw new Error('Expected a stable MeowZ version')
  return tag
}

export function selectMeowRelease(version, target) {
  meowSidecarFilename(target)
  const tag = stableMeowTag(version)
  const stem = `meowz-${tag}-${target}`
  const name = `${stem}.${isWindows(target) ? 'zip' : 'tar.gz'}`
  const url = `${RELEASES}/download/${tag}/${name}`
  return { tag, target, stem, name, url }
}

async function readReleaseBytes(request, url, maxSize) {
  const response = await request(url)
  const chunks = []
  let length = 0
  for await (const chunk of response.body) {
    length += chunk.length
    if (length > maxSize)
      throw new Error(`MeowZ download exceeded its size limit: ${url}`)
    chunks.push(chunk)
  }
  return Buffer.concat(chunks, length)
}

function parseChecksum(text, name) {
  const [hash, file, ...extra] = text.trim().split(/\s+/)
  const checksum = hash.toLowerCase()
  if (
    !SHA256.test(checksum) ||
    file?.replace(/^\*/, '') !== name ||
    extra.length
  ) {
    throw new Error(`Invalid MeowZ SHA-256 manifest for ${name}`)
  }
  return checksum
}

async function resolveLatestMeowTag(request = fetchRelease) {
  const version = await readReleaseBytes(request, LATEST_VERSION, MAX_MANIFEST)
  return stableMeowTag(version.toString('utf8'))
}

async function fetchRelease(url) {
  const response = await fetch(url, {
    headers: { 'User-Agent': 'meowz-verge-rev-build' },
    signal: AbortSignal.timeout(180_000),
  })
  if (!response.ok)
    throw new Error(`MeowZ download failed: ${response.status} ${url}`)
  return response
}

function sidecarPaths(root, target) {
  const sidecar = path.join(
    root,
    'src-tauri',
    'sidecar',
    meowSidecarFilename(target),
  )
  const resources = path.join(root, 'src-tauri', 'resources')
  return { sidecar, resources, receipt: `${sidecar}.release.json` }
}

export async function readPreparedMeow({ target, root = process.cwd() }) {
  const { sidecar, receipt, resources } = sidecarPaths(root, target)
  const record = await fsp.readFile(receipt, 'utf8')
  const prepared = JSON.parse(record)
  if (
    prepared.target !== target ||
    !TAG.test(prepared.tag) ||
    (process.env.MEOWZ_RELEASE_TAG &&
      prepared.tag !== stableMeowTag(process.env.MEOWZ_RELEASE_TAG)) ||
    !SHA256.test(prepared.archiveSha256) ||
    (await fsp.readFile(path.join(resources, 'meowz-release.json'), 'utf8')) !==
      record ||
    digest(await fsp.readFile(sidecar)) !== prepared.coreSha256
  ) {
    throw new Error(`Prepared MeowZ sidecar failed verification for ${target}`)
  }
  return { ...prepared, sidecar }
}

export async function prepareMeowSidecar({
  target,
  host = rustHost(),
  root = process.cwd(),
  version = process.env.MEOWZ_RELEASE_TAG,
  request = fetchRelease,
}) {
  const { sidecar, resources, receipt } = sidecarPaths(root, target)
  const { tag, stem, name, url } = selectMeowRelease(
    version || (await resolveLatestMeowTag(request)),
    target,
  )
  const manifest = await readReleaseBytes(
    request,
    `${url}.sha256`,
    MAX_MANIFEST,
  )
  const archiveSha256 = parseChecksum(manifest.toString('utf8'), name)
  const archive = await readReleaseBytes(request, url, MAX_ARCHIVE)
  if (digest(archive) !== archiveSha256) {
    throw new Error(`MeowZ archive failed SHA-256 verification: ${name}`)
  }

  await fsp.mkdir(path.dirname(sidecar), { recursive: true })
  await fsp.mkdir(resources, { recursive: true })
  const staging = await fsp.mkdtemp(path.join(path.dirname(sidecar), '.meowz-'))
  try {
    const packed = path.join(staging, name)
    await fsp.writeFile(packed, archive)
    const unzip = isWindows(target) && process.platform === 'linux'
    // Windows' system tar understands ZIP. Git for Windows can put GNU tar first on PATH.
    const archiveTool =
      process.platform === 'win32'
        ? path.join(
            process.env.SystemRoot ?? 'C:\\Windows',
            'System32',
            'tar.exe',
          )
        : unzip
          ? 'unzip'
          : 'tar'
    const extract = (entry) =>
      execFileSync(
        archiveTool,
        [unzip ? '-p' : '-xOf', name, `${stem}/${entry}`],
        { cwd: staging, maxBuffer: MAX_ARCHIVE },
      )
    const binary = extract(isWindows(target) ? 'meowz.exe' : 'meowz')
    if (!binary.length) throw new Error(`Empty MeowZ executable in ${name}`)
    const candidate = path.join(staging, path.basename(sidecar))
    await fsp.writeFile(candidate, binary, { mode: 0o755 })
    if (target === host) {
      const version = execFileSync(candidate, ['--version'], {
        encoding: 'utf8',
      }).trim()
      if (version !== `meowz ${tag.slice(1)}`) {
        throw new Error(
          `Expected meowz ${tag.slice(1)}, got ${JSON.stringify(version)}`,
        )
      }
    }
    const prepared = {
      tag,
      target,
      asset: name,
      archiveSha256,
      coreSha256: digest(binary),
    }
    const record = `${JSON.stringify(prepared, null, 2)}\n`
    await fsp.writeFile(
      path.join(resources, 'meow-rs-LICENSE.txt'),
      extract('LICENSE'),
    )
    if (isWindows(target)) {
      const files = execFileSync(archiveTool, [unzip ? '-Z1' : '-tf', name], {
        cwd: staging,
        encoding: 'utf8',
      })
      if (files.split(/\r?\n/).includes(`${stem}/LICENSE.wintun.txt`)) {
        await fsp.writeFile(
          path.join(resources, 'LICENSE.wintun.txt'),
          extract('LICENSE.wintun.txt'),
        )
      }
    }
    await fsp.rename(candidate, sidecar)
    await fsp.writeFile(receipt, record)
    await fsp.writeFile(path.join(resources, 'meowz-release.json'), record)
    console.log(`Prepared ${path.basename(sidecar)} from MeowZ ${tag}`)
    return { ...prepared, sidecar }
  } finally {
    await fsp.rm(staging, { recursive: true, force: true })
  }
}

export function scopedTunPackageEnv(prepared, env = process.env) {
  const result = { ...env }
  delete result.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256
  // Only the native package workflow exercises the scoped cancellation against
  // the exact package before exposing the resulting binaries as artifacts.
  if (
    prepared.target === 'aarch64-unknown-linux-gnu' &&
    env.MVR_NATIVE_TUN_QUALIFICATION === '1' &&
    env.GITHUB_ACTIONS === 'true' &&
    env.RUNNER_ENVIRONMENT === 'github-hosted'
  ) {
    result.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256 = prepared.coreSha256
  }
  return result
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const args = process.argv.slice(2)
  if (args.length === 1 && args[0] === '--latest-tag') {
    console.log(await resolveLatestMeowTag())
    process.exit(0)
  }
  const reusePrepared = args.includes('--reuse-prepared')
  const targets = args.filter((arg) => arg !== '--reuse-prepared')
  if (targets.length > 1 || targets.some((arg) => arg.startsWith('-'))) {
    throw new Error(
      'Usage: node scripts/meow-sidecar.mjs [target] [--reuse-prepared] | --latest-tag',
    )
  }
  const target = targets[0] ?? process.env.TAURI_ENV_TARGET_TRIPLE
  if (process.env.CI && !target) {
    throw new Error(
      'MeowZ sidecar preparation requires an explicit target in CI',
    )
  }
  const host = rustHost()
  const selected = target ?? host
  const { receipt } = sidecarPaths(process.cwd(), selected)
  const alreadyPrepared =
    reusePrepared &&
    process.env.CI &&
    (await fsp.access(receipt).then(
      () => true,
      (error) => {
        if (error.code !== 'ENOENT') throw error
        return false
      },
    ))
  if (alreadyPrepared) {
    await readPreparedMeow({ target: selected })
  } else {
    await prepareMeowSidecar({ target: selected, host })
  }
}
