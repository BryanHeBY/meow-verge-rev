$ErrorActionPreference = 'Stop'
$nativeTun = $env:NATIVE_TUN_EDITION -eq 'true'
$target = $env:MVR_TARGET
if ($target -notin @('x86_64-pc-windows-msvc','aarch64-pc-windows-msvc')) { throw "Invalid target $target" }
if ($nativeTun -and $target -ne 'x86_64-pc-windows-msvc') { throw 'Native TUN requires x64' }
$release = Join-Path 'target' "$target/release"
$bundles = @(Get-ChildItem -LiteralPath (Join-Path $release 'bundle/nsis') -Filter '*.exe' -File)
if ($bundles.Count -ne 1) { throw "Expected exactly one NSIS archive, found $($bundles.Count)" }
$archiveTool = (Get-Command 7z.exe -ErrorAction SilentlyContinue).Source
if (-not $archiveTool) { $archiveTool = Join-Path $env:ProgramFiles '7-Zip/7z.exe' }
if (-not (Test-Path -LiteralPath $archiveTool -PathType Leaf)) { throw '7-Zip is required to inspect NSIS' }
$extract = Join-Path $env:RUNNER_TEMP ('mvr-nsis-' + [Guid]::NewGuid().ToString('n'))
& $archiveTool x $bundles[0].FullName "-o$extract" '-y' | Out-Null
if ($LASTEXITCODE -ne 0) { throw "NSIS extraction failed: $LASTEXITCODE" }
$payload = @(Get-ChildItem -LiteralPath $extract -Recurse -File)
if (-not ($payload | Where-Object Name -EQ 'verge-meow.exe')) { throw 'Meow sidecar missing from installer' }
$names = @('meow-verge-service.exe', 'meow-verge-service-install.exe', 'meow-verge-service-uninstall.exe', 'meow-verge-service-LICENSE.txt')
foreach ($name in $names) {
    $matching = @($payload | Where-Object Name -EQ $name)
    if (-not $nativeTun) {
        if ($matching.Count -ne 0) { throw "Standard installer unexpectedly contains $name" }
        continue
    }
    if ($matching.Count -ne 1 -or $matching[0].Directory.Name -ne 'resources') { throw "Missing or duplicate resources/$name" }
    $source = if ($name.EndsWith('.exe')) { Join-Path $release $name } else { 'vendor/meow-verge-service-ipc/LICENSE' }
    if ((Get-FileHash -LiteralPath $matching[0].FullName).Hash -ne (Get-FileHash -LiteralPath $source).Hash) {
        throw "Packaged $name does not match the build source"
    }
}
