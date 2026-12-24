# ドングルが無くても確かめられる範囲で、exe が起動して動くことを確認する
#   scripts\smoke-test.ps1 -Exe target\release\switch-bt-controller.exe -Gui target\release\switch-bt-controller-gui.exe
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    # 画面付き版の exe。指定すると、実際にウィンドウを出して一通り動かす確認も行う
    [string]$Gui,
    # 画面付き版が何もしていないときの CPU 使用率の上限 (1 コアに対する %)
    [double]$MaxIdleCpu = 40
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

# AI・外部ツール向けの入口: 画面無しで起動し (偽の接続)、コマンドと HTTP の両方から一通り操作する
function Get-FreePort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    return $port
}

function Assert-Equal {
    param($Actual, $Expected, [string]$What)
    if ($Actual -ne $Expected) { throw "$What が想定と違います: $Actual (想定: $Expected)" }
}

$exePath = (Resolve-Path $Exe).Path
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("sbc-smoke-api-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force $tmp | Out-Null
$port = Get-FreePort
# スリープから起こす準備: ペアリング済みで、まねるコントローラーも登録してある (アドレスは架空のもの)
$pairing = Join-Path $tmp "pairing.txt"
$wake = Join-Path $tmp "wake-controller.txt"
Set-Content -Path $pairing -Encoding ascii -Value @(
    "adapter=00:1A:7D:DA:71:13", "switch=98:B6:E9:12:34:56", "link_key=$('5A' * 16)")
$out = Invoke-Exe @("wake-setup", "11:22:33:44:55:66", "--wake-file", $wake)
if (-not (Test-Path $wake)) { throw "wake-setup がコントローラーを登録しませんでした" }
if ($out -match "11:22:33") { throw "wake-setup がアドレスの全体を表示しています" }
Write-Host "> switch-bt-controller serve --fake-engine --no-connect --port $port"
$serve = Start-Process -FilePath $exePath -PassThru `
    -ArgumentList @("serve", "--fake-engine", "--no-connect", "--no-log", "--port", "$port",
        "--pairing-file", "`"$pairing`"", "--wake-file", "`"$wake`"") `
    -RedirectStandardOutput (Join-Path $tmp "serve.out") -RedirectStandardError (Join-Path $tmp "serve.err")
try {
    # 待ち受けが始まるのを待つ
    $deadline = (Get-Date).AddSeconds(15)
    while ($true) {
        $null | & $Exe call status --port $port | Out-Null
        if ($LASTEXITCODE -eq 0) { break }
        if ($serve.HasExited) { throw "serve が終了しました (終了コード $($serve.ExitCode))" }
        if ((Get-Date) -gt $deadline) { throw "serve が待ち受けを始めません" }
        Start-Sleep -Milliseconds 200
    }
    $call = { param([string[]]$Arguments) (Invoke-Exe (@("call") + $Arguments + @("--port", "$port"))) | ConvertFrom-Json }

    $status = & $call @("status")
    Assert-Equal $status.app "switch-bt-controller" "status の app"
    Assert-Equal $status.state "idle" "接続前の state"
    $status = & $call @("connect", "wait_ms=20000")
    Assert-Equal $status.state "ready" "接続後の state"
    & $call @("press", "buttons=l+r", "duration_ms=50") | Out-Null
    Invoke-Exe @("send", "a; wait 50; stick l up 50ms", "--port", "$port") | Out-Null

    # HTTP で直接呼ぶ
    $base = "http://127.0.0.1:$port"
    Write-Host "> GET $base/status"
    $status = Invoke-RestMethod "$base/status"
    Assert-Equal $status.connected $true "HTTP で読んだ connected"
    Assert-Equal $status.script_running $false "HTTP で読んだ script_running"
    Write-Host "> POST $base/press"
    $pressed = Invoke-RestMethod -Method Post "$base/press" -Body '{"buttons": ["a"], "duration_ms": 50}'
    Assert-Equal $pressed.ok $true "press の応答"
    # Web ページからの要求 (Origin ヘッダー付き) は断る
    $code = 0
    try {
        Invoke-WebRequest -UseBasicParsing "$base/status" -Headers @{ Origin = "https://example.com" } | Out-Null
        $code = 200
    } catch {
        if ($_.Exception.Response) { $code = [int]$_.Exception.Response.StatusCode }
    }
    Assert-Equal $code 403 "Origin 付きの要求への応答"

    $status = & $call @("disconnect")
    Assert-Equal $status.state "idle" "切断後の state"

    # スリープから起こしてつなぐ (偽の接続なので、進み方だけ)
    Assert-Equal $status.wake.available $true "起こす用意ができているか"
    $status = & $call @("wake", "unlock=true", "wait_ms=20000")
    Assert-Equal $status.state "ready" "起こしたあとの state"
    Assert-Equal $status.wake.result "answered" "起動信号への反応"
    & $call @("disconnect") | Out-Null
    Invoke-Exe @("wake-setup", "clear", "--wake-file", $wake) | Out-Null
    if (Test-Path $wake) { throw "wake-setup clear が登録を消しませんでした" }
} finally {
    if (-not $serve.HasExited) { Stop-Process -Id $serve.Id -Force }
    $serve.WaitForExit(5000) | Out-Null
    foreach ($name in @("serve.out", "serve.err")) {
        $file = Join-Path $tmp $name
        if (Test-Path $file) { Get-Content -Encoding UTF8 $file | Write-Host }
    }
    Remove-Item -Recurse -Force $tmp
}

# MCP サーバー: 標準入出力でやり取りし、偽の接続で「つなぐ → ボタンを押す」まで進める
function Read-McpResponse {
    param($Process, [int]$Id)
    $deadline = (Get-Date).AddSeconds(40)
    while ($true) {
        $left = [int]($deadline - (Get-Date)).TotalMilliseconds
        $task = $Process.StandardOutput.ReadLineAsync()
        if ($left -le 0 -or -not $task.Wait($left)) { throw "MCP サーバーから応答がありません (id $Id)" }
        $line = $task.Result
        if ($null -eq $line) { throw "MCP サーバーが応答の前に終了しました (id $Id)" }
        $message = $line | ConvertFrom-Json
        if ($message.id -eq $Id) { return $message }
    }
}

function Invoke-Mcp {
    param($Process, [int]$Id, [string]$Method, [string]$Params)
    Write-Host "> mcp: $Method $Params"
    $Process.StandardInput.WriteLine("{`"jsonrpc`":`"2.0`",`"id`":$Id,`"method`":`"$Method`",`"params`":$Params}")
    $Process.StandardInput.Flush()
    $response = Read-McpResponse $Process $Id
    if ($response.error) { throw "MCP の $Method が失敗しました: $($response.error.message)" }
    return $response.result
}

$psi = [System.Diagnostics.ProcessStartInfo]::new()
$psi.FileName = $exePath
# 起動中の本物 (画面付き版や serve) には触らないよう、空いているポートを指定する
$psi.Arguments = "mcp --fake-engine --no-log --port $(Get-FreePort)"
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$psi.CreateNoWindow = $true
Write-Host "> switch-bt-controller $($psi.Arguments)"
$mcp = [System.Diagnostics.Process]::Start($psi)
try {
    $result = Invoke-Mcp $mcp 1 "initialize" '{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke-test","version":"1"}}'
    Assert-Equal $result.serverInfo.name "switch-bt-controller" "MCP の serverInfo.name"
    $mcp.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
    $result = Invoke-Mcp $mcp 2 "tools/list" '{}'
    $names = @($result.tools | ForEach-Object { $_.name }) -join " "
    Assert-Equal $names "status connect wake disconnect press hold release stick run_script stop" "MCP のツールの一覧"
    $result = Invoke-Mcp $mcp 3 "tools/call" '{"name":"connect","arguments":{"wait_seconds":20}}'
    $text = $result.content[0].text
    if ($result.isError -or $text -notmatch '"state": "ready"') { throw "MCP の connect が想定と違います: $text" }
    $result = Invoke-Mcp $mcp 4 "tools/call" '{"name":"press","arguments":{"buttons":["a"],"duration_ms":50}}'
    if ($result.isError) { throw "MCP の press が失敗しました: $($result.content[0].text)" }
    # 新しい方式 (要求ごとに版を書く) でも答える
    $result = Invoke-Mcp $mcp 5 "server/discover" '{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}'
    Assert-Equal ($result.supportedVersions -join " ") "2026-07-28" "MCP の対応している版"
    # 新しい方式では、一覧の結果に「覚えておいてよい長さと範囲」が無いと、公式のクライアントが受け付けない
    $result = Invoke-Mcp $mcp 6 "tools/list" '{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}'
    Assert-Equal $result.resultType "complete" "MCP の新しい方式の resultType"
    Assert-Equal $result.cacheScope "public" "MCP の新しい方式の cacheScope"
    if ($null -eq $result.ttlMs) { throw "MCP の新しい方式の結果に ttlMs がありません" }
    # 入力を閉じると、切断して終了する
    $mcp.StandardInput.Close()
    if (-not $mcp.WaitForExit(15000)) { throw "MCP サーバーが終了しません" }
    Assert-Equal $mcp.ExitCode 0 "MCP サーバーの終了コード"
} finally {
    if (-not $mcp.HasExited) { Stop-Process -Id $mcp.Id -Force }
}

if ($Gui) {
    $guiPath = (Resolve-Path $Gui).Path

    # 画面付き版: ウィンドウを出し、偽の接続で「接続 → 認識 → AI 向けの受付 → 切断」まで進めて自分で閉じる
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("sbc-smoke-gui-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        Write-Host "> switch-bt-controller-gui --self-test"
        $p = Start-Process -FilePath $guiPath -ArgumentList @("--self-test", "--data-dir", "`"$tmp`"") -Wait -PassThru
        $log = Join-Path $tmp "switch-bt-controller-gui.log"
        if (Test-Path $log) { Get-Content -Encoding UTF8 $log | Write-Host }
        if ($p.ExitCode -ne 0) { throw "画面付き版の起動確認が失敗しました (終了コード $($p.ExitCode))" }
        if (-not (Test-Path (Join-Path $tmp "gui-settings.txt")) -and -not (Test-Path $log)) {
            throw "画面付き版が何も書き出しませんでした"
        }
    } finally {
        Remove-Item -Recurse -Force $tmp
    }

    # 画面付き版: 何もしていないときに描き直し続けていないこと (待機中の CPU 使用率)
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("sbc-smoke-idle-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    Write-Host "> switch-bt-controller-gui --fake-engine (待機中の負荷を測る)"
    $p = Start-Process -FilePath $guiPath -ArgumentList @("--fake-engine", "--data-dir", "`"$tmp`"") -PassThru
    try {
        Start-Sleep -Seconds 6
        $p.Refresh()
        if ($p.HasExited) { throw "画面付き版が起動直後に終了しました (終了コード $($p.ExitCode))" }
        $before = $p.TotalProcessorTime
        Start-Sleep -Seconds 10
        $p.Refresh()
        $used = ($p.TotalProcessorTime - $before).TotalMilliseconds
        $percent = [math]::Round($used / 100, 1)
        $memory = [math]::Round($p.WorkingSet64 / 1MB, 1)
        Write-Host "待機中の CPU 使用率: 1 コアの $percent % (10 秒間に $([int]$used) ミリ秒)、メモリ: $memory MB"
        if ($percent -gt $MaxIdleCpu) { throw "待機中の CPU 使用率が高すぎます: $percent % (上限 $MaxIdleCpu %)" }
    } finally {
        if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
        $p.WaitForExit(5000) | Out-Null
        Remove-Item -Recurse -Force $tmp
    }
}
Write-Host "起動確認 OK"
