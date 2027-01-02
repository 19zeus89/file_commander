<#
.SYNOPSIS
    Собирает Commander под Windows.
.DESCRIPTION
    Готовые программы: target\release\commander.exe и commander-tui.exe.
    Рядом с ними должна лежать папка lang с переводами, без неё программа говорит только по-английски.
    Другие файлы для запуска не нужны.
.PARAMETER Test
    Перед сборкой прогнать тесты.
.PARAMETER Jobs
    Сколько потоков компилирует. По умолчанию один поток процессора остаётся свободным.
.PARAMETER Out
    Папка, куда скопировать готовые программы и переводы.
.EXAMPLE
    .\build.ps1
.EXAMPLE
    .\build.ps1 -Test -Out D:\Commander
#>
param(
    [switch]$Test,
    [ValidateRange(1, 256)]
    [int]$Jobs = [Math]::Max(1, [Environment]::ProcessorCount - 1),
    [string]$Out
)

$ErrorActionPreference = 'Stop'
$programs = 'commander.exe', 'commander-tui.exe'

function Stop-Build([string]$Text) {
    Write-Host $Text -ForegroundColor Red
    exit 1
}

# Every language is a file beside the programs, only English is inside of them.
function Copy-Languages([string]$Folder) {
    $lang = Join-Path $Folder 'lang'
    New-Item -ItemType Directory -Force -Path $lang | Out-Null
    Copy-Item -Path (Join-Path $PSScriptRoot 'lang\*.json') -Destination $lang -Force
}

function Invoke-Cargo([string[]]$Arguments) {
    Write-Host "cargo $Arguments" -ForegroundColor Cyan
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) { Stop-Build "Не получилось: cargo $Arguments" }
}

# A running program cannot be replaced; better to say it now than after ten minutes.
function Assert-Free([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    try { [IO.File]::Open($Path, 'Open', 'ReadWrite', 'None').Close() }
    catch { Stop-Build "Файл занят, закройте программу и повторите: $Path" }
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Stop-Build 'Не найден cargo. Установите Rust: https://rustup.rs (и компоненты C++ из Visual Studio Build Tools).'
}
if ($Out) { $Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out) }

# The compilers get the same priority, so the computer stays usable.
$me = Get-Process -Id $PID
$priority = $me.PriorityClass
$me.PriorityClass = 'BelowNormal'
Push-Location $PSScriptRoot
try {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot 'target' }
    $built = $programs | ForEach-Object { Join-Path (Join-Path $target 'release') $_ }
    foreach ($file in $built) { Assert-Free $file }
    if ($Out) { foreach ($name in $programs) { Assert-Free (Join-Path $Out $name) } }

    $watch = [Diagnostics.Stopwatch]::StartNew()
    if ($Test) { Invoke-Cargo 'test', '--workspace', '-j', "$Jobs" }
    Invoke-Cargo 'build', '--release', '-j', "$Jobs", '-p', 'commander-gui', '-p', 'commander-tui'

    foreach ($file in $built) {
        # A new Windows does not have this library, see build.rs of the programs.
        $bytes = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($file))
        if ($bytes.IndexOf('VCRUNTIME140.dll', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Stop-Build "Программе нужна VCRUNTIME140.dll, на чистой Windows она не запустится: $file"
        }
    }
    Copy-Languages (Join-Path $target 'release')
    if ($Out) {
        New-Item -ItemType Directory -Force -Path $Out | Out-Null
        Copy-Item -LiteralPath $built -Destination $Out -Force
        Copy-Languages $Out
        $built = $programs | ForEach-Object { Join-Path $Out $_ }
    }

    $version = (Get-Item -LiteralPath $built[0]).VersionInfo.ProductVersion
    Write-Host ('Готово: версия {0}, за {1:0} мин {2:00} с' -f $version, [Math]::Floor($watch.Elapsed.TotalMinutes), $watch.Elapsed.Seconds) -ForegroundColor Green
    Get-Item -LiteralPath $built | ForEach-Object { '{0,7:0.0} МБ  {1}' -f ($_.Length / 1MB), $_.FullName }
}
finally {
    Pop-Location
    $me.PriorityClass = $priority
}
