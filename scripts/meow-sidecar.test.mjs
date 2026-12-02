import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import fsp from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import {
  meowSidecarFilename,
  scopedTunPackageEnv,
  verifyMeowSource,
} from './meow-sidecar.mjs'

const target = 'x86_64-unknown-linux-gnu'

test('stage one target-qualified Meow binary', async () => {
  assert.equal(
    meowSidecarFilename(target),
    'verge-meow-x86_64-unknown-linux-gnu',
  )
  assert.equal(
    meowSidecarFilename('aarch64-pc-windows-msvc'),
    'verge-meow-aarch64-pc-windows-msvc.exe',
  )
  assert.throws(() => meowSidecarFilename('../invalid'), /Unsupported/)
})

const git = (cwd, ...args) =>
  execFileSync(
    'git',
    [
      '-c',
      'user.name=Sidecar Test',
      '-c',
      'user.email=sidecar@example.invalid',
      ...args,
    ],
    { cwd, encoding: 'utf8' },
  ).trim()

test('reads the submodule pin and rejects missing, mismatched, or dirty sources', async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'verge-meow-test-'))
  t.after(() => fsp.rm(root, { recursive: true, force: true }))
  const source = path.join(root, 'vendor', 'meow-rs')
  git(root, 'init', '--quiet')
  await assert.rejects(
    verifyMeowSource(root),
    /Missing or conflicted Meow gitlink/,
  )
  await fsp.mkdir(source, { recursive: true })
  const noCheckout = '0123456789012345678901234567890123456789'
  const stagePin = (revision) =>
    git(
      root,
      'update-index',
      '--add',
      '--cacheinfo',
      `160000,${revision},vendor/meow-rs`,
    )
  stagePin(noCheckout)
  await assert.rejects(verifyMeowSource(root), /not initialized/)
  git(source, 'init', '--quiet')
  await fsp.writeFile(path.join(source, 'Cargo.toml'), '[workspace]\n')
  git(source, 'add', 'Cargo.toml')
  git(
    source,
    '-c',
    'commit.gpgSign=false',
    'commit',
    '--quiet',
    '-m',
    'First pin',
  )
  const revision = git(source, 'rev-parse', 'HEAD')
  await assert.rejects(verifyMeowSource(root), /expected/)
  stagePin(revision)
  assert.deepEqual(await verifyMeowSource(root), { source, revision })
  await fsp.appendFile(path.join(source, 'Cargo.toml'), '# modified\n')
  await assert.rejects(verifyMeowSource(root), /dirty/)
  git(source, 'restore', 'Cargo.toml')
  await fsp.writeFile(path.join(source, 'injection.rs'), '')
  await assert.rejects(verifyMeowSource(root), /dirty/)
})

test('all bundle configurations inherit a single core from the base configuration', async () => {
  const configs = [
    'tauri.conf.json',
    'tauri.linux.conf.json',
    'tauri.macos.conf.json',
    'tauri.macos.debug.conf.json',
    'tauri.windows.conf.json',
    'webview2.x64.json',
    'webview2.x86.json',
    'webview2.arm64.json',
  ]
  for (const [index, filename] of configs.entries()) {
    const config = JSON.parse(
      await fsp.readFile(
        new URL(`../src-tauri/${filename}`, import.meta.url),
        'utf8',
      ),
    )
    if (!index) {
      assert.deepEqual(config.bundle.externalBin, ['sidecar/verge-meow'])
      assert.equal(config.bundle.createUpdaterArtifacts, false)
      assert.match(config.build.beforeBuildCommand, /prebuild:core/)
      assert.match(config.build.beforeDevCommand, /prebuild:core --dev/)
    } else {
      assert.equal(config.bundle.externalBin, undefined)
    }
    assert.equal(config.plugins?.updater, undefined)
    assert.equal(config.bundle.windows?.nsis?.installerHooks, undefined)
    assert.equal(config.bundle.windows?.nsis?.template, undefined)
    assert.equal(
      config.bundle.linux?.deb?.postInstallScript,
      filename === 'tauri.linux.conf.json'
        ? './packages/linux/meow-postinst.sh'
        : undefined,
    )
    assert.equal(
      config.bundle.linux?.rpm?.postInstallScript,
      filename === 'tauri.linux.conf.json'
        ? './packages/linux/meow-postinst.sh'
        : undefined,
    )
    assert.equal(config.bundle.linux?.rpm?.preRemoveScript, undefined)
  }
})

test('post-install dispatch stages only upgrades for Debian or RPM', {
  skip: process.platform === 'win32',
}, async () => {
  const script = await fsp.readFile(
    new URL('../src-tauri/packages/linux/meow-postinst.sh', import.meta.url),
    'utf8',
  )
  const marker = '# Package manager post-install entry point'
  const block = script.indexOf(marker)
  assert.notEqual(block, -1)
  // Exercise only the dispatcher. The body below is a spy and never touches
  // installed paths or a real service.
  const dispatcher =
    'meow_stage_installed_core() { printf stage; }\n' + script.slice(block)
  for (const [args, expected] of [
    [[], ''],
    [['configure'], ''],
    [['configure', '1.2.3'], 'stage'],
    [['1'], ''],
    [['0'], ''],
    [['2'], 'stage'],
    [['2', '1'], ''],
    [['10'], 'stage'],
    [['2x'], ''],
  ]) {
    assert.equal(
      execFileSync('/bin/sh', ['-c', dispatcher, 'meow-postinst', ...args], {
        encoding: 'utf8',
      }),
      expected,
      JSON.stringify(args),
    )
  }
})

test('no desktop webview capability grants app updater permissions', async () => {
  const dir = new URL('../src-tauri/capabilities/', import.meta.url)
  for (const file of await fsp.readdir(dir)) {
    if (!file.endsWith('.json')) continue
    const { permissions } = JSON.parse(
      await fsp.readFile(new URL(file, dir), 'utf8'),
    )
    for (const permission of permissions) {
      const id =
        typeof permission === 'string' ? permission : permission.identifier
      assert.equal(id.startsWith('updater:'), false, `${file}: ${id}`)
    }
  }
})

test('scoped TUN package digest is derived only for the exact qualified core build', async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'mvr-scoped-pin-'))
  t.after(() => fsp.rm(root, { recursive: true, force: true }))
  const env = {
    MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256: 'untrusted-override',
    PATH: '/fixture',
  }
  const sidecar = path.join(root, 'sidecar')
  const revision = '424c85b0578d26934a2d93addc97b6ba62559e1c'
  const target = 'aarch64-unknown-linux-gnu'
  assert.deepEqual(
    await scopedTunPackageEnv({
      revision: '424c85b0578d26934a2d93addc97b6ba62559e1d',
      target,
      sidecar,
      env,
    }),
    { PATH: '/fixture' },
  )
  await fsp.writeFile(sidecar, 'abc')
  const qualified = {
    PATH: '/fixture',
    MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256:
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
  }
  assert.deepEqual(
    await scopedTunPackageEnv({ revision, target, sidecar, env }),
    qualified,
  )
  for (const unqualifiedTarget of [
    'x86_64-unknown-linux-gnu',
    'x86_64-pc-windows-msvc',
    undefined,
  ]) {
    assert.deepEqual(
      await scopedTunPackageEnv({
        revision,
        target: unqualifiedTarget,
        sidecar,
        env,
      }),
      { PATH: '/fixture' },
    )
  }
  for (const legacyTarget of [target, 'x86_64-unknown-linux-gnu']) {
    assert.deepEqual(
      await scopedTunPackageEnv({
        revision: '194ef343d8bbb47aa8b1c8c3a3d484952c226c3e',
        target: legacyTarget,
        sidecar,
        env,
      }),
      qualified,
    )
  }
  const alias = path.join(root, 'link')
  if (process.platform !== 'win32') {
    await fsp.symlink(sidecar, alias)
    await assert.rejects(
      scopedTunPackageEnv({ revision, target, sidecar: alias, env }),
    )
  }
})
