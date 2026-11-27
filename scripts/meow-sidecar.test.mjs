import assert from 'node:assert/strict'
import fsp from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import {
  MEOW_REVISION,
  meowSidecarFilename,
  prepareMeowSidecar,
} from './meow-sidecar.mjs'

const target = 'x86_64-unknown-linux-gnu'

test('stage one target-qualified Meow binary', async () => {
  assert.match(MEOW_REVISION, /^[a-f0-9]{40}$/)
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

test('local native staging checks Meow identity and does not replace a good core on failure', {
  skip: process.platform === 'win32',
}, async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'verge-meow-test-'))
  t.after(() => fsp.rm(root, { recursive: true, force: true }))
  const input = path.join(root, 'local-meow')
  const meow = "#!/bin/sh\nprintf '%s\\n' 'meow 0.30.0'\n"
  await fsp.writeFile(input, meow, { mode: 0o755 })
  const opts = { root, host: target, target, env: { MEOW_BINARY: input } }
  const output = await prepareMeowSidecar(opts)
  assert.equal(await fsp.readFile(output, 'utf8'), meow)
  assert.deepEqual(await fsp.readdir(path.dirname(output)), [
    meowSidecarFilename(target),
  ])
  assert.equal((await fsp.stat(output)).mode & 0o777, 0o755)
  await fsp.writeFile(input, "#!/bin/sh\nprintf '%s\\n' 'Mihomo'\n")
  await assert.rejects(prepareMeowSidecar(opts), /Expected meow/)
  assert.equal(await fsp.readFile(output, 'utf8'), meow)
  await assert.rejects(
    prepareMeowSidecar({ ...opts, env: { ...opts.env, CI: 'true' } }),
    /pinned source/,
  )
  await assert.rejects(
    prepareMeowSidecar({ ...opts, target: 'aarch64-unknown-linux-gnu' }),
    /native target/,
  )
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
      assert.equal(config.plugins.updater, undefined)
      assert.equal(config.bundle.createUpdaterArtifacts, false)
    } else {
      assert.equal(config.bundle.externalBin, undefined)
    }
    assert.equal(config.bundle.windows?.nsis?.installerHooks, undefined)
    assert.equal(config.bundle.windows?.nsis?.template, undefined)
    assert.equal(config.bundle.linux?.deb?.postInstallScript, undefined)
    assert.equal(config.bundle.linux?.rpm?.preRemoveScript, undefined)
  }
})
