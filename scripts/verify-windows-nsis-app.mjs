import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { resolve } from 'node:path'

const unbundled = Buffer.from('__TAURI_BUNDLE_TYPE_VAR_UNK')
const nsis = Buffer.from('__TAURI_BUNDLE_TYPE_VAR_NSS')

function assertAmd64PE(image) {
  assert.ok(image.length >= 64 && image.readUInt16LE(0) === 0x5a4d, 'Missing DOS header')
  const pe = image.readUInt32LE(0x3c)
  assert.ok(pe >= 64 && pe <= image.length - 26, 'Invalid PE header offset')
  assert.equal(image.readUInt32LE(pe), 0x4550, 'Invalid PE signature')
  assert.equal(image.readUInt16LE(pe + 4), 0x8664, 'Desktop app must be AMD64')
  assert.ok(image.readUInt16LE(pe + 20) >= 2, 'Missing PE optional header')
  assert.equal(image.readUInt16LE(pe + 24), 0x20b, 'Desktop app must be PE32+')
}

export function packagedDesktopSha256(compiler, embedded) {
  assertAmd64PE(compiler)
  assertAmd64PE(embedded)
  // Tauri's NSIS bundle step patches the bundle type before packaging and
  // restores the compiler output afterwards. No other byte change is allowed.
  const marker = compiler.indexOf(unbundled)
  assert.ok(marker >= 0 && compiler.indexOf(unbundled, marker + 1) < 0,
    'Expected one unbundled Tauri bundle-type marker in the compiler output')
  assert.equal(compiler.indexOf(nsis), -1, 'Compiler output already contains the NSIS marker')
  assert.equal(unbundled.length, nsis.length)
  const expected = Buffer.from(compiler)
  nsis.copy(expected, marker)
  assert.ok(expected.equals(embedded), 'Embedded desktop app differs beyond the Tauri NSIS marker')
  return createHash('sha256').update(embedded).digest('hex')
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [compiler, embedded] = process.argv.slice(2)
  assert.ok(compiler && embedded, 'Specify the original compiler and embedded NSIS desktop images')
  console.log(packagedDesktopSha256(readFileSync(compiler), readFileSync(embedded)))
}
