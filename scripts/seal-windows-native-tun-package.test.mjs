import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import {
  verifyWindowsCoreEvidence,
  verifyWindowsCorePin,
} from './seal-windows-native-tun-package.mjs'

const git = (cwd, ...args) =>
  execFileSync('git', ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false', ...args], { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim()

test('Windows package evidence tracks a newly committed core without a hard-coded previous pin', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'mvr-package-pin-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const core = join(root, 'vendor', 'meow-rs')
  await mkdir(core, { recursive: true })
  git(root, 'init')
  git(core, 'init')
  for (const value of ['first', 'second']) {
    await writeFile(join(core, 'fixture'), value)
    git(core, 'add', 'fixture')
    git(core, 'commit', '-m', value)
    git(root, 'add', 'vendor/meow-rs')
    git(root, 'commit', '-m', value)
    const sourceCommit = git(root, 'rev-parse', 'HEAD')
    assert.equal(await verifyWindowsCorePin({ root, sourceCommit }), git(core, 'rev-parse', 'HEAD'))
    await assert.rejects(verifyWindowsCorePin({ root, sourceCommit: 'f'.repeat(40) }), /differs from workflow commit/)
  }
  const sourceCommit = git(root, 'rev-parse', 'HEAD')
  await writeFile(join(core, 'fixture'), 'dirty')
  await assert.rejects(verifyWindowsCorePin({ root, sourceCommit }), /submodule is dirty/)
  git(core, 'restore', 'fixture')
  git(core, 'switch', '--detach', 'HEAD~1')
  await assert.rejects(verifyWindowsCorePin({ root, sourceCommit }), /expected/)
  git(root, 'add', 'vendor/meow-rs')
  await assert.rejects(verifyWindowsCorePin({ root, sourceCommit }), /differs from committed pin/)
})

test('prebuild evidence must match both the revision and embedded binary', () => {
  const evidence = {
    coreCommit: 'a'.repeat(40),
    expectedCommit: 'a'.repeat(40),
    expectedDigest: 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
    embedded: Buffer.from('abc'),
  }
  assert.doesNotThrow(() => verifyWindowsCoreEvidence(evidence))
  for (const [update, reason] of [
    [{ expectedCommit: 'b'.repeat(40) }, /differs from prebuild evidence/],
    [{ embedded: Buffer.from('abd') }, /differs from prebuild bytes/],
    [{ expectedCommit: '' }, /missing exact prebuild core revision/],
    [{ expectedDigest: '' }, /missing exact prebuild core digest/],
  ]) assert.throws(() => verifyWindowsCoreEvidence({ ...evidence, ...update }), reason)
})
