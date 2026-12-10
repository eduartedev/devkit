//! Componentes instalables del kit (core, opcionales y herramientas).
//! La instalación vive en `setup.rs`; aquí está el registro, el estado
//! y el borrado de archivos.

use crate::error::{Error, Result};
use crate::paths::{AppConfig, Paths};
use serde::Serialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentKind {
    /// Servicios/base del stack (nginx, PHP, MariaDB, Node, Python, Git, Composer).
    Core,
    /// Opcionales del `setup --full` y parecidos.
    Optional,
    /// Herramientas de desarrollo (Rust, Ruby, Laravel CLI).
    Tool,
}

#[derive(Debug, Clone, Copy)]
pub struct ComponentDef {
    pub id: &'static str,
    pub kind: ComponentKind,
    /// `true` si "Actualizar" puede reinstalar la última versión
    /// (PHP/Python/Node se actualizan con `devkit update`).
    pub updatable: bool,
}

const fn def(id: &'static str, kind: ComponentKind, updatable: bool) -> ComponentDef {
    ComponentDef { id, kind, updatable }
}

pub const COMPONENTS: &[ComponentDef] = &[
    def("nginx", ComponentKind::Core, false),
    def("php", ComponentKind::Core, false),
    def("mariadb", ComponentKind::Core, false),
    def("node", ComponentKind::Core, false),
    def("python", ComponentKind::Core, false),
    def("git", ComponentKind::Core, true),
    def("composer", ComponentKind::Core, true),
    def("redis", ComponentKind::Optional, true),
    def("mailpit", ComponentKind::Optional, true),
    def("mkcert", ComponentKind::Optional, true),
    def("rust", ComponentKind::Tool, true),
    def("ruby", ComponentKind::Tool, true),
    def("laravel-cli", ComponentKind::Tool, true),
];

#[derive(Debug, Clone, Serialize)]
pub struct ComponentInfo {
    pub id: &'static str,
    pub kind: ComponentKind,
    pub installed: bool,
    pub updatable: bool,
}

pub fn get(id: &str) -> Result<&'static ComponentDef> {
    COMPONENTS
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(|| Error::msg(format!("componente desconocido: {id}")))
}

pub fn list(paths: &Paths, cfg: &AppConfig) -> Vec<ComponentInfo> {
    COMPONENTS
        .iter()
        .map(|d| ComponentInfo {
            id: d.id,
            kind: d.kind,
            installed: installed(paths, cfg, d.id),
            updatable: d.updatable,
        })
        .collect()
}

fn installed(paths: &Paths, cfg: &AppConfig, id: &str) -> bool {
    match id {
        "nginx" => paths.nginx_exe().is_file(),
        // php/python: cualquier versión instalada o la activa en config.
        "php" => {
            any_version(&paths.bin.join("php"), "php-cgi.exe")
                || paths.php_cgi(&cfg.php_version).is_file()
        }
        "mariadb" => paths.mysqld().is_file(),
        "node" => paths.node_exe().is_file(),
        "python" => {
            any_version(&paths.bin.join("python"), "python.exe")
                || paths.python_exe(&cfg.python_version).is_file()
        }
        "git" => paths.git_exe().is_file(),
        "composer" => paths.composer().is_file(),
        "redis" => paths.redis_server().is_file(),
        "mailpit" => paths.mailpit().is_file(),
        "mkcert" => paths.mkcert().is_file(),
        "rust" => paths.cargo_exe().is_file() && paths.rustc_exe().is_file(),
        "ruby" => paths.ruby_exe().is_file(),
        // Laravel CLI necesita PHP + Composer; si falta alguno, se muestra como no instalado.
        "laravel-cli" => {
            crate::setup::laravel_cli_installed(paths)
                && paths.composer().is_file()
                && (any_version(&paths.bin.join("php"), "php.exe")
                    || paths.php_exe(&cfg.php_version).is_file())
        }
        _ => false,
    }
}

/// `true` si algún subdirectorio de `parent` contiene `exe`.
fn any_version(parent: &Path, exe: &str) -> bool {
    fs::read_dir(parent)
        .map(|it| {
            it.flatten()
                .any(|e| e.path().is_dir() && e.path().join(exe).is_file())
        })
        .unwrap_or(false)
}

/// Borra los archivos del componente. Devuelve líneas de reporte.
/// NO para servicios: el caller debe pararlos antes (`kit::component_remove`).
pub fn remove_files(paths: &Paths, id: &str) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    match id {
        "laravel-cli" => remove_laravel_cli(paths, &mut lines)?,
        "nginx" => rm_bin_dir(paths, "nginx", "nginx", &mut lines)?,
        "php" => rm_bin_dir(paths, "php", "PHP", &mut lines)?,
        // OJO: MariaDB conserva `data/mysql` (bases de datos del usuario).
        "mariadb" => rm_bin_dir(paths, "mariadb", "MariaDB", &mut lines)?,
        "node" => rm_bin_dir(paths, "node", "Node", &mut lines)?,
        "python" => rm_bin_dir(paths, "python", "Python", &mut lines)?,
        "git" => rm_bin_dir(paths, "git", "Git", &mut lines)?,
        "composer" => rm_bin_dir(paths, "composer", "Composer", &mut lines)?,
        "redis" => rm_bin_dir(paths, "redis", "Redis", &mut lines)?,
        "mailpit" => rm_bin_dir(paths, "mailpit", "Mailpit", &mut lines)?,
        "mkcert" => rm_bin_dir(paths, "mkcert", "mkcert", &mut lines)?,
        "rust" => rm_bin_dir(paths, "rust", "Rust", &mut lines)?,
        "ruby" => rm_bin_dir(paths, "ruby", "Ruby", &mut lines)?,
        _ => return Err(Error::msg(format!("componente desconocido: {id}"))),
    }
    Ok(lines)
}

fn rm_bin_dir(paths: &Paths, dir: &str, label: &str, lines: &mut Vec<String>) -> Result<()> {
    let path = paths.bin.join(dir);
    if path.exists() {
        fs::remove_dir_all(&path)?;
        lines.push(format!("{label}: eliminado ({})", path.display()));
    } else {
        lines.push(format!("{label}: no estaba instalado"));
    }
    Ok(())
}

/// Quita `laravel/installer` de Composer global editando `composer.json`
/// (fuente de verdad) y borrando binarios y lock. No necesita PHP/Composer.
fn remove_laravel_cli(paths: &Paths, lines: &mut Vec<String>) -> Result<()> {
    let home = paths.composer_home();
    let manifest = home.join("composer.json");
    if manifest.is_file() {
        if let Ok(text) = fs::read_to_string(&manifest) {
            if let Ok(mut json) = serde_json::from_str::<serde_json::Value>(&text) {
                let mut changed = false;
                for key in ["require", "require-dev"] {
                    if let Some(table) = json.get_mut(key).and_then(|v| v.as_object_mut()) {
                        changed |= table.remove("laravel/installer").is_some();
                    }
                }
                if changed {
                    fs::write(&manifest, serde_json::to_string_pretty(&json)?)?;
                    lines.push("laravel-cli: quitado de composer.json".into());
                }
            }
        }
    }
    // El lock queda obsoleto; composer lo regenera en el próximo require/update.
    let _ = fs::remove_file(home.join("composer.lock"));
    cleanup_laravel_bins(paths, lines)
}

fn cleanup_laravel_bins(paths: &Paths, lines: &mut Vec<String>) -> Result<()> {
    let bin = paths.composer_global_bin();
    let mut removed = false;
    if let Ok(entries) = fs::read_dir(&bin) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "laravel" || name.starts_with("laravel.") {
                let _ = fs::remove_file(entry.path());
                removed = true;
            }
        }
    }
    let vendor = paths.composer_home().join("vendor").join("laravel");
    if vendor.exists() {
        fs::remove_dir_all(&vendor)?;
        removed = true;
    }
    if removed {
        lines.push("laravel-cli: eliminado".into());
    } else {
        lines.push("laravel-cli: no estaba instalado".into());
    }
    Ok(())
}
