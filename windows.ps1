[CmdletBinding()]
param([switch]$Check, [switch]$Update, [switch]$NewToken)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-Location -LiteralPath $PSScriptRoot
$tools = Join-Path $PSScriptRoot 'tools'
$exe = Join-Path $PSScriptRoot 'target\release\porygon-z.exe'

function Get-VerifiedReleaseAsset {
    param([string]$Repository, [string]$Name, [string]$Destination)
    $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/$Repository/releases/latest" -Headers @{ 'User-Agent'='Porygon-Z-Setup' }
    $asset = $release.assets | Where-Object { $_.name -ceq $Name } | Select-Object -First 1
    if (!$asset -or $asset.digest -notmatch '^sha256:[0-9a-fA-F]{64}$' -or
        !$asset.browser_download_url.StartsWith("https://github.com/$Repository/releases/download/")) {
        throw "Missing verified download for $Repository / $Name."
    }
    Write-Host "Downloading $Name from $Repository $($release.tag_name)"
    Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $Destination
    $actual = (Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash
    if ("sha256:$actual" -ne $asset.digest) { throw "Checksum mismatch for $Name." }
}

function Install-PlaybackTools {
    New-Item -ItemType Directory -Path $tools -Force | Out-Null
    $yt = Join-Path $tools 'yt-dlp.exe'
    $deno = Join-Path $tools 'deno.exe'
    if ($Update -or !(Test-Path -LiteralPath $yt)) {
        $part = Join-Path $tools 'yt-dlp.download'
        Get-VerifiedReleaseAsset 'yt-dlp/yt-dlp' 'yt-dlp.exe' $part
        Move-Item -LiteralPath $part -Destination $yt -Force
    }
    if ($Update -or !(Test-Path -LiteralPath $deno)) {
        $zip = Join-Path $tools 'deno.zip'
        Get-VerifiedReleaseAsset 'denoland/deno' 'deno-x86_64-pc-windows-msvc.zip' $zip
        Expand-Archive -LiteralPath $zip -DestinationPath $tools -Force
        if (!(Test-Path -LiteralPath $deno)) { throw 'Deno was missing from the archive.' }
        Remove-Item -LiteralPath $zip
    }
}

# Keep the token out of the build, installers and their children.
$providedToken = $env:DISCORD_TOKEN
$providedFile = $env:DISCORD_TOKEN_FILE
$env:DISCORD_TOKEN = $null
$env:DISCORD_TOKEN_FILE = $null
$needsBuild = !(Test-Path -LiteralPath $exe)
if (!$needsBuild) {
    $built = (Get-Item -LiteralPath $exe).LastWriteTimeUtc
    $inputs = Get-ChildItem -Path 'src\*.rs','Cargo.toml','Cargo.lock' -File
    $needsBuild = [bool]($inputs | Where-Object { $_.LastWriteTimeUtc -gt $built })
}
if ($needsBuild) {
    if (!(Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        throw 'Install Rust stable for Windows MSVC using rustup, then reopen this launcher.'
    }
    if (!(Get-Command cmake.exe -ErrorAction SilentlyContinue)) {
        $finder = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path -LiteralPath $finder) {
            $vs = & $finder -latest -products '*' -property installationPath
            if ($vs) { $env:PATH = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin;$env:PATH" }
        }
    }
    if (!(Get-Command cmake.exe -ErrorAction SilentlyContinue)) {
        throw 'Install the Visual Studio C++ build tools with CMake support.'
    }
    & cargo.exe test --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'Rust tests failed. See the first Cargo error above.' }
    & cargo.exe build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'Rust build failed. See the first Cargo error above.' }
}
$env:PATH = "$tools;$env:PATH"
try {
    Install-PlaybackTools
} catch {
    if ($Check -or $Update) { throw }
    Write-Warning 'Playback tools could not be updated. Try Check.cmd for details. Local voice and image search can still run.'
}
if ($Check -or $Update) {
    & $exe --check
    exit $LASTEXITCODE
}

$folder = Join-Path $env:LOCALAPPDATA 'Porygon-Z'
if (!$env:PORYGON_DATA_DIR) { $env:PORYGON_DATA_DIR = $folder }
$file = Join-Path $folder 'bot.dpapi'
$saveNew = $false
if ($providedFile -and !$NewToken) {
    $env:DISCORD_TOKEN_FILE = $providedFile
} elseif ($providedToken -and !$NewToken) {
    $env:DISCORD_TOKEN = $providedToken
} else {
    if ($NewToken -or !(Test-Path -LiteralPath $file)) {
        Write-Host 'Open Porygon-Z in the Discord Developer Portal. Enable Message Content Intent on the Bot page.'
        $secret = Read-Host 'Paste the Porygon-Z bot token here (hidden input)' -AsSecureString
        if ($secret.Length -eq 0) { throw 'No token supplied.' }
        $saveNew = $true
    } else {
        $secret = Get-Content -LiteralPath $file | ConvertTo-SecureString
    }
    $env:DISCORD_TOKEN = [System.Net.NetworkCredential]::new('', $secret).Password
}
try {
    if ($saveNew) {
        Write-Host 'Checking the application with Discord before saving the credential...'
        & $exe --verify-app
        if ($LASTEXITCODE -ne 0) {
            Write-Host 'Nothing was saved. Your previous settings are unchanged.'
            exit 1
        }
        New-Item -ItemType Directory -Path $folder -Force | Out-Null
        $secret | ConvertFrom-SecureString | Set-Content -LiteralPath $file -Encoding ASCII
    }
    & $exe
    $result = $LASTEXITCODE
} finally {
    $env:DISCORD_TOKEN = $null
    $env:DISCORD_TOKEN_FILE = $null
}
exit $result
