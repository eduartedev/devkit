use crate::bind::assert_config_localhost_only;
use crate::error::{Error, Result};
use crate::model::{Site, SiteKind, LOCALHOST};
use crate::paths::{AppConfig, Paths};
use crate::node_site::{
    port_in_range as node_port_in_range, NODE_PORT_BASE, NODE_PORT_MAX,
};
use crate::python_site::{port_in_range, PYTHON_PORT_BASE, PYTHON_PORT_MAX};
use crate::site::{nginx_escape_root, nginx_escape_server_name};
use std::fs;
use std::path::Path;

pub fn render_main(paths: &Paths, cfg: &AppConfig, sites: &[Site]) -> Result<String> {
    let root = paths.posix(&paths.root);
    let logs = paths.posix(&paths.logs);
    let tmp = paths.posix(&paths.tmp);
    let www_default = paths.posix(&paths.www.join("default"));
    let mime = paths.posix(&paths.etc.join("nginx").join("mime.types"));
    let sites_dir = paths.posix(&paths.nginx_sites());
    let php = format!("{}:{}", cfg.bind, cfg.php_port);

    let ssl_block = if cfg.ssl && paths.ssl_cert().exists() {
        format!(
            r#"
    server {{
        listen {bind}:{https} ssl;
        server_name localhost 127.0.0.1 default.{tld};
        ssl_certificate {cert};
        ssl_certificate_key {key};
        root {www_default};
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
    }}
"#,
            bind = cfg.bind,
            https = cfg.https_port,
            tld = cfg.tld,
            cert = paths.posix(&paths.ssl_cert()),
            key = paths.posix(&paths.ssl_key()),
            www_default = www_default,
            php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
        )
    } else {
        String::new()
    };

    let conf = format!(
        r#"worker_processes 1;
error_log {logs}/nginx-error.log warn;
pid {logs}/nginx.pid;

events {{
    worker_connections 128;
}}

http {{
    include {mime};
    default_type application/octet-stream;
    # Hosts largos (p. ej. smoke-laravel-<ticks>.test) necesitan bucket > 32.
    server_names_hash_bucket_size 128;
    access_log {logs}/nginx-access.log;
    sendfile off;
    keepalive_timeout 65;
    client_max_body_size 64m;
    client_body_temp_path {tmp}/nginx_body;
    proxy_temp_path {tmp}/nginx_proxy;
    fastcgi_temp_path {tmp}/nginx_fastcgi;
    uwsgi_temp_path {tmp}/nginx_uwsgi;
    scgi_temp_path {tmp}/nginx_scgi;

    server {{
        listen {bind}:{http} default_server;
        server_name localhost 127.0.0.1 default.{tld};
        root {www_default};
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
    }}
    include {sites_dir}/*.conf;
    {ssl_block}
}}
"#,
        bind = cfg.bind,
        http = cfg.http_port,
        tld = cfg.tld,
        php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
        ssl_block = ssl_block,
    );

    let _ = (root, sites);
    assert_config_localhost_only(&conf)?;
    if cfg.bind != LOCALHOST {
        crate::bind::require_localhost(&cfg.bind)?;
    }
    Ok(conf)
}

fn php_location(fastcgi: &str, timeout_secs: u64) -> String {
    format!(
        r#"location ~ \.php$ {{
            try_files $uri =404;
            fastcgi_pass {fastcgi};
            fastcgi_index index.php;
            fastcgi_read_timeout {timeout_secs};
            fastcgi_send_timeout {timeout_secs};
            fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;
            include fastcgi_params;
        }}"#
    )
}

pub fn render_site(cfg: &AppConfig, site: &Site, ssl: bool) -> Result<String> {
    let name = nginx_escape_server_name(&site.name)?;
    let hostname = format!("{name}.{}", cfg.tld);
    if hostname.contains('"') || hostname.contains(';') {
        return Err(crate::error::Error::msg("hostname inseguro"));
    }
    let root = nginx_escape_root(&site.root)?;
    let php = format!("{}:{}", cfg.bind, cfg.php_port);
    let listen = if ssl {
        format!(
            "listen {bind}:{https} ssl;\n        ssl_certificate {cert};\n        ssl_certificate_key {key};",
            bind = cfg.bind,
            https = cfg.https_port,
            cert = nginx_escape_root(&site.root.parent().unwrap_or(Path::new(".")).join("..").join("etc").join("ssl").join("devkit.pem")).unwrap_or_default(),
            key = ""
        )
    } else {
        format!("listen {bind}:{http};", bind = cfg.bind, http = cfg.http_port)
    };

    let conf = if ssl && !cfg.ssl {
        render_site(cfg, site, false)?
    } else if ssl {
        format!(
            r#"server {{
        listen {bind}:{https} ssl;
        server_name {hostname};
        ssl_certificate {cert};
        ssl_certificate_key {key};
        root {root};
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
}}
"#,
            bind = cfg.bind,
            https = cfg.https_port,
            cert = "PLACEHOLDER_CERT",
            key = "PLACEHOLDER_KEY",
            php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
        )
    } else {
        format!(
            r#"server {{
        listen {bind}:{http};
        server_name {hostname};
        root "{root}";
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
}}
"#,
            bind = cfg.bind,
            http = cfg.http_port,
            php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
        )
    };

    let _ = listen;
    assert_config_localhost_only(&conf)?;
    Ok(conf)
}

pub fn render_site_http(paths: &Paths, cfg: &AppConfig, site: &Site) -> Result<String> {
    if site.kind == SiteKind::Python {
        return render_python_site_http(paths, cfg, site);
    }
    if site.kind == SiteKind::Node {
        return render_node_site_http(paths, cfg, site);
    }
    let name = nginx_escape_server_name(&site.name)?;
    let hostname = format!("{name}.{}", cfg.tld);
    let root = nginx_escape_root(&site.root)?;
    let php = format!("{}:{}", cfg.bind, cfg.php_port);
    let mut conf = format!(
        r#"server {{
        listen {bind}:{http};
        server_name {hostname};
        root "{root}";
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
}}
"#,
        bind = cfg.bind,
        http = cfg.http_port,
        php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
    );
    if cfg.ssl && paths.ssl_cert().exists() {
        conf.push_str(&format!(
            r#"
server {{
        listen {bind}:{https} ssl;
        server_name {hostname};
        ssl_certificate {cert};
        ssl_certificate_key {key};
        root "{root}";
        index index.php index.html;
        location / {{
            try_files $uri $uri/ /index.php?$query_string;
        }}
        {php_loc}
}}
"#,
            bind = cfg.bind,
            https = cfg.https_port,
            cert = paths.posix(&paths.ssl_cert()),
            key = paths.posix(&paths.ssl_key()),
            php_loc = php_location(&php, cfg.fastcgi_timeout_secs),
        ));
    }
    assert_config_localhost_only(&conf)?;
    Ok(conf)
}

fn proxy_pass_location(port: u16) -> String {
    format!(
        r#"location / {{
            proxy_pass http://{bind}:{port};
            proxy_http_version 1.1;
            proxy_set_header Host $host;
            proxy_set_header X-Real-IP $remote_addr;
            proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
            proxy_set_header X-Forwarded-Proto $scheme;
        }}"#,
        bind = LOCALHOST,
        port = port,
    )
}

fn python_proxy_location(port: u16) -> Result<String> {
    if !port_in_range(port) {
        return Err(Error::msg(format!(
            "puerto Python {port} fuera de {PYTHON_PORT_BASE}..{PYTHON_PORT_MAX}"
        )));
    }
    Ok(proxy_pass_location(port))
}

fn node_proxy_location(port: u16) -> Result<String> {
    if !node_port_in_range(port) {
        return Err(Error::msg(format!(
            "puerto Node {port} fuera de {NODE_PORT_BASE}..{NODE_PORT_MAX}"
        )));
    }
    Ok(proxy_pass_location(port))
}

fn render_proxied_site_http(
    paths: &Paths,
    cfg: &AppConfig,
    site: &Site,
    proxy: &str,
) -> Result<String> {
    let name = nginx_escape_server_name(&site.name)?;
    let hostname = format!("{name}.{}", cfg.tld);
    let mut conf = format!(
        r#"server {{
        listen {bind}:{http};
        server_name {hostname};
        {proxy}
}}
"#,
        bind = cfg.bind,
        http = cfg.http_port,
    );
    if cfg.ssl && paths.ssl_cert().exists() {
        conf.push_str(&format!(
            r#"
server {{
        listen {bind}:{https} ssl;
        server_name {hostname};
        ssl_certificate {cert};
        ssl_certificate_key {key};
        {proxy}
}}
"#,
            bind = cfg.bind,
            https = cfg.https_port,
            cert = paths.posix(&paths.ssl_cert()),
            key = paths.posix(&paths.ssl_key()),
        ));
    }
    assert_config_localhost_only(&conf)?;
    Ok(conf)
}

fn render_python_site_http(paths: &Paths, cfg: &AppConfig, site: &Site) -> Result<String> {
    let port = site.python_port.ok_or_else(|| {
        Error::msg(format!("sitio Python '{}' sin puerto asignado", site.name))
    })?;
    let proxy = python_proxy_location(port)?;
    render_proxied_site_http(paths, cfg, site, &proxy)
}

fn render_node_site_http(paths: &Paths, cfg: &AppConfig, site: &Site) -> Result<String> {
    let port = site.node_port.ok_or_else(|| {
        Error::msg(format!("sitio Node '{}' sin puerto asignado", site.name))
    })?;
    let proxy = node_proxy_location(port)?;
    render_proxied_site_http(paths, cfg, site, &proxy)
}

pub fn write_fastcgi_params(paths: &Paths) -> Result<()> {
    let p = paths.etc.join("nginx").join("fastcgi_params");
    if p.exists() {
        return Ok(());
    }
    fs::write(
        p,
        r#"fastcgi_param  QUERY_STRING       $query_string;
fastcgi_param  REQUEST_METHOD     $request_method;
fastcgi_param  CONTENT_TYPE       $content_type;
fastcgi_param  CONTENT_LENGTH     $content_length;
fastcgi_param  SCRIPT_NAME        $fastcgi_script_name;
fastcgi_param  REQUEST_URI        $request_uri;
fastcgi_param  DOCUMENT_URI       $document_uri;
fastcgi_param  DOCUMENT_ROOT      $document_root;
fastcgi_param  SERVER_PROTOCOL    $server_protocol;
fastcgi_param  REQUEST_SCHEME     $scheme;
fastcgi_param  HTTPS              $https if_not_empty;
fastcgi_param  GATEWAY_INTERFACE  CGI/1.1;
fastcgi_param  SERVER_SOFTWARE    nginx;
fastcgi_param  REMOTE_ADDR        $remote_addr;
fastcgi_param  REMOTE_PORT        $remote_port;
fastcgi_param  SERVER_ADDR        $server_addr;
fastcgi_param  SERVER_PORT        $server_port;
fastcgi_param  SERVER_NAME        $server_name;
fastcgi_param  REDIRECT_STATUS    200;
"#,
    )?;
    Ok(())
}

pub fn write_mime_types(paths: &Paths) -> Result<()> {
    let p = paths.etc.join("nginx").join("mime.types");
    if p.exists() {
        return Ok(());
    }
    fs::write(
        p,
        r#"types {
    text/html                             html htm shtml;
    text/css                              css;
    text/xml                              xml;
    image/gif                             gif;
    image/jpeg                            jpeg jpg;
    application/javascript                js;
    application/json                      json;
    image/png                             png;
    image/svg+xml                         svg;
    image/webp                            webp;
    application/font-woff                 woff;
    font/woff2                            woff2;
    application/octet-stream              bin exe dll;
    application/zip                       zip;
    application/pdf                       pdf;
    text/plain                            txt;
}
"#,
    )?;
    Ok(())
}

pub fn write_all(
    paths: &Paths,
    cfg: &AppConfig,
    sites: &[Site],
    preserve_manual: bool,
) -> Result<()> {
    fs::create_dir_all(paths.nginx_sites())?;
    fs::create_dir_all(&paths.tmp)?;
    write_mime_types(paths)?;
    write_fastcgi_params(paths)?;
    write_conf(
        &paths.nginx_conf(),
        &render_main(paths, cfg, sites)?,
        preserve_manual,
    )?;
    let wanted: std::collections::HashSet<&str> = sites
        .iter()
        .filter(|s| s.name != "default")
        .map(|s| s.name.as_str())
        .collect();
    for old in fs::read_dir(paths.nginx_sites())? {
        let old = old?;
        if old.path().extension().and_then(|e| e.to_str()) != Some("conf") {
            continue;
        }
        let known = old
            .path()
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| wanted.contains(stem));
        if !known {
            fs::remove_file(old.path())?;
        }
    }
    for site in sites {
        if site.name == "default" {
            continue;
        }
        let body = render_site_http(paths, cfg, site)?;
        write_conf(
            &paths.nginx_sites().join(format!("{}.conf", site.name)),
            &body,
            preserve_manual,
        )?;
    }
    Ok(())
}

fn write_conf(path: &Path, content: &str, preserve_manual: bool) -> Result<()> {
    if let Ok(existing) = fs::read(path) {
        if existing == content.as_bytes() || preserve_manual {
            return Ok(());
        }
    }
    fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Site;
    use std::path::PathBuf;

    fn cfg() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn generated_listen_is_localhost() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let html = render_main(&paths, &cfg(), &[]).unwrap();
        assert!(html.contains("listen 127.0.0.1:8080"));
        assert!(!html.contains("0.0.0.0"));
        assert!(html.contains("server_names_hash_bucket_size 128"));
        assert!(assert_config_localhost_only(&html).is_ok());
    }

    fn php_site(name: &str, root: PathBuf, url: &str, ssl: bool) -> Site {
        Site {
            name: name.into(),
            hostname: format!("{name}.test"),
            root,
            php_version: "8.3".into(),
            ssl,
            url: url.into(),
            kind: SiteKind::Php,
            python_version: None,
            python_runtime: None,
            python_port: None,
            node_runtime: None,
            node_port: None,
        }
    }

    #[test]
    fn vhost_uses_sanitized_name_only() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = php_site(
            "blog",
            PathBuf::from(r"C:\DevKit\www\blog"),
            "http://blog.test:8080",
            false,
        );
        let conf = render_site_http(&paths, &cfg(), &site).unwrap();
        assert!(conf.contains("server_name blog.test"));
        assert!(conf.contains("listen 127.0.0.1:8080"));
        assert!(conf.contains("fastcgi_read_timeout 60;"));
        assert!(conf.contains("fastcgi_send_timeout 60;"));
        assert!(!conf.contains("0.0.0.0"));
    }

    #[test]
    fn both_php_locations_use_configured_timeout() {
        let dir = std::env::temp_dir().join(format!("devkit-nginx-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::from_root(dir.clone());
        std::fs::create_dir_all(paths.ssl_cert().parent().unwrap()).unwrap();
        std::fs::write(paths.ssl_cert(), b"cert").unwrap();
        std::fs::write(paths.ssl_key(), b"key").unwrap();
        let mut cfg = cfg();
        cfg.ssl = true;
        cfg.fastcgi_timeout_secs = 3600;
        let site = php_site(
            "pagina",
            PathBuf::from(r"C:\DevKit\www\pagina"),
            "https://pagina.test:8443",
            true,
        );
        let conf = render_site_http(&paths, &cfg, &site).unwrap();
        assert_eq!(conf.matches("fastcgi_read_timeout 3600;").count(), 2);
        assert_eq!(conf.matches("fastcgi_send_timeout 3600;").count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn python_vhost_proxies_localhost_without_fastcgi() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = Site {
            name: "api".into(),
            hostname: "api.test".into(),
            root: PathBuf::from(r"C:\DevKit\www\api"),
            php_version: "8.3".into(),
            ssl: false,
            url: "http://api.test:8080".into(),
            kind: SiteKind::Python,
            python_version: Some("3.13".into()),
            python_runtime: Some("flask".into()),
            python_port: Some(9100),
            node_runtime: None,
            node_port: None,
        };
        let conf = render_site_http(&paths, &cfg(), &site).unwrap();
        assert!(conf.contains("proxy_pass http://127.0.0.1:9100;"));
        assert!(!conf.contains("fastcgi"));
        assert!(assert_config_localhost_only(&conf).is_ok());
    }

    #[test]
    fn node_vhost_proxies_localhost_without_fastcgi() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = Site {
            name: "api".into(),
            hostname: "api.test".into(),
            root: PathBuf::from(r"C:\DevKit\www\api"),
            php_version: "8.3".into(),
            ssl: false,
            url: "http://api.test:8080".into(),
            kind: SiteKind::Node,
            python_version: None,
            python_runtime: None,
            python_port: None,
            node_runtime: Some("express".into()),
            node_port: Some(9200),
        };
        let conf = render_site_http(&paths, &cfg(), &site).unwrap();
        assert!(conf.contains("proxy_pass http://127.0.0.1:9200;"));
        assert!(!conf.contains("fastcgi"));
        assert!(assert_config_localhost_only(&conf).is_ok());
    }

    #[test]
    fn python_vhost_rejects_port_out_of_range() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = Site {
            name: "api".into(),
            hostname: "api.test".into(),
            root: PathBuf::from(r"C:\DevKit\www\api"),
            php_version: "8.3".into(),
            ssl: false,
            url: String::new(),
            kind: SiteKind::Python,
            python_version: Some("3.13".into()),
            python_runtime: Some("python".into()),
            python_port: Some(80),
            node_runtime: None,
            node_port: None,
        };
        assert!(render_site_http(&paths, &cfg(), &site).is_err());
    }

    #[test]
    fn node_vhost_rejects_port_out_of_range() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = Site {
            name: "api".into(),
            hostname: "api.test".into(),
            root: PathBuf::from(r"C:\DevKit\www\api"),
            php_version: "8.3".into(),
            ssl: false,
            url: String::new(),
            kind: SiteKind::Node,
            python_version: None,
            python_runtime: None,
            python_port: None,
            node_runtime: Some("node".into()),
            node_port: Some(80),
        };
        assert!(render_site_http(&paths, &cfg(), &site).is_err());
    }

    #[test]
    fn injection_name_cannot_render() {
        let paths = Paths::from_root(PathBuf::from(r"C:\DevKit"));
        let site = Site {
            name: r#"foo"; deny all; #"#.into(),
            hostname: "x".into(),
            root: PathBuf::from(r"C:\DevKit\www\foo"),
            php_version: "8.3".into(),
            ssl: false,
            url: String::new(),
            kind: SiteKind::Php,
            python_version: None,
            python_runtime: None,
            python_port: None,
            node_runtime: None,
            node_port: None,
        };
        assert!(render_site_http(&paths, &cfg(), &site).is_err());
    }

    #[test]
    fn manual_vhost_edit_survives_preserve_but_not_force() {
        let dir = std::env::temp_dir().join(format!("devkit-nginx-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::from_root(dir.clone());
        let site = php_site(
            "blog",
            PathBuf::from(r"C:\DevKit\www\blog"),
            "http://blog.test:8080",
            false,
        );
        let sites = vec![site];
        write_all(&paths, &cfg(), &sites, false).unwrap();
        let conf = paths.nginx_sites().join("blog.conf");
        let edited = format!("# edit manual\n{}", fs::read_to_string(&conf).unwrap());
        fs::write(&conf, &edited).unwrap();
        write_all(&paths, &cfg(), &sites, true).unwrap();
        assert_eq!(fs::read_to_string(&conf).unwrap(), edited);
        write_all(&paths, &cfg(), &sites, false).unwrap();
        assert_ne!(fs::read_to_string(&conf).unwrap(), edited);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
