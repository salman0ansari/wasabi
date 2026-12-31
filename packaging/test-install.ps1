# Try site\install.ps1 against made-up releases served on this computer, as
# `irm | iex` would run it. Only a temporary folder is written to.
#   powershell -File packaging\test-install.ps1
param([string]$Shell = (Get-Process -Id $PID).Path)
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$root = (Get-Location).Path

$work = Join-Path ([IO.Path]::GetTempPath()) ('wasabi test ' + [Guid]::NewGuid())
$site = Join-Path $work 'site'
New-Item -ItemType Directory "$site\api", "$site\download", "$work\tmp" | Out-Null
Copy-Item site\install.ps1 "$site\install.ps1"

# A release of version $version whose program is a file that says it.
function New-Release([string]$version) {
    $name = "wasabi-$version-x86_64-windows"
    $dir = "$site\download\v$version"
    $stage = "$work\stage\$version\$name"
    Remove-Item -Recurse -Force $dir, $stage -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $dir, "$stage\licenses" | Out-Null
    [IO.File]::WriteAllText("$stage\wasabi.exe", $version)
    foreach ($file in 'ffmpeg.exe', 'ffprobe.exe', 'licenses\FFmpeg-LICENSE.txt') {
        Set-Content "$stage\$file" $file
    }
    Compress-Archive -Path $stage -DestinationPath "$dir\$name.zip"
    $hash = (Get-FileHash -Algorithm SHA256 "$dir\$name.zip").Hash.ToLower()
    Set-Content -Encoding ASCII "$dir\SHA256SUMS" "$hash  $name.zip"
}

# What GitHub would answer: the full release (or none), then all of them.
function Publish([string]$full, [string[]]$all) {
    Remove-Item "$site\api\latest", "$site\api\index.html" -ErrorAction SilentlyContinue
    if ($full) { Set-Content -Encoding ASCII "$site\api\latest" "{`"tag_name`": `"v$full`"}" }
    $list = ($all | ForEach-Object { "{`"tag_name`":`"v$_`"}," }) -join ''
    Set-Content -Encoding ASCII "$site\api\index.html" "[$list{}]"
}

Set-Content -Encoding ASCII "$work\serve.py" @'
import functools, http.server, sys
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args): pass
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=sys.argv[1]))
with open(sys.argv[2], "w") as port:
    port.write(str(httpd.server_port))
httpd.serve_forever()
'@
$server = Start-Process python -PassThru -NoNewWindow -ArgumentList '-I', "`"$work\serve.py`"", "`"$site`"", "`"$work\port`""

$script:failures = 0
function Expect([string]$what, [bool]$succeeds, [string]$installed, [string]$words) {
    $now = ''
    if (Test-Path "$env:WASABI_PREFIX\wasabi.exe") { $now = Get-Content -Raw "$env:WASABI_PREFIX\wasabi.exe" }
    $good = (($script:status -eq 0) -eq $succeeds) -and ($now -eq $installed) -and
        (-not $words -or $script:output.Contains($words)) -and
        -not (Get-ChildItem "$work\tmp" -Filter 'wasabi-*')
    if ($good) {
        Write-Host "ok: $what"
    } else {
        Write-Host "FAIL: $what (status $script:status, installed '$now')`n$script:output"
        $script:failures++
    }
}

# Run a command in a fresh PowerShell, keeping what it says.
function Invoke-Fresh([string]$command) {
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $script:output = (& $Shell -NoProfile -NonInteractive -OutputFormat Text -EncodedCommand $encoded 2>&1 |
        Out-String) -replace '\s+', ' '
    $script:status = $LASTEXITCODE
    $ErrorActionPreference = $previous
}

function Install([string]$options) {
    if ($options) {
        Invoke-Fresh "& ([scriptblock]::Create((irm $url/install.ps1))) $options"
    } else {
        Invoke-Fresh "irm $url/install.ps1 | iex"
    }
}

function Remove-Installed {
    Remove-Item -Recurse -Force $env:WASABI_PREFIX -ErrorAction SilentlyContinue
}

$saved = @{}
foreach ($name in 'WASABI_API', 'WASABI_DOWNLOADS', 'WASABI_PREFIX', 'WASABI_MENU', 'WASABI_DATA', 'TEMP', 'TMP') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name)
}
try {
    for ($i = 0; -not (Test-Path "$work\port") -or -not (Get-Content "$work\port"); $i++) {
        if ($i -gt 100) { throw "the test server didn't start" }
        Start-Sleep -Milliseconds 100
    }
    $url = "http://127.0.0.1:$(Get-Content "$work\port")"
    $env:WASABI_API = "$url/api"
    $env:WASABI_DOWNLOADS = "$url/download"
    $env:WASABI_PREFIX = "$work\the programs\wasabi"
    $env:WASABI_MENU = "$work\the menu"
    $env:WASABI_DATA = "$work\the chats"
    $env:TEMP = $env:TMP = "$work\tmp"
    New-Item -ItemType Directory $env:WASABI_DATA | Out-Null
    Set-Content "$env:WASABI_DATA\keep" chat

    New-Release 1.0.0
    Publish 1.0.0 1.0.0
    Install
    Expect 'fresh install' $true 1.0.0 'is installed'
    $steps = [regex]::Matches($script:output, '\[([1-5])/5\]') | ForEach-Object { $_.Groups[1].Value }
    if (($steps -join '') -ne '12345') { Write-Host 'FAIL: install steps out of order'; $script:failures++ }
    if (-not (Test-Path "$env:WASABI_MENU\wasabi.lnk")) { Write-Host 'FAIL: no Start menu entry'; $script:failures++ }

    New-Release 1.1.0
    Publish 1.1.0 1.1.0, 1.0.0
    Install
    Expect 'update by running again' $true 1.1.0
    Install '-Version 1.0.0'
    Expect 'a chosen version' $true 1.0.0

    New-Release 2.0.0-rc.1
    Publish 1.1.0 2.0.0-rc.1, 1.1.0
    Install
    Expect "an early version isn't taken by itself" $true 1.1.0
    Install '-Pre'
    Expect 'an early version when asked' $true 2.0.0-rc.1
    Remove-Installed
    Publish '' 2.0.0-rc.1
    Install
    Expect 'an early version when there is no other' $true 2.0.0-rc.1

    Remove-Installed
    Publish '' 0.2.0-alpha.3
    Install
    Expect 'releases without downloads count as none' $false '' 'No release of wasabi is out yet'
    Publish '' @()
    Install
    Expect 'no release at all' $false '' 'No release of wasabi is out yet'

    Publish 1.1.0 1.1.0
    Install '-Version 9.9.9'
    Expect "a version that isn't there" $false '' "can't be checked"
    $zip = "$site\download\v1.1.0\wasabi-1.1.0-x86_64-windows.zip"
    Add-Content $zip tampered
    Install
    Expect 'a changed download is refused' $false '' "doesn't match its checksum"
    if ($script:output.Contains('[4/5]')) { Write-Host 'FAIL: unpacking reported after checksum failure'; $script:failures++ }
    Remove-Item $zip
    Install
    Expect 'a missing download is refused' $false '' 'is missing'
    Set-Content "$site\download\v1.1.0\SHA256SUMS" '0000  something-else.zip'
    Install
    Expect 'a download without a checksum is refused' $false '' 'no Windows download'
    New-Release 1.1.0

    # Cut off anywhere, the script must do nothing: every few bytes near the
    # end, where the call is, and places all through the rest.
    $script_text = Get-Content -Raw "$root\site\install.ps1"
    $cuts = @(1..8 | ForEach-Object { [int]($script_text.Length * $_ / 9) }) +
        @(($script_text.TrimEnd().Length - 1)..($script_text.TrimEnd().Length - 90) | Where-Object { $_ % 6 -eq 0 }) +
        @($script_text.IndexOf('& { Install-Wasabi') + '& { Install-Wasabi'.Length)
    foreach ($cut in $cuts) {
        Set-Content -Encoding ASCII "$site\cut.ps1" $script_text.Substring(0, $cut)
        Invoke-Fresh "irm $url/cut.ps1 | iex"
        if ((Test-Path $env:WASABI_PREFIX) -or $script:output.Contains('Downloading')) {
            Write-Host "FAIL: cut off at $cut it did something: $script:output"
            $script:failures++
        }
    }
    Write-Host "ok: cut off at $($cuts.Count) places"

    $env:WASABI_API = 'http://example.com/api'
    Install
    Expect 'plain http is refused' $false '' 'Only https'
    $env:WASABI_API = "$url/api"

    Install
    Set-Content "$env:WASABI_PREFIX\mine.txt" 'put here by someone else'
    Install '-Uninstall'
    Expect 'uninstall' $true '' 'Your chats are kept'
    if (-not (Test-Path "$env:WASABI_PREFIX\mine.txt") -or (Test-Path "$env:WASABI_PREFIX\ffmpeg.exe") -or
        (Test-Path "$env:WASABI_MENU\wasabi.lnk") -or -not (Test-Path "$env:WASABI_DATA\keep")) {
        Write-Host 'FAIL: uninstall removed too much or too little'
        $script:failures++
    }
    Install '-Uninstall'
    Expect 'uninstall twice' $true '' "isn't installed"
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    Stop-Process -Id $server.Id -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 200
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
if ($script:failures) { throw "$script:failures failed" }
Write-Host "All passed with $Shell."
