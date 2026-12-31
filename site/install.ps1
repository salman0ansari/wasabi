# Install wasabi on Windows, for you alone. Needs no administrator rights.
#
#   irm https://wasabi.hisalman.in/install.ps1 | iex
#
# With options:
#   & ([scriptblock]::Create((irm https://wasabi.hisalman.in/install.ps1))) -Uninstall
#     -Version X   install version X
#     -Pre         take the newest version, even an early one
#     -Uninstall   remove wasabi; your chats are kept
#
# Everything is in functions and the last line starts them. It changes no
# policy of Windows, and never closes your window: a failure is an error.
param([string]$Version, [switch]$Pre, [switch]$Uninstall, [switch]$Help, [int]$WaitForPid)

function Install-Wasabi {
    param([string]$Version, [switch]$Pre, [switch]$Uninstall, [switch]$Help, [int]$WaitForPid)
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell's per-block progress slows down Invoke-WebRequest.
    $ProgressPreference = 'SilentlyContinue'

    if ($Help) {
        Write-Host 'Install or update wasabi:  irm https://wasabi.hisalman.in/install.ps1 | iex'
        Write-Host 'Options: -Version X, -Pre, -Uninstall, -Help'
        return
    }
    # The WASABI_ variables exist for tests.
    $repo = 'salman0ansari/wasabi'
    $api = Get-Setting $env:WASABI_API "https://api.github.com/repos/$repo/releases"
    $downloads = Get-Setting $env:WASABI_DOWNLOADS "https://github.com/$repo/releases/download"
    $folder = Get-Setting $env:WASABI_PREFIX "$env:LOCALAPPDATA\Programs\wasabi"
    $menu = Get-Setting $env:WASABI_MENU "$env:APPDATA\Microsoft\Windows\Start Menu\Programs"
    $chats = Get-Setting $env:WASABI_DATA "$env:LOCALAPPDATA\wasabi"

    if ($Uninstall) {
        Remove-Wasabi $folder $menu
        Write-Host "Your chats are kept, in $chats"
        return
    }
    if ([Environment]::OSVersion.Version.Major -lt 10) { throw 'wasabi needs Windows 10 or newer.' }
    # On an ARM PC the x86_64 build runs too, more slowly.
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'wasabi needs 64-bit Windows.' }
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $work = Join-Path ([IO.Path]::GetTempPath()) ('wasabi-' + [Guid]::NewGuid())
    New-Item -ItemType Directory $work | Out-Null
    try {
        Write-Host '[1/5] Checking release information for Windows (x86_64)...'
        $Version = $Version -replace '^v', ''
        if (-not $Version) { $Version = Find-Version $api $downloads $work -Pre:$Pre }
        if ($Version -notmatch '^[0-9A-Za-z._+-]+$') { throw "That isn't a version number: $Version" }

        $name = "wasabi-$Version-x86_64-windows"
        $sums = Join-Path $work 'SHA256SUMS'
        if (-not (Get-File "$downloads/v$Version/SHA256SUMS" $sums)) {
            throw "Version $Version has no SHA256SUMS, so it can't be checked. Nothing was installed."
        }
        $want = $null
        foreach ($line in Get-Content $sums) {
            $hash, $file = $line -split '\s+', 2
            if ($file.TrimStart('*') -eq "$name.zip") { $want = $hash; break }
        }
        if (-not $want) { throw "Version $Version has no Windows download. Nothing was installed." }
        $zip = Join-Path $work "$name.zip"
        Write-Host "[2/5] Downloading wasabi $Version for Windows (x86_64)..."
        if (-not (Get-File "$downloads/v$Version/$name.zip" $zip -ShowProgress)) {
            throw "$name.zip is missing from version $Version. Nothing was installed."
        }
        Write-Host '[3/5] Verifying SHA-256 checksum...'
        if ((Get-FileHash -Algorithm SHA256 $zip).Hash -ne $want) {
            throw "$name.zip doesn't match its checksum. Nothing was installed."
        }
        Write-Host '[4/5] Unpacking wasabi...'
        $unpacked = Join-Path $work 'unpacked'
        Expand-Archive $zip $unpacked
        $new = Join-Path $unpacked $name
        if (-not (Test-Path "$new\wasabi.exe")) {
            throw "The download doesn't hold what was expected. Nothing was installed."
        }
        # A running Windows executable cannot be replaced. Only the embedded
        # updater supplies a PID. Wait after verification, just before copying.
        if ($WaitForPid -gt 0) {
            $parent = Get-Process -Id $WaitForPid -ErrorAction SilentlyContinue
            if ($parent) { $parent.WaitForExit() }
        }
        Write-Host "[5/5] Installing wasabi $Version..."
        Copy-App $new $folder
        New-Shortcut "$menu\wasabi.lnk" "$folder\wasabi.exe"
        Write-Host "wasabi $Version is installed. Start it from the Start menu."
    } finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
}

function Get-Setting([string]$chosen, [string]$usual) {
    if ($chosen) { $chosen } else { $usual }
}

# Download $url to $path. False if there is no such file, so that a missing one
# and a broken connection aren't taken for each other.
function Get-File([string]$url, [string]$path, [switch]$ShowProgress) {
    $local = $url -match '^http://(localhost|127\.0\.0\.1)(:\d+)?(/|$)'
    if (-not $local -and $url -notmatch '^https://') { throw "Only https addresses are allowed, not $url" }
    # Use the system curl meter when available. Older Windows builds lack curl.
    $curl = "$env:SystemRoot\System32\curl.exe"
    if ($ShowProgress -and -not [Console]::IsErrorRedirected -and (Test-Path $curl)) {
        $protocol = if ($local) { '=http' } else { '=https' }
        $status = & $curl -q --progress-bar -L --proto $protocol --proto-redir $protocol -w '%{http_code}' -o $path $url
        if ($LASTEXITCODE -ne 0) { throw "Couldn't download $url." }
        if ($status -eq '200') { return $true }
        $reason = "HTTP $status"
    } else {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $path
            return $true
        } catch {
            $status = 0
            if ($_.Exception.Response) { $status = [int]$_.Exception.Response.StatusCode }
            $reason = $_.Exception.Message
        }
    }
    if ($status -eq 404) { return $false }
    if ($status -eq 403 -or $status -eq 429) {
        throw 'GitHub is turning requests away for now. Try again later, or use -Version.'
    }
    throw "Couldn't download $url. $reason"
}

# The newest release with checksums: a full one, or an early one if there is no
# full one or -Pre was given.
function Find-Version([string]$api, [string]$downloads, [string]$work, [switch]$Pre) {
    $answer = Join-Path $work 'releases.json'
    if (-not $Pre -and (Get-File "$api/latest" $answer)) {
        $tag = (Get-Content -Raw $answer | ConvertFrom-Json).tag_name
        if ($tag) { return $tag -replace '^v', '' }
    }
    if (Get-File "$($api)?per_page=30" $answer) {
        # Windows PowerShell gives a JSON list as one object; the loop opens it.
        $list = Get-Content -Raw $answer | ConvertFrom-Json
        foreach ($release in $list) {
            $tag = $release.tag_name
            if ($tag -match '^[0-9A-Za-z._+-]+$' -and (Get-File "$downloads/$tag/SHA256SUMS" "$work\SHA256SUMS")) {
                return $tag -replace '^v', ''
            }
        }
    }
    throw 'No release of wasabi is out yet.'
}

function Test-Running([string]$folder) {
    $running = Get-Process wasabi -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq "$folder\wasabi.exe" }
    if ($running) { throw 'wasabi is running. Quit it (also from the tray) and try again.' }
}

# The files of an install, and nothing that someone else put in the folder.
function Get-OurFiles {
    'wasabi.exe', 'ffmpeg.exe', 'ffprobe.exe', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE',
    'licenses\Inter-LICENSE.txt', 'licenses\Lucide-LICENSE.txt', 'licenses\FFmpeg-LICENSE.txt'
}

function Copy-App([string]$new, [string]$folder) {
    Test-Running $folder
    New-Item -ItemType Directory -Force "$folder\licenses" | Out-Null
    foreach ($file in Get-OurFiles) {
        if (Test-Path "$new\$file") { Copy-Item -Force "$new\$file" "$folder\$file" }
    }
}

function New-Shortcut([string]$path, [string]$target) {
    New-Item -ItemType Directory -Force (Split-Path $path) | Out-Null
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = Split-Path $target
    $shortcut.Save()
}

function Remove-Wasabi([string]$folder, [string]$menu) {
    # Installed with the setup program: its own uninstaller knows the rest.
    if (Test-Path "$folder\unins000.exe") {
        Start-Process -Wait "$folder\unins000.exe"
        return
    }
    if (-not (Test-Path "$folder\wasabi.exe")) {
        Write-Host "wasabi isn't installed in $folder."
        return
    }
    Test-Running $folder
    foreach ($file in Get-OurFiles) {
        if (Test-Path "$folder\$file") { Remove-Item -Force "$folder\$file" }
    }
    foreach ($dir in "$folder\licenses", $folder) {
        if ((Test-Path $dir) -and -not (Get-ChildItem -Force $dir)) { Remove-Item $dir }
    }
    Remove-Item -Force "$menu\wasabi.lnk" -ErrorAction SilentlyContinue
    # Where wasabi notes itself so Windows shows its notifications.
    Remove-Item -Recurse -Force 'HKCU:\Software\Classes\AppUserModelId\wasabi' -ErrorAction SilentlyContinue
    Write-Host "wasabi is removed from $folder."
}

# Braces, so that half of this line is an error and not a command.
& { Install-Wasabi -Version $Version -WaitForPid $WaitForPid -Pre:$Pre -Uninstall:$Uninstall -Help:$Help }
