# Builds dist\lynx-stream.exe, a streamer that needs nothing else installed.
# Run once on the build PC (needs Rust and a static "full" ffmpeg in PATH).
param([string]$Ffmpeg = (Get-Command ffmpeg -ErrorAction Stop).Source)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

# A "shared" or shim ffmpeg.exe would not work alone.
if (-not ((& $Ffmpeg -hide_banner -version) -match '--enable-static')) { throw "$Ffmpeg is not a static build" }
if (-not ((& $Ffmpeg -hide_banner -filters) -match 'gfxcapture')) { throw "$Ffmpeg has no gfxcapture filter" }

New-Item -ItemType Directory -Force vendor, dist | Out-Null
# xz compresses far better than gzip. Git for Windows ships it.
$xz = (Get-Command xz -ErrorAction SilentlyContinue).Source
if (-not $xz) { $xz = "$env:ProgramFiles\Git\mingw64\bin\xz.exe" }
if (-not (Test-Path $xz)) { throw "xz not found: install Git for Windows" }
# Compressing takes minutes: only when ffmpeg changed.
$source = Get-Item $Ffmpeg
$stamp = "$($source.FullName)|$($source.Length)|$($source.LastWriteTimeUtc.Ticks)"
$packed = 'vendor\ffmpeg.exe.xz'
if (-not (Test-Path $packed) -or -not (Test-Path "$packed.from") -or (Get-Content "$packed.from") -ne $stamp) {
    Write-Host "compressing $Ffmpeg (a few minutes)"
    Remove-Item "$packed.from" -ErrorAction SilentlyContinue
    Copy-Item $Ffmpeg vendor\ffmpeg.exe -Force
    & $xz --force --x86 --lzma2=preset=9 vendor\ffmpeg.exe
    if ($LASTEXITCODE -ne 0) { throw "xz failed" }
    Set-Content "$packed.from" $stamp
}

# One token for the server and every streamer. Created once: keep lynx.env, it is secret.
if (-not (Test-Path lynx.env)) {
    $bytes = New-Object byte[] 24
    [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
    $hex = -join ($bytes | ForEach-Object { $_.ToString('x2') })
    [IO.File]::WriteAllText("$PSScriptRoot\lynx.env", "LYNX_TOKEN=$hex`n")
    Write-Host "new token in lynx.env: the server must use it too"
}
$token = @(Get-Content lynx.env) -match '^LYNX_TOKEN=[0-9A-Za-z_-]+$' -replace '^LYNX_TOKEN=', ''
if (@($token).Count -ne 1) { throw "lynx.env must contain one line LYNX_TOKEN=<letters and digits>" }

$env:LYNX_BUILD_TOKEN = $token
try { cargo build --profile dist --bin lynx-stream --features bundle-ffmpeg }
finally { $env:LYNX_BUILD_TOKEN = $null }
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item target\dist\lynx-stream.exe dist\lynx-stream.exe -Force
Write-Host "ready: $PSScriptRoot\dist\lynx-stream.exe"
