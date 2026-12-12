param(
    [string]$GodotExe = "U:\anti\yz\tools\godot\Godot_v4.3-stable_win64_console.exe",
    [string]$ProjectDir = "U:\anti\yz\projects\darklord_ere_ios\project",
    [string]$ScriptPath = "res://tests/verify_b2_stage.gd",
    [int]$TimeoutSec = 60,
    [switch]$Headless,
    [string]$LogPath = "U:\anti\yz\scratchpad\261212\godot_b2_verify.log",
    [switch]$SummaryOnly
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path -LiteralPath $GodotExe)) {
    Write-Error "未找到 Godot 可执行文件: $GodotExe"
    exit 2
}

$logDir = Split-Path -Parent $LogPath
if (-not (Test-Path -LiteralPath $logDir)) {
    New-Item -ItemType Directory -Force -Path $logDir | Out-Null
}

$stdoutFile = "$LogPath.stdout.tmp"
$stderrFile = "$LogPath.stderr.tmp"
if (Test-Path $stdoutFile) { Remove-Item -Force $stdoutFile }
if (Test-Path $stderrFile) { Remove-Item -Force $stderrFile }

$argList = @("--path", $ProjectDir, "--verbose")
if ($Headless) {
    $argList += "--headless"
}
if (-not [string]::IsNullOrWhiteSpace($ScriptPath)) {
    $argList += @("--script", $ScriptPath)
}

$proc = Start-Process -FilePath $GodotExe `
    -ArgumentList $argList `
    -RedirectStandardOutput $stdoutFile `
    -RedirectStandardError $stderrFile `
    -PassThru

# Windows PowerShell 5.1 需预先访问 Handle 才能保证 WaitForExit 后 ExitCode 有效
$null = $proc.Handle

$timedOut = $false
if (-not $proc.WaitForExit($TimeoutSec * 1000)) {
    $timedOut = $true
    # 强杀整棵进程树，防止 Godot_console.exe 与子进程残留挂起
    & taskkill /F /T /PID $proc.Id 2>&1 | Out-Null
    Start-Sleep -Milliseconds 300
}

$exitCode = if ($timedOut) { 124 } elseif ($null -ne $proc.ExitCode) { [int]$proc.ExitCode } else { 1 }

$merged = New-Object System.Collections.Generic.List[string]
if (Test-Path $stdoutFile) {
    Get-Content -LiteralPath $stdoutFile -Encoding UTF8 -ErrorAction SilentlyContinue | ForEach-Object { $merged.Add($_) }
}
if (Test-Path $stderrFile) {
    Get-Content -LiteralPath $stderrFile -Encoding UTF8 -ErrorAction SilentlyContinue | ForEach-Object { $merged.Add($_) }
}
Set-Content -LiteralPath $LogPath -Value $merged -Encoding UTF8
Remove-Item -Force $stdoutFile, $stderrFile -ErrorAction SilentlyContinue

# 严格检测 ERROR / SCRIPT ERROR / RID 或对象泄漏
$errorLines = @($merged | Where-Object {
    $_ -match "(^|\s)(ERROR:|SCRIPT ERROR:|USER ERROR:|\[FAILED\]|ObjectDB instances leaked|RID allocations|Leaked instance|Orphan StringName)"
})

$passLines = @($merged | Where-Object { $_ -match "^\[(B2|B3)" })

if ($timedOut) {
    Write-Output "[VERIFY_TIMEOUT] 超过 ${TimeoutSec}s 硬超时，已 taskkill /F /T /PID $($proc.Id)"
}

if ($SummaryOnly) {
    Write-Output "=== Godot B2 实窗验证摘要 ==="
    Write-Output "ExitCode: $exitCode | TimedOut: $timedOut | ErrorCount: $($errorLines.Count)"
    Write-Output "LogPath: $LogPath"
    foreach ($line in ($passLines | Select-Object -First 20)) {
        Write-Output $line
    }
    if ($errorLines.Count -gt 0) {
        Write-Output "--- 检测到的异常/错误行 ---"
        foreach ($el in ($errorLines | Select-Object -First 15)) {
            Write-Output $el
        }
    }
} else {
    foreach ($line in $merged) {
        Write-Output $line
    }
}

if ($timedOut) {
    exit 124
}
if ($exitCode -ne 0) {
    exit $exitCode
}
if ($errorLines.Count -gt 0) {
    Write-Output "[VERIFY_FAILED] 日志中存在 $($errorLines.Count) 条 ERROR/泄漏记录"
    exit 1
}
exit 0
