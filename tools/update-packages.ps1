[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $Version,
    [Parameter(Mandatory = $true)]
    [string] $WindowsZip,
    [Parameter(Mandatory = $true)]
    [string] $MacosArm64TarGz,
    [Parameter(Mandatory = $true)]
    [string] $MacosX86_64TarGz,
    [string] $ScoopManifestPath = "bucket/fram.json",
    [string] $HomebrewFormulaPath = "Formula/fram.rb"
)

$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $repositoryRoot
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Resolve-RepoPath {
    param(
        [Parameter(Mandatory = $true)]
        [string] $Path
    )

    if ([System.IO.Path]::IsPathRooted($Path)) {
        return $Path
    }
    return Join-Path $repositoryRoot $Path
}

function Get-ArchiveHash {
    param(
        [Parameter(Mandatory = $true)]
        [string] $Path
    )

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Release archive '$Path' was not found."
    }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
    $checksumPath = "$Path.sha256"
    if (Test-Path -LiteralPath $checksumPath -PathType Leaf) {
        $recorded = ([System.IO.File]::ReadAllText($checksumPath)).Trim().ToLowerInvariant()
        if ($recorded -ne $hash) {
            throw "Checksum file '$checksumPath' does not match archive hash '$hash'."
        }
    }
    return $hash
}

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

$windowsZipPath = Resolve-RepoPath $WindowsZip
$macosArm64Path = Resolve-RepoPath $MacosArm64TarGz
$macosX86_64Path = Resolve-RepoPath $MacosX86_64TarGz
$expectedWindowsName = "fram-v$normalizedVersion-windows-amd64.zip"
$expectedArm64Name = "fram-v$normalizedVersion-macos-arm64.tar.gz"
$expectedX86_64Name = "fram-v$normalizedVersion-macos-x86_64.tar.gz"

if ((Split-Path -Leaf $windowsZipPath) -ne $expectedWindowsName) {
    throw "Windows archive must be named '$expectedWindowsName'."
}
if ((Split-Path -Leaf $macosArm64Path) -ne $expectedArm64Name) {
    throw "macOS arm64 archive must be named '$expectedArm64Name'."
}
if ((Split-Path -Leaf $macosX86_64Path) -ne $expectedX86_64Name) {
    throw "macOS x86_64 archive must be named '$expectedX86_64Name'."
}

$windowsHash = Get-ArchiveHash $windowsZipPath
$arm64Hash = Get-ArchiveHash $macosArm64Path
$x86_64Hash = Get-ArchiveHash $macosX86_64Path

$escapedDescription = $description.Replace('\', '\\').Replace('"', '\"')

$scoopManifest = @"
{
    "version": "$normalizedVersion",
    "description": "$escapedDescription",
    "homepage": "$repository",
    "license": "$license",
    "architecture": {
        "64bit": {
            "url": "$repository/releases/download/v$normalizedVersion/$expectedWindowsName",
            "hash": "$windowsHash",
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
$scoopManifest = $scoopManifest -replace "`r`n", "`n"
if (-not $scoopManifest.EndsWith("`n")) {
    $scoopManifest += "`n"
}
$scoopFile = Resolve-RepoPath $ScoopManifestPath
$scoopDirectory = Split-Path -Parent $scoopFile
if ($scoopDirectory) {
    New-Item -ItemType Directory -Force -Path $scoopDirectory | Out-Null
}
[System.IO.File]::WriteAllText($scoopFile, $scoopManifest, $utf8NoBom)

$homebrewFormula = @"
class Fram < Formula
  desc "$escapedDescription"
  homepage "$repository"
  version "$normalizedVersion"
  license "$license"

  on_macos do
    on_arm do
      url "$repository/releases/download/v$normalizedVersion/$expectedArm64Name"
      sha256 "$arm64Hash"
    end

    on_intel do
      url "$repository/releases/download/v$normalizedVersion/$expectedX86_64Name"
      sha256 "$x86_64Hash"
    end
  end

  def install
    bin.install "fram"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fram --version")
  end
end
"@
$homebrewFormula = $homebrewFormula -replace "`r`n", "`n"
if (-not $homebrewFormula.EndsWith("`n")) {
    $homebrewFormula += "`n"
}
$formulaFile = Resolve-RepoPath $HomebrewFormulaPath
$formulaDirectory = Split-Path -Parent $formulaFile
if ($formulaDirectory) {
    New-Item -ItemType Directory -Force -Path $formulaDirectory | Out-Null
}
[System.IO.File]::WriteAllText($formulaFile, $homebrewFormula, $utf8NoBom)

Write-Host "Scoop manifest:   $ScoopManifestPath"
Write-Host "Homebrew formula: $HomebrewFormulaPath"
Write-Host "Windows SHA-256:  $windowsHash"
Write-Host "macOS arm64:      $arm64Hash"
Write-Host "macOS x86_64:     $x86_64Hash"
