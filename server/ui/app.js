/* GenTV Server 管理台前端（静态文件，通过 DSM CGI proxy.cgi 访问 Rust 后端 API） */
(function () {
    'use strict';

    // /webman/3rdparty/GenTVServer/index.cgi -> /webman/3rdparty/GenTVServer/
    var BASE = window.location.pathname.replace(/[^/]*$/, '');
    var PROXY = BASE + 'proxy.cgi';

    var cfg = {};
    var progressTimer = null;
    var progressBusy = false;
    var pollBackoff = 1;
    var progressToken = '';
    var toastTimer = null;
    // Progress polls use a short-lived backend token issued after the initial
    // DSM CGI authentication, so proxy.cgi skips authenticate.cgi per tick.
    // That lets us show live 2.5s progress without loading DSM's UI.
    var POLL_INTERVAL = 2500;

    function $(id) { return document.getElementById(id); }

    function api(path, options) {
        return fetch(PROXY + path, options || {});
    }

    function notify(text, kind) {
        var el = $('toast');
        el.textContent = text;
        el.className = 'toast show' + (kind === false ? ' err' : kind === true ? ' ok' : '');
        if (toastTimer) clearTimeout(toastTimer);
        toastTimer = setTimeout(function () { el.className = 'toast'; }, 4200);
    }

    function setConn(ok, text) {
        var el = $('conn-pill');
        el.className = 'pill ' + (ok ? 'ok' : 'err');
        el.innerHTML = '<i></i>' + (text || (ok ? '已连接' : '连接失败'));
    }

    var TABS = {
        server: ['服务器配置', '设置协议、端口、服务器地址与共享资源目录。'],
        sync: ['官方资源同步', '从官方 API 下载壁纸、Gen 扩展、应用图标与更新清单到共享目录。'],
        external: ['外部资源 302', '填写后从外部读取目录并跳转下载，留空使用本地共享目录。'],
        apk: ['APK 生成与签名', '使用本机签名生成电视端与手机端安装包。'],
        status: ['运行状态', '当前服务监听地址、共享目录与资源统计。']
    };

    function switchTab(name) {
        document.querySelectorAll('.nav-item').forEach(function (b) {
            b.classList.toggle('active', b.dataset.tab === name);
        });
        document.querySelectorAll('.tab').forEach(function (t) {
            t.classList.toggle('active', t.id === 'tab-' + name);
        });
        if (name === 'status') {
            var requested = cfg;
            api('/api/admin/status').then(function (r) { return r.json(); })
                .then(function (d) { if (d.ok && requested === cfg) renderStatus(d); })
                .catch(function () { notify('资源统计读取失败', false); });
        }
        if (TABS[name]) {
            $('page-title').textContent = TABS[name][0];
            $('page-desc').textContent = TABS[name][1];
        }
    }

    function fill(s) {
        cfg = s || {};
        $('apk-directory-result').textContent = cfg.apk_download_base_url
            ? '已保存目录 ' + cfg.apk_download_base_url + '。测试时只检查该目录。'
            : '未单独指定 APK 下载目录，跟随当前资源来源。';
        ['protocol', 'port', 'host', 'public_base_url', 'public_base_url_2', 'data_dir',
            'official_api', 'official_api_2', 'proxy_url', 'external_resource_url',
            'external_resource_sticky_sec', 'apk_download_base_url', 'apk_bake_url'].forEach(function (k) {
                var el = $(k);
                if (el) el.value = cfg[k] == null ? '' : cfg[k];
            });
        if (cfg.public_page) {
            $('public-page-link').href = cfg.public_page;
        }
    }

    function setProgressToken(d) {
        if (d && d.progress_token) progressToken = d.progress_token;
    }

    function renderDownloads(d) {
        if (!d.signing || !d.apk) return;
        var fp = d.signing.fingerprint;
        $('fingerprint').textContent = fp ? fp.slice(0, 16) + '…' : '未生成';
        $('fingerprint').className = 'badge ' + (fp ? 'ok' : 'err');
        $('signing-hint').textContent = d.signing.has_apksigner
            ? '使用 apksigner 签名（v1 + v2 + v3）'
            : '缺少 apksigner，无法验证安装包';

        var apk = d.apk || {};
        var tv = apk.tv || {}, phone = apk.phone || {};
        $('download-apk-tv').href = PROXY + '/api/admin/apk/download?kind=tv';
        $('download-apk-phone').href = PROXY + '/api/admin/apk/download?kind=phone';
        $('download-apk-tv').style.display = (tv.ready || tv.external) ? 'inline-flex' : 'none';
        $('download-apk-phone').style.display = (phone.ready || phone.external) ? 'inline-flex' : 'none';
        $('tpl-tv').textContent = '电视端模板 ' + (tv.template ? '已内置' : '缺失');
        $('tpl-tv').className = 'badge ' + (tv.template ? 'ok' : 'err');
        $('tpl-phone').textContent = '手机端模板 ' + (phone.template ? '已内置' : '缺失');
        $('tpl-phone').className = 'badge ' + (phone.template ? 'ok' : 'err');

        ['tv', 'phone'].forEach(function (kind) {
            var label = kind === 'tv' ? '电视端' : '手机端';
            $('download-apk-' + kind).textContent = '下载' + label + ' APK' + (apk[kind] && apk[kind].external ? '（外部）' : '');
        });
    }

    function load() {
        api('/api/admin/config').then(function (r) { return r.json(); }).then(function (d) {
            if (!d.ok) throw new Error(d.error || '加载失败');
            setProgressToken(d);
            setConn(true, '已连接');
            fill(d.settings);
            var apk = d.apk || {};
            renderDownloads(d);
            renderStatus(d.status);
            updateBake(apk.bake, false);
            updateSync(d.sync, false);
            scheduleProgress(d.sync.running || apk.bake.running);
        }).catch(function (e) {
            setConn(false, '连接失败');
            notify(e.message || '加载失败', false);
        });
    }

    function saveConfig() {
        var body = {
            protocol: $('protocol').value,
            port: Number($('port').value),
            host: $('host').value.trim(),
            public_base_url: $('public_base_url').value.trim(),
            public_base_url_2: $('public_base_url_2').value.trim(),
            data_dir: $('data_dir').value.trim(),
            official_api: $('official_api').value.trim(),
            official_api_2: $('official_api_2').value.trim(),
            proxy_url: $('proxy_url').value.trim(),
            external_resource_url: $('external_resource_url').value.trim(),
            external_resource_sticky_sec: Number($('external_resource_sticky_sec').value) || 0,
            apk_download_base_url: $('apk_download_base_url').value.trim(),
            apk_bake_url: $('apk_bake_url').value.trim()
        };
        api('/api/admin/config', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body)
        }).then(function (r) { return r.json(); }).then(function (d) {
            if (!d.ok) { notify(d.error || '保存失败', false); return; }
            setProgressToken(d);
            fill(d.settings);
            renderStatus(d.status);
            renderDownloads(d);
            notify('配置已保存并生效' +
                (d.status && d.status.reload_pending ? '，端口或共享目录正在热加载' : '') +
                (d.bake && d.bake.running ? '，正在后台更新 APK' : ''));
            updateBake(d.bake, false);
            updateSync(d.sync, false);
            scheduleProgress($('sync-btn').disabled || (d.bake && d.bake.running));
        }).catch(function (e) { notify(e.message || '保存失败', false); });
    }

    function startSync() {
        $('sync-btn').disabled = true;
        api('/api/admin/sync/start', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                official_api: $('official_api').value.trim(),
                official_api_2: $('official_api_2').value.trim(),
                proxy_url: $('proxy_url').value.trim()
            })
        }).then(function (r) { return r.json(); }).then(function (d) {
            if (!d.ok) { $('sync-btn').disabled = false; notify(d.error || '同步启动失败', false); return; }
            setProgressToken(d);
            if (d.status) renderStatus(d.status);
            notify('已开始同步官方资源（后台执行，可关闭本页面）');
            updateSync(d.sync, false);
            scheduleProgress(true);
        }).catch(function (e) { $('sync-btn').disabled = false; notify(e.message || '同步启动失败', false); });
    }

    function stopSync() {
        api('/api/admin/sync/stop', { method: 'POST' })
            .then(function (r) { return r.json(); }).then(function (d) {
                if (!d.ok) { notify(d.error || '停止失败', false); return; }
                updateSync(d.sync, true);
                scheduleProgress($('sync-btn').disabled || $('bake-btn').disabled);
                notify('正在停止同步…');
            }).catch(function (e) { notify(e.message || '停止失败', false); });
    }

    function updateSync(x, notifyFinish) {
        if (!x) return;
        var wasRunning = $('sync-btn').disabled;
        $('sync-bar').style.width = (x.percent || 0) + '%';
        $('sync-msg').textContent = (x.phase || 'idle') + ' · ' + (x.message || '');
        $('sync-log').textContent = (x.logs || []).join('\n');
        $('sync-btn').disabled = !!x.running;
        $('sync-stop-btn').disabled = !x.running;
        if (x.running) return;
        if (notifyFinish && wasRunning) {
            if (x.phase === 'done') notify(x.message || '资源同步完成', true);
            else if (x.phase === 'error') notify(x.message || '同步失败', false);
        }
    }

    function stopProgress() {
        if (progressTimer) { clearTimeout(progressTimer); progressTimer = null; }
    }

    function scheduleProgress(running) {
        stopProgress();
        if (!running || document.hidden) return;
        if (!progressBusy) pollBackoff = 1;
        progressTimer = setTimeout(pollProgress, POLL_INTERVAL * pollBackoff);
    }

    function pollProgress() {
        if (progressBusy || document.hidden) return;
        progressBusy = true;
        // One lightweight request for both sync and bake progress. With a valid
        // token proxy.cgi skips DSM's authenticate.cgi, so no directory scans or
        // DSM auth overhead on every 2.5s tick.
        var url = '/api/admin/progress' + (progressToken ? '?pt=' + encodeURIComponent(progressToken) : '');
        api(url).then(function (r) {
            if (r.status === 401 && progressToken) {
                progressToken = '';
                // Retry through DSM authentication without replacing edited form fields.
                throw new Error('progress token expired');
            }
            return r.json();
        }).then(function (d) {
            if (!d.ok || !d.sync || !d.bake) throw new Error('progress unavailable');
            setProgressToken(d);
            pollBackoff = 1;
            updateSync(d.sync, true);
            updateBake(d.bake, true);
            scheduleProgress((d.sync && d.sync.running) || (d.bake && d.bake.running));
        }).catch(function () {
            // A failed poll backs off (2.5s -> 5s -> 10s) instead of hammering.
            stopProgress();
            if (pollBackoff === 1) notify('进度读取失败，正在重试…', false);
            pollBackoff = Math.min(pollBackoff * 2, 4);
            if (!document.hidden) progressTimer = setTimeout(pollProgress, POLL_INTERVAL * pollBackoff);
        }).then(function () { progressBusy = false; });
    }

    function refreshApkButtons() {
        api('/api/admin/apk/status').then(function (r) { return r.json(); }).then(function (d) {
            if (!d.ok || !d.apks) return;
            ['tv', 'phone'].forEach(function (k) {
                var entry = d.apks[k];
                var link = $('download-apk-' + k);
                if (!link || !entry) return;
                link.style.display = (entry.ready || entry.external) ? 'inline-flex' : 'none';
            });
            var parts = [];
            if (d.apks.tv && d.apks.tv.ready) parts.push('电视端 ' + (d.apks.tv.size / 1048576).toFixed(1) + ' MB');
            if (d.apks.phone && d.apks.phone.ready) parts.push('手机端 ' + (d.apks.phone.size / 1048576).toFixed(1) + ' MB');
            if (parts.length) {
                var url = (d.apks.tv && d.apks.tv.baked_url) || (d.apks.phone && d.apks.phone.baked_url) || '';
                $('bake-msg').textContent = '已生成 · ' + parts.join(' · ') + ' · 写入地址 ' + url.replace(/\n/g, ' | ');
            }
            updateBake(d.bake, false);
        }).catch(function () { });
    }

    document.addEventListener('visibilitychange', function () {
        if (document.hidden) stopProgress();
        else scheduleProgress($('sync-btn').disabled || $('bake-btn').disabled);
    });
    window.addEventListener('pagehide', stopProgress);

    function generateSigning() {
        api('/api/admin/signing/generate', { method: 'POST' })
            .then(function (r) { return r.json(); }).then(function (d) {
                if (!d.ok) { notify(d.error || '生成失败', false); return; }
                notify('签名密钥已生成，证书 SHA-256：' + d.fingerprint);
                load();
            }).catch(function (e) { notify(e.message || '生成失败', false); });
    }

    function bakeApk() {
        api('/api/admin/apk/bake', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ url: $('apk_bake_url').value.trim() })
        }).then(function (r) { return r.json(); }).then(function (d) {
            if (!d.ok) { notify(d.error || '启动失败', false); return; }
            setProgressToken(d);
            notify('已开始生成 APK（后台执行，可关闭本页面）' + (d.errors && d.errors.length ? '（' + d.errors.join('；') + '）' : ''));
            updateBake(d.bake, false);
            scheduleProgress(true);
        }).catch(function (e) { notify(e.message || '启动失败', false); });
    }

    function testApkDirectory() {
        var hint = $('apk-directory-result');
        var url = $('apk_download_base_url').value.trim();
        if (!url || url !== cfg.apk_download_base_url) {
            hint.textContent = '请先填写并保存 APK 下载目录。';
            return;
        }
        var button = $('apk-test-btn');
        button.disabled = true;
        hint.textContent = '正在检查已保存的下载目录…';
        api('/api/admin/apk/test').then(function (r) { return r.json(); }).then(function (d) {
            if (cfg.apk_download_base_url !== url) return;
            if (d.error) throw new Error(d.error);
            function result(ok) { return ok ? '可读取' : '缺失或不可读'; }
            hint.textContent = 'gentv-tv.apk ' + result(d.tv) + ' · gentv-phone.apk ' + result(d.phone);
        }).catch(function (e) { hint.textContent = e.message || '目录测试失败'; })
            .then(function () { button.disabled = false; });
    }

    function testExternal() {
        api('/api/admin/external/test').then(function (r) { return r.json(); })
            .then(function (d) { notify(d.message || '测试完成', !!d.ok); })
            .catch(function (e) { notify(e.message || '测试失败', false); });
    }

    /* ---------- APK 烤包进度 ---------- */
    var BAKE_STEPS = ['prepare', 'rewrite', 'sign', 'verify', 'install'];
    var BAKE_LABELS = {
        idle: '空闲', queue: '排队中', prepare: '校验 APK 模板', rewrite: '写入服务器地址',
        keystore: '准备签名密钥', sign: '签名 APK', verify: '校验签名结果',
        install: '写入成品', done: '生成完成', error: '生成失败'
    };
    var bakeStep = -1;

    function formatElapsed(ms) {
        if (!ms || ms < 0) return '';
        var s = ms / 1000;
        if (s < 60) return s.toFixed(1) + ' 秒';
        var m = Math.floor(s / 60);
        return m + ' 分 ' + Math.round(s - m * 60) + ' 秒';
    }

    function renderBake(x) {
        if (!x) return;
        var panel = $('bake-panel');
        var phase = x.phase || 'idle';
        var running = !!x.running;
        panel.className = 'bake' + (running ? ' running' : '') +
            (phase === 'done' ? ' done' : '') + (phase === 'error' ? ' error' : '');

        var pct = Math.max(0, Math.min(100, Number(x.percent) || 0));
        $('bake-bar').style.width = pct + '%';
        $('bake-percent').textContent = pct;
        var kindLabel = x.kind === 'phone' ? '手机端 · ' : (x.kind === 'tv' ? '电视端 · ' : '');
        $('bake-stage').textContent = kindLabel + (BAKE_LABELS[phase] || phase);
        $('bake-msg').textContent = phase === 'done'
            ? (x.message || '生成完成') + (x.url ? ' · 写入地址 ' + x.url : '')
            : (x.message || '空闲');
        $('bake-elapsed').textContent = x.elapsed_ms > 0
            ? (running ? '已用时 ' : '用时 ') + formatElapsed(x.elapsed_ms)
            : '';

        var idx = BAKE_STEPS.indexOf(phase);
        if (phase === 'keystore') idx = 2;
        if (phase === 'queue') idx = 0;
        if (idx >= 0) bakeStep = idx;
        var failed = phase === 'error';
        var doneAll = phase === 'done';
        document.querySelectorAll('#bake-steps span').forEach(function (el, i) {
            el.className = '';
            if (doneAll) { el.classList.add('done'); return; }
            if (failed) {
                if (i < bakeStep) el.classList.add('done');
                else if (i === bakeStep) el.classList.add('fail');
                return;
            }
            if (idx < 0) return;
            if (i < idx) el.classList.add('done');
            else if (i === idx) el.classList.add('active');
        });

        var log = $('bake-log');
        var lines = x.logs || [];
        log.textContent = lines.join('\n');
        log.scrollTop = log.scrollHeight;

        var btn = $('bake-btn');
        if (btn) btn.disabled = running;
    }

    function updateBake(x, notifyFinish) {
        if (!x) return;
        var wasRunning = $('bake-btn').disabled;
        if (cfg.external_resource_url && !x.running) {
            renderBake({ phase: 'idle', message: '当前仅分发外部 APK。本机生成的安装包不会用于下载和更新。' });
            return;
        }
        renderBake(x);
        if (x.running) return;
        if (notifyFinish && wasRunning) {
            if (x.phase === 'done') {
                var label = x.kind === 'phone' ? '手机端' : (x.kind === 'tv' ? '电视端' : '');
                notify(label + ' APK 生成完成', true);
            } else if (x.phase === 'error') {
                notify(x.error || x.message || '生成失败', false);
            }
        }
        // Refresh download buttons once after a bake finishes; do not reload the
        // entire admin config (which scans the shared folder) on every poll.
        if (notifyFinish && wasRunning) refreshApkButtons();
    }

    function renderStatus(s) {
        if (!s) return;
        if (s.public_page) $('public-page-link').href = s.public_page;
        var endpoint = $('effective-address');
        if (endpoint) {
            var notes = ['对外 API ' + s.api_base, 'APK 目标地址 ' + s.apk_bake_url];
            if (s.external_resource_url) {
                notes.push('只使用外部资源' + (s.backup_api ? '，失败时尝试 ' + s.backup_api : '，未设置备用公网 API'));
            }
            if (cfg.public_base_url) notes.push('已指定对外 API，优先于服务器地址');
            if (cfg.apk_bake_url) notes.push('已单独指定 APK 地址');
            if (s.reload_pending) notes.push('端口或目录正在热加载，当前监听 ' + s.listen);
            endpoint.textContent = notes.join(' · ');
        }
        var external = !!s.external_resource_url;
        var counts = s.resources || {};
        function stat(value) { return value == null ? (s.resources ? '读取失败' : '—') : value; }
        var rows = [
            ['资源来源', external ? '仅外部资源' + (s.backup_api ? '，失败时尝试备用公网 API' : '，失败时直接报错') : '群晖本地'],
            ['监听地址', s.listen],
            ['对外 API', s.api_base],
            ['备用公网 API', s.api_bases && s.api_bases.length > 1 ? s.api_bases.slice(1).join(' · ') : '（未设置）'],
            ['APK 写入地址', s.apk_bake_url],
            ['共享资源目录', s.data_dir],
            ['官方 API', s.official_api],
            ['备用官方 API', s.official_apis && s.official_apis.length > 1 ? s.official_apis.slice(1).join(' · ') : '（未设置）'],
            ['出站代理', s.proxy_url || '（未设置）'],
            ['外部资源地址', s.external_roots && s.external_roots.length > 1 ? s.external_roots.join(' · ') : (s.external_resource_url || '（未设置，使用共享目录）')],
            ['302 粘性窗口', (s.external_resource_sticky_sec || 300) + ' 秒'],
            ['APK 下载地址', s.apk_download_roots && s.apk_download_roots.length > 1 ? '外部 302 · ' + s.apk_download_roots.join(' · ') : (s.apk_download_base_url ? '外部 302 · ' + s.apk_download_base_url : (external ? '外部资源目录' : '群晖本地'))],
            ['壁纸数量', stat(counts.wallpapers)],
            ['扩展数量', stat(counts.extensions)],
            ['用户下载页', s.public_page || ''],
            ['进程 PID', s.pid]
        ];
        $('status-table').innerHTML = rows.map(function (row) {
            var v = String(row[1] == null ? '' : row[1]).replace(/&/g, '&amp;').replace(/</g, '&lt;');
            return '<tr><td>' + row[0] + '</td><td><code>' + v + '</code></td></tr>';
        }).join('');
    }

    document.querySelectorAll('.nav-item').forEach(function (b) {
        b.addEventListener('click', function () { switchTab(b.dataset.tab); });
    });

    // The page is wrapped in an IIFE, so inline onclick handlers in index.html
    // (保存配置 / 立即同步官方资源 / 生成签名 / 生成 APK / 测试连通性) need the
    // functions exposed on window explicitly.
    window.switchTab = switchTab;
    window.saveConfig = saveConfig;
    window.startSync = startSync;
    window.stopSync = stopSync;
    window.testExternal = testExternal;
    window.testApkDirectory = testApkDirectory;
    window.generateSigning = generateSigning;
    window.bakeApk = bakeApk;

    load();
})();
