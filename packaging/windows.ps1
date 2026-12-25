# Build the Windows downloads in target\dist: a .zip and a setup program.
# ffmpeg must be built first: sh packaging/ffmpeg.sh in an MSYS2 MinGW shell.
# Needs ImageMagick, the Windows SDK and Inno Setup, all on GitHub's runners.
# WASABI_BIN packages a program that is already built (to try the packaging).
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

function Run([string]$program) {
    & $program @args
    if ($LASTEXITCODE -ne 0) { throw "$program failed ($LASTEXITCODE)" }
}

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "wasabi-$version-x86_64-windows"
$dist = 'target\dist'
if (-not (Test-Path target\ffmpeg\ffmpeg.exe)) { throw 'Build ffmpeg first: sh packaging/ffmpeg.sh' }

$work = Join-Path ([IO.Path]::GetTempPath()) "wasabi-package-$PID"
$stage = Join-Path $work $name
New-Item -ItemType Directory -Force $stage, "$stage\licenses", $dist | Out-Null
try {
    $icon = Join-Path $work 'wasabi.ico'
    Run magick -background none -density 384 assets\icon.svg -define 'icon:auto-resize=256,64,48,32,16' $icon

    if ($env:WASABI_BIN) {
        $bin = $env:WASABI_BIN
    } else {
        # The icon and version details go into the .exe as a resource that the
        # linker takes like any other input.
        $parts = ($version -split '[-+]')[0] -split '\.'
        $numbers = (@($parts) + '0', '0', '0', '0')[0..3] -join ','
        $resource = Join-Path $work 'wasabi.res'
        (Get-Content -Raw packaging\wasabi.rc) `
            -replace '@ICON@', ($icon -replace '\\', '/') `
            -replace '@NUMBERS@', $numbers `
            -replace '@VERSION@', $version |
            Set-Content -Encoding ASCII (Join-Path $work 'wasabi.rc')
        $rc = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\rc.exe" |
            Sort-Object FullName | Select-Object -Last 1
        if (-not $rc) { throw 'rc.exe from the Windows SDK was not found' }
        Run $rc.FullName /nologo /fo $resource (Join-Path $work 'wasabi.rc')
        # The C runtime goes into the .exe: a fresh Windows has no
        # VCRUNTIME140.dll, and wasabi wouldn't start. RUSTFLAGS and not the
        # argument below, so that the C code in the dependencies agrees.
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        # Not through Run: a PowerShell function would take the `--` for itself.
        cargo rustc --release --locked --bin wasabi -- -C "link-arg=$resource"
        if ($LASTEXITCODE -ne 0) { throw "cargo failed ($LASTEXITCODE)" }
        $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
        $bin = "$target\release\wasabi.exe"
        $bytes = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Resolve-Path $bin)))
        if ($bytes -match 'VCRUNTIME140') { throw 'wasabi.exe still needs VCRUNTIME140.dll' }
    }

    Copy-Item $bin "$stage\wasabi.exe"
    Copy-Item target\ffmpeg\ffmpeg.exe, target\ffmpeg\ffprobe.exe, README.md, LICENSE-MIT, LICENSE-APACHE $stage
    Copy-Item assets\Inter-LICENSE.txt, assets\Lucide-LICENSE.txt, target\ffmpeg\FFmpeg-LICENSE.txt "$stage\licenses"

    Compress-Archive -Force -Path $stage -DestinationPath "$dist\$name.zip"
    $iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    if (-not (Test-Path $iscc)) { throw 'Inno Setup 6 was not found' }
    Run $iscc /Qp "/DVersion=$version" "/DStage=$stage" "/DIcon=$icon" `
        "/O$((Resolve-Path $dist).Path)" "/F$name-setup" packaging\wasabi.iss
    # FFmpeg's licence asks that its source is offered with it.
    Copy-Item target\ffmpeg\ffmpeg-*.tar.xz $dist
} finally {
    Remove-Item -Recurse -Force $work
}
Get-ChildItem $dist
