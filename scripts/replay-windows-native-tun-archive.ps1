$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:GITHUB_REPOSITORY -cne 'BryanHeBY/meow-verge-rev' -or
    $env:GITHUB_REF -cne 'refs/heads/test/windows-native-tun-next') {
  throw 'Replay is only supported on the isolated repository-owned test ref'
}
$originalRun = 46579150134
$artifactId = 15454643668
$head = 'd60d5d6b74094c69e737692177240234d8721e6b'
$digest = '605902ae2ecf5caf0dec988516a58597c002f2364dff525c814df77dc7a00e7d'
$endpoint = "repos/$env:GITHUB_REPOSITORY/actions/artifacts/$artifactId"
$artifact = gh api $endpoint | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $artifact.workflow_run.id -ne $originalRun -or
    $artifact.workflow_run.head_repository_id -ne 1474057102 -or
    $artifact.workflow_run.head_branch -cne 'test/windows-native-tun-next' -or
    $artifact.workflow_run.head_sha -cne $head -or $artifact.expired -or
    $artifact.name -cne "windows-x64-native-tun-smoke-failure-$head" -or
    $artifact.digest -cne "sha256:$digest") {
  throw 'Archived installer provenance mismatch'
}
$zip = Join-Path $env:RUNNER_TEMP 'mvr-native-tun-original.zip'
Invoke-WebRequest -Uri "$env:GITHUB_API_URL/$endpoint/zip" -Headers @{
  Authorization = "Bearer $env:GH_TOKEN"
  Accept = 'application/vnd.github+json'
} -OutFile $zip
if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant() -cne $digest) {
  throw 'Archived installer ZIP digest mismatch'
}
# Never extract the entire artifact: copy only the unique expected NSIS entry.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
try {
  $installers = @($archive.Entries | Where-Object {
    $_.Name -cmatch '^Meow Verge Rev_.+\.d60d5d6_x64-setup\.exe$'
  })
  if ($installers.Count -ne 1) { throw 'Expected exactly one d60d5d6 Windows x64 setup executable' }
  $destination = Join-Path $PWD 'target/x86_64-pc-windows-msvc/release/bundle/nsis'
  New-Item -ItemType Directory -Path $destination | Out-Null
  [System.IO.Compression.ZipFileExtensions]::ExtractToFile(
    $installers[0], (Join-Path $destination 'mvr-x64-archived-setup.exe'), $false
  )
} finally {
  $archive.Dispose()
}
Write-Host "Verified test installer archive from Actions run $originalRun, commit $head"
