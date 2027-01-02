import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const script = readFileSync(new URL('../ui/app.js', import.meta.url), 'utf8');
const idle = { running: false, phase: 'idle' };
const active = { running: true, phase: 'extensions', percent: 32, message: 'demo.apk (1.5 MiB)' };

async function consolePage() {
    const fields = {};
    const timers = new Map();
    const requests = [];
    const answers = [{ ok: true, signing: {}, settings: {}, sync: idle, apk: { bake: idle } }];
    const window = { location: { pathname: '/ui/index.cgi' }, addEventListener() {} };
    const document = {
        getElementById(id) { return fields[id] ??= { style: {}, value: '' }; },
        addEventListener() {}, querySelectorAll() { return []; }
    };
    const flush = () => new Promise(resolve => setImmediate(resolve));
    vm.runInNewContext(script, {
        document, window, setTimeout(fn, ms) { timers.set(fn, ms); return fn; },
        clearTimeout(fn) { timers.delete(fn); },
        async fetch(url, options) {
            requests.push({ url, options });
            const body = answers.shift();
            return { status: body.status || 200, json: async () => body };
        }
    });
    await flush();
    const poll = () => [...timers.keys()].find(fn => fn.name === 'pollProgress');
    return {
        fields, requests, delay: () => timers.get(poll()),
        async run(action, result) {
            answers.push(result);
            if (action === 'poll') {
                const tick = poll();
                timers.delete(tick);
                tick();
            } else window[action]();
            await flush();
        }
    };
}

test('saving settings while syncing keeps polling and sends the current proxy', async () => {
    const ui = await consolePage();
    ui.fields.proxy_url.value = ' http://localhost:3128 ';
    await ui.run('startSync', { ok: true, sync: active });
    assert.equal(JSON.parse(ui.requests.at(-1).options.body).proxy_url, 'http://localhost:3128');
    assert.match(ui.fields['sync-msg'].textContent, /1.5 MiB/);
    await ui.run('saveConfig', { ok: true, settings: {}, sync: active, bake: idle });
    assert.equal(ui.delay(), 2500);
    await ui.run('poll', { ok: false });
    assert.equal(ui.delay(), 5000);
    await ui.run('poll', { ok: true, sync: active, bake: idle });
    assert.equal(ui.delay(), 2500);
    await ui.run('poll', { ok: true, sync: idle, bake: idle });
    assert.equal(ui.delay(), undefined);
    assert.equal(ui.fields['sync-btn'].disabled, false);
});

test('an expired progress credential retries without overwriting the form', async () => {
    const ui = await consolePage();
    await ui.run('startSync', { ok: true, sync: active, progress_token: 'test-only' });
    ui.fields.host.value = 'edited.example.org';
    await ui.run('poll', { status: 401 });
    assert.equal(ui.delay(), 5000);
    await ui.run('poll', { ok: true, sync: active, bake: idle });
    assert.ok(ui.requests.at(-1).url.endsWith('/api/admin/progress'));
    assert.equal(ui.fields.host.value, 'edited.example.org');
});

test('save refreshes status and the download link without a reload', async () => {
    const ui = await consolePage();
    ui.fields['effective-address'] = {};
    const status = { public_page: 'https://new.example.org/', api_base: 'https://new.example.org/tv/',
        apk_bake_url: 'https://pinned.example.org/tv/', listen: '0.0.0.0:20270', reload_pending: true };
    await ui.run('saveConfig', { ok: true, status, settings: { public_base_url: status.api_base,
        apk_bake_url: status.apk_bake_url }, sync: idle, bake: idle });
    assert.equal(ui.fields['public-page-link'].href, status.public_page);
    assert.match(ui.fields['status-table'].innerHTML, /new[.]example[.]org/);
    assert.match(ui.fields['effective-address'].textContent, /pinned[.]example[.]org/);
    assert.match(ui.fields['effective-address'].textContent, /热加载/);
    assert.match(ui.fields['effective-address'].textContent, /优先/);
});

test('a save switches the displayed source and removes stale local downloads', async () => {
    const ui = await consolePage();
    const external_resource_url = 'https://files.example.org/';
    const backup_api = 'https://second.example.org/tv/';
    await ui.run('saveConfig', { ok: true, settings: { external_resource_url }, signing: {},
        status: { external_resource_url, backup_api, api_base: 'https://first.example.org/tv/' },
        apk: { tv: { external: true }, phone: { external: true } }, sync: idle, bake: idle });
    assert.match(ui.fields['status-table'].innerHTML, /仅外部资源/);
    assert.match(ui.fields['effective-address'].textContent, /second[.]example[.]org/);
    assert.match(ui.fields['download-apk-tv'].textContent, /外部/);
    assert.match(ui.fields['bake-msg'].textContent, /仅分发外部/);
    await ui.run('saveConfig', { ok: true, settings: {}, signing: {}, status: {},
        apk: { tv: { ready: false }, phone: { ready: false } }, sync: idle, bake: idle });
    assert.equal(ui.fields['download-apk-tv'].style.display, 'none');
    assert.equal(ui.fields['download-apk-phone'].style.display, 'none');
    assert.doesNotMatch(ui.fields['status-table'].innerHTML, /仅外部资源/);
});

test('APK tab saves the download directory and reports missing files individually', async () => {
    const html = readFileSync(new URL('../ui/index.html', import.meta.url), 'utf8');
    const tab = html.split('id="tab-apk"')[1].split('</section>')[0];
    assert.match(tab, /onclick="saveConfig\(\)"/);
    assert.match(tab, /onclick="testApkDirectory\(\)"/);
    const ui = await consolePage();
    const apk_download_base_url = 'https://files.example.org/apk';
    ui.fields.apk_download_base_url.value = ' ' + apk_download_base_url + ' ';
    await ui.run('saveConfig', {ok: true, settings: {apk_download_base_url}, sync: idle, bake: idle});
    assert.equal(JSON.parse(ui.requests.at(-1).options.body).apk_download_base_url, apk_download_base_url);
    await ui.run('testApkDirectory', {ok:false, tv:true, phone:false});
    assert.match(ui.requests.at(-1).url, /\/api\/admin\/apk\/test$/);
    assert.match(ui.fields['apk-directory-result'].textContent, /gentv-tv.apk 可读取.*gentv-phone.apk 缺失/);
});
