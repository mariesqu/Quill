# Build Quill and pack it as an installer (.msi). Needs WiX Toolset 3.14 and the
# Microsoft C++ Build Tools.
#
#   pwsh scripts/windows/msi.ps1 <output directory>
param([Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$Out = (New-Item -ItemType Directory -Force $Out).FullName
Set-Location (Join-Path $PSScriptRoot '../..')
$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"').Matches[0].Groups[1].Value

cargo build --release --locked --bin quill

# The newest C++ runtime that comes with the build tools, for programs to take
# along.
$programs = ${env:ProgramFiles(x86)}
$vs = & "$programs\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products '*' -property installationPath
$runtime = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll" |
    Sort-Object { $_.VersionInfo.FileVersionRaw } | Select-Object -Last 1
if (-not $runtime) { throw "no C++ runtime in $vs" }
$runtimeDir = $runtime.DirectoryName
Write-Host "C++ runtime: $runtimeDir"

# A library that is missing in the installer would only be noticed on computers
# without it.
$text = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes("$PWD\target\release\quill.exe"))
$needed = [regex]::Matches($text, '(?i)(vcruntime|msvcp|concrt|vcomp|vccorlib)[0-9a-z_]*\.dll').Value |
    ForEach-Object ToLower | Sort-Object -Unique
Write-Host "Needed from it: $needed"
$unknown = $needed | Where-Object { $_ -notin 'vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll' }
if ($unknown) { throw "wix/main.wxs does not install $unknown" }

$work = (New-Item -ItemType Directory -Force 'target\wix').FullName
# One line per paragraph, and none of the characters that RTF uses is in it.
$paragraphs = (Get-Content -Raw LICENSE).Trim() -replace "`r", '' -split "`n`n" -replace "`n", ' '
if ("$paragraphs" -match '[\\{}]') { throw 'the licence needs escaping' }
Set-Content -Encoding ascii "$work\license.rtf" -Value (
    '{\rtf1\ansi\deff0{\fonttbl{\f0 Segoe UI;}}\fs18 ' + ($paragraphs -join '\par\par ') + '\par}')

$wix = "$programs\WiX Toolset v3.14\bin"
& "$wix\candle.exe" -nologo -arch x64 "-dVersion=$version" "-dVcRuntimeDir=$runtimeDir" `
    "-dLicenseRtf=$work\license.rtf" -out "$work\main.wixobj" wix\main.wxs
& "$wix\light.exe" -nologo -ext WixUIExtension -ext WixUtilExtension -cultures:en-us -spdb `
    -out "$Out\quill-$version-x86_64.msi" "$work\main.wixobj"
