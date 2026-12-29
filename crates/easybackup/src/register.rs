//! `easybackup register`: adds this machine to a server with a name and password.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;
use easybackup_core::Client;
use easybackup_core::client::Trust;
use easybackup_core::config::{CONFIG_PATH_ENV, ClientConfig};
use easybackup_core::protocol::RegisterRequest;
use easybackup_core::tls::Fingerprint;
use easybackup_core::util::machine_name;

use crate::{Cli, confirm, probe_certificate};

#[derive(Debug, Args)]
pub struct RegisterArgs {
    /// Server address, e.g. https://backup.lan:8787
    #[arg(value_name = "SERVER")]
    address: Option<String>,

    /// Your user name on the server; asked for if left out
    #[arg(long, short)]
    user: Option<String>,

    /// Name for this machine [default: its host name]
    #[arg(long)]
    name: Option<String>,

    /// Expected fingerprint of the server's certificate; skips the question
    #[arg(long)]
    fingerprint: Option<Fingerprint>,

    /// Read the password from standard input instead of asking
    #[arg(long)]
    password_stdin: bool,
}

/// Registration is for the machine, so it goes into the machine-wide config
/// file unless another one is named.
fn target(cli: &Cli) -> Result<PathBuf> {
    match &cli.global.config {
        Some(path) => Ok(path.clone()),
        None if !cli.global.system && std::env::var_os(CONFIG_PATH_ENV).is_some() => {
            Ok(ClientConfig::path()?)
        }
        None => Ok(ClientConfig::system_path()),
    }
}

pub fn register(cli: &Cli, args: &RegisterArgs) -> Result<()> {
    let path = target(cli)?;
    // The token is only handed out once, so find out first whether it can be kept.
    ClientConfig::check_writable(&path)?;
    let mut config = ClientConfig::stored_at(&path)?;
    let address = args
        .address
        .clone()
        .or_else(|| cli.global.server.clone())
        .or(ClientConfig::load_at(&path)?.server)
        .context("which server? Try `easybackup register https://<server>:8787`")?;

    if config.token.is_some()
        && !confirm(
            &format!(
                "This machine already has a token for {}. Register it again and replace that?",
                config.server.as_deref().unwrap_or("a server")
            ),
            cli.global.yes,
        )?
    {
        println!("cancelled — nothing was changed");
        return Ok(());
    }

    let unpinned = Trust { fingerprint: None, allow_http: config.allow_http };
    let probe = Client::with_trust(&address, None, unpinned)?;
    config.set_server(probe.base_url());
    if let Some(expected) = args.fingerprint {
        config.fingerprint = Some(expected.to_string());
    }
    if config.fingerprint.is_none() {
        // The password goes to whoever holds this certificate, so `--yes` is
        // not enough to accept it.
        let (presented, publicly_trusted) = probe_certificate(&probe)?;
        if let Some(presented) = presented.filter(|_| !publicly_trusted) {
            println!("server       {}", probe.base_url());
            println!("fingerprint  {presented}");
            if !std::io::stdin().is_terminal() {
                bail!("pass --fingerprint to confirm the server's certificate");
            }
            println!("The server prints its fingerprint when it starts.");
            if !confirm("Is it the same?", false)? {
                println!("cancelled — nothing was changed");
                return Ok(());
            }
            config.fingerprint = Some(presented.to_string());
        }
    }

    let username = match &args.user {
        Some(user) => user.clone(),
        None => ask("User name: ")?,
    };
    let password = if args.password_stdin {
        read_line()?
    } else {
        rpassword::prompt_password(format!("Password for {username}: "))
            .context("could not ask for the password")?
    };

    config.token = None;
    let registered = config.client()?.register(&RegisterRequest {
        username,
        password,
        name: args.name.clone().unwrap_or_else(machine_name),
        repo: cli.global.repo.clone(),
    })?;

    let name = &registered.client.name;
    // Somebody may have changed the jobs while these questions were asked.
    let (server, fingerprint) = (config.server, config.fingerprint);
    let save = || -> easybackup_core::Result<ClientConfig> {
        let mut config = ClientConfig::stored_at(&path)?;
        config.server = server;
        config.fingerprint = fingerprint;
        config.use_registration(&registered);
        config.save_to(&path)?;
        Ok(config)
    };
    let config = save().with_context(|| {
        format!("{name} was added to the server, but its token could not be saved; revoke it under Clients and try again")
    })?;

    println!("registered as {name}; the token is in {}", path.display());
    if path == ClientConfig::system_path()
        && let Some(personal) = personal_settings()
    {
        let personal = personal.display();
        println!("the settings and jobs in {personal} are not used any more");
        println!(
            "If you installed an agent for them, it goes on until you remove it, as yourself:"
        );
        println!("  easybackup --config \"{personal}\" agent uninstall");
    }
    if config.jobs.is_empty() {
        let command = command_prefix(cli);
        println!("\nNext, choose what to back up, and when (or `manual`):");
        println!("  {command} job add documents <directory> --schedule \"daily 02:00\"");
        println!("Start it yourself:");
        println!("  {command} job run");
        println!("Or have it run on schedule:");
        println!("  {command} agent install");
    }
    Ok(())
}

/// The settings of whoever registers this machine, from before it had its own.
/// With `sudo`, that is somebody else than the current user.
fn personal_settings() -> Option<PathBuf> {
    let own = ClientConfig::personal_path().ok();
    let before_sudo = || {
        let user = std::env::var("SUDO_USER").ok()?;
        let accounts = std::fs::read_to_string("/etc/passwd").ok()?;
        let mut fields = accounts
            .lines()
            .map(|line| line.split(':'))
            .find(|fields| fields.clone().next() == Some(&user))?;
        Some(PathBuf::from(fields.nth(5)?).join(".config/easybackup/config.json"))
    };
    own.into_iter().chain(before_sudo()).find(|path| path.exists())
}

/// How to run further commands on the same config file.
fn command_prefix(cli: &Cli) -> String {
    match &cli.global.config {
        Some(path) => format!("easybackup --config \"{}\"", path.display()),
        None if cfg!(windows) || std::env::var_os(CONFIG_PATH_ENV).is_some() => "easybackup".into(),
        None => "sudo easybackup".into(),
    }
}

fn ask(question: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!("pass --user to say who is registering this machine");
    }
    print!("{question}");
    std::io::stdout().flush().ok();
    read_line().map(|answer| answer.trim().to_string())
}

fn read_line() -> Result<String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).context("could not read standard input")?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}
