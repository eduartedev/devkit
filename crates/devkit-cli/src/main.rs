use clap::{Parser, Subcommand};
use devkit_core::DevKit;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "devkit", about = "Entorno local portable (Nginx + PHP/Python + MariaDB)", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Descarga binarios oficiales (HTTPS + SHA-256)
    Setup {
        /// Redis, Mailpit y mkcert. Más majors de PHP/Python. Node, Git y Python van en el setup básico.
        #[arg(long)]
        full: bool,
        /// Major de PHP (8.3, 8.4 o 8.5)
        #[arg(long)]
        php: Option<String>,
        /// Major de Python (3.12, 3.13 o 3.14)
        #[arg(long)]
        python: Option<String>,
    },
    /// Arranca el stack (detach por defecto)
    Start {
        service: Option<String>,
        #[arg(long)]
        foreground: bool,
    },
    Stop {
        service: Option<String>,
    },
    Status,
    /// Muestra qué proceso usa cada puerto del stack
    Ports,
    Reload,
    /// Cambia o lista versiones de PHP
    Php {
        #[command(subcommand)]
        cmd: PhpCmd,
    },
    /// Cambia o lista versiones de Python
    Python {
        #[command(subcommand)]
        cmd: PythonCmd,
    },
    /// Crea un proyecto en www/
    Create {
        kind: String,
        name: String,
    },
    /// Certificados locales (mkcert) y HTTPS :8443
    Ssl,
    /// Zip portable
    Pack {
        out: Option<PathBuf>,
    },
    /// Terminal con PATH de DevKit
    Terminal,
    /// Añade el CLI, PHP, Python, MariaDB, Node, Git y Composer al PATH de Windows
    Path {
        /// Quita las carpetas de este DevKit del PATH (usuario y sistema)
        #[arg(long)]
        off: bool,
        /// PATH del sistema para todos los usuarios (ejecuta como administrador)
        #[arg(long)]
        all_users: bool,
    },
    /// Credenciales locales de MariaDB
    Db {
        #[command(subcommand)]
        cmd: DbCmd,
    },
    /// Leer logs del kit / proyectos (php_error, nginx, Laravel…)
    Logs {
        #[command(subcommand)]
        cmd: LogsCmd,
    },
    /// Cron de scripts por sitio (Programador de tareas de Windows)
    Cron {
        #[command(subcommand)]
        cmd: CronCmd,
    },
    /// Actualizaciones de PHP / Python / Node (parches y majors)
    Update {
        #[command(subcommand)]
        cmd: UpdateCmd,
    },
    /// Componentes instalables: lista, instala, quita o actualiza (rust, ruby, laravel-cli, redis…)
    Component {
        #[command(subcommand)]
        cmd: ComponentCmd,
    },
    #[command(hide = true)]
    DnsServe,
}

#[derive(Subcommand)]
enum PhpCmd {
    List,
    Use { version: String },
}

#[derive(Subcommand)]
enum PythonCmd {
    List,
    Use { version: String },
}

#[derive(Subcommand)]
enum DbCmd {
    /// Muestra usuario y si hay contraseña (sin revelarla)
    Status,
    /// Alinea a root sin contraseña (default local) y aplica si MariaDB está arriba
    Sync,
}

#[derive(Subcommand)]
enum LogsCmd {
    /// Lista logs del kit y, por defecto, hints de frameworks en www/
    List {
        #[arg(long)]
        kit_only: bool,
    },
    /// Últimas líneas (`php`, `nginx-error`, o ruta bajo www/)
    Tail {
        id: String,
        #[arg(long, default_value_t = 80)]
        lines: usize,
    },
    /// Busca texto en un log
    Search {
        id: String,
        query: String,
        #[arg(long, default_value_t = 50)]
        max: usize,
    },
}

#[derive(Subcommand)]
enum CronCmd {
    /// Lista jobs de `.devkit-cron.toml`
    List {
        site: Option<String>,
    },
    /// Registra/actualiza tareas en el Programador de Windows
    Sync {
        site: Option<String>,
    },
    /// Elimina las tareas programadas
    Disable {
        site: Option<String>,
    },
    /// Ejecuta un job (lo usa también el Programador de tareas)
    Run {
        site: String,
        job: String,
    },
}

#[derive(Subcommand)]
enum ComponentCmd {
    /// Lista componentes y si están instalados
    List,
    /// Instala un componente (nginx, php, mariadb, node, python, git, composer, redis, mailpit, mkcert, rust, ruby, laravel-cli)
    Install { id: String },
    /// Quita un componente (MariaDB conserva data/mysql)
    Remove { id: String },
    /// Actualiza un componente "latest" (rust, ruby, laravel-cli, redis, mailpit, mkcert, git, composer)
    Update { id: String },
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Consulta PHP/Python/Node y guarda caché
    Check {
        /// Solo escribe caché (para la tarea programada)
        #[arg(long)]
        cache: bool,
    },
    /// Instala un candidato sin activarlo
    Install {
        id: String,
    },
    /// Activa un candidato ya instalado (use php/python o swap Node)
    Activate {
        id: String,
    },
    /// Programa o quita la comprobación semanal
    Schedule {
        #[arg(long)]
        off: bool,
        /// Hora HH:MM (lunes)
        #[arg(long, default_value = "10:00")]
        at: String,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> devkit_core::Result<()> {
    let cli = Cli::parse();
    let mut kit = DevKit::load()?;
    match cli.cmd {
        Commands::Setup { full, php, python } => {
            for line in kit.setup(full, php.as_deref(), python.as_deref())? {
                println!("{line}");
            }
        }
        Commands::Start {
            service,
            foreground,
        } => {
            let detach = !foreground;
            if let Some(id) = service {
                let snap = kit.start_service(&id, detach)?;
                println!(
                    "{} {} :{} ({})",
                    snap.display_name,
                    snap.status.as_str(),
                    snap.port,
                    snap.detail
                );
            } else {
                let st = kit.start_all(detach)?;
                print_status(&st);
                println!("abre {}", kit.default_url());
                if foreground {
                    println!("Ctrl+C para detener…");
                    wait_ctrl_c();
                    let _ = kit.stop_all();
                }
            }
        }
        Commands::Stop { service } => {
            if let Some(id) = service {
                let snap = kit.stop_service(&id)?;
                println!("{} {}", snap.display_name, snap.status.as_str());
            } else {
                print_status(&kit.stop_all()?);
            }
        }
        Commands::Status => print_status(&kit.status()?),
        Commands::Ports => {
            let checks = kit.check_ports()?;
            for c in &checks {
                let mark = if c.is_conflict() {
                    "CONFLICTO"
                } else if matches!(c.owner, devkit_core::PortOwner::Ours { .. }) {
                    "DEVKIT"
                } else {
                    "libre"
                };
                println!("  [{mark:9}] {}", c.summary());
                if c.is_conflict() {
                    println!("            → {}", c.hint);
                }
            }
            if checks.iter().any(|c| c.is_conflict()) {
                eprintln!("tip: apaga Laragon/XAMPP o cambia puertos en etc/devkit/config.toml");
            }
        }
        Commands::Reload => {
            let sites = kit.reload_sites()?;
            println!("{} sitios", sites.len());
            for s in sites {
                println!("  {} -> {}", s.hostname, s.url);
            }
        }
        Commands::Php { cmd } => match cmd {
            PhpCmd::List => {
                println!("activo: {}", kit.config.php_version);
                for v in kit.php_versions()? {
                    println!("{v}");
                }
            }
            PhpCmd::Use { version } => {
                kit.use_php(&version)?;
                println!("PHP {version} activo");
            }
        },
        Commands::Python { cmd } => match cmd {
            PythonCmd::List => {
                println!("activo: {}", kit.config.python_version);
                for v in kit.python_versions()? {
                    println!("{v}");
                }
            }
            PythonCmd::Use { version } => {
                kit.use_python(&version)?;
                println!("Python {version} activo");
            }
        },
        Commands::Create { kind, name } => {
            let p = kit.create_site_with_log(&kind, &name, &mut |line| print!("{line}"))?;
            if kind != "laravel"
                && kind != "python"
                && kind != "flask"
                && kind != "fastapi"
                && kind != "django"
                && kind != "node"
                && kind != "express"
            {
                println!("{}", p.display());
            }
        }
        Commands::Ssl => println!("{}", kit.enable_ssl()?),
        Commands::Pack { out } => println!("{}", kit.pack(out)?.display()),
        Commands::Terminal => kit.open_terminal()?,
        Commands::Path { off, all_users } => {
            if off {
                kit.path_remove()?;
                println!(
                    "PATH: entradas de DevKit quitadas. Abre una terminal nueva para ver el cambio."
                );
            } else {
                let dirs = kit.path_apply(all_users)?;
                let scope = if all_users {
                    "todos los usuarios (sistema)"
                } else {
                    "tu usuario"
                };
                println!("PATH actualizado ({scope}). Abre una terminal nueva.");
                for d in dirs {
                    println!("  {d}");
                }
            }
        }
        Commands::Db { cmd } => match cmd {
            DbCmd::Status => {
                let c = kit.db_credentials()?;
                let pwd = if c.password.is_empty() {
                    "vacía"
                } else {
                    "definida"
                };
                println!("MariaDB local: usuario={} contraseña={}", c.user, pwd);
            }
            DbCmd::Sync => println!("{}", kit.align_mysql_local_default()?),
        },
        Commands::Logs { cmd } => match cmd {
            LogsCmd::List { kit_only } => {
                for e in kit.list_logs(!kit_only)? {
                    let mark = if e.exists { "ok" } else { "-" };
                    println!(
                        "[{mark}] {:<40} {:>8} B  {}",
                        e.id,
                        e.size_bytes,
                        e.path.display()
                    );
                }
            }
            LogsCmd::Tail { id, lines } => {
                let text = kit.tail_log(&id, Some(lines))?;
                if text.is_empty() {
                    println!("(vacío o inexistente: {id})");
                } else {
                    println!("{text}");
                }
            }
            LogsCmd::Search { id, query, max } => {
                let hits = kit.search_log(&id, &query, Some(max))?;
                if hits.is_empty() {
                    println!("sin coincidencias");
                } else {
                    for h in hits {
                        println!("{h}");
                    }
                }
            }
        },
        Commands::Cron { cmd } => match cmd {
            CronCmd::List { site } => {
                let jobs = kit.cron_list(site.as_deref())?;
                if jobs.is_empty() {
                    println!("(sin jobs; crea www/<sitio>/.devkit-cron.toml y ejecuta sync)");
                }
                for j in jobs {
                    let reg = if j.registered { "ok" } else { "-" };
                    println!(
                        "[{reg}] {}/{}  {} {}  {}  {}",
                        j.site,
                        j.id,
                        j.every,
                        j.at,
                        j.argv.join(" "),
                        j.task_name
                    );
                }
            }
            CronCmd::Sync { site } => {
                for line in kit.cron_sync(site.as_deref())? {
                    println!("{line}");
                }
            }
            CronCmd::Disable { site } => {
                let lines = kit.cron_disable(site.as_deref())?;
                if lines.is_empty() {
                    println!("(nada que desactivar)");
                }
                for line in lines {
                    println!("{line}");
                }
            }
            CronCmd::Run { site, job } => {
                kit.cron_run(&site, &job, &mut |line| print!("{line}"))?;
            }
        },
        Commands::Update { cmd } => match cmd {
            UpdateCmd::Check { cache } => {
                let list = kit.update_check()?;
                if !cache {
                    if list.is_empty() {
                        println!("todo al día");
                    }
                    for c in &list {
                        println!(
                            "  {}  [{}/{}]  {} → {}  ({})",
                            c.id,
                            c.component.as_str(),
                            c.kind.as_str(),
                            c.installed,
                            c.available,
                            c.detail
                        );
                    }
                    println!(
                        "siguiente: devkit update install <id>  luego  devkit update activate <id>"
                    );
                } else {
                    println!("caché: {} candidato(s)", list.len());
                }
            }
            UpdateCmd::Install { id } => {
                let cand =
                    kit.update_install(&id, &mut |line| print!("{line}"))?;
                println!(
                    "instalado {} ({}). ¿Activar? → devkit update activate {}",
                    cand.id, cand.available, cand.id
                );
            }
            UpdateCmd::Activate { id } => {
                println!("{}", kit.update_activate(&id)?);
            }
            UpdateCmd::Schedule { off, at } => {
                println!("{}", kit.update_schedule(!off, &at)?);
                println!(
                    "programada={}",
                    if kit.update_schedule_status() {
                        "sí"
                    } else {
                        "no"
                    }
                );
            }
        },
        Commands::Component { cmd } => match cmd {
            ComponentCmd::List => {
                for c in kit.components()? {
                    let kind = match c.kind {
                        devkit_core::ComponentKind::Core => "core",
                        devkit_core::ComponentKind::Optional => "opcional",
                        devkit_core::ComponentKind::Tool => "herramienta",
                    };
                    let state = if c.installed { "instalado" } else { "—" };
                    let upd = if c.updatable { " (actualizable)" } else { "" };
                    println!("{:<12} {:<12} {:<10}{}", c.id, kind, state, upd);
                }
            }
            ComponentCmd::Install { id } => {
                for line in kit.component_install(&id)? {
                    println!("{line}");
                }
            }
            ComponentCmd::Remove { id } => {
                for line in kit.component_remove(&id)? {
                    println!("{line}");
                }
            }
            ComponentCmd::Update { id } => {
                for line in kit.component_update(&id)? {
                    println!("{line}");
                }
            }
        },
        Commands::DnsServe => {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handle = devkit_core::dns::spawn(stop.clone())?;
            println!("DNS *.test -> 127.0.0.1");
            wait_ctrl_c();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = handle.join();
        }
    }
    Ok(())
}

fn print_status(st: &devkit_core::StackStatus) {
    println!("root {}", st.root.display());
    println!("php  {}", st.php_version);
    if !st.python_version.is_empty() {
        println!("python {}", st.python_version);
    }
    if st.node_ready {
        println!("node  ready");
    }
    println!("dns  {}", st.dns);
    for s in &st.services {
        println!(
            "  [{:7}] {:<16} {:>5}  {}",
            s.status.as_str(),
            s.display_name,
            s.port,
            s.detail
        );
    }
    for site in &st.sites {
        println!("  site {} {}", site.hostname, site.url);
    }
    for c in &st.port_checks {
        if c.is_conflict() {
            eprintln!("puerto: {}", c.summary());
        }
    }
    for w in &st.warnings {
        eprintln!("aviso: {w}");
    }
}

fn wait_ctrl_c() {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = ctrlc::set_handler(move || {
        let _ = tx.send(());
    });
    let _ = rx.recv();
}
