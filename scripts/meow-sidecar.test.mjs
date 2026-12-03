import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import fsp from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import {
  meowSidecarFilename,
  scopedTunPackageEnv,
  prepareMeowSidecar,
  readPreparedMeow,
  selectMeowRelease,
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

const tag = 'v1.2.3'
const stem = `meowz-${tag}-${target}`
const name = `${stem}.tar.gz`
const url = `https://github.com/BryanHeBY/MeowZ/releases/download/${tag}/${name}`
const hash = (bytes) => createHash('sha256').update(bytes).digest('hex')

const latestVersion =
  'https://github.com/BryanHeBY/MeowZ/releases/latest/download/version.txt'

test('selects the exact stable archive using version.txt and the target triple', () => {
  assert.equal(selectMeowRelease('1.2.3\n', target).url, url)
  assert.equal(
    selectMeowRelease('v1.2.3', 'x86_64-pc-windows-msvc').name,
    'meowz-v1.2.3-x86_64-pc-windows-msvc.zip',
  )
  for (const version of ['v1.2', 'v1.02.3', '1.2.3-alpha', '../../1.2.3']) {
    assert.throws(() => selectMeowRelease(version, target), /stable/)
  }
})

test('stages a verified Release and rejects mismatched downloads and prepared bytes', {
  skip: process.platform === 'win32',
}, async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'verge-meowz-test-'))
  t.after(() => fsp.rm(root, { recursive: true, force: true }))
  const source = path.join(root, stem)
  const binary = '#!/bin/sh\nprintf "meowz 1.2.3\\n"\n'
  await fsp.mkdir(source)
  await fsp.writeFile(path.join(source, 'meowz'), binary)
  await fsp.writeFile(path.join(source, 'LICENSE'), 'license')
  const archivePath = path.join(root, name)
  execFileSync('tar', ['-czf', archivePath, '-C', root, stem])
  const archive = await fsp.readFile(archivePath)
  const fetched = []
  const request = async (address) => {
    fetched.push(address)
    if (address === latestVersion) return new Response('1.2.3\n')
    if (address === `${url}.sha256`)
      return new Response(`${hash(archive)}  ${name}\n`)
    assert.equal(address, url)
    return new Response(archive)
  }
  const prepared = await prepareMeowSidecar({
    root,
    target,
    host: target,
    request,
  })
  assert.deepEqual(fetched, [latestVersion, `${url}.sha256`, url])
  assert.equal(prepared.tag, tag)
  assert.equal(prepared.coreSha256, hash(binary))
  assert.deepEqual(await readPreparedMeow({ root, target }), prepared)
  fetched.length = 0
  assert.deepEqual(
    await prepareMeowSidecar({
      root,
      target,
      version: tag,
      host: target,
      request,
    }),
    prepared,
  )
  assert.deepEqual(fetched, [`${url}.sha256`, url])

  const wrong = Buffer.from(archive)
  wrong[0] ^= 1
  await assert.rejects(
    prepareMeowSidecar({
      root,
      target,
      host: target,
      request: async (address) =>
        address === url ? new Response(wrong) : request(address),
    }),
    /SHA-256/,
  )
  await assert.rejects(
    prepareMeowSidecar({
      root,
      target,
      host: target,
      request: async (address) =>
        address === `${url}.sha256`
          ? new Response(`${hash(archive)}  another-archive.tar.gz\n`)
          : request(address),
    }),
    /SHA-256 manifest/,
  )
  assert.deepEqual(await readPreparedMeow({ root, target }), prepared)
  await fsp.appendFile(prepared.sidecar, 'modified')
  await assert.rejects(readPreparedMeow({ root, target }), /verification/)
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
      assert.match(config.build.beforeDevCommand, /prebuild:core/)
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

test('scoped TUN advertises the digest of the native package under qualification', () => {
  const prepared = {
    target: 'aarch64-unknown-linux-gnu',
    coreSha256: 'a'.repeat(64),
  }
  const env = {
    MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256: 'untrusted-override',
    PATH: '/fixture',
  }
  assert.deepEqual(scopedTunPackageEnv(prepared, env), { PATH: '/fixture' })
  const native = {
    ...env,
    MVR_NATIVE_TUN_QUALIFICATION: '1',
    GITHUB_ACTIONS: 'true',
    RUNNER_ENVIRONMENT: 'github-hosted',
  }
  assert.equal(
    scopedTunPackageEnv(prepared, native).MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256,
    prepared.coreSha256,
  )
  const wrongTarget = { ...prepared, target }
  assert.equal(
    scopedTunPackageEnv(wrongTarget, native)
      .MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256,
    undefined,
  )
})
