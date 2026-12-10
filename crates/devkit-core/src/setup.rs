use crate::download::{
    composer_latest, download_verified, ensure_ca_bundle_git_fallback, ensure_ca_bundle_status,
    git_mingit_zip, github_latest_asset, node_lts_zip, php_nts_from_releases,
    python_install_only_zip, untar_gz_safe, unzip_safe, CaBundleStatus,
};
use crate::error::{Error, Result};
use crate::paths::{AppConfig, Paths};
use crate::php::{write_default_index, write_mysql_ini, write_php_ini, write_redis_conf};
use crate::secrets::redis_password;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

const NGINX_URL: &str = "https://nginx.org/download/nginx-1.28.2.zip";
const NGINX_SHA: &str = "6af87a4a0968111ff22a9bc75e32f4abb01ca2fe8c8ee3507d344fdbded8f7ad";
const MARIADB_URL: &str =
    "https://archive.mariadb.org/mariadb-11.4.8/winx64-packages/mariadb-11.4.8-winx64.zip";
const MARIADB_SHA: &str = "ed86e93157af46317bb49161451c2ec258498a6fa8e68ca821ef1d780d855e6b";

pub struct SetupReport {
    pub lines: Vec<String>,
}

impl SetupReport {
    fn push(&mut self, s: impl Into<String>) {
        let line = s.into();
        println!("{line}");
        self.lines.push(line);
    }
}

pub fn run_setup(
    paths: &Paths,
    cfg: &AppConfig,
    full: bool,
    php_major: Option<&str>,
    python_major: Option<&str>,
) -> Result<SetupReport> {
    paths.ensure()?;
    write_default_index(paths)?;
    let mut report = SetupReport { lines: Vec::new() };
    let php_major = php_major.unwrap_or(cfg.php_version.as_str());
    let python_major = python_major.unwrap_or(cfg.python_version.as_str());
    let offline = paths.root.join("offline");
    let bundled = offline_bundle_ready(&offline);
    let online = bundled && crate::download::internet_available();
    let mut used_bundle = false;

    if !full && prefer_bundled_stack(online, bundled) {
        report.push(
            "sin internet: usando Nginx, PHP, MariaDB, Composer, Node, Git y Python del instalador",
        );
        import_offline_bundle(&offline, paths)?;
        used_bundle = true;
    } else if !full && bundled {
        report.push("hay internet: descargando Nginx, PHP, MariaDB, Composer, Node, Git y Python");
    }

    if let Err(err) = install_components(paths, cfg, full, php_major, python_major, &mut report) {
        if !full && bundled && !used_bundle {
            report.push("la descarga falló: usando los binarios del instalador");
            import_offline_bundle(&offline, paths)?;
            install_components(paths, cfg, full, php_major, python_major, &mut report)?;
        } else {
            return Err(err);
        }
    }

    if bundled {
        let _ = fs::remove_dir_all(&offline);
    }
    Ok(report)
}

fn report_ca_bundle(paths: &Paths, report: &mut SetupReport) -> Result<CaBundleStatus> {
    let status = ensure_ca_bundle_status(paths)?;
    let msg = match status {
        CaBundleStatus::Present => "bundle CA: ya presente",
        CaBundleStatus::Downloaded => "bundle CA: descargado",
        CaBundleStatus::GitFallback => "bundle CA: usando el de Git",
        CaBundleStatus::Unavailable => "bundle CA: no disponible",
    };
    report.push(msg);
    Ok(status)
}

fn install_components(
    paths: &Paths,
    cfg: &AppConfig,
    full: bool,
    php_major: &str,
    python_major: &str,
    report: &mut SetupReport,
) -> Result<()> {
    let ca_status = report_ca_bundle(paths, report)?;
    install_nginx(paths, report)?;
    install_php(paths, php_major, cfg, report)?;
    install_mariadb(paths, cfg, report)?;
    install_adminer(paths, report)?;
    install_node(paths, report)?;
    install_git(paths, report)?;
    if ca_status == CaBundleStatus::Unavailable && ensure_ca_bundle_git_fallback(paths)? {
        report.push("bundle CA: usando el de Git");
    }
    install_python(paths, python_major, report)?;

    if full {
        install_redis(paths, cfg, report)?;
        install_mailpit(paths, report)?;
        install_mkcert(paths, report)?;
        install_composer(paths, report)?;
    } else {
        install_composer(paths, report)?;
        report.push("setup básico listo (Nginx, PHP, MariaDB, Composer, Node, Git y Python). Setup completo añade Redis, Mailpit y mkcert; otras majors van con --php / --python");
    }

    let _ = crate::secrets::mysql_credentials(paths)?;
    report.push(
        "MariaDB: usuario root sin contraseña por defecto (editable en el panel / secrets)",
    );
    Ok(())
}

/// Con internet se descarga. Sin internet, y si el instalador trae `offline/`, se usa esa copia.
pub fn prefer_bundled_stack(internet: bool, bundle_present: bool) -> bool {
    bundle_present && !internet
}

fn offline_bundle_ready(offline: &std::path::Path) -> bool {
    offline.join("bin").join("nginx").join("nginx.exe").is_file()
}

fn import_offline_bundle(offline: &std::path::Path, paths: &Paths) -> Result<()> {
    copy_dir_contents(&offline.join("bin"), &paths.bin)?;
    let www = offline.join("www");
    if www.is_dir() {
        copy_dir_contents(&www, &paths.www)?;
    }
    paths.ensure_composer_shim()?;
    Ok(())
}

fn copy_dir_contents(src: &std::path::Path, dest: &std::path::Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_contents(&entry.path(), &to)?;
        } else {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn install_nginx(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    let exe = paths.nginx_exe();
    if exe.exists() {
        report.push("nginx: ya instalado");
        return Ok(());
    }
    let zip = paths.tmp.join("nginx-1.28.2.zip");
    if !zip.exists() {
        report.push("nginx: descargando zip oficial…");
        download_verified(NGINX_URL, &zip, Some(NGINX_SHA))?;
    } else {
        // still verify if we already have it from a previous attempt
        let bytes = fs::read(&zip)?;
        use sha2::{Digest, Sha256};
        let actual = hex::encode(Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(NGINX_SHA) {
            fs::remove_file(&zip)?;
            download_verified(NGINX_URL, &zip, Some(NGINX_SHA))?;
        }
    }
    unzip_safe(&zip, &paths.bin.join("nginx"))?;
    if !exe.exists() {
        return Err(Error::msg("nginx.exe no apareció tras extraer"));
    }
    report.push("nginx: instalado");
    Ok(())
}

/// Instala o reinstala un major de PHP (si `force`, borra el directorio previo).
pub fn install_php_version(
    paths: &Paths,
    major: &str,
    cfg: &AppConfig,
    force: bool,
) -> Result<Vec<String>> {
    let mut report = SetupReport { lines: Vec::new() };
    report_ca_bundle(paths, &mut report)?;
    if force {
        let dir = paths.php_dir(major);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| {
                Error::msg(format!(
                    "no se pudo reemplazar PHP {major} ({e}). Detén el servicio PHP e inténtalo de nuevo."
                ))
            })?;
            report.push(format!("php {major}: directorio previo eliminado"));
        }
    }
    install_php(paths, major, cfg, &mut report)?;
    Ok(report.lines)
}

/// Instala o reinstala un major de Python (si `force`, borra el directorio previo).
pub fn install_python_version(paths: &Paths, major: &str, force: bool) -> Result<Vec<String>> {
    let mut report = SetupReport { lines: Vec::new() };
    if force {
        let dir = paths.python_dir(major);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| {
                Error::msg(format!(
                    "no se pudo reemplazar Python {major} ({e}). Detén los sitios Python e inténtalo de nuevo."
                ))
            })?;
            report.push(format!("python {major}: directorio previo eliminado"));
        }
    }
    install_python(paths, major, &mut report)?;
    Ok(report.lines)
}

fn install_php(paths: &Paths, major: &str, cfg: &AppConfig, report: &mut SetupReport) -> Result<()> {
    if !crate::php_version::supported_php_major(major) {
        return Err(Error::msg(format!(
            "PHP {major} no soportado; usa {}",
            crate::php_version::SUPPORTED_PHP_MAJORS.join(", ")
        )));
    }
    let dir = paths.php_dir(major);
    if paths.php_cgi(major).exists() {
        let installed = crate::php_version::read_installed_version(&paths.php_exe(major))
            .or_else(|_| crate::php_version::read_installed_version(&paths.php_cgi(major)));
        match installed {
            Ok(ver) if crate::php_version::meets_php2shell_minimum(&ver, major) => {
                write_php_ini(paths, &dir, cfg)?;
                report.push(format!("php {major}: ya instalado ({ver}, parche php2shell OK)"));
                return Ok(());
            }
            Ok(ver) => {
                let min = crate::php_version::minimum_secure_patch(major).unwrap_or("?");
                report.push(format!(
                    "php {major}: {ver} < {min} (php2shell); actualizando…"
                ));
                fs::remove_dir_all(&dir)?;
            }
            Err(_) => {
                write_php_ini(paths, &dir, cfg)?;
                report.push(format!("php {major}: ya instalado"));
                return Ok(());
            }
        }
    }
    report.push(format!("php {major}: consultando releases.json…"));
    let (ver, url, sha) = php_nts_from_releases(major)?;
    let zip = paths.tmp.join(format!("php-{ver}-nts.zip"));
    report.push(format!("php {ver}: descargando NTS…"));
    download_verified(&url, &zip, Some(&sha))?;
    unzip_safe(&zip, &dir)?;
    write_php_ini(paths, &dir, cfg)?;
    if !paths.php_cgi(major).exists() {
        return Err(Error::msg("php-cgi.exe no apareció"));
    }
    report.push(format!("php {ver}: instalado en bin/php/{major}"));
    Ok(())
}

fn install_mariadb(paths: &Paths, cfg: &AppConfig, report: &mut SetupReport) -> Result<()> {
    if paths.mysqld().exists() {
        write_mysql_ini(paths, cfg)?;
        report.push("mariadb: ya instalado");
        return Ok(());
    }
    let zip = paths.tmp.join("mariadb-11.4.8-winx64.zip");
    report.push("mariadb: descargando zip oficial (puede tardar)…");
    download_verified(MARIADB_URL, &zip, Some(MARIADB_SHA))?;
    unzip_safe(&zip, &paths.bin.join("mariadb"))?;
    write_mysql_ini(paths, cfg)?;
    if !paths.mysqld().exists() {
        return Err(Error::msg("mysqld.exe no apareció"));
    }
    report.push("mariadb: instalado");
    Ok(())
}

fn install_adminer(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    let dest_dir = paths.www.join("adminer");
    fs::create_dir_all(&dest_dir)?;
    let dest = dest_dir.join("index.php");
    if dest.exists() {
        report.push("adminer: ya instalado");
        return Ok(());
    }
    match github_latest_asset("vrana/adminer", &["adminer-", ".php"]) {
        Ok((url, sha)) => {
            // skip adminer-*.zip / plugin packs: prefer a single php that is not "adminer-plugin"
            if url.contains("plugin") || url.ends_with(".zip") {
                fallback_adminer(&dest)?;
            } else {
                download_verified(&url, &dest, sha.as_deref())?;
            }
        }
        Err(_) => fallback_adminer(&dest)?,
    }
    report.push("adminer: www/adminer/index.php");
    Ok(())
}

fn fallback_adminer(dest: &std::path::Path) -> Result<()> {
    let url = "https://github.com/vrana/adminer/releases/download/v5.3.0/adminer-5.3.0.php";
    download_verified(url, dest, None)?;
    Ok(())
}

fn install_redis(paths: &Paths, cfg: &AppConfig, report: &mut SetupReport) -> Result<()> {
    if paths.redis_server().exists() {
        let pw = redis_password(paths)?;
        write_redis_conf(paths, cfg, &pw)?;
        report.push("redis: ya instalado");
        return Ok(());
    }
    report.push("redis: buscando release Windows (tporadowski)…");
    let (url, sha) = github_latest_asset("tporadowski/redis", &["redis-x64", ".zip"])
        .or_else(|_| github_latest_asset("tporadowski/redis", &[".zip"]))?;
    let zip = paths.tmp.join("redis-win.zip");
    download_verified(&url, &zip, sha.as_deref())?;
    unzip_safe(&zip, &paths.bin.join("redis"))?;
    let pw = redis_password(paths)?;
    write_redis_conf(paths, cfg, &pw)?;
    report.push("redis: instalado (bind 127.0.0.1 + requirepass)");
    Ok(())
}

fn install_mailpit(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.mailpit().exists() {
        report.push("mailpit: ya instalado");
        return Ok(());
    }
    let (url, sha) = github_latest_asset("axllent/mailpit", &["windows", "amd64", ".zip"])
        .or_else(|_| github_latest_asset("axllent/mailpit", &["windows", "amd64"]))?;
    let zip = paths.tmp.join("mailpit.zip");
    download_verified(&url, &zip, sha.as_deref())?;
    unzip_safe(&zip, &paths.bin.join("mailpit"))?;
    report.push("mailpit: instalado");
    Ok(())
}

fn install_mkcert(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.mkcert().exists() {
        report.push("mkcert: ya instalado");
        return Ok(());
    }
    let (url, sha) = github_latest_asset("FiloSottile/mkcert", &["windows-amd64"])?;
    download_verified(&url, &paths.mkcert(), sha.as_deref())?;
    report.push("mkcert: instalado");
    Ok(())
}

fn install_node(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.bin.join("node").join("node.exe").exists() {
        report.push("node: ya instalado");
        return Ok(());
    }
    report.push("node: consultando LTS…");
    let (ver, url, sha) = node_lts_zip()?;
    let zip = paths.tmp.join(format!("node-{ver}-win-x64.zip"));
    download_verified(&url, &zip, Some(&sha))?;
    unzip_safe(&zip, &paths.bin.join("node"))?;
    if !paths.node_exe().exists() {
        return Err(Error::msg("node.exe no apareció tras extraer"));
    }
    report.push(format!("node {ver}: instalado"));
    Ok(())
}

fn install_git(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.git_exe().is_file() {
        report.push("git: ya instalado");
        return Ok(());
    }
    report.push("git: consultando última estable…");
    let (url, sha) = git_mingit_zip()?;
    let zip = paths.tmp.join("MinGit-64-bit.zip");
    download_verified(&url, &zip, Some(&sha))?;
    unzip_safe(&zip, &paths.bin.join("git"))?;
    if !paths.git_exe().is_file() {
        return Err(Error::msg("git.exe no apareció en bin/git"));
    }
    report.push("git: instalado");
    Ok(())
}

fn install_python(paths: &Paths, major: &str, report: &mut SetupReport) -> Result<()> {
    if !crate::python_version::supported_python_major(major) {
        return Err(Error::msg(format!(
            "Python {major} no soportado ({})",
            crate::python_version::SUPPORTED_PYTHON_MAJORS.join(", ")
        )));
    }
    let dest = paths.python_dir(major);
    if paths.python_exe(major).is_file() {
        report.push(format!("python {major}: ya instalado"));
        return Ok(());
    }
    report.push(format!("python {major}: consultando python-build-standalone…"));
    let (_ver, url, sha) = python_install_only_zip(major)?;
    let archive = paths.tmp.join(format!("cpython-{major}-install_only.tar.gz"));
    download_verified(&url, &archive, Some(&sha))?;
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    untar_gz_safe(&archive, &dest)?;
    if !paths.python_exe(major).is_file() {
        return Err(Error::msg(format!(
            "python.exe no apareció en {}",
            dest.display()
        )));
    }
    report.push(format!("python {major}: instalado"));
    Ok(())
}

/// Instala cualquier componente del registro (`components::COMPONENTS`)
/// y devuelve las líneas del reporte. PHP/Python instalan la versión de `config.toml`.
pub fn install_component(paths: &Paths, cfg: &AppConfig, id: &str) -> Result<Vec<String>> {
    crate::components::get(id)?;
    let mut report = SetupReport { lines: Vec::new() };
    match id {
        "nginx" => install_nginx(paths, &mut report)?,
        "php" => {
            let v = cfg.php_version.clone();
            install_php(paths, &v, cfg, &mut report)?
        }
        "mariadb" => install_mariadb(paths, cfg, &mut report)?,
        "node" => install_node(paths, &mut report)?,
        "python" => {
            let v = cfg.python_version.clone();
            install_python(paths, &v, &mut report)?
        }
        "git" => install_git(paths, &mut report)?,
        "composer" => install_composer(paths, &mut report)?,
        "redis" => install_redis(paths, cfg, &mut report)?,
        "mailpit" => install_mailpit(paths, &mut report)?,
        "mkcert" => install_mkcert(paths, &mut report)?,
        "rust" => install_rust(paths, &mut report)?,
        "ruby" => install_ruby(paths, &mut report)?,
        "laravel-cli" => install_laravel_cli(paths, cfg, &mut report)?,
        _ => unreachable!(),
    }
    Ok(report.lines)
}

fn install_composer(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.composer().exists() {
        report.push("composer: ya instalado");
        return Ok(());
    }
    match composer_latest() {
        Ok((url, sha)) => {
            download_verified(&url, &paths.composer(), Some(&sha))?;
        }
        Err(_) => {
            download_verified(
                "https://getcomposer.org/download/latest-stable/composer.phar",
                &paths.composer(),
                None,
            )?;
        }
    }
    paths.ensure_composer_shim()?;
    report.push("composer: instalado");
    Ok(())
}

/// Toolchain Rust (rustc + cargo + std + mingw) en `bin/rust`, sin rust-docs.
/// Cada tarball de componente trae `<comp>/` con `bin|lib|share|etc` dentro;
/// se fusionan los contenidos en la raíz del toolchain (layout tipo rustup).
fn install_rust(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.cargo_exe().exists() && paths.rustc_exe().exists() {
        report.push("rust: ya instalado");
        return Ok(());
    }
    let components = crate::download::rust_toolchain_components()?;
    fs::create_dir_all(&paths.rust_dir())?;
    for (name, url, sha) in components {
        report.push(format!("rust {name}: descargando…"));
        let archive = paths.tmp.join(format!("rust-{name}.tar.gz"));
        download_verified(&url, &archive, Some(&sha))?;
        let dest = paths.tmp.join(format!("rust-x-{name}"));
        if dest.exists() {
            fs::remove_dir_all(&dest)?;
        }
        untar_gz_safe(&archive, &dest)?;
        merge_rust_component(&dest, &paths.rust_dir())?;
        let _ = fs::remove_dir_all(&dest);
        let _ = fs::remove_file(&archive);
    }
    if !paths.cargo_exe().exists() || !paths.rustc_exe().exists() {
        return Err(Error::msg(
            "cargo.exe/rustc.exe no aparecieron tras instalar Rust",
        ));
    }
    ensure_rust_as(paths);
    report.push("rust: instalado (bin/rust, toolchain windows-gnu autocontenido)");
    Ok(())
}

/// El `dlltool` self-contained de windows-gnu busca `as` junto a sí mismo
/// (no por PATH). Se lo damos copiando el `as.exe` del MSYS2/ucrt64 de Ruby.
/// Devuelve true si quedó disponible.
pub fn ensure_rust_as(paths: &Paths) -> bool {
    if !paths.cargo_exe().is_file() {
        return false;
    }
    let sc = paths
        .rust_dir()
        .join("lib")
        .join("rustlib")
        .join("x86_64-pc-windows-gnu")
        .join("bin")
        .join("self-contained");
    let dst = sc.join("as");
    if dst.exists() {
        return true;
    }
    let src = paths
        .bin
        .join("ruby")
        .join("msys64")
        .join("ucrt64")
        .join("bin")
        .join("as.exe");
    if !src.is_file() {
        return false;
    }
    fs::create_dir_all(&sc).is_ok() && fs::copy(&src, &dst).is_ok()
}

/// Cada tarball trae `<comp>-<ver>-<triple>/<payload>/{bin,lib,share,etc}`;
/// el contenido del payload se fusiona en la raíz del toolchain.
fn merge_rust_component(extract: &Path, toolchain: &Path) -> Result<()> {
    for entry in fs::read_dir(extract)? {
        let top = entry?.path();
        if !top.is_dir() {
            continue;
        }
        if is_rust_payload(&top) {
            copy_dir_contents(&top, toolchain)?;
            continue;
        }
        for sub in fs::read_dir(&top)?.flatten() {
            let p = sub.path();
            if p.is_dir() && is_rust_payload(&p) {
                copy_dir_contents(&p, toolchain)?;
            }
        }
    }
    Ok(())
}

fn is_rust_payload(dir: &Path) -> bool {
    ["bin", "lib", "share", "etc"]
        .iter()
        .any(|m| dir.join(m).is_dir())
}

/// Ruby + MSYS2/devkit: instalador Inno de RubyInstaller en modo silencioso.
fn install_ruby(paths: &Paths, report: &mut SetupReport) -> Result<()> {
    if paths.ruby_exe().exists() {
        report.push("ruby: ya instalado");
        return Ok(());
    }
    report.push("ruby: buscando RubyInstaller con devkit…");
    let (url, sha) =
        github_latest_asset("oneclick/rubyinstaller2", &["devkit-", "-x64.exe"])?;
    let exe = paths.tmp.join("rubyinstaller-devkit.exe");
    download_verified(&url, &exe, sha.as_deref())?;
    if paths.ruby_dir().exists() {
        fs::remove_dir_all(&paths.ruby_dir())?;
    }
    report.push("ruby: instalando en bin/ruby (Inno silencioso, puede tardar)…");
    let mut cmd = Command::new(&exe);
    cmd.args([
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CURRENTUSER",
        "/TASKS=noassocfiles,nomodpath,noridkinstall",
    ])
    .arg(format!("/DIR={}", paths.ruby_dir().display()));
    let status = crate::win_spawn::status_silent(&mut cmd)?;
    if !status.success() {
        return Err(Error::msg("el instalador de Ruby falló"));
    }
    if !paths.ruby_exe().exists() {
        return Err(Error::msg("ruby.exe no apareció en bin/ruby"));
    }
    if ensure_rust_as(paths) {
        report.push("rust: `as` de MSYS2 enlazado para dlltool");
    }
    report.push(
        "ruby: instalado (bin/ruby con MSYS2). Si compilas gems nativos, ejecuta `ridk install` una vez en la terminal DevKit",
    );
    Ok(())
}

/// `laravel` global de Composer (COMPOSER_HOME portable en data/composer).
fn install_laravel_cli(paths: &Paths, cfg: &AppConfig, report: &mut SetupReport) -> Result<()> {
    if laravel_cli_installed(paths) {
        report.push("laravel-cli: ya instalado");
        return Ok(());
    }
    let php = paths.php_exe(&cfg.php_version);
    if !php.exists() {
        return Err(Error::msg("laravel-cli necesita PHP instalado"));
    }
    if !paths.composer().exists() {
        return Err(Error::msg("laravel-cli necesita Composer instalado"));
    }
    report.push("laravel-cli: composer global require laravel/installer…");
    let status = composer_global_cmd(
        paths,
        cfg,
        &["global", "require", "laravel/installer", "--no-interaction"],
    )?;
    if !status || !laravel_cli_installed(paths) {
        return Err(Error::msg(
            "no se pudo instalar laravel/installer vía composer global",
        ));
    }
    report.push("laravel-cli: instalado (`laravel new …` en la terminal DevKit)");
    Ok(())
}

pub fn laravel_cli_installed(paths: &Paths) -> bool {
    let bin = paths.composer_global_bin();
    bin.join("laravel.bat").exists() || bin.join("laravel").exists()
}

/// `composer global update` (actualiza los paquetes globales, p. ej. laravel/installer).
pub fn update_composer_global(paths: &Paths, cfg: &AppConfig) -> Result<bool> {
    composer_global_cmd(paths, cfg, &["global", "update"])
}

fn composer_global_cmd(paths: &Paths, cfg: &AppConfig, args: &[&str]) -> Result<bool> {
    let php = paths.php_exe(&cfg.php_version);
    if !php.exists() {
        return Err(Error::msg("no hay php.exe para composer global"));
    }
    let mut cmd = Command::new(&php);
    cmd.arg(paths.composer()).args(args).env(
        "COMPOSER_HOME",
        paths.composer_home(),
    );
    let status = crate::win_spawn::status_silent(&mut cmd)?;
    Ok(status.success())
}

pub fn list_php_versions(paths: &Paths) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let dir = paths.bin.join("php");
    if !dir.exists() {
        return Ok(out);
    }
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.path().is_dir() && e.path().join("php-cgi.exe").exists() {
            out.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    out.sort();
    Ok(out)
}

pub fn list_python_versions(paths: &Paths) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let dir = paths.bin.join("python");
    if !dir.exists() {
        return Ok(out);
    }
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.path().is_dir() && e.path().join("python.exe").exists() {
            out.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    out.sort();
    Ok(out)
}

pub fn log_setup(paths: &Paths, report: &SetupReport) -> Result<()> {
    let mut f = fs::File::create(paths.logs.join("setup.log"))?;
    for line in &report.lines {
        writeln!(f, "{line}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn bundle_is_used_only_when_offline() {
        assert!(prefer_bundled_stack(false, true));
        assert!(!prefer_bundled_stack(true, true));
        assert!(!prefer_bundled_stack(false, false));
        assert!(!prefer_bundled_stack(true, false));
    }

    #[test]
    fn offline_bundle_requires_nginx_exe() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!offline_bundle_ready(dir.path()));
        let php = dir.path().join("bin").join("php").join("8.3");
        fs::create_dir_all(&php).unwrap();
        fs::write(php.join("php-cgi.exe"), b"php").unwrap();
        assert!(!offline_bundle_ready(dir.path()));
        let nginx = dir.path().join("bin").join("nginx");
        fs::create_dir_all(&nginx).unwrap();
        fs::write(nginx.join("nginx.exe"), b"nginx").unwrap();
        assert!(offline_bundle_ready(dir.path()));
    }

    #[test]
    fn import_offline_copies_nginx_into_bin() {
        let root = std::env::temp_dir().join(format!("devkit-offline-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let offline_nginx = root.join("offline").join("bin").join("nginx");
        fs::create_dir_all(&offline_nginx).unwrap();
        let mut exe = fs::File::create(offline_nginx.join("nginx.exe")).unwrap();
        exe.write_all(b"nginx").unwrap();
        let paths = Paths::from_root(root.join("kit"));
        fs::create_dir_all(&paths.bin).unwrap();
        import_offline_bundle(&root.join("offline"), &paths).unwrap();
        let copied = fs::read(paths.nginx_exe()).unwrap();
        assert_eq!(copied, b"nginx");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_offline_copies_stack_and_adminer() {
        let root = tempfile::tempdir().unwrap();
        let offline = root.path().join("offline");
        write_file(&offline.join("bin").join("nginx").join("nginx.exe"), b"nginx");
        write_file(
            &offline.join("bin").join("php").join("8.3").join("php-cgi.exe"),
            b"php",
        );
        write_file(
            &offline.join("bin").join("mariadb").join("bin").join("mysqld.exe"),
            b"mysqld",
        );
        write_file(
            &offline.join("bin").join("composer").join("composer.phar"),
            b"composer",
        );
        write_file(&offline.join("www").join("adminer").join("index.php"), b"<?php");
        let paths = Paths::from_root(root.path().join("kit"));
        import_offline_bundle(&offline, &paths).unwrap();
        assert_eq!(fs::read(paths.nginx_exe()).unwrap(), b"nginx");
        assert_eq!(fs::read(paths.php_cgi("8.3")).unwrap(), b"php");
        assert_eq!(fs::read(paths.mysqld()).unwrap(), b"mysqld");
        assert_eq!(fs::read(paths.composer()).unwrap(), b"composer");
        assert_eq!(
            fs::read(paths.www.join("adminer").join("index.php")).unwrap(),
            b"<?php"
        );
    }

    #[test]
    fn import_offline_without_www_still_copies_bin() {
        let root = tempfile::tempdir().unwrap();
        let offline = root.path().join("offline");
        write_file(&offline.join("bin").join("nginx").join("nginx.exe"), b"nginx");
        let paths = Paths::from_root(root.path().join("kit"));
        import_offline_bundle(&offline, &paths).unwrap();
        assert_eq!(fs::read(paths.nginx_exe()).unwrap(), b"nginx");
        assert!(!paths.www.join("adminer").exists());
    }

    #[test]
    fn basic_setup_skips_download_when_binaries_exist() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());
        paths.ensure().unwrap();
        let cfg = AppConfig::default();
        write_file(&paths.nginx_exe(), b"nginx");
        write_file(&paths.php_cgi(&cfg.php_version), b"php");
        write_file(&paths.mysqld(), b"mysqld");
        write_file(&paths.composer(), b"composer");
        write_file(&paths.bin.join("node").join("node.exe"), b"node");
        write_file(&paths.bin.join("git").join("cmd").join("git.exe"), b"git");
        write_file(&paths.python_exe(&cfg.python_version), b"python");
        write_file(&paths.www.join("adminer").join("index.php"), b"<?php");
        write_file(
            &paths.ca_bundle(),
            b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        );

        let report = run_setup(&paths, &cfg, false, None, None).unwrap();
        let text = report.lines.join("\n");
        assert!(text.contains("bundle CA: ya presente"), "{text}");
        assert!(text.contains("nginx: ya instalado"), "{text}");
        assert!(text.contains("php 8.3: ya instalado"), "{text}");
        assert!(text.contains("mariadb: ya instalado"), "{text}");
        assert!(text.contains("adminer: ya instalado"), "{text}");
        assert!(text.contains("composer: ya instalado"), "{text}");
        assert!(text.contains("node: ya instalado"), "{text}");
        assert!(text.contains("git: ya instalado"), "{text}");
        assert!(text.contains("python 3.13: ya instalado"), "{text}");
        assert!(
            !text.to_ascii_lowercase().contains("descargando"),
            "{text}"
        );
        assert_eq!(fs::read(paths.nginx_exe()).unwrap(), b"nginx");
        assert_eq!(fs::read(paths.composer()).unwrap(), b"composer");
        let ini = fs::read_to_string(paths.php_dir(&cfg.php_version).join("php.ini")).unwrap();
        let expected_ca = paths.posix(&paths.ca_bundle());
        assert!(
            ini.contains(&format!("curl.cainfo = \"{expected_ca}\"")),
            "{ini}"
        );
        assert!(
            ini.contains(&format!("openssl.cafile = \"{expected_ca}\"")),
            "{ini}"
        );
    }

    #[test]
    fn full_setup_does_not_install_extra_php_or_python_majors() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().to_path_buf());
        paths.ensure().unwrap();
        let cfg = AppConfig::default();
        write_file(&paths.nginx_exe(), b"nginx");
        write_file(&paths.php_cgi(&cfg.php_version), b"php");
        write_file(&paths.mysqld(), b"mysqld");
        write_file(&paths.composer(), b"composer");
        write_file(&paths.bin.join("node").join("node.exe"), b"node");
        write_file(&paths.bin.join("git").join("cmd").join("git.exe"), b"git");
        write_file(&paths.python_exe(&cfg.python_version), b"python");
        write_file(&paths.www.join("adminer").join("index.php"), b"<?php");
        write_file(&paths.redis_server(), b"redis");
        write_file(&paths.mailpit(), b"mailpit");
        write_file(&paths.mkcert(), b"mkcert");
        write_file(
            &paths.ca_bundle(),
            b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        );

        let report = run_setup(&paths, &cfg, true, None, None).unwrap();
        let text = report.lines.join("\n");
        assert!(text.contains(format!("php {}: ya instalado", cfg.php_version).as_str()), "{text}");
        assert!(
            text.contains(format!("python {}: ya instalado", cfg.python_version).as_str()),
            "{text}"
        );
        for major in crate::php_version::SUPPORTED_PHP_MAJORS {
            if *major != cfg.php_version.as_str() {
                assert!(!text.contains(&format!("php {major}:")), "{text}");
            }
        }
        for major in crate::python_version::SUPPORTED_PYTHON_MAJORS {
            if *major != cfg.python_version.as_str() {
                assert!(!text.contains(&format!("python {major}:")), "{text}");
            }
        }
        assert!(!paths.python_exe("3.12").is_file());
        assert!(!paths.python_exe("3.14").is_file());
    }

    #[test]
    fn git_exe_finds_cmd_then_bin_then_flat_copy() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(root.path().join("kit"));
        assert_eq!(
            paths.git_exe(),
            paths.bin.join("git").join("cmd").join("git.exe")
        );
        write_file(&paths.bin.join("git").join("git.exe"), b"git");
        assert_eq!(paths.git_exe(), paths.bin.join("git").join("git.exe"));
        write_file(&paths.bin.join("git").join("bin").join("git.exe"), b"git");
        assert_eq!(
            paths.git_exe(),
            paths.bin.join("git").join("bin").join("git.exe")
        );
        write_file(&paths.bin.join("git").join("cmd").join("git.exe"), b"git");
        assert_eq!(
            paths.git_exe(),
            paths.bin.join("git").join("cmd").join("git.exe")
        );
    }

    fn write_file(path: &std::path::Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }
}
