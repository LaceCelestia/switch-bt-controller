// MCP の公式クライアント (TypeScript SDK) から、このツールの MCP サーバーを一通り操作して確かめる。
//
// AI アプリは公式の SDK でサーバーと話すので、自前のテストだけでは見つからない食い違い
// (結果に必要な項目が足りない、など) をここで見つける。ドングルは使わず、模擬の接続を相手にする。
//
// 使い方 (リポジトリの直下で):
//   npm install --no-save --no-package-lock --ignore-scripts @modelcontextprotocol/client@2.6.0 @modelcontextprotocol/sdk@1.32.3
//   node scripts/mcp-interop.mjs target/release/switch-bt-controller.exe
//
// 確かめる組み合わせ:
//   - SDK 1 系 (initialize で始める従来の方式)
//   - SDK 2 系の legacy (従来の方式)、auto (server/discover で確かめてから決める)、
//     pin (2026-07-28 の方式だけを使う)
//   - 起動中の serve (画面付き版で「AI・外部ツールからの操作を受け付ける」をオンにしたのと同じ) を
//     通して操作する形

import { spawn } from 'node:child_process';
import net from 'node:net';
import path from 'node:path';

import { Client as ClientV2 } from '@modelcontextprotocol/client';
import { StdioClientTransport as StdioV2 } from '@modelcontextprotocol/client/stdio';
import { Client as ClientV1 } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport as StdioV1 } from '@modelcontextprotocol/sdk/client/stdio.js';

const TOOLS = 'status connect wake disconnect press hold release stick run_script stop';
const MODERN = '2026-07-28';

const exe = path.resolve(process.argv[2] ?? '');
if (!process.argv[2]) {
  console.error('使い方: node scripts/mcp-interop.mjs <switch-bt-controller の実行ファイル>');
  process.exit(2);
}

function freePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

function check(condition, message) {
  if (!condition) throw new Error(message);
}

/** つないで、道具の一覧を確かめ、全部の道具を呼ぶ。 */
async function exercise(label, client, transport, expectVersion) {
  await client.connect(transport);
  try {
    const server = client.getServerVersion();
    check(server?.name === 'switch-bt-controller', `サーバーの名前が違います: ${JSON.stringify(server)}`);
    const version = client.getNegotiatedProtocolVersion?.();
    if (expectVersion) check(version === expectVersion, `プロトコルの版が ${version} です (${expectVersion} のはず)`);

    const { tools } = await client.listTools();
    check(tools.map((t) => t.name).join(' ') === TOOLS, `道具の一覧が違います: ${tools.map((t) => t.name)}`);

    const call = async (name, args, expectError = false) => {
      const result = await client.callTool({ name, arguments: args });
      const text = (result.content ?? []).map((c) => c.text ?? '').join(' ');
      check(Boolean(result.isError) === expectError, `${name} の結果が想定と違います: ${text}`);
      return text;
    };
    check((await call('status', {})).includes('"state": "idle"'), '最初は未接続のはずです');
    check((await call('connect', { wait_seconds: 20 })).includes('"state": "ready"'), '接続できません');
    await call('press', { buttons: ['a'], duration_ms: 50 });
    await call('hold', { buttons: ['zl'] });
    await call('stick', { stick: 'l', direction: 'up', duration_ms: 50 });
    await call('release', {});
    await call('run_script', { script: 'a 10ms; wait 5' });
    await call('stop', {});
    // 引数の間違いは、AI が直せるように道具の結果として返る
    check((await call('press', { buttons: ['q'] }, true)).includes('q'), '間違いの説明がありません');
    check((await call('disconnect', {})).includes('"state": "idle"'), '切断できません');
    // ペアリングもコントローラーの登録もしていないので、起こすのは断られて、何をすればよいかが返る
    check((await call('wake', { wait_seconds: 5 }, true)).includes('ペアリング'), '起こせない理由がありません');
    console.log(`ok: ${label} (${version ?? '版は不明'})`);
  } finally {
    await client.close();
  }
}

const info = { name: 'mcp-interop', version: '1.0.0' };
/** 自分で模擬の接続を持つサーバー。起動中の本物には触らないよう、空いているポートを指定する。 */
const standalone = async () => ({
  command: exe,
  args: ['mcp', '--fake-engine', '--no-log', '--port', String(await freePort())],
});

const cases = [
  ['SDK 1 系', async () => exercise('SDK 1 系', new ClientV1(info), new StdioV1(await standalone()))],
  ...[
    ['legacy', 'legacy', undefined],
    ['auto', 'auto', MODERN],
    [`pin ${MODERN}`, { pin: MODERN }, MODERN],
  ].map(([name, mode, version]) => [
    `SDK 2 系 ${name}`,
    async () =>
      exercise(
        `SDK 2 系 ${name}`,
        new ClientV2(info, { versionNegotiation: { mode } }),
        new StdioV2(await standalone()),
        version,
      ),
  ]),
  [
    'serve を通す',
    async () => {
      const port = await freePort();
      const serve = spawn(exe, ['serve', '--fake-engine', '--no-connect', '--no-log', '--port', String(port)], {
        stdio: 'ignore',
      });
      try {
        const status = async () => (await fetch(`http://127.0.0.1:${port}/status`)).json();
        for (let i = 0; ; i++) {
          try {
            await status();
            break;
          } catch (e) {
            check(i < 100, `serve が始まりません: ${e}`);
            await new Promise((r) => setTimeout(r, 100));
          }
        }
        // こちらには --fake-engine を付けない。serve を通せなければ、ドングルを探して失敗する
        const transport = new StdioV2({ command: exe, args: ['mcp', '--no-log', '--port', String(port)] });
        const client = new ClientV2(info, { versionNegotiation: { mode: 'auto' } });
        await client.connect(transport);
        try {
          const result = await client.callTool({ name: 'connect', arguments: { wait_seconds: 20 } });
          check(!result.isError, `serve を通した connect が失敗しました: ${result.content?.[0]?.text}`);
          // 接続したのは serve の側であること
          const seen = await status();
          check(seen.connected === true, `serve の側が接続していません: ${JSON.stringify(seen).slice(0, 200)}`);
          await client.callTool({ name: 'disconnect', arguments: {} });
        } finally {
          await client.close();
        }
        console.log('ok: serve を通す');
      } finally {
        serve.kill();
      }
    },
  ],
];

let failed = 0;
for (const [label, run] of cases) {
  try {
    await run();
  } catch (e) {
    failed += 1;
    console.error(`NG: ${label}: ${e?.message ?? e}`);
  }
}
if (failed > 0) {
  console.error(`${failed} 件の組み合わせで失敗しました`);
  process.exit(1);
}
console.log('公式の MCP クライアントからの操作を確かめました');
