// CI receives only the public recipient. The private key stays on its owner's host.
import assert from 'node:assert/strict'
import { constants, createCipheriv, createHash, createPublicKey, publicEncrypt, randomBytes } from 'node:crypto'
import { readFile, writeFile } from 'node:fs/promises'
import { basename, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'
import { verifyMeowSource } from './meow-sidecar.mjs'

const digest = (buffer) => createHash('sha256').update(buffer).digest('hex')

export async function verifyWindowsCorePin({ root, sourceCommit }) {
  assert.match(sourceCommit, /^[a-f0-9]{40}$/, 'expected exact app commit')
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim()
  assert.equal(git('rev-parse', 'HEAD'), sourceCommit, 'checked-out app differs from workflow commit')
  const committedLink = git('ls-tree', sourceCommit, '--', 'vendor/meow-rs').match(
    /^160000 commit ([a-f0-9]{40})\tvendor\/meow-rs$/,
  )
  assert.ok(committedLink, 'workflow app commit lacks exact Meow gitlink')
  const { revision } = await verifyMeowSource(root)
  assert.equal(revision, committedLink[1], 'checked-out Meow gitlink differs from committed pin')
  return revision
}

export function verifyWindowsCoreEvidence({ coreCommit, embedded, expectedCommit, expectedDigest }) {
  assert.match(expectedCommit, /^[a-f0-9]{40}$/, 'missing exact prebuild core revision')
  assert.match(expectedDigest, /^[a-f0-9]{64}$/, 'missing exact prebuild core digest')
  assert.equal(coreCommit, expectedCommit, 'checked gitlink differs from prebuild evidence')
  assert.equal(digest(embedded), expectedDigest, 'embedded core differs from prebuild bytes')
}

async function main() {
  const { GITHUB_ACTIONS, RUNNER_ENVIRONMENT, GITHUB_REF, GITHUB_SHA,
    GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT, MVR_TUN_ARCHIVE_RECIPIENT,
    MVR_EXPECTED_BUILD_CORE_COMMIT, MVR_EXPECTED_BUILD_CORE_SHA256 } = process.env
  assert.equal(process.platform, 'win32')
  assert.equal(process.arch, 'x64')
  assert.equal(GITHUB_ACTIONS, 'true')
  assert.equal(RUNNER_ENVIRONMENT, 'github-hosted')
  assert.match(GITHUB_REF, /^refs\/heads\/test\/windows-native-tun-/)
  assert.match(GITHUB_SHA, /^[a-f0-9]{40}$/)
  const root = process.cwd()
  const coreCommit = await verifyWindowsCorePin({ root, sourceCommit: GITHUB_SHA })
  const [installer, core, output] = process.argv.slice(2)
  if (installer === '--attest-prebuild') {
    const staged = await readFile(join(root, 'src-tauri', 'sidecar', 'verge-meow-x86_64-pc-windows-msvc.exe'))
    const compiled = await readFile(join(root, 'target', 'meow-core', 'release', 'meow.exe'))
    const sha256 = digest(staged)
    assert.equal(sha256, digest(compiled), 'staged core differs from independently compiled output')
    console.log(JSON.stringify({ coreCommit, sha256 }))
    return
  }
  assert.match(MVR_TUN_ARCHIVE_RECIPIENT, /^[0-9A-Za-z+/]+={0,2}$/, 'expected a base64 DER SPKI RSA public key')
  assert.ok(MVR_TUN_ARCHIVE_RECIPIENT.length <= 2048, 'recipient key too large')
  const recipient = createPublicKey({
    key: Buffer.from(MVR_TUN_ARCHIVE_RECIPIENT, 'base64'), format: 'der', type: 'spki',
  })
  assert.equal(recipient.asymmetricKeyType, 'rsa')
  assert.ok(recipient.asymmetricKeyDetails.modulusLength >= 3072, 'RSA recipient must be at least 3072 bits')
  const [contents, embedded] = await Promise.all([readFile(installer), readFile(core)])
  verifyWindowsCoreEvidence({
    coreCommit, embedded,
    expectedCommit: MVR_EXPECTED_BUILD_CORE_COMMIT,
    expectedDigest: MVR_EXPECTED_BUILD_CORE_SHA256,
  })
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

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main().catch((error) => {
  console.error(error.message)
  process.exitCode = 1
})
