use crate::error::{Error, Result};
use crate::paths::Paths;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Artifact {
    pub id: String,
    pub url: String,
    pub sha256: Option<String>,
    pub dest_dir: PathBuf,
    pub kind: ArtifactKind,
}

pub enum ArtifactKind {
    Zip,
    Exe { filename: String },
    File { filename: String },
}

pub fn internet_available() -> bool {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .user_agent("DevKit/0.1 (+local-dev)")
        .build();
    agent.get("https://nginx.org/").call().is_ok()
}

pub fn download_verified(url: &str, dest: &Path, expected_sha256: Option<&str>) -> Result<String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(180))
        .user_agent("DevKit/0.1 (+local-dev)")
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?;
    let mut reader = response.into_reader();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if let Some(exp) = expected_sha256 {
        if !exp.eq_ignore_ascii_case(&actual) {
            return Err(Error::Checksum {
                artifact: url.to_string(),
                expected: exp.to_ascii_lowercase(),
                actual,
            });
        }
    }
    let mut f = fs::File::create(dest)?;
    f.write_all(&bytes)?;
    Ok(actual)
}

pub fn unzip_safe(zip_path: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let file = fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut item = archive.by_index(i)?;
        let Some(enclosed) = item.enclosed_name() else {
            return Err(Error::ZipSlip {
                name: item.name().to_string(),
            });
        };
        let out = dest.join(enclosed);
        let dest_canon = dest.canonicalize().unwrap_or_else(|_| dest.to_path_buf());
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if item.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        let mut outfile = fs::File::create(&out)?;
        std::io::copy(&mut item, &mut outfile)?;
        let _ = dest_canon;
    }
    unwrap_single_dir(dest)?;
    Ok(())
}

fn unwrap_single_dir(dest: &Path) -> Result<()> {
    let entries: Vec<_> = fs::read_dir(dest)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != ".gitkeep")
        .collect();
    if entries.len() != 1 {
        return Ok(());
    }
    let only = entries[0].path();
    if !only.is_dir() {
        return Ok(());
    }
    let tmp = dest
        .parent()
        .unwrap_or(dest)
        .join(format!(".unwrap-{}", dest.file_name().unwrap().to_string_lossy()));
    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::rename(&only, &tmp)?;
    for child in fs::read_dir(&tmp)? {
        let child = child?;
        let target = dest.join(child.file_name());
        fs::rename(child.path(), target)?;
    }
    let _ = fs::remove_dir_all(tmp);
    Ok(())
}

fn github_latest_body(repo: &str) -> Result<String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    agent
        .get(&url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))
}

/// MinGit portable de 64 bits. Excluye busybox y arm64.
pub fn is_mingit_64_zip(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("mingit-")
        && lower.ends_with("-64-bit.zip")
        && !lower.contains("busybox")
}

/// Elige el zip MinGit 64-bit del JSON de un release y exige `digest` sha256.
pub fn pick_mingit_zip(body: &str) -> Result<(String, String)> {
    let json: serde_json::Value = serde_json::from_str(body)?;
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| Error::msg("release de git sin assets"))?;
    for asset in assets {
        let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if !is_mingit_64_zip(name) {
            continue;
        }
        let url = asset
            .get("browser_download_url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| Error::msg("MinGit sin url"))?;
        let sha = asset
            .get("digest")
            .and_then(|d| d.as_str())
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| Error::msg(format!("MinGit {name} sin sha256")))?;
        return Ok((url.to_string(), sha.to_string()));
    }
    Err(Error::msg(
        "no hay MinGit 64-bit.zip en el release de git-for-windows",
    ))
}

pub fn git_mingit_zip() -> Result<(String, String)> {
    pick_mingit_zip(&github_latest_body("git-for-windows/git")?)
}

pub fn github_latest_asset(repo: &str, name_contains: &[&str]) -> Result<(String, Option<String>)> {
    let body = github_latest_body(repo)?;
    let json: serde_json::Value = serde_json::from_str(&body)?;
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    for asset in assets {
        let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        if name_contains.iter().all(|p| lower.contains(&p.to_ascii_lowercase())) {
            let url = asset
                .get("browser_download_url")
                .and_then(|u| u.as_str())
                .ok_or_else(|| Error::msg(format!("asset sin url en {repo}")))?;
            let sha = asset
                .get("digest")
                .and_then(|d| d.as_str())
                .and_then(|d| d.strip_prefix("sha256:"))
                .map(|s| s.to_string());
            return Ok((url.to_string(), sha));
        }
    }
    Err(Error::msg(format!(
        "no hay asset que coincida en {repo}: {name_contains:?}"
    )))
}

pub fn php_nts_from_releases(major: &str) -> Result<(String, String, String)> {
    let url = "https://windows.php.net/downloads/releases/releases.json";
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    let body = agent
        .get(url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let json: serde_json::Value = serde_json::from_str(&body)?;
    let rel = json
        .get(major)
        .ok_or_else(|| Error::msg(format!("PHP {major} no está en releases.json")))?;
    let version = rel
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or(major)
        .to_string();
    crate::php_version::validate_downloaded_version(&version, major)?;
    let keys = ["nts-vs17-x64", "nts-vs16-x64", "nts-vc15-x64"];
    for key in keys {
        if let Some(zip) = rel.get(key).and_then(|k| k.get("zip")) {
            let path = zip
                .get("path")
                .and_then(|p| p.as_str())
                .ok_or_else(|| Error::msg("php zip path"))?;
            let sha = zip
                .get("sha256")
                .and_then(|p| p.as_str())
                .ok_or_else(|| Error::msg("php zip sha256"))?;
            let full = format!("https://windows.php.net/downloads/releases/{path}");
            return Ok((version, full, sha.to_string()));
        }
    }
    Err(Error::msg(format!("no hay build NTS x64 para PHP {major}")))
}

pub fn node_lts_zip() -> Result<(String, String, String)> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    let body = agent
        .get("https://nodejs.org/dist/index.json")
        .call()
        .map_err(|e| Error::Http(e.to_string()))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let index: serde_json::Value = serde_json::from_str(&body)?;
    let arr = index.as_array().ok_or_else(|| Error::msg("index.json node"))?;
    let lts = arr
        .iter()
        .find(|v| v.get("lts").map(|l| !l.is_null() && l.as_bool() != Some(false)).unwrap_or(false) && v.get("lts").is_some())
        .or_else(|| arr.iter().find(|v| v.get("lts").map(|l| l.is_string()).unwrap_or(false)))
        .ok_or_else(|| Error::msg("no hay LTS en nodejs.org"))?;
    let version = lts
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::msg("node version"))?
        .to_string();
    let shasums_url = format!("https://nodejs.org/dist/{version}/SHASUMS256.txt");
    let shasums = agent
        .get(&shasums_url)
        .call()
        .map_err(|e| Error::Http(e.to_string()))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let filename = format!("node-{version}-win-x64.zip");
    for line in shasums.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(hash), Some(file)) = (parts.next(), parts.next()) {
            if file == filename || file.ends_with(&filename) {
                let url = format!("https://nodejs.org/dist/{version}/{filename}");
                return Ok((version, url, hash.to_string()));
            }
        }
    }
    Err(Error::msg(format!("no está {filename} en SHASUMS256")))
}

/// Elige el tar.gz `install_only` de CPython para un major y triple Windows.
/// Exige sha256 (digest del asset o un asset hermano `.sha256`).
pub fn pick_python_install_only(
    body: &str,
    major: &str,
    triple: &str,
) -> Result<(String, String, String)> {
    let json: serde_json::Value = serde_json::from_str(body)?;
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| Error::msg("release de python-build-standalone sin assets"))?;

    let prefix = format!("cpython-{major}.");
    let needle = format!("-{triple}-install_only.tar.gz");
    let mut chosen: Option<(String, String, Option<String>)> = None;
    for asset in assets {
        let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with(&prefix.to_ascii_lowercase()) {
            continue;
        }
        if !lower.ends_with(&needle.to_ascii_lowercase()) {
            continue;
        }
        // Evitar install_only_stripped u otras variantes.
        if lower.contains("install_only_stripped") || lower.contains("full") {
            continue;
        }
        let url = asset
            .get("browser_download_url")
            .and_then(|u| u.as_str())
            .ok_or_else(|| Error::msg(format!("Python {name} sin url")))?
            .to_string();
        let sha = asset
            .get("digest")
            .and_then(|d| d.as_str())
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .map(|s| s.to_string());
        chosen = Some((name.to_string(), url, sha));
        break;
    }
    let (name, url, digest) = chosen.ok_or_else(|| {
        Error::msg(format!(
            "no hay cpython-{major}.*-{triple}-install_only.tar.gz en el release"
        ))
    })?;

    let sha = if let Some(s) = digest {
        s
    } else {
        let sha_name = format!("{name}.sha256");
        let mut found = None;
        for asset in assets {
            let n = asset.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if n.eq_ignore_ascii_case(&sha_name) || n.eq_ignore_ascii_case(&format!("{name}.sha256.txt")) {
                let sha_url = asset
                    .get("browser_download_url")
                    .and_then(|u| u.as_str())
                    .ok_or_else(|| Error::msg(format!("asset sha256 sin url: {n}")))?;
                found = Some(sha_url.to_string());
                break;
            }
        }
        let Some(sha_url) = found else {
            return Err(Error::msg(format!(
                "Python {name} sin sha256 (ni digest ni asset hermano)"
            )));
        };
        fetch_sha256_text(&sha_url)?
    };

    Ok((name, url, sha))
}

fn fetch_sha256_text(url: &str) -> Result<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    let body = agent
        .get(url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let hash = body
        .split_whitespace()
        .next()
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| Error::msg(format!("sha256 inválido en {url}")))?;
    Ok(hash.to_ascii_lowercase())
}

pub fn python_install_only_zip(major: &str) -> Result<(String, String, String)> {
    let triple = crate::python_version::host_python_triple().map_err(Error::msg)?;
    let body = github_latest_body("astral-sh/python-build-standalone")?;
    let (_name, url, sha) = pick_python_install_only(&body, major, triple)?;
    Ok((major.to_string(), url, sha))
}

/// Igual que `python_install_only_zip`, pero el primer campo es el stamp del asset (p. ej. `3.13.2+20250205`).
pub fn python_install_only_latest(major: &str, triple: &str) -> Result<(String, String, String)> {
    let body = github_latest_body("astral-sh/python-build-standalone")?;
    let (name, url, sha) = pick_python_install_only(&body, major, triple)?;
    let stamp = name
        .trim_start_matches("cpython-")
        .split('-')
        .next()
        .unwrap_or(major)
        .to_string();
    Ok((stamp, url, sha))
}

/// Extrae un `.tar.gz` rechazando rutas fuera de `dest` (zip-slip).
pub fn untar_gz_safe(archive_path: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let file = fs::File::open(archive_path)?;
    let dec = GzDecoder::new(file);
    let mut archive = tar::Archive::new(dec);
    let dest_canon = dest.canonicalize().unwrap_or_else(|_| dest.to_path_buf());
    for entry in archive.entries().map_err(|e| Error::msg(e.to_string()))? {
        let mut entry = entry.map_err(|e| Error::msg(e.to_string()))?;
        let path = entry
            .path()
            .map_err(|e| Error::msg(e.to_string()))?
            .into_owned();
        if path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Error::ZipSlip {
                name: path.to_string_lossy().into_owned(),
            });
        }
        let out = dest.join(&path);
        if !out.starts_with(dest) {
            return Err(Error::ZipSlip {
                name: path.to_string_lossy().into_owned(),
            });
        }
        // Comprobar también tras canonicalize del padre.
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
            let parent_canon = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
            if !parent_canon.starts_with(&dest_canon) && !out.starts_with(dest) {
                return Err(Error::ZipSlip {
                    name: path.to_string_lossy().into_owned(),
                });
            }
        }
        entry.unpack(&out).map_err(|e| Error::msg(e.to_string()))?;
    }
    unwrap_single_dir(dest)?;
    Ok(())
}

/// Componentes del toolchain Rust para Windows (rustc, cargo, rust-std, rust-mingw).
/// Devuelve `(componente, url tar.gz, sha256)` del canal estable; sin rust-docs.
/// Usa el target `x86_64-pc-windows-gnu` (autocontenido, no pide MSVC).
pub fn rust_toolchain_components() -> Result<Vec<(String, String, String)>> {
    const TRIPLE: &str = "x86_64-pc-windows-gnu";
    const PARTS: &[&str] = &["rustc", "cargo", "rust-std", "rust-mingw"];
    let url = "https://static.rust-lang.org/dist/channel-rust-stable.toml";
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    let body = agent
        .get(url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let doc: toml::Value = toml::from_str(&body).map_err(|e| Error::msg(e.to_string()))?;
    let mut out = Vec::new();
    for part in PARTS {
        let section = doc
            .get("pkg")
            .and_then(|p| p.get(*part))
            .and_then(|p| p.get("target"))
            .and_then(|t| t.get(TRIPLE));
        let (Some(url), Some(hash)) = (
            section.and_then(|s| s.get("url")).and_then(|u| u.as_str()),
            section.and_then(|s| s.get("hash")).and_then(|h| h.as_str()),
        ) else {
            return Err(Error::msg(format!("rust {part}: sin build para {TRIPLE}")));
        };
        out.push((part.to_string(), url.to_string(), hash.to_string()));
    }
    Ok(out)
}

pub fn composer_latest() -> Result<(String, String)> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .user_agent("DevKit/0.1")
        .build();
    let sha = agent
        .get("https://getcomposer.org/download/latest-stable/composer.phar.sha256sum")
        .call()
        .map_err(|e| Error::Http(e.to_string()))?
        .into_string()
        .map_err(|e| Error::Http(e.to_string()))?;
    let hash = sha
        .split_whitespace()
        .next()
        .ok_or_else(|| Error::msg("composer sha256sum vacío"))?
        .to_string();
    Ok((
        "https://getcomposer.org/download/latest-stable/composer.phar".into(),
        hash,
    ))
}

const CA_BUNDLE_URL: &str = "https://curl.se/ca/cacert.pem";
const PEM_BEGIN_MARKER: &str = "-----BEGIN CERTIFICATE-----";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaBundleStatus {
    Present,
    Downloaded,
    GitFallback,
    Unavailable,
}

fn has_valid_pem_file(path: &Path) -> bool {
    path.is_file()
        && fs::read_to_string(path)
            .map(|s| s.contains("BEGIN CERTIFICATE"))
            .unwrap_or(false)
}

fn write_atomic(tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(tmp_dir)?;
    let tmp_path = tmp_dir.join(format!("cacert-{}.pem.tmp", std::process::id()));
    let mut f = fs::File::create(&tmp_path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    if fs::rename(&tmp_path, dest).is_err() {
        fs::copy(&tmp_path, dest)?;
        let _ = fs::remove_file(&tmp_path);
    }
    Ok(())
}

fn fetch_ca_bundle() -> Result<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .user_agent("DevKit/0.1 (+local-dev)")
        .build();
    let response = agent
        .get(CA_BUNDLE_URL)
        .call()
        .map_err(|e| Error::Http(format!("{CA_BUNDLE_URL}: {e}")))?;
    let mut bytes = Vec::new();
    response.into_reader().read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn git_ca_bundle_path(paths: &Paths) -> PathBuf {
    paths
        .bin
        .join("git")
        .join("ucrt64")
        .join("etc")
        .join("ssl")
        .join("certs")
        .join("ca-bundle.crt")
}

pub fn ensure_ca_bundle_git_fallback(paths: &Paths) -> Result<bool> {
    let dest = paths.ca_bundle();
    if has_valid_pem_file(&dest) {
        return Ok(true);
    }
    let git_ca = git_ca_bundle_path(paths);
    if has_valid_pem_file(&git_ca) {
        let bytes = fs::read(&git_ca)?;
        write_atomic(&paths.tmp, &dest, &bytes)?;
        return Ok(true);
    }
    Ok(false)
}

fn ensure_ca_bundle_with<F>(paths: &Paths, fetch: F) -> Result<CaBundleStatus>
where
    F: FnOnce() -> Result<Vec<u8>>,
{
    let dest = paths.ca_bundle();
    if has_valid_pem_file(&dest) {
        return Ok(CaBundleStatus::Present);
    }
    if let Ok(bytes) = fetch() {
        if let Ok(text) = std::str::from_utf8(&bytes) {
            if text.contains(PEM_BEGIN_MARKER) {
                write_atomic(&paths.tmp, &dest, &bytes)?;
                return Ok(CaBundleStatus::Downloaded);
            }
        }
    }
    if ensure_ca_bundle_git_fallback(paths)? {
        return Ok(CaBundleStatus::GitFallback);
    }
    Ok(CaBundleStatus::Unavailable)
}

pub fn ensure_ca_bundle_status(paths: &Paths) -> Result<CaBundleStatus> {
    ensure_ca_bundle_with(paths, fetch_ca_bundle)
}

pub fn ensure_ca_bundle(paths: &Paths) -> Result<bool> {
    Ok(!matches!(
        ensure_ca_bundle_status(paths)?,
        CaBundleStatus::Unavailable
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut archive = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, bytes) in files {
            archive.start_file(*name, opts).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap();
    }

    #[test]
    fn pick_mingit_zip_skips_busybox_and_requires_sha256() {
        let body = r#"{
            "assets": [
                {"name": "MinGit-2.56.0.3-busybox-64-bit.zip", "browser_download_url": "https://example.test/busy.zip", "digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                {"name": "MinGit-2.56.0.3-arm64.zip", "browser_download_url": "https://example.test/arm.zip", "digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
                {"name": "MinGit-2.56.0.3-64-bit.zip", "browser_download_url": "https://example.test/mingit.zip", "digest": "sha256:2e5619966e588fde5f8122c5557cad50c0fbafcaed736689f40ec1dfb1d78ea7"}
            ]
        }"#;
        let (url, sha) = pick_mingit_zip(body).unwrap();
        assert_eq!(url, "https://example.test/mingit.zip");
        assert_eq!(sha, "2e5619966e588fde5f8122c5557cad50c0fbafcaed736689f40ec1dfb1d78ea7");

        let missing_sha = r#"{"assets":[{"name":"MinGit-2.56.0.3-64-bit.zip","browser_download_url":"https://example.test/mingit.zip"}]}"#;
        assert!(pick_mingit_zip(missing_sha).is_err());
    }

    #[test]
    fn unzip_safe_rejects_parent_path() {
        let root = tempfile::tempdir().unwrap();
        let zip_path = root.path().join("slip.zip");
        write_zip(&zip_path, &[("../evil.txt", b"nope")]);
        let dest = root.path().join("out");
        let err = unzip_safe(&zip_path, &dest).unwrap_err();
        assert!(matches!(err, Error::ZipSlip { .. }), "{err}");
        assert!(!root.path().join("evil.txt").exists());
        assert!(!dest.join("evil.txt").exists());
    }

    #[test]
    fn pick_python_install_only_requires_sha_and_arch() {
        let body = r#"{
            "assets": [
                {"name": "cpython-3.13.2+20250205-aarch64-pc-windows-msvc-install_only.tar.gz", "browser_download_url": "https://example.test/arm.tgz", "digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                {"name": "cpython-3.13.2+20250205-x86_64-pc-windows-msvc-install_only_stripped.tar.gz", "browser_download_url": "https://example.test/strip.tgz", "digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
                {"name": "cpython-3.13.2+20250205-x86_64-pc-windows-msvc-install_only.tar.gz", "browser_download_url": "https://example.test/py.tgz", "digest": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"},
                {"name": "cpython-3.12.8+20250205-x86_64-pc-windows-msvc-install_only.tar.gz", "browser_download_url": "https://example.test/py312.tgz", "digest": "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"}
            ]
        }"#;
        let (name, url, sha) =
            pick_python_install_only(body, "3.13", "x86_64-pc-windows-msvc").unwrap();
        assert!(name.contains("3.13"));
        assert!(name.contains("x86_64"));
        assert!(!name.contains("stripped"));
        assert_eq!(url, "https://example.test/py.tgz");
        assert_eq!(sha, "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc");

        let arm = pick_python_install_only(body, "3.13", "aarch64-pc-windows-msvc").unwrap();
        assert!(arm.0.contains("aarch64"));
        assert!(!arm.0.contains("x86_64"));

        let no_sha = r#"{"assets":[
            {"name":"cpython-3.13.2+20250205-x86_64-pc-windows-msvc-install_only.tar.gz","browser_download_url":"https://example.test/py.tgz"}
        ]}"#;
        assert!(pick_python_install_only(no_sha, "3.13", "x86_64-pc-windows-msvc").is_err());
    }

    #[test]
    fn unzip_safe_flattens_single_root_dir() {
        let root = tempfile::tempdir().unwrap();
        let zip_path = root.path().join("nginx.zip");
        write_zip(
            &zip_path,
            &[
                ("nginx-1.28.2/nginx.exe", b"nginx"),
                ("nginx-1.28.2/conf/nginx.conf", b"conf"),
            ],
        );
        let dest = root.path().join("nginx");
        unzip_safe(&zip_path, &dest).unwrap();
        assert_eq!(fs::read(dest.join("nginx.exe")).unwrap(), b"nginx");
        assert_eq!(fs::read(dest.join("conf").join("nginx.conf")).unwrap(), b"conf");
        assert!(!dest.join("nginx-1.28.2").exists());
    }

    #[test]
    fn ensure_ca_bundle_keeps_existing_valid_bundle() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());
        fs::create_dir_all(paths.ca_bundle().parent().unwrap()).unwrap();
        let existing = b"-----BEGIN CERTIFICATE-----\nEXISTING\n-----END CERTIFICATE-----\n";
        fs::write(paths.ca_bundle(), existing).unwrap();

        let status = ensure_ca_bundle_with(&paths, || -> Result<Vec<u8>> {
            panic!("no debe intentar red si el bundle ya existe");
        })
        .unwrap();
        assert_eq!(status, CaBundleStatus::Present);
        assert_eq!(fs::read(paths.ca_bundle()).unwrap(), existing);
    }

    #[test]
    fn ensure_ca_bundle_validates_and_writes_downloaded_pem() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());
        let pem = b"-----BEGIN CERTIFICATE-----\nMOZILLA\n-----END CERTIFICATE-----\n";

        let status = ensure_ca_bundle_with(&paths, || Ok(pem.to_vec())).unwrap();
        assert_eq!(status, CaBundleStatus::Downloaded);
        assert_eq!(fs::read(paths.ca_bundle()).unwrap(), pem);
    }

    #[test]
    fn ensure_ca_bundle_falls_back_to_git_when_download_fails_or_invalid() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());
        let git_ca = git_ca_bundle_path(&paths);
        fs::create_dir_all(git_ca.parent().unwrap()).unwrap();
        let git_pem = b"-----BEGIN CERTIFICATE-----\nGITCA\n-----END CERTIFICATE-----\n";
        fs::write(&git_ca, git_pem).unwrap();

        let status =
            ensure_ca_bundle_with(&paths, || Ok(b"<html>not a pem</html>".to_vec())).unwrap();
        assert_eq!(status, CaBundleStatus::GitFallback);
        assert_eq!(fs::read(paths.ca_bundle()).unwrap(), git_pem);
    }

    #[test]
    fn ensure_ca_bundle_returns_unavailable_without_error_when_nothing_works() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());

        let status = ensure_ca_bundle_with(&paths, || Err(Error::msg("offline"))).unwrap();
        assert_eq!(status, CaBundleStatus::Unavailable);
        assert!(!paths.ca_bundle().exists());
    }
}
