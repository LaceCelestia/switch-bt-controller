# switch-bt-controller

Windows の PC を、Bluetooth 接続の **Pro Controller** または **Joy-Con (L) / (R)** として Nintendo Switch に認識させ、
キーボードや PC につないだゲームパッド、そして AI から操作するツールです。Rust 製で、Windows でネイティブに動きます。

- **画面付き版** (`switch-bt-controller-gui.exe`): ダブルクリックで起動。接続、キーコンフィグ、入力の確認を 1 つのウィンドウで行います
- **コマンドライン版** (`switch-bt-controller.exe`): コマンドでボタンを押したり、スクリプトで自動操作したりできます
- **AI や外部ツールから**: MCP サーバー、ローカル API、コマンドのどれからでも、接続とボタン操作ができます ([docs/ai.md](docs/ai.md))
- **スリープから起こす**: スリープ中の Switch 2 を、PC から起こしてつなげます (TP-Link UB500 などの RTL8761B 系のドングルが必要)

![画面付き版](docs/gui.png)

Linux 用の [joycontrol](https://github.com/mart1nro/joycontrol) / [NXBT](https://github.com/Brikwerk/nxbt)
と同じことを Windows で行いますが、仕組みが違います。Windows の Bluetooth スタックは
L2CAP で待ち受ける手段をアプリに公開していないため、**USB Bluetooth ドングルを 1 個まるごと専用にして**
Windows のスタックから切り離し、HCI・L2CAP・SDP・HID をこのツール自身が話します。

> **状態**: 実機では、**TP-Link UB500 と Switch 2 の組み合わせ** で、つなぎ直しとボタン操作ができることを確かめています。
> 初代の Switch、ほかのドングル、Joy-Con としての接続は、模擬の Switch を相手にした自動テストまでで、実機ではまだ確かめていません。
> スリープから起こす機能は、元にした手順で Switch 2 が起きることは確かめてありますが、このツールに組み込んだ形ではまだ実機で試していません。
> うまくいかないときは、exe と同じ場所にできるログファイル (`switch-bt-controller-gui.log` / `switch-bt-controller.log`) を見れば原因を追えます。

## 必要なもの

- Windows 10 / 11 (64bit)
- このツール専用にする USB Bluetooth ドングル 1 個
  - Bluetooth Classic (BR/EDR) に対応し、Bluetooth 2.1 以降 (Secure Simple Pairing) のもの
  - **RTL8761B 系** (例: TP-Link UB500 など Bluetooth 5.0 の安価なドングルの多く): 対応 (UB500 は実機で確認済み)。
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
5. 確認します。
   - 画面付き版: 起動して「ドングル」の一覧を開き、専用ドングルの行に「(WinUSB ではありません)」が付いていなければ準備完了です。
   - コマンドライン版: `switch-bt-controller list` で、専用ドングルの行が `[driver: WinUSB]` になっていれば準備完了です。

### 注意: ドライバを置き換えたドングルは Windows から Bluetooth として使えなくなります

- 置き換えたドングルは、元に戻すまで Windows の Bluetooth (マウス、イヤホン等) には使えません。
- 元に戻すには、デバイス マネージャーでそのデバイス (「ユニバーサル シリアル バス デバイス」の下) を右クリック →
  **デバイスのアンインストール** → ドライバーも削除するチェックボックスを入れて実行 → ドングルを挿し直します。
- 内蔵 Bluetooth を誤って置き換えた場合も同じ手順で戻せます。

### 注意: ドングルを挿したあと、PC 内蔵の Bluetooth が止まることがあります

Windows は Bluetooth アダプターを同時に 1 台しか動かせません。ドングルを挿してから WinUSB に置き換えるまでの間、
Windows がドングルを 2 台目の Bluetooth として起動し、そのはずみで内蔵側が止まることがあります
(デバイス マネージャーで内蔵の Bluetooth アダプターに「!」が付き、コード 31 などのエラーになります)。
ドライバが壊れたわけではなく、置き換えが済んだあとに内蔵側を起動し直せば戻ります。

- PC を再起動する (ドングルは挿したままで構いません)。または
- デバイス マネージャーの「Bluetooth」で内蔵のアダプターを右クリック → **デバイスを無効にする** → **デバイスを有効にする**

ドングルを WinUSB のままにしておけば、次からは起きません。

## 使い方 (画面付き版)

`switch-bt-controller-gui.exe` をダブルクリックします。コマンドの入力は要りません。

画面の左側が接続と設定、右側がキーコンフィグです。中央のコントローラーの図は、今 Switch へ送っている入力に合わせて光ります。

### つなぐ

1. 初回は、Switch の HOME メニューで **コントローラー → 持ちかた/順番を変える** を開いておきます。
2. 左の「コントローラーの種類」で Pro / Joy-Con L / Joy-Con R を選び、**接続** を押します。
   - ドングルは、WinUSB に置き換えたものが 1 個だけなら自動で選ばれます。複数あるときは「ドングル」で選んでください。
   - RTL8761B 系のドングルは、最初にファームウェアの読み込みで数秒かかります。
3. 状態が **接続中 (プレイヤー 1)** になったら、L と R を同時に押し、A で画面を閉じます
   (既定の割り当てでは Q と E、続けて L キー)。状態の下に出る「L+R を押す」「A を押す」のボタンでも押せます。
   - Joy-Con のときは SL と SR の同時押しで、横持ちの 1 本として登録されます。
4. 2 回目以降は **接続** を押すだけで、ペアリング済みの Switch へつなぎに行きます。
   Switch 側の登録を消したときや、別の Switch につなぐときは **ペアリングし直す** を使います。

**切断** を押すか、ウィンドウを閉じると切断します。

### スリープ中の Switch 2 を起こす

普段の「接続」では、スリープ中の Switch 2 は起きません。このツールは初代の Pro Controller として動くので、
Switch 2 を起こす信号 (Bluetooth LE) を出さないためです。
そこで、その Switch 2 に登録してある **プロコン2** (Nintendo Switch 2 Proコントローラー) の「HOME ボタンが押された」という信号をまねて送り、
起こしてからつなぎます。

![スリープから起こす準備ができた画面](docs/gui-wake.png)

必要なもの:

- **RTL8761B 系のドングル** (確かめてあるのは TP-Link UB500)。信号を送る間だけドングルのアドレスを変えるので、
  CSR8510 などのドングルでは使えません
- このツールとペアリング済みの Switch 2
- その Switch 2 に登録してあるプロコン2

準備 (最初の 1 回だけ):

1. Switch 2 をスリープにします。プロコン2 は、Switch 2 とつながっている間は見つかりません。
2. 左の「スリープから起こす (Switch 2)」で **プロコン2 を探して登録** を押します (この欄は、ペアリングを済ませると出ます)。
3. プロコン2 をドングルの近くに置いて、HOME ボタンを押します。「プロコン2 (末尾 55:66)」のように出れば登録できています。
   - このとき Switch 2 も起きます。続けて試すときは、もう一度スリープにしてください。
   - プロコン2 の Bluetooth アドレスが分かっているなら、アドレスをコピーして **コピーしたアドレスで登録** を押しても登録できます。

起こすとき:

- **スリープから起こして接続** を押します。信号を送って起こし、そのままつなぎます (10 秒ほどかかります)。
- **接続** を押したあと、Switch から返事が無い間に出る **スリープから起こす** でも起こせます。
- 「起こしたあと A を 1 回押してロック画面を閉じる」をオンにすると、つながった 2 秒後に A を 1 回だけ押します。
  Switch が信号に反応しなかったとき (もう起きていたときなど) は押しません。

注意:

- **信号を送っている数秒の間は、本物のプロコン2 を使わないでください。** 同じアドレスの機器が 2 台あることになります。
- ドングルのアドレスが変わるのは、信号を送っている間だけです。変わるのはチップのメモリの上だけで、送り終えるか途中で失敗すると、
  元に戻したことを確かめてから次に進みます。確かめられないときは、ドングルの挿し直しを案内して止まります (挿し直せば元に戻ります)。
- **プロコン2 と Switch 2 のアドレスは公開しないでください。** 両方が分かると、近くにいる人が本体を起こせてしまいます。
  アドレスは `wake-controller.txt`、`pairing.txt`、ログファイルに入っています。

### 操作する

- つながっている間、キーボードとゲームパッドの入力がそのまま Switch に送られます。
  既定の割り当ては、下の「キーボード・ゲームパッドで操作する (操作モード)」にある表のとおりです。
- キーボードは、このウィンドウが前面のときだけ効きます。左下の「設定」にある
  「他のウィンドウが前面でもキーボードで操作する」をオンにすると、いつでも効くようになります。ゲームパッドはいつでも効きます。
- 中央のコントローラーの図で、今の入力が Switch 側のどの操作になっているか (押しているボタンとスティックの位置) を確かめられます。
  表でも、押している操作の名前に色が付きます。Switch につないでいなくても表示されるので、割り当ての確認に使えます。

### ゲームパッドを使う (Xbox 系、DualSense、DUALSHOCK 4)

PC につなぐだけで使えます。つながると画面の上に `ゲームパッド: DualSense` のように名前が出て、
表のゲームパッドの列がそのパッドの割り当てに切り替わります (列の見出しがパッドの名前になります)。

![DualSense をつないだときの画面](docs/gui-dualsense.png)

- **Xbox 系 (XInput 対応) のパッド** と **DualSense / DualSense Edge / DUALSHOCK 4** には既定の割り当てがあります。
  どちらも「位置が同じボタン」に割り当ててあります (DualSense なら ○ = A、× = B、△ = X、□ = Y、
  クリエイト = －、OPTIONS = ＋、PS = HOME、タッチパッドの押し込み = キャプチャー)。
- **DualSense と DUALSHOCK 4 は USB ケーブルでつなぐのがおすすめです。** PC の Bluetooth でつないだ場合、
  Steam などがコントローラーを専用のモードに切り替えると、このツールからは入力が読めなくなることがあります
  (名前は出るのにボタンが反応しない状態)。そのときは USB でつなぐか、Steam を終了してつなぎ直してください。
- Xbox 系のパッドと DualSense を両方つないでいるときは、どちらも効きます。表には最後に操作した方の割り当てが出ます。
- それ以外のパッド (XInput に対応しないもの) は、ボタンの並びが機種ごとに違うので、表のマスで割り当て直してください。
- v0.4.0 以前に割り当てを変更して `mapping.txt` ができている場合、DualSense 用の割り当ては入っていません。
  「既定に戻す」を押すと入ります。
- DS4Windows などで DualSense を Xbox 系のパッドに見せている場合、元のパッドと二重に読まれます。
  割り当てを変えているなら、どちらかの列の割り当てを外すか、元のパッドを隠す設定にしてください。

> DualSense の既定の割り当ては、Windows 標準のドライバーでのボタン番号と軸の並びをもとに作ってあり、
> **実物の DualSense ではまだ確認できていません。** 違うボタンが反応する場合は表のマスで割り当て直せます。
> そのときは、どのボタンがどう違ったかを教えてもらえると直せます。

### キーコンフィグ

- 表のマスをクリックしてから、割り当てたいキー (ゲームパッドの列なら、パッドのボタンやスティック) を押します。
  キーボード、Xbox 系のパッド、それ以外のパッド (DualSense など) は別々に割り当てられます。
- 中央の図のボタンをクリックしてから、キーかパッドのボタンを押しても割り当てられます (押した方の列に入ります)。
- 右クリックで割り当てを外します。入力待ちは Esc か、同じマスをもう一度クリックすると取り消せます。
- 「既定に戻す」で最初の割り当てに戻ります。Joy-Con では「横持ち用の既定にする」で、横持ち向けの割り当てになります。
- 「スティックの遊び」は、ゲームパッドのスティックを少し倒しただけでは反応しない範囲です。
- 変更はすぐに `mapping.txt` (Joy-Con は `mapping-joycon-l.txt` / `mapping-joycon-r.txt`) へ保存されます。
  コマンドライン版と同じファイルなので、どちらで変えても両方に効きます。
- Esc と Windows キーは割り当てられません。1 つのキーで複数のボタンを同時押しにしたいときは、
  ファイルを直接編集してください (下の「割り当てを変える」)。

### 見た目とログ

- 左下の「設定」の「配色」で、自動 (Windows の設定に合わせる) / ダーク / ライト を選べます。
- 画面の下の「ログ」を押すと、接続の経過が開きます。閉じている間は、最後の 1 行だけが出ます。

![ライトの配色で、AI からの操作の受け付けとログを開いたところ](docs/gui-light.png)

画面付き版の設定は `gui-settings.txt`、ログは `switch-bt-controller-gui.log` として exe と同じ場所に保存されます
(ログは 8 MB を超えると、古い分を `switch-bt-controller-gui.old.log` に移して書き直します)。
ペアリング情報 (`pairing.txt`) はコマンドライン版と共通です。

## AI や外部ツールから操作する

AI アシスタント (Claude Desktop、Claude Code など) や自作のスクリプトから、接続とボタン操作ができます。
既定ではオフで、画面付き版の左にある **「AI・外部ツールからの操作を受け付ける」** をオンにしている間だけ受け付けます
(待ち受けるのは、この PC の中だけです)。AI が押したボタンは中央の図に光って見え、手元のキーボードやゲームパッドと同時に使えます。

- **MCP サーバー**: AI アプリに `switch-bt-controller.exe mcp` を登録します。
  画面付き版の「MCP の設定をコピー」を押すと、登録用の設定がクリップボードに入ります
- **コマンド**: `switch-bt-controller send "l r; wait 500; a"` で、起動中の画面付き版にスクリプトを送れます
- **ローカル API**: `http://127.0.0.1:39715/` に JSON を送ります (`GET /status`、`POST /press` など)

登録のしかた、操作の一覧、安全のための注意は **[docs/ai.md](docs/ai.md)** にまとめてあります。

> AI は Switch の画面を見られません (このツールが行うのは、入力を送ることだけです)。
> 画面の内容に合わせて操作させるには、キャプチャーボードの映像を AI に見せるなど、別の手段が要ります。

## 使い方 (コマンドライン版)

コマンドプロンプトや PowerShell で、exe のあるフォルダに移動して実行します
(PowerShell では `.\switch-bt-controller.exe` のように先頭に `.\` を付けます)。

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

WinUSB に置き換えたドングルが 1 個だけなら、自動でそれを使います (PC 内蔵の Bluetooth などは無視します)。
置き換えたドングルが複数あるときは `--device 0BDA:8771` のように USB ID で指定してください。

### スリープ中の Switch 2 を起こす (`wake`)

必要なものと注意は、画面付き版の「スリープ中の Switch 2 を起こす」と同じです。先にペアリングを済ませてください。

```
switch-bt-controller wake-setup                      プロコン2 を探して登録する (最初の 1 回だけ)
switch-bt-controller wake-setup 11:22:33:44:55:66    アドレスが分かっているなら、指定して登録する
switch-bt-controller wake                            起こしてから、つなぐ
switch-bt-controller wake --unlock                   つないだあと A を 1 回押して、ロック画面も閉じる
```

- `wake-setup` は、Switch 2 をスリープにしてから実行し、60 秒以内にプロコン2 の HOME ボタンを押してください。
- 登録した内容は exe と同じ場所の `wake-controller.txt` に保存されます (画面付き版と共通)。`wake-setup clear` で消せます。
- 接続待ちのプロンプトでも、`wake` (または `wake unlock`) と入力すると起こせます。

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

### キーボード・ゲームパッドで操作する (操作モード)

接続後に `play` と入力するか、起動時に `--play` を付けると、キーボードと PC につないだゲームパッドの入力が
そのまま Switch に送られます。Esc でコマンド入力に戻ります。

```
switch-bt-controller --play
```

既定の割り当て (Pro Controller のとき):

| Switch 側の操作 | キーボード | ゲームパッド (Xbox 配列) | DualSense / DUALSHOCK 4 |
| --- | --- | --- | --- |
| 左スティック | W A S D | 左スティック (アナログ) | 左スティック (アナログ) |
| 右スティック | 矢印キー | 右スティック (アナログ) | 右スティック (アナログ) |
| A / B / X / Y | L / K / I / J | B / A / Y / X (位置が同じボタン) | ○ / × / △ / □ (位置が同じボタン) |
| 十字ボタン 上 / 下 / 左 / 右 | T / G / F / H | 十字キー | 方向キー |
| L / R | Q / E | LB / RB | L1 / R1 |
| ZL / ZR | Shift / Space | LT / RT | L2 / R2 |
| + / - | Enter / Backspace | Start / Back | OPTIONS / クリエイト (SHARE) |
| スティック押し込み 左 / 右 | C / V | スティック押し込み | L3 / R3 |
| HOME | P または Home | Guide (Xbox ボタン) | PS ボタン |
| キャプチャー | O | (なし) | タッチパッドの押し込み |

- キーボードは、このツールのウィンドウが前面にあるときだけ効きます。ゲームパッドは他のウィンドウが前面でも効きます。
- 日本語入力 (IME) がオンだとキーが届きません。半角英数に切り替えてください。
- ゲームパッドは起動後に抜き差ししても自動で使われます (Xbox 系と、それ以外で、それぞれ最初に見つかった 1 台)。
- XInput 対応のパッド (Xbox コントローラーなど) は上の割り当てですぐ使えます。Xbox 配列は A/B と X/Y の位置が
  Switch と逆なので、既定では「位置が同じボタン」に割り当てています (刻印どおりにしたい場合は下の方法で変更)。
- DualSense / DualSense Edge / DUALSHOCK 4 も上の割り当てですぐ使えます (USB ケーブルでつなぐのがおすすめです。
  理由と注意は「ゲームパッドを使う」を参照)。Xbox 系のパッドと同時につないでいるときは、どちらも効きます。
- それ以外の XInput に対応していないパッドも使えますが、ボタンの並びが機種ごとに違います
  (既定の割り当ては DualSense の並びです)。下の `assign` で割り当ててください。
  XInput パッドがつながっている間は、ソニーと任天堂のパッド以外は読みません (同じパッドを二重に読まないため)。
- Guide ボタンは Windows の Xbox Game Bar にも反応されることがあります。気になる場合は別のボタンに割り当ててください。
- Joy-Con を横持ち (1 本) で使うときは `--sideways` を付けると、スティックの向きとボタンの役割を 90 度回した割り当てになります。
  付けないときは縦持ち向けで、ゲームパッドは Joy-Con (L) なら左半分、Joy-Con (R) なら右半分だけを使います。

#### 割り当てを変える

**押して選ぶ (おすすめ)**: 操作ごとに、使いたいキーやパッドのボタン・スティックを 1 つ入力します。Esc でその操作は変えずに次へ進みます。

```
switch-bt-controller assign              全部の操作を順に
switch-bt-controller assign a b home     A・B・HOME だけ
switch-bt-controller assign lstick-up    左スティックの上方向
```

結果は exe と同じ場所の `mapping.txt` (Joy-Con は `mapping-joycon-l.txt` / `mapping-joycon-r.txt`) に保存され、次回から使われます。
キーボード、Xbox 系のパッド、それ以外のパッド (DualSense など) の割り当ては別々に持てます (キーを割り当て直してもパッド側は変わりません)。
接続中のプロンプトでも `assign a` のように同じことができます。ドングルが無くても使えます。

**ファイルを編集する**: `switch-bt-controller map` で今の割り当てを表示します。`mapping.txt` がまだ無ければ既定の内容で作るので、メモ帳などで編集してください。

```
# 入力 = 操作
z = a                      # Z キーで A
x = zl zr                  # 空白で区切ると同時押し
pad:a = a                  # パッドの A を刻印どおり A に
pad:b = b
pad:rstick-up = x          # スティックの方向をボタンに
joy:button3 = y            # XInput 非対応パッドのボタン 3 (DualSense なら ○)
pad-deadzone = 20          # スティックの遊び (%)
```

- 入力の名前は `switch-bt-controller inputs` で実際に押して確かめられます (名前の無いキーは `vkba` のような形で表示されます)。
- 操作は Switch 側のボタン名 (`a` `zl` `home` など) か、`lstick-up` `rstick-left` のようなスティックの方向です。
- ファイルがあるときは、そこに書かれた割り当てだけが有効です (行を消すとその割り当ては無くなります)。
  既定に戻すにはファイルを削除します。別のファイルを使うときは `--map PATH` で指定します。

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
| `wake` / `wake unlock` | スリープ中の Switch 2 を起こしてつなぐ / 起こしたあと A を 1 回押して、ロック画面も閉じる |
| `play` | 操作モードに入る (Esc で戻る) |
| `map` | キーボードとゲームパッドの割り当てを表示 |
| `assign a b` | 割り当てを押して選び直す (省略時は全操作) |
| `inputs` | 押したキーやボタンの名前を表示 (Esc で戻る) |
| `status` | 接続状態を表示 |
| `quit` | 切断して終了 (Ctrl+C でも可) |

標準入力からコマンドを流し込むこともできます (入力が終わると切断して終了します)。

```
type examples\sample.txt | switch-bt-controller
```

### AI や外部ツール向けのコマンド

```
switch-bt-controller serve                  画面無しで起動し、ローカル API からの操作を受け付ける
switch-bt-controller serve wake             同じ。スリープ中の Switch 2 を起こすところから始める
switch-bt-controller mcp                    MCP サーバーとして動く (AI アプリに登録して使う)
switch-bt-controller send "l r; wait 500; a"   起動中の画面付き版か serve に、スクリプトを送る
switch-bt-controller call status            起動中の画面付き版か serve の状態を JSON で表示する
switch-bt-controller call wake              起動中の画面付き版か serve に、Switch 2 を起こしてつながせる
```

`send` と `call` は、画面付き版で「AI・外部ツールからの操作を受け付ける」をオンにしているか、`serve` が動いているときに使えます。
詳しくは [docs/ai.md](docs/ai.md) を参照してください。

### オプション

```
--controller 種類     pro (既定) / joycon-l / joycon-r
--play                認識されたらすぐ操作モードに入る
--map PATH            割り当てファイル (既定: exe と同じ場所の mapping.txt)
--sideways            Joy-Con 横持ち向けの既定の割り当てにする (割り当てファイルが無いとき)
--unlock              wake: つないだあと A を 1 回押して、ロック画面を閉じる
--device VID:PID      使うドングルを指定
--fw PATH             Realtek 用ファームウェアのパス
--fw-config PATH      Realtek 用設定ファイルのパス
--pairing-file PATH   ペアリング情報の保存先
--wake-file PATH      wake-setup で登録したプロコン2 の保存先
--log PATH / --no-log 詳細ログの出力先 / 出力しない
--port N              ローカル API のポート (既定: 39715)
--no-connect          serve: 起動時には接続を始めない (API の connect で始める)
-v, -vv               画面にも詳細を表示
```

## うまくいかないとき

| 症状 | 確認すること |
| --- | --- |
| `Bluetooth USB ドングルが見つかりません` | ドングルが挿さっているか。画面付き版の「再検索」や `list` で出るか |
| `WinUSB に置き換えたドングルがありません` / `…を開けません` / `interface 0 を確保できません` | Zadig で WinUSB に置き換えたか。`list` で `[driver: WinUSB]` か。コマンドライン版と画面付き版を同時に起動していないか |
| 画面付き版が起動しない、画面が真っ白 | グラフィックドライバを更新する。直らなければコマンドライン版を使う (`switch-bt-controller-gui.log` に原因が残ります) |
| 画面付き版でキーボードが効かない | このウィンドウが前面にあるか (または「他のウィンドウが前面でも…」をオン)。中央の図が反応するか |
| AI やコマンドから操作できない (`127.0.0.1:39715 につながりません`) | 画面付き版で「AI・外部ツールからの操作を受け付ける」がオンか。`serve` を使うなら起動したままか |
| 「受付を始められません (ポート 39715)」と出る | 別のプログラム (もう 1 つ起動した画面付き版や `serve`) が同じポートを使っている。片方を終了する |
| DualSense の名前は出るのにボタンが反応しない | PC の Bluetooth でつないでいて、Steam などが専用のモードに切り替えている。USB ケーブルでつなぐか、Steam を終了してつなぎ直す |
| DualSense をつないでも違うボタンが反応する、何も割り当たっていない | `mapping.txt` が前の版のまま。「既定に戻す」を押す。それでも違うときは表のマスで割り当て直す |
| DualSense が PC の Bluetooth に登録できない (つながってもすぐ消える) | このツールとは別の、Windows 側のペアリングの問題。USB ケーブルでつなげば Bluetooth を使わずに済む |
| `ファームウェア … が必要です` | exe と同じ場所に `firmware\rtl8761bu_fw.bin` があるか |
| Switch が見つけてくれない | 「持ちかた/順番を変える」画面を開いたままか。Switch とドングルの距離。USB3 ポートの近くは電波干渉しやすいので延長ケーブルや USB2 ポートを試す |
| 接続されるがすぐ切れる | ログを確認 (下記) |
| PC 内蔵の Bluetooth (マウスやイヤホン) が使えなくなった | ドングルを挿したときに内蔵側が止まったままになっている。PC を再起動するか、デバイス マネージャーで内蔵のアダプターを無効 → 有効にする (上の「セットアップ」の注意を参照) |
| スリープ中の Switch 2 につながらない | 「接続」では起きません。「スリープから起こして接続」(コマンドライン版は `wake`) を使う |
| 登録するプロコン2 が見つからない | Switch 2 をスリープにしてから探しているか (つながっている間は見つかりません)。プロコン2 をドングルに近づけて、もう一度 HOME を押す |
| 「起動信号に Switch が反応しませんでした」と出て、起きない | ドングルを Switch 2 に近づける。登録したのが、その Switch 2 に登録してあるプロコン2 か |
| `ドングルを元のアドレスに戻せたことを確かめられません` | ドングルを抜いて、挿し直す (挿し直せば元に戻ります) |
| 再接続できない | 「ペアリングし直す」(コマンドライン版は `switch-bt-controller pair`) でペアリングし直す |

毎回の実行内容は exe と同じ場所の **`switch-bt-controller-gui.log`** (コマンドライン版は **`switch-bt-controller.log`**) に、
HCI パケット単位で記録されます (リンクキーは伏せてあります)。不具合の調査にはこのファイルが一番役に立ちます。
Switch やコントローラーの Bluetooth アドレスは入っているので、人に見せるときは伏せてください。

## 制限事項

- 実機で確かめてあるのは、TP-Link UB500 と Switch 2 の組み合わせだけです (上記)。
- スリープから起こせるのは Switch 2 だけです。RTL8761B 系のドングルと、その Switch 2 に登録してあるプロコン2 が要ります。
  何時間もスリープしたあとに起きるか、Joy-Con 2 の信号でも起きるかは、確かめていません。
- 1 プロセスでエミュレートするのは 1 台です (Pro Controller か Joy-Con 1 本)。
- ジャイロ (6 軸センサー) は静止状態の固定値を返します。モーション操作はできません。
- 振動、NFC (amiibo)、IR カメラには対応していません。
- キーボード入力は Windows でのみ動きます (コマンドライン版の操作モードはコンソール、画面付き版はキーの状態を直接読みます)。
  マウスの割り当てはできません。読むパッドは、Xbox 系が 1 台と、それ以外が 1 台までです。
- DualSense / DUALSHOCK 4 は Windows 標準のドライバー越しに読みます。タッチパッドの位置、ジャイロ、振動、
  アダプティブトリガーは使えません。Bluetooth でつないで専用のモードに切り替わった状態は読めません (USB なら読めます)。
- 画面付き版の描画には Direct3D 12 を使います。
- AI や外部ツール向けの入口に、パスワードなどの認証はありません。受け付けている間は、この PC で動くプログラムなら
  どれでも操作できます (待ち受けるのは 127.0.0.1 だけで、既定ではオフです)。

## 仕組み

```
Switch  <== Bluetooth Classic ==>  USB ドングル  <== WinUSB (HCI over USB) ==>  このツール
```

| ファイル | 内容 |
| --- | --- |
| `src/engine.rs` | 接続を保つ本体 (ペアリング・再接続・入力レポートの送信)。コマンドライン版と画面付き版が共有 |
| `src/service.rs` | 接続、ドングルの選択、割り当て、スクリプトの実行をまとめた共通部品。画面付き版と AI 向けの入口が同じものを使う |
| `src/session.rs` / `src/mixer.rs` | 接続スレッドと、入力スレッド (キーボード、ゲームパッド、AI からの入力を重ねて Switch へ送る) |
| `src/api.rs` / `src/http.rs` / `src/mcp.rs` | AI や外部ツール向けの入口。操作の定義、ローカル API (127.0.0.1 のみ)、MCP サーバー |
| `src/usb.rs` | [nusb](https://crates.io/crates/nusb) による HCI over USB トランスポート (コマンド=control、イベント=interrupt、ACL=bulk) |
| `src/wake.rs` | スリープ中の Switch 2 を起こす信号の送信、まねるコントローラーの検索、ドングルのアドレスを元に戻す処理 |
| `src/setup.rs` | ドングルの初期化。デバイス名 (`Pro Controller` / `Joy-Con (L)` / `Joy-Con (R)`) とデバイスクラス `0x002508` (ゲームパッド) を設定 |
| `src/realtek.rs` | RTL8761B のファームウェアパッチ読み込み (Linux の btrtl と同じ手順) |
| `src/host.rs` | ACL 接続、SSP (Just Works) ペアリング、L2CAP シグナリング、PSM 1 / 0x11 / 0x13 |
| `src/sdp.rs` | SDP サーバー (HID レコードと PnP 情報レコード) |
| `src/procon.rs` | コントローラーの種類ごとの違い、サブコマンド応答、SPI フラッシュ内容、入力レポート |
| `src/console.rs` | 操作コマンドの解釈と実行 |
| `src/mapping.rs` | キーボード・ゲームパッドの入力と Switch 側の操作の割り当て (割り当てファイルの読み書き) |
| `src/gamepad.rs` | PC につないだゲームパッドの読み取り (XInput、非対応パッドは winmm のジョイスティック API) |
| `src/play.rs` | 操作モード、入力名の確認、押して選ぶ割り当て (キーはコンソールのキーイベントで取得) |
| `src/storage.rs` | ペアリング情報の保存 |
| `src/gui/` | 画面付き版 ([egui](https://github.com/emilk/egui) / eframe)。`app.rs` が画面、`theme.rs` が配色と部品、`pad_view.rs` がコントローラーの図、`fonts.rs` がフォントの読み込み |
| `src/tests.rs` / `src/wake_tests.rs` | 模擬コントローラー + 模擬 Switch を相手にした結合テスト |

接続の流れ:

- **ペアリング時**: ドングルを検出可能にして待つ → Switch が ACL 接続 → SSP でリンクキー生成 →
  Switch が L2CAP の PSM 0x11 (HID Control) と 0x13 (HID Interrupt) を開く →
  サブコマンド (デバイス情報、SPI 読み出し、レポートモード、プレイヤーランプ等) に応答 → 15ms ごとに入力レポート 0x30 を送信
- **再接続時**: こちらから Switch を呼び出し → 保存済みリンクキーで認証・暗号化 → こちらから PSM 0x11, 0x13 を開く → 以下同じ
- **スリープから起こすとき**: ファームウェアを捨てて (0xFC66)、プロコン2 のアドレスを付けて書き込み直す →
  Bluetooth LE で「HOME が押された」広告を送る (最長 5 秒) → Switch 2 が LE で接続してきたら 1 秒後に止める →
  ファームウェアをもう一度捨てて元のアドレスに戻す → いつもどおり初期化して、再接続と同じ手順でつなぐ

## ビルド

```
cargo build --release
cargo test
```

`switch-bt-controller` (コマンドライン版) と `switch-bt-controller-gui` (画面付き版) の 2 つができます。Rust 1.95 以降が必要です。
コマンドライン版だけでよければ `cargo build --release --no-default-features` で、画面まわりの依存を省けます。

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
- Linux カーネルの `drivers/bluetooth/btrtl.c` (Realtek ファームウェアの読み込みと、捨てる手順)
- [radxa/rtkbt](https://github.com/radxa/rtkbt) (Realtek の設定データで、アドレスを変える項目)
- [espp の switch2_pro](https://components.espressif.com/components/espp/switch2_pro) と
  [tv/switch2-wake-up](https://github.com/tv/switch2-wake-up) (Switch 2 を起こす信号)

配布物の `firmware` フォルダにある `rtl8761bu_fw.bin` / `rtl8761bu_config.bin` は
[linux-firmware](https://gitlab.com/kernel-firmware/linux-firmware) から取得した Realtek のファームウェアで、
同梱の `LICENCE.rtlwifi-firmware.txt` の条件で再配布されています (このリポジトリには含めていません)。

Nintendo Switch は任天堂の商標です。このツールは任天堂とは無関係の非公式ソフトウェアです。
