# Install what was just built in target\dist, with site\install.ps1 and with the
# setup program, into temporary folders.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "wasabi-$version-x86_64-windows"

function Test-Programs([string]$folder) {
    foreach ($program in 'ffmpeg.exe', 'ffprobe.exe') {
        # All of it is read first: stopping the program early fails it.
        $said = & "$folder\$program" -version
        if ($LASTEXITCODE -ne 0) { throw "$program doesn't run" }
        Write-Host @($said)[0]
    }
    if (-not (Test-Path "$folder\wasabi.exe")) { throw 'wasabi.exe is missing' }
}

$work = Join-Path ([IO.Path]::GetTempPath()) ('wasabi try ' + [Guid]::NewGuid())
$release = "$work\site\download\v$version"
New-Item -ItemType Directory $release | Out-Null
Copy-Item "target\dist\$name.zip" $release
$hash = (Get-FileHash -Algorithm SHA256 "$release\$name.zip").Hash.ToLower()
Set-Content -Encoding ASCII "$release\SHA256SUMS" "$hash  $name.zip"
$port = 8137
$server = Start-Process python -PassThru -NoNewWindow -ArgumentList `
    '-I', '-m', 'http.server', $port, '--bind', '127.0.0.1', '--directory', "`"$work\site`""
try {
    Start-Sleep 2
    $env:WASABI_DOWNLOADS = "http://127.0.0.1:$port/download"
    $env:WASABI_PREFIX = "$work\the programs\wasabi"
    $env:WASABI_MENU = "$work\the menu"
    & ([scriptblock]::Create((Get-Content -Raw site\install.ps1))) -Version $version
    Test-Programs $env:WASABI_PREFIX
    & ([scriptblock]::Create((Get-Content -Raw site\install.ps1))) -Uninstall

    # The setup program, into its usual place: this is a runner nobody uses.
    if (-not $env:CI) { return }
    $folder = "$env:LOCALAPPDATA\Programs\wasabi"
    Start-Process -Wait "target\dist\$name-setup.exe" '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    Test-Programs $folder
    $details = (Get-Item "$folder\wasabi.exe").VersionInfo
    Write-Host "wasabi.exe says: $($details.ProductName) $($details.ProductVersion)"
    Start-Process -Wait "$folder\unins000.exe" '/VERYSILENT', '/SUPPRESSMSGBOXES'
    Start-Sleep 5
    if (Test-Path "$folder\wasabi.exe") { throw 'The uninstaller left wasabi.exe' }
    Write-Host 'The setup program installs and uninstalls.'
} finally {
    Stop-Process -Id $server.Id -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 200
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
