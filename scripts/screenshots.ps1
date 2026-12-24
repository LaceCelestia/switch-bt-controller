# 画面付き版の画面を、偽の接続で動かして PNG に保存する (README の画像と、見た目の確認用)
#   scripts\screenshots.ps1 -Gui target\release\switch-bt-controller-gui.exe -Out target\screenshots
param(
    [Parameter(Mandatory = $true)][string]$Gui,
    [Parameter(Mandatory = $true)][string]$Out,
    # 表示の拡大率。2 にすると、縦横 2 倍の細かい画像になる (その大きさのウィンドウが入る画面が要る)
    [double]$Zoom = 1,
    # 指定すると、PNG を Base64 でログにも書き出す (CI のログから画像を取り出して確かめるため)
    [switch]$Print
)
$ErrorActionPreference = "Stop"

$guiPath = (Resolve-Path $Gui).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$outPath = (Resolve-Path $Out).Path

# ペアリングと、起こすときにまねるコントローラーの登録が済んだ状態にするファイル (アドレスは架空のもの)
$paired = @{
    "pairing.txt" = "adapter=00:1A:7D:DA:71:13`nswitch=98:B6:E9:12:34:56`nlink_key=$('5A' * 16)`n"
    "wake-controller.txt" = "controller=11:22:33:44:55:66`nproduct=2069`n"
}

# 名前、設定ファイルの内容、追加の引数、あらかじめ置いておくファイル
$shots = @(
    @{ Name = "gui"; Settings = "theme = dark`n"; Args = @("--demo", "--size", "1240x760") },
    @{ Name = "gui-dualsense"; Settings = "theme = dark`n"; Args = @("--demo", "--size", "1240x760", "--fake-pad", "dualsense") },
    @{ Name = "gui-light"; Settings = "theme = light`napi = 1`nlog = 1`n"; Args = @("--demo", "--size", "1240x860") },
    @{ Name = "gui-joycon"; Settings = "theme = dark`ncontroller = joycon-l`n"; Args = @("--demo", "--size", "1240x760") },
    @{ Name = "gui-idle"; Settings = "theme = light`n"; Args = @() },
    @{ Name = "gui-wake"; Settings = "theme = dark`nwake-unlock = 1`n"; Args = @(); Files = $paired },
    @{ Name = "gui-small"; Settings = "theme = dark`n"; Args = @("--demo", "--size", "900x560") }
)
foreach ($shot in $shots) {
    $data = Join-Path ([System.IO.Path]::GetTempPath()) ("sbc-shot-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $data | Out-Null
    try {
        if ($shot.Settings) {
            [System.IO.File]::WriteAllText((Join-Path $data "gui-settings.txt"), $shot.Settings)
        }
        if ($shot.Files) {
            foreach ($file in $shot.Files.GetEnumerator()) {
                [System.IO.File]::WriteAllText((Join-Path $data $file.Key), $file.Value)
            }
        }
        $png = Join-Path $outPath ($shot.Name + ".png")
        if (Test-Path $png) { Remove-Item -Force $png }
        $arguments = @("--fake-engine", "--screenshot", "`"$png`"", "--data-dir", "`"$data`"") + $shot.Args
        if ($Zoom -ne 1) { $arguments += @("--zoom", "$Zoom") }
        Write-Host "> switch-bt-controller-gui $($arguments -join ' ')"
        $p = Start-Process -FilePath $guiPath -ArgumentList $arguments -Wait -PassThru
        $log = Join-Path $data "switch-bt-controller-gui.log"
        if (Test-Path $log) {
            Get-Content -Encoding UTF8 $log | Where-Object { $_ -match "font:|renderer:|screenshot:|WARN|ERROR" } | Write-Host
        }
        if ($p.ExitCode -ne 0) { throw "$($shot.Name) を撮れませんでした (終了コード $($p.ExitCode))" }
        if (-not (Test-Path $png)) { throw "$($shot.Name) の画像ができていません" }
        if ($Print) {
            $bytes = [System.IO.File]::ReadAllBytes($png)
            Write-Host "-----BEGIN PNG $($shot.Name)-----"
            Write-Host ([Convert]::ToBase64String($bytes, [System.Base64FormattingOptions]::InsertLineBreaks))
            Write-Host "-----END PNG $($shot.Name)-----"
        }
    } finally {
        Remove-Item -Recurse -Force $data
    }
}
Write-Host "保存しました: $outPath"
