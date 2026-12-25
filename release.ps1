# Builds a release: installer, update files and the server, all in target\releases.
#
#   .\release.ps1 -Linux <folder>
#
# The folder is the unpacked "manpack-app-linux-x64" from this commit's GitHub run; without it, the release has no Linux app.
#
# The list of update files is signed with a key outside this folder, made on first use. Back that file up and keep it
# secret: without it no installed copy accepts another update, and whoever has it can send every user a program.
param([string]$Key = "$HOME\.manpack\release.key", [string]$Linux)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
function Invoke-Tool([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program failed" }
}

$version = [regex]::Match((Get-Content -Raw Cargo.toml), '(?m)^version = "(.+?)"').Groups[1].Value
$out = "$PSScriptRoot\target\releases"
$staging = "$PSScriptRoot\target\staging"
if (Test-Path "$out\Manpack-$version-full.nupkg") { throw "Version $version was built before: raise it in Cargo.toml" }

Invoke-Tool cargo @('build', '--release', '--locked', '-p', 'manpack', '-p', 'manpack-server', '-p', 'manpack-headless')
Invoke-Tool cargo @('build', '--release', '--locked', '-p', 'manpack-proto', '--example', 'sign_update')
if (Test-Path $staging) { Remove-Item -Recurse -Force $staging }
New-Item -ItemType Directory -Force "$staging\app", "$staging\server", $out, (Split-Path $Key) | Out-Null

# The licences of everything inside the programs
$packages = (cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | Out-String |
    ConvertFrom-Json).packages | Where-Object source | Sort-Object name, version
$text = New-Object Text.StringBuilder
foreach ($package in $packages) {
    [void]$text.AppendLine(('=' * 80)).AppendLine("$($package.name) $($package.version)  $($package.license)")
    [void]$text.AppendLine($package.repository)
    $folder = Split-Path $package.manifest_path
    foreach ($file in Get-ChildItem $folder -File | Where-Object Name -Match '^(LICEN[SC]E|COPYING|NOTICE)') {
        [void]$text.AppendLine().AppendLine([IO.File]::ReadAllText($file.FullName))
    }
}
foreach ($folder in "$staging\app", "$staging\server") {
    [IO.File]::WriteAllText("$folder\THIRD-PARTY-LICENSES.txt", $text.ToString())
    Copy-Item LICENSE "$folder\LICENSE.txt"
}
Copy-Item target\release\manpack.exe "$staging\app"
Copy-Item target\release\manpack-server.exe, target\release\manpack-headless.exe "$staging\server"
Compress-Archive "$staging\server\*" "$out\manpack-server-$version-windows.zip" -Force

Invoke-Tool dotnet @('tool', 'restore')
Invoke-Tool dotnet @('vpk', 'pack', '--packId', 'Manpack', '--packVersion', $version, '--packDir', "$staging\app",
    '--runtime', 'win-x64', '--mainExe', 'manpack.exe', '--packTitle', 'Manpack', '--packAuthors', 'Manpack contributors',
    '--icon', 'crates\manpack\assets\icon.ico', '--outputDir', $out)

$lists = @("$out\releases.win.json")
if ($Linux) {
    if (-not (Test-Path "$Linux\Manpack-$version-linux-full.nupkg")) { throw "$Linux has no Linux app of version $version" }
    Copy-Item "$Linux\*.AppImage", "$Linux\*.nupkg", "$Linux\releases.linux.json" $out -Force
    $lists += "$out\releases.linux.json"
}
foreach ($list in $lists) {
    $public = & target\release\examples\sign_update.exe $Key $list
    if ($LASTEXITCODE) { throw 'signing failed' }
}
Copy-Item packaging\linux\manpack-arma $out -Force
$source = (Get-Content -Raw crates\manpack\src\updates.rs) -replace '\s', ''
if (-not $source.Contains(($public -replace '\s', '').Trim('[', ']'))) {
    Write-Warning "This key is not the PUBLIC_KEY in crates\manpack\src\updates.rs, so the app will refuse the update: $public"
}
Get-ChildItem $out | Select-Object Name, Length | Format-Table
"Put these on GitHub as release v${version}: the installer, the .AppImage, manpack-arma, the .zip, the .deb files from this commit's GitHub run, this version's .nupkg files, and each releases.*.json with its .sig"
