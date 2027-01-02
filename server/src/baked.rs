//! The self-hosted update channel is the signed output, independent of upstream versions.
use crate::apk::{self, ApkKind, Paths};
use crate::util;
use apk_info_axml::AXML;
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

pub const PREFIX: &str = "gentv-baked-";
pub const HOME: &str = "assets/launcher/gentv-home.apk";
pub const HOME_MANIFEST: &str = "assets/launcher/build-manifest.json";

#[derive(Clone)]
pub struct Release {
    kind: ApkKind,
    package: String,
    version: String,
    code: u32,
    sdk: u32,
    size: u64,
    pub hash: String,
    pub signer: String,
    pub bases: String,
}

fn entry(file: &mut zip::ZipArchive<File>, name: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.by_name(name)
        .map_err(|_| format!("APK 缺少 {name}"))?
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max {
        return Err(format!("APK 中的 {name} 过大"));
    }
    Ok(bytes)
}

impl Release {
    pub fn inspect(paths: &Paths, path: &Path, kind: ApkKind) -> Result<Self, String> {
        let size = util::regular_size(path).map_err(|e| e.to_string())?;
        let max = match kind {
            ApkKind::Tv => 128,
            ApkKind::Phone => 200,
        } * 1024
            * 1024;
        if size == 0 || size > max {
            return Err("APK 大小超出客户端限制".into());
        }
        let signer = apk::verify_apk(paths, path)?;
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        let manifest = entry(&mut zip, "AndroidManifest.xml", 2 * 1024 * 1024)?;
        let xml = AXML::new(&mut manifest.as_slice(), None).map_err(|_| "无法读取 APK 清单")?;
        let attr = |tag, name| xml.get_attribute_value(tag, name, None);
        let number = |tag, name| {
            attr(tag, name)
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("APK 清单缺少有效的 {name}"))
        };
        let package = attr("manifest", "package").ok_or("缺少 APK 包名")?;
        let version = attr("manifest", "versionName").ok_or("缺少 APK 版本")?;
        let code = number("manifest", "versionCode")?;
        let sdk = number("uses-sdk", "minSdkVersion")?;
        let compatible = match kind {
            ApkKind::Tv => package == "com.gentv.tv",
            ApkKind::Phone => {
                matches!(
                    package.as_str(),
                    "com.gentv.mobile" | "com.gentv.mobile.debug"
                ) && sdk >= 26
            }
        };
        if !compatible
            || !crate::update::numeric_version(&version)
            || attr("manifest", "versionCodeMajor").is_some_and(|v| v != "0")
            || attr("application", "debuggable").is_some_and(|v| v != "false" && v != "0")
        {
            return Err("模板的包名、版本或调试属性不符合群晖要求".into());
        }
        let pinned = entry(&mut zip, apk::ASSET_ROOT, 4096)?;
        if pinned != entry(&mut zip, apk::ASSET, 4096)? {
            return Err("成品中的 API 地址不一致".into());
        }
        let bases = std::str::from_utf8(&pinned)
            .map_err(|_| "API 地址编码无效")?
            .trim();
        if apk::normalize_baked_urls(bases)? != bases {
            return Err("成品中的 API 地址无效".into());
        }
        let hash = util::file_sha256(path).map_err(|e| e.to_string())?;
        Ok(Self {
            kind,
            package,
            version,
            code,
            sdk,
            size,
            hash,
            signer,
            bases: bases.into(),
        })
    }

    pub fn filename(&self) -> String {
        format!("{PREFIX}{}-{}.apk", self.kind.key(), self.hash)
    }

    pub fn manifest(&self) -> Value {
        let url = format!(
            "{}releases/{}",
            self.bases.lines().next().unwrap(),
            self.filename()
        );
        let mut value = match self.kind {
            ApkKind::Tv => json!({
                "versionCode":self.code, "versionName":self.version, "minSdk":self.sdk,
                "sizeBytes":self.size, "url":url,
            }),
            ApkKind::Phone => json!({
                "version_code":self.code, "version":self.version, "min_sdk":self.sdk,
                "size_bytes":self.size, "apk_url":url,
            }),
        };
        value["packageName"] = json!(self.package);
        value["signingCertificateSha256"] = json!(self.signer);
        value["sha256"] = json!(self.hash);
        value
    }
}

// Avoid launching Java and hashing the entire APK on every update check. The cache
// is per server, in memory only. A restart or file replacement requires verification.
#[derive(PartialEq)]
struct Identity {
    size: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

fn identity(meta: fs::Metadata) -> Result<Identity, String> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    if !meta.is_file() {
        return Err("成品不是普通文件".into());
    }
    Ok(Identity {
        size: meta.len(),
        modified: meta.modified().map_err(|e| e.to_string())?,
        #[cfg(unix)]
        inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
    })
}

#[derive(Default)]
pub struct Cache {
    entries: [Mutex<Option<(Identity, Result<Release, String>)>>; 2],
}

impl Cache {
    pub fn current(
        &self,
        paths: &Paths,
        kind: ApkKind,
        settings: &crate::settings::Settings,
    ) -> Result<Option<(Release, File)>, String> {
        let found = self.open(paths, kind)?;
        if found.as_ref().is_some_and(|(r, _)| r.bases != settings.api_bases().join("\n")) {
            return Err("成品地址已过期".into());
        }
        Ok(found)
    }

    pub fn info(&self, paths: &Paths, kind: ApkKind, settings: &crate::settings::Settings) -> (bool, u64, String) {
        match self.current(paths, kind, settings) {
            Ok(Some((release, _))) => (true, release.size, release.bases),
            _ => (false, 0, String::new()),
        }
    }

    // Hold an open handle so an atomic re-bake cannot serve new bytes at an old URL.
    pub fn open(&self, paths: &Paths, kind: ApkKind) -> Result<Option<(Release, File)>, String> {
        let path = paths.output(kind);
        let mut slot = self.entries[kind as usize]
            .lock()
            .map_err(|_| "成品状态不可用")?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *slot = None;
                return Ok(None);
            }
            Err(e) => return Err(e.to_string()),
        };
        let id = identity(meta)?;
        let file = File::open(&path).map_err(|e| e.to_string())?;
        if id != identity(file.metadata().map_err(|e| e.to_string())?)? {
            return Err("成品已更换".into());
        }
        if let Some((key, result)) = slot.as_ref() {
            if key == &id {
                return result.clone().map(|r| Some((r, file)));
            }
        }
        let result = Release::inspect(paths, &path, kind);
        if id != identity(fs::symlink_metadata(&path).map_err(|e| e.to_string())?)? {
            return Err("成品已更换".into());
        }
        *slot = Some((id, result.clone()));
        result.map(|r| Some((r, file)))
    }
}

#[cfg(test)]
mod tests;
