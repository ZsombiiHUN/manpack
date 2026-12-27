# SPDX-License-Identifier: MPL-2.0
# Builds the installer, the portable app, the update package and the server for Windows into target\releases.
# Needs Python and the .NET SDK. GitHub runs this for a release; the list of update files must then still be signed,
# which release.ps1 does.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\.."
function Invoke-Tool([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program failed" }
}

$version = [regex]::Match((Get-Content -Raw Cargo.toml), '(?m)^version = "(.+?)"').Groups[1].Value
$out = "$PWD\target\releases"
$staging = "$PWD\target\staging"
foreach ($folder in $out, $staging) { if (Test-Path $folder) { Remove-Item -Recurse -Force $folder } }
New-Item -ItemType Directory -Force "$staging\app", "$staging\server", $out | Out-Null

Invoke-Tool cargo @('build', '--release', '--locked', '-p', 'manpack', '-p', 'manpack-server', '-p', 'manpack-headless')

# The licences of everything inside the programs
$windows = 'x86_64-pc-windows-msvc'
Invoke-Tool python @('packaging\licences.py', "$staging\app\THIRD-PARTY-LICENSES.txt", $windows, 'manpack')
Invoke-Tool python @('packaging\licences.py', "$staging\server\THIRD-PARTY-LICENSES.txt", $windows, 'manpack-server', 'manpack-headless')
foreach ($folder in "$staging\app", "$staging\server") { Copy-Item LICENSE "$folder\LICENSE.txt" }
Copy-Item target\release\manpack.exe "$staging\app"
Copy-Item target\release\manpack-server.exe, target\release\manpack-headless.exe "$staging\server"
Compress-Archive "$staging\server\*" "$out\manpack-server-$version-windows.zip"

Invoke-Tool dotnet @('tool', 'restore')
Invoke-Tool dotnet @('vpk', 'pack', '--packId', 'Manpack', '--packVersion', $version, '--packDir', "$staging\app",
    '--runtime', 'win-x64', '--mainExe', 'manpack.exe', '--packTitle', 'Manpack', '--packAuthors', 'Manpack contributors',
    '--icon', 'crates\manpack\assets\icon.ico', '--outputDir', $out)
# For older updaters and for uploading, which we do not use
Remove-Item "$out\RELEASES", "$out\assets.win.json"
Get-ChildItem $out | Select-Object Name, Length | Format-Table
