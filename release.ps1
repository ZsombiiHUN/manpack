# SPDX-License-Identifier: MPL-2.0
# Signs a release that GitHub has built. How to make one is in CONTRIBUTING.md.
#
#   .\release.ps1
#
# Takes the draft release of the version in Cargo.toml, makes sure that every file in it was built by our own workflow
# from the tagged commit, signs the lists of update files and adds the signatures to the draft. It does not publish it.
#
# The key is outside this folder and not on GitHub. Back it up and keep it secret: without it no installed copy accepts
# another update, and whoever has it can send every user a program.
param([string]$Key = "$HOME\.manpack\release.key")

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
function Invoke-Tool([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program failed" }
}

$repo = 'ZsombiiHUN/manpack'
$tag = 'v' + [regex]::Match((Get-Content -Raw Cargo.toml), '(?m)^version = "(.+?)"').Groups[1].Value
if (-not (Test-Path $Key)) { throw "There is no key at $Key" }
$release = Invoke-Tool gh @('release', 'view', $tag, '--repo', $repo, '--json', 'isDraft') | ConvertFrom-Json
if (-not $release.isDraft) { throw "$tag is published already" }
Invoke-Tool git @('fetch', '--quiet', 'origin', 'tag', $tag)
$commit = Invoke-Tool git @('rev-parse', "$tag^{commit}")

$files = "$PSScriptRoot\target\signing"
if (Test-Path $files) { Remove-Item -Recurse -Force $files }
Invoke-Tool gh @('release', 'download', $tag, '--repo', $repo, '--dir', $files)
Remove-Item "$files\*.sig"
foreach ($file in Get-ChildItem $files) {
    Invoke-Tool gh @('attestation', 'verify', $file.FullName, '--repo', $repo, '--source-ref', "refs/tags/$tag",
        '--source-digest', $commit, '--signer-workflow', "$repo/.github/workflows/build.yml", '--deny-self-hosted-runners') | Out-Null
    "Built by GitHub from ${tag}: $($file.Name)"
}

$source = (Get-Content -Raw crates\manpack\src\updates.rs) -replace '\s', ''
foreach ($system in 'win', 'linux') {
    $list = "$files\releases.$system.json"
    foreach ($asset in (Get-Content -Raw $list | ConvertFrom-Json).Assets) {
        $hash = (Get-FileHash -Algorithm SHA256 "$files\$($asset.FileName)").Hash
        if ($hash -ne $asset.SHA256) { throw "$($asset.FileName) is not the file in the list" }
    }
    $public = Invoke-Tool cargo @('run', '--quiet', '--release', '--locked', '-p', 'manpack-proto', '--example', 'sign_update', '--', $Key, $list)
    if (-not $source.Contains(($public -replace '\s', '').Trim('[', ']'))) {
        throw "This key is not the PUBLIC_KEY in crates\manpack\src\updates.rs, so the app would refuse the update"
    }
    Invoke-Tool gh @('release', 'upload', $tag, "$list.sig", '--repo', $repo, '--clobber')
}
"Signed. Look at the draft and try it out, then publish it. After that nobody can change it any more:"
"  gh release edit $tag --repo $repo --draft=false --latest"
