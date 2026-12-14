# Builds the BLEWorker Windows release: installer and portable zip.
#
#   Usage:   powershell -NoProfile -ExecutionPolicy Bypass -File installer\build.ps1
#   Output:  dist\BLEWorker-<version>-windows-x64-setup.exe
#            dist\BLEWorker-<version>-windows-x64.zip
#
# Requires: Rust (MSVC toolchain) with cargo, Node.js, Inno Setup 6. All must be installed;
# cargo and node are looked up on PATH only.
# Run it only in the public repository or in an export-public.mjs copy of it: the build stops
# unless the Bluetooth SIG name tables are the stubs (they are not redistributable).
# Steps: SIG stub check -> rustflags environment check -> path hiding (--remap-path-prefix) ->
#        release build -> exe import check (no C runtime DLL) -> user path check of the exe
#        -> third-party notices check -> installer -> zip.
# The environment variable the script sets is restored when it ends.
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Get-TomlVersion {
    # Returns the first `version = "x.y.z"` that follows the given [section] header.
    param([string]$Path, [string]$Section)
    $inSection = $false
    foreach ($line in Get-Content -Path $Path) {
        if ($line -match '^\s*\[(.+?)\]\s*$') {
            $inSection = ($Matches[1] -eq $Section)
            continue
        }
        if ($inSection -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    return $null
}

function Get-FullPath {
    param([string]$Path)
    return [IO.Path]::GetFullPath($Path).TrimEnd('\')
}

function Get-ShortPath {
    # 8.3 short name of an existing folder, or $null.
    param([string]$Path)
    try {
        $fso = New-Object -ComObject Scripting.FileSystemObject
        return $fso.GetFolder($Path).ShortPath.TrimEnd('\')
    } catch {
        return $null
    }
}

function Find-UserPath {
    # Counts of each needle in the file's bytes, ASCII and UTF-16LE, case-insensitive. Returns hits.
    param([string]$File, [string[]]$Needles)
    $latin1 = [Text.Encoding]::GetEncoding(28591)
    $text = $latin1.GetString([IO.File]::ReadAllBytes($File))
    $hits = @()
    foreach ($needle in $Needles) {
        $forms = @(
            @{ Encoding = 'ASCII'; Pattern = $needle },
            @{ Encoding = 'UTF-16LE'; Pattern = $latin1.GetString([Text.Encoding]::Unicode.GetBytes($needle)) }
        )
        foreach ($f in $forms) {
            $n = [regex]::Matches($text, [regex]::Escape($f.Pattern), 'IgnoreCase').Count
            if ($n -gt 0) { $hits += ('{0} ({1}): {2}' -f $needle, $f.Encoding, $n) }
        }
    }
    return $hits
}

function Find-Tool {
    param([string]$Name, [string]$Hint)
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $cmd) { throw "$Name was not found on PATH. $Hint" }
    return $cmd.Source
}

# --- Version: crates\app-egui\Cargo.toml, or the workspace Cargo.toml when it inherits ---
$appToml = Join-Path $root 'crates\app-egui\Cargo.toml'
$wsToml = Join-Path $root 'Cargo.toml'
$version = Get-TomlVersion -Path $appToml -Section 'package'
if (-not $version) {
    $inherits = Select-String -Path $appToml -Pattern '^\s*version\.workspace\s*=\s*true' -Quiet
    if (-not $inherits) { throw "No version found in $appToml" }
    $version = Get-TomlVersion -Path $wsToml -Section 'workspace.package'
}
if (-not $version) { throw "No version found in $wsToml ([workspace.package])" }
Write-Host "== BLEWorker $version"

# --- Tools ---
$cargo = Find-Tool 'cargo' 'Install Rust (https://rustup.rs) or add its bin folder to PATH.'
$node = Find-Tool 'node' 'Install Node.js or add it to PATH.'

$iscc = $null
$cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
if ($cmd) {
    $iscc = $cmd.Source
} else {
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe')
    )
    foreach ($c in $candidates) {
        if ($c -and (Test-Path $c)) { $iscc = $c; break }
    }
}
if (-not $iscc) {
    throw 'Inno Setup 6 (ISCC.exe) was not found on PATH, in %LOCALAPPDATA%\Programs\Inno Setup 6 or in %ProgramFiles(x86)%\Inno Setup 6.'
}
Write-Host "== ISCC: $iscc"

# --- 1. The Bluetooth SIG name tables must be stubs ---
# The SIG data is not redistributable. Only the public repository (or an export-public.mjs
# copy of it) has stub tables (SIG_TABLES_INCLUDED = false), so only that tree may be released.
$sigDir = Join-Path $root 'crates\app-egui\src\names'
foreach ($name in 'company_ids.gen.rs', 'gatt_names.gen.rs', 'ad_types.gen.rs') {
    $sigFile = Join-Path $sigDir $name
    $isStub = $false
    if (Test-Path $sigFile) {
        $isStub = Select-String -Path $sigFile -Pattern '^\s*pub\s+const\s+SIG_TABLES_INCLUDED\s*:\s*bool\s*=\s*false\s*;' -Quiet
    }
    if (-not $isStub) {
        throw 'This tree contains the Bluetooth SIG name tables. Release builds must not ship them: build from the public repository (or an export-public.mjs copy), whose tables are stubs.'
    }
}

# --- 2. Rustflags from the environment would replace .cargo\config.toml (+crt-static, docs/BUILDING.md) ---
foreach ($var in @('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS')) {
    $value = [Environment]::GetEnvironmentVariable($var)
    if (-not [string]::IsNullOrEmpty($value)) {
        throw "$var is set ('$value'). It replaces the rustflags in .cargo\config.toml (+crt-static). Clear it and run again."
    }
}

# --- 2b. Path hiding: no path of this PC (account name) in the exe. Folders: cargo home (registry
# sources), rustup home (std sources), the repository and the target folder (build script output).
# rustc applies the last matching --remap-path-prefix, so the target folder comes after the
# repository. The target-specific variable is used because RUSTFLAGS would replace the +crt-static
# of .cargo\config.toml; +crt-static is repeated here so this variable can never drop it. The
# build has no explicit --target, and the variable of the host triple applies to it. No C code is
# compiled on Windows (the cc crate is only reached by Android, Haiku and Wayland dependencies),
# so there is no CFLAGS /d1trimfile: here. ---
$rustflagsVar = 'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS'
$savedRustflags = [Environment]::GetEnvironmentVariable($rustflagsVar, 'Process')
if (-not [string]::IsNullOrEmpty($savedRustflags)) {
    throw "$rustflagsVar is set ('$savedRustflags'). It replaces the rustflags of this script. Clear it and run again."
}
try {
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$eap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try { $metaJson = (& $cargo metadata --format-version 1 --no-deps) -join "`n" } finally { $ErrorActionPreference = $eap }
if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed (exit code $LASTEXITCODE)" }
$targetDir = ($metaJson | ConvertFrom-Json).target_directory
$remap = [ordered]@{
    (Get-FullPath $cargoHome) = '/cargo'
    (Get-FullPath $rustupHome) = '/rustup'
    (Get-FullPath $root) = '/build'
    (Get-FullPath $targetDir) = '/target'
}
foreach ($p in $remap.Keys) {
    # The variable is split at spaces, so a folder with a space cannot be remapped this way.
    if ($p -match '\s') { throw "Folder path has a space and cannot be hidden with $rustflagsVar : $p" }
}
$rustflags = (@('-C target-feature=+crt-static') +
    ($remap.Keys | ForEach-Object { "--remap-path-prefix=$_=$($remap[$_])" })) -join ' '
[Environment]::SetEnvironmentVariable($rustflagsVar, $rustflags, 'Process')
Write-Host '== path hiding'
$remap.Values | ForEach-Object { Write-Host "  --remap-path-prefix=<...>=$_" }

# --- 3. Release build ---
Write-Host '== cargo build -p app-egui --release --features sim'
& $cargo build -p app-egui --release --features sim
if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit code $LASTEXITCODE)" }

# --- 4. The exe must not import the C runtime from DLLs (docs/BUILDING.md) ---
Write-Host '== exe import check'
& (Join-Path $PSScriptRoot 'check-imports.ps1') -Path 'target\release\bleworker.exe'
if ($LASTEXITCODE -ne 0) { throw "exe import check failed (exit code $LASTEXITCODE)" }

# --- 4b. User path check of the exe: no profile folder, account name, cargo folder or repository
# path, in their long and 8.3 short forms ---
Write-Host '== user path check'
$needles = @()
foreach ($p in @($env:USERPROFILE, $cargoHome, $rustupHome, $root, $targetDir)) {
    if (-not $p) { continue }
    $long = Get-FullPath $p
    $needles += $long
    $short = Get-ShortPath $long
    if ($short -and $short -ne $long) { $needles += $short }
}
if ($env:USERNAME) { $needles += $env:USERNAME }
$needles += '.cargo'
$needles = @($needles | Select-Object -Unique)
$hits = @(Find-UserPath -File 'target\release\bleworker.exe' -Needles $needles)
if ($hits.Count -gt 0) {
    $hits | ForEach-Object { Write-Host "  $_" }
    throw "The exe contains a path of this PC ($($hits.Count) kind(s) of hit above)."
}
Write-Host ('  0 hits ({0} needles, ASCII and UTF-16LE)' -f $needles.Count)

# --- 5. Third-party notices must be up to date ---
Write-Host '== third-party notices check'
& $node scripts/gen-third-party-notices.mjs --check
if ($LASTEXITCODE -ne 0) { throw "Third-party notices check failed (exit code $LASTEXITCODE)" }

# --- 6. Files that go into the installer and the zip ---
$shipped = @(
    'target\release\bleworker.exe',
    'LICENSE-MIT',
    'LICENSE-APACHE',
    'THIRD-PARTY-NOTICES.txt',
    'README.md'
)
foreach ($rel in $shipped) {
    if (-not (Test-Path (Join-Path $root $rel))) { throw "Missing file: $rel" }
}

# --- 7. Installer ---
Write-Host '== Inno Setup'
& $iscc "/DAppVersion=$version" 'installer\bleworker.iss'
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed (exit code $LASTEXITCODE)" }
$setup = Join-Path $root "dist\BLEWorker-$version-windows-x64-setup.exe"
if (-not (Test-Path $setup)) { throw "Installer was not created: $setup" }

# --- 8. Portable zip (one top-level folder BLEWorker-<version>/ holding the files) ---
# Entries are written with System.IO.Compression so that their names use "/" as the
# separator (Compress-Archive in Windows PowerShell 5.1 can write "\", which breaks
# extraction on other systems).
Write-Host '== zip'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = Join-Path $root "dist\BLEWorker-$version-windows-x64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
$zipFolder = "BLEWorker-$version"
$archive = [System.IO.Compression.ZipFile]::Open($zip, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($rel in $shipped) {
        $entryName = "$zipFolder/" + (Split-Path -Leaf $rel)
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $archive, (Join-Path $root $rel), $entryName,
            [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $archive.Dispose()
}
if (-not (Test-Path $zip)) { throw "Zip was not created: $zip" }

# --- Summary ---
Write-Host ''
Write-Host '== Done'
foreach ($f in @($setup, $zip)) {
    $item = Get-Item $f
    $hash = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    Write-Host ('{0}' -f $item.FullName)
    Write-Host ('  size:   {0:N0} bytes ({1:N1} MB)' -f $item.Length, ($item.Length / 1MB))
    Write-Host ('  sha256: {0}' -f $hash)
}
} finally {
    [Environment]::SetEnvironmentVariable($rustflagsVar, $savedRustflags, 'Process')
}
