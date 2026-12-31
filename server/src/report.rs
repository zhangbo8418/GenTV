//! Read-only analytics report queries (port of analytics_report.py + report.py).
use crate::config::Config;
use crate::util::{sqlite_conn, Response};
use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

fn esc(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&#x27;")
}

fn duration(seconds: i64) -> String {
    let s = seconds.max(0);
    let (h, r) = (s / 3600, s % 3600);
    let (m, s) = (r / 60, r % 60);
    if h > 0 { format!("{h} 小时 {m} 分 {s} 秒") } else { format!("{m} 分 {s} 秒") }
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let body = if rows.is_empty() {
        format!("<tr><td colspan=\"{}\" class=\"empty\">所选日期暂无上报记录</td></tr>", headers.len())
    } else {
        rows.iter().map(|r| format!("<tr>{}</tr>", r.iter().map(|c| format!("<td>{}</td>", esc(c))).collect::<String>())).collect()
    };
    format!("<div class=\"table-scroll\"><table><thead><tr>{}</tr></thead><tbody>{}</tbody></table></div>",
        headers.iter().map(|h| format!("<th scope=\"col\">{}</th>", esc(h))).collect::<String>(), body)
}

fn read_rows(path: &Path, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<Vec<String>> {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI) else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new(); };
    let cols = stmt.column_count();
    let Ok(mut rows) = stmt.query(params) else { return Vec::new(); };
    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        let mut values = Vec::with_capacity(cols);
        for i in 0..cols {
            let v: rusqlite::types::Value = row.get(i).unwrap_or(rusqlite::types::Value::Null);
            values.push(match v {
                rusqlite::types::Value::Text(s) => s,
                rusqlite::types::Value::Integer(n) => n.to_string(),
                rusqlite::types::Value::Real(f) => f.to_string(),
                _ => String::new(),
            });
        }
        out.push(values);
    }
    out
}

/// Collect the schema-2 analytics report for one app/traffic in a date range.
pub fn collect(state: &Path, start: NaiveDate, end: NaiveDate, app: &str, traffic: &str, details: bool) -> Option<Value> {
    let path = state.join("analytics.sqlite3");
    if !path.is_file() { return None; }
    let conn = sqlite_conn(&path).ok()?;
    let has_aliases: bool = conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='device_aliases'", [], |_| Ok(true)).unwrap_or(false);
    let verified: bool = conn.query_row(
        "SELECT 1 FROM installs WHERE traffic='production' LIMIT 1", [], |_| Ok(true)).unwrap_or(false);
    let traffic = if !verified {
        match traffic { "production" => "__no_verified_data__", "unverified" => "production", other => other }
    } else { traffic };
    let cte = if has_aliases {
        "WITH installs AS (SELECT i.app,i.traffic,coalesce(d.device,i.install) AS install,min(i.first_day) AS first_day,max(i.last_day) AS last_day FROM main.installs i LEFT JOIN main.device_aliases d ON d.app=i.app AND d.traffic=i.traffic AND d.install=i.install GROUP BY i.app,i.traffic,coalesce(d.device,i.install)), activity AS (SELECT a.day,a.app,a.traffic,coalesce(d.device,a.install) AS install,a.version,a.seconds,a.sessions,a.events FROM main.activity a LEFT JOIN main.device_aliases d ON d.app=a.app AND d.traffic=a.traffic AND d.install=a.install), events AS (SELECT e.app,e.id,e.traffic,coalesce(d.device,e.install) AS install,e.session,e.occurred,e.received,e.sequence,e.version,e.name,e.value,e.seconds FROM main.events e CROSS JOIN main.sessions s ON s.id=e.stream LEFT JOIN main.device_aliases d ON d.app=e.app AND d.traffic=e.traffic AND d.install=e.install) "
    } else {
        "WITH events AS (SELECT e.app,e.id,e.traffic,e.install,e.session,e.occurred,e.received,e.sequence,e.version,e.name,e.value,e.seconds FROM main.events e CROSS JOIN main.sessions s ON s.id=e.stream) "
    };
    let lo = start.format("%Y-%m-%d").to_string();
    let hi = end.format("%Y-%m-%d").to_string();
    let args: [&dyn rusqlite::ToSql; 4] = [&app, &traffic, &lo.as_str(), &hi.as_str()];

    let mut active: BTreeMap<String, i64> = BTreeMap::new();
    let mut seconds: BTreeMap<String, i64> = BTreeMap::new();
    let mut sessions: BTreeMap<String, i64> = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "{cte}SELECT day,count(DISTINCT install),sum(seconds),sum(sessions) FROM activity WHERE app=?1 AND traffic=?2 AND day BETWEEN ?3 AND ?4 GROUP BY day")) {
        if let Ok(mut rows) = stmt.query(args) {
            while let Ok(Some(r)) = rows.next() {
                let day: String = r.get(0).unwrap_or_default();
                active.insert(day.clone(), r.get(1).unwrap_or(0));
                seconds.insert(day.clone(), r.get(2).unwrap_or(0));
                sessions.insert(day, r.get(3).unwrap_or(0));
            }
        }
    }
    let mut new: BTreeMap<String, i64> = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "{cte}SELECT first_day,count(*) FROM installs WHERE app=?1 AND traffic=?2 AND first_day BETWEEN ?3 AND ?4 GROUP BY first_day")) {
        if let Ok(mut rows) = stmt.query(args) {
            while let Ok(Some(r)) = rows.next() {
                new.insert(r.get(0).unwrap_or_default(), r.get(1).unwrap_or(0));
            }
        }
    }
    let mut daily = Vec::new();
    let mut d = start;
    while d <= end {
        let day = d.format("%Y-%m-%d").to_string();
        let dau = *active.get(&day).unwrap_or(&0);
        let sec = *seconds.get(&day).unwrap_or(&0);
        daily.push(json!({"day": day, "new": new.get(&day).copied().unwrap_or(0), "active": dau,
            "seconds": sec, "sessions": sessions.get(&day).copied().unwrap_or(0),
            "average": if dau > 0 { sec as f64 / dau as f64 } else { 0.0 }}));
        d += Duration::days(1);
    }
    let distinct = |from: NaiveDate, to: NaiveDate| -> i64 {
        let sql = format!("{cte}SELECT count(DISTINCT install) FROM activity WHERE app=?1 AND traffic=?2 AND day BETWEEN ?3 AND ?4");
        let f = from.format("%Y-%m-%d").to_string();
        let t = to.format("%Y-%m-%d").to_string();
        let a: [&dyn rusqlite::ToSql; 4] = [&app, &traffic, &f.as_str(), &t.as_str()];
        conn.query_row(&sql, a, |r| r.get(0)).unwrap_or(0)
    };
    let today = Utc::now().date_naive();
    let wau = distinct((end - Duration::days(6)).max(start), end);
    let mau = distinct((end - Duration::days(29)).max(start), end);
    let total_seconds: i64 = seconds.values().sum();
    let total_sessions: i64 = sessions.values().sum();
    let total_new: i64 = daily.iter().map(|r| r["new"].as_i64().unwrap_or(0)).sum();
    let active_sum: i64 = active.values().sum();
    let mac_active: i64 = if has_aliases {
        conn.query_row(
            "SELECT count(DISTINCT d.device) FROM main.activity a JOIN main.device_aliases d ON d.app=a.app AND d.traffic=a.traffic AND d.install=a.install WHERE a.app=?1 AND a.traffic=?2 AND a.day BETWEEN ?3 AND ?4",
            [&app, &traffic, &lo.as_str(), &hi.as_str()], |r| r.get(0)).unwrap_or(0)
    } else { 0 };
    let totals = json!({"new": total_new, "active": distinct(start, end), "seconds": total_seconds,
        "dau": active.get(&hi).copied().unwrap_or(0), "wau": wau, "mau": mau,
        "sessions": total_sessions, "average": if active_sum > 0 { total_seconds as f64 / active_sum as f64 } else { 0.0 },
        "mac_active": mac_active, "fallback_active": distinct(start, end) - mac_active});

    let mut versions = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "{cte}SELECT version,count(DISTINCT install),sum(seconds) FROM activity WHERE app=?1 AND traffic=?2 AND day BETWEEN ?3 AND ?4 GROUP BY version ORDER BY count(DISTINCT install) DESC")) {
        if let Ok(mut rows) = stmt.query(args) {
            while let Ok(Some(r)) = rows.next() {
                versions.push(json!([r.get::<_, String>(0).unwrap_or_default(), r.get::<_, i64>(1).unwrap_or(0), r.get::<_, i64>(2).unwrap_or(0)]));
            }
        }
    }
    let mut cohorts = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "{cte}WITH combined AS (SELECT first_day,install,NULL AS day FROM installs WHERE app=?1 AND traffic=?2 AND first_day BETWEEN ?3 AND ?4 UNION ALL SELECT NULL,install,day FROM activity WHERE app=?1 AND traffic=?2 AND day>?3 AND day<=?5), by_install AS (SELECT install,day,MAX(first_day) OVER(PARTITION BY install) AS cohort FROM combined), flags AS (SELECT cohort,install,MAX(CASE WHEN day=date(cohort,'+1 day') THEN 1 ELSE 0 END) d1,MAX(CASE WHEN day=date(cohort,'+7 days') THEN 1 ELSE 0 END) d7,MAX(CASE WHEN day=date(cohort,'+30 days') THEN 1 ELSE 0 END) d30 FROM by_install WHERE cohort IS NOT NULL GROUP BY cohort,install) SELECT cohort,count(*),sum(d1),sum(d7),sum(d30) FROM flags GROUP BY cohort ORDER BY cohort DESC")) {
        let horizon = (end + Duration::days(30)).min(today).format("%Y-%m-%d").to_string();
        let a: [&dyn rusqlite::ToSql; 5] = [&app, &traffic, &lo, &hi, &horizon];
        if let Ok(mut rows) = stmt.query(a) {
            while let Ok(Some(r)) = rows.next() {
                let cohort: String = r.get(0).unwrap_or_default();
                let size: i64 = r.get(1).unwrap_or(0);
                let mut entry = vec![json!(cohort), json!(size)];
                for (idx, offset) in [1, 7, 30].iter().enumerate() {
                    let count: i64 = r.get(2 + idx).unwrap_or(0);
                    let Ok(base) = NaiveDate::parse_from_str(&cohort, "%Y-%m-%d") else { entry.push(Value::Null); continue; };
                    if base + Duration::days(*offset) >= today { entry.push(Value::Null); }
                    else { entry.push(json!([count, size])); }
                }
                cohorts.push(Value::Array(entry));
            }
        }
    }
    let cutoff = (end - Duration::days(29)).max(start - Duration::days(29)).format("%Y-%m-%d").to_string();
    let since = (Utc::now() - Duration::days(29)).date_naive().format("%Y-%m-%d").to_string();
    let win = cutoff.max(since);
    let start_ms = DateTime::parse_from_rfc3339(&format!("{win}T00:00:00Z")).map(|d| d.timestamp_millis()).unwrap_or(0);
    let end_ms = DateTime::parse_from_rfc3339(&format!("{}T00:00:00Z", (end + Duration::days(1)).format("%Y-%m-%d")))
        .map(|d| d.timestamp_millis()).unwrap_or(i64::MAX);
    let mut paths = Vec::new();
    let mut features = Vec::new();
    if details && win <= hi {
        if let Ok(mut stmt) = conn.prepare(&format!(
            "{cte}WITH ordered AS (SELECT name||':'||value AS node,lag(name||':'||value) OVER(PARTITION BY app,traffic,install,session ORDER BY sequence,occurred,id) AS previous FROM events WHERE app=?1 AND traffic=?2 AND occurred>=?3 AND occurred<?4 AND name IN ('screen_view','action','connection_result','tidy_complete','file_send_result','update_check','feedback_submit','question')) SELECT previous,node,count(*) FROM ordered WHERE previous IS NOT NULL AND previous!=node GROUP BY previous,node ORDER BY count(*) DESC,previous,node LIMIT 30")) {
            if let Ok(mut rows) = stmt.query([&app, &traffic, &start_ms as &dyn rusqlite::ToSql, &end_ms]) {
                while let Ok(Some(r)) = rows.next() {
                    paths.push(json!([r.get::<_, String>(0).unwrap_or_default(), r.get::<_, String>(1).unwrap_or_default(), r.get::<_, i64>(2).unwrap_or(0)]));
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(&format!(
            "{cte}SELECT name,value,count(*) FROM events WHERE app=?1 AND traffic=?2 AND occurred>=?3 AND occurred<?4 AND name NOT IN ('heartbeat','session_duration') GROUP BY name,value ORDER BY count(*) DESC LIMIT 50")) {
            if let Ok(mut rows) = stmt.query([&app, &traffic, &start_ms as &dyn rusqlite::ToSql, &end_ms]) {
                while let Ok(Some(r)) = rows.next() {
                    features.push(json!([r.get::<_, String>(0).unwrap_or_default(), r.get::<_, String>(1).unwrap_or_default(), r.get::<_, i64>(2).unwrap_or(0)]));
                }
            }
        }
    }
    let observed = conn.query_row("SELECT 1 FROM main.installs WHERE app=?1 AND traffic=?2 LIMIT 1", [&app, &traffic], |_| Ok(true)).unwrap_or(false);
    Some(json!({"daily": daily, "totals": totals, "versions": versions, "cohorts": cohorts,
        "paths": paths, "features": features, "observed": observed, "path_start": win}))
}

fn csv_response(daily: &[Value], start: NaiveDate, end: NaiveDate) -> Response {
    let mut csv = String::from("\u{feff}日期 UTC,电视会话次数,电视前台秒数,手机启动次数,连接成功次数,清理完成次数\n");
    for row in daily {
        csv.push_str(&format!("{},{},{},0,0,0\n", row["day"].as_str().unwrap_or(""),
            row["sessions"].as_i64().unwrap_or(0), row["seconds"].as_i64().unwrap_or(0)));
    }
    let mut out = Response::new(Body::from(csv));
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    out.headers_mut().insert(header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"gentv-{start}-{end}.csv\"")).unwrap());
    out
}

pub fn render(cfg: &Config, auth: Option<&str>, path: &str, query: &str) -> Response {
    use crate::ops::authed;
    if !authed(auth, cfg) {
        let mut out = Response::new(Body::from("请使用报表账户登录。"));
        *out.status_mut() = StatusCode::UNAUTHORIZED;
        out.headers_mut().insert(header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"GenTV Reports\", charset=\"UTF-8\""));
        return out;
    }
    let pairs = crate::http::query_pairs(query);
    let today = Utc::now().date_naive();
    let end = pairs.get("end").and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).unwrap_or(today);
    let start = pairs.get("start").and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .unwrap_or_else(|| end - Duration::days(6));
    if start > end || end > today || (end - start).num_days() > 365 {
        let mut out = Response::new(Body::from("日期无效"));
        *out.status_mut() = StatusCode::BAD_REQUEST;
        return out;
    }
    let app = match pairs.get("app").map(String::as_str) {
        Some("gentv_mobile") => "gentv_mobile", Some("gentv_agent") => "gentv_agent", _ => "gentv_tv",
    };
    let traffic = match pairs.get("traffic").map(String::as_str) { Some("unverified") => "unverified", _ => "production" };
    let details = pairs.get("details").map(String::as_str) != Some("0");
    let growth = collect(&cfg.state, start, end, app, traffic, details);

    if path.ends_with(".csv") {
        let daily = growth.as_ref().map(|g| g["daily"].as_array().cloned().unwrap_or_default()).unwrap_or_default();
        return csv_response(&daily, start, end);
    }

    let mut daily_rows: Vec<Vec<String>> = Vec::new();
    let mut cards: Vec<(&str, String, String)> = Vec::new();
    if let Some(g) = &growth {
        let t = &g["totals"];
        cards = vec![
            ("新增去重实例", format!("{}", t["new"].as_i64().unwrap_or(0)), "匿名安装 ID · MAC 优先".into()),
            ("区间活跃实例", format!("{}", t["active"].as_i64().unwrap_or(0)),
                format!("MAC 去重 {} · ID 回退 {}", t["mac_active"].as_i64().unwrap_or(0), t["fallback_active"].as_i64().unwrap_or(0))),
            ("结束日 DAU", format!("{}", t["dau"].as_i64().unwrap_or(0)), "结束日去重".into()),
            ("结束日 WAU / MAU", format!("{} / {}", t["wau"].as_i64().unwrap_or(0), t["mau"].as_i64().unwrap_or(0)), "7 / 30 天滚动去重".into()),
            ("累计前台时长", duration(t["seconds"].as_i64().unwrap_or(0)), "仅前台增量".into()),
            ("区间会话数", format!("{}", t["sessions"].as_i64().unwrap_or(0)), "连续使用".into()),
        ];
        for row in g["daily"].as_array().into_iter().flatten().rev() {
            let sec = row["seconds"].as_i64().unwrap_or(0);
            let avg = row["average"].as_f64().unwrap_or(0.0) as i64;
            daily_rows.push(vec![row["day"].as_str().unwrap_or("").into(),
                row["new"].as_i64().unwrap_or(0).to_string(),
                row["active"].as_i64().unwrap_or(0).to_string(),
                row["sessions"].as_i64().unwrap_or(0).to_string(),
                duration(sec), duration(avg)]);
        }
    }
    let version_rows: Vec<Vec<String>> = growth.as_ref().map(|g| g["versions"].as_array().into_iter().flatten()
        .map(|v| vec![v[0].as_str().unwrap_or("").into(), v[1].as_i64().unwrap_or(0).to_string(), duration(v[2].as_i64().unwrap_or(0))]).collect())
        .unwrap_or_default();
    let cohort_rows: Vec<Vec<String>> = growth.as_ref().map(|g| g["cohorts"].as_array().into_iter().flatten().map(|c| {
        let size = c[1].as_i64().unwrap_or(0).max(1) as f64;
        let mut row = vec![c[0].as_str().unwrap_or("").into(), c[1].as_i64().unwrap_or(0).to_string()];
        for i in 2..=4 {
            row.push(match c.get(i) {
                Some(Value::Array(pair)) => format!("{:.1}% ({}/{})", pair[0].as_i64().unwrap_or(0) as f64 / size * 100.0, pair[0].as_i64().unwrap_or(0), pair[1].as_i64().unwrap_or(0)),
                _ => "未到观察日".into(),
            });
        }
        row
    }).collect()).unwrap_or_default();
    let path_rows: Vec<Vec<String>> = growth.as_ref().map(|g| g["paths"].as_array().into_iter().flatten()
        .map(|p| vec![p[0].as_str().unwrap_or("").into(), p[1].as_str().unwrap_or("").into(), p[2].as_i64().unwrap_or(0).to_string()]).collect()).unwrap_or_default();
    let feature_rows: Vec<Vec<String>> = growth.as_ref().map(|g| g["features"].as_array().into_iter().flatten()
        .map(|f| vec![f[0].as_str().unwrap_or("").into(), f[1].as_str().unwrap_or("").into(), f[2].as_i64().unwrap_or(0).to_string()]).collect()).unwrap_or_default();

    let css = "body{font:14px/1.5 system-ui,sans-serif;margin:0;padding:24px;color:#1b2430;background:#f6f8fa}h1{font-size:20px;margin:0 0 16px}.metrics{display:flex;flex-wrap:wrap;gap:12px;margin-bottom:20px}.metric{background:#fff;border:1px solid #e1e5ea;border-radius:10px;padding:12px 16px;min-width:160px}.metric span,.metric small{display:block;color:#64748b;font-size:12px}.metric strong{display:block;font-size:20px;margin:4px 0}.table-scroll{overflow-x:auto;margin-bottom:20px}table{border-collapse:collapse;background:#fff;width:100%;font-size:13px}th,td{padding:8px 12px;border-bottom:1px solid #e5e9ef;text-align:left;white-space:nowrap}th{background:#eef2f7;font-weight:600}.empty{color:#94a3b8;text-align:center}h2{font-size:16px;margin:24px 0 8px}nav a{margin-right:12px}";
    let mut html = format!("<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><title>GenTV Reports</title><style>{css}</style><body><h1>GenTV 统计报表</h1>");
    html.push_str(&format!("<nav><a href=\"?app={app}&traffic={traffic}&start={start}&end={end}\">TV</a><a href=\"?app=gentv_mobile&traffic={traffic}&start={start}&end={end}\">手机</a><a href=\"?app=gentv_agent&traffic={traffic}&start={start}&end={end}\">电视管家</a><a href=\"?app={app}&traffic=unverified&start={start}&end={end}\">未验证来源</a><a href=\"export.csv?start={start}&end={end}\">导出 CSV</a></nav>"));
    html.push_str("<section class=\"metrics\">");
    for (label, value, note) in &cards {
        html.push_str(&format!("<article class=\"metric\"><span>{}</span><strong>{}</strong><small>{}</small></article>", esc(label), esc(value.as_str()), esc(note.as_str())));
    }
    html.push_str("</section>");
    html.push_str("<h2>每日明细</h2>");
    html.push_str(&table(&["日期 · UTC", "新增", "DAU", "会话", "前台时长", "每活跃安装时长"], &daily_rows));
    html.push_str("<h2>应用版本</h2>");
    html.push_str(&table(&["应用版本", "活跃安装", "前台时长"], &version_rows));
    html.push_str("<h2>新增留存</h2>");
    html.push_str(&table(&["新增日期", "样本数", "D1 留存", "D7 留存", "D30 留存"], &cohort_rows));
    html.push_str("<h2>路径转移</h2>");
    html.push_str(&table(&["来源页面 / 操作", "下一步", "转移次数"], &path_rows));
    html.push_str("<h2>功能与事件</h2>");
    html.push_str(&table(&["事件", "取值", "次数"], &feature_rows));
    html.push_str("</body></html>");
    let mut out = Response::new(Body::from(html));
    out.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out
}
