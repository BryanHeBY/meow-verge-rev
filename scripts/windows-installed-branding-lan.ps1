[CmdletBinding(DefaultParameterSetName = 'Package')]
param(
  [Parameter(Mandatory, ParameterSetName = 'Package')][int]$AppProcessId,
  [Parameter(Mandatory, ParameterSetName = 'Package')]
  [ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$ExpectedSha256,
  [Parameter(Mandatory, ParameterSetName = 'SelfTest')][switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
function Test-BrandPalette($Sampled, $Clear, $Yellow, $Blue, $Dark) {
  $Sampled -ge 180 -and $Clear -ge ($Sampled * 0.07) -and
    $Yellow -ge ($Sampled * 0.22) -and $Blue -le ($Sampled * 0.02) -and $Dark -ge 1
}
function Test-FollowProfileAndOff($Offscreen, $Enabled, [string]$Policy, [string]$Effective) {
  !$Offscreen -and $Enabled -and $Policy -ceq 'Follow profile' -and $Effective -ceq 'Effective: off'
}
function Get-VerifiedFileSha256([string]$Path, [string]$Expected) {
  # Use the built-in Windows cryptographic provider; the child can lack
  # Microsoft.PowerShell.Utility's Get-FileHash, and the file may be large.
  $sha256 = [System.Security.Cryptography.SHA256CryptoServiceProvider]::new()
  try {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
      $actual = [BitConverter]::ToString($sha256.ComputeHash($stream)).Replace('-', '')
    } finally { $stream.Dispose() }
  } finally { $sha256.Dispose() }
  if ($actual -ne $Expected) { throw 'Installed MVR does not match the packaged binary under test' }
  $actual
}
if ($SelfTest) {
  if (!(Test-BrandPalette 256 44 129 0 2) -or (Test-BrandPalette 256 54 56 73 0) -or
      (Test-BrandPalette 256 0 129 0 2) -or (Test-BrandPalette 256 44 129 0 0)) {
    throw 'Shell palette must accept the approved cat and reject the legacy blue, opaque, and rimless fixtures'
  }
  if (!(Test-FollowProfileAndOff $false $true 'Follow profile' 'Effective: off') -or
      (Test-FollowProfileAndOff $true $true 'Follow profile' 'Effective: off') -or
      (Test-FollowProfileAndOff $false $false 'Follow profile' 'Effective: off') -or
      (Test-FollowProfileAndOff $false $true 'Off' 'Effective: off') -or
      (Test-FollowProfileAndOff $false $true 'Follow profile' 'Effective: on')) {
    throw 'Only loaded Follow profile with effective Off qualifies, not explicit Off or effective On'
  }
  $hashFixture = [IO.Path]::GetTempFileName()
  try {
    [IO.File]::WriteAllBytes($hashFixture, [Text.Encoding]::ASCII.GetBytes('abc'))
    $knownSha = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
    if ((Get-VerifiedFileSha256 $hashFixture $knownSha) -ne $knownSha) {
      throw 'Expected the complete known SHA-256 digest'
    }
    [IO.File]::WriteAllBytes($hashFixture, [Text.Encoding]::ASCII.GetBytes('abd'))
    try {
      $null = Get-VerifiedFileSha256 $hashFixture $knownSha
      throw 'SHA-256 check accepted different bytes'
    } catch {
      if ($_.Exception.Message -ne 'Installed MVR does not match the packaged binary under test') { throw }
    }
  } finally { [IO.File]::Delete($hashFixture) }
  'ok'
  return
}
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
  throw 'This packaged Windows check is limited to the disposable GitHub Actions runner'
}
if ($AppProcessId -le 0) { throw 'Expected the exact package fixture process ID' }
$expectedExe = Join-Path $env:ProgramFiles 'Meow Verge Rev\meow-verge-rev.exe'
$process = Get-Process -Id $AppProcessId
if ($process.Path -ne $expectedExe) { throw 'Expected the installed Meow Verge Rev process' }
$sha = Get-VerifiedFileSha256 $expectedExe $ExpectedSha256

Add-Type -AssemblyName System.Drawing, UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class MvrDesktopIcon {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct FileInfo {
        public IntPtr Icon;
        public int IconIndex;
        public uint Attributes;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string DisplayName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 80)] public string TypeName;
    }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr SHGetFileInfo(string path, uint fileAttributes, out FileInfo info,
        uint size, uint flags);
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool DestroyIcon(IntPtr icon);
}
'@
function Read-BrandIcon([string]$Path, [string]$Surface, [bool]$Small, [bool]$Shortcut) {
  $flags = [uint32]0x100 # SHGFI_ICON; resolve the actual file, not type defaults
  if ($Small) { $flags = $flags -bor 1 } # SHGFI_SMALLICON
  if ($Shortcut) { $flags = $flags -bor 0x20 } # SHGFI_ADDOVERLAYS; keep the ordinary link badge
  $info = [MvrDesktopIcon+FileInfo]::new()
  $ok = [MvrDesktopIcon]::SHGetFileInfo($Path, 0, [ref]$info,
    [uint32][Runtime.InteropServices.Marshal]::SizeOf($info), $flags)
  if ($ok -eq [IntPtr]::Zero -or $info.Icon -eq [IntPtr]::Zero) {
    throw "Failed to resolve shell icon: $Surface"
  }
  try {
    $icon = [System.Drawing.Icon]::FromHandle($info.Icon)
    try { $pixels = $icon.ToBitmap() } finally { $icon.Dispose() }
    try {
      $clear = $yellow = $blue = $dark = $sampled = 0
      for ($y = 0; $y -lt $pixels.Height; $y++) {
        for ($x = 0; $x -lt $pixels.Width; $x++) {
          # The launcher shortcut arrow is legitimate. Exclude its corner
          # from both the comparison surfaces, not from the acquired icon.
          if ($x -lt ($pixels.Width * 0.4) -and $y -ge ($pixels.Height * 0.6)) { continue }
          $sampled++
          $p = $pixels.GetPixel($x, $y)
          if ($p.A -eq 0) { $clear++; continue }
          if ($p.A -lt 220) { continue }
          if ($p.R -ge 145 -and $p.G -ge 90 -and $p.R -gt ($p.B + 45) -and $p.G -gt ($p.B + 25)) { $yellow++ }
          if ($p.B -gt ($p.R + 25) -and $p.B -gt ($p.G + 12)) { $blue++ }
          if ($p.R -lt 75 -and $p.G -lt 75 -and $p.B -lt 75) { $dark++ }
        }
      }
      if (!(Test-BrandPalette $sampled $clear $yellow $blue $dark)) {
        throw "Not the transparent yellow dark-border icon: $Surface ($($pixels.Width)x$($pixels.Height), clear=$clear, yellow=$yellow, blue=$blue, dark=$dark)"
      }
      [pscustomobject]@{ surface = $Surface; width = $pixels.Width; height = $pixels.Height;
        transparent = $clear; yellow = $yellow; blue = $blue; dark = $dark; sampled = $sampled }
    } finally { $pixels.Dispose() }
  } finally { [void][MvrDesktopIcon]::DestroyIcon($info.Icon) }
}

$desktopPaths = @(
  [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory),
  [Environment]::GetFolderPath([Environment+SpecialFolder]::CommonDesktopDirectory)
)
$desktopLinks = @($desktopPaths | Where-Object { $_ } | ForEach-Object {
  $file = Join-Path $_ 'Meow Verge Rev.lnk'
  if (Test-Path -LiteralPath $file -PathType Leaf) { $file }
} | Select-Object -Unique)
if ($desktopLinks.Count -ne 1) { throw 'Expected one actual installed Meow Verge Rev Desktop shortcut' }
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($desktopLinks[0])
if ($shortcut.TargetPath -ne $expectedExe) { throw 'Desktop shortcut does not target the exact installed app' }
$selector = $shortcut.IconLocation
if ($selector -and $selector.Trim() -ne ',0') {
  $parts = $selector -split ',(?=[^,]*$)', 2
  if ($parts.Count -ne 2 -or $parts[1].Trim() -ne '0' -or
      [Environment]::ExpandEnvironmentVariables($parts[0].Trim().Trim('"')) -ne $expectedExe) {
    throw 'Desktop shortcut overrides the installed application icon'
  }
}
$counts = @()
foreach ($small in @($true, $false)) {
  $sizeName = if ($small) { 'small' } else { 'large' }
  $exeIcon = Read-BrandIcon $expectedExe ("exe:$sizeName") $small $false
  $linkIcon = Read-BrandIcon $desktopLinks[0] ("desktop-link:$sizeName") $small $true
  if ($exeIcon.width -ne $linkIcon.width -or $exeIcon.height -ne $linkIcon.height -or
      [Math]::Abs(($exeIcon.yellow / $exeIcon.sampled) - ($linkIcon.yellow / $linkIcon.sampled)) -gt 0.12) {
    throw "Desktop shortcut and EXE differ in shell icon at $sizeName size"
  }
  $counts += $exeIcon, $linkIcon
}
if ($counts[0].width -eq $counts[2].width -and $counts[0].height -eq $counts[2].height) {
  throw 'Expected both distinct Windows shell icon sizes'
}

function Wait-ForValue([string]$Label, [scriptblock]$Read, [scriptblock]$Describe = { '' }) {
  $deadline = [DateTime]::UtcNow.AddSeconds(20)
  do {
    $value = & $Read
    if ($null -ne $value) { return $value }
    Start-Sleep -Milliseconds 200
  } while ([DateTime]::UtcNow -lt $deadline)
  $detail = & $Describe
  throw "Timed out awaiting $Label. $detail"
}
$root = Wait-ForValue 'the exact installed UI window' {
  $process.Refresh()
  if (!$process.MainWindowHandle) { return }
  $element = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
  if ($element.Current.ProcessId -ne $AppProcessId) { throw 'Wrong native UI owner' }
  $element
}
function Get-Named([System.Windows.Automation.AutomationElement]$Scope, [string]$Name) {
  $condition = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::NameProperty, $Name)
  $Scope.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
}
function Get-VisibleNamed([string]$Name) {
  Get-Named $root $Name | Where-Object { !$_.Current.IsOffscreen -and $_.Current.IsEnabled }
}
function Get-AllowLanCombo {
  Get-Named $root 'Allow LAN' | Where-Object {
    $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::ComboBox
  }
}
function Read-SelectedPolicy([System.Windows.Automation.AutomationElement]$Combo) {
  $pattern = $null
  if ($Combo.TryGetCurrentPattern([System.Windows.Automation.SelectionPattern]::Pattern, [ref]$pattern)) {
    $items = @($pattern.Current.GetSelection() | Where-Object { $_ })
    if ($items.Count -gt 1) { throw 'Allow LAN must have one selected policy' }
    if ($items.Count -eq 1 -and $items[0].Current.Name) { return $items[0].Current.Name }
  }
  $pattern = $null
  if ($Combo.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$pattern)) {
    $value = $pattern.Current.Value
    if ($value -ceq 'inherit') { return 'Follow profile' }
    if ($value) { return $value }
  }
  # Some providers expose selection on option children instead of the combo.
  foreach ($option in @('Follow profile', 'On', 'Off')) {
    foreach ($item in @(Get-Named $Combo $option)) {
      $pattern = $null
      if ($item.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern) -and
          $pattern.Current.IsSelected) { return $option }
    }
  }
}
function Read-EffectiveStatus([System.Windows.Automation.AutomationElement]$Combo) {
  $scope = $Combo
  $walker = [System.Windows.Automation.TreeWalker]::RawViewWalker
  for ($depth = 0; $depth -lt 6; $depth++) {
    $scope = $walker.GetParent($scope)
    if (!$scope -or [System.Windows.Automation.Automation]::Compare($scope, $root)) { return }
    $status = @(
      foreach ($label in @('Effective: off', 'Effective: on', 'Effective state unavailable')) {
        Get-Named $scope $label | Where-Object { !$_.Current.IsOffscreen }
      }
    )
    if ($status.Count -gt 1) { throw 'Ambiguous Allow LAN effective status near its policy control' }
    if ($status.Count -eq 1) { return $status[0].Current.Name }
  }
}
function Describe-AllowLan {
  $matches = @(Get-AllowLanCombo)
  $flags = @($matches | ForEach-Object {
    "providerPid=$($_.Current.ProcessId),offscreen=$($_.Current.IsOffscreen),enabled=$($_.Current.IsEnabled),policy=$(Read-SelectedPolicy $_),status=$(Read-EffectiveStatus $_)"
  })
  "Allow LAN exact-name comboboxes=$($matches.Count) [$($flags -join '; ')]"
}
$settings = Wait-ForValue 'the unique Settings navigation item' {
  $matches = @(Get-VisibleNamed 'Settings' | Where-Object {
    $_.Current.ControlType -in @([System.Windows.Automation.ControlType]::Hyperlink,
      [System.Windows.Automation.ControlType]::Button)
  })
  if ($matches.Count -gt 1) { throw 'Ambiguous Settings navigation' }
  if ($matches.Count -eq 1) { $matches[0] }
}
$invoke = $null
if (!$settings.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
  throw 'Settings navigation lacks native InvokePattern'
}
$invoke.Invoke()
# Verify this is the settings page, then scroll the actual switch into view
# using its native accessibility provider. Never send global keys or toggle it.
$null = Wait-ForValue 'the Settings page search edit' {
  $edits = @(Get-VisibleNamed 'Search settings' | Where-Object {
    $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::Edit
  })
  if ($edits.Count -gt 1) { throw 'Ambiguous Settings search edit' }
  if ($edits.Count -eq 1) { $true }
} { Describe-AllowLan }
$beforeLocate = Describe-AllowLan
$lan = Wait-ForValue 'the visible loaded Allow LAN Follow profile policy and effective Off' {
  $process.Refresh()
  if ($process.HasExited -or $process.MainWindowHandle -ne [IntPtr]$root.Current.NativeWindowHandle -or
      $root.Current.ProcessId -ne $AppProcessId) { throw 'The verified app window changed while reading Allow LAN' }
  $matches = @(Get-AllowLanCombo)
  if ($matches.Count -gt 1) { throw "Ambiguous Allow LAN policy. $(Describe-AllowLan)" }
  if ($matches.Count -eq 1) {
    $combo = $matches[0]
    if ($combo.Current.IsOffscreen) {
      $scroll = $null
      if ($combo.TryGetCurrentPattern([System.Windows.Automation.ScrollItemPattern]::Pattern, [ref]$scroll)) {
        $scroll.ScrollIntoView()
      }
      return
    }
    $policy = Read-SelectedPolicy $combo
    $effective = Read-EffectiveStatus $combo
    if (Test-FollowProfileAndOff $combo.Current.IsOffscreen $combo.Current.IsEnabled $policy $effective) {
      [pscustomobject]@{ policy = $policy; effective = $effective; visible = $true; enabled = $true }
    }
  }
} { "Before locate: $beforeLocate. After locate: $(Describe-AllowLan)." }
# Read-only NativeSelect inspection; never authorise LAN exposure in hosted smoke.
[pscustomobject]@{ exeSha256 = $sha; launchIcon = $counts; allowLan = $lan;
  beforeLocate = $beforeLocate } | ConvertTo-Json -Compress -Depth 5
