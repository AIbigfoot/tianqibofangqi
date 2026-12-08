<#
.SYNOPSIS
    初始化隔离的开发沙盒数据目录 (默认 D:\dev\cinema-sandbox-data)，
    并通过 CINEMA_DATA_DIR 启动开发态，严格隔离生产库 (D:\AI播放器元数据)。
.PARAMETER RefreshDb
    重新从生产目录复制最新的 cinema.db 到沙盒（覆盖沙盒旧库，不修改生产库）。
.PARAMETER SyncMedia
    同步海报与截图目录到沙盒（使用 robocopy 增量复制，不修改生产目录）。
.PARAMETER Run
    准备完成后立即以沙盒环境运行桌面客户端 (cargo run)。
#>
param(
    [string]$ProdDataDir = "D:\AI播放器元数据",
    [string]$SandboxDir = "D:\dev\cinema-sandbox-data",
    [switch]$RefreshDb,
    [switch]$SyncMedia,
    [switch]$Run
)

$ErrorActionPreference = "Stop"

# 确保本机 Rust 工具链在 PATH 中
$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
    $env:PATH = "$cargoBin;$env:PATH"
}

New-Item -ItemType Directory -Path $SandboxDir -Force | Out-Null

$sandboxDb = Join-Path $SandboxDir "cinema.db"
if ($RefreshDb -or -not (Test-Path $sandboxDb)) {
    Write-Host "[INFO] 正在从生产库复制数据库快照到沙盒: $SandboxDir" -ForegroundColor Cyan
    foreach ($name in @("cinema.db", "cinema.db-wal", "cinema.db-shm")) {
        $src = Join-Path $ProdDataDir $name
        $dst = Join-Path $SandboxDir $name
        if (Test-Path $src) {
            Copy-Item -Path $src -Destination $dst -Force
        } elseif (Test-Path $dst) {
            Remove-Item -Path $dst -Force
        }
    }
    Write-Host "[OK] 沙盒数据库已就绪: $sandboxDb" -ForegroundColor Green
}

if ($SyncMedia) {
    foreach ($sub in @("posters", "shots", "trailers")) {
        $srcSub = Join-Path $ProdDataDir $sub
        $dstSub = Join-Path $SandboxDir $sub
        if (Test-Path $srcSub) {
            Write-Host "[INFO] 增量同步媒体目录: $sub ..." -ForegroundColor Cyan
            robocopy $srcSub $dstSub /E /XO /NFL /NDL /NJH /NJS | Out-Null
            if ($LASTEXITCODE -ge 8) {
                throw "robocopy 同步 $sub 失败，退出码: $LASTEXITCODE"
            }
        }
    }
    Write-Host "[OK] 媒体资源已同步到沙盒。" -ForegroundColor Green
}

$env:CINEMA_DATA_DIR = $SandboxDir
Write-Host "[READY] CINEMA_DATA_DIR = $env:CINEMA_DATA_DIR" -ForegroundColor Green

if ($Run) {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    Set-Location (Join-Path $repoRoot "src-tauri")
    cargo run
}
