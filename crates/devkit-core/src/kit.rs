use crate::create;
use crate::dns;
use crate::error::{Error, Result};
use crate::ports::{check_service_port, PortCheck};
use crate::hosts;
use crate::model::{
    ServiceSnapshot, ServiceSpec, ServiceStatus, StackStatus, StopKind,
};
use crate::nginx;
use crate::pack;
use crate::paths::{AppConfig, Paths};
use crate::php::{write_mysql_ini, write_php_ini, write_redis_conf, MysqlSettings};
use crate::secrets::{
    heal_mysql_secret_toward_empty, local_default_mysql_credentials, mysql_credentials,
    redis_password, write_mysql_credentials, DbCredentials,
};
use crate::node_site::{self, NodeRuntime};
use crate::python_site::{self, PythonRuntime};
use crate::setup::{list_php_versions, list_python_versions, log_setup, run_setup};
use crate::site::scan_sites;
use crate::ssl;
use crate::supervisor::Supervisor;
use crate::terminal;
use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const DETACHED: u32 = 0x0000_0008 | 0x0800_0000 | 0x0000_0200;
// DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP

pub struct DevKit {
    pub paths: Paths,
    pub config: AppConfig,
    supervisor: Supervisor,
    dns_stop: Option<Arc<AtomicBool>>,
    dns_thread: Option<JoinHandle<()>>,
    pub last_dns: String,
}

impl DevKit {
    pub fn load() -> Result<Self> {
        let paths = Paths::detect()?;
        paths.ensure()?;
        let config = AppConfig::load(&paths.config_file())?;
        crate::bind::require_localhost(&config.bind)?;
        Ok(Self {
            paths,
            config,
            supervisor: Supervisor::new(),
            dns_stop: None,
            dns_thread: None,
            last_dns: "apagado".into(),
        })
    }

    pub fn setup(
        &mut self,
        full: bool,
        php: Option<&str>,
        python: Option<&str>,
    ) -> Result<Vec<String>> {
        if let Some(v) = php {
            self.config.php_version = v.to_string();
        }
        if let Some(v) = python {
            self.config.python_version = v.to_string();
        }
        if php.is_some() || python.is_some() {
            self.config.save(&self.paths.config_file())?;
        }
        let report = run_setup(&self.paths, &self.config, full, php, python)?;
        log_setup(&self.paths, &report)?;
        self.reload_sites()?;
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(report.lines)
    }

    /// Estado de todos los componentes (core, opcionales y herramientas).
    pub fn components(&self) -> Result<Vec<crate::components::ComponentInfo>> {
        Ok(crate::components::list(&self.paths, &self.config))
    }

    /// Instala un componente (`devkit component install <id>` / panel).
    pub fn component_install(&mut self, id: &str) -> Result<Vec<String>> {
        let mut lines = crate::setup::install_component(&self.paths, &self.config, id)?;
        if crate::setup::ensure_rust_as(&self.paths) {
            lines.push("rust: `as` de MSYS2 enlazado para dlltool".into());
        }
        self.paths.ensure()?;
        self.reload_sites()?;
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(lines)
    }

    /// Quita un componente. MariaDB conserva `data/mysql`; PHP/Python borran
    /// todas las versiones de `bin/php` / `bin/python`.
    pub fn component_remove(&mut self, id: &str) -> Result<Vec<String>> {
        crate::components::get(id)?;
        self.stop_component_services(id)?;
        let mut lines = crate::components::remove_files(&self.paths, id)?;
        lines.push(format!("{id}: quitado"));
        self.paths.ensure()?;
        self.reload_sites()?;
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(lines)
    }

    /// Actualiza un componente "latest" (Rust, Ruby, Laravel CLI, Redis…).
    /// PHP/Python/Node se actualizan con `devkit update`; nginx/MariaDB son
    /// versiones fijadas y se reinstalan con `devkit setup`.
    pub fn component_update(&mut self, id: &str) -> Result<Vec<String>> {
        let def = *crate::components::get(id)?;
        if !def.updatable {
            return Err(Error::msg(format!(
                "{id} no se actualiza como componente (PHP/Python/Node: `devkit update`; nginx/MariaDB: versión fijada)"
            )));
        }
        if id == "laravel-cli" {
            if crate::setup::laravel_cli_installed(&self.paths)
                && crate::setup::update_composer_global(&self.paths, &self.config)
                    .unwrap_or(false)
            {
                return Ok(vec!["laravel-cli: composer global update".into()]);
            }
            // Si el update falla, reinstalación limpia.
            let mut lines = crate::components::remove_files(&self.paths, id)?;
            lines.extend(crate::setup::install_component(
                &self.paths,
                &self.config,
                id,
            )?);
            self.paths.ensure()?;
            self.reload_sites()?;
            let _ = crate::path_env::sync_configured(&self.paths, &self.config);
            return Ok(lines);
        }
        let mut lines = Vec::new();
        if crate::components::list(&self.paths, &self.config)
            .iter()
            .any(|c| c.id == id && c.installed)
        {
            self.stop_component_services(id)?;
            lines.extend(crate::components::remove_files(&self.paths, id)?);
        }
        lines.extend(crate::setup::install_component(
            &self.paths,
            &self.config,
            id,
        )?);
        self.paths.ensure()?;
        self.reload_sites()?;
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(lines)
    }

    /// Para los servicios del stack afectados por un componente antes de borrarlo.
    fn stop_component_services(&mut self, id: &str) -> Result<()> {
        let specs = self.specs().unwrap_or_default();
        let targets: Vec<ServiceSpec> = match id {
            "python" => specs
                .into_iter()
                .filter(|s| s.id.starts_with("python-"))
                .collect(),
            "node" => specs
                .into_iter()
                .filter(|s| s.id.starts_with("node-"))
                .collect(),
            "nginx" | "php" | "mariadb" | "redis" | "mailpit" => specs
                .into_iter()
                .filter(|s| s.id == id)
                .collect(),
            _ => Vec::new(),
        };
        for spec in targets {
            if spec.id == "mariadb" {
                let creds = mysql_credentials(&self.paths).unwrap_or(DbCredentials {
                    user: "root".into(),
                    password: String::new(),
                });
                let _ = self.supervisor.stop_mysql_admin(
                    &spec,
                    &self.paths.mysqladmin(),
                    &creds.user,
                    &creds.password,
                );
            } else {
                let _ = self.supervisor.stop(&spec);
            }
        }
        Ok(())
    }

    pub fn specs(&self) -> Result<Vec<ServiceSpec>> {
        let mut specs = Vec::new();
        // Los componentes core solo aparecen si están instalados (se pueden quitar).
        if self.paths.nginx_exe().is_file() {
            specs.push(self.spec_nginx()?);
        }
        if self.paths.php_cgi(&self.config.php_version).is_file() {
            specs.push(self.spec_php()?);
        }
        if self.paths.mysqld().is_file() {
            specs.push(self.spec_mariadb()?);
        }
        if self.paths.redis_server().exists() {
            specs.push(self.spec_redis()?);
        }
        if self.paths.mailpit().exists() {
            specs.push(self.spec_mailpit()?);
        }
        for site in scan_sites(&self.paths, &self.config)? {
            if let Some(spec) = self.spec_python_site(&site)? {
                specs.push(spec);
            }
            if let Some(spec) = self.spec_node_site(&site)? {
                specs.push(spec);
            }
        }
        Ok(specs)
    }

    /// Expande los ids virtuales `python` / `node` a todos los sitios.
    pub fn expand_service_ids(&self, ids: &[String]) -> Result<Vec<String>> {
        let specs = self.specs()?;
        let python_ids: Vec<String> = specs
            .iter()
            .filter(|s| s.id.starts_with("python-"))
            .map(|s| s.id.clone())
            .collect();
        let node_ids: Vec<String> = specs
            .iter()
            .filter(|s| s.id.starts_with("node-"))
            .map(|s| s.id.clone())
            .collect();
        Ok(crate::paths::expand_auto_start_service_ids(
            ids,
            &python_ids,
            &node_ids,
        ))
    }

    fn spec_python_site(&self, site: &crate::model::Site) -> Result<Option<ServiceSpec>> {
        if site.kind != crate::model::SiteKind::Python {
            return Ok(None);
        }
        let runtime_str = site
            .python_runtime
            .as_deref()
            .ok_or_else(|| Error::msg(format!("sitio Python '{}' sin runtime", site.name)))?;
        let runtime = PythonRuntime::parse(runtime_str)?;
        if !self.any_python_installed() {
            return Ok(None);
        }
        let port = site
            .python_port
            .ok_or_else(|| Error::msg(format!("sitio Python '{}' sin puerto", site.name)))?;
        let venv_py = python_site::venv_python(&site.root);
        let args = python_site::build_argv(runtime, &site.root, &self.config.bind, port)?;
        Ok(Some(ServiceSpec {
            id: format!("python-{}", site.name),
            display_name: format!("Python ({})", site.name),
            binary: venv_py,
            args,
            env: vec![
                ("DEVKIT_BIND".into(), self.config.bind.clone()),
                ("DEVKIT_PORT".into(), port.to_string()),
            ],
            cwd: Some(site.root.clone()),
            bind_host: self.config.bind.clone(),
            port,
            pidfile: self.paths.logs.join(format!("python-{}.pid", site.name)),
            stop: StopKind::Terminate,
        }))
    }

    fn spec_node_site(&self, site: &crate::model::Site) -> Result<Option<ServiceSpec>> {
        if site.kind != crate::model::SiteKind::Node {
            return Ok(None);
        }
        let runtime_str = site
            .node_runtime
            .as_deref()
            .ok_or_else(|| Error::msg(format!("sitio Node '{}' sin runtime", site.name)))?;
        let _runtime = NodeRuntime::parse(runtime_str)?;
        if !self.paths.node_exe().is_file() {
            return Ok(None);
        }
        let port = site
            .node_port
            .ok_or_else(|| Error::msg(format!("sitio Node '{}' sin puerto", site.name)))?;
        let node = self.paths.node_exe();
        let args = node_site::build_argv(&site.root, &self.config.bind, port)?;
        Ok(Some(ServiceSpec {
            id: format!("node-{}", site.name),
            display_name: format!("Node ({})", site.name),
            binary: node,
            args,
            env: vec![
                ("DEVKIT_BIND".into(), self.config.bind.clone()),
                ("DEVKIT_PORT".into(), port.to_string()),
            ],
            cwd: Some(site.root.clone()),
            bind_host: self.config.bind.clone(),
            port,
            pidfile: self.paths.logs.join(format!("node-{}.pid", site.name)),
            stop: StopKind::Terminate,
        }))
    }

    fn spec_nginx(&self) -> Result<ServiceSpec> {
        Ok(ServiceSpec {
            id: "nginx".into(),
            display_name: "Nginx".into(),
            binary: self.paths.nginx_exe(),
            args: vec![
                "-p".into(),
                self.paths.posix(&self.paths.root),
                "-c".into(),
                self.paths.posix(&self.paths.nginx_conf()),
            ],
            env: vec![],
            cwd: Some(self.paths.bin.join("nginx")),
            bind_host: self.config.bind.clone(),
            port: self.config.http_port,
            pidfile: self.paths.logs.join("nginx-svc.pid"),
            stop: StopKind::NginxQuit,
        })
    }

    fn spec_php(&self) -> Result<ServiceSpec> {
        let v = &self.config.php_version;
        Ok(ServiceSpec {
            id: "php".into(),
            display_name: format!("PHP {v} FastCGI"),
            binary: self.paths.php_cgi(v),
            args: vec!["-b".into(), format!("{}:{}", self.config.bind, self.config.php_port)],
            env: vec![
                ("PHP_FCGI_MAX_REQUESTS".into(), "0".into()),
                (
                    "PHPRC".into(),
                    self.paths.php_dir(v).to_string_lossy().into_owned(),
                ),
            ],
            cwd: Some(self.paths.php_dir(v)),
            bind_host: self.config.bind.clone(),
            port: self.config.php_port,
            pidfile: self.paths.logs.join("php-cgi.pid"),
            stop: StopKind::Terminate,
        })
    }

    fn spec_mariadb(&self) -> Result<ServiceSpec> {
        // En Windows `--console` abre/consolida ventana de consola; el log va a log-error en my.ini.
        let defaults = format!(
            "--defaults-file={}",
            self.paths.posix(&self.paths.mysql_cnf())
        );
        #[cfg(windows)]
        let args = vec![defaults];
        #[cfg(not(windows))]
        let args = vec![defaults, "--console".into()];
        Ok(ServiceSpec {
            id: "mariadb".into(),
            display_name: "MariaDB".into(),
            binary: self.paths.mysqld(),
            args,
            env: vec![],
            cwd: Some(self.paths.bin.join("mariadb")),
            bind_host: self.config.bind.clone(),
            port: self.config.mysql_port,
            pidfile: self.paths.logs.join("mariadb.pid"),
            stop: StopKind::MysqlAdmin,
        })
    }

    fn spec_redis(&self) -> Result<ServiceSpec> {
        Ok(ServiceSpec {
            id: "redis".into(),
            display_name: "Redis".into(),
            binary: self.paths.redis_server(),
            args: vec![self.paths.posix(&self.paths.redis_conf())],
            env: vec![],
            cwd: Some(self.paths.bin.join("redis")),
            bind_host: self.config.bind.clone(),
            port: self.config.redis_port,
            pidfile: self.paths.logs.join("redis.pid"),
            stop: StopKind::RedisShutdown,
        })
    }

    fn spec_mailpit(&self) -> Result<ServiceSpec> {
        Ok(ServiceSpec {
            id: "mailpit".into(),
            display_name: "Mailpit".into(),
            binary: self.paths.mailpit(),
            args: vec![
                "--listen".into(),
                format!("{}:{}", self.config.bind, self.config.mailpit_ui),
                "--smtp".into(),
                format!("{}:{}", self.config.bind, self.config.mailpit_smtp),
                "--log-file".into(),
                self.paths.posix(&self.paths.logs.join("mailpit.log")),
            ],
            env: vec![],
            cwd: Some(self.paths.bin.join("mailpit")),
            bind_host: self.config.bind.clone(),
            port: self.config.mailpit_ui,
            pidfile: self.paths.logs.join("mailpit.pid"),
            stop: StopKind::Terminate,
        })
    }

    pub fn reload_sites(&mut self) -> Result<Vec<crate::model::Site>> {
        self.reload_sites_inner(true)
    }

    /// `true` si hay algún Python instalado en `bin/python` (componente no quitado).
    fn any_python_installed(&self) -> bool {
        fs::read_dir(self.paths.bin.join("python"))
            .map(|it| {
                it.flatten()
                    .any(|e| e.path().is_dir() && e.path().join("python.exe").is_file())
            })
            .unwrap_or(false)
    }

    fn reload_sites_inner(&mut self, preserve_manual: bool) -> Result<Vec<crate::model::Site>> {
        write_mysql_ini(&self.paths, &self.config)?;
        let php_ver = self.config.php_version.clone();
        if self.paths.php_cgi(&php_ver).is_file() {
            write_php_ini(&self.paths, &self.paths.php_dir(&php_ver), &self.config)?;
        }
        if self.paths.redis_password_file().exists() || self.paths.redis_server().exists() {
            let pw = redis_password(&self.paths)?;
            write_redis_conf(&self.paths, &self.config, &pw)?;
        }
        let sites = scan_sites(&self.paths, &self.config)?;
        nginx::write_all(&self.paths, &self.config, &sites, preserve_manual)?;
        if crate::health::is_port_open(&self.config.bind, self.config.http_port) {
            let spec = self.spec_nginx()?;
            let mut cmd = Command::new(&spec.binary);
            cmd.args([
                "-p",
                &self.paths.posix(&self.paths.root),
                "-c",
                &self.paths.posix(&self.paths.nginx_conf()),
                "-s",
                "reload",
            ])
            .current_dir(self.paths.bin.join("nginx"));
            let _ = crate::win_spawn::status_silent(&mut cmd);
        }
        Ok(sites)
    }

    pub fn start_dns_or_hosts(&mut self) -> Result<()> {
        if self.dns_stop.is_some() {
            // Aun con DNS vivo, refrescar hosts: Windows no consulta 127.0.0.1:53
            // a menos que el adaptador lo tenga configurado.
            let sites = scan_sites(&self.paths, &self.config)?;
            match hosts::apply_hosts(&sites) {
                Ok(()) => {
                    self.last_dns = format!(
                        "DNS :53 + hosts (*.{})",
                        self.config.tld
                    );
                }
                Err(h) => {
                    self.last_dns = format!(
                        "DNS :53 activo; hosts falló ({h}). Abre el panel como admin o añade *.{} a hosts",
                        self.config.tld
                    );
                }
            }
            return Ok(());
        }
        let sites = scan_sites(&self.paths, &self.config)?;
        let mut dns_ok = false;
        match dns::try_bind() {
            Ok(_sock) => {
                drop(_sock);
                if let Ok(exe) = std::env::current_exe() {
                    if exe.file_name().and_then(|n| n.to_str()) == Some("devkit.exe") {
                        let pidfile = self.paths.logs.join("dns.pid");
                        let mut cmd = Command::new(&exe);
                        cmd.arg("dns-serve")
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null());
                        #[cfg(windows)]
                        cmd.creation_flags(DETACHED);
                        let _inherit_guard = crate::win_spawn::StdioInheritGuard::clear();
                        if let Ok(child) = cmd.spawn() {
                            drop(_inherit_guard);
                            let _ = fs::write(&pidfile, child.id().to_string());
                            std::mem::forget(child);
                            dns_ok = true;
                        }
                    }
                }
                if !dns_ok {
                    let stop = Arc::new(AtomicBool::new(false));
                    let handle = dns::spawn(stop.clone())?;
                    self.dns_stop = Some(stop);
                    self.dns_thread = Some(handle);
                    dns_ok = true;
                }
            }
            Err(_) => {
                dns_ok = false;
            }
        }

        // Hosts es la vía fiable en Windows (el DNS local solo sirve si el NIC apunta a 127.0.0.1).
        match hosts::apply_hosts(&sites) {
            Ok(()) => {
                self.last_dns = if dns_ok {
                    format!("hosts + DNS :53 (*.{})", self.config.tld)
                } else {
                    format!("archivo hosts (*.{})", self.config.tld)
                };
                #[cfg(windows)]
                {
                    let mut cmd = Command::new("ipconfig");
                    cmd.args(["/flushdns"]);
                    let _ = crate::win_spawn::status_silent(&mut cmd);
                }
            }
            Err(h) => {
                self.last_dns = if dns_ok {
                    format!(
                        "DNS :53 (*.{}); hosts sin permiso — ejecuta como admin ({h})",
                        self.config.tld
                    )
                } else {
                    format!("sin DNS ni hosts: {h}")
                };
            }
        }
        Ok(())
    }

    pub fn stop_dns(&mut self) {
        if let Some(s) = &self.dns_stop {
            s.store(true, Ordering::Relaxed);
        }
        self.dns_stop = None;
        self.dns_thread = None;
        let pidfile = self.paths.logs.join("dns.pid");
        if let Ok(text) = fs::read_to_string(&pidfile) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                let mut cmd = Command::new("taskkill");
                cmd.args(["/PID", &pid.to_string(), "/F", "/T"]);
                let _ = crate::win_spawn::status_silent(&mut cmd);
            }
            let _ = fs::remove_file(pidfile);
        }
        self.last_dns = "apagado".into();
    }

    fn init_mariadb_if_needed(&self) -> Result<()> {
        write_mysql_ini(&self.paths, &self.config)?;
        let datadir = self.paths.data.join("mysql");
        fs::create_dir_all(&datadir)?;
        let marker = datadir.join("mysql");
        if marker.exists() {
            return Ok(());
        }
        let installer = self.paths.mysql_install_db();
        if installer.exists() {
            let mut cmd = Command::new(&installer);
            cmd.arg(format!("--datadir={}", self.paths.posix(&datadir)));
            let status = crate::win_spawn::status_silent(&mut cmd)?;
            if !status.success() {
                return Err(Error::msg("mysql_install_db falló"));
            }
            return Ok(());
        }
        let mysqld = self.paths.mysqld();
        if mysqld.exists() {
            let mut cmd = Command::new(&mysqld);
            cmd.args([
                format!("--datadir={}", self.paths.posix(&datadir)),
                "--initialize-insecure".into(),
            ]);
            let status = crate::win_spawn::status_silent(&mut cmd)?;
            if !status.success() {
                return Err(Error::msg("mysqld --initialize-insecure falló"));
            }
        }
        Ok(())
    }

    fn set_mysql_password_if_needed(&self) -> Result<()> {
        // Alinea el servidor con los secretos; si hay drift hacia root vacío, sana el secreto.
        let creds = mysql_credentials(&self.paths)?;
        if self.mysql_ping(&creds.user, &creds.password) {
            return Ok(());
        }
        let empty_ok = self.mysql_ping("root", "");
        if heal_mysql_secret_toward_empty(&self.paths, false, empty_ok)? {
            return Ok(());
        }
        if self.apply_mysql_credentials(&creds, None).is_ok() {
            return Ok(());
        }
        self.recover_mysql_with_skip_grants(&creds, true)
    }

    fn mysql_ping(&self, user: &str, password: &str) -> bool {
        let admin = self.paths.mysqladmin();
        if !admin.exists() {
            return false;
        }
        if !crate::health::is_port_open(&self.config.bind, self.config.mysql_port) {
            return false;
        }
        let port = self.config.mysql_port.to_string();
        let mut args = crate::secrets::mysql_cli_auth_args(user, password);
        args.extend([
            "-h".into(),
            "127.0.0.1".into(),
            "-P".into(),
            port,
            "ping".into(),
        ]);
        let mut cmd = Command::new(&admin);
        cmd.args(&args);
        crate::win_spawn::status_silent(&mut cmd)
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Fuerza secreto y servidor a `root` sin contraseña (default local).
    pub fn align_mysql_local_default(&mut self) -> Result<String> {
        let previous = mysql_credentials(&self.paths).ok();
        let desired = local_default_mysql_credentials();
        write_mysql_credentials(&self.paths, &desired)?;
        write_mysql_ini(&self.paths, &self.config)?;
        if !crate::health::is_port_open(&self.config.bind, self.config.mysql_port) {
            self.recover_mysql_with_skip_grants(&desired, true)?;
            return Ok("MariaDB recuperada y arrancada: root sin contraseña".into());
        }
        match self.apply_mysql_credentials(&desired, previous.as_ref()) {
            Ok(()) => Ok("MariaDB alineada: root sin contraseña".into()),
            Err(_) => {
                self.recover_mysql_with_skip_grants(&desired, true)?;
                Ok("MariaDB recuperada: root sin contraseña (reinicio local)".into())
            }
        }
    }

    /// Si ninguna clave conocida entra, reinicia solo el mysqld de DevKit en 127.0.0.1
    /// con `--skip-grant-tables`, fija la contraseña y lo deja otra vez en marcha.
    fn recover_mysql_with_skip_grants(&self, desired: &DbCredentials, restart: bool) -> Result<()> {
        crate::bind::require_localhost(&self.config.bind)?;
        let spec = self.spec_mariadb()?;
        let _ = self.supervisor.stop(&spec);
        let _ = crate::health::wait_until_closed(&self.config.bind, self.config.mysql_port, 40);
        if crate::health::is_port_open(&self.config.bind, self.config.mysql_port) {
            return Err(Error::msg(
                "el puerto MariaDB de DevKit sigue ocupado; no se tocó otro servidor",
            ));
        }

        let mut cmd = Command::new(self.paths.mysqld());
        cmd.args([
            format!(
                "--defaults-file={}",
                self.paths.posix(&self.paths.mysql_cnf())
            ),
            "--skip-grant-tables".into(),
            format!("--bind-address={}", self.config.bind),
        ]);
        #[cfg(not(windows))]
        cmd.arg("--console");
        cmd.current_dir(self.paths.bin.join("mariadb"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::win_spawn::hide_console(&mut cmd);
        let _guard = crate::win_spawn::StdioInheritGuard::clear();
        let mut child = cmd.spawn().map_err(|e| {
            Error::msg(format!("no se pudo arrancar MariaDB en recuperación: {e}"))
        })?;
        drop(_guard);

        let opened = crate::health::wait_until_open(&self.config.bind, self.config.mysql_port, 80);
        let applied = if opened {
            self.exec_mysql_sql(&mysql_force_password_sql(desired))
        } else {
            Err(Error::msg(
                "MariaDB en recuperación no abrió el puerto local",
            ))
        };

        let _ = child.kill();
        let _ = child.wait();
        let _ = self.supervisor.stop(&spec);
        let _ = crate::health::wait_until_closed(&self.config.bind, self.config.mysql_port, 40);
        applied?;

        if restart {
            self.supervisor.start(spec, true)?;
            if !self.mysql_ping(&desired.user, &desired.password) {
                return Err(Error::msg(
                    "MariaDB reinició pero sigue sin aceptar las credenciales locales",
                ));
            }
        }
        Ok(())
    }

    fn exec_mysql_sql(&self, sql: &str) -> Result<()> {
        let mysql = self.paths.bin.join("mariadb").join("bin").join("mysql.exe");
        let mysql = if mysql.exists() {
            mysql
        } else {
            self.paths.bin.join("mariadb").join("bin").join("mysql")
        };
        let mut cmd = Command::new(&mysql);
        cmd.args([
            "-h",
            "127.0.0.1",
            "-P",
            &self.config.mysql_port.to_string(),
            "-u",
            "root",
            "--protocol=TCP",
            "--skip-password",
            "-e",
            sql,
        ]);
        let status = crate::win_spawn::status_silent(&mut cmd)
            .map_err(|e| Error::msg(format!("mysql de recuperación falló: {e}")))?;
        if !status.success() {
            return Err(Error::msg(
                "no se pudo fijar la contraseña de MariaDB en modo recuperación",
            ));
        }
        Ok(())
    }

    /// Intenta autenticar y, si hace falta, cambiar la contraseña desde `previous`.
    fn apply_mysql_credentials(
        &self,
        desired: &DbCredentials,
        previous: Option<&DbCredentials>,
    ) -> Result<()> {
        let admin = self.paths.mysqladmin();
        if !admin.exists() {
            return Ok(());
        }
        if !crate::health::is_port_open(&self.config.bind, self.config.mysql_port) {
            return Ok(());
        }

        let port = self.config.mysql_port.to_string();
        if self.mysql_ping(&desired.user, &desired.password) {
            return Ok(());
        }

        // Candidatos para admin actual: previous → root vacío → desired user vacío → previous user vacío.
        let mut attempts: Vec<(String, String)> = Vec::new();
        if let Some(prev) = previous {
            attempts.push((prev.user.clone(), prev.password.clone()));
            if !prev.password.is_empty() {
                attempts.push((prev.user.clone(), String::new()));
            }
        }
        attempts.push(("root".into(), String::new()));
        attempts.push((desired.user.clone(), String::new()));

        let mut authed: Option<(String, String)> = None;
        for (u, p) in attempts {
            if self.mysql_ping(&u, &p) {
                authed = Some((u, p));
                break;
            }
        }
        let Some((admin_user, admin_pass)) = authed else {
            return Err(Error::msg(
                "no se pudo conectar a MariaDB para aplicar credenciales (¿está arrancada?)",
            ));
        };

        // Si el usuario deseado no es el de admin, créalo/actualízalo vía mysql client.
        if desired.user != admin_user {
            self.ensure_mysql_user(&admin_user, &admin_pass, desired)?;
        }

        let mut args = crate::secrets::mysql_cli_auth_args(&admin_user, &admin_pass);
        args.extend([
            "-h".into(),
            "127.0.0.1".into(),
            "-P".into(),
            port.clone(),
            "password".into(),
            desired.password.clone(),
        ]);
        // mysqladmin password aplica al usuario de -u; si desired != admin_user ya lo manejamos arriba.
        if desired.user == admin_user {
            let mut cmd = Command::new(&admin);
            cmd.args(&args);
            let status = crate::win_spawn::status_silent(&mut cmd)?;
            if !status.success() {
                return Err(Error::msg(
                    "mysqladmin no pudo cambiar la contraseña de MariaDB",
                ));
            }
        }

        if !self.mysql_ping(&desired.user, &desired.password) {
            return Err(Error::msg(
                "credenciales guardadas pero MariaDB no acepta el nuevo login",
            ));
        }
        Ok(())
    }

    fn ensure_mysql_user(
        &self,
        admin_user: &str,
        admin_pass: &str,
        desired: &DbCredentials,
    ) -> Result<()> {
        let mysql = self.paths.bin.join("mariadb").join("bin").join("mysql.exe");
        let mysql = if mysql.exists() {
            mysql
        } else {
            self.paths.bin.join("mariadb").join("bin").join("mysql")
        };
        if !mysql.exists() {
            return Err(Error::msg(
                "no está mysql.exe para crear el usuario; deja el usuario en root o instala MariaDB",
            ));
        }
        let pwd_sql = desired.password.replace('\'', "''");
        let user = &desired.user;
        let sql = format!(
            "CREATE USER IF NOT EXISTS '{user}'@'127.0.0.1' IDENTIFIED BY '{pwd_sql}';\
             CREATE USER IF NOT EXISTS '{user}'@'localhost' IDENTIFIED BY '{pwd_sql}';\
             GRANT ALL PRIVILEGES ON *.* TO '{user}'@'127.0.0.1' WITH GRANT OPTION;\
             GRANT ALL PRIVILEGES ON *.* TO '{user}'@'localhost' WITH GRANT OPTION;\
             FLUSH PRIVILEGES;"
        );
        let mut args = crate::secrets::mysql_cli_auth_args(admin_user, admin_pass);
        args.extend([
            "-h".into(),
            "127.0.0.1".into(),
            "-P".into(),
            self.config.mysql_port.to_string(),
            "-e".into(),
            sql,
        ]);
        let mut cmd = Command::new(&mysql);
        cmd.args(&args);
        let status = crate::win_spawn::status_silent(&mut cmd)?;
        if !status.success() {
            return Err(Error::msg(format!(
                "no se pudo crear/actualizar el usuario MariaDB '{user}'"
            )));
        }
        Ok(())
    }

    pub fn db_credentials(&self) -> Result<DbCredentials> {
        mysql_credentials(&self.paths)
    }

    /// Guarda secretos, actualiza my.cnf y aplica en MariaDB si está en marcha.
    pub fn update_db_credentials(&mut self, creds: DbCredentials) -> Result<String> {
        let previous = mysql_credentials(&self.paths).ok();
        let creds = creds.normalized();
        creds.validate()?;
        crate::secrets::write_mysql_credentials(&self.paths, &creds)?;
        write_mysql_ini(&self.paths, &self.config)?;
        match self.apply_mysql_credentials(&creds, previous.as_ref()) {
            Err(_) => {
                self.recover_mysql_with_skip_grants(&creds, true)?;
            }
            Ok(()) => {}
        }
        if creds.password.is_empty() {
            return Ok(format!(
                "credenciales OK: usuario `{}` sin contraseña (local)",
                creds.user
            ));
        }
        Ok(format!(
            "credenciales OK: usuario `{}` con contraseña",
            creds.user
        ))
    }

    pub fn check_ports(&self) -> Result<Vec<PortCheck>> {
        let specs = self.specs()?;
        let rows: Vec<_> = specs
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    s.display_name.clone(),
                    s.bind_host.clone(),
                    s.port,
                    s.pidfile.clone(),
                )
            })
            .collect();
        Ok(crate::ports::check_many(&rows))
    }

    /// Fila de grupo Python para el panel (no es un proceso real; start/stop expanden a `python-*`).
    fn python_group_snapshot(&self, specs: &[ServiceSpec]) -> ServiceSnapshot {
        let v = &self.config.python_version;
        let installed = self.paths.python_exe(v).is_file();
        let py_specs: Vec<_> = specs
            .iter()
            .filter(|s| s.id.starts_with("python-"))
            .collect();
        let running = py_specs
            .iter()
            .filter(|s| {
                matches!(
                    self.supervisor.snapshot(s).status,
                    ServiceStatus::Running
                )
            })
            .count();
        let (status, detail) = if !installed {
            (ServiceStatus::Stopped, format!("no instalado — setup --python {v}"))
        } else if py_specs.is_empty() {
            (ServiceStatus::Stopped, "sin sitios Python".into())
        } else if running == py_specs.len() {
            (
                ServiceStatus::Running,
                format!("{running}/{} sitios", py_specs.len()),
            )
        } else if running > 0 {
            (
                ServiceStatus::Starting,
                format!("{running}/{} sitios", py_specs.len()),
            )
        } else {
            (
                ServiceStatus::Stopped,
                format!("0/{} sitios", py_specs.len()),
            )
        };
        ServiceSnapshot {
            id: "python".into(),
            display_name: format!("Python {v}"),
            status,
            bind: self.config.bind.clone(),
            port: python_site::PYTHON_PORT_BASE,
            pid: None,
            detail,
        }
    }

    /// Fila de grupo Node para el panel (start/stop expanden a `node-*`).
    fn node_group_snapshot(&self, specs: &[ServiceSpec]) -> ServiceSnapshot {
        let installed = self.paths.node_exe().is_file();
        let node_specs: Vec<_> = specs.iter().filter(|s| s.id.starts_with("node-")).collect();
        let running = node_specs
            .iter()
            .filter(|s| {
                matches!(
                    self.supervisor.snapshot(s).status,
                    ServiceStatus::Running
                )
            })
            .count();
        let (status, detail) = if !installed {
            (ServiceStatus::Stopped, "no instalado — setup".into())
        } else if node_specs.is_empty() {
            (ServiceStatus::Stopped, "sin sitios Node".into())
        } else if running == node_specs.len() {
            (
                ServiceStatus::Running,
                format!("{running}/{} sitios", node_specs.len()),
            )
        } else if running > 0 {
            (
                ServiceStatus::Starting,
                format!("{running}/{} sitios", node_specs.len()),
            )
        } else {
            (
                ServiceStatus::Stopped,
                format!("0/{} sitios", node_specs.len()),
            )
        };
        ServiceSnapshot {
            id: "node".into(),
            display_name: "Node".into(),
            status,
            bind: self.config.bind.clone(),
            port: node_site::NODE_PORT_BASE,
            pid: None,
            detail,
        }
    }

    /// Lista para panel/CLI: stack fijo + grupos Python/Node; oculta `python-*` / `node-*`.
    fn services_for_ui(&self, specs: &[ServiceSpec]) -> Vec<ServiceSnapshot> {
        let mut services: Vec<_> = specs
            .iter()
            .filter(|s| !s.id.starts_with("python-") && !s.id.starts_with("node-"))
            .map(|s| self.supervisor.snapshot(s))
            .collect();
        let py = self.python_group_snapshot(specs);
        let node = self.node_group_snapshot(specs);
        let idx = services
            .iter()
            .position(|s| s.id == "nginx")
            .map(|i| i + 1)
            .unwrap_or(services.len().min(1));
        services.insert(idx, py);
        let idx_node = services
            .iter()
            .position(|s| s.id == "python")
            .map(|i| i + 1)
            .unwrap_or(idx + 1);
        services.insert(idx_node, node);
        services
    }

    /// Estado rápido para el panel (sin netstat en cada poll).
    pub fn status_light(&self) -> Result<StackStatus> {
        let specs = self.specs().unwrap_or_default();
        let services = self.services_for_ui(&specs);
        let sites = scan_sites(&self.paths, &self.config)?;
        let port_checks = crate::ports::cached_port_checks_fresh(std::time::Duration::from_secs(8))
            .or_else(crate::ports::cached_port_checks)
            .unwrap_or_default();
        let mut warnings = Vec::new();
        for check in &port_checks {
            if check.is_conflict() {
                warnings.push(check.summary());
            }
        }
        // Si no hay caché, marca Unknown en servicios sin bloquear la UI.
        for s in &services {
            if s.detail.contains("Revisar puertos") {
                warnings.push(format!(
                    "{} :{} parece ocupado — usa Revisar puertos",
                    s.display_name, s.port
                ));
            }
        }
        Ok(StackStatus {
            root: self.paths.root.clone(),
            php_version: self.config.php_version.clone(),
            python_version: self.config.python_version.clone(),
            node_ready: self.paths.node_exe().is_file(),
            services,
            sites,
            dns: self.last_dns.clone(),
            warnings,
            port_checks,
        })
    }

    pub fn status(&self) -> Result<StackStatus> {
        // Compat CLI: un escaneo completo de puertos (puede tardar 1–2s).
        let mut st = self.status_light()?;
        let port_checks = self.check_ports().unwrap_or_default();
        st.warnings.clear();
        for check in &port_checks {
            if check.is_conflict() {
                st.warnings.push(check.summary());
            }
        }
        st.port_checks = port_checks;
        let specs = self.specs().unwrap_or_default();
        st.services = self.services_for_ui(&specs);
        for svc in &mut st.services {
            if svc.id == "python" || svc.id == "node" {
                continue;
            }
            if let Some(check) = st.port_checks.iter().find(|c| c.service == svc.id) {
                if check.is_conflict() {
                    svc.detail = check.summary();
                    svc.status = ServiceStatus::Stopped;
                } else if matches!(check.owner, crate::ports::PortOwner::Ours { .. }) {
                    svc.status = ServiceStatus::Running;
                    svc.detail = check.summary();
                }
            }
        }
        Ok(st)
    }

    pub fn start_all(&mut self, detach: bool) -> Result<StackStatus> {
        let ids = crate::paths::AUTO_START_SERVICE_IDS
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>();
        self.start_services(&ids, detach)
    }

    /// Arranca un subconjunto de servicios (orden fijo; DNS/hosts una vez).
    pub fn start_services(&mut self, ids: &[String], detach: bool) -> Result<StackStatus> {
        self.paths.ensure()?;
        eprintln!("devkit: preparando sitios…");
        self.reload_sites()?;
        let ordered = self.expand_service_ids(ids)?;
        if ordered.is_empty() {
            return self.status();
        }
        eprintln!("devkit: DNS / hosts…");
        self.start_dns_or_hosts()?;
        let mut warnings = Vec::new();

        eprintln!("devkit: comprobando puertos…");
        let port_checks = self.check_ports().unwrap_or_default();
        for check in &port_checks {
            if check.is_conflict() {
                warnings.push(check.summary());
            }
        }

        if ordered.iter().any(|id| id == "mariadb") && self.paths.mysqld().exists() {
            if let Err(e) = self.init_mariadb_if_needed() {
                warnings.push(format!("MariaDB init: {e}"));
            }
        }

        let specs = self.specs()?;
        for id in &ordered {
            if let Some(spec) = specs.iter().find(|s| s.id == *id).cloned() {
                let blocked = port_checks
                    .iter()
                    .find(|c| c.service == *id)
                    .is_some_and(|c| c.is_conflict());
                if blocked {
                    continue;
                }
                eprintln!("devkit: arrancando {}…", spec.display_name);
                match self.supervisor.start(spec, detach) {
                    Ok(snap) => {
                        if snap.status == ServiceStatus::Crashed {
                            warnings.push(format!("{}: {}", snap.display_name, snap.detail));
                        }
                    }
                    Err(e) => warnings.push(e.to_string()),
                }
            }
        }
        if ordered.iter().any(|id| id == "mariadb")
            && crate::health::is_port_open(&self.config.bind, self.config.mysql_port)
        {
            if let Err(e) = self.set_mysql_password_if_needed() {
                warnings.push(format!("MariaDB credenciales: {e}"));
            }
        }
        eprintln!("devkit: listo");
        let mut st = self.status()?;
        st.warnings.extend(warnings);
        st.port_checks = self.check_ports().unwrap_or_default();
        Ok(st)
    }

    pub fn stop_all(&mut self) -> Result<StackStatus> {
        let specs = self.specs().unwrap_or_default();
        for spec in specs.iter().rev() {
            if spec.id == "mariadb" {
                let creds = mysql_credentials(&self.paths).unwrap_or(DbCredentials {
                    user: "root".into(),
                    password: String::new(),
                });
                let _ = self.supervisor.stop_mysql_admin(
                    spec,
                    &self.paths.mysqladmin(),
                    &creds.user,
                    &creds.password,
                );
            } else {
                let _ = self.supervisor.stop(spec);
            }
        }
        self.stop_dns();
        self.status()
    }

    pub fn start_service(&mut self, id: &str, detach: bool) -> Result<ServiceSnapshot> {
        self.reload_sites()?;
        if id == "python" {
            let v = &self.config.python_version;
            if !self.paths.python_exe(v).is_file() {
                return Err(Error::msg(format!(
                    "Python {v} no está instalado. Ejecuta `devkit setup --python {v}`"
                )));
            }
            let _ = self.start_services(&["python".into()], detach)?;
            let specs = self.specs().unwrap_or_default();
            return Ok(self.python_group_snapshot(&specs));
        }
        if id == "node" {
            if !self.paths.node_exe().is_file() {
                return Err(Error::msg(
                    "Node no está instalado. Ejecuta `devkit setup`",
                ));
            }
            let _ = self.start_services(&["node".into()], detach)?;
            let specs = self.specs().unwrap_or_default();
            return Ok(self.node_group_snapshot(&specs));
        }
        if id == "mariadb" {
            self.init_mariadb_if_needed()?;
        }
        let spec = self
            .specs()?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| Error::msg(format!("servicio desconocido: {id}")))?;
        let snap = self.supervisor.start(spec, detach)?;
        if id == "mariadb" && snap.status == ServiceStatus::Running {
            if let Err(e) = self.set_mysql_password_if_needed() {
                return Ok(ServiceSnapshot {
                    detail: format!("arrancó; credenciales: {e}"),
                    ..snap
                });
            }
        }
        Ok(snap)
    }

    pub fn stop_service(&mut self, id: &str) -> Result<ServiceSnapshot> {
        if id == "python" {
            let specs = self.specs()?;
            for spec in specs.iter().filter(|s| s.id.starts_with("python-")).rev() {
                let _ = self.supervisor.stop(spec);
            }
            return Ok(self.python_group_snapshot(&specs));
        }
        if id == "node" {
            let specs = self.specs()?;
            for spec in specs.iter().filter(|s| s.id.starts_with("node-")).rev() {
                let _ = self.supervisor.stop(spec);
            }
            return Ok(self.node_group_snapshot(&specs));
        }
        let spec = self
            .specs()?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| Error::msg(format!("servicio desconocido: {id}")))?;
        if spec.id == "mariadb" {
            let creds = mysql_credentials(&self.paths).unwrap_or(DbCredentials {
                user: "root".into(),
                password: String::new(),
            });
            return self.supervisor.stop_mysql_admin(
                &spec,
                &self.paths.mysqladmin(),
                &creds.user,
                &creds.password,
            );
        }
        self.supervisor.stop(&spec)
    }

    /// Reinicia un servicio (o grupo `python`/`node`): stop + start detach.
    pub fn restart_service(&mut self, id: &str) -> Result<()> {
        self.stop_service(id)?;
        self.start_service(id, true)?;
        Ok(())
    }

    pub fn use_php(&mut self, version: &str) -> Result<()> {
        if !crate::php_version::supported_php_major(version) {
            return Err(Error::msg(format!(
                "PHP {version} no soportado; majors: {}",
                crate::php_version::SUPPORTED_PHP_MAJORS.join(", ")
            )));
        }
        let cgi = self.paths.php_cgi(version);
        if !cgi.exists() {
            return Err(Error::msg(format!(
                "PHP {version} no está en {}. Ejecuta `devkit setup --php {version}`",
                cgi.display()
            )));
        }
        let installed = crate::php_version::read_installed_version(&self.paths.php_exe(version))
            .or_else(|_| crate::php_version::read_installed_version(&cgi))?;
        if !crate::php_version::meets_php2shell_minimum(&installed, version) {
            let min = crate::php_version::minimum_secure_patch(version).unwrap_or("?");
            return Err(Error::msg(format!(
                "PHP {installed} no tiene el parche php2shell (mínimo {min}). Ejecuta `devkit setup --php {version}`"
            )));
        }
        let was_running = matches!(
            check_service_port(
                "php",
                "PHP",
                &self.config.bind,
                self.config.php_port,
                &self.paths.logs.join("php-cgi.pid"),
            )
            .owner,
            crate::ports::PortOwner::Ours { .. }
        );
        if was_running {
            let _ = self.stop_service("php");
        }
        self.config.php_version = version.to_string();
        self.config.save(&self.paths.config_file())?;
        write_php_ini(&self.paths, &self.paths.php_dir(version), &self.config)?;
        self.reload_sites()?;
        if was_running {
            self.start_service("php", true)?;
        }
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(())
    }

    pub fn php_versions(&self) -> Result<Vec<String>> {
        list_php_versions(&self.paths)
    }

    pub fn use_python(&mut self, version: &str) -> Result<()> {
        if !crate::python_version::supported_python_major(version) {
            return Err(Error::msg(format!(
                "Python {version} no soportado; majors: {}",
                crate::python_version::SUPPORTED_PYTHON_MAJORS.join(", ")
            )));
        }
        let exe = self.paths.python_exe(version);
        if !exe.is_file() {
            return Err(Error::msg(format!(
                "Python {version} no está en {}. Ejecuta `devkit setup --python {version}`",
                exe.display()
            )));
        }
        self.config.python_version = version.to_string();
        self.config.save(&self.paths.config_file())?;
        let _ = crate::path_env::sync_configured(&self.paths, &self.config);
        Ok(())
    }

    pub fn python_versions(&self) -> Result<Vec<String>> {
        list_python_versions(&self.paths)
    }

    pub fn create_site(&mut self, kind: &str, name: &str) -> Result<std::path::PathBuf> {
        self.create_site_with_log(kind, name, &mut |_| {})
    }

    pub fn create_site_with_log(
        &mut self,
        kind: &str,
        name: &str,
        on_line: &mut impl FnMut(&str),
    ) -> Result<std::path::PathBuf> {
        let path = match kind {
            "blank" | "php" => create::create_blank(&self.paths, name)?,
            "laravel" => {
                create::create_laravel(&self.paths, &self.config.php_version, name, on_line)?
            }
            "wordpress" | "wp" => create::create_wordpress(&self.paths, name)?,
            "python" | "flask" | "fastapi" | "django" => python_site::create_python_site(
                &self.paths,
                &self.config.python_version,
                kind,
                name,
                &self.config.tld,
                on_line,
            )?,
            "node" | "express" => {
                node_site::create_node_site(&self.paths, kind, name, on_line)?
            }
            other => {
                return Err(Error::msg(format!(
                    "tipo desconocido '{other}' (blank|laravel|wordpress|python|flask|fastapi|django|node|express)"
                )))
            }
        };
        // Regenera vhosts (Laravel → public/) y hosts.
        self.reload_sites()?;
        let _ = self.ensure_hosts();
        if matches!(kind, "python" | "flask" | "fastapi" | "django") {
            let safe = crate::site::parse_site_name(name)?;
            let svc_id = format!("python-{safe}");
            // Arranca el proceso si el grupo Python ya está en marcha (o Nginx, como señal de stack activo).
            let nginx_up = crate::health::is_port_open(&self.config.bind, self.config.http_port);
            if nginx_up {
                match self.start_service(&svc_id, true) {
                    Ok(_) => {}
                    Err(e) => crate::process_stream::write_log_line(
                        on_line,
                        &format!("aviso: no se pudo arrancar {svc_id}: {e}"),
                    ),
                }
            }
        }
        if matches!(kind, "node" | "express") {
            let safe = crate::site::parse_site_name(name)?;
            let svc_id = format!("node-{safe}");
            let nginx_up = crate::health::is_port_open(&self.config.bind, self.config.http_port);
            if nginx_up {
                match self.start_service(&svc_id, true) {
                    Ok(_) => {}
                    Err(e) => crate::process_stream::write_log_line(
                        on_line,
                        &format!("aviso: no se pudo arrancar {svc_id}: {e}"),
                    ),
                }
            }
        }
        crate::process_stream::write_log_line(
            on_line,
            &format!("✓ Sitio listo: {}", path.display()),
        );
        Ok(path)
    }

    pub fn delete_site(&mut self, name: &str) -> Result<String> {
        let safe = crate::site::parse_site_name(name)?;
        let project = self.paths.www.join(&safe);
        if python_site::is_python_site(&project) {
            let svc_id = format!("python-{safe}");
            let _ = self.stop_service(&svc_id);
            let _ = python_site::release_port(&self.paths, &safe);
        }
        if node_site::is_node_site(&project) {
            let svc_id = format!("node-{safe}");
            let _ = self.stop_service(&svc_id);
            let _ = node_site::release_port(&self.paths, &safe);
        }
        create::delete_site(&self.paths, name)?;
        self.reload_sites()?;
        let _ = self.ensure_hosts();
        Ok(format!("sitio '{name}' eliminado"))
    }

    /// Reescribe todos los vhosts nginx según www/ (Laravel usa public/).
    /// Pisa ediciones manuales de los .conf.
    pub fn regenerate_vhosts(&mut self) -> Result<String> {
        let sites = self.reload_sites_inner(false)?;
        let n = sites.iter().filter(|s| s.name != "default").count();
        Ok(format!(
            "vhosts regenerados ({n} sitios). Laravel usa document root public/."
        ))
    }

    pub fn site_vhost_path(&self, name: &str) -> Result<std::path::PathBuf> {
        let safe = crate::site::parse_site_name(name)?;
        if safe == "default" {
            return Ok(self.paths.nginx_conf());
        }
        Ok(self.paths.nginx_sites().join(format!("{safe}.conf")))
    }

    pub fn open_site_vhost(&self, name: &str) -> Result<String> {
        let path = self.site_vhost_path(name)?;
        if !path.exists() {
            return Err(Error::msg(format!(
                "no existe {}; pulsa Regenerar vhosts",
                path.display()
            )));
        }
        open_in_editor(&path)?;
        Ok(path.display().to_string())
    }

    /// Ajustes de MariaDB (puerto + opciones de my.ini) para el panel.
    pub fn mysql_settings(&self) -> MysqlSettings {
        MysqlSettings::from_config(&self.config)
    }

    /// Guarda ajustes de MariaDB, reescribe my.ini y reinicia el servicio si estaba en marcha.
    pub fn update_mysql_settings(&mut self, settings: MysqlSettings) -> Result<String> {
        settings.validate()?;
        let mut ports = crate::ports::PortsSettings::from_config(&self.config);
        ports.mysql_port = settings.mysql_port;
        ports.validate()?;
        settings.apply_to(&mut self.config);
        self.config.save(&self.paths.config_file())?;
        write_mysql_ini(&self.paths, &self.config)?;
        let mut restarted = false;
        if self.paths.mysqld().exists() {
            let running = matches!(
                self.supervisor.snapshot(&self.spec_mariadb()?).status,
                ServiceStatus::Running
            );
            if running {
                let _ = self.stop_service("mariadb");
                let _ = self.start_service("mariadb", true);
                restarted = true;
            }
        }
        Ok(format!(
            "configuración MariaDB guardada{}",
            if restarted { " (MariaDB reiniciado)" } else { "" }
        ))
    }

    /// Abre `etc/mysql/my.ini` en el editor (lo genera si no existe).
    pub fn open_mysql_ini(&self) -> Result<String> {
        if !self.paths.mysql_cnf().exists() {
            write_mysql_ini(&self.paths, &self.config)?;
        }
        let path = self.paths.mysql_cnf();
        open_in_editor(&path)?;
        Ok(path.display().to_string())
    }

    pub fn list_php_extensions(&self) -> Result<Vec<crate::php::PhpExtensionInfo>> {
        let dir = self.paths.php_dir(&self.config.php_version);
        crate::php::list_php_extensions(&dir, &self.config)
    }

    pub fn set_php_extensions(&mut self, names: Vec<String>) -> Result<String> {
        let dir = self.paths.php_dir(&self.config.php_version);
        let validated = crate::php::validate_extension_names(&names, &dir)?;
        self.config.php_extensions = validated.clone();
        self.config.save(&self.paths.config_file())?;
        crate::php::write_php_ini(&self.paths, &dir, &self.config)?;
        // Reinicia PHP si estaba en marcha para cargar extensiones.
        let was = matches!(
            self.supervisor.snapshot(&self.spec_php()?).status,
            ServiceStatus::Running
        );
        if was {
            let _ = self.stop_service("php");
            let _ = self.start_service("php", true);
        }
        Ok(format!(
            "PHP {}: {} extensión(es) activas{}",
            self.config.php_version,
            validated.len(),
            if was { " (PHP reiniciado)" } else { "" }
        ))
    }

    pub fn enable_ssl(&mut self) -> Result<String> {
        let sites = scan_sites(&self.paths, &self.config)?;
        let msg = ssl::issue_certs(&self.paths, &mut self.config, &sites)?;
        self.reload_sites()?;
        Ok(msg)
    }

    pub fn pack(&self, out: Option<std::path::PathBuf>) -> Result<std::path::PathBuf> {
        pack::pack(&self.paths, out)
    }

    pub fn list_logs(&self, include_projects: bool) -> Result<Vec<crate::logs::LogEntry>> {
        crate::logs::list_logs(&self.paths, include_projects)
    }

    pub fn tail_log(&self, id_or_rel: &str, lines: Option<usize>) -> Result<String> {
        let path = crate::logs::resolve_log_path(&self.paths, id_or_rel)?;
        crate::logs::tail_lines(&path, crate::logs::clamp_lines(lines))
    }

    pub fn search_log(
        &self,
        id_or_rel: &str,
        query: &str,
        max_matches: Option<usize>,
    ) -> Result<Vec<String>> {
        let path = crate::logs::resolve_log_path(&self.paths, id_or_rel)?;
        crate::logs::search_lines(&path, query, max_matches.unwrap_or(50))
    }

    pub fn open_terminal(&self) -> Result<()> {
        terminal::open_terminal(&self.paths, &self.config)
    }

    pub fn isolated_path(&self) -> String {
        terminal::isolated_path(&self.paths, &self.config)
    }

    pub fn path_apply(&mut self, all_users: bool) -> Result<Vec<String>> {
        let scope = if all_users {
            crate::paths::PathEnvScope::Machine
        } else {
            crate::paths::PathEnvScope::User
        };
        let dirs = crate::path_env::apply(&self.paths, &self.config, scope)?;
        self.config.path_scope = scope;
        self.config.save(&self.paths.config_file())?;
        Ok(dirs)
    }

    pub fn path_remove(&mut self) -> Result<()> {
        crate::path_env::remove_all(&self.paths)?;
        self.config.path_scope = crate::paths::PathEnvScope::Off;
        self.config.save(&self.paths.config_file())?;
        Ok(())
    }

    /// Aplica (o quita) el PATH de Windows con el scope elegido, sin tocar el resto de ajustes.
    pub fn path_apply_scope(
        &mut self,
        scope: crate::paths::PathEnvScope,
    ) -> Result<String> {
        use crate::paths::PathEnvScope;
        match scope {
            PathEnvScope::Off => {
                self.path_remove()?;
                Ok("PATH: entradas de DevKit quitadas. Abre una terminal nueva para ver el cambio.".into())
            }
            PathEnvScope::User => {
                let dirs = self.path_apply(false)?;
                Ok(format!(
                    "PATH actualizado (tu usuario). Abre una terminal nueva.\n{}",
                    dirs.iter().map(|d| format!("  {d}")).collect::<Vec<_>>().join("\n")
                ))
            }
            PathEnvScope::Machine => {
                let dirs = self.path_apply(true)?;
                Ok(format!(
                    "PATH actualizado (todos los usuarios). Abre una terminal nueva.\n{}",
                    dirs.iter().map(|d| format!("  {d}")).collect::<Vec<_>>().join("\n")
                ))
            }
        }
    }

    pub fn ports_config(&self) -> crate::ports::PortsSettings {
        crate::ports::PortsSettings::from_config(&self.config)
    }

    /// Fuerza reescritura del bloque DevKit en el archivo hosts.
    pub fn ensure_hosts(&mut self) -> Result<String> {
        let sites = scan_sites(&self.paths, &self.config)?;
        hosts::apply_hosts(&sites)?;
        self.last_dns = format!("archivo hosts (*.{})", self.config.tld);
        Ok(format!(
            "hosts actualizado: bloque DevKit con {} sitio(s). El resto del archivo (Laragon, etc.) se conservó.",
            sites.len()
        ))
    }

    pub fn app_settings(&self) -> crate::paths::AppSettings {
        crate::paths::AppSettings::from_config(&self.config)
    }

    fn apply_path_scope_change(&self, prev: crate::paths::PathEnvScope) -> Result<()> {
        use crate::paths::PathEnvScope;
        let new = self.config.path_scope;
        if prev == new {
            return Ok(());
        }
        if new == PathEnvScope::Off {
            crate::path_env::remove_all(&self.paths)?;
        } else {
            crate::path_env::apply(&self.paths, &self.config, new)?;
        }
        Ok(())
    }

    /// Guarda ajustes de la app, regenera vhosts y actualiza hosts.
    pub fn update_app_settings(
        &mut self,
        settings: crate::paths::AppSettings,
    ) -> Result<String> {
        settings.validate()?;
        let prev_path = self.config.path_scope;
        settings.apply_to(&mut self.config);
        self.apply_path_scope_change(prev_path)?;
        self.config.save(&self.paths.config_file())?;
        let sites = self.reload_sites()?;
        let _ = self.ensure_hosts();
        Ok(format!(
            "configuración guardada ({} sitio(s), tld=.{}, junctions={}, php timeout={}s)",
            sites.len(),
            self.config.tld,
            if self.config.follow_www_junctions {
                "sí"
            } else {
                "no"
            },
            self.config.fastcgi_timeout_secs,
        ))
    }

    /// Guarda puertos, regenera configs y reinicia el stack.
    pub fn update_ports(&mut self, ports: crate::ports::PortsSettings) -> Result<StackStatus> {
        ports.validate()?;
        ports.apply_to(&mut self.config);
        self.config.save(&self.paths.config_file())?;
        crate::ports::clear_port_cache();
        // Regenera nginx/php/redis/mysql con los nuevos puertos.
        let _ = self.reload_sites();
        let _ = self.ensure_hosts();
        let _ = self.stop_all();
        self.start_all(true)
    }

    pub fn adminer_url(&self) -> String {
        format!("http://{}:{}/adminer/", self.config.bind, self.config.http_port)
    }

    pub fn default_url(&self) -> String {
        format!("http://{}:{}/", self.config.bind, self.config.http_port)
    }

    // --- Cron de sitios ---

    pub fn cron_list(&self, site: Option<&str>) -> Result<Vec<crate::site_cron::CronJobInfo>> {
        match site {
            Some(s) => crate::site_cron::list_site_jobs(&self.paths, s),
            None => crate::site_cron::list_all_jobs(&self.paths),
        }
    }

    pub fn cron_sync(&self, site: Option<&str>) -> Result<Vec<String>> {
        match site {
            Some(s) => crate::site_cron::sync_site(&self.paths, &self.config, s),
            None => crate::site_cron::sync_all(&self.paths, &self.config),
        }
    }

    pub fn cron_save_job(&self, site: &str, job: crate::site_cron::CronJob) -> Result<()> {
        crate::site_cron::upsert_job(&self.paths, site, job)
    }

    pub fn cron_remove_job(&self, site: &str, job_id: &str) -> Result<bool> {
        crate::site_cron::remove_job(&self.paths, site, job_id)
    }

    pub fn cron_disable(&self, site: Option<&str>) -> Result<Vec<String>> {
        match site {
            Some(s) => crate::site_cron::disable_site(&self.paths, s),
            None => crate::site_cron::disable_all(&self.paths),
        }
    }

    pub fn cron_run(
        &self,
        site: &str,
        job_id: &str,
        on_line: &mut impl FnMut(&str),
    ) -> Result<()> {
        crate::site_cron::run_job(&self.paths, &self.config, site, job_id, on_line)
    }

    // --- Updates ---

    pub fn update_check(&self) -> Result<Vec<crate::update::UpdateCandidate>> {
        crate::update::check_updates(&self.paths, &self.config)
    }

    pub fn update_cache(&self) -> Result<crate::update::UpdateCache> {
        crate::update::UpdateCache::load(&self.paths)
    }

    pub fn update_install(
        &mut self,
        id: &str,
        on_line: &mut impl FnMut(&str),
    ) -> Result<crate::update::UpdateCandidate> {
        // Parche sobre major activo: hay que soltar el proceso o Windows niega el borrado.
        let pause = crate::update::service_to_pause_for_install(
            id,
            &self.config.php_version,
            &self.config.python_version,
        );
        if let Some(svc) = pause {
            crate::process_stream::write_log_line(
                on_line,
                &format!("→ deteniendo {svc} para poder reemplazar archivos…"),
            );
            let _ = self.stop_service(svc);
        }
        // No muta config.php_version / python_version.
        let cand = crate::update::install_candidate(&self.paths, &self.config, id, on_line)?;
        if let Some(svc) = pause {
            crate::process_stream::write_log_line(on_line, &format!("→ rearrancando {svc}…"));
            let _ = self.start_service(svc, true);
        }
        Ok(cand)
    }

    pub fn update_activate(&mut self, id: &str) -> Result<String> {
        if id == "node-lts" {
            let _ = self.stop_service("node");
        }
        let msg = crate::update::activate_candidate(&self.paths, &mut self.config, id)?;
        // Reinicia el servicio afectado si estaba arriba.
        if id.starts_with("php-") {
            let _ = self.stop_service("php");
            let _ = self.start_service("php", true);
        } else if id.starts_with("python-") {
            let _ = self.stop_service("python");
            let _ = self.start_service("python", true);
        } else if id == "node-lts" {
            let _ = self.start_service("node", true);
        }
        Ok(msg)
    }

    pub fn update_schedule(&self, enable: bool, at: &str) -> Result<String> {
        if enable {
            crate::site_cron::schedule_update_check(&self.paths, at)?;
            Ok(format!(
                "tarea {} programada (semanal lun {})",
                crate::site_cron::update_check_task_name(),
                at
            ))
        } else {
            let removed = crate::site_cron::disable_update_check()?;
            Ok(if removed {
                "tarea update-check eliminada".into()
            } else {
                "no había tarea update-check".into()
            })
        }
    }

    pub fn update_schedule_status(&self) -> bool {
        crate::site_cron::update_check_scheduled()
    }
}

fn open_in_editor(path: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        let _ = Command::new("notepad")
            .arg(path)
            .spawn()
            .map_err(|e| Error::msg(format!("no se pudo abrir notepad: {e}")))?;
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
    Ok(())
}

fn mysql_force_password_sql(desired: &DbCredentials) -> String {
    let pwd = desired.password.replace('\'', "''");
    let user = &desired.user;
    format!(
        "FLUSH PRIVILEGES;\
         ALTER USER 'root'@'localhost' IDENTIFIED BY '{pwd}';\
         CREATE USER IF NOT EXISTS 'root'@'127.0.0.1' IDENTIFIED BY '{pwd}';\
         ALTER USER 'root'@'127.0.0.1' IDENTIFIED BY '{pwd}';\
         GRANT ALL PRIVILEGES ON *.* TO 'root'@'localhost' WITH GRANT OPTION;\
         GRANT ALL PRIVILEGES ON *.* TO 'root'@'127.0.0.1' WITH GRANT OPTION;\
         CREATE USER IF NOT EXISTS '{user}'@'localhost' IDENTIFIED BY '{pwd}';\
         ALTER USER '{user}'@'localhost' IDENTIFIED BY '{pwd}';\
         CREATE USER IF NOT EXISTS '{user}'@'127.0.0.1' IDENTIFIED BY '{pwd}';\
         ALTER USER '{user}'@'127.0.0.1' IDENTIFIED BY '{pwd}';\
         GRANT ALL PRIVILEGES ON *.* TO '{user}'@'localhost' WITH GRANT OPTION;\
         GRANT ALL PRIVILEGES ON *.* TO '{user}'@'127.0.0.1' WITH GRANT OPTION;\
         FLUSH PRIVILEGES;"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn force_password_sql_uses_empty_secret_for_root() {
        let sql = mysql_force_password_sql(&local_default_mysql_credentials());
        assert!(sql.contains("ALTER USER 'root'@'localhost' IDENTIFIED BY '';"));
        assert!(sql.contains("FLUSH PRIVILEGES;"));
        assert!(!sql.contains("IDENTIFIED BY 'x'"));
    }
}
