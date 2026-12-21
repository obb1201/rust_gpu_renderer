<#
.SYNOPSIS
Downloads the Khronos Sponza scene (glTF) into assets/external/sponza/ and the
default sky (an HDR photo) into assets/external/sky/.

.DESCRIPTION
Sponza is too big to keep in this repo (71 files, about 53 MB), so this script
fetches it from GitHub. It always takes the same pinned commit, so everyone gets
the same bytes.

How it works:
1. Ask the GitHub API for the list of files in the Sponza folder at that commit.
   Each entry has the file's name, size and git "blob" hash.
2. For each file: if a local copy exists and its blob hash matches, skip it.
   Otherwise download it from raw.githubusercontent.com to a temporary name,
   check its blob hash, and only then give it its real name.
3. Check the SHA-256 of Sponza.gltf and Sponza.bin against the hashes below.
   These are written here, not taken from the API, so a changed listing is caught.
4. Download the sky, Poly Haven's kloofendal_48d_partly_cloudy_puresky at 4K
   (20.7 MB, CC0), unless a copy with the right SHA-256 is already there, and
   check its SHA-256 before giving it its real name.

Running it again with good files downloads nothing and exits 0.
A git blob hash is SHA-1 of "blob <size>", a zero byte, then the file's bytes.
It is what git itself uses to name file contents.

Set GITHUB_TOKEN to raise the API's limit of 60 requests an hour, if needed.

.EXAMPLE
pwsh -File scripts/fetch-assets.ps1
#>

$ErrorActionPreference = 'Stop'

$Repo = 'KhronosGroup/glTF-Sample-Assets'
$Commit = '6927e3f720516e33929f0361d564a2c075f4b3d2'
$Folder = 'Models/Sponza/glTF'
$ExpectedFileCount = 71
$Sha256 = @{
    'Sponza.gltf' = '646C10CBC8FAB990CA29F363E90E2D65155F3A3569506852EB1434A9465B9501'
    'Sponza.bin'  = 'FDBDBFB6A76EDEB6626F28A1401BC1536BB1C864131A64E90FBC3DF2D2D191BD'
}

# The sky: Poly Haven's kloofendal_48d_partly_cloudy_puresky, 4K (CC0).
$SkyFile = 'kloofendal_48d_partly_cloudy_puresky_4k.hdr'
$SkyUrl = "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/4k/$SkyFile"
$SkySha256 = '3061C00A16ECAE748E84FD6C44C04804F539C118BB66325DB858BAD87B11BF88'

$repoRoot = Split-Path -Parent $PSScriptRoot
$target = Join-Path $repoRoot 'assets/external/sponza'
New-Item -ItemType Directory -Force $target | Out-Null

function Get-GitBlobHash([string]$Path) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    $sha1 = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA1)
    $sha1.AppendData([Text.Encoding]::ASCII.GetBytes("blob $($bytes.Length)`0"))
    $sha1.AppendData($bytes)
    [Convert]::ToHexString($sha1.GetHashAndReset()).ToLowerInvariant()
}

$headers = @{ 'User-Agent' = 'fetch-assets'; 'Accept' = 'application/vnd.github+json' }
if ($env:GITHUB_TOKEN) { $headers['Authorization'] = "Bearer $env:GITHUB_TOKEN" }

$listUrl = "https://api.github.com/repos/$Repo/contents/$Folder`?ref=$Commit"
# Store the answer first: Invoke-RestMethod passes a JSON list down a pipe as one
# object, and only a stored list is split into its items by the pipe.
$listing = Invoke-RestMethod -Uri $listUrl -Headers $headers
$files = @($listing | Where-Object type -eq 'file')
if ($files.Count -ne $ExpectedFileCount) {
    throw "expected $ExpectedFileCount files in $Folder at $Commit, the API listed $($files.Count)"
}

$timer = [Diagnostics.Stopwatch]::StartNew()
$downloadedFiles = 0
$downloadedBytes = 0
foreach ($file in $files) {
    $path = Join-Path $target $file.name
    if ((Test-Path $path) -and (Get-GitBlobHash $path) -eq $file.sha) {
        continue
    }
    $partial = "$path.partial"
    $url = "https://raw.githubusercontent.com/$Repo/$Commit/$Folder/$($file.name)"
    Write-Host "Downloading $($file.name) ($([math]::Round($file.size / 1e6, 2)) MB)"
    Invoke-WebRequest -Uri $url -OutFile $partial
    $got = Get-GitBlobHash $partial
    if ($got -ne $file.sha) {
        Remove-Item $partial
        throw "$($file.name): git blob hash $got, expected $($file.sha)"
    }
    Move-Item -Force $partial $path
    $downloadedFiles++
    $downloadedBytes += $file.size
}
$timer.Stop()

foreach ($name in $Sha256.Keys) {
    $got = (Get-FileHash (Join-Path $target $name) -Algorithm SHA256).Hash
    if ($got -ne $Sha256[$name]) {
        throw "${name}: SHA-256 $got, expected $($Sha256[$name])"
    }
}

$mb = [math]::Round($downloadedBytes / 1e6, 1)
$seconds = [math]::Round($timer.Elapsed.TotalSeconds, 1)
Write-Host "Downloaded $downloadedFiles of $($files.Count) files ($mb MB) in $seconds s."
Write-Host "Verified: all $($files.Count) git blob hashes, SHA-256 of $($Sha256.Keys -join ' and ')."
Write-Host "Sponza is in $target"

# The default sky: one file from Poly Haven, checked against the SHA-256 below.
$skyDir = Join-Path $repoRoot 'assets/external/sky'
$skyPath = Join-Path $skyDir $SkyFile
New-Item -ItemType Directory -Force $skyDir | Out-Null
if ((Test-Path $skyPath) -and (Get-FileHash $skyPath -Algorithm SHA256).Hash -eq $SkySha256) {
    Write-Host "Sky: $SkyFile is already there and verified."
} else {
    $partial = "$skyPath.partial"
    Write-Host "Downloading $SkyFile (20.7 MB)"
    $skyTimer = [Diagnostics.Stopwatch]::StartNew()
    Invoke-WebRequest -Uri $SkyUrl -Headers @{ 'User-Agent' = 'fetch-assets' } -OutFile $partial
    $got = (Get-FileHash $partial -Algorithm SHA256).Hash
    if ($got -ne $SkySha256) {
        Remove-Item $partial
        throw "${SkyFile}: SHA-256 $got, expected $SkySha256"
    }
    Move-Item -Force $partial $skyPath
    Write-Host "Sky: downloaded and verified $SkyFile in $([math]::Round($skyTimer.Elapsed.TotalSeconds, 1)) s."
}
Write-Host "The sky is in $skyDir"
