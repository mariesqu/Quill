# Install, start, update and uninstall Quill with its installer. Only for
# GitHub's machines, because it changes the installed Quill and its settings.
#
#   pwsh scripts/windows/check-msi.ps1 <new.msi> <version> <msi of 1.0.0>
param(
    [Parameter(Mandatory)][string]$Msi,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$OldMsi
)
$ErrorActionPreference = 'Stop'
if ($env:CI -ne 'true') { throw "only for GitHub's machines" }
$Msi = (Resolve-Path $Msi).Path
$OldMsi = (Resolve-Path $OldMsi).Path
$folder = "$env:ProgramFiles\Quill"
$shortcut = "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\Quill\Quill.lnk"
$logs = "$HOME\.quill\quill.log.*"

function Assert($isTrue, $message) {
    if ($isTrue) { return }
    Write-Host "Quill's log:"
    Get-Content $logs -ErrorAction Ignore | Out-Host
    throw $message
}

# $what: /i or /x
function Invoke-Msi($what, $package) {
    Write-Host "── msiexec $what $package"
    $log = Join-Path $env:RUNNER_TEMP 'msi.log'
    $process = Start-Process msiexec -PassThru `
        -ArgumentList $what, "`"$package`"", '/qn', '/norestart', '/l*v', "`"$log`""
    # Without this, PowerShell does not keep the exit code.
    $null = $process.Handle
    $ended = $process.WaitForExit(180000)
    # 3010 would be: done, but Windows has to be restarted.
    if (-not $ended -or $process.ExitCode -ne 0) {
        Get-Content $log -Tail 150 -ErrorAction Ignore | Out-Host
        if (-not $ended) { throw 'the installer did not end within three minutes' }
        throw "the installer ended with $($process.ExitCode)"
    }
}

function Get-Entry {
    @(Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction Ignore |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'Quill' })
}

function Assert-Installed($version) {
    $entries = Get-Entry
    Assert ($entries.Count -eq 1) "Windows lists $($entries.Count) versions of Quill"
    Assert ($entries[0].DisplayVersion -eq $version) "Windows lists Quill $($entries[0].DisplayVersion)"
    $file = (Get-Item "$folder\quill.exe").VersionInfo.ProductVersion
    Assert ($file -like "$version*") "quill.exe is $file"
}

# From the Start menu, as a user does.
function Start-Quill {
    Write-Host '── start Quill'
    Remove-Item $logs -ErrorAction Ignore
    Start-Process $shortcut
    for ($waited = 0; $waited -lt 60; $waited++) {
        $process = Get-Process quill -ErrorAction Ignore
        if ($process) { return $process }
        Start-Sleep 1
    }
    Assert $false 'Quill did not start'
}

# Select-String fails when there is no such folder yet, whatever ErrorAction says.
function Test-Log($text) {
    $files = @(Get-ChildItem $logs -ErrorAction Ignore)
    $files.Count -gt 0 -and [bool](Select-String -Quiet -SimpleMatch $text $files)
}

function Assert-Runs($process) {
    for ($waited = 0; -not (Test-Log ' started at_login='); $waited++) {
        Assert (-not $process.HasExited) 'Quill has ended'
        Assert ($waited -lt 60) 'Quill did not start within a minute'
        Start-Sleep 1
    }
    Start-Sleep 10
    Assert (-not $process.HasExited) 'Quill has ended after its start'
    Assert (Test-Log 'overlay hotkey registered') 'Quill has no shortcut'
    Assert (-not (Test-Log ' ERROR ')) 'Quill has logged an error'
    # Not from Windows, where another program has installed it. `msvcp_win.dll`,
    # without a number, is a part of Windows.
    $runtime = @($process.Modules | Where-Object ModuleName -match '^(vcruntime|msvcp)\d')
    Assert ($runtime.Count -gt 0) 'Quill has loaded no C++ runtime'
    $runtime | Select-Object -ExpandProperty FileName | Out-Host
    Assert (-not ($runtime | Where-Object FileName -notlike "$folder\*")) 'the C++ runtime is not the one of Quill'
    Get-Content $logs | Out-Host
}

function Assert-Uninstalled {
    Assert (-not (Get-Process quill -ErrorAction Ignore)) 'Quill still runs'
    Assert (-not (Test-Path $folder)) "$folder is still there"
    Assert (-not (Test-Path $shortcut)) 'the entry in the Start menu is still there'
    Assert ((Get-Entry).Count -eq 0) 'Windows still lists Quill'
}

Write-Host '── a new installation, uninstalled while Quill runs'
Invoke-Msi /i $Msi
Assert-Installed $Version
Assert-Runs (Start-Quill)
Invoke-Msi /x $Msi
Assert-Uninstalled

Write-Host '── an update of 1.0.0 while it runs'
Invoke-Msi /i $OldMsi
Assert-Installed '1.0.0'
# The installer ends Quill by force, and what the user has must survive that.
$settings = "$HOME\.quill\config\user.yaml"
$history = "$HOME\.quill\history.db"
Remove-Item "$HOME\.quill" -Recurse -Force -ErrorAction Ignore
Assert (-not (Test-Path "$HOME\.quill")) 'the data of the first check is still there'
$null = New-Item (Split-Path $settings) -ItemType Directory -Force
Set-Content $settings "provider: ollama`nmodel: smoke-model`n"
$before = (Get-FileHash $settings).Hash
$old = Start-Quill
Start-Sleep 5
Assert (-not $old.HasExited) '1.0.0 has ended'
Assert (Test-Path $history) '1.0.0 has made no history'
python scripts/windows/history_entry.py add $history
Assert ($LASTEXITCODE -eq 0) 'no entry could be added to the history'
Invoke-Msi /i $Msi
Assert $old.HasExited '1.0.0 still runs'
Assert-Installed $Version
Assert-Runs (Start-Quill)
Assert ((Get-FileHash $settings).Hash -eq $before) 'the settings have changed'
python scripts/windows/history_entry.py find $history
Assert ($LASTEXITCODE -eq 0) 'the entry in the history is gone'
Assert (-not (Test-Log 'history::init_db failed')) 'the history of 1.0.0 cannot be opened'
Invoke-Msi /x $Msi
Assert-Uninstalled
Assert (Test-Path $settings) 'the settings went with the program'
Write-Host 'The installer works'
