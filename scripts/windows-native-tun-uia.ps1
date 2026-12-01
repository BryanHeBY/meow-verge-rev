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
  $names = @('Tun Mode','Install Service')
  $window = $root.Current.Name
  $receipt = foreach ($name in $names) {
    foreach ($element in (Get-NamedControls $name)) {
      @{ name = $name; kind = $element.Current.ControlType.ProgrammaticName; enabled = $element.Current.IsEnabled;
         patterns = @($element.GetSupportedPatterns() | ForEach-Object ProgrammaticName) }
    }
  }
  @{ window = $window; controls = @($receipt) } | ConvertTo-Json -Compress -Depth 5
}
