# Builds dist\lynx-studio.exe (Lynx Studio), a streamer that needs nothing else installed.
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

cargo build --profile dist --bin lynx-stream --features bundle-ffmpeg
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item target\dist\lynx-stream.exe dist\lynx-studio.exe -Force
Write-Host "ready: $PSScriptRoot\dist\lynx-studio.exe"
