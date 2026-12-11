import { useCallback, useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";
import { hasMessage, LANG_OPTIONS, type MessageKey } from "./i18n/index.ts";
import { useI18n } from "./i18n/I18n.tsx";

type Status = "stopped" | "starting" | "running" | "crashed";

type Service = {
  id: string;
  display_name: string;
  status: Status;
  bind: string;
  port: number;
  pid: number | null;
  detail: string;
};

type Site = {
  name: string;
  hostname: string;
  root: string;
  php_version: string;
  ssl: boolean;
  url: string;
  kind?: "php" | "python" | "node";
  python_version?: string | null;
  python_runtime?: string | null;
  python_port?: number | null;
  node_runtime?: string | null;
  node_port?: number | null;
};

type PortOwner =
  | { kind: "free" }
  | { kind: "ours"; pid: number; name: string }
  | { kind: "foreign"; processes: { pid: number; name: string }[] }
  | { kind: "unknown" };

type PortCheck = {
  service: string;
  display_name: string;
  bind: string;
  port: number;
  owner: PortOwner;
  hint: string;
  suggested_ports: number[];
};

type PortsSettings = {
  http_port: number;
  https_port: number;
  php_port: number;
  mysql_port: number;
  redis_port: number;
  mailpit_smtp: number;
  mailpit_ui: number;
};

type DbCredentials = {
  user: string;
  password: string;
};

type MysqlSettings = {
  mysql_port: number;
  mysql_buffer_pool_size: string;
  mysql_max_packet: string;
  mysql_charset: string;
  mysql_collation: string;
};

type PhpExtensionInfo = {
  name: string;
  dll: string;
  enabled: boolean;
};

type AutoStartMode = "off" | "all" | "selected";
type PathEnvScope = "off" | "user" | "machine";

type AppSettings = {
  tld: string;
  follow_www_junctions: boolean;
  fastcgi_timeout_secs: number;
  launch_at_login: boolean;
  start_hidden: boolean;
  auto_start_mode: AutoStartMode;
  auto_start_services: string[];
  path_scope: PathEnvScope;
};

const AUTO_START_SERVICE_IDS = [
  "mariadb",
  "php",
  "nginx",
  "python",
  "node",
  "redis",
  "mailpit",
] as const;

type Stack = {
  root: string;
  php_version: string;
  python_version?: string;
  node_ready?: boolean;
  services: Service[];
  sites: Site[];
  dns: string;
  warnings: string[];
  port_checks?: PortCheck[];
};

type UpdateCandidate = {
  id: string;
  component: string;
  kind: string;
  installed: string;
  available: string;
  detail: string;
};

type CronEvery = "daily" | "hourly" | "weekly";
type CronJobInfo = {
  site: string;
  id: string;
  every: string;
  at: string;
  argv: string[];
  task_name: string;
  registered: boolean;
};
type CronDraft = {
  site: string;
  id: string;
  every: CronEvery;
  at: string;
  argv: string;
};

type ComponentInfo = {
  id: string;
  kind: "core" | "optional" | "tool";
  installed: boolean;
  updatable: boolean;
};

const COMP_NAME_KEYS: Record<string, MessageKey> = {
  nginx: "compNginx",
  php: "compPhp",
  mariadb: "compMariadb",
  node: "compNode",
  python: "compPython",
  git: "compGit",
  composer: "compComposer",
  redis: "compRedis",
  mailpit: "compMailpit",
  mkcert: "compMkcert",
  rust: "compRust",
  ruby: "compRuby",
  "laravel-cli": "compLaravelCli",
};

const PORT_FIELDS: { key: keyof PortsSettings; label: MessageKey }[] = [
  { key: "http_port", label: "portHttp" },
  { key: "https_port", label: "portHttps" },
  { key: "php_port", label: "portPhp" },
  { key: "mysql_port", label: "portMysql" },
  { key: "redis_port", label: "portRedis" },
  { key: "mailpit_ui", label: "portMailpitUi" },
  { key: "mailpit_smtp", label: "portMailpitSmtp" },
];

type McpExeInfo = {
  path: string;
  exists: boolean;
  can_build: boolean;
};

function mcpExe(root: string): string {
  const base = root.replace(/[\\/]+$/, "");
  return `${base}\\target\\release\\devkit-mcp.exe`;
}

function mcpCursorJson(exePath: string): string {
  const command = exePath.replace(/\\/g, "\\\\");
  return `{
  "mcpServers": {
    "devkit": {
      "command": "${command}"
    }
  }
}`;
}

function portBadge(
  owner: PortOwner,
  t: (key: MessageKey) => string,
): { label: string; cls: string } {
  switch (owner.kind) {
    case "free":
      return { label: t("badgeFree"), cls: "port-free" };
    case "ours":
      return { label: t("badgeOurs"), cls: "port-ours" };
    case "foreign":
      return { label: t("badgeBusy"), cls: "port-busy" };
    case "unknown":
      return { label: "?", cls: "port-busy" };
  }
}

export default function App() {
  const { lang, setLang, t } = useI18n();
  const [stack, setStack] = useState<Stack | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [log, setLog] = useState<string>("");
  const [kind, setKind] = useState("blank");
  const [name, setName] = useState("");
  const [php, setPhp] = useState<string[]>([]);
  const [python, setPython] = useState<string[]>([]);
  const [portsOpen, setPortsOpen] = useState(false);
  const [portsDraft, setPortsDraft] = useState<PortsSettings | null>(null);
  const [portsError, setPortsError] = useState("");
  const [dbOpen, setDbOpen] = useState(false);
  const [dbDraft, setDbDraft] = useState<DbCredentials | null>(null);
  const [dbError, setDbError] = useState("");
  const [mysqlOpen, setMysqlOpen] = useState(false);
  const [mysqlDraft, setMysqlDraft] = useState<MysqlSettings | null>(null);
  const [mysqlError, setMysqlError] = useState("");
  const [cronOpen, setCronOpen] = useState(false);
  const [cronJobs, setCronJobs] = useState<CronJobInfo[]>([]);
  const [cronDraft, setCronDraft] = useState<CronDraft | null>(null);
  const [cronError, setCronError] = useState("");
  const [showDbPassword, setShowDbPassword] = useState(false);
  const [extOpen, setExtOpen] = useState(false);
  const [extList, setExtList] = useState<PhpExtensionInfo[]>([]);
  const [extError, setExtError] = useState("");
  const [extFilter, setExtFilter] = useState("");
  const [moreOpen, setMoreOpen] = useState(false);
  const [mcpOpen, setMcpOpen] = useState(false);
  const [mcpInfo, setMcpInfo] = useState<McpExeInfo | null>(null);
  const [appOpen, setAppOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<
    "sites" | "runtimes" | "general" | `kit${number}`
  >("sites");
  const [appDraft, setAppDraft] = useState<AppSettings | null>(null);
  const [appError, setAppError] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  const [appVersion, setAppVersion] = useState("0.3.1");
  const [updates, setUpdates] = useState<UpdateCandidate[]>([]);
  const [updatesOpen, setUpdatesOpen] = useState(false);
  const [updateJobOpen, setUpdateJobOpen] = useState(false);
  const [compOpen, setCompOpen] = useState(false);
  const [compList, setCompList] = useState<ComponentInfo[]>([]);
  const [updatePendingActivate, setUpdatePendingActivate] = useState<string | null>(
    null,
  );
  const moreRef = useRef<HTMLDivElement>(null);

  const refresh = useCallback(async () => {
    try {
      const st = await invoke<Stack>("get_status");
      setStack(st);
    } catch {
      // Durante un trabajo pesado puede devolver caché vacía al inicio; reintenta en el poll.
    }
  }, []);

  useEffect(() => {
    if (!moreOpen) return;
    function onPointerDown(e: PointerEvent) {
      if (moreRef.current && !moreRef.current.contains(e.target as Node)) {
        setMoreOpen(false);
      }
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") setMoreOpen(false);
    }
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [moreOpen]);

  useEffect(() => {
    refresh();
    // Poll ligero cada 5s; status usa caché si el kit está ocupado.
    const id = setInterval(refresh, 5000);
    invoke<string[]>("php_versions").then(setPhp).catch(() => {});
    invoke<string[]>("python_versions").then(setPython).catch(() => {});
    getVersion().then(setAppVersion).catch(() => {});
    invoke<{ candidates: UpdateCandidate[] }>("update_cache")
      .then((c) => setUpdates(c.candidates ?? []))
      .catch(() => {});
    return () => clearInterval(id);
  }, [refresh]);

  /** Acciones pesadas: una a la vez (bloquean Start/Stop/config, no Terminal/URLs). */
  async function runHeavy(label: string, fn: () => Promise<unknown>) {
    if (busy) {
      setLog(t("busyInProgress", { op: operationName(busy) }));
      return;
    }
    setBusy(label);
    setLog("");
    const unlisten = await listen<string>("job-log", (ev) => {
      setLog((prev) => prev + ev.payload);
    });
    try {
      const out = await fn();
      if (Array.isArray(out)) setLog(out.join("\n"));
      else if (typeof out === "string") setLog(out);
      else if (out && typeof out === "object" && "services" in (out as object)) {
        setStack(out as Stack);
      }
      await refresh();
    } catch (e) {
      const msg = String(e);
      setLog((prev) => (prev ? `${prev}\n${msg}` : msg));
    } finally {
      unlisten();
      setBusy(null);
    }
  }

  /** Paralelo acotado: no pone busy global (Terminal, Adminer, abrir sitio). */
  async function runLight(fn: () => Promise<unknown>) {
    try {
      const out = await fn();
      if (typeof out === "string" && out) setLog(out);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function openPortsModal() {
    setPortsError("");
    try {
      const cfg = await invoke<PortsSettings>("get_ports_config");
      setPortsDraft(cfg);
      setPortsOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function savePorts() {
    if (!portsDraft) return;
    setPortsError("");
    setBusy("ports-save");
    setLog("");
    try {
      const st = await invoke<Stack>("update_ports", { ports: portsDraft });
      setStack(st);
      setPortsOpen(false);
      setLog(t("portsSaved"));
      await refresh();
    } catch (e) {
      setPortsError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function openDbModal() {
    setDbError("");
    setShowDbPassword(false);
    try {
      const cfg = await invoke<DbCredentials>("get_db_credentials");
      setDbDraft(cfg);
      setDbOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function saveDb() {
    if (!dbDraft) return;
    setDbError("");
    setBusy("db-save");
    setLog("");
    try {
      const msg = await invoke<string>("update_db_credentials", { creds: dbDraft });
      setDbOpen(false);
      setLog(msg);
      await refresh();
    } catch (e) {
      setDbError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function openMysqlModal() {
    setMysqlError("");
    try {
      const cfg = await invoke<MysqlSettings>("get_mysql_settings");
      setMysqlDraft(cfg);
      setMysqlOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function saveMysql() {
    if (!mysqlDraft) return;
    setMysqlError("");
    setBusy("mysql-save");
    setLog("");
    try {
      const msg = await invoke<string>("update_mysql_settings", {
        settings: mysqlDraft,
      });
      setMysqlOpen(false);
      setLog(msg);
      await refresh();
    } catch (e) {
      setMysqlError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function refreshCronJobs() {
    setCronJobs(await invoke<CronJobInfo[]>("cron_list"));
  }

  async function openCronModal() {
    setCronError("");
    setCronDraft({
      site: stack?.sites[0]?.name ?? "",
      id: "",
      every: "daily",
      at: "03:00",
      argv: "",
    });
    try {
      await refreshCronJobs();
      setCronOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function saveCronJob() {
    if (!cronDraft) return;
    setCronError("");
    const argv = cronDraft.argv.trim().split(/\s+/).filter(Boolean);
    if (!cronDraft.site || !cronDraft.id.trim() || argv.length === 0) {
      setCronError(t("cronRequired"));
      return;
    }
    setBusy("cron-save");
    try {
      await invoke("cron_save_job", {
        site: cronDraft.site,
        job: {
          id: cronDraft.id.trim(),
          every: cronDraft.every,
          at: cronDraft.at,
          argv,
        },
      });
      setCronDraft((d) => (d ? { ...d, id: "", argv: "" } : d));
      await refreshCronJobs();
    } catch (e) {
      setCronError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function removeCronJob(site: string, id: string) {
    setCronError("");
    setBusy("cron-remove");
    try {
      await invoke("cron_remove_job", { site, jobId: id });
      await refreshCronJobs();
    } catch (e) {
      setCronError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function syncCronModal() {
    setCronError("");
    setBusy("cron-sync");
    try {
      await invoke<string[]>("cron_sync", { site: null });
      await refreshCronJobs();
    } catch (e) {
      setCronError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function openAppModal() {
    setAppError("");
    setSettingsTab("sites");
    try {
      const cfg = await invoke<AppSettings>("get_app_settings");
      setAppDraft(cfg);
      setAppOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function saveApp() {
    if (!appDraft) return;
    setAppError("");
    setBusy("app-settings");
    setLog("");
    try {
      const msg = await invoke<string>("update_app_settings", { settings: appDraft });
      setAppOpen(false);
      setLog(msg);
      await refresh();
    } catch (e) {
      setAppError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function openComponentsModal() {
    try {
      setCompList(await invoke<ComponentInfo[]>("components_list"));
      setCompOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  function compAction(id: string, action: "install" | "remove" | "update") {
    const cmd = {
      install: "component_install",
      remove: "component_remove",
      update: "component_update",
    }[action];
    runHeavy(`component-${action}`, async () => {
      const lines = await invoke<string[]>(cmd, { id });
      setCompList(await invoke<ComponentInfo[]>("components_list"));
      return lines;
    });
  }

  function compRemove(id: string) {
    const name = COMP_NAME_KEYS[id] ? t(COMP_NAME_KEYS[id]) : id;
    if (window.confirm(t("compRemoveConfirm", { name }))) {
      compAction(id, "remove");
    }
  }

  async function openExtModal() {
    setExtError("");
    setExtFilter("");
    try {
      const list = await invoke<PhpExtensionInfo[]>("list_php_extensions");
      setExtList(list);
      setExtOpen(true);
    } catch (e) {
      setLog(String(e));
    }
  }

  async function saveExt() {
    setExtError("");
    setBusy("php-ext");
    setLog("");
    try {
      const extensions = extList.filter((e) => e.enabled).map((e) => e.name);
      const msg = await invoke<string>("set_php_extensions", { extensions });
      setExtOpen(false);
      setLog(msg);
      await refresh();
    } catch (e) {
      setExtError(String(e));
    } finally {
      setBusy(null);
    }
  }

  function operationName(id: string): string {
    const key = `busy.${id}`;
    return hasMessage(key) ? t(key) : id;
  }

  /** Acciones del tab Kit: cierran Configuración y ejecutan/abren lo pedido. */
  const kitSections: {
    title: MessageKey;
    rows: { label: MessageKey; desc: MessageKey; open: boolean; run: () => void }[];
  }[] = [
    {
      title: "sectionComponents",
      rows: [
        {
          label: "components",
          desc: "tipComponents",
          open: true,
          run: () => void openComponentsModal(),
        },
      ],
    },
    {
      title: "groupDb",
      rows: [
        {
          label: "credentials",
          desc: "tipCredentials",
          open: true,
          run: openDbModal,
        },
        {
          label: "mysqlConfig",
          desc: "tipMysqlConfig",
          open: true,
          run: openMysqlModal,
        },
      ],
    },
    {
      title: "sectionStack",
      rows: [
        {
          label: "editPorts",
          desc: "tipEditPorts",
          open: true,
          run: openPortsModal,
        },
        {
          label: "checkPorts",
          desc: "tipCheckPorts",
          open: false,
          run: () => runHeavy("ports", () => invoke("check_ports")),
        },
        {
          label: "updateHosts",
          desc: "tipUpdateHosts",
          open: false,
          run: () => runHeavy("hosts", () => invoke("ensure_hosts")),
        },
        {
          label: "ssl",
          desc: "tipSsl",
          open: false,
          run: () => runHeavy("ssl", () => invoke("enable_ssl")),
        },
        {
          label: "zip",
          desc: "tipZip",
          open: false,
          run: () => runHeavy("pack", () => invoke("pack_portable")),
        },
        {
          label: "setupFull",
          desc: "tipSetupFull",
          open: false,
          run: () => runHeavy("setup", () => invoke("setup_stack", { full: true })),
        },
      ],
    },
    {
      title: "sectionMaintenance",
      rows: [
        {
          label: "cronJobs",
          desc: "tipCronJobs",
          open: true,
          run: openCronModal,
        },
        {
          label: "syncCron",
          desc: "tipSyncCron",
          open: false,
          run: () => runHeavy("cron-sync", () => invoke("cron_sync", { site: null })),
        },
        {
          label: "scheduleUpdates",
          desc: "tipScheduleUpdates",
          open: false,
          run: () =>
            runHeavy("update-schedule", () =>
              invoke("update_schedule", { enable: true, at: "10:00" }),
            ),
        },
        {
          label: "checkUpdates",
          desc: "tipCheckUpdates",
          open: true,
          run: () => {
            setUpdateJobOpen(true);
            runHeavy("update-check", async () => {
              const list = await invoke<UpdateCandidate[]>("update_check");
              setUpdates(list);
              setUpdatesOpen(true);
              return list;
            });
          },
        },
      ],
    },
  ];

  const running = stack?.services.some((s) => s.status === "running") ?? false;
  const httpPort = stack?.services.find((s) => s.id === "nginx")?.port ?? 8080;

  return (
    <div className="deck">
      <header className="mast">
        <div>
          <p className="kicker">{t("kicker")}</p>
          <h1>DevKit</h1>
        </div>
        <div className="mast-actions">
          <button
            className="go"
            disabled={!!busy}
            onClick={() => runHeavy("start", () => invoke("start_all"))}
          >
            {t("startAll")}
          </button>
          <button
            className="stop"
            disabled={!!busy}
            onClick={() => runHeavy("stop", () => invoke("stop_all"))}
          >
            {t("stopAll")}
          </button>
          <span className={`lamp ${running ? "on" : "off"}`}>
            {running ? t("lampOn") : t("lampOff")}
          </span>
        </div>
      </header>

      <section className="strip" aria-label="status">
        <div>
          <span>{t("stripHttp")}</span>
          <strong>:{httpPort}</strong>
        </div>
        <div>
          <span>{t("stripPhp")}</span>
          <strong>{stack?.php_version ?? "—"}</strong>
        </div>
        <div>
          <span>{t("stripPython")}</span>
          <strong>{stack?.python_version ?? "—"}</strong>
        </div>
        <div>
          <span>{t("stripNode")}</span>
          <strong>
            {stack?.node_ready ? t("nodeReady") : t("nodeMissing")}
          </strong>
        </div>
        <div>
          <span>{t("stripDns")}</span>
          <strong>{stack?.dns ?? "—"}</strong>
        </div>
        <div className="path" title={stack?.root}>
          <span>{t("stripRoot")}</span>
          <strong>{stack?.root ?? "C:\\DevKit"}</strong>
        </div>
      </section>

      <main className="grid">
        <section className="panel">
          <h2>{t("services")}</h2>
          <p className="panel-lead">{t("servicesHint")}</p>
          <ul className="services">
            {stack?.services.map((s) => (
              <li key={s.id} title={`${s.bind}:${s.port} · ${s.detail}`}>
                <i className={s.status} aria-hidden />
                <div>
                  <b>{s.display_name}</b>
                  <small>
                    <span className="svc-endpoint">
                      {s.bind}:{s.port}
                    </span>
                    <span className="svc-detail">{s.detail}</span>
                  </small>
                </div>
                <div className="svc-actions">
                  {s.status === "running" && (
                    <button
                      type="button"
                      title={t("restartTitle")}
                      disabled={!!busy}
                      onClick={() =>
                        runHeavy(s.id, () => invoke("restart_service", { id: s.id }))
                      }
                    >
                      {t("restart")}
                    </button>
                  )}
                  {s.status === "running" ? (
                    <button
                      disabled={!!busy}
                      onClick={() =>
                        runHeavy(s.id, () => invoke("stop_service", { id: s.id }))
                      }
                    >
                      {t("stop")}
                    </button>
                  ) : (
                    <button
                      disabled={!!busy}
                      onClick={() =>
                        runHeavy(s.id, () => invoke("start_service", { id: s.id }))
                      }
                    >
                      {t("start")}
                    </button>
                  )}
                </div>
              </li>
            ))}
            {!stack?.services.length && (
              <li className="empty">{t("servicesEmpty")}</li>
            )}
          </ul>
        </section>

        <section className="panel">
          <div className="panel-head">
            <div>
              <h2>{t("sites")}</h2>
              <p className="panel-lead">{t("sitesHint")}</p>
            </div>
            <button
              type="button"
              disabled={!!busy}
              title={t("regenVhostsTitle")}
              onClick={() => runHeavy("vhosts", () => invoke("regenerate_vhosts"))}
            >
              {t("regenVhosts")}
            </button>
          </div>
          <ul className="sites">
            {stack?.sites.map((s) => (
              <li key={s.name}>
                <div className="site-row">
                  <button
                    className="link"
                    onClick={() => invoke("open_in_browser", { url: s.url })}
                  >
                    {s.hostname}
                  </button>
                  <div className="site-actions">
                    <button
                      type="button"
                      className="mini"
                      title={t("vhostTitle")}
                      onClick={() =>
                        runLight(() => invoke("open_site_vhost", { name: s.name }))
                      }
                    >
                      vhost
                    </button>
                    {s.name !== "default" && (
                      <button
                        type="button"
                        className="mini danger"
                        disabled={!!busy}
                        title={t("deleteSiteTitle")}
                        onClick={() => setDeleteTarget(s.name)}
                      >
                        {t("deleteSite")}
                      </button>
                    )}
                  </div>
                </div>
                <code>{s.url}</code>
              </li>
            ))}
            {!stack?.sites.length && <li className="empty">{t("sitesEmpty")}</li>}
          </ul>
          <form
            className="create"
            onSubmit={(e) => {
              e.preventDefault();
              if (!name.trim()) return;
              runHeavy("create", () =>
                invoke("create_site", { kind, name: name.trim().toLowerCase() }),
              );
            }}
          >
            <p className="create-hint">{t("createHint")}</p>
            <select value={kind} onChange={(e) => setKind(e.target.value)} aria-label={t("createHint")}>
              <option value="blank">{t("kindBlank")}</option>
              <option value="laravel">{t("kindLaravel")}</option>
              <option value="wordpress">{t("kindWordpress")}</option>
              <option value="python">{t("kindPython")}</option>
              <option value="flask">{t("kindFlask")}</option>
              <option value="fastapi">{t("kindFastapi")}</option>
              <option value="django">{t("kindDjango")}</option>
              <option value="node">{t("kindNode")}</option>
              <option value="express">{t("kindExpress")}</option>
            </select>
            <input
              placeholder={t("sitePlaceholder")}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
            <button type="submit" disabled={!!busy}>
              {t("create")}
            </button>
          </form>
        </section>
        <section className="panel">
          <div className="panel-head">
            <div>
              <h2>{t("ports")}</h2>
              <p className="panel-lead">{t("portsPanelHint")}</p>
            </div>
            <button type="button" disabled={!!busy} onClick={openPortsModal}>
              {t("edit")}
            </button>
          </div>
          <ul className="ports">
            {(stack?.port_checks ?? []).map((p) => {
              const badge = portBadge(p.owner, t);
              const who =
                p.owner.kind === "foreign"
                  ? p.owner.processes.map((x) => `${x.name}#${x.pid}`).join(", ")
                  : p.owner.kind === "ours"
                    ? `${p.owner.name}#${p.owner.pid}`
                    : p.hint;
              return (
                <li key={p.service}>
                  <span className={`port-badge ${badge.cls}`}>{badge.label}</span>
                  <div>
                    <b>
                      {p.display_name} :{p.port}
                    </b>
                    <small>{who}</small>
                    {p.owner.kind === "foreign" && p.suggested_ports.length > 0 && (
                      <small>{t("portAlt", { list: p.suggested_ports.join(", ") })}</small>
                    )}
                  </div>
                </li>
              );
            })}
            {!stack?.port_checks?.length && (
              <li className="empty">{t("portsEmpty")}</li>
            )}
          </ul>
        </section>
      </main>

      <section className="tools">
        <button
          type="button"
          title={t("terminalTitle")}
          onClick={() => runLight(() => invoke("open_terminal"))}
        >
          {t("terminal")}
        </button>
        <button
          type="button"
          title={t("adminerTitle")}
          onClick={() =>
            runLight(async () => {
              const url = await invoke<string>("adminer_url");
              await invoke("open_in_browser", { url });
              return url;
            })
          }
        >
          Adminer
        </button>
        <button
          type="button"
          title={t("mailpitTitle")}
          onClick={() =>
            runLight(async () => {
              const url = await invoke<string>("mailpit_url");
              await invoke("open_in_browser", { url });
              return url;
            })
          }
        >
          Mailpit
        </button>
        <div className="tools-more" ref={moreRef}>
          <button
            type="button"
            className={moreOpen ? "tools-more-btn open" : "tools-more-btn"}
            aria-expanded={moreOpen}
            aria-haspopup="menu"
            title={t("moreTitle")}
            onClick={() => setMoreOpen((o) => !o)}
          >
            {t("more")}
          </button>
          {moreOpen && (
            <div className="tools-dropdown" role="menu">
              <p className="tools-group">
                {t("moreVersion", { version: appVersion })}
              </p>
              <p className="tools-group">{t("groupDevkit")}</p>
              <button
                type="button"
                role="menuitem"
                title={t("tipSettings")}
                onClick={() => {
                  setMoreOpen(false);
                  openAppModal();
                }}
              >
                <span className="menu-item-label">{t("settings")}</span>
                <span className="menu-item-desc">{t("tipSettings")}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                title={t("tipMcp")}
                onClick={() => {
                  setMoreOpen(false);
                  setMcpOpen(true);
                  void invoke<McpExeInfo>("mcp_exe_status")
                    .then(setMcpInfo)
                    .catch(() => setMcpInfo(null));
                }}
              >
                <span className="menu-item-label">{t("mcp")}</span>
                <span className="menu-item-desc">{t("tipMcp")}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                title={t("tipComponents")}
                onClick={() => {
                  setMoreOpen(false);
                  void openComponentsModal();
                }}
              >
                <span className="menu-item-label">{t("components")}</span>
                <span className="menu-item-desc">{t("tipComponents")}</span>
              </button>
              <button
                type="button"
                role="menuitem"
                disabled={!!busy}
                title={t("tipCheckUpdates")}
                onClick={() => {
                  setMoreOpen(false);
                  setUpdateJobOpen(true);
                  runHeavy("update-check", async () => {
                    const list = await invoke<UpdateCandidate[]>("update_check");
                    setUpdates(list);
                    setUpdatesOpen(true);
                    return list;
                  });
                }}
              >
                <span className="menu-item-label">{t("checkUpdates")}</span>
                <span className="menu-item-desc">{t("tipCheckUpdates")}</span>
              </button>
              <p className="tools-group">{t("groupNet")}</p>
              <button
                type="button"
                role="menuitem"
                title={t("tipOpenLocal")}
                onClick={() => {
                  setMoreOpen(false);
                  runLight(async () => {
                    const url = await invoke<string>("default_url");
                    await invoke("open_in_browser", { url });
                    return url;
                  });
                }}
              >
                <span className="menu-item-label">
                  {t("openLocal", { port: httpPort })}
                </span>
                <span className="menu-item-desc">{t("tipOpenLocal")}</span>
              </button>
            </div>
          )}
        </div>
      </section>

      {(busy || log || stack?.warnings?.length) && (
        <pre className="log">
          {busy ? `… ${operationName(busy)}\n` : ""}
          {stack?.warnings?.join("\n")}
          {log}
        </pre>
      )}

      {deleteTarget && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setDeleteTarget(null)}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="delete-site-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="delete-site-title">
              {t("deleteSiteModalTitle", { name: deleteTarget })}
            </h2>
            <p className="modal-hint">{t("deleteSiteConfirm", { name: deleteTarget })}</p>
            <div className="modal-actions">
              <button
                type="button"
                disabled={!!busy}
                onClick={() => setDeleteTarget(null)}
              >
                {t("cancel")}
              </button>
              <button
                type="button"
                className="stop"
                disabled={!!busy}
                onClick={() => {
                  const name = deleteTarget;
                  setDeleteTarget(null);
                  runHeavy("delete", () => invoke("delete_site", { name }));
                }}
              >
                {t("deleteSite")}
              </button>
            </div>
          </div>
        </div>
      )}

      {portsOpen && portsDraft && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setPortsOpen(false)}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="ports-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="ports-modal-title">{t("portsTitle")}</h2>
            <p className="modal-hint">{t("portsHint")}</p>
            <div className="port-form">
              {PORT_FIELDS.map(({ key, label }) => (
                <label key={key}>
                  <span>{t(label)}</span>
                  <input
                    type="number"
                    min={1}
                    max={65535}
                    value={portsDraft[key]}
                    disabled={!!busy}
                    onChange={(e) => {
                      const n = Number(e.target.value);
                      setPortsDraft((prev) =>
                        prev
                          ? {
                              ...prev,
                              [key]: Number.isFinite(n) ? Math.min(65535, Math.max(0, n)) : 0,
                            }
                          : prev,
                      );
                    }}
                  />
                </label>
              ))}
            </div>
            {portsError && <p className="modal-error">{portsError}</p>}
            <div className="modal-actions">
              <button type="button" disabled={!!busy} onClick={() => setPortsOpen(false)}>
                {t("cancel")}
              </button>
              <button
                type="button"
                className="go"
                disabled={!!busy}
                onClick={savePorts}
              >
                {t("saveRestart")}
              </button>
            </div>
          </div>
        </div>
      )}

      {updatesOpen && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && !updateJobOpen && setUpdatesOpen(false)}
        >
          <div
            className="modal modal-settings"
            role="dialog"
            aria-modal="true"
            aria-labelledby="updates-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <header className="settings-head">
              <p className="settings-kicker">{t("updatesKicker")}</p>
              <h2 id="updates-modal-title">{t("updatesTitle")}</h2>
              <p className="modal-hint">{t("updatesHint")}</p>
            </header>
            <div className="settings-body updates-body">
              <section className="settings-section">
                <h3 className="settings-section-title">{t("updatesSection")}</h3>
                {updates.length === 0 ? (
                  <p className="settings-desc">{t("updatesUpToDate")}</p>
                ) : (
                  updates.map((u) => (
                    <div className="settings-row updates-row" key={u.id}>
                      <div className="settings-copy">
                        <span className="settings-label">{u.component}</span>
                        <p className="settings-desc">
                          {t("updatesFromTo", {
                            installed: u.installed,
                            available: u.available,
                          })}
                          {u.detail ? ` · ${u.detail}` : ""}
                          {u.kind ? ` · ${u.kind}` : ""}
                        </p>
                      </div>
                      <div className="settings-control settings-control-actions">
                        <button
                          type="button"
                          className="mini"
                          disabled={!!busy}
                          onClick={() => {
                            setUpdateJobOpen(true);
                            runHeavy("update-install", async () => {
                              await invoke("update_install", { id: u.id });
                              setUpdatePendingActivate(u.id);
                              return u.id;
                            });
                          }}
                        >
                          {t("updatesInstall")}
                        </button>
                        {(updatePendingActivate === u.id || u.kind === "major") && (
                          <button
                            type="button"
                            className="mini go"
                            disabled={!!busy}
                            onClick={() => {
                              setUpdateJobOpen(true);
                              runHeavy("update-activate", async () => {
                                const msg = await invoke<string>("update_activate", {
                                  id: u.id,
                                });
                                setUpdatePendingActivate(null);
                                setUpdates((prev) => prev.filter((x) => x.id !== u.id));
                                return msg;
                              });
                            }}
                          >
                            {t("updatesActivate")}
                          </button>
                        )}
                      </div>
                    </div>
                  ))
                )}
              </section>
            </div>
            <div className="modal-actions">
              <button
                type="button"
                disabled={!!busy}
                onClick={() => setUpdatesOpen(false)}
              >
                {t("updatesDismiss")}
              </button>
            </div>
          </div>
        </div>
      )}

      {updateJobOpen && (
        <div
          className="modal-backdrop modal-backdrop-job"
          role="presentation"
          onClick={() => {
            if (!busy) setUpdateJobOpen(false);
          }}
        >
          <div
            className="modal modal-settings"
            role="dialog"
            aria-modal="true"
            aria-labelledby="updates-job-title"
            onClick={(e) => e.stopPropagation()}
          >
            <header className="settings-head">
              <p className="settings-kicker">{t("updatesJobKicker")}</p>
              <h2 id="updates-job-title">
                {busy ? t("updatesJobTitle") : t("updatesJobDoneTitle")}
              </h2>
              <p className="modal-hint">
                {busy
                  ? `${operationName(busy)} · ${t("updatesJobHint")}`
                  : t("updatesJobDoneHint")}
              </p>
            </header>
            <div className="settings-body updates-body">
              <section className="settings-section">
                <h3 className="settings-section-title">{t("updatesJobLog")}</h3>
                <pre className="updates-job-log" aria-live="polite">
                  {busy && !log ? `… ${operationName(busy)}` : log || "—"}
                </pre>
              </section>
            </div>
            <div className="modal-actions">
              <button
                type="button"
                disabled={!!busy}
                onClick={() => setUpdateJobOpen(false)}
              >
                {t("updatesDismiss")}
              </button>
            </div>
          </div>
        </div>
      )}

      {compOpen && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setCompOpen(false)}
        >
          <div
            className="modal modal-settings"
            role="dialog"
            aria-modal="true"
            aria-labelledby="components-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <header className="settings-head">
              <p className="settings-kicker">{t("settingsKicker")}</p>
              <h2 id="components-modal-title">{t("compTitle")}</h2>
              <p className="modal-hint">{t("compHint")}</p>
            </header>
            <div className="settings-body updates-body">
              <section className="settings-section">
                {compList.map((c) => {
                  const nameKey = COMP_NAME_KEYS[c.id];
                  const kindKey =
                    c.kind === "core"
                      ? "compKindCore"
                      : c.kind === "optional"
                        ? "compKindOptional"
                        : "compKindTool";
                  return (
                    <div className="settings-row updates-row" key={c.id}>
                      <div className="settings-copy">
                        <span className="settings-label">
                          {nameKey ? t(nameKey) : c.id}
                        </span>
                        <p className="settings-desc">
                          {t(kindKey)}
                          {" · "}
                          {c.installed ? t("compInstalled") : t("compMissing")}
                        </p>
                      </div>
                      <div className="settings-control settings-control-actions">
                        {!c.installed && (
                          <button
                            type="button"
                            className="mini go"
                            disabled={!!busy}
                            onClick={() => compAction(c.id, "install")}
                          >
                            {t("compInstall")}
                          </button>
                        )}
                        {c.installed && c.updatable && (
                          <button
                            type="button"
                            className="mini"
                            disabled={!!busy}
                            onClick={() => compAction(c.id, "update")}
                          >
                            {t("compUpdate")}
                          </button>
                        )}
                        {c.installed && (
                          <button
                            type="button"
                            className="mini"
                            disabled={!!busy}
                            onClick={() => compRemove(c.id)}
                          >
                            {t("compRemove")}
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </section>
            </div>
            <div className="modal-actions">
              <button
                type="button"
                disabled={!!busy}
                onClick={() => setCompOpen(false)}
              >
                {t("updatesDismiss")}
              </button>
            </div>
          </div>
        </div>
      )}

      {appOpen && appDraft && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setAppOpen(false)}
        >
          <div
            className="modal modal-settings"
            role="dialog"
            aria-modal="true"
            aria-labelledby="app-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <header className="settings-head">
              <p className="settings-kicker">{t("settingsKicker")}</p>
              <h2 id="app-modal-title">{t("settingsTitle")}</h2>
              <p className="modal-hint">{t("settingsHint")}</p>
            </header>

            <div className="settings-tabs" role="tablist" aria-label={t("settingsTitle")}>
              <button
                type="button"
                role="tab"
                id="settings-tab-sites"
                aria-selected={settingsTab === "sites"}
                aria-controls="settings-panel-sites"
                className={settingsTab === "sites" ? "on" : undefined}
                onClick={() => setSettingsTab("sites")}
              >
                {t("tabSites")}
              </button>
              <button
                type="button"
                role="tab"
                id="settings-tab-runtimes"
                aria-selected={settingsTab === "runtimes"}
                aria-controls="settings-panel-runtimes"
                className={settingsTab === "runtimes" ? "on" : undefined}
                onClick={() => setSettingsTab("runtimes")}
              >
                {t("tabRuntimes")}
              </button>
              <button
                type="button"
                role="tab"
                id="settings-tab-general"
                aria-selected={settingsTab === "general"}
                aria-controls="settings-panel-general"
                className={settingsTab === "general" ? "on" : undefined}
                onClick={() => setSettingsTab("general")}
              >
                {t("tabGeneral")}
              </button>
              {kitSections.map((sec, i) => (
                <button
                  type="button"
                  role="tab"
                  key={sec.title}
                  id={`settings-tab-kit-${i}`}
                  aria-selected={settingsTab === `kit${i}`}
                  aria-controls={`settings-panel-kit-${i}`}
                  className={settingsTab === `kit${i}` ? "on" : undefined}
                  onClick={() => setSettingsTab(`kit${i}`)}
                >
                  {t(sec.title)}
                </button>
              ))}
            </div>

            <div className="settings-body">
            <div
              role="tabpanel"
              id="settings-panel-sites"
              aria-labelledby="settings-tab-sites"
              className={settingsTab === "sites" ? "is-active" : undefined}
              inert={settingsTab === "sites" ? undefined : true}
            >
            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionSites")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("tld")}</span>
                  <p className="settings-desc">
                    {t("tldBefore")}
                    <code>
                      {t("tldHost")}
                      <b>{appDraft.tld.trim() || "…"}</b>
                    </code>
                    {t("tldAfter")}
                  </p>
                </div>
                <div className="settings-control settings-control-tld">
                  <span className="tld-prefix">*.</span>
                  <input
                    value={appDraft.tld}
                    disabled={!!busy}
                    placeholder="test"
                    aria-label={t("tldAria")}
                    onChange={(e) =>
                      setAppDraft((prev) =>
                        prev ? { ...prev, tld: e.target.value } : prev,
                      )
                    }
                  />
                </div>
              </div>
            </section>

            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionWww")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("junctions")}</span>
                  <p className="settings-desc">
                    {t("junctionsBefore")}
                    <code>www/</code>
                    {t("junctionsAfter")}
                  </p>
                </div>
                <div className="settings-control">
                  <button
                    type="button"
                    role="switch"
                    className={
                      appDraft.follow_www_junctions ? "switch on" : "switch"
                    }
                    aria-checked={appDraft.follow_www_junctions}
                    disabled={!!busy}
                    onClick={() =>
                      setAppDraft((prev) =>
                        prev
                          ? {
                              ...prev,
                              follow_www_junctions: !prev.follow_www_junctions,
                            }
                          : prev,
                      )
                    }
                  >
                    <span className="switch-knob" />
                    <span className="switch-text">
                      {appDraft.follow_www_junctions ? t("yes") : t("no")}
                    </span>
                  </button>
                </div>
              </div>
            </section>
            </div>

            <div
              role="tabpanel"
              id="settings-panel-runtimes"
              aria-labelledby="settings-tab-runtimes"
              className={settingsTab === "runtimes" ? "is-active" : undefined}
              inert={settingsTab === "runtimes" ? undefined : true}
            >
            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionRuntimes")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("phpVersion")}</span>
                  <p className="settings-desc">{t("groupPhp")}</p>
                </div>
                <div className="settings-control">
                  {php.length > 0 ? (
                    <select
                      className="settings-lang"
                      value={stack?.php_version}
                      disabled={!!busy}
                      aria-label={t("phpVersion")}
                      onChange={(e) => {
                        runHeavy("php", () =>
                          invoke("use_php", { version: e.target.value }),
                        );
                      }}
                    >
                      {php.map((v) => (
                        <option key={v} value={v}>
                          PHP {v}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <p className="tools-empty">{t("noPhp")}</p>
                  )}
                </div>
              </div>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("pythonVersion")}</span>
                  <p className="settings-desc">{t("groupPython")}</p>
                </div>
                <div className="settings-control">
                  {python.length > 0 ? (
                    <select
                      className="settings-lang"
                      value={stack?.python_version}
                      disabled={!!busy}
                      aria-label={t("pythonVersion")}
                      onChange={(e) => {
                        runHeavy("python", () =>
                          invoke("use_python", { version: e.target.value }),
                        );
                      }}
                    >
                      {python.map((v) => (
                        <option key={v} value={v}>
                          Python {v}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <p className="tools-empty">{t("noPython")}</p>
                  )}
                </div>
              </div>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("extensions")}</span>
                  <p className="settings-desc">{t("extTitle")}</p>
                </div>
                <div className="settings-control">
                  <button
                    type="button"
                    disabled={!!busy}
                    onClick={() => {
                      void openExtModal();
                    }}
                  >
                    {t("extensions")}
                  </button>
                </div>
              </div>
            </section>
            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionPhp")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("nginxWait")}</span>
                  <p className="settings-desc">
                    {t("nginxWaitBefore")}
                    <code>fastcgi_read_timeout</code>
                    {t("nginxWaitAnd")}
                    <code>fastcgi_send_timeout</code>
                    {t("nginxWaitMid")}
                    <code>location ~ \.php$</code>
                    {t("nginxWaitAfter")}
                  </p>
                </div>
                <div className="settings-control">
                  <input
                    className="settings-timeout"
                    type="number"
                    min={1}
                    max={7200}
                    step={1}
                    value={appDraft.fastcgi_timeout_secs}
                    disabled={!!busy}
                    aria-label={t("nginxWaitAria")}
                    onChange={(e) => {
                      const n = Number(e.target.value);
                      setAppDraft((prev) =>
                        prev && Number.isFinite(n)
                          ? { ...prev, fastcgi_timeout_secs: Math.trunc(n) }
                          : prev,
                      );
                    }}
                  />
                </div>
              </div>
            </section>
            </div>

            <div
              role="tabpanel"
              id="settings-panel-general"
              aria-labelledby="settings-tab-general"
              className={settingsTab === "general" ? "is-active" : undefined}
              inert={settingsTab === "general" ? undefined : true}
            >
            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionWindowsPath")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("pathScopeLabel")}</span>
                  <p className="settings-desc">{t("pathScopeDesc")}</p>
                </div>
                <div className="settings-control settings-control-col">
                  <select
                    className="settings-lang"
                    value={appDraft.path_scope}
                    aria-label={t("pathScopeLabel")}
                    disabled={!!busy}
                    onChange={(e) => {
                      const path_scope = e.target.value as PathEnvScope;
                      setAppDraft((prev) =>
                        prev ? { ...prev, path_scope } : prev,
                      );
                    }}
                  >
                    <option value="off">{t("pathScopeOff")}</option>
                    <option value="user">{t("pathScopeUser")}</option>
                    <option value="machine">{t("pathScopeMachine")}</option>
                  </select>
                  <button
                    type="button"
                    className="mini"
                    disabled={!!busy}
                    title={t("pathApplyTitle")}
                    onClick={() =>
                      runHeavy("path-apply", () =>
                        invoke<string>("apply_path_scope", {
                          scope: appDraft.path_scope,
                        }),
                      )
                    }
                  >
                    {t("pathApply")}
                  </button>
                </div>
              </div>
            </section>
            <section className="settings-section">
              <h3 className="settings-section-title">{t("sectionStartup")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("launchAtLogin")}</span>
                  <p className="settings-desc">{t("launchAtLoginDesc")}</p>
                </div>
                <div className="settings-control">
                  <button
                    type="button"
                    role="switch"
                    className={appDraft.launch_at_login ? "switch on" : "switch"}
                    aria-checked={appDraft.launch_at_login}
                    disabled={!!busy}
                    onClick={() =>
                      setAppDraft((prev) =>
                        prev ? { ...prev, launch_at_login: !prev.launch_at_login } : prev,
                      )
                    }
                  >
                    <span className="switch-knob" />
                    <span className="switch-text">
                      {appDraft.launch_at_login ? t("yes") : t("no")}
                    </span>
                  </button>
                </div>
              </div>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("startHidden")}</span>
                  <p className="settings-desc">{t("startHiddenDesc")}</p>
                </div>
                <div className="settings-control">
                  <button
                    type="button"
                    role="switch"
                    className={appDraft.start_hidden ? "switch on" : "switch"}
                    aria-checked={appDraft.start_hidden}
                    disabled={!!busy}
                    onClick={() =>
                      setAppDraft((prev) =>
                        prev ? { ...prev, start_hidden: !prev.start_hidden } : prev,
                      )
                    }
                  >
                    <span className="switch-knob" />
                    <span className="switch-text">
                      {appDraft.start_hidden ? t("yes") : t("no")}
                    </span>
                  </button>
                </div>
              </div>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("autoStartLabel")}</span>
                  <p className="settings-desc">{t("autoStartDesc")}</p>
                </div>
                <div className="settings-control">
                  <select
                    className="settings-lang"
                    value={appDraft.auto_start_mode}
                    aria-label={t("autoStartLabel")}
                    disabled={!!busy}
                    onChange={(e) => {
                      const mode = e.target.value as AutoStartMode;
                      setAppDraft((prev) =>
                        prev ? { ...prev, auto_start_mode: mode } : prev,
                      );
                    }}
                  >
                    <option value="off">{t("autoStartOff")}</option>
                    <option value="all">{t("autoStartAll")}</option>
                    <option value="selected">{t("autoStartSelected")}</option>
                  </select>
                </div>
              </div>
              {appDraft.auto_start_mode === "selected" && (
                <div className="settings-row settings-row-stack">
                  <ul className="auto-start-services">
                    {AUTO_START_SERVICE_IDS.map((id) => {
                      const svc = stack?.services.find((s) => s.id === id);
                      const label =
                        id === "python"
                          ? t("svcPython")
                          : id === "node"
                            ? t("svcNode")
                            : (svc?.display_name ?? id);
                      const on = appDraft.auto_start_services.includes(id);
                      return (
                        <li key={id}>
                          <label>
                            <input
                              type="checkbox"
                              checked={on}
                              disabled={!!busy}
                              onChange={() =>
                                setAppDraft((prev) => {
                                  if (!prev) return prev;
                                  const next = prev.auto_start_services.includes(id)
                                    ? prev.auto_start_services.filter((x) => x !== id)
                                    : [...prev.auto_start_services, id];
                                  return { ...prev, auto_start_services: next };
                                })
                              }
                            />
                            {label}
                          </label>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              )}
            </section>
            <section className="settings-section">
              <h3 className="settings-section-title">{t("tabGeneral")}</h3>
              <div className="settings-row">
                <div className="settings-copy">
                  <span className="settings-label">{t("langLabel")}</span>
                  <p className="settings-desc">{t("langDesc")}</p>
                </div>
                <div className="settings-control">
                  <select
                    className="settings-lang"
                    value={lang}
                    aria-label={t("langLabel")}
                    onChange={(e) => {
                      const next = LANG_OPTIONS.find((option) => option.id === e.target.value);
                      if (next) setLang(next.id);
                    }}
                  >
                    {LANG_OPTIONS.map((option) => (
                      <option key={option.id} value={option.id}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
            </section>
            </div>

            {kitSections.map((sec, i) => (
              <div
                role="tabpanel"
                key={sec.title}
                id={`settings-panel-kit-${i}`}
                aria-labelledby={`settings-tab-kit-${i}`}
                className={settingsTab === `kit${i}` ? "is-active" : undefined}
                inert={settingsTab === `kit${i}` ? undefined : true}
              >
                <section className="settings-section">
                  <h3 className="settings-section-title">{t(sec.title)}</h3>
                  {sec.rows.map((row) => (
                    <div className="settings-row" key={row.label}>
                      <div className="settings-copy">
                        <span className="settings-label">{t(row.label)}</span>
                        <p className="settings-desc">{t(row.desc)}</p>
                      </div>
                      <div className="settings-control">
                        <button
                          type="button"
                          className="mini"
                          disabled={!!busy}
                          onClick={() => {
                            setAppOpen(false);
                            row.run();
                          }}
                        >
                          {t(row.open ? "kitOpen" : "kitRun")}
                        </button>
                      </div>
                    </div>
                  ))}
                </section>
              </div>
            ))}
            </div>

            {appError && <p className="modal-error">{appError}</p>}
            <div className="modal-actions">
              <button type="button" disabled={!!busy} onClick={() => setAppOpen(false)}>
                {t("cancel")}
              </button>
              <button type="button" className="go" disabled={!!busy} onClick={saveApp}>
                {t("save")}
              </button>
            </div>
          </div>
        </div>
      )}

      {dbOpen && dbDraft && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setDbOpen(false)}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="db-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="db-modal-title">{t("dbTitle")}</h2>
            <p className="modal-hint">
              {t("dbHintBefore")}
              <code>root</code>
              {t("dbHintAfter")}
            </p>
            <div className="db-form">
              <label>
                <span>{t("user")}</span>
                <input
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={dbDraft.user}
                  disabled={!!busy}
                  onChange={(e) =>
                    setDbDraft((prev) => (prev ? { ...prev, user: e.target.value } : prev))
                  }
                />
              </label>
              <label>
                <span>{t("password")}</span>
                <div className="db-pass-row">
                  <input
                    type={showDbPassword ? "text" : "password"}
                    autoComplete="new-password"
                    value={dbDraft.password}
                    disabled={!!busy}
                    placeholder={t("passwordPlaceholder")}
                    onChange={(e) =>
                      setDbDraft((prev) =>
                        prev ? { ...prev, password: e.target.value } : prev,
                      )
                    }
                  />
                  <button
                    type="button"
                    disabled={!!busy}
                    onClick={() => setShowDbPassword((v) => !v)}
                  >
                    {showDbPassword ? t("hide") : t("show")}
                  </button>
                </div>
              </label>
            </div>
            <div className="modal-actions" style={{ justifyContent: "space-between" }}>
              <button
                type="button"
                disabled={!!busy}
                onClick={() =>
                  setDbDraft((prev) =>
                    prev ? { user: "root", password: "" } : prev,
                  )
                }
              >
                {t("resetDefault")}
              </button>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" disabled={!!busy} onClick={() => setDbOpen(false)}>
                  {t("cancel")}
                </button>
                <button type="button" className="go" disabled={!!busy} onClick={saveDb}>
                  {t("save")}
                </button>
              </div>
            </div>
            {dbError && <p className="modal-error">{dbError}</p>}
          </div>
        </div>
      )}

      {mysqlOpen && mysqlDraft && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setMysqlOpen(false)}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="mysql-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="mysql-modal-title">{t("mysqlTitle")}</h2>
            <p className="modal-hint">{t("mysqlHint")}</p>
            <div className="port-form">
              <label>
                <span>{t("mysqlPort")}</span>
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={mysqlDraft.mysql_port}
                  disabled={!!busy}
                  onChange={(e) => {
                    const n = Number(e.target.value);
                    setMysqlDraft((prev) =>
                      prev
                        ? {
                            ...prev,
                            mysql_port: Number.isFinite(n)
                              ? Math.min(65535, Math.max(0, n))
                              : 0,
                          }
                        : prev,
                    );
                  }}
                />
              </label>
              <label>
                <span>{t("mysqlBufferPool")}</span>
                <input
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={mysqlDraft.mysql_buffer_pool_size}
                  disabled={!!busy}
                  placeholder="128M"
                  onChange={(e) =>
                    setMysqlDraft((prev) =>
                      prev
                        ? { ...prev, mysql_buffer_pool_size: e.target.value }
                        : prev,
                    )
                  }
                />
              </label>
              <label>
                <span>{t("mysqlMaxPacket")}</span>
                <input
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={mysqlDraft.mysql_max_packet}
                  disabled={!!busy}
                  placeholder="64M"
                  onChange={(e) =>
                    setMysqlDraft((prev) =>
                      prev ? { ...prev, mysql_max_packet: e.target.value } : prev,
                    )
                  }
                />
              </label>
              <label>
                <span>{t("mysqlCharset")}</span>
                <input
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={mysqlDraft.mysql_charset}
                  disabled={!!busy}
                  placeholder="utf8mb4"
                  onChange={(e) =>
                    setMysqlDraft((prev) =>
                      prev ? { ...prev, mysql_charset: e.target.value } : prev,
                    )
                  }
                />
              </label>
              <label>
                <span>{t("mysqlCollation")}</span>
                <input
                  type="text"
                  autoComplete="off"
                  spellCheck={false}
                  value={mysqlDraft.mysql_collation}
                  disabled={!!busy}
                  placeholder="utf8mb4_unicode_ci"
                  onChange={(e) =>
                    setMysqlDraft((prev) =>
                      prev ? { ...prev, mysql_collation: e.target.value } : prev,
                    )
                  }
                />
              </label>
            </div>
            {mysqlError && <p className="modal-error">{mysqlError}</p>}
            <div className="modal-actions" style={{ justifyContent: "space-between" }}>
              <button
                type="button"
                disabled={!!busy}
                title={t("iniTitle")}
                onClick={() =>
                  runLight(() => invoke("open_mysql_ini"))
                }
              >
                {t("openIni")}
              </button>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" disabled={!!busy} onClick={() => setMysqlOpen(false)}>
                  {t("cancel")}
                </button>
                <button
                  type="button"
                  className="go"
                  disabled={!!busy}
                  onClick={saveMysql}
                >
                  {t("saveRestart")}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {cronOpen && cronDraft && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setCronOpen(false)}
        >
          <div
            className="modal modal-cron"
            role="dialog"
            aria-modal="true"
            aria-labelledby="cron-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="cron-modal-title">{t("cronTitle")}</h2>
            <p className="modal-hint">{t("cronHint")}</p>
            <ul className="cron-list">
              {cronJobs.map((j) => (
                <li key={`${j.site}/${j.id}`}>
                  <div className="cron-job-info">
                    <b>
                      {j.site}
                      <span className="cron-job-id">/{j.id}</span>
                    </b>
                    <small>
                      {j.every}
                      {j.every !== "hourly" ? ` · ${j.at}` : ""} · {j.argv.join(" ")}
                    </small>
                  </div>
                  <span className={j.registered ? "cron-badge on" : "cron-badge"}>
                    {j.registered ? t("cronRegistered") : t("cronPending")}
                  </span>
                  <button
                    type="button"
                    className="mini"
                    disabled={!!busy}
                    onClick={() => removeCronJob(j.site, j.id)}
                  >
                    {t("cronDelete")}
                  </button>
                </li>
              ))}
              {!cronJobs.length && <li className="empty">{t("cronEmpty")}</li>}
            </ul>
            <div className="cron-form">
              <label>
                <span>{t("cronSite")}</span>
                <select
                  value={cronDraft.site}
                  disabled={!!busy || !stack?.sites.length}
                  onChange={(e) =>
                    setCronDraft((d) => (d ? { ...d, site: e.target.value } : d))
                  }
                >
                  {stack?.sites.map((s) => (
                    <option key={s.name} value={s.name}>
                      {s.name}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                <span>{t("cronId")}</span>
                <input
                  value={cronDraft.id}
                  disabled={!!busy}
                  placeholder="cache-clear"
                  onChange={(e) =>
                    setCronDraft((d) => (d ? { ...d, id: e.target.value } : d))
                  }
                />
              </label>
              <label>
                <span>{t("cronEvery")}</span>
                <select
                  value={cronDraft.every}
                  disabled={!!busy}
                  onChange={(e) =>
                    setCronDraft((d) =>
                      d ? { ...d, every: e.target.value as CronEvery } : d,
                    )
                  }
                >
                  <option value="daily">daily</option>
                  <option value="hourly">hourly</option>
                  <option value="weekly">weekly</option>
                </select>
              </label>
              <label>
                <span>{t("cronAt")}</span>
                <input
                  value={cronDraft.at}
                  disabled={!!busy || cronDraft.every === "hourly"}
                  placeholder="03:00"
                  onChange={(e) =>
                    setCronDraft((d) => (d ? { ...d, at: e.target.value } : d))
                  }
                />
              </label>
              <label className="cron-argv">
                <span>{t("cronArgv")}</span>
                <input
                  value={cronDraft.argv}
                  disabled={!!busy}
                  placeholder="php artisan cache:clear"
                  onChange={(e) =>
                    setCronDraft((d) => (d ? { ...d, argv: e.target.value } : d))
                  }
                />
              </label>
            </div>
            <div className="modal-actions" style={{ justifyContent: "space-between" }}>
              <button type="button" disabled={!!busy} onClick={syncCronModal}>
                {t("cronSync")}
              </button>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" disabled={!!busy} onClick={() => setCronOpen(false)}>
                  {t("cancel")}
                </button>
                <button
                  type="button"
                  className="go"
                  disabled={!!busy}
                  onClick={saveCronJob}
                >
                  {t("cronSave")}
                </button>
              </div>
            </div>
            {cronError && <p className="modal-error">{cronError}</p>}
          </div>
        </div>
      )}

      {extOpen && (
        <div
          className="modal-backdrop"
          role="presentation"
          onClick={() => !busy && setExtOpen(false)}
        >
          <div
            className="modal modal-wide"
            role="dialog"
            aria-modal="true"
            aria-labelledby="ext-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="ext-modal-title">{t("extTitle")}</h2>
            <p className="modal-hint">
              {t("extHintBefore")}
              <code>ext/*.dll</code>
              {t("extHintMid")}
              <code>extension=…</code>
              {t("extHintAfter")}
            </p>
            <input
              className="ext-filter"
              placeholder={t("filterPlaceholder")}
              value={extFilter}
              onChange={(e) => setExtFilter(e.target.value)}
              disabled={!!busy}
            />
            <div className="ext-list">
              {extList
                .filter(
                  (e) =>
                    !extFilter.trim() ||
                    e.name.includes(extFilter.trim().toLowerCase()) ||
                    e.dll.toLowerCase().includes(extFilter.trim().toLowerCase()),
                )
                .map((e) => (
                  <label key={e.name} className="ext-item">
                    <input
                      type="checkbox"
                      checked={e.enabled}
                      disabled={!!busy}
                      onChange={() =>
                        setExtList((prev) =>
                          prev.map((x) =>
                            x.name === e.name ? { ...x, enabled: !x.enabled } : x,
                          ),
                        )
                      }
                    />
                    <span>
                      <b>{e.name}</b>
                      <small>{e.dll}</small>
                    </span>
                  </label>
                ))}
              {!extList.length && (
                <p className="empty">{t("extEmpty")}</p>
              )}
            </div>
            {extError && <p className="modal-error">{extError}</p>}
            <div className="modal-actions">
              <button type="button" disabled={!!busy} onClick={() => setExtOpen(false)}>
                {t("cancel")}
              </button>
              <button type="button" className="go" disabled={!!busy} onClick={saveExt}>
                {t("saveRestartPhp")}
              </button>
            </div>
          </div>
        </div>
      )}

      {mcpOpen && (
        <div className="modal-backdrop" onClick={() => setMcpOpen(false)} role="presentation">
          <div
            className="modal modal-wide"
            role="dialog"
            aria-modal="true"
            aria-labelledby="mcp-modal-title"
            onClick={(e) => e.stopPropagation()}
          >
            <h2 id="mcp-modal-title">{t("mcpTitle")}</h2>
            <p className="modal-hint">
              {t("mcpHintBefore")}
              <code>logs/</code>
              {t("mcpHintAfter")}
            </p>
            <ol className="mcp-steps">
              <li>
                {mcpInfo?.exists
                  ? t("mcpStepReady")
                  : mcpInfo?.can_build
                    ? t("mcpStepBuild")
                    : t("mcpStepMissing")}
              </li>
              <li>
                {t("mcpStepJsonBefore")}
                <code>.cursor/mcp.json</code>
                {t("mcpStepJsonAfter")}
              </li>
              <li>{t("mcpStepTools")}</li>
            </ol>
            {mcpInfo && !mcpInfo.exists && !mcpInfo.can_build && (
              <p className="modal-error">{t("mcpBuildError")}</p>
            )}
            <pre className="mcp-snippet">{mcpCursorJson(mcpInfo?.path ?? mcpExe(stack?.root ?? "C:\\DevKit"))}</pre>
            <p className="modal-hint">
              {t("mcpCommand")} <code>{mcpInfo?.path ?? mcpExe(stack?.root ?? "C:\\DevKit")}</code>
            </p>
            <p className="modal-hint">
              {t("mcpCliBefore")} <code>devkit logs list</code>, <code>devkit logs tail php</code>, <code>devkit logs search nginx-error emerg</code>.
            </p>
            <div className="modal-actions">
              <button type="button" onClick={() => setMcpOpen(false)}>
                {t("close")}
              </button>
              {!mcpInfo?.exists && mcpInfo?.can_build && (
                <button
                  type="button"
                  className="go"
                  disabled={!!busy}
                  onClick={() =>
                    void runHeavy("mcp", async () => {
                      const msg = await invoke<string>("build_mcp");
                      const info = await invoke<McpExeInfo>("mcp_exe_status");
                      setMcpInfo(info);
                      return msg;
                    })
                  }
                >
                  {busy === "mcp" ? t("generating") : t("generateExe")}
                </button>
              )}
              <button
                type="button"
                className="go"
                onClick={() => {
                  const json = mcpCursorJson(
                    mcpInfo?.path ?? mcpExe(stack?.root ?? "C:\\DevKit")
                  );
                  void navigator.clipboard.writeText(json).then(
                    () => setLog(t("mcpCopied")),
                    () => setLog(t("mcpCopyFail"))
                  );
                }}
              >
                {t("copyJson")}
              </button>
            </div>
          </div>
        </div>
      )}

      {busy && (
        <div className="busy-pill" role="status" aria-live="polite">
          <span className="gear" aria-hidden>⚙</span>
          {operationName(busy)}
        </div>
      )}
    </div>
  );
}
