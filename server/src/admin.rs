use crate::apk::{self, BakeJob, Paths};
use crate::settings::{self, Settings};
use crate::state::AppState;
use crate::sync::SyncJob;
use crate::util::{empty, response};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Response, StatusCode};
use serde_json::{json, Value};
use std::path::Path;

pub fn handle(
    st: &AppState, method: &Method, path: &str, query: &str,
    headers: &HeaderMap, body: &[u8],
) -> Option<Response<Body>> {
    if path == "/" || path == "/admin" || path == "/admin/" || path == "/admin/index.html" {
        return Some(html_response(PAGE));
    }
    if path == "/gettoken.html" { return Some(html_response(GETTOKEN)); }
    if !path.starts_with("/api/admin/") { return None; }
    let settings = st.settings.read().map(|s| s.clone()).unwrap_or_default();
    if !settings.admin_token.is_empty() {
        let query_token = crate::http::query_pairs(query).get("token").cloned();
        let token = headers.get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "))
            .or_else(|| query_token.as_deref())
            .unwrap_or("");
        if token != settings.admin_token {
            return Some(json_response(StatusCode::UNAUTHORIZED, &json!({"ok": false, "error": "需要管理令牌"})));
        }
    }
    let paths = Paths::from_cfg(&st.cfg);
    let job = &st.bake;
    match (method.clone(), path) {
        (Method::GET, "/api/admin/config") => {
            let (ready, size, baked_url) = apk::baked_info(&paths);
            let fp = apk::cert_fingerprint(&paths.cert(&settings)).unwrap_or_default();
            let payload = json!({
                "ok": true,
                "settings": settings,
                "signing": {
                    "fingerprint": fp,
                    "has_keystore": paths.keystore(&settings).is_file(),
                    "has_apksigner": paths.apksigner.is_file(),
                },
                "apk": {
                    "ready": ready,
                    "size": size,
                    "baked_url": baked_url,
                    "template": paths.template().is_file(),
                    "download": "/api/admin/apk/download",
                    "bake": job.status(),
                },
                "sync": st.sync.status(),
                "status": status_payload(&st.cfg, &settings),
            });
            Some(json_response(StatusCode::OK, &payload))
        }
        (Method::POST, "/api/admin/config") => {
            let Ok(incoming) = serde_json::from_slice::<Value>(body) else {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "配置 JSON 无效"})));
            };
            let mut next = settings.clone();
            for key in ["protocol", "host", "public_base_url", "data_dir", "official_api",
                "external_resource_url", "apk_bake_url", "signing_cert", "signing_key",
                "report_user", "report_password_sha256", "admin_token"] {
                if let Some(v) = incoming.get(key).and_then(Value::as_str) { set_field(&mut next, key, v.trim().to_string()); }
            }
            if let Some(p) = incoming.get("port").and_then(Value::as_u64) { next.port = p as u16; }
            else if let Some(p) = incoming.get("port").and_then(Value::as_str).and_then(|s| s.parse::<u16>().ok()) { next.port = p; }
            if let Err(err) = settings::validate(&next) {
                return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": err})));
            }
            let restart_required = next.port != st.cfg.port || (!next.data_dir.is_empty() && next.data_dir != settings.data_dir);
            if let Err(err) = next.save_for_cfg(&st.cfg) {
                return Some(json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": err.to_string()})));
            }
            if let Ok(mut guard) = st.settings.write() { *guard = next.clone(); }
            apk::bake_if_configured(&paths, &next, job);
            Some(json_response(StatusCode::OK, &json!({
                "ok": true, "saved": true, "restart_required": restart_required,
                "settings": next, "bake": job.status(),
            })))
        }
        (Method::POST, "/api/admin/sync/start") => {
            let mut use_settings = settings.clone();
            if let Some(api) = body_json(body).get("official_api").and_then(Value::as_str).map(|s| s.trim().to_string()) {
                if !api.is_empty() && (api.starts_with("http://") || api.starts_with("https://")) {
                    use_settings.official_api = api;
                    let _ = use_settings.save_for_cfg(&st.cfg);
                    if let Ok(mut guard) = st.settings.write() { *guard = use_settings.clone(); }
                }
            }
            match st.sync.start(st.cfg.clone(), use_settings) {
                Ok(()) => Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status()}))),
                Err(err) => Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::GET, "/api/admin/sync/status") => {
            Some(json_response(StatusCode::OK, &json!({"ok": true, "sync": st.sync.status()})))
        }
        (Method::POST, "/api/admin/signing/generate") => {
            match apk::generate_signing(&paths, &settings) {
                Ok(v) => Some(json_response(StatusCode::OK, &v)),
                Err(err) => Some(json_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::POST, "/api/admin/apk/bake") => {
            let url = body_json(body).get("url").and_then(Value::as_str)
                .map(|s| s.trim().to_string()).unwrap_or_else(|| settings.api_base());
            match job.start(paths.clone(), settings.clone(), url) {
                Ok(()) => Some(json_response(StatusCode::OK, &json!({"ok": true, "bake": job.status()}))),
                Err(err) => Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": err}))),
            }
        }
        (Method::GET, "/api/admin/apk/status") => {
            let (ready, size, baked_url) = apk::baked_info(&paths);
            Some(json_response(StatusCode::OK, &json!({
                "ok": true, "ready": ready, "size": size, "baked_url": baked_url, "bake": job.status(),
            })))
        }
        (Method::GET, "/api/admin/apk/download") => {
            let file = paths.output();
            let Ok(bytes) = std::fs::read(&file) else { return Some(empty(StatusCode::NOT_FOUND)); };
            let mut out = response(StatusCode::OK, bytes, "application/vnd.android.package-archive", "no-store");
            out.headers_mut().insert(header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"GenTV-selfhosted.apk\""));
            Some(out)
        }
        (Method::GET, "/api/admin/external/test") | (Method::GET, "/api/admin/alist/test") => {
            let url = settings.external_resource_url.trim();
            if url.is_empty() { return Some(json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "未设置外部资源地址（当前使用共享目录）"}))); }
            let ok = test_url(url);
            Some(json_response(StatusCode::OK, &json!({"ok": ok, "sample": format!("{}/wallpapers/loop.mp4", url.trim_end_matches('/')),
                "message": if ok {"外部资源地址可达"} else {"无法连接外部资源地址，请检查地址"}})))
        }
        (Method::GET, "/api/admin/status") => Some(json_response(StatusCode::OK, &status_payload(&st.cfg, &settings))),
        _ => Some(json_response(StatusCode::NOT_FOUND, &json!({"ok": false, "error": "unknown endpoint"}))),
    }
}

fn set_field(s: &mut Settings, key: &str, value: String) {
    match key {
        "protocol" => s.protocol = value,
        "host" => s.host = value,
        "public_base_url" => s.public_base_url = value,
        "data_dir" => s.data_dir = value,
        "official_api" => s.official_api = value,
        "external_resource_url" => s.external_resource_url = value,
        "apk_bake_url" => s.apk_bake_url = value,
        "signing_cert" => s.signing_cert = value,
        "signing_key" => s.signing_key = value,
        "report_user" => s.report_user = value,
        "report_password_sha256" => s.report_password_sha256 = value,
        "admin_token" => s.admin_token = value,
        _ => {}
    }
}

fn body_json(body: &[u8]) -> Value { serde_json::from_slice(body).unwrap_or_else(|_| json!({})) }

fn status_payload(cfg: &crate::config::Config, settings: &Settings) -> Value {
    let media = if !settings.data_dir.trim().is_empty() {
        Path::new(settings.data_dir.trim()).join("wallpapers")
    } else { cfg.media.clone() };
    let extensions = if !settings.data_dir.trim().is_empty() {
        Path::new(settings.data_dir.trim()).join("extensions")
    } else { cfg.extensions.clone() };
    json!({
        "ok": true,
        "listen": format!("{}:{}", cfg.host, cfg.port),
        "api_base": settings.public_base_url(),
        "apk_bake_url": settings.api_base(),
        "data_dir": settings.data_dir,
        "official_api": settings.official_root(),
        "external_resource_url": settings.external_resource_url,
        "media_files": count_files(&media),
        "extension_files": count_files(&extensions),
        "pid": std::process::id(),
    })
}

fn count_files(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0; };
    rd.flatten().filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false)).count()
}

fn test_url(base: &str) -> bool {
    if !base.starts_with("http://") && !base.starts_with("https://") { return false; }
    let client = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none()).build().ok();
    let Some(client) = client else { return false; };
    client.get(base).send().map(|r| r.status().as_u16() < 500).unwrap_or(false)
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    response(status, serde_json::to_vec(value).unwrap_or_default(), "application/json; charset=utf-8", "no-store")
}

fn html_response(body: &'static str) -> Response<Body> {
    response(StatusCode::OK, body.as_bytes().to_vec(), "text/html; charset=utf-8", "no-store")
}

const GETTOKEN: &str = r#"<!doctype html><html lang="zh"><head><meta charset="utf-8"><title>GenTV</title></head><body>
<script>
fetch('/webman/login.cgi').then(r=>r.json()).then(d=>{location.replace('index.cgi?SynoToken='+encodeURIComponent(d.SynoToken||''));})
.catch(()=>{location.replace('/admin/');});
</script></body></html>"#;

const PAGE: &str = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>GenTV Server 管理台</title>
<style>
:root{--bg:#f5f7fa;--card:#fff;--line:#e3e8ef;--text:#1f2937;--muted:#6b7280;--primary:#2563eb;--ok:#16a34a;--warn:#d97706}
*{box-sizing:border-box}body{margin:0;font:14px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC",sans-serif;background:var(--bg);color:var(--text)}
header{background:#111827;color:#fff;padding:14px 22px;display:flex;align-items:center;gap:12px}
header h1{font-size:17px;margin:0;font-weight:600}header small{color:#9ca3af}
.wrap{max-width:980px;margin:18px auto;padding:0 16px}
nav{display:flex;gap:6px;border-bottom:1px solid var(--line);margin-bottom:16px;flex-wrap:wrap}
nav button{border:0;background:transparent;padding:10px 16px;cursor:pointer;font:inherit;color:var(--muted);border-bottom:2px solid transparent}
nav button.active{color:var(--primary);border-bottom-color:var(--primary);font-weight:600}
.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:20px;margin-bottom:14px}
.card h2{font-size:15px;margin:0 0 4px}.card p.desc{margin:0 0 16px;color:var(--muted);font-size:13px}
.row{display:grid;grid-template-columns:200px 1fr;gap:12px;align-items:center;margin-bottom:12px}
label{color:#374151;font-weight:500}input,select{padding:8px 10px;border:1px solid #d1d5db;border-radius:6px;font:inherit;width:100%;background:#fff}
.hint{font-size:12px;color:var(--muted);margin-top:4px}
.btn{border:0;border-radius:6px;padding:9px 16px;font:inherit;cursor:pointer;color:#fff;background:var(--primary);text-decoration:none;display:inline-block}
.btn.sec{background:#4b5563}.btn.ok{background:var(--ok)}.btn:disabled{opacity:.55;cursor:not-allowed}
.actions{display:flex;gap:10px;flex-wrap:wrap;margin-top:16px}
.badge{display:inline-block;padding:2px 8px;border-radius:999px;font-size:12px;background:#e5e7eb;color:#374151}
.badge.ok{background:#dcfce7;color:#166534}.badge.err{background:#fee2e2;color:#991b1b}
#msg{margin-top:12px;padding:10px 12px;border-radius:6px;display:none;font-size:13px}
#msg.ok{background:#ecfdf5;color:#065f46;display:block}#msg.err{background:#fef2f2;color:#991b1b;display:block}
.progress{height:10px;border-radius:999px;background:#e5e7eb;overflow:hidden;margin-top:10px}
.progress>div{height:100%;width:0;background:var(--primary);transition:width .25s}
table{width:100%;border-collapse:collapse;font-size:13px}td{padding:6px 0;border-bottom:1px solid #f1f5f9}td:first-child{color:var(--muted);width:200px}
code{background:#f3f4f6;padding:2px 6px;border-radius:4px;font-size:12px;word-break:break-all}
.tab{display:none}.tab.active{display:block}
</style></head><body>
<header><h1>GenTV Server 管理台</h1><small>自托管 · Rust</small></header>
<div class="wrap">
<nav>
<button class="active" data-tab="server">服务器配置</button>
<button data-tab="sync">官方资源同步</button>
<button data-tab="external">外部资源 302</button>
<button data-tab="apk">APK 生成与签名</button>
<button data-tab="status">运行状态</button>
</nav>
<div id="msg"></div>

<section class="tab active" id="tab-server">
<div class="card"><h2>服务监听与对外地址</h2><p class="desc">设置协议、端口与服务器地址；对外 API 地址会写入生成的 APK。</p>
<div class="row"><label>协议</label><div><select id="protocol"><option value="http">http</option><option value="https">https</option></select>
<div class="hint">内网部署选 http；有反代证书时选 https。</div></div></div>
<div class="row"><label>监听端口</label><div><input id="port" type="number" min="1" max="65535">
<div class="hint">修改端口后需重启套件生效。</div></div></div>
<div class="row"><label>服务器地址</label><div><input id="host" placeholder="192.168.1.10 或 gentv.example.com">
<div class="hint">电视可访问的地址，不含协议和端口。</div></div></div>
<div class="row"><label>对外 API 地址（可选）</label><div><input id="public_base_url" placeholder="留空自动由协议+地址+端口生成">
<div class="hint">经反向代理访问时填写完整地址，如 https://gentv.example.com/tv/</div></div></div>
<div class="row"><label>共享资源目录</label><div><input id="data_dir" placeholder="/volume1/GenTV">
<div class="hint">目录结构：<code>wallpapers/</code>、<code>extensions/</code>、<code>releases/</code>、<code>app-icons/</code>、<code>state/</code>；改动后需重启套件生效，也可手动把资源文件放进去。</div></div></div>
<div class="actions"><button class="btn" onclick="saveConfig()">保存配置并更新 APK</button></div>
</div></section>

<section class="tab" id="tab-sync">
<div class="card"><h2>从官方 API 同步资源</h2><p class="desc">一键下载官方壁纸、Gen 扩展（含截图与 APK）、应用图标与更新清单到共享目录；已存在文件自动跳过，也可手动放入资源。</p>
<div class="row"><label>官方 API 地址</label><div><input id="official_api" placeholder="https://api.gentv.app/tv">
<div class="hint">默认 https://api.gentv.app/tv/，可填写你自己的镜像地址。</div></div></div>
<div class="actions"><button class="btn" onclick="saveConfig()">保存地址</button><button class="btn sec" onclick="startSync()">立即同步官方资源</button></div>
<div class="progress"><div id="sync-bar"></div></div>
<div class="hint" id="sync-msg">空闲</div>
</div></section>

<section class="tab" id="tab-external">
<div class="card"><h2>外部资源地址（302 跳转）</h2><p class="desc">留空时直接用共享目录提供资源；填写外部地址后，所有资源请求像 tvbox-repo 一样 302 跳转到该地址，节省 NAS 带宽。</p>
<div class="row"><label>外部资源地址</label><div><input id="external_resource_url" placeholder="留空=共享目录，例如 http://192.168.1.20:5246/d/GenTV">
<div class="hint">例如官方 API <code>https://api.gentv.app/tv</code>，或指向共享目录的 Alist 直链 <code>http://192.168.1.20:5246/d/GenTV</code>；请求 <code>/tv/wallpapers/x.mp4</code> 将 302 到 <code>.../wallpapers/x.mp4</code>（extensions / releases / app-icons 同理）。</div></div></div>
<div class="actions"><button class="btn sec" onclick="testExternal()">测试连通性</button><button class="btn" onclick="saveConfig()">保存配置</button></div>
</div></section>

<section class="tab" id="tab-apk">
<div class="card"><h2>APK 生成与签名</h2><p class="desc">将服务器地址写入官方 APK 模板并重签，电视安装后即直连本服务端。</p>
<div class="row"><label>写入 APK 的地址</label><div><input id="apk_bake_url" placeholder="留空则使用对外 API 地址">
<div class="hint">例如 http://192.168.1.10:18765/tv/ 。客户端所有云端功能保持官方原版。</div></div></div>
<div class="row"><label>签名证书</label><div><span id="fingerprint" class="badge">未生成</span>
<div class="hint" id="signing-hint">首次使用请先生成签名密钥；更新清单的签名校验将与之匹配。</div></div></div>
<div class="actions">
<button class="btn sec" onclick="generateSigning()">生成签名密钥</button>
<button class="btn" onclick="bakeApk()">生成 APK</button>
<a class="btn ok" id="download-apk" href="/api/admin/apk/download" style="display:none">下载 APK</a>
</div>
<div class="progress"><div id="bake-bar"></div></div>
<div class="hint" id="bake-msg">空闲</div>
</div></section>

<section class="tab" id="tab-status">
<div class="card"><h2>运行状态</h2><table id="status-table"></table></div>
</section>
</div>
<script>
let cfg={}, bakeTimer=null, syncTimer=null;
const $=id=>document.getElementById(id);
function notify(text,ok=true){const m=$('msg');m.textContent=text;m.className=ok?'ok':'err';}
function fill(s){
  cfg=s||{};
  for(const k of ['protocol','port','host','public_base_url','data_dir','official_api','external_resource_url','apk_bake_url']) $(k).value=cfg[k]??'';
}
async function load(){
  try{
    const r=await fetch('/api/admin/config');const d=await r.json();
    if(!d.ok) throw new Error(d.error||'加载失败');
    fill(d.settings);
    $('fingerprint').textContent=d.signing.fingerprint?d.signing.fingerprint.slice(0,16)+'…':'未生成';
    $('fingerprint').className='badge '+(d.signing.fingerprint?'ok':'err');
    $('signing-hint').textContent=d.signing.has_apksigner?'使用 apksigner (v1+v2+v3)':'仅 SignApk (v1)';
    if(d.apk.ready){$('download-apk').style.display='inline-block';$('bake-msg').textContent='已生成 · '+(d.apk.size/1048576).toFixed(1)+' MB · '+d.apk.baked_url;}
    renderStatus(d.status);pollBake(d.apk.bake);pollSync(d.sync);
  }catch(e){notify(e.message,false);}
}
async function saveConfig(){
  const body={protocol:$('protocol').value,port:Number($('port').value),host:$('host').value.trim(),
    public_base_url:$('public_base_url').value.trim(),data_dir:$('data_dir').value.trim(),
    official_api:$('official_api').value.trim(),external_resource_url:$('external_resource_url').value.trim(),
    apk_bake_url:$('apk_bake_url').value.trim()};
  const r=await fetch('/api/admin/config',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const d=await r.json();
  if(!d.ok){notify(d.error||'保存失败',false);return;}
  fill(d.settings);
  notify('配置已保存'+(d.restart_required?'；端口或共享目录已变更，请重启套件':'')+(d.bake&&d.bake.running?'，正在后台更新 APK':''));
  pollBake(d.bake);
}
async function startSync(){
  const body={official_api:$('official_api').value.trim()};
  const r=await fetch('/api/admin/sync/start',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const d=await r.json();if(!d.ok){notify(d.error||'同步启动失败',false);return;}
  notify('已开始同步官方资源');pollSync(d.sync);
}
function pollSync(s){
  if(syncTimer){clearInterval(syncTimer);syncTimer=null;}
  if(!s)return;
  const upd=x=>{
    $('sync-bar').style.width=(x.percent||0)+'%';
    $('sync-msg').textContent=(x.phase||'idle')+' · '+(x.message||'');
    if(x.running)return;
    clearInterval(syncTimer);syncTimer=null;
    if(x.phase==='done')notify(x.message||'资源同步完成');
    else if(x.phase==='error')notify(x.message||'同步失败',false);
  };
  upd(s);
  if(s.running)syncTimer=setInterval(async()=>{try{const r=await fetch('/api/admin/sync/status');const d=await r.json();upd(d.sync);}catch(e){}},1500);
}
async function generateSigning(){
  const r=await fetch('/api/admin/signing/generate',{method:'POST'});const d=await r.json();
  if(!d.ok){notify(d.error||'生成失败',false);return;}
  notify('签名密钥已生成，证书 SHA-256：'+d.fingerprint);load();
}
async function bakeApk(){
  const r=await fetch('/api/admin/apk/bake',{method:'POST',headers:{'Content-Type':'application/json'},
    body:JSON.stringify({url:$('apk_bake_url').value.trim()})});
  const d=await r.json();if(!d.ok){notify(d.error||'启动失败',false);return;}
  notify('已开始生成 APK');pollBake(d.bake);
}
async function testExternal(){
  const r=await fetch('/api/admin/external/test');const d=await r.json();
  notify(d.message||'测试完成',!!d.ok);
}
function pollBake(b){
  if(bakeTimer){clearInterval(bakeTimer);bakeTimer=null;}
  if(!b)return;
  const upd=x=>{
    $('bake-bar').style.width=(x.percent||0)+'%';
    $('bake-msg').textContent=(x.phase||'idle')+' · '+(x.message||'');
    if(x.running)return;
    clearInterval(bakeTimer);bakeTimer=null;
    if(x.phase==='done'){notify('APK 生成完成');load();}
    else if(x.phase==='error')notify(x.error||x.message,false);
  };
  upd(b);
  if(b.running)bakeTimer=setInterval(async()=>{try{const r=await fetch('/api/admin/apk/status');const d=await r.json();upd(d.bake);}catch(e){}},1500);
}
function renderStatus(s){
  if(!s)return;
  const rows=[['监听地址',s.listen],['对外 API',s.api_base],['APK 写入地址',s.apk_bake_url],
    ['共享资源目录',s.data_dir],['官方 API',s.official_api],['外部资源地址',s.external_resource_url||'（未设置，使用共享目录）'],
    ['媒体文件',s.media_files],['扩展文件',s.extension_files],['进程 PID',s.pid]];
  $('status-table').innerHTML=rows.map(([k,v])=>'<tr><td>'+k+'</td><td><code>'+String(v).replace(/</g,'&lt;')+'</code></td></tr>').join('');
}
document.querySelectorAll('nav button').forEach(b=>b.onclick=()=>{
  document.querySelectorAll('nav button').forEach(x=>x.classList.remove('active'));
  document.querySelectorAll('.tab').forEach(x=>x.classList.remove('active'));
  b.classList.add('active');$('tab-'+b.dataset.tab).classList.add('active');
});
load();
</script></body></html>"#;
