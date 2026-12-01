param(
  [Parameter(Mandatory)][int]$AppProcessId,
  [Parameter(Mandatory)][ValidateSet('tab','switch','enable','install','quit','snapshot')][string]$Action
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
  throw 'The native UI fixture only runs on a disposable hosted GitHub Actions runner'
}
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
  $buttons = @(Get-NamedControls 'Install Service' | Where-Object {
    $_.Current.ControlType -eq [System.Windows.Automation.ControlType]::Button -and $_.Current.IsEnabled
  })
  if ($buttons.Count -eq 1 -and (Invoke-RealControl $buttons[0])) { 'ok'; return }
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
    @{ name = $name; kind = $kind; enabled = $current.IsEnabled; offscreen = $current.IsOffscreen;
       patterns = @($element.GetSupportedPatterns() | ForEach-Object ProgrammaticName) }
  }
  @{ window = $root.Current.Name; offscreen = $root.Current.IsOffscreen;
     rawCount = $nodes.Count; controls = @($receipt | Select-Object -First 60) } |
    ConvertTo-Json -Compress -Depth 6
}
