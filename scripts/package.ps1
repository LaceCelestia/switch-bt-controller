# 配布用 zip を作る: リリースビルド + README + サンプル + Realtek ファームウェア
#   scripts\package.ps1 -Version v0.1.0
# 出力: dist\switch-bt-controller-<Version>-win64.zip と .sha256
param(
    [Parameter(Mandatory = $true)][string]$Version
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build に失敗しました" }

$name = "switch-bt-controller-$Version-win64"
$stage = Join-Path $root "dist\$name"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage "firmware"), (Join-Path $stage "examples"), (Join-Path $stage "docs") | Out-Null

Copy-Item "target\release\switch-bt-controller.exe" $stage
Copy-Item "target\release\switch-bt-controller-gui.exe" $stage
Copy-Item "README.md" $stage
Copy-Item "examples\*" (Join-Path $stage "examples")
# AI や外部ツールから操作するための説明書 (README から docs/ai.md として参照している)
Copy-Item "docs\ai.md" (Join-Path $stage "docs")

# Realtek のファームウェアは linux-firmware の固定コミットから取得し、ハッシュを照合する
$commit = "212af7b54ef5a6030c3ca9573e601688fc4ba4a6"
$files = @(
    @{ Path = "rtl_bt/rtl8761bu_fw.bin"; Name = "rtl8761bu_fw.bin"; Sha256 = "1d7a9597349ad89344fa16c1913d3e39e9a12e966e417ca16871bc79bbe59edb" },
    @{ Path = "rtl_bt/rtl8761bu_config.bin"; Name = "rtl8761bu_config.bin"; Sha256 = "6c28a3f07c6a30ed208c4b64862a23f02b7d93543ea980edd24df16bab45095f" },
    @{ Path = "LICENSES/LICENCE.rtlwifi-firmware.txt"; Name = "LICENCE.rtlwifi-firmware.txt"; Sha256 = "a61351665b4f264f6c631364f85b907d8f8f41f8b369533ef4021765f9f3b62e" }
)
foreach ($f in $files) {
    $out = Join-Path $stage ("firmware\" + $f.Name)
    $urls = @(
        "https://gitlab.com/kernel-firmware/linux-firmware/-/raw/$commit/$($f.Path)",
        "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/$($f.Path)?id=$commit"
    )
    $ok = $false
    foreach ($u in $urls) {
        try {
            Invoke-WebRequest -Uri $u -OutFile $out -UseBasicParsing
            $ok = $true
            break
        } catch {
            Write-Warning "$u の取得に失敗: $_"
        }
    }
    if (-not $ok) { throw "$($f.Name) を取得できませんでした" }
    $hash = (Get-FileHash $out -Algorithm SHA256).Hash.ToLower()
    if ($hash -ne $f.Sha256) { throw "$($f.Name) のハッシュが一致しません: $hash" }
}

$zip = Join-Path $root "dist\$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Set-Content -Path "$zip.sha256" -Encoding ascii -Value "$hash  $name.zip"
Write-Host "作成しました: $zip"
