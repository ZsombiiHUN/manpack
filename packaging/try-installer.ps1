# SPDX-License-Identifier: MPL-2.0
# Installs Manpack from target\releases as people do, looks whether it runs, and removes it again. Meant for a machine that
# is thrown away afterwards, so it refuses to run where Manpack is installed already.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\.."
$folder = "$env:LOCALAPPDATA\Manpack"
if (Test-Path $folder) { throw 'Manpack is installed here' }
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Manpack'

function Wait-Until([string]$What, [scriptblock]$Test) {
    foreach ($try in 1..120) {
        if (& $Test) { return Write-Host "ok: $What" }
        Start-Sleep -Milliseconds 500
    }
    throw "not so: $What"
}

$setup = Start-Process (Get-Item target\releases\Manpack-win-Setup.exe) -ArgumentList '--silent' -PassThru
if (-not $setup.WaitForExit(120000)) { throw 'the installer does not end' }
if ($setup.ExitCode) { throw "the installer failed: $($setup.ExitCode)" }
Wait-Until 'the program is there' { Test-Path "$folder\current\manpack.exe" }
Wait-Until 'Windows lists it' { Test-Path $entry }
$version = [regex]::Match((Get-Content -Raw Cargo.toml), '(?m)^version = "(.+?)"').Groups[1].Value
$listed = (Get-ItemProperty $entry).DisplayVersion
if ($listed -ne $version) { throw "Windows lists $listed" }

# The installer may have started it already
if (-not (Get-Process manpack -ErrorAction SilentlyContinue)) { Start-Process "$folder\current\manpack.exe" }
Wait-Until 'its window is open' { Get-Process manpack -ErrorAction SilentlyContinue | Where-Object MainWindowTitle -eq 'Manpack' }
Start-Sleep 5
if (-not (Get-Process manpack -ErrorAction SilentlyContinue | Where-Object Responding)) { throw 'it stopped, or hangs' }
Get-Process manpack | Stop-Process -Force

$remove = Start-Process "$folder\Update.exe" -ArgumentList 'uninstall', '--silent' -PassThru
if (-not $remove.WaitForExit(120000)) { throw 'removing it does not end' }
Wait-Until 'Windows no longer lists it' { -not (Test-Path $entry) }
Wait-Until 'the program is gone' { -not (Test-Path "$folder\current\manpack.exe") }
