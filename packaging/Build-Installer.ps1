[CmdletBinding()]
param (
    [Parameter(Mandatory)] [string] $ObsRuntime,
    [Parameter(Mandatory)] [string] $NoticesDirectory,
    [string] $FfmpegDirectory,
    [string] $WhisperDirectory,
    [string] $Iscc
)

$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$target = Join-Path $project 'target'
$manifest = Get-Content -Raw -LiteralPath (Join-Path $project 'Cargo.toml')
$version = [regex]::Match($manifest, '(?m)^version\s*=\s*"([0-9A-Za-z.+-]+)"').Groups[1].Value
if (-not $version) { throw 'Could not read the ClipNest version from Cargo.toml.' }

$runtime = (Resolve-Path -LiteralPath $ObsRuntime).Path
$runtimeSource = Get-Content -Raw -LiteralPath (Join-Path $project 'src\runtime.rs')
$obsVersion = [regex]::Match($runtimeSource, 'OBS_VERSION: &str = "([0-9.]+)"').Groups[1].Value
if (-not $obsVersion) { throw 'Could not read the pinned OBS version from src/runtime.rs.' }
$notices = (Resolve-Path -LiteralPath $NoticesDirectory).Path
foreach ($file in @(
    'bin\64bit\obs.dll', 'bin\64bit\libobs-d3d11.dll', 'bin\64bit\obs-ffmpeg-mux.exe', 'bin\64bit\obs-nvenc-test.exe',
    'obs-plugins\64bit\win-capture.dll', 'obs-plugins\64bit\win-wasapi.dll',
    'obs-plugins\64bit\obs-ffmpeg.dll', 'obs-plugins\64bit\obs-nvenc.dll', 'obs-plugins\64bit\obs-x264.dll',
    'data\libobs\default.effect'
)) {
    if (-not (Test-Path -LiteralPath (Join-Path $runtime $file) -PathType Leaf)) {
        throw "The prepared OBS runtime is missing $file."
    }
}
if ((Get-Item -LiteralPath (Join-Path $runtime 'bin\64bit\obs.dll')).VersionInfo.ProductVersion -ne $obsVersion) {
    throw "Supply OBS $obsVersion for this build."
}
foreach ($hostName in @('clipnest-host.exe', 'clipnest3-host.exe')) {
    if (Test-Path -LiteralPath (Join-Path $runtime "bin\64bit\$hostName")) {
        throw 'Use a clean OBS distribution, without a ClipNest recorder already present.'
    }
}
if (-not (Test-Path -LiteralPath (Join-Path $notices 'LICENSE.txt') -PathType Leaf)) {
    throw 'Supply a notices folder containing LICENSE.txt and the applicable redistribution notices.'
}
if ($FfmpegDirectory) {
    $FfmpegDirectory = (Resolve-Path -LiteralPath $FfmpegDirectory).Path
    foreach ($file in @('ffmpeg.exe', 'ffprobe.exe', 'REDISTRIBUTION.md')) {
        if (-not (Test-Path -LiteralPath (Join-Path $FfmpegDirectory $file) -PathType Leaf)) {
            throw "The prepared FFmpeg distribution is missing $file."
        }
    }
}

if ($WhisperDirectory) {
    $WhisperDirectory = (Resolve-Path -LiteralPath $WhisperDirectory).Path
    foreach ($file in @('whisper-cli.exe', 'LICENSE', 'REDISTRIBUTION.md')) {
        if (-not (Test-Path -LiteralPath (Join-Path $WhisperDirectory $file) -PathType Leaf)) {
            throw "The prepared whisper.cpp folder is missing $file."
        }
    }
}

if (-not $Iscc) {
    $Iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
}
if (-not $Iscc) {
    $Iscc = @(
        (Join-Path $env:ProgramFiles 'Inno Setup 7\ISCC.exe')
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
        (Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Inno Setup 6\ISCC.exe')
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
}
if (-not $Iscc) { throw 'Install Inno Setup 6.3+ or supply the path to ISCC.exe with -Iscc.' }
$Iscc = (Resolve-Path -LiteralPath $Iscc).Path

# The app and OBS need Microsoft's Visual C++ files, which a clean Windows does not have. Take the newest copy in
# Visual Studio: files older than the compiler OBS was built with (14.51 for 32.2.2) can crash it.
$crt = @($env:ProgramFiles, ${env:ProgramFiles(x86)}) |
    ForEach-Object { Get-Item "$_\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\*.CRT\vcruntime140.dll" -ErrorAction SilentlyContinue } |
    Sort-Object { [version]$_.VersionInfo.FileVersion } | Select-Object -Last 1
if (-not $crt -or [version]$crt.VersionInfo.FileVersion -lt [version]'14.51') {
    throw 'Install the current Visual Studio C++ build tools: OBS needs their Visual C++ files, version 14.51 or newer.'
}

$cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue).Source
if (-not $cargo) { $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }
$package = Join-Path $target ('installer\' + [Guid]::NewGuid().ToString('N'))
$payload = Join-Path $package 'payload'
$null = New-Item -ItemType Directory -Path $payload -Force

function Invoke-IdleBuild($Program, $Arguments, $Name) {
    $launch = @{
        FilePath = $Program
        ArgumentList = $Arguments
        WorkingDirectory = $project
        RedirectStandardOutput = Join-Path $package "$Name-out.log"
        RedirectStandardError = Join-Path $package "$Name-err.log"
        PassThru = $true
        NoNewWindow = $true
    }
    $job = Start-Process @launch
    $null = $job.Handle
    if (-not $job.HasExited) { $job.PriorityClass = 'Idle' }
    $job.WaitForExit()
    if ($job.ExitCode -ne 0) { throw "$Name failed with exit code $($job.ExitCode). Logs: $package" }
}

$triple = 'x86_64-pc-windows-msvc'
Invoke-IdleBuild $cargo @('build', '--release', '--locked', '--bins', '-j', '2', '--target', $triple, '--target-dir', ('"{0}"' -f $target)) 'cargo'
$release = Join-Path $target "$triple\release"
Copy-Item -LiteralPath (Join-Path $release 'clipnest.exe') -Destination (Join-Path $payload 'ClipNest3.exe')
Copy-Item -LiteralPath (Join-Path $release 'clipnest-host.exe') -Destination $payload
Copy-Item -LiteralPath (Join-Path $project 'assets\clipnest.ico') -Destination $payload
Copy-Item -LiteralPath $notices -Destination (Join-Path $payload 'notices') -Recurse
# Every Rust package compiled into the app, with its licence texts, which those licences ask a download to include.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$packages = & $cargo tree --locked --edges normal --prefix none --target $triple --format '{p}|{l}|{r}' --manifest-path (Join-Path $project 'Cargo.toml') |
    ForEach-Object { $_ -replace ' \(\*\)$' } | Where-Object { $_ -notmatch '^clipnest ' } | Sort-Object -Unique
if ($LASTEXITCODE -ne 0 -or -not $packages) { throw 'Could not list the Rust packages in the app.' }
$texts = [ordered]@{}
foreach ($crate in $packages) {
    $name = $crate -replace '^(\S+) v([^\s|]+).*', '$1-$2'
    Get-ChildItem -Path "$cargoHome\registry\src\*\$name\*", "$cargoHome\registry\src\*\$name\LICENSES\*" -File |
        Where-Object { $_.Directory.Name -eq 'LICENSES' -or $_.Name -match '^(licen[cs]e|copying|copyright|notice|unlicense)' } |
        ForEach-Object {
            $text = (Get-Content -Raw -LiteralPath $_.FullName -Encoding UTF8).Trim()
            if ($texts.Contains($text)) { $texts[$text] += ", $name" } else { $texts[$text] = $name }
        }
}
$report = @('Rust packages in ClipNest: name | licence | source. Their licence texts follow.', '') + $packages
foreach ($entry in $texts.GetEnumerator()) { $report += @('', ('-' * 80), $entry.Value, '', $entry.Key) }
Set-Content -LiteralPath (Join-Path $payload 'notices\THIRD-PARTY-LICENSES.txt') -Value $report -Encoding UTF8

$bundledEngine = Join-Path $payload 'engine'
Copy-Item -LiteralPath $runtime -Destination $bundledEngine -Recurse
Set-Content -LiteralPath (Join-Path $bundledEngine 'clipnest-engine-version.txt') -Value $obsVersion -Encoding Ascii
Set-Content -LiteralPath (Join-Path $bundledEngine 'portable_mode.txt') -Value '' -NoNewline
foreach ($folder in @($payload, (Join-Path $bundledEngine 'bin\64bit'))) {
    Copy-Item -Path (Join-Path $crt.DirectoryName '*.dll') -Destination $folder
}
$tools = New-Item -ItemType Directory -Path (Join-Path $payload 'tools')
if ($FfmpegDirectory) { Copy-Item -LiteralPath $FfmpegDirectory -Destination (Join-Path $tools.FullName 'ffmpeg') -Recurse }
if ($WhisperDirectory) { Copy-Item -LiteralPath $WhisperDirectory -Destination (Join-Path $tools.FullName 'whisper') -Recurse }

$spec = Join-Path $PSScriptRoot 'ClipNest.iss'
Invoke-IdleBuild $Iscc @('/Qp', ('/DPayloadDir="{0}"' -f $payload), "/DAppVersion=$version", ('/O"{0}"' -f $package), ('"{0}"' -f $spec)) 'iscc'
Get-Item -LiteralPath (Join-Path $package "ClipNest-Rust-Preview-$version-x64.exe")
