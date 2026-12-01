param(
  [int]$AppProcessId,
  [Parameter(Mandatory)][ValidateSet('tab','switch','enable','install','quit','snapshot','self-test')][string]$Action
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
  throw 'The native UI fixture only runs on a disposable hosted GitHub Actions runner'
}
function Find-VisibleConsentButton($Buttons, [string]$Name) {
  $matches = @($Buttons | Where-Object {
    $_.Current.IsEnabled -and !$_.Current.IsOffscreen -and
    [string]::Equals($_.Current.Name, $Name, [StringComparison]::OrdinalIgnoreCase)
  })
  if ($matches.Count -eq 1) { return $matches[0] }
}

if ($Action -eq 'self-test') {
  $upper = @{ Current = @{ Name = 'INSTALL SERVICE'; IsEnabled = $true; IsOffscreen = $false } }
  $other = @{ Current = @{ Name = 'Install Service now'; IsEnabled = $true; IsOffscreen = $false } }
  $offscreen = @{ Current = @{ Name = 'Install Service'; IsEnabled = $true; IsOffscreen = $true } }
  $disabled = @{ Current = @{ Name = 'Install Service'; IsEnabled = $false; IsOffscreen = $false } }
  $otherCase = @{ Current = @{ Name = 'Install Service'; IsEnabled = $true; IsOffscreen = $false } }
  if ((Find-VisibleConsentButton @($upper, $other, $offscreen, $disabled) 'Install Service') -ne $upper -or
      (Find-VisibleConsentButton @($upper, $otherCase) 'Install Service') -or
      (Find-VisibleConsentButton @($other, $offscreen, $disabled) 'Install Service')) {
    throw 'Consent selector must match only a unique visible enabled ordinal-equivalent button'
  }
  'ok'
  return
}
if ($AppProcessId -le 0) { throw 'Expected an installed app process ID' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$process = Get-Process -Id $AppProcessId
$owned = @(Get-Process -Name 'meow-verge-rev' -ErrorAction SilentlyContinue)
if ($owned.Count -ne 1 -or $owned[0].Id -ne $AppProcessId -or
    $process.Path -ne ([System.IO.Path]::Combine($env:ProgramFiles, 'Meow Verge Rev', 'meow-verge-rev.exe'))) {
  throw 'Expected exactly one installed MVR UI process'
}
$process.Refresh()
if (!$process.MainWindowHandle) { return }
$root = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
if ($root.Current.ProcessId -ne $AppProcessId) { throw 'Unexpected native window owner' }

function Get-NamedControls([string]$Name) {
  $condition = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::NameProperty, $Name
  )
  $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
}

function Invoke-RealControl($Element) {
  $pattern = $null
  if ($Element.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) {
    $pattern.Invoke()
    return $true
  }
  if ($Element.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) {
    $pattern.Select()
    return $true
  }
  return $false
}

if ($Action -eq 'tab') {
  foreach ($element in (Get-NamedControls 'Tun Mode')) {
    if ($element.Current.ControlType -eq [System.Windows.Automation.ControlType]::TabItem -and
        $element.Current.IsEnabled -and (Invoke-RealControl $element)) { 'ok'; return }
  }
} elseif ($Action -in @('switch','enable')) {
  foreach ($element in (Get-NamedControls 'Tun Mode')) {
    $pattern = $null
    if (!$element.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) { continue }
    if ($Action -eq 'switch') {
      @{ enabled = $element.Current.IsEnabled; checked = $pattern.Current.ToggleState -eq [System.Windows.Automation.ToggleState]::On } |
        ConvertTo-Json -Compress
      return
    }
    if ($element.Current.IsEnabled -and $pattern.Current.ToggleState -eq [System.Windows.Automation.ToggleState]::Off) {
      $pattern.Toggle()
      'ok'
      return
    }
  }
} elseif ($Action -eq 'install') {
  # The WebView's modal portal owns its own accessible subtree. Walk only
  # visible enabled modal panes from the already verified installed window.
  $nodes = $root.FindAll(
    [System.Windows.Automation.TreeScope]::Descendants,
    [System.Windows.Automation.Condition]::TrueCondition
  )
  # Chromium maps the HTML consent dialog to a Window. Require the exact
  # owned modal title (including the historical archived title), not a
  # generic action elsewhere in the application.
  $windowType = [System.Windows.Automation.ControlType]::Window
  $dialogs = @($nodes | Where-Object {
    $current = $_.Current
    !$current.IsOffscreen -and $current.IsEnabled -and
    $current.ControlType -eq $windowType -and
    ([string]::Equals($current.Name, 'Install Service', [StringComparison]::OrdinalIgnoreCase) -or
     [string]::Equals($current.Name, 'Service mode is unavailable in this build; Meow runs as a local process.', [StringComparison]::OrdinalIgnoreCase))
  })
  if ($dialogs.Count -ne 1) { return }
  $buttonType = [System.Windows.Automation.ControlType]::Button
  $buttonCondition = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty, $buttonType
  )
  $buttons = $dialogs[0].FindAll([System.Windows.Automation.TreeScope]::Descendants, $buttonCondition)
  $install = Find-VisibleConsentButton $buttons 'Install Service'
  $cancel = Find-VisibleConsentButton $buttons 'Cancel'
  if (!$install -or !$cancel) { return }
  $pattern = $null
  if ($install.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) {
    $pattern.Invoke()
    'ok'
    return
  }
} elseif ($Action -eq 'quit') {
  # Use the application's normal, configured global Quit command, not kill/WMI.
  $shell = New-Object -ComObject WScript.Shell
  if ($shell.AppActivate($AppProcessId)) { $shell.SendKeys('^+{F9}'); 'ok' }
} elseif ($Action -eq 'snapshot') {
  # The app uses a React modal; its portal can temporarily hide the previous
  # content tree. Capture only nonsensitive control metadata from this window.
  $nodes = $root.FindAll(
    [System.Windows.Automation.TreeScope]::Descendants,
    [System.Windows.Automation.Condition]::TrueCondition
  )
  $kinds = @('ControlType.Button', 'ControlType.TabItem', 'ControlType.CheckBox',
    'ControlType.Window', 'ControlType.Pane', 'ControlType.Document')
  $receipt = foreach ($element in ($nodes | Select-Object -First 240)) {
    $current = $element.Current
    $kind = $current.ControlType.ProgrammaticName
    if ($kind -notin $kinds) { continue }
    $name = $current.Name
    # Scope labels to the UI under test; never archive arbitrary user content.
    if ($name -notmatch '^(Tun Mode|Install Service|Reinstall service|Repair service|Cancel|Service mode is unavailable in this build; Meow runs as a local process\.)$') {
      $name = ''
    }
    @{ name = $name; kind = $kind; localizedType = $current.LocalizedControlType;
       enabled = $current.IsEnabled; offscreen = $current.IsOffscreen;
       patterns = @($element.GetSupportedPatterns() | ForEach-Object ProgrammaticName) }
  }
  @{ window = $root.Current.Name; offscreen = $root.Current.IsOffscreen;
     rawCount = $nodes.Count; controls = @($receipt | Select-Object -First 60) } |
    ConvertTo-Json -Compress -Depth 6
}
