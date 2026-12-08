<#
.SYNOPSIS
    安全备份生产元数据数据库 (D:\AI播放器元数据\cinema.db) 到时间戳目录。
#>
param(
    [string]$DataDir = "D:\AI播放器元数据",
    [string]$BackupRoot = "D:\AI播放器元数据\backups"
)

$ErrorActionPreference = "Stop"

$dbPath = Join-Path $DataDir "cinema.db"
if (-not (Test-Path $dbPath)) {
    throw "未找到数据库文件: $dbPath"
}

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$targetDir = Join-Path $BackupRoot "snapshot-$stamp"
New-Item -ItemType Directory -Path $targetDir -Force | Out-Null

foreach ($name in @("cinema.db", "cinema.db-wal", "cinema.db-shm")) {
    $src = Join-Path $DataDir $name
    if (Test-Path $src) {
        Copy-Item -Path $src -Destination (Join-Path $targetDir $name) -Force
    }
}

Write-Host "[OK] 已完成数据库备份: $targetDir" -ForegroundColor Green
Get-ChildItem $targetDir | Format-Table Name, Length, LastWriteTime -AutoSize
