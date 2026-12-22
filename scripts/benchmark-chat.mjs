#!/usr/bin/env node
// Opens many assistant chats within 2 seconds in the demo shop and measures how long each customer waits
// for the first word, first with PHP answering and then with Rust. The model is the demo's
// stand-in, so every answer takes the same time and costs nothing.
//
//   cd examples && FPM_WORKERS=100 TOKEN_DELAY_MS=250 docker compose up --detach --wait
//   node ../scripts/benchmark-chat.mjs          # CHATS="10 50 200" APPS="php rust" LIMIT_SECONDS=60
//
// Both containers get the same CPU and memory (CPUS, MEMORY) through `docker update`, and restart
// first, so the memory column starts from a fresh process.
import { execFile, execFileSync } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { promisify } from 'node:util';

const base = `http://127.0.0.1:${process.env.SHOP_PORT ?? 8080}`;
const apps = (process.env.APPS ?? 'php rust').split(' ');
const sizes = (process.env.CHATS ?? '10 50 200').split(' ').map(Number);
const limit = Number(process.env.LIMIT_SECONDS ?? 60) * 1000;
const cpus = process.env.CPUS ?? '2';
const memory = process.env.MEMORY ?? '512m';

const compose = ['compose', '-f', new URL('../examples/docker-compose.yml', import.meta.url).pathname];
const containers = Object.fromEntries(apps.map((app) => [
    app, execFileSync('docker', [...compose, 'ps', '-q', app], { encoding: 'utf8' }).trim(),
]));

/** Signs the trade buyer in, as a browser would. */
async function signIn() {
    const cookies = new Map();
    const visit = async (path, options = {}) => {
        const response = await fetch(base + path, {
            redirect: 'manual',
            ...options,
            headers: { ...options.headers, cookie: [...cookies].map((pair) => pair.join('=')).join('; ') },
        });
        for (const cookie of response.headers.getSetCookie()) {
            const [name, value] = cookie.split(';')[0].split(/=(.*)/s);
            cookies.set(name, value);
        }
        return { response, body: await response.text() };
    };

    const form = await visit('/login');
    const token = form.body.match(/name="_token" value="([^"]+)"/)[1];
    await visit('/login', {
        method: 'POST',
        body: new URLSearchParams({ _token: token, email: 'buyer@example.com', password: 'oxidize-demo' }),
    });
    const { response, body } = await visit('/assistant');
    if (response.status !== 200) throw new Error('Could not sign in to the demo shop.');

    return {
        cookie: [...cookies].map((pair) => pair.join('=')).join('; '),
        'x-csrf-token': body.match(/data-token="([^"]+)"/)[1],
    };
}

/** One chat: milliseconds to the first word, or null when the answer didn't finish in time. */
async function chat(app, headers) {
    const started = performance.now();
    let firstWord = null;
    let text = '';
    try {
        const response = await fetch(`${base}/assistant/${app}`, {
            method: 'POST',
            headers: { ...headers, accept: 'application/json', 'content-type': 'application/json' },
            body: JSON.stringify({ message: 'Do you have bolts?', fresh: true }),
            signal: AbortSignal.timeout(limit),
        });
        for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
            text += chunk;
            if (firstWord === null && text.includes('"text-delta"')) firstWord = performance.now() - started;
        }
    } catch {
        return null;
    }

    return text.includes('"finish"') && text.includes('[DONE]') ? firstWord : null;
}

const at = (sorted, share) => sorted.length
    ? `${(sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * share))] / 1000).toFixed(2)} s`
    : '-';

for (const app of apps) {
    execFileSync('docker', ['update', '--cpus', cpus, '--memory', memory, '--memory-swap', memory, containers[app]]);
    execFileSync('docker', ['restart', containers[app]]);
}
await sleep(10_000);
const headers = await signIn();
// Warm both apps up...
await Promise.all(apps.flatMap((app) => Array.from({ length: 10 }, () => chat(app, headers))));
console.log(`${cpus} CPUs and ${memory} for each app; a chat counts when its answer ends within ${limit / 1000} s.\n`);
console.log('| Open chats | App | Answered | First word p50 | First word p95 | Memory |');
console.log('| ---: | --- | ---: | ---: | ---: | ---: |');
for (const size of sizes) {
    for (const app of apps) {
        const chats = Array.from({ length: size }, async (_, index) => {
            await sleep(index * 2000 / size);
            return chat(app, headers);
        });
        // While the answers stream...
        await sleep(3000);
        const used = promisify(execFile)('docker', ['stats', '--no-stream', '--format', '{{.MemUsage}}', containers[app]]);
        const words = (await Promise.all(chats)).filter((word) => word !== null).sort((a, b) => a - b);
        const [usage] = (await used).stdout.split(' / ');
        console.log(`| ${size} | ${app === 'php' ? 'PHP' : 'Rust'} | ${words.length} | ${at(words, 0.5)} | ${at(words, 0.95)} | ${usage.trim()} |`);
    }
}
