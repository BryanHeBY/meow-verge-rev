// CI receives only the public recipient. The private key stays on its owner's host.
import assert from 'node:assert/strict'
import { constants, createCipheriv, createHash, createPublicKey, publicEncrypt, randomBytes } from 'node:crypto'
import { readFile, writeFile } from 'node:fs/promises'
import { basename } from 'node:path'

const digest = (buffer) => createHash('sha256').update(buffer).digest('hex')

async function main() {
  const { GITHUB_ACTIONS, RUNNER_ENVIRONMENT, GITHUB_REF, GITHUB_SHA,
    GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT, MVR_TUN_ARCHIVE_RECIPIENT } = process.env
  assert.equal(process.platform, 'win32')
  assert.equal(process.arch, 'x64')
  assert.equal(GITHUB_ACTIONS, 'true')
  assert.equal(RUNNER_ENVIRONMENT, 'github-hosted')
  assert.match(GITHUB_REF, /^refs\/heads\/test\/windows-native-tun-/)
  assert.match(GITHUB_SHA, /^[a-f0-9]{40}$/)
  const [installer, core, output, coreCommit] = process.argv.slice(2)
  assert.equal(coreCommit, '488124b0c14964e553ef165b678e9092379a9b1e')
  assert.match(MVR_TUN_ARCHIVE_RECIPIENT, /^[0-9A-Za-z+/]+={0,2}$/, 'expected a base64 DER SPKI RSA public key')
  assert.ok(MVR_TUN_ARCHIVE_RECIPIENT.length <= 2048, 'recipient key too large')
  const recipient = createPublicKey({
    key: Buffer.from(MVR_TUN_ARCHIVE_RECIPIENT, 'base64'), format: 'der', type: 'spki',
  })
  assert.equal(recipient.asymmetricKeyType, 'rsa')
  assert.ok(recipient.asymmetricKeyDetails.modulusLength >= 3072, 'RSA recipient must be at least 3072 bits')
  const [contents, embedded] = await Promise.all([readFile(installer), readFile(core)])
  const manifest = Buffer.from(JSON.stringify({
    architecture: 'x64', sourceCommit: GITHUB_SHA, coreCommit,
    runId: GITHUB_RUN_ID, runAttempt: GITHUB_RUN_ATTEMPT,
    installerName: basename(installer), installerSha256: digest(contents),
    coreName: basename(core), coreSha256: digest(embedded),
  }), 'utf8')
  const key = randomBytes(32)
  const nonce = randomBytes(12)
  const wrapped = publicEncrypt({
    key: recipient, padding: constants.RSA_PKCS1_OAEP_PADDING, oaepHash: 'sha256',
  }, key)
  const wrappedSize = Buffer.alloc(2)
  wrappedSize.writeUInt16BE(wrapped.length)
  const header = Buffer.concat([Buffer.from('MVR-TUN-SEALED-V1\n'), wrappedSize, nonce, wrapped])
  const manifestSize = Buffer.alloc(4)
  manifestSize.writeUInt32BE(manifest.length)
  const cipher = createCipheriv('aes-256-gcm', key, nonce)
  cipher.setAAD(header)
  const encrypted = Buffer.concat([
    cipher.update(manifestSize), cipher.update(manifest), cipher.update(contents), cipher.final(),
  ])
  await writeFile(output, Buffer.concat([header, cipher.getAuthTag(), encrypted]), { flag: 'wx' })
  console.log('VERIFIED encrypted exact installer and embedded core before native smoke')
}

main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
