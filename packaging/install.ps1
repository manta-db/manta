# Installs Manta on Windows from the latest GitHub release:
#
#   powershell -c "irm https://github.com/manta-db/manta/releases/latest/download/install.ps1 | iex"
#
# Runs the release's setup.exe silently for the current user, into
# %LOCALAPPDATA%\Programs\Manta, and adds that folder to your user PATH for
# `manta-app` and the `manta` CLI. Manta appears in the Start menu and in
# Settings > Apps > Installed apps. No admin needed. Running it again updates
# Manta. $env:MANTA_VERSION = "0.1.0" installs that version instead of the latest.

# Its own scope: under `irm | iex` it would otherwise set the caller's variables.
& {
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

# throw, not exit: under `irm | iex`, exit would close the person's window.
function Fail($why) { throw "manta: $why" }

$releases = if ($env:MANTA_RELEASES_URL) { $env:MANTA_RELEASES_URL.TrimEnd("/") } else { "https://github.com/manta-db/manta/releases" }
$dir = Join-Path $env:LOCALAPPDATA "Programs\Manta"
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
if ($arch -ne "AMD64") { Fail "no build for $arch Windows yet (x64 only)" }
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue)) { Fail "needs curl.exe (Windows 10 1803 or newer)" }

# The latest release is where /releases/latest redirects: .../releases/tag/v<version>.
$version = $env:MANTA_VERSION
if (-not $version) {
    $latest = curl.exe -fsSLI -o NUL -w "%{url_effective}" "$releases/latest"
    if ($LASTEXITCODE) { Fail "cannot reach $releases" }
    if ($latest -notmatch "/tag/v([^/]+)$") { Fail "no release yet at $releases" }
    $version = $Matches[1]
}
$version = $version.TrimStart("v")
$asset = "manta-$version-windows-x86_64-setup.exe"

$tmp = Join-Path ([IO.Path]::GetTempPath()) "manta-install-$PID"
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    Write-Host "Installing Manta $version for windows-x86_64..."
    curl.exe -fsSL "$releases/download/v$version/SHA256SUMS.txt" -o "$tmp\SHA256SUMS.txt"
    if ($LASTEXITCODE) { Fail "no release v$version at $releases" }
    $want = Get-Content "$tmp\SHA256SUMS.txt" | ForEach-Object {
        $hash, $name = $_ -split "\s+\*?", 2
        if ($name -eq $asset) { $hash }
    } | Select-Object -First 1
    if (-not $want) { Fail "release v$version has no $asset" }

    curl.exe -fSL --progress-bar "$releases/download/v$version/$asset" -o "$tmp\$asset"
    if ($LASTEXITCODE) { Fail "download failed" }
    # .NET, not Get-FileHash: that one fails when PowerShell 7 starts 5.1.
    $stream = [IO.File]::OpenRead("$tmp\$asset")
    try { $got = -join ([Security.Cryptography.SHA256]::Create().ComputeHash($stream) | ForEach-Object { $_.ToString("x2") }) } finally { $stream.Close() }
    if ($got -ne $want) { Fail "the download is damaged (checksum mismatch); try again" }

    $setup = Start-Process -FilePath "$tmp\$asset" -Wait -PassThru -ArgumentList @(
        "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CURRENTUSER", "/DIR=`"$dir`""
    )
    if ($setup.ExitCode) { Fail "setup failed (exit $($setup.ExitCode)); is Manta open? Quit it and try again" }
    if (-not (Test-Path (Join-Path $dir "manta.exe"))) { Fail "setup finished but $dir has no manta.exe" }

    # The raw user PATH, so %VARIABLES% in it stay unexpanded and keep their type.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    $raw = [string]$key.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $listed = $raw -split ";" | Where-Object { $_.Trim().TrimEnd("\") -ieq $dir.TrimEnd("\") }
    if (-not $listed) {
        $kind = if ($key.GetValueNames() -contains "Path") { $key.GetValueKind("Path") } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        $key.SetValue("Path", $(if ($raw) { "$($raw.TrimEnd(';'));$dir" } else { $dir }), $kind)
        # Setting any user variable tells running programs the environment changed.
        [Environment]::SetEnvironmentVariable("MANTA_INSTALLING", "1", "User")
        [Environment]::SetEnvironmentVariable("MANTA_INSTALLING", $null, "User")
    }
    $key.Close()
    if (($env:Path -split ";") -notcontains $dir) { $env:Path += ";$dir" }

    Write-Host "Manta $version is installed. Open it from the Start menu, or run: manta-app"
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
}
