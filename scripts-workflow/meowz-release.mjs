import { readFileSync } from 'node:fs'

const read = (file) => readFileSync(file, 'utf8')
const json = (file) => JSON.parse(read(file))
const version = json('package.json').version
const tag = `v${version}`
const expectedTag = process.argv[2]

if (
  !/^(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}$/.test(version) ||
  (expectedTag && expectedTag !== tag)
) {
  throw new Error(
    `Release tag ${expectedTag ?? tag} must match a stable app version`,
  )
}

const versions = {
  'src-tauri/tauri.conf.json': json('src-tauri/tauri.conf.json').version,
  'src-tauri/Cargo.toml': read('src-tauri/Cargo.toml').match(
    /^version = "([^"]+)"/m,
  )?.[1],
  'Cargo.lock': read('Cargo.lock').match(
    /^name = "meowz-verge-rev"\r?\nversion = "([^"]+)"/m,
  )?.[1],
}
for (const [file, actual] of Object.entries(versions)) {
  if (actual !== version)
    throw new Error(`${file} must match app version ${version}`)
}

if (process.argv.includes('--notes')) {
  const lines = read('Changelog.md').split(/\r?\n/)
  const start = lines.indexOf(`## ${tag}`)
  const notes = []
  for (const line of lines.slice(start + 1)) {
    if (/^(## |---$)/.test(line)) break
    notes.push(line)
  }
  const body = notes.join('\n').trim()
  if (start === -1 || !body) throw new Error(`Missing changelog for ${tag}`)
  process.stdout.write(`${body}\n`)
} else {
  process.stdout.write(`${version}\n`)
}
