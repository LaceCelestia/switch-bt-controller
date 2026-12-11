# switch-bt-controller

Windows の PC を、Bluetooth 接続の **Pro Controller** または **Joy-Con (L) / (R)** として Nintendo Switch に認識させ、
コマンドラインからボタンやスティックを操作するツールです。Rust 製で、Windows でネイティブに動きます。

Linux 用の [joycontrol](https://github.com/mart1nro/joycontrol) / [NXBT](https://github.com/Brikwerk/nxbt)
と同じことを Windows で行いますが、仕組みが違います。Windows の Bluetooth スタックは
L2CAP で待ち受ける手段をアプリに公開していないため、**USB Bluetooth ドングルを 1 個まるごと専用にして**
Windows のスタックから切り離し、HCI・L2CAP・SDP・HID をこのツール自身が話します。

> **状態**: 最初のマイルストーン (ペアリングして CLI からボタンを押す) の実装です。
> 模擬 Switch を相手にした自動テストは通っていますが、**実機 (ドングル + Switch) ではまだ動作確認できていません**。
> うまくいかないときは `switch-bt-controller.log` を見れば原因を追えます。

## 必要なもの

- Windows 10 / 11 (64bit)
- このツール専用にする USB Bluetooth ドングル 1 個
  - Bluetooth Classic (BR/EDR) に対応し、Bluetooth 2.1 以降 (Secure Simple Pairing) のもの
  - **RTL8761B 系** (例: TP-Link UB500 など Bluetooth 5.0 の安価なドングルの多く): 対応。
    起動のたびにファームウェアを書き込む必要があり、同梱の `firmware` フォルダのファイルを自動で使います
  - **CSR8510 A10 系** (Bluetooth 4.0): ファームウェア不要でそのまま使えるはずです。
    ただし安価な互換チップ品は動作が不安定なものがあります
  - PC 内蔵の Bluetooth や、普段使っているドングルは **使わないでください** (下の注意を参照)
- [Zadig](https://zadig.akeo.ie/) (ドライバを WinUSB に置き換えるツール)

## セットアップ

1. 専用にするドングルを PC に挿します。
2. Zadig を起動し、メニューの **Options → List All Devices** にチェックを入れます。
3. 上のドロップダウンから専用ドングルを選びます。
   - 名前は「Bluetooth Radio」「CSR8510 A10」「TP-Link UB500 Adapter」などです
   - **PC 内蔵の Bluetooth と間違えないよう、USB ID を確認してください。**
     挿す前後で一覧を見比べると確実です
4. 右側のドライバを **WinUSB** にして **Replace Driver** を押します。
5. コマンドプロンプトで確認します。

   ```
   switch-bt-controller list
   ```

   専用ドングルの行が `[driver: WinUSB]` になっていれば準備完了です。

### 注意: ドライバを置き換えたドングルは Windows から Bluetooth として使えなくなります

- 置き換えたドングルは、元に戻すまで Windows の Bluetooth (マウス、イヤホン等) には使えません。
- 元に戻すには、デバイス マネージャーでそのデバイス (「ユニバーサル シリアル バス デバイス」の下) を右クリック →
  **デバイスのアンインストール** → ドライバーも削除するチェックボックスを入れて実行 → ドングルを挿し直します。
- 内蔵 Bluetooth を誤って置き換えた場合も同じ手順で戻せます。

## 使い方

### 初回: ペアリング

1. Switch の HOME メニューで **コントローラー → 持ちかた/順番を変える** を開きます。
2. PC で実行します。

   ```
   switch-bt-controller pair
   ```

3. Switch が見つけて接続してくるのを待ちます。次のように表示されれば成功です。

   ```
   コントローラーとして認識されました (プレイヤー 1)。コマンドを入力できます
   ```

4. そのまま次のように入力すると、登録が確定して画面が閉じます。

   ```
   l r
   a
   ```

ペアリング情報 (Switch のアドレスとリンクキー) は exe と同じ場所の `pairing.txt` に保存されます。

### 2 回目以降: 再接続

```
switch-bt-controller
```

`pairing.txt` があれば、こちらから Switch へ接続しに行きます。
切断された場合も自動で再接続を試み続けます。Switch 側で登録を消した場合は、自動でペアリング待ちに切り替わります。

ドングルが複数ある場合は `--device 0BDA:8771` のように USB ID で指定してください。

### Joy-Con として使う

`--controller` で種類を選びます (省略時は Pro Controller)。

```
switch-bt-controller pair --controller joycon-l
switch-bt-controller pair --controller joycon-r
```

- 「持ちかた/順番を変える」画面で認識されたら、`sl sr` (SL+SR の同時押し) で横持ちの 1 本として登録されます。
  横持ちではボタンの役割が 90 度回ります。A にあたるのは Joy-Con (L) では `down`、Joy-Con (R) では `x` です。
- Joy-Con (L) で使えるボタン: `up` `down` `left` `right` `l` `zl` `sl` `sr` `minus` `capture` `lstick`
- Joy-Con (R) で使えるボタン: `a` `b` `x` `y` `r` `zr` `sl` `sr` `plus` `home` `rstick`
- スティックは 1 本なので `stick up` のように左右の指定を省略できます。
- ペアリング情報とログは種類ごとに別ファイルです (`pairing-joycon-l.txt`、`switch-bt-controller-joycon-l.log` など)。
- Switch はドングルのアドレスでコントローラーを覚えます。同じドングルで種類を切り替えるときは、その種類で `pair` し直してください。
- L と R を 2 本 1 組で使うには、ドングルを 2 個用意して `--device` で分け、2 つ同時に起動します。
  登録画面では左で `hold l`、右で `hold r` として同時押しにします。

### 操作コマンド

接続後、プロンプトに 1 行ずつ入力します。`;` で区切ると 1 行に複数書けます。

| コマンド | 動作 |
| --- | --- |
| `a` `b` `x` `y` `l` `r` `zl` `zr` | ボタンを短く (0.1 秒) 押す |
| `plus` `minus` `home` `capture` `lstick` `rstick` | 同上 (`+` `-` も可) |
| `sl` `sr` | Joy-Con の SL / SR (Joy-Con のときだけ) |
| `up` `down` `left` `right` | 十字ボタン |
| `l r` | 複数並べると同時押し |
| `a 2000ms` | 末尾に時間を付けるとその間押し続ける |
| `hold zl` / `release zl` | 押しっぱなし / 離す |
| `release` | 全ボタンを離し、スティックも中心へ |
| `stick l up` | 左スティックを上に倒したままにする (`up` `down` `left` `right` `center`) |
| `stick r -50 100` | X, Y を -100..100 で指定 (右・上が正) |
| `stick l right 500ms` | 0.5 秒倒してから中心へ戻す |
| `wait 500` | 500 ミリ秒待つ |
| `repeat 10 a; wait 200` | 行の残りを 10 回繰り返す |
| `run ファイル名` | ファイルの各行を順に実行 (`#` 以降はコメント) |
| `waitready` | Switch に認識されるまで待つ (スクリプトの先頭用) |
| `status` | 接続状態を表示 |
| `quit` | 切断して終了 (Ctrl+C でも可) |

標準入力からコマンドを流し込むこともできます (入力が終わると切断して終了します)。

```
type examples\sample.txt | switch-bt-controller
```

### オプション

```
--controller 種類     pro (既定) / joycon-l / joycon-r
--device VID:PID      使うドングルを指定
--fw PATH             Realtek 用ファームウェアのパス
--fw-config PATH      Realtek 用設定ファイルのパス
--pairing-file PATH   ペアリング情報の保存先
--log PATH / --no-log 詳細ログの出力先 / 出力しない
-v, -vv               画面にも詳細を表示
```

## うまくいかないとき

| 症状 | 確認すること |
| --- | --- |
| `Bluetooth USB ドングルが見つかりません` | ドングルが挿さっているか。`list` に出るか |
| `…を開けません` / `interface 0 を確保できません` | Zadig で WinUSB に置き換えたか。`list` で `[driver: WinUSB]` か |
| `ファームウェア … が必要です` | exe と同じ場所に `firmware\rtl8761bu_fw.bin` があるか |
| Switch が見つけてくれない | 「持ちかた/順番を変える」画面を開いたままか。Switch とドングルの距離。USB3 ポートの近くは電波干渉しやすいので延長ケーブルや USB2 ポートを試す |
| 接続されるがすぐ切れる | ログを確認 (下記) |
| 再接続できない | `switch-bt-controller pair` でペアリングし直す |

毎回の実行内容は exe と同じ場所の **`switch-bt-controller.log`** に、HCI パケット単位で記録されます
(リンクキーは伏せてあります)。不具合の調査にはこのファイルが一番役に立ちます。

## 制限事項

- 実機未検証です (上記)。
- 1 プロセスでエミュレートするのは 1 台です (Pro Controller か Joy-Con 1 本)。
- ジャイロ (6 軸センサー) は静止状態の固定値を返します。モーション操作はできません。
- 振動、NFC (amiibo)、IR カメラには対応していません。
- Switch 2 では確認していません。

## 仕組み

```
Switch  <== Bluetooth Classic ==>  USB ドングル  <== WinUSB (HCI over USB) ==>  このツール
```

| ファイル | 内容 |
| --- | --- |
| `src/usb.rs` | [nusb](https://crates.io/crates/nusb) による HCI over USB トランスポート (コマンド=control、イベント=interrupt、ACL=bulk) |
| `src/setup.rs` | ドングルの初期化。デバイス名 (`Pro Controller` / `Joy-Con (L)` / `Joy-Con (R)`) とデバイスクラス `0x002508` (ゲームパッド) を設定 |
| `src/realtek.rs` | RTL8761B のファームウェアパッチ読み込み (Linux の btrtl と同じ手順) |
| `src/host.rs` | ACL 接続、SSP (Just Works) ペアリング、L2CAP シグナリング、PSM 1 / 0x11 / 0x13 |
| `src/sdp.rs` | SDP サーバー (HID レコードと PnP 情報レコード) |
| `src/procon.rs` | コントローラーの種類ごとの違い、サブコマンド応答、SPI フラッシュ内容、入力レポート |
| `src/console.rs` | 操作コマンドの解釈と実行 |
| `src/storage.rs` | ペアリング情報の保存 |
| `src/tests.rs` | 模擬コントローラー + 模擬 Switch を相手にした結合テスト |

接続の流れ:

- **ペアリング時**: ドングルを検出可能にして待つ → Switch が ACL 接続 → SSP でリンクキー生成 →
  Switch が L2CAP の PSM 0x11 (HID Control) と 0x13 (HID Interrupt) を開く →
  サブコマンド (デバイス情報、SPI 読み出し、レポートモード、プレイヤーランプ等) に応答 → 15ms ごとに入力レポート 0x30 を送信
- **再接続時**: こちらから Switch を呼び出し → 保存済みリンクキーで認証・暗号化 → こちらから PSM 0x11, 0x13 を開く → 以下同じ

## ビルド

```
cargo build --release
cargo test
```

Linux からのクロスビルド:

```
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

Linux でも動きます (root 権限か udev ルールが必要。カーネルの btusb からドングルを切り離して使います)。

配布用の zip は Windows 上で `scripts\package.ps1 -Version v0.1.0` を実行すると `dist` に作られます
(Realtek のファームウェアは linux-firmware の固定コミットから取得し、ハッシュを照合します)。
`v*` のタグを push すると、GitHub Actions (`.github/workflows/release.yml`) が同じ手順でビルドしてリリースを作成します。

## 謝辞・参考

プロトコルの情報は以下に依っています。コードは独自実装です。

- [dekuNukem/Nintendo_Switch_Reverse_Engineering](https://github.com/dekuNukem/Nintendo_Switch_Reverse_Engineering)
- [mart1nro/joycontrol](https://github.com/mart1nro/joycontrol)
- [Brikwerk/nxbt](https://github.com/Brikwerk/nxbt)
- Linux カーネルの `drivers/bluetooth/btrtl.c` (Realtek ファームウェアの読み込み手順)

配布物の `firmware` フォルダにある `rtl8761bu_fw.bin` / `rtl8761bu_config.bin` は
[linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware) から取得した Realtek のファームウェアで、
同梱の `LICENCE.rtlwifi-firmware.txt` の条件で再配布されています (このリポジトリには含めていません)。

Nintendo Switch は任天堂の商標です。このツールは任天堂とは無関係の非公式ソフトウェアです。
