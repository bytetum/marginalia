//! `marginalia` binary: REST + MCP server, stdio MCP, and small CLI helpers. All logic lives in `App`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use marginalia::blob::FsBlobStore;
use marginalia::domain::LibraryExport;
use marginalia::repo::new_id;
use marginalia::service::{App, AppConfig, LlmConfig};
use marginalia::surreal::SurrealRepo;
use marginalia::{api, mcp};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Parser)]
#[command(name = "marginalia", version = marginalia::VERSION, about = "Personal reading library with an agent, REST and MCP")]
struct Cli {
    /// Directory holding `db/` (SurrealDB) and `blobs/` (raw pages).
    #[arg(long, global = true, env = "MARGINALIA_DATA", default_value = "./data")]
    data_dir: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve REST and MCP (at /mcp) on one listener.
    Serve {
        /// Listen address. Default: $HOST:$PORT when either is set, else 127.0.0.1:7878. Not with --socket.
        #[arg(long, env = "MARGINALIA_BIND")]
        bind: Option<String>,
        /// Listen on this Unix socket instead of TCP (HOST/PORT are ignored). Put it in a directory only the owner and
        /// tailscaled can open: that is what makes --tailscale-login safe.
        #[arg(long, env = "MARGINALIA_SOCKET")]
        socket: Option<PathBuf>,
        /// Static bearer token required on everything except GET /health. Or set MARGINALIA_TOKEN_FILE.
        #[arg(long, env = "MARGINALIA_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Tailscale login (e.g. alice@github) whose devices need no token, via the `Tailscale-User-Login` header that
        /// `tailscale serve` adds. Repeatable, or comma-separated in MARGINALIA_TAILSCALE_LOGINS. Only honoured with
        /// --socket: any local account could forge the header over TCP, so there it is ignored (with a warning).
        #[arg(long = "tailscale-login", env = "MARGINALIA_TAILSCALE_LOGINS", value_delimiter = ',')]
        tailscale_logins: Vec<String>,
        /// A kb page (`kb ui`) to show in a panel beside the reader, e.g. https://kb.example.ts.net. kb must allow this
        /// server's page to frame it: `kb ui --embed-origin <this server's origin>`.
        #[arg(long = "kb-url", env = "MARGINALIA_KB_URL")]
        kb_url: Option<String>,
    },
    /// Serve MCP over stdio (for harnesses that spawn the server).
    Mcp,
    /// Save an article by URL.
    Add { url: String },
    /// Terminal chat with the built-in agent.
    Chat,
    /// Write a brief across the library, optionally steered by a direction.
    Brief {
        #[arg(trailing_var_arg = true)]
        direction: Vec<String>,
    },
    /// Restore a library snapshot (from `GET /export`) into an empty data dir. Offline: stop `serve` first.
    Import {
        /// JSON file written by `GET /export` (or the backup script).
        file: PathBuf,
    },
}

/// Minimal .env loader: KEY=VALUE lines, # comments; variables already set win.
fn load_dotenv() {
    let Ok(raw) = std::fs::read_to_string(".env") else {
        return;
    };
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            if std::env::var_os(key).is_none() {
                // SAFETY: called once at startup, before the runtime starts any other thread.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }
}

fn env_or(key: &str, default: &str) -> String {
    env_opt(key).unwrap_or_else(|| default.to_string())
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// A secret given either directly or as the path of a file holding it (a trailing newline is dropped).
/// Giving both is an error, and so is an empty file: a blank token would silently turn auth off.
fn resolve_secret(name: &str, direct: Option<String>, file: Option<String>) -> Result<Option<String>> {
    let direct = direct.filter(|v| !v.trim().is_empty());
    let Some(path) = file.filter(|v| !v.trim().is_empty()) else {
        return Ok(direct);
    };
    anyhow::ensure!(direct.is_none(), "set either {name} or {name}_FILE, not both");
    let raw = std::fs::read_to_string(&path).with_context(|| format!("reading {name}_FILE {path}"))?;
    let secret = raw.trim_end_matches(['\n', '\r']);
    anyhow::ensure!(!secret.trim().is_empty(), "{name}_FILE {path} is empty");
    Ok(Some(secret.to_string()))
}

/// `resolve_secret` for a secret that comes only from the environment: `$NAME` or the file at `$NAME_FILE`.
fn env_secret(name: &str) -> Result<Option<String>> {
    resolve_secret(name, std::env::var(name).ok(), std::env::var(format!("{name}_FILE")).ok())
}

/// Listen address: `--bind`/`MARGINALIA_BIND` wins, then `$HOST:$PORT` (either may be missing; this is how a
/// service manager passes it), then 127.0.0.1:7878. A bare IPv6 host gets its brackets.
fn resolve_bind(bind: Option<String>, host: Option<String>, port: Option<String>) -> String {
    let nonempty = |v: Option<String>| v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if let Some(bind) = nonempty(bind) {
        return bind;
    }
    let (host, port) = (nonempty(host), nonempty(port));
    if host.is_none() && port.is_none() {
        return "127.0.0.1:7878".to_string();
    }
    let host = host.unwrap_or_else(|| "127.0.0.1".to_string());
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
    format!("{host}:{}", port.unwrap_or_else(|| "7878".to_string()))
}

/// Where `serve` listens.
#[derive(Debug, PartialEq)]
enum Listen {
    Tcp(String),
    Unix(PathBuf),
}

/// `--socket` selects a Unix socket and cannot be combined with an explicit `--bind`/`MARGINALIA_BIND` (HOST and PORT
/// are only defaults, so they are simply ignored then); otherwise `resolve_bind` decides the TCP address.
fn resolve_listen(
    bind: Option<String>,
    socket: Option<PathBuf>,
    host: Option<String>,
    port: Option<String>,
) -> Result<Listen> {
    let socket = socket.filter(|p| !p.as_os_str().to_string_lossy().trim().is_empty());
    let Some(socket) = socket else {
        return Ok(Listen::Tcp(resolve_bind(bind, host, port)));
    };
    anyhow::ensure!(
        bind.as_deref().is_none_or(|b| b.trim().is_empty()),
        "set either --socket (MARGINALIA_SOCKET) or --bind (MARGINALIA_BIND), not both"
    );
    Ok(Listen::Unix(socket))
}

fn app_config() -> Result<AppConfig> {
    let llm = env_secret("LLM_API_KEY")?.map(|api_key| LlmConfig {
        base_url: env_or("LLM_BASE_URL", "https://api.deepseek.com"),
        api_key,
        model: env_or("LLM_MODEL", "deepseek-chat"),
    });
    Ok(AppConfig { llm, firecrawl_key: env_secret("FIRECRAWL_API_KEY")? })
}

async fn build_app(data_dir: &Path) -> Result<Arc<App>> {
    let db = data_dir.join("db");
    std::fs::create_dir_all(&db).with_context(|| format!("creating {}", db.display()))?;
    let repo = SurrealRepo::open(&db).await.with_context(|| {
        format!(
            "opening database in {} (only one process may use it; if `marginalia serve` is running, use its REST API or the HTTP MCP at /mcp)",
            db.display()
        )
    })?;
    let blobs = FsBlobStore::new(data_dir.join("blobs"));
    Ok(Arc::new(App::new(Arc::new(repo), Arc::new(blobs), app_config()?)))
}

fn main() -> Result<()> {
    load_dotenv();
    let cli = Cli::parse();
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    // Read the file before opening the database, so a bad path does not touch the data dir.
    let snapshot = match &cli.command {
        Command::Import { file } => Some(read_export(file)?),
        _ => None,
    };
    let app = build_app(&cli.data_dir).await?;
    match cli.command {
        Command::Serve { bind, socket, token, tailscale_logins, kb_url } => {
            let token = resolve_secret("MARGINALIA_TOKEN", token, std::env::var("MARGINALIA_TOKEN_FILE").ok())?;
            let listen = resolve_listen(bind, socket, std::env::var("HOST").ok(), std::env::var("PORT").ok())?;
            // A blank value (an empty MARGINALIA_KB_URL= line) means no panel; anything else must parse.
            let kb = kb_url.filter(|u| !u.trim().is_empty()).map(|u| api::KbLink::parse(&u)).transpose();
            let kb = kb.map_err(|e| anyhow::anyhow!("--kb-url (MARGINALIA_KB_URL): {e}"))?;
            serve(app, listen, token, tailscale_logins, api::Web { kb }).await
        }
        Command::Mcp => {
            // stdout carries the protocol; anything human-readable goes to stderr.
            eprintln!("marginalia mcp: serving on stdio (data in {})", cli.data_dir.display());
            mcp::serve_stdio(app).await?;
            Ok(())
        }
        Command::Add { url } => {
            let a = app.save_url(&url).await?;
            println!("Saved \"{}\" ({} words, via {}) as {}", a.title, a.words, a.via, a.id);
            Ok(())
        }
        Command::Chat => chat(app).await,
        Command::Import { file } => {
            let export = snapshot.context("no snapshot was read")?;
            let (articles, highlights, syntheses) = (export.articles.len(), export.highlights.len(), export.syntheses.len());
            app.import(export).await.with_context(|| {
                format!("importing {} into {} (the library there must be empty; move data/db aside first)", file.display(), cli.data_dir.display())
            })?;
            println!("Imported {articles} article(s), {highlights} highlight(s), {syntheses} synthesis(es).");
            println!("Blobs are not in the JSON: copy the backup's blobs/ into {}.", cli.data_dir.join("blobs").display());
            Ok(())
        }
        Command::Brief { direction } => {
            let direction = direction.join(" ");
            let s = app.brief(Some(direction.as_str()).filter(|d| !d.trim().is_empty())).await?;
            println!("{}\n\n{}\n\n(saved as {})", s.title, s.body, s.id);
            Ok(())
        }
    }
}

fn read_export(file: &Path) -> Result<LibraryExport> {
    let raw = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    serde_json::from_slice(&raw).with_context(|| format!("{} is not a Marginalia export", file.display()))
}

async fn serve(
    app: Arc<App>,
    listen: Listen,
    token: Option<String>,
    tailscale_logins: Vec<String>,
    web: api::Web,
) -> Result<()> {
    let tailscale_logins: Vec<String> =
        tailscale_logins.into_iter().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    if let Listen::Tcp(bind) = &listen {
        let loopback =
            bind.parse::<SocketAddr>().map(|a| a.ip().is_loopback()).unwrap_or_else(|_| bind.starts_with("localhost"));
        if token.is_none() && !loopback {
            eprintln!(
                "WARNING: binding to {bind} (not loopback) with NO bearer token: anyone who can reach it can read and write the library."
            );
            eprintln!("WARNING: set MARGINALIA_TOKEN or pass --token.");
        }
        if !tailscale_logins.is_empty() {
            eprintln!(
                "WARNING: ignoring --tailscale-login on TCP ({bind}): any local account could forge the Tailscale-User-Login header."
            );
            eprintln!(
                "WARNING: listen on a Unix socket in an owner-only directory (--socket) to use it; the bearer token is still required here."
            );
        }
    } else if token.is_none() && !tailscale_logins.is_empty() {
        eprintln!(
            "WARNING: --tailscale-login has no effect without a bearer token: auth is off, so everyone is let in."
        );
    }
    let trusted = if matches!(listen, Listen::Unix(_)) { tailscale_logins.clone() } else { Vec::new() };
    let auth_label = match (token.is_some(), trusted.is_empty()) {
        (false, _) => "off".to_string(),
        (true, true) => "bearer token".to_string(),
        (true, false) => format!("bearer token or Tailscale login ({})", trusted.join(", ")),
    };
    let llm = app.has_llm();
    let kb_label = web.kb.as_ref().map(|kb| format!(" · kb panel {}", kb.url)).unwrap_or_default();
    let router = api::router_with(app, api::Auth { token, tailscale_logins: trusted }, web);

    // Stop accepting on the signal and let in-flight requests finish. Long-lived MCP event streams never finish on
    // their own, so after SHUTDOWN_GRACE the remaining connections are dropped instead of hanging the stop.
    let (signalled, on_signal) = tokio::sync::oneshot::channel::<()>();
    let shutdown = async move {
        shutdown_signal().await;
        eprintln!("marginalia: shutting down");
        let _ = signalled.send(());
    };
    let mut socket_path = None;
    let server: std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>> = match &listen {
        Listen::Tcp(bind) => {
            let listener = tokio::net::TcpListener::bind(bind).await.with_context(|| format!("binding {bind}"))?;
            eprintln!(
                "marginalia listening on http://{} (REST, MCP at /mcp) · auth {auth_label} · LLM {}{kb_label}",
                listener.local_addr()?,
                if llm { "on" } else { "off" },
            );
            Box::pin(std::future::IntoFuture::into_future(
                axum::serve(listener, router).with_graceful_shutdown(shutdown),
            ))
        }
        #[cfg(unix)]
        Listen::Unix(path) => {
            remove_stale_socket(path)?;
            let listener =
                tokio::net::UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
            socket_path = Some(path.clone());
            eprintln!(
                "marginalia listening on unix:{} (REST, MCP at /mcp) · auth {auth_label} · LLM {}{kb_label}",
                path.display(),
                if llm { "on" } else { "off" },
            );
            Box::pin(std::future::IntoFuture::into_future(
                axum::serve(listener, router).with_graceful_shutdown(shutdown),
            ))
        }
        #[cfg(not(unix))]
        Listen::Unix(_) => anyhow::bail!("--socket needs a Unix platform"),
    };
    let result = tokio::select! {
        result = server => result.map_err(anyhow::Error::from),
        _ = async {
            let _ = on_signal.await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            eprintln!("marginalia: closing connections still open after {}s", SHUTDOWN_GRACE.as_secs());
            Ok(())
        }
    };
    if let Some(path) = socket_path {
        let _ = std::fs::remove_file(path); // best effort: the next start also clears a stale socket
    }
    result?;
    eprintln!("marginalia: stopped");
    Ok(())
}

/// Frees `path` for binding. A socket left behind by a crash is removed; a live one (something still accepts on it)
/// or any other kind of file is refused, so a typo cannot delete a real file or steal a running server's socket.
#[cfg(unix)]
fn remove_stale_socket(path: &Path) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("checking {}", path.display())),
    };
    anyhow::ensure!(
        meta.file_type().is_socket(),
        "{} exists and is not a socket; refusing to remove it",
        path.display()
    );
    anyhow::ensure!(
        std::os::unix::net::UnixStream::connect(path).is_err(),
        "{} is in use by another process",
        path.display()
    );
    std::fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))
}

const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Resolves on Ctrl-C (SIGINT) or, on Unix, SIGTERM (what systemd and containers send).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

const HELP: &str = "Commands:
  /add <url>                 save an article
  /list                      list saved articles
  /analyse <id> [direction]  deep read of one article, optionally steered
  /brief [direction]         synthesise the library, optionally steered
  /new                       start a fresh conversation
  /quit
Anything else is a question for the agent about your library.";

async fn prompt() {
    let mut out = tokio::io::stdout();
    let _ = out.write_all(b"\n> ").await;
    let _ = out.flush().await;
}

async fn chat(app: Arc<App>) -> Result<()> {
    let count = app.repo().list_articles(u32::MAX, 0).await?.len();
    println!("Marginalia · {count} article(s){}", if app.has_llm() { "" } else { " · no LLM_API_KEY: chat, /analyse and /brief are unavailable" });
    println!("{HELP}");
    let mut session = new_id();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    prompt().await;
    while let Some(raw) = lines.next_line().await? {
        let line = raw.trim();
        if line.is_empty() {
            prompt().await;
            continue;
        }
        let (cmd, arg) = line.split_once(char::is_whitespace).map(|(c, a)| (c, a.trim())).unwrap_or((line, ""));
        let result: Result<()> = async {
            match cmd {
                "/quit" | "/exit" => return Ok(()),
                "/help" => println!("{HELP}"),
                "/add" if arg.is_empty() => println!("Usage: /add <url>"),
                "/add" => {
                    let a = app.save_url(arg).await?;
                    println!("Saved \"{}\" ({} words, via {}) as {}", a.title, a.words, a.via, a.id);
                }
                "/list" => {
                    for a in app.repo().list_articles(u32::MAX, 0).await? {
                        println!("  {}  {}  ({} words, {} highlights)", a.id, a.title, a.words, a.highlight_count);
                    }
                }
                "/new" => {
                    app.reset_chat(&session);
                    session = new_id();
                    println!("Fresh conversation.");
                }
                "/analyse" if arg.is_empty() => println!("Usage: /analyse <id> [direction]"),
                "/analyse" => {
                    let (id, direction) = arg.split_once(char::is_whitespace).map(|(i, d)| (i, d.trim())).unwrap_or((arg, ""));
                    let s = app.analyse(id, Some(direction).filter(|d| !d.is_empty())).await?;
                    println!("\n{}\n\n{}\n\n(saved as {})", s.title, s.body, s.id);
                }
                "/brief" => {
                    let s = app.brief(Some(arg).filter(|d| !d.is_empty())).await?;
                    println!("\n{}\n\n{}\n\n(saved as {})", s.title, s.body, s.id);
                }
                _ => println!("\n{}", app.chat(&session, line).await?),
            }
            Ok(())
        }
        .await;
        if matches!(cmd, "/quit" | "/exit") {
            break;
        }
        if let Err(e) = result {
            println!("Error: {e:#}");
        }
        prompt().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn bind_precedence() {
        assert_eq!(resolve_bind(None, None, None), "127.0.0.1:7878");
        assert_eq!(resolve_bind(s("0.0.0.0:1"), s("h"), s("2")), "0.0.0.0:1");
        assert_eq!(resolve_bind(None, s("0.0.0.0"), s("9000")), "0.0.0.0:9000");
        assert_eq!(resolve_bind(None, None, s("9000")), "127.0.0.1:9000");
        assert_eq!(resolve_bind(None, s("10.0.0.5"), None), "10.0.0.5:7878");
        assert_eq!(resolve_bind(None, s("::1"), s("80")), "[::1]:80");
        assert_eq!(resolve_bind(s("  "), s(""), s("9")), "127.0.0.1:9");
    }

    #[test]
    fn listen_is_tcp_or_socket_never_both() -> Result<()> {
        let sock = || Some(PathBuf::from("/run/m/m.sock"));
        assert_eq!(resolve_listen(None, None, None, None)?, Listen::Tcp("127.0.0.1:7878".into()));
        assert_eq!(resolve_listen(s("0.0.0.0:1"), None, None, None)?, Listen::Tcp("0.0.0.0:1".into()));
        assert_eq!(
            resolve_listen(None, sock(), s("0.0.0.0"), s("9000"))?,
            Listen::Unix("/run/m/m.sock".into()),
            "HOST/PORT are ignored"
        );
        assert_eq!(
            resolve_listen(s("  "), sock(), None, None)?,
            Listen::Unix("/run/m/m.sock".into()),
            "blank bind is unset"
        );
        assert_eq!(
            resolve_listen(None, Some(PathBuf::new()), None, None)?,
            Listen::Tcp("127.0.0.1:7878".into()),
            "blank socket is unset"
        );
        let both = resolve_listen(s("127.0.0.1:1"), sock(), None, None).unwrap_err().to_string();
        assert!(both.contains("not both"), "{both}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn only_a_dead_socket_is_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("m.sock");
        remove_stale_socket(&path)?; // nothing there

        let live = std::os::unix::net::UnixListener::bind(&path)?;
        let busy = remove_stale_socket(&path).unwrap_err().to_string();
        assert!(busy.contains("in use"), "{busy}");
        drop(live); // closing leaves the file behind, as a crash would
        assert!(path.exists());
        remove_stale_socket(&path)?;
        assert!(!path.exists());

        let file = dir.path().join("data");
        std::fs::write(&file, "keep")?;
        let refused = remove_stale_socket(&file).unwrap_err().to_string();
        assert!(refused.contains("not a socket"), "{refused}");
        assert!(file.exists());
        Ok(())
    }

    #[test]
    fn secret_from_value_or_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tok");
        let p = path.to_string_lossy().to_string();
        assert_eq!(resolve_secret("X", None, None)?, None);
        assert_eq!(resolve_secret("X", s("v"), None)?, s("v"));
        assert_eq!(resolve_secret("X", s(""), None)?, None);

        std::fs::write(&path, "from-file\n")?;
        assert_eq!(resolve_secret("X", None, Some(p.clone()))?, s("from-file"));
        let both = resolve_secret("X", s("v"), Some(p.clone())).unwrap_err().to_string();
        assert!(both.contains("X_FILE") && both.contains("not both"), "{both}");

        std::fs::write(&path, "\n")?;
        assert!(resolve_secret("X", None, Some(p)).is_err(), "empty file");
        let missing = dir.path().join("nope").to_string_lossy().to_string();
        assert!(resolve_secret("X", None, Some(missing)).is_err(), "missing file");
        Ok(())
    }
}
