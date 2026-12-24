# AI や外部ツールから操作する

v0.5.0 から、AI アシスタント (Claude Desktop、Claude Code など) や自作のスクリプトから、
Switch への接続とボタン操作ができます。入口は 3 つあり、どれを使っても同じ操作 (`status` `connect` `press` など) を呼べます。

| 入口 | 向いている相手 | 使い方 |
| --- | --- | --- |
| **MCP サーバー** | MCP に対応した AI アプリ (Claude Desktop、Claude Code など) | AI アプリに `switch-bt-controller.exe mcp` を登録する |
| **コマンド** | コマンドを実行できる AI、バッチファイル | `switch-bt-controller send "l r; wait 500; a"` |
| **ローカル API (HTTP)** | スクリプト、自作のツール | `http://127.0.0.1:39715/` に JSON を送る |

> **AI は Switch の画面を見られません。** このツールが行うのは、入力を Switch へ送ることだけです。
> 画面の内容に合わせて操作させたいときは、キャプチャーボードの映像を AI に見せるなど、別の手段と組み合わせてください。
>
> 実機で確かめてあるのは、TP-Link UB500 と Switch 2 の組み合わせでの接続とボタン操作です (README の「状態」を参照)。
> MCP サーバーは、AI アプリが使う公式の MCP クライアント (TypeScript SDK の 1.32.3 と 2.6.0) を模擬の接続につないで、
> 従来の方式と 2026-07-28 の方式の両方で確かめています (`scripts/mcp-interop.mjs`)。
> Claude Desktop などの AI アプリそのものからの操作は、まだ確かめていません。

## 受付をオンにする

AI や外部ツールからの操作は、**既定ではオフ** です。次のどちらかで受け付けを始めます。

- **画面付き版**: 左側の「AI 連携」にある **「AI・外部ツールからの操作を受け付ける」** をオンにします。
  オンの間は `http://127.0.0.1:39715` のようにアドレスが表示され、最後に受けた操作と回数もそこに出ます。
  手元のキーボードやゲームパッドと、AI からの入力は重ねて送られるので、AI に操作させながら自分でも操作できます。
- **画面無し**: 別のウィンドウで次を実行したままにします (Ctrl+C で終了)。

  ```
  switch-bt-controller serve                 起動してすぐ接続を始める
  switch-bt-controller serve pair            ペアリングし直すところから始める
  switch-bt-controller serve wake            スリープ中の Switch 2 を起こすところから始める
  switch-bt-controller serve --no-connect    接続は始めず、connect が呼ばれるのを待つ
  ```

MCP サーバー (`mcp`) だけは、受け付けをオンにしていなくても使えます (下の「MCP サーバー」を参照)。

## MCP サーバー (Claude Desktop、Claude Code など)

`switch-bt-controller.exe mcp` は、標準入出力で話す MCP サーバーです。AI アプリが必要なときに自動で起動します。

- 画面付き版 (または `serve`) が受け付けをオンにして動いていれば、**そちらを通して操作します**。
  AI が押したボタンが画面の図に光って見えるので、何をしているかを目で追えます。
- 動いていなければ、MCP サーバー自身がドングルを開いて接続します (画面は出ません)。
- 画面付き版が受け付けをオフのまま接続していると、ドングルを取り合って接続に失敗します。
  その場合は、画面付き版で受け付けをオンにしてください。

### 登録のしかた

画面付き版の「AI 連携」にある **「MCP の設定をコピー」** を押すと、次の形の設定がクリップボードに入ります
(パスは、実際に exe を置いた場所になります)。

```json
{
  "mcpServers": {
    "switch-bt-controller": {
      "command": "D:\\Application\\switch-bt-controller-v0.6.0-win64\\switch-bt-controller.exe",
      "args": ["mcp"]
    }
  }
}
```

**Claude Desktop**: メニューの「Settings...」→「Developer」→「Edit Config」で `claude_desktop_config.json`
(`%APPDATA%\Claude\claude_desktop_config.json`) を開き、上の内容を書いて保存してから、Claude Desktop を終了して起動し直します。
すでに他の MCP サーバーを登録している場合は、`"mcpServers"` の中に `"switch-bt-controller": { ... }` の部分だけを足してください
([公式の手順](https://modelcontextprotocol.io/docs/develop/connect-local-servers))。

**Claude Code**: 次のコマンドで登録します ([公式の説明](https://code.claude.com/docs/en/mcp))。

```
claude mcp add --transport stdio switch-bt-controller -- "D:\Application\switch-bt-controller-v0.6.0-win64\switch-bt-controller.exe" mcp
```

登録できたかどうかは `claude mcp list` か、Claude Code の中の `/mcp` で確かめられます。
プロジェクトの `.mcp.json` に、上の JSON をそのまま置く方法でも登録できます。

そのほかの AI アプリでも、「コマンド `switch-bt-controller.exe`、引数 `mcp`」の標準入出力 (stdio) のサーバーとして登録すれば使えます。
対応している MCP の版は 2026-07-28 と、それ以前の版 (2025-11-25 など、`initialize` で始める方式) です。

登録したら、AI に「Switch の状態を確かめて」「A ボタンを押して」のように頼めます。

### ツールの一覧

| ツール | 内容 |
| --- | --- |
| `status` | 接続の状態、次にやること (`next_step`)、今 Switch へ送っている入力、使えるボタンの名前を返す。最初に呼ぶ |
| `connect` | 接続を始め、認識されるまで待つ。`mode`: `auto` (既定) / `pair` (ペアリングし直す)、`wait_seconds`: 待つ長さ (既定 20) |
| `wake` | スリープ中の Switch 2 を起こして、認識されるまで待つ (下の「スリープ中の Switch 2 を起こす」を参照)。`unlock`: `true` にすると、起きたあと A を 1 回押してロック画面を閉じる、`wait_seconds`: 待つ長さ (既定 40) |
| `disconnect` | 切断する |
| `press` | ボタンを押して離す。`buttons`: `["a"]` や `["l", "r"]` (同時押し)、`duration_ms`: 押している長さ (既定 100) |
| `hold` | ボタンを押しっぱなしにする |
| `release` | ボタンを離す。`buttons` を省略すると全部離し、スティックも中心に戻す |
| `stick` | スティックを倒す。`stick`: `l` / `r`、`direction`: `up` `down` `left` `right` `center`、または `x` `y` (-100..100、右と上が正)、`duration_ms`: 倒している長さ (省略すると倒したまま) |
| `run_script` | スクリプトをまとめて実行する (下の「スクリプト」を参照)。タイミングが大事な操作はこれで 1 回にまとめる |
| `stop` | 実行中のスクリプトを止めて、AI が押していた入力をすべて離す |

MCP サーバーのログは、exe と同じ場所の `switch-bt-controller-mcp.log` に残ります。

## コマンドから操作する

受け付けをオンにした画面付き版か `serve` が動いている状態で、別のウィンドウから実行します。

```
switch-bt-controller send "l r; wait 500; a"          スクリプトを送って、終わるまで待つ
type examples\sample.txt | switch-bt-controller send   ファイルの内容を送る
switch-bt-controller call status                       状態を JSON で表示する
switch-bt-controller call connect wait_ms=30000        接続して、認識されるまで最大 30 秒待つ
switch-bt-controller call wake unlock=true wait_ms=40000   スリープ中の Switch 2 を起こして、ロック画面も閉じる
switch-bt-controller call press buttons=a duration_ms=500
switch-bt-controller call stick stick=l direction=up duration_ms=1000
switch-bt-controller call help                         使い方の説明を表示する
```

- `call` は応答の JSON をそのまま表示します。失敗したときは終了コードが 1 になります。
- 引数は `名前=値` の形で並べます。同時押しは `buttons=l+r` のように `+` でつなぎます。
- ポートを変えているときは `--port 番号` を付けます。

## ローカル API (HTTP)

`http://127.0.0.1:39715/` で待ち受けます。状態は `GET /status`、それ以外の操作は `POST /<操作>` に JSON の引数を送ります
(引数が無ければ本文は空で構いません)。`GET /help` で使い方の説明が読めます。

コマンドプロンプト (cmd) の例:

```
curl -s http://127.0.0.1:39715/status
curl -s -X POST http://127.0.0.1:39715/connect -d "{\"wait_ms\": 30000}"
curl -s -X POST http://127.0.0.1:39715/press -d "{\"buttons\": \"a\"}"
curl -s -X POST http://127.0.0.1:39715/run -d "{\"script\": \"l r; wait 500; a\"}"
```

PowerShell の例:

```powershell
Invoke-RestMethod http://127.0.0.1:39715/status
Invoke-RestMethod -Method Post http://127.0.0.1:39715/press -Body '{"buttons": ["l", "r"], "duration_ms": 300}'
```

| 操作 | 引数 | 内容 |
| --- | --- | --- |
| `status` | (なし) | 今の状態と、次にやること |
| `connect` | `mode`: `auto` (既定) / `pair`、`wait_ms`: 認識されるまで待つ長さ | 接続を始める |
| `wake` | `unlock`: `true` にすると、起きたあと A を 1 回押してロック画面を閉じる、`wait_ms`: `connect` と同じ | スリープ中の Switch 2 を起こして、接続する |
| `disconnect` | (なし) | 切断する |
| `press` | `buttons`: `"a"` や `["l", "r"]`、`duration_ms` (既定 100) | 押して離す。終わってから応答が返る |
| `hold` | `buttons` | 押しっぱなしにする |
| `release` | `buttons` (省略すると全部) | 離す |
| `stick` | `stick`: `"l"` / `"r"`、`direction` または `x` `y`、`duration_ms` | スティックを倒す |
| `run` | `script`、`wait`: `false` にすると終わるのを待たずに返る | スクリプトを実行する |
| `stop` | (なし) | 実行中のスクリプトを止めて、全部離す |
| `help` | (なし) | 使い方の説明 |

応答は JSON です。成功すると `"ok": true` に続けて結果の項目 (`message` や、`status` と同じ項目) が並びます。
失敗すると `{"ok": false, "error": {"code": "...", "message": "理由"}}` が返り、HTTP のステータスも 200 以外になります
(`bad_request`: 引数やスクリプトの間違い、`unknown_method`: 無い操作、`failed`: 今は実行できない、`refused`: 断った要求)。

`status` の主な項目:

| 項目 | 内容 |
| --- | --- |
| `state` | `idle` (未接続) / `starting` / `waking` (Switch 2 を起こしている) / `searching` (まねるプロコン2 を探している) / `pairing` (Switch からの接続待ち) / `connecting` / `handshake` / `ready` (操作できる) / `stopping` |
| `connected` | 操作できる状態なら `true` |
| `next_step` | 次にやることの案内 (人の手が必要なことも、ここに書かれます) |
| `registering` | Switch が「持ちかた/順番を変える」の画面にいる間は `true` |
| `refused` | つながった直後に Switch 側から切られることが続いていれば `true`。ほかのコントローラー (プロコン2 など) がつながっていると起きることがある |
| `controller` | `pro` / `joycon-l` / `joycon-r` |
| `buttons` | 今のコントローラーで使えるボタンの名前 |
| `input` | 今 Switch へ送っている入力 (手元の入力と API からの入力を合わせたもの) |
| `held_by_api` | そのうち、API から押しているもの |
| `script_running` | スクリプトを実行中なら `true` |
| `wake` | スリープから起こす機能。`available`: 使えるなら `true`、`controller`: 登録してあるコントローラーの種類、`result`: 今の接続の前に起こしたときの Switch 2 の反応 (`answered` / `no_answer`。起こしていなければ `null`) |
| `dongle` | 選ばれているドングルと、見つかったドングルの一覧 |

## スクリプト

`send`、`run` (MCP では `run_script`) に渡すスクリプトは、コマンドライン版の操作コマンドと同じ書き方です。
`;` か改行で区切って順に実行します。

| 書き方 | 動作 |
| --- | --- |
| `a` | A を 0.1 秒押して離し、0.1 秒待つ |
| `l r` | 同時押し |
| `a 2000ms` | 2 秒押し続ける |
| `hold zl` / `release zl` / `release` | 押しっぱなし / 離す / 全部離す |
| `stick l up` / `stick l center` | 左スティックを上に倒したままにする / 中心に戻す |
| `stick r -50 100 500ms` | 右スティックを X=-50、Y=100 に 0.5 秒倒して、中心に戻す |
| `wait 500` | 0.5 秒待つ |
| `waitready` | Switch に認識されるまで待つ |
| `repeat 10 a; wait 200` | 行の残りを 10 回繰り返す |

ボタンの名前: `a` `b` `x` `y` `l` `r` `zl` `zr` `plus` `minus` `home` `capture` `up` `down` `left` `right` `lstick` `rstick`
(Joy-Con では、その Joy-Con にあるボタンと `sl` `sr`)。

## 流れの例 (初めてつなぐとき)

1. 人が Switch の HOME メニューで「コントローラー」→「持ちかた/順番を変える」を開く
2. `connect` を呼ぶ (`wait_ms` を付けると、認識されるまで待ってから返る)
3. `status` の `state` が `ready`、`registering` が `true` になったら、`press` で `l` と `r` を同時に押し、続けて `a` を押す
4. あとは `press` `stick` `run` で操作する
5. 終わったら `disconnect` (つないだままでも構いません)

どの段階でも、`status` の `next_step` に次にやることが書いてあります。

## スリープ中の Switch 2 を起こす

`connect` では、スリープ中の Switch 2 は起きません。代わりに `wake` を呼ぶと、起こしてからつなぎます。

1. 最初に 1 回だけ、人がプロコン2 を登録しておきます (画面付き版の「スリープから起こす」か、`switch-bt-controller wake-setup`。
   手順、必要なもの、注意は README の「スリープ中の Switch 2 を起こす」にあります)。
   登録が済むと、`status` の `wake.available` が `true` になります
2. `wake` を呼びます (`wait_ms` は 40000 くらいにしておくと、つながるまで待ってから返ります)
3. `state` が `ready` になったら、`press` `stick` `run` で操作します

- 起きたあとは、ロック画面が出ていることがあります。`unlock` を `true` にすると、つながった 2 秒後に A を 1 回だけ押して閉じます。
  Switch 2 が信号に反応しなかったとき (`wake.result` が `no_answer`。もう起きていたときなど) は、A がゲームに届かないように押しません。
- もうつながっているときに呼んでも、何も起きません。
- 応答にもツールの説明にも、機器の Bluetooth アドレスは出ません。

## 安全のための仕組みと注意

- 待ち受けるのは **この PC の中 (127.0.0.1) だけ** です。LAN やインターネットからはつながりません。
- 画面付き版では、スイッチをオンにしている間だけ受け付けます。オフにすると、API から押していた入力はすべて離されます。
- ブラウザーで開いた Web ページからの要求 (`Origin` ヘッダーが付いたもの) と、`Host` が `127.0.0.1` / `localhost` 以外の要求は断ります。
- パスワードなどの認証はありません。受け付けている間は、**この PC で動くプログラムならどれでも操作できます。**
  使わないときはオフにしておいてください。
- AI に任せるときは、購入や削除など取り消せない操作の画面で目を離さないでください。
  `stop` (または画面付き版の「切断」) でいつでも止められます。
