//! The EasyBackup server: one process, one data directory, no database.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tower_http::trace::TraceLayer;

use easybackup_server::alerts::{self, Alerts};
use easybackup_server::api::{self, AppState};
use easybackup_server::auth::{self, Auth};
use easybackup_server::credentials::CredentialStore;
use easybackup_server::mail::Mailer;
use easybackup_server::serve::serve;
use easybackup_server::store::{self, Store};
use easybackup_server::tls::{self, ServerTls};
use easybackup_server::{check, history, retention};

const DEFAULT_MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "easybackup-server",
    version,
    about = "Central storage server for EasyBackup clients",
    long_about = "Stores deduplicated file chunks and snapshot manifests for EasyBackup \
                  clients. All state lives in the data directory, so backing up the server \
                  itself is a matter of copying that directory."
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Directory holding chunks, manifests, users and clients.
    #[arg(long, env = "EASYBACKUP_DATA", default_value = "./easybackup-data", global = true)]
    data: PathBuf,

    /// Address to listen on.
    #[arg(long, env = "EASYBACKUP_LISTEN", default_value = "0.0.0.0:8787")]
    listen: SocketAddr,

    /// Full-access token, for scripts. Machines should use `client add` instead.
    #[arg(long = "token", env = "EASYBACKUP_TOKENS", value_delimiter = ',')]
    tokens: Vec<String>,

    /// File of full-access tokens, one per line; `#` starts a comment.
    #[arg(long, env = "EASYBACKUP_TOKEN_FILE")]
    token_file: Option<PathBuf>,

    /// Serve without any authentication. Only sensible on a trusted network.
    #[arg(long)]
    allow_anonymous: bool,

    /// PEM certificate chain to serve HTTPS with, instead of a generated one.
    #[arg(long, env = "EASYBACKUP_TLS_CERT", requires = "tls_key")]
    tls_cert: Option<PathBuf>,

    /// PEM private key belonging to --tls-cert.
    #[arg(long, env = "EASYBACKUP_TLS_KEY", requires = "tls_cert")]
    tls_key: Option<PathBuf>,

    /// Speak plain HTTP. Only for use behind a reverse proxy that adds TLS.
    #[arg(long, conflicts_with_all = ["tls_cert", "tls_key"])]
    no_tls: bool,

    /// Largest chunk the server will accept, in bytes.
    #[arg(long, env = "EASYBACKUP_MAX_CHUNK_BYTES", default_value_t = DEFAULT_MAX_CHUNK_BYTES)]
    max_chunk_bytes: usize,

    /// Do not serve the browser interface at /.
    #[arg(long)]
    no_web: bool,

    /// Print a freshly generated token for use with --token, and exit.
    #[arg(long)]
    new_token: bool,

    /// Print the fingerprint clients need to trust this server, and exit.
    #[arg(long, conflicts_with = "no_tls")]
    fingerprint: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manage the people who can sign in to the web interface
    User {
        #[command(subcommand)]
        action: UserAction,
    },
    /// Manage the machines that can store backups
    Client {
        #[command(subcommand)]
        action: ClientAction,
    },
}

#[derive(Debug, Subcommand)]
enum UserAction {
    /// Add a user; asks for the password
    Add {
        name: String,
        /// Let them delete snapshots and manage users and clients; the first
        /// user always can
        #[arg(long)]
        admin: bool,
        /// Read the password from standard input instead of asking
        #[arg(long)]
        password_stdin: bool,
    },
    /// Change a user's password, which signs them out everywhere
    Password {
        name: String,
        /// Read the password from standard input instead of asking
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove a user
    Remove { name: String },
    /// List the users
    List,
}

#[derive(Debug, Subcommand)]
enum ClientAction {
    /// Add a client and print its token, which cannot be shown again
    Add {
        name: String,
        /// Repository it may use [default: the client's name]
        #[arg(long)]
        repo: Option<String>,
        /// User who sees its backups, besides the administrators
        #[arg(long)]
        owner: Option<String>,
    },
    /// Revoke a client's token; its backups are kept
    Remove { name: String },
    /// List the clients
    List,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    if let Some(command) = &args.command {
        return manage(&args, command);
    }

    if args.new_token {
        println!("{}", auth::generate_token().context("could not generate a token")?);
        return Ok(());
    }

    if args.fingerprint {
        println!("{}", load_tls(&args)?.fingerprint);
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "easybackup_server=info,tower_http=info".into()),
        )
        .init();

    let tokens = collect_tokens(&args)?;
    let auth = Auth::new(&args.data, tokens.clone(), args.allow_anonymous);
    let credentials = auth.credentials.current()?;
    if args.no_web && tokens.is_empty() && credentials.is_empty() && !args.allow_anonymous {
        anyhow::bail!(
            "nothing can use this server yet, and it is started without its web page.\n\n\
             Start it without --no-web to set it up in a browser, or add a machine with:\n    \
             easybackup-server --data {data} client add <name>\n\n\
             Or, if this server is only reachable from a trusted network, run it open:\n    \
             easybackup-server --allow-anonymous",
            data = args.data.display()
        );
    }
    // First run: the web page asks for the administrator's name and password.
    let needs_setup = !args.no_web && auth.needs_setup();
    if !tokens.is_empty() {
        tracing::warn!(
            "{} full-access token(s) configured: any machine holding one can delete every backup",
            tokens.len()
        );
    }
    if args.allow_anonymous && !auth.is_open() {
        tracing::warn!("--allow-anonymous has no effect: this server has users, clients or tokens");
    }
    if auth.is_orphaned() {
        tracing::warn!(
            "there are backups here, but no accounts. Create one on this machine with \
             `easybackup-server --data {} user add <name>`",
            args.data.display()
        );
    }
    if auth.is_open() {
        tracing::warn!(
            "running without authentication: anyone who can reach this port can read and write backups"
        );
    }

    // Clients cut files without asking, so a smaller limit would refuse most.
    let largest = easybackup_core::chunker::ChunkConfig::default().max;
    if args.max_chunk_bytes < largest {
        anyhow::bail!("--max-chunk-bytes must be at least {largest}, the most that clients send");
    }
    // Both before touching the data, which another server may be using.
    let _claim = store::claim(&args.data)?;
    let listener = std::net::TcpListener::bind(args.listen)
        .with_context(|| format!("could not listen on {}", args.listen))?;
    let store = Store::open(&args.data)
        .with_context(|| format!("could not open the data directory {}", args.data.display()))?;
    let data_dir = store.root().display().to_string();
    let tls = if args.no_tls { None } else { Some(load_tls(&args)?) };
    let state = AppState {
        store: Arc::new(store),
        auth: Arc::new(auth),
        mail: Arc::new(Mailer::new(&args.data)),
        max_chunk_bytes: args.max_chunk_bytes,
        serve_web: !args.no_web,
        secure: tls.is_some(),
        fingerprint: fingerprint_to_pin(&args, tls.as_ref()),
    };

    retention::run_daily(state.store.clone());
    history::keep_measuring(state.store.clone());
    check::keep_checking(state.store.clone());
    alerts::keep_looking(Alerts::new(state.store.clone(), state.auth.clone(), state.mail.clone()));
    let app = api::router(state).layer(TraceLayer::new_for_http());

    let bound = listener.local_addr().unwrap_or(args.listen);
    tracing::info!(
        address = %format!("{}://{bound}", if tls.is_some() { "https" } else { "http" }),
        data = %data_dir,
        users = credentials.users.len(),
        clients = credentials.clients.len(),
        web = !args.no_web,
        "EasyBackup server ready"
    );
    match &tls {
        Some(tls) => tracing::info!("certificate fingerprint: {}", tls.fingerprint),
        None if !bound.ip().is_loopback() => tracing::warn!(
            "serving without TLS: tokens and files are readable by anyone on the network path"
        ),
        None => {}
    }

    if needs_setup {
        print_welcome(bound, tls.is_some(), tls.is_some() && args.tls_cert.is_none());
    }

    serve(listener, app, tls.as_ref(), shutdown_signal())
        .await
        .context("the server stopped unexpectedly")?;

    tracing::info!("shut down cleanly");
    Ok(())
}

/// What clients have to pin. A supplied certificate is presumably signed by an
/// authority and gets renewed, so pinning it would only cause trouble.
fn fingerprint_to_pin(args: &Args, tls: Option<&ServerTls>) -> Option<String> {
    tls.filter(|_| args.tls_cert.is_none()).map(|tls| tls.fingerprint.to_string())
}

fn manage(args: &Args, command: &Command) -> Result<()> {
    let credentials = CredentialStore::new(&args.data);
    match command {
        Command::User { action } => match action {
            UserAction::Add { name, admin, password_stdin } => {
                let user = credentials.add_user(name, &read_password(*password_stdin)?, *admin)?;
                let role = if user.admin { "administrator" } else { "user" };
                println!("added {role} {name}, who can now sign in to the web page");
            }
            UserAction::Password { name, password_stdin } => {
                credentials.set_password(name, &read_password(*password_stdin)?)?;
                println!("changed the password of {name}");
            }
            UserAction::Remove { name } => {
                credentials.remove_user(name)?;
                println!("removed {name}");
            }
            UserAction::List => {
                for user in &credentials.current()?.users {
                    println!("{}{}", user.name, if user.admin { " (administrator)" } else { "" });
                }
            }
        },
        Command::Client { action } => match action {
            ClientAction::Add { name, repo, owner } => {
                let repo = repo.as_deref().unwrap_or(name);
                let (client, token) = credentials.add_client(name, repo, owner.as_deref())?;
                // The token alone goes to standard output, so scripts can use it.
                eprintln!(
                    "added {}, which may store backups in repository `{}`. Its token, shown \
                     only now:",
                    client.name, client.repo
                );
                println!("{token}");
            }
            ClientAction::Remove { name } => {
                credentials.remove_client(name)?;
                println!("revoked {name}; its backups are still here");
            }
            ClientAction::List => {
                let credentials = credentials.current()?;
                for client in &credentials.clients {
                    let owner = credentials.owner(&client.repo).unwrap_or("nobody");
                    println!("{} (repository {}, owner {owner})", client.name, client.repo);
                }
            }
        },
    }
    Ok(())
}

/// Tells whoever started the server how to create the first account. Printed
/// rather than logged, so that no log filter can hide it.
fn print_welcome(bound: SocketAddr, secure: bool, own_certificate: bool) {
    let scheme = if secure { "https" } else { "http" };
    let everywhere = bound.ip().is_unspecified();
    let host = if everywhere { format!("localhost:{}", bound.port()) } else { bound.to_string() };
    eprintln!(
        "\nThis server has no accounts yet. Create the administrator account in a browser:\n\n    \
         {scheme}://{host}/\n"
    );
    if everywhere {
        eprintln!("From another computer, put this one's name or address in place of `localhost`.");
    }
    if own_certificate {
        eprintln!(
            "The browser warns about the certificate the first time, because this server made \
             its own."
        );
    }
    eprintln!(
        "Do it now: until then, anybody who can reach this server can create that account.\n"
    );
}

fn read_password(from_stdin: bool) -> Result<String> {
    if from_stdin {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).context("could not read the password")?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let ask = |prompt| rpassword::prompt_password(prompt).context("could not ask for the password");
    let password = ask("Password: ")?;
    let again = ask("Again: ")?;
    if password != again {
        anyhow::bail!("those are not the same");
    }
    Ok(password)
}

fn load_tls(args: &Args) -> Result<ServerTls> {
    match (&args.tls_cert, &args.tls_key) {
        (Some(certificate), Some(key)) => ServerTls::load(certificate, key),
        _ => ServerTls::load_or_generate(&tls::directory(&args.data)),
    }
}

fn collect_tokens(args: &Args) -> Result<Vec<String>> {
    let mut tokens: Vec<String> =
        args.tokens.iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();

    if let Some(path) = &args.token_file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the token file {}", path.display()))?;
        for line in text.lines() {
            let token = line.split('#').next().unwrap_or("").trim();
            if !token.is_empty() {
                tokens.push(token.to_string());
            }
        }
    }

    tokens.sort();
    tokens.dedup();
    Ok(tokens)
}

/// Resolves on Ctrl-C, or on SIGTERM so that `systemctl stop` and `docker stop`
/// end the process cleanly rather than by timeout.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => tracing::warn!(%error, "could not listen for SIGTERM"),
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("received Ctrl-C, shutting down"),
        _ = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
}
