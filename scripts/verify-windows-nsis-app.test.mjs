import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import test from 'node:test'
import { packagedDesktopSha256 } from './verify-windows-nsis-app.mjs'

function app(marker = 'UNK') {
  const image = Buffer.alloc(256)
  image.writeUInt16LE(0x5a4d, 0)
  image.writeUInt32LE(64, 0x3c)
  image.writeUInt32LE(0x4550, 64)
  image.writeUInt16LE(0x8664, 68)
  image.writeUInt16LE(2, 84)
  image.writeUInt16LE(0x20b, 88)
  image.write(`__TAURI_BUNDLE_TYPE_VAR_${marker}`, 96)
  return image
}

test('only the exact NSIS patch qualifies and returns the embedded digest', () => {
  const compiled = app()
  const embedded = app('NSS')
  assert.equal(packagedDesktopSha256(compiled, embedded),
    createHash('sha256').update(embedded).digest('hex'))
  assert.deepEqual(compiled, app(), 'compiler output is not mutated')
  assert.throws(() => packagedDesktopSha256(compiled, compiled), /differs beyond/)
})

test('rejects valid-looking x64 image with unrelated substitutions', () => {
  const embedded = app('NSS')
  embedded[200] = 0xff
  assert.throws(() => packagedDesktopSha256(app(), embedded), /differs beyond/)
})

test('rejects duplicated, missing or prepatched markers', () => {
  const duplicate = app()
  duplicate.write('__TAURI_BUNDLE_TYPE_VAR_UNK', 160)
  const prepatched = app()
  prepatched.write('__TAURI_BUNDLE_TYPE_VAR_NSS', 160)
  assert.throws(() => packagedDesktopSha256(duplicate, app('NSS')), /Expected one/)
  assert.throws(() => packagedDesktopSha256(app('BAD'), app('NSS')), /Expected one/)
  assert.throws(() => packagedDesktopSha256(prepatched, app('NSS')), /already contains/)
})

test('rejects wrong architecture or malformed PE', () => {
  const wrongArch = app('NSS')
  wrongArch.writeUInt16LE(0xaa64, 68)
  assert.throws(() => packagedDesktopSha256(app(), wrongArch), /AMD64/)
  assert.throws(() => packagedDesktopSha256(app(), Buffer.alloc(2)), /DOS header/)
})
