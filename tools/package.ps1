[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $Version,
    [string] $Binary = "target/release/fram.exe",
    [string] $OutputDirectory = "dist",
    [string] $ManifestPath = "bucket/fram.json",
    [switch] $UpdateManifest
)

$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $repositoryRoot

$normalizedVersion = $Version.Trim()
if ($normalizedVersion.StartsWith("v") -or $normalizedVersion.StartsWith("V")) {
    $normalizedVersion = $normalizedVersion.Substring(1)
}
if ($normalizedVersion -notmatch '^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$') {
    throw "Version '$Version' is not a valid semantic version (expected X.Y.Z)."
}

$cargoToml = [System.IO.File]::ReadAllText((Join-Path $repositoryRoot "Cargo.toml"))
if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Could not read package version from Cargo.toml."
}
$cargoVersion = $Matches[1]
if ($cargoVersion -ne $normalizedVersion) {
    throw "Cargo.toml version '$cargoVersion' does not match requested version '$normalizedVersion'."
}
if ($cargoToml -notmatch '(?m)^description\s*=\s*"([^"]+)"') {
    throw "Could not read package description from Cargo.toml."
}
$description = $Matches[1]
if ($cargoToml -notmatch '(?m)^repository\s*=\s*"([^"]+)"') {
    throw "Could not read repository URL from Cargo.toml."
}
$repository = $Matches[1].TrimEnd("/")
if ($cargoToml -notmatch '(?m)^license\s*=\s*"([^"]+)"') {
    throw "Could not read license from Cargo.toml."
}
$license = $Matches[1]

$binaryPath = if ([System.IO.Path]::IsPathRooted($Binary)) { $Binary } else { Join-Path $repositoryRoot $Binary }
if (-not (Test-Path -LiteralPath $binaryPath -PathType Leaf)) {
    throw "Release binary '$Binary' was not found. Run 'cargo build --release --locked' first."
}

$outputRoot = if ([System.IO.Path]::IsPathRooted($OutputDirectory)) { $OutputDirectory } else { Join-Path $repositoryRoot $OutputDirectory }
New-Item -ItemType Directory -Force -Path $outputRoot | Out-Null

$archiveName = "fram-v$normalizedVersion-windows-amd64.zip"
$archivePath = Join-Path $outputRoot $archiveName
$checksumPath = "$archivePath.sha256"
$stageDirectory = Join-Path ([System.IO.Path]::GetTempPath()) ("fram-package-" + [Guid]::NewGuid().ToString("N"))

New-Item -ItemType Directory -Force -Path $stageDirectory | Out-Null
try {
    Copy-Item -LiteralPath $binaryPath -Destination (Join-Path $stageDirectory "fram.exe")
    foreach ($extraFile in @("LICENSE", "README.md")) {
        $extraPath = Join-Path $repositoryRoot $extraFile
        if (Test-Path -LiteralPath $extraPath -PathType Leaf) {
            Copy-Item -LiteralPath $extraPath -Destination (Join-Path $stageDirectory $extraFile)
        }
    }
    $conptyDirectory = Join-Path $repositoryRoot "vendor/conpty/win-x64"
    foreach ($conptyFile in @("conpty.dll", "OpenConsole.exe")) {
        $conptyPath = Join-Path $conptyDirectory $conptyFile
        if (-not (Test-Path -LiteralPath $conptyPath -PathType Leaf)) {
            throw "Bundled ConPTY file '$conptyFile' was not found at '$conptyPath'."
        }
        Copy-Item -LiteralPath $conptyPath -Destination (Join-Path $stageDirectory $conptyFile)
    }
    $conptyLicensePath = Join-Path $repositoryRoot "vendor/conpty/LICENSE"
    if (-not (Test-Path -LiteralPath $conptyLicensePath -PathType Leaf)) {
        throw "Bundled ConPTY license was not found at '$conptyLicensePath'."
    }
    Copy-Item -LiteralPath $conptyLicensePath -Destination (Join-Path $stageDirectory "CONPTY-LICENSE.txt")
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    if (Test-Path -LiteralPath $archivePath) {
        Remove-Item -LiteralPath $archivePath -Force
    }
    [System.IO.Compression.ZipFile]::CreateFromDirectory($stageDirectory, $archivePath)
} finally {
    Remove-Item -LiteralPath $stageDirectory -Recurse -Force -ErrorAction SilentlyContinue
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archivePath).Hash.ToLowerInvariant()
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($checksumPath, $hash, $utf8NoBom)

if ($UpdateManifest) {
    $manifestFile = if ([System.IO.Path]::IsPathRooted($ManifestPath)) { $ManifestPath } else { Join-Path $repositoryRoot $ManifestPath }
    $manifestDirectory = Split-Path -Parent $manifestFile
    if ($manifestDirectory) {
        New-Item -ItemType Directory -Force -Path $manifestDirectory | Out-Null
    }

    $escapedDescription = $description.Replace('\', '\\').Replace('"', '\"')
    $manifestJson = @"
{
    "version": "$normalizedVersion",
    "description": "$escapedDescription",
    "homepage": "$repository",
    "license": "$license",
    "architecture": {
        "64bit": {
            "url": "$repository/releases/download/v$normalizedVersion/$archiveName",
            "hash": "$hash",
            "bin": "fram.exe"
        }
    },
    "checkver": {
        "github": "$repository"
    },
    "autoupdate": {
        "architecture": {
            "64bit": {
                "url": "$repository/releases/download/v`$version/fram-v`$version-windows-amd64.zip",
                "hash": {
                    "url": "$repository/releases/download/v`$version/fram-v`$version-windows-amd64.zip.sha256"
                }
            }
        }
    }
}
"@
    $manifestJson = $manifestJson -replace "`r`n", "`n"
    if (-not $manifestJson.EndsWith("`n")) {
        $manifestJson += "`n"
    }
    [System.IO.File]::WriteAllText($manifestFile, $manifestJson, $utf8NoBom)
}

Write-Host "Archive:  $archivePath"
Write-Host "SHA-256:  $hash"
if ($UpdateManifest) {
    Write-Host "Manifest: $ManifestPath"
}
