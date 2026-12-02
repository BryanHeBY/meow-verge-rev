import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { constants } from 'node:fs'
import fsp from 'node:fs/promises'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const MEOW_PATH = 'vendor/meow-rs'

const TARGETS = new Set([
  'x86_64-pc-windows-msvc',
  'i686-pc-windows-msvc',
  'aarch64-pc-windows-msvc',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
  'x86_64-unknown-linux-gnu',
  'i686-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'armv7-unknown-linux-gnueabihf',
  'riscv64gc-unknown-linux-gnu',
  'loongarch64-unknown-linux-gnu',
])

export function meowSidecarFilename(target) {
  if (!TARGETS.has(target))
    throw new Error(`Unsupported Meow target: ${target}`)
  return `verge-meow-${target}${target.includes('-windows-') ? '.exe' : ''}`
}

export function rustHost() {
  const host = execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(
    /^host: (\S+)/m,
  )?.[1]
  if (!host) throw new Error('Cannot determine the Rust target triple')
  return host
}

function readGit(cwd, args) {
  return execFileSync('git', args, { cwd, encoding: 'utf8' }).trim()
}

const qualifiedScopedTunRevisions = new Map([
  [
    'aarch64-unknown-linux-gnu',
    new Set([
      '194ef343d8bbb47aa8b1c8c3a3d484952c226c3e',
      '424c85b0578d26934a2d93addc97b6ba62559e1c',
    ]),
  ],
  [
    'x86_64-unknown-linux-gnu',
    new Set(['194ef343d8bbb47aa8b1c8c3a3d484952c226c3e']),
  ],
])

/** Trusted helper build input, not a user/runtime capability override. */
export async function scopedTunPackageEnv({
  revision,
  target,
  sidecar,
  env = process.env,
}) {
  const result = { ...env }
  delete result.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256
  if (!qualifiedScopedTunRevisions.get(target)?.has(revision)) return result
  const file = await fsp.open(
    sidecar,
    constants.O_RDONLY | constants.O_NOFOLLOW,
  )
  try {
    if (!(await file.stat()).isFile())
      throw new Error('The qualified Meow package asset is not a regular file')
    const digest = createHash('sha256')
    for await (const chunk of file.createReadStream({ autoClose: false })) {
      digest.update(chunk)
    }
    result.MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256 = digest.digest('hex')
    return result
  } finally {
    await file.close()
  }
}

export async function verifyMeowSource(root) {
  const link = readGit(root, ['ls-files', '--stage', '--', MEOW_PATH]).match(
    /^160000 ([0-9a-f]{40}|[0-9a-f]{64}) 0\tvendor\/meow-rs$/,
  )
  if (!link) throw new Error(`Missing or conflicted Meow gitlink: ${MEOW_PATH}`)
  const revision = link[1]
  const source = path.join(root, MEOW_PATH)
  const initialized = await fsp.access(path.join(source, '.git')).then(
    () => true,
    () => false,
  )
  if (!initialized) {
    throw new Error(
      'Meow submodule is not initialized; run git submodule update --init --recursive',
    )
  }
  const head = readGit(source, ['rev-parse', 'HEAD'])
  if (head !== revision) {
    throw new Error(
      `Meow submodule is at ${head}, expected ${revision}; run git submodule update --init --recursive`,
    )
  }
  const changed = readGit(source, [
    'status',
    '--porcelain',
    '--untracked-files=normal',
  ])
  if (changed)
    throw new Error(
      'Meow submodule is dirty; use a clean checkout of the pinned revision',
    )
  return { source, revision }
}

async function buildMeow(target, host, root, env, profile) {
  const { source, revision } = await verifyMeowSource(root)
  const targetDirectory = env.MEOW_TARGET_DIR
    ? path.resolve(env.MEOW_TARGET_DIR)
    : path.join(root, 'target', 'meow-core')
  const buildEnv = { ...env }
  // The app and kernel have independent rust-toolchain.toml pins.
  delete buildEnv.RUSTUP_TOOLCHAIN
  delete buildEnv.CARGO_BUILD_TARGET
  const metadata = JSON.parse(
    execFileSync(
      'cargo',
      ['metadata', '--no-deps', '--locked', '--format-version=1'],
      { cwd: source, env: buildEnv, encoding: 'utf8' },
    ),
  )
  const version = metadata.packages.find(
    (pkg) => pkg.name === 'meow-app',
  )?.version
  if (!version)
    throw new Error('The pinned Meow submodule has no meow-app package')
  const targetArgs = target === host ? [] : ['--target', target]
  execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '--profile',
      profile,
      '--no-default-features',
      '--features',
      'full',
      '-p',
      'meow-app',
      '--bin',
      'meow',
      ...targetArgs,
      '--target-dir',
      targetDirectory,
    ],
    { cwd: source, env: buildEnv, stdio: 'inherit' },
  )
  if ((await verifyMeowSource(root)).revision !== revision) {
    throw new Error('The Meow submodule pin changed during the build')
  }
  return {
    input: path.join(
      targetDirectory,
      ...(target === host ? [] : [target]),
      profile === 'dev' ? 'debug' : 'release',
      target.includes('-windows-') ? 'meow.exe' : 'meow',
    ),
    revision,
    source,
    version,
  }
}

export async function prepareMeowSidecar({
  target,
  host = rustHost(),
  root = process.cwd(),
  env = process.env,
  profile = 'release',
}) {
  if (profile !== 'release' && profile !== 'dev') {
    throw new Error(`Unsupported Meow build profile: ${profile}`)
  }
  const filename = meowSidecarFilename(target)
  const destination = path.join(root, 'src-tauri', 'sidecar', filename)
  const { input, revision, source, version } = await buildMeow(
    target,
    host,
    root,
    env,
    profile,
  )
  if (target === host) {
    const actual = execFileSync(input, ['--version'], {
      encoding: 'utf8',
    }).trim()
    if (actual !== `meow ${version}`) {
      throw new Error(`Expected meow ${version}, got ${JSON.stringify(actual)}`)
    }
  }
  await fsp.mkdir(path.dirname(destination), { recursive: true })
  if (input !== destination) {
    const temporary = `${destination}.${process.pid}.tmp`
    try {
      await fsp.copyFile(input, temporary, constants.COPYFILE_FICLONE)
      if (!target.includes('-windows-')) await fsp.chmod(temporary, 0o755)
      await fsp.rename(temporary, destination)
    } finally {
      await fsp.rm(temporary, { force: true })
    }
  }
  const resources = path.join(root, 'src-tauri', 'resources')
  await fsp.mkdir(resources, { recursive: true })
  await fsp.copyFile(
    path.join(source, 'LICENSE'),
    path.join(resources, 'meow-rs-LICENSE.txt'),
  )
  console.log(`Prepared ${filename} (${revision}, ${profile})`)
  return destination
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  const args = process.argv.slice(2)
  const flags = args.filter((arg) => arg.startsWith('-'))
  const targets = args.filter((arg) => !arg.startsWith('-'))
  if (flags.some((arg) => arg !== '--dev') || targets.length > 1) {
    throw new Error('Usage: node scripts/meow-sidecar.mjs [target] [--dev]')
  }
  const target = targets[0] ?? process.env.TAURI_ENV_TARGET_TRIPLE
  if (process.env.CI && !target) {
    throw new Error(
      'Meow sidecar preparation requires an explicit target in CI',
    )
  }
  const host = rustHost()
  await prepareMeowSidecar({
    target: target ?? host,
    host,
    profile: flags.includes('--dev') ? 'dev' : 'release',
  })
}
