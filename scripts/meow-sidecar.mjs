import { execFileSync } from 'node:child_process'
import { constants } from 'node:fs'
import fsp from 'node:fs/promises'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

export const MEOW_REVISION = 'c77bfd0d018825ee935f1653218ae3546d3110c4'
const MEOW_VERSION = '0.30.0'
const MEOW_REPOSITORY = 'https://github.com/BryanHeBY/meow-rs.git'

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

async function exists(file) {
  return fsp.access(file).then(
    () => true,
    () => false,
  )
}

function verifySource(source) {
  const head = execFileSync('git', ['rev-parse', 'HEAD'], {
    cwd: source,
    encoding: 'utf8',
  }).trim()
  if (head !== MEOW_REVISION) {
    throw new Error(`Meow source is at ${head}, expected ${MEOW_REVISION}`)
  }
  const trackedChanges = execFileSync(
    'git',
    ['status', '--porcelain', '--untracked-files=no'],
    { cwd: source, encoding: 'utf8' },
  )
  if (trackedChanges.trim())
    throw new Error('Meow source checkout has tracked changes')
}

async function buildMeow(target, cache, env) {
  let source
  if (env.MEOW_SOURCE_DIR) {
    source = path.resolve(env.MEOW_SOURCE_DIR)
  } else {
    source = path.join(cache, 'source', MEOW_REVISION)
    if (!(await exists(path.join(source, 'Cargo.toml')))) {
      await fsp.mkdir(source, { recursive: true })
      execFileSync('git', ['init', '--quiet'], { cwd: source })
      execFileSync(
        'git',
        ['fetch', '--depth=1', '--no-tags', MEOW_REPOSITORY, MEOW_REVISION],
        { cwd: source, stdio: 'inherit' },
      )
      execFileSync('git', ['checkout', '--detach', MEOW_REVISION], {
        cwd: source,
        stdio: 'inherit',
      })
    }
  }
  verifySource(source)
  const targetDirectory = env.MEOW_TARGET_DIR
    ? path.resolve(env.MEOW_TARGET_DIR)
    : path.join(cache, 'target')
  const buildEnv = { ...env }
  // The app and the kernel have independent rust-toolchain.toml pins.
  delete buildEnv.RUSTUP_TOOLCHAIN
  execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '--release',
      '--features',
      'full',
      '-p',
      'meow-app',
      '--bin',
      'meow',
      '--target',
      target,
      '--target-dir',
      targetDirectory,
    ],
    { cwd: source, env: buildEnv, stdio: 'inherit' },
  )
  return path.join(
    targetDirectory,
    target,
    'release',
    target.includes('-windows-') ? 'meow.exe' : 'meow',
  )
}

export async function prepareMeowSidecar({
  target,
  host = rustHost(),
  root = process.cwd(),
  env = process.env,
}) {
  const filename = meowSidecarFilename(target)
  const destination = path.join(root, 'src-tauri', 'sidecar', filename)
  if (env.CI && env.MEOW_BINARY) {
    throw new Error('CI packages must build Meow from the pinned source')
  }
  if (env.MEOW_BINARY && target !== host) {
    throw new Error(
      'MEOW_BINARY overrides require a native target for version verification',
    )
  }
  const input = env.MEOW_BINARY
    ? path.resolve(env.MEOW_BINARY)
    : await buildMeow(
        target,
        path.join(root, 'node_modules', '.verge', 'meow'),
        env,
      )
  if (target === host) {
    const version = execFileSync(input, ['--version'], {
      encoding: 'utf8',
    }).trim()
    if (version !== `meow ${MEOW_VERSION}`) {
      throw new Error(
        `Expected meow ${MEOW_VERSION}, got ${JSON.stringify(version)}`,
      )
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
  console.log(
    `Prepared ${filename} (${env.MEOW_BINARY ? 'native local override' : MEOW_REVISION})`,
  )
  return destination
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(process.argv[1]).href
) {
  if (process.env.CI && !process.argv[2]) {
    throw new Error(
      'Meow sidecar preparation requires an explicit target in CI',
    )
  }
  const host = rustHost()
  await prepareMeowSidecar({ target: process.argv[2] ?? host, host })
}
