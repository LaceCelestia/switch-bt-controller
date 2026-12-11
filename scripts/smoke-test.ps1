# ドングルが無くても確かめられる範囲で、exe が起動して動くことを確認する
#   scripts\smoke-test.ps1 -Exe target\release\switch-bt-controller.exe
param(
    [Parameter(Mandatory = $true)][string]$Exe
)
$ErrorActionPreference = "Stop"
# exe の出力 (UTF-8) を文字化けさせずに受け取る
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

function Invoke-Exe {
    param([string[]]$Arguments)
    Write-Host "> switch-bt-controller $($Arguments -join ' ')"
    # 標準入力はパイプにしておく (コンソールだと inputs が Esc を待ち続けるため)
    $out = $null | & $Exe @Arguments | Out-String
    Write-Host $out
    if ($LASTEXITCODE -ne 0) { throw "$($Arguments -join ' ') が失敗しました (終了コード $LASTEXITCODE)" }
    return $out
}

Invoke-Exe @("help") | Out-Null
Invoke-Exe @("list") | Out-Null

# 割り当てファイルを作り、読み直せること
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("sbc-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    $map = Join-Path $tmp "mapping.txt"
    Invoke-Exe @("map", "--map", $map) | Out-Null
    if (-not (Test-Path $map)) { throw "map が割り当てファイルを作りませんでした" }
    $text = Get-Content -Raw -Encoding UTF8 $map
    if ($text -notmatch "(?m)^w = lstick-up$") { throw "割り当てファイルの内容が想定と違います" }
    Add-Content -Path $map -Encoding UTF8 -Value "z = a"
    $out = Invoke-Exe @("map", "--map", $map)
    if ($out -notmatch "z = a") { throw "編集した割り当てが読み込まれていません" }

    $jl = Join-Path $tmp "joycon-l.txt"
    $out = Invoke-Exe @("map", "--controller", "joycon-l", "--sideways", "--map", $jl)
    if ($out -notmatch "w = lstick-right") { throw "横持ちの割り当てになっていません" }

    # ゲームパッドの検出 (XInput と winmm の呼び出し) が落ちないこと
    $out = Invoke-Exe @("inputs", "--map", $map)
    if ($out.Trim().Length -eq 0) { throw "inputs が何も表示しませんでした" }
} finally {
    Remove-Item -Recurse -Force $tmp
}
Write-Host "起動確認 OK"
