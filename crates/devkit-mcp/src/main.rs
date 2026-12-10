//! Servidor MCP de solo lectura para logs de DevKit.
//! No se inicia con `devkit start`; solo cuando Cursor/Claude lo lanzan.

use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    schemars, tool, tool_handler, tool_router,
    transport::stdio,
    ErrorData as McpError, ServerHandler, ServiceExt,
};
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone)]
struct DevKitLogs {
    paths: devkit_core::Paths,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TailArgs {
    /// Id del log: `php`, `nginx-error`, `nginx-access`, o ruta bajo www/ (ej. `app/storage/logs/laravel.log`).
    id: String,
    /// Líneas a devolver (1–500, default 80).
    #[serde(default)]
    lines: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SearchArgs {
    id: String,
    query: String,
    #[serde(default)]
    max_matches: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ListArgs {
    /// Si true, incluye logs típicos de frameworks bajo www/.
    #[serde(default)]
    include_projects: Option<bool>,
}

#[tool_router]
impl DevKitLogs {
    fn new(paths: devkit_core::Paths) -> Self {
        Self {
            paths,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Lista logs del kit en logs/ (php, nginx, mariadb, redis, mailpit) y opcionalmente frameworks bajo www/"
    )]
    async fn devkit_logs_list(
        &self,
        Parameters(args): Parameters<ListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let include = args.include_projects.unwrap_or(true);
        match devkit_core::logs::list_logs(&self.paths, include) {
            Ok(entries) => {
                let mut md = String::from("## Logs DevKit\n\n");
                for e in &entries {
                    let mark = if e.exists { "ok" } else { "ausente" };
                    md.push_str(&format!(
                        "- `{}` ({:?}) — {mark} — {} bytes — {}\n",
                        e.id,
                        e.kind,
                        e.size_bytes,
                        e.path.display()
                    ));
                }
                Ok(CallToolResult::success(vec![Content::text(md)]))
            }
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(description = "Devuelve las últimas líneas de un log (php, nginx-error, o ruta bajo www/)")]
    async fn devkit_logs_tail(
        &self,
        Parameters(args): Parameters<TailArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = match devkit_core::logs::resolve_log_path(&self.paths, &args.id) {
            Ok(p) => p,
            Err(e) => return Err(McpError::invalid_params(e.to_string(), None)),
        };
        match devkit_core::logs::tail_lines(&path, devkit_core::logs::clamp_lines(args.lines)) {
            Ok(text) if text.is_empty() => Ok(CallToolResult::success(vec![Content::text(
                format!("(vacío o inexistente: {})", args.id),
            )])),
            Ok(text) => Ok(CallToolResult::success(vec![Content::text(text)])),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(description = "Busca texto en un log (case-insensitive); útil para Fatal, Exception, etc.")]
    async fn devkit_logs_search(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        let path = match devkit_core::logs::resolve_log_path(&self.paths, &args.id) {
            Ok(p) => p,
            Err(e) => return Err(McpError::invalid_params(e.to_string(), None)),
        };
        match devkit_core::logs::search_lines(&path, &args.query, args.max_matches.unwrap_or(50)) {
            Ok(hits) => {
                if hits.is_empty() {
                    Ok(CallToolResult::success(vec![Content::text(format!(
                        "Sin coincidencias para {:?} en {}",
                        args.query, args.id
                    ))]))
                } else {
                    Ok(CallToolResult::success(vec![Content::text(hits.join("\n"))]))
                }
            }
            Err(e) => Err(McpError::invalid_params(e.to_string(), None)),
        }
    }
}

#[tool_handler]
impl ServerHandler for DevKitLogs {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "MCP de DevKit (solo lectura). Usa devkit_logs_list / tail / search para ver errores PHP (logs/php_error.log), Nginx y logs de frameworks bajo www/. No forma parte del stack start/stop."
                    .into(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}

/// PID del proceso que nos lanzó (Cursor). Si muere y nosotros seguimos, somos huérfanos.
fn parent_pid() -> Option<u32> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let me = std::process::id();
            let mut ok = Process32FirstW(snap, &mut entry).is_ok();
            while ok {
                if entry.th32ProcessID == me {
                    let _ = CloseHandle(snap);
                    return Some(entry.th32ParentProcessID);
                }
                ok = Process32NextW(snap, &mut entry).is_ok();
            }
            let _ = CloseHandle(snap);
            None
        }
    }
    #[cfg(not(windows))]
    {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        // pid (comm) state ppid ...
        let after_comm = stat.rsplit_once(')')?.1;
        after_comm.split_whitespace().nth(1)?.parse().ok()
    }
}

/// ¿El cliente cerró el pipe stdio? No lee bytes (el protocolo MCP sigue dueño de stdin).
fn stdin_client_gone() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
        use windows::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
        use windows::Win32::System::Pipes::PeekNamedPipe;
        unsafe {
            let Ok(handle) = GetStdHandle(STD_INPUT_HANDLE) else {
                return false;
            };
            if GetFileType(handle) != FILE_TYPE_PIPE {
                return false;
            }
            PeekNamedPipe(handle, None, 0, None, None, None).is_err()
        }
    }
    #[cfg(not(windows))]
    {
        // En Unix suele bastar el watchdog del padre; no leemos stdin (es del protocolo MCP).
        false
    }
}

fn spawn_orphan_watchdog() {
    let Some(ppid) = parent_pid() else {
        return;
    };
    std::thread::Builder::new()
        .name("mcp-orphan-watch".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            if !devkit_core::ports::process_alive_fast(ppid) || stdin_client_gone() {
                // shortcut: exit brusco si el cliente murió; upgrade si rmcp expone cancel limpio
                std::process::exit(0);
            }
        })
        .ok();
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    spawn_orphan_watchdog();
    let kit = devkit_core::DevKit::load().map_err(|e| format!("DevKit::load: {e}"))?;
    let service = DevKitLogs::new(kit.paths.clone()).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_pid_is_nonzero() {
        let ppid = parent_pid().expect("debe haber padre");
        assert_ne!(ppid, 0);
        assert_ne!(ppid, std::process::id());
    }
}
