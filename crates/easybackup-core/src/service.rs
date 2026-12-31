//! Keeping the agent running, using whatever the operating system provides:
//! systemd on Linux, launchd on macOS, the Task Scheduler on Windows.
//!
//! In every case the service only keeps the agent *alive*. When to back up is
//! the agent's own decision, so schedules work identically everywhere.

use std::path::{Path, PathBuf};

use crate::config::ClientConfig;
use crate::error::{Error, IoContext, Result};

const LAUNCHD_LABEL: &str = "io.easysys.easybackup.agent";

/// Whose files the agent backs up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Runs as the current user, while they are logged in.
    User,
    /// Runs as root or SYSTEM from boot. Installing it needs an administrator.
    System,
}

impl Scope {
    /// The machine-wide config file goes with the machine-wide service.
    pub fn for_config(config: &Path) -> Self {
        if config == ClientConfig::system_path() { Scope::System } else { Scope::User }
    }
}

#[derive(Debug, Clone)]
pub struct Service {
    /// The `easybackup` client.
    pub program: PathBuf,
    pub config: PathBuf,
    pub scope: Scope,
}

impl Service {
    /// A service that runs this very program.
    pub fn new(config: &Path, scope: Scope) -> Result<Self> {
        let program = std::env::current_exe()
            .map_err(|e| Error::io("could not find this program's own location", e))?;
        // Not the link it may have been started through: whoever can change that
        // link would choose what runs from then on.
        #[cfg(unix)]
        let program = program.canonicalize().unwrap_or(program);
        let config =
            std::path::absolute(config).path_context("resolve the config file path", config)?;
        Ok(Self { program, config, scope })
    }

    fn arguments(&self) -> Vec<String> {
        let mut arguments = vec![
            "--config".to_string(),
            self.config.display().to_string(),
            "agent".into(),
            "run".into(),
        ];
        // systemd collects standard error itself; the others would discard it.
        if !cfg!(target_os = "linux") {
            arguments.push("--background".into());
        }
        arguments
    }

    /// Whether root would be running a program that somebody else can swap for
    /// another. Only known on Unix.
    pub fn is_replaceable(&self) -> bool {
        #[cfg(unix)]
        {
            self.scope == Scope::System && !self.program.ancestors().all(only_root_changes)
        }
        #[cfg(not(unix))]
        false
    }

    /// Installs the service and starts it, replacing an earlier installation.
    pub fn install(&self) -> Result<()> {
        platform::install(self)
    }

    /// Starts an installed service again.
    pub fn restart(scope: Scope) -> Result<()> {
        platform::restart(scope)
    }

    pub fn uninstall(scope: Scope) -> Result<()> {
        platform::uninstall(scope)
    }

    pub fn is_installed(scope: Scope) -> bool {
        platform::is_installed(scope)
    }
}

/// Whether nobody but root can replace this file or what is in this directory.
#[cfg(unix)]
fn only_root_changes(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    const STICKY: u32 = 0o1000;
    /// macOS lets this group, its administrators, change /Applications.
    const ADMIN_GROUP: u32 = 80;
    std::fs::metadata(path).is_ok_and(|metadata| {
        let mode = metadata.mode();
        let trusted_group = cfg!(target_os = "macos") && metadata.gid() == ADMIN_GROUP;
        let group_writes = mode & 0o020 != 0 && !trusted_group;
        let others_write = mode & 0o002 != 0;
        metadata.uid() == 0 && (mode & STICKY != 0 || !(group_writes || others_write))
    })
}

// The definitions are plain text built on every platform, so that they can be
// tested on every platform.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn systemd_unit(service: &Service) -> String {
    let command: Vec<String> = std::iter::once(service.program.display().to_string())
        .chain(service.arguments())
        .map(|argument| systemd_quote(&argument))
        .collect();
    let target = match service.scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    };
    // A backup that was missed runs at once, and by then what it reads and where
    // it goes should be there. Only the system's services can wait for this.
    let after = match service.scope {
        Scope::User => "",
        Scope::System => {
            "Wants=network-online.target\nAfter=network-online.target local-fs.target remote-fs.target\n"
        }
    };
    format!(
        "[Unit]\n\
         Description=EasyBackup agent\n\
         Documentation=https://github.com/easysysio/EasyBackup\n\
         {after}\
         \n\
         [Service]\n\
         ExecStart={}\n\
         Restart=always\n\
         RestartSec=30\n\
         Nice=10\n\
         IOSchedulingClass=idle\n\
         \n\
         [Install]\n\
         WantedBy={target}\n",
        command.join(" ")
    )
}

fn systemd_quote(argument: &str) -> String {
    let escaped = argument
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$")
        .replace('\n', "\\n");
    format!("\"{escaped}\"")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn launchd_plist(service: &Service) -> String {
    let arguments: String = std::iter::once(service.program.display().to_string())
        .chain(service.arguments())
        .map(|argument| format!("    <string>{}</string>\n", xml_escape(&argument)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{arguments}  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>30</integer>
  <key>ProcessType</key>
  <string>Background</string>
  <key>LowPriorityIO</key>
  <true/>
</dict>
</plist>
"#
    )
}

/// `user` is `DOMAIN\name`; ignored for the system-wide task.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_task(service: &Service, user: &str) -> String {
    let user = xml_escape(user);
    let (trigger, principal) = match service.scope {
        Scope::User => (
            format!("<LogonTrigger><UserId>{user}</UserId></LogonTrigger>"),
            format!(
                "<UserId>{user}</UserId><LogonType>InteractiveToken</LogonType>\
                 <RunLevel>LeastPrivilege</RunLevel>"
            ),
        ),
        Scope::System => (
            "<BootTrigger></BootTrigger>".to_string(),
            "<UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel>".to_string(),
        ),
    };
    let arguments: Vec<String> =
        service.arguments().iter().map(|argument| windows_quote(argument)).collect();
    // The defaults would stop the task after three days, and whenever a laptop
    // is unplugged.
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Runs EasyBackup jobs on schedule</Description></RegistrationInfo>
  <Triggers>{trigger}</Triggers>
  <Principals><Principal id="Author">{principal}</Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure><Interval>PT1M</Interval><Count>999</Count></RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>{}</Command><Arguments>{}</Arguments></Exec>
  </Actions>
</Task>
"#,
        xml_escape(&service.program.display().to_string()),
        xml_escape(&arguments.join(" "))
    )
}

/// Windows paths cannot contain quotes, so only trailing backslashes, which
/// would escape the closing quote, need care.
fn windows_quote(argument: &str) -> String {
    let trailing = argument.len() - argument.trim_end_matches('\\').len();
    format!("\"{argument}{}\"", "\\".repeat(trailing))
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Runs a system tool, turning a failure into an error that quotes it.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
fn run(program: &str, arguments: &[&str]) -> Result<String> {
    let output = crate::util::background_command(program)
        .args(arguments)
        .output()
        .map_err(|e| Error::io(format!("could not run {program}"), e))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let mut detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if detail.is_empty() {
        detail = String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    Err(Error::other(format!("`{program} {}` failed: {detail}", arguments.join(" "))))
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn write_definition(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).path_context("create", parent)?;
    }
    std::fs::write(path, text).path_context("write", path)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    const SYSTEMD_UNIT: &str = "easybackup-agent.service";

    fn unit_path(scope: Scope) -> Result<PathBuf> {
        let dir = match scope {
            Scope::System => PathBuf::from("/etc/systemd/system"),
            Scope::User => std::env::var_os("XDG_CONFIG_HOME")
                .filter(|base| !base.is_empty())
                .map(PathBuf::from)
                .or_else(|| home().map(|home| home.join(".config")))
                .ok_or_else(|| Error::Config("cannot locate a home directory".into()))?
                .join("systemd/user"),
        };
        Ok(dir.join(SYSTEMD_UNIT))
    }

    fn systemctl(scope: Scope, arguments: &[&str]) -> Result<String> {
        let scope: &[&str] = if scope == Scope::User { &["--user"] } else { &[] };
        run("systemctl", &[scope, arguments].concat())
    }

    pub fn install(service: &Service) -> Result<()> {
        // Without systemd (Alpine, some containers) there is nothing to install into.
        systemctl(service.scope, &["--version"]).map_err(|_| {
            Error::other(
                "systemd is not available here; have your init system run `easybackup agent run`",
            )
        })?;
        write_definition(&unit_path(service.scope)?, &systemd_unit(service))?;
        systemctl(service.scope, &["daemon-reload"])?;
        systemctl(service.scope, &["enable", SYSTEMD_UNIT])?;
        systemctl(service.scope, &["restart", SYSTEMD_UNIT]).map(|_| ())
    }

    pub fn restart(scope: Scope) -> Result<()> {
        systemctl(scope, &["restart", SYSTEMD_UNIT]).map(|_| ())
    }

    pub fn uninstall(scope: Scope) -> Result<()> {
        let path = unit_path(scope)?;
        systemctl(scope, &["disable", "--now", SYSTEMD_UNIT])?;
        std::fs::remove_file(&path).path_context("remove", &path)?;
        systemctl(scope, &["daemon-reload"]).map(|_| ())
    }

    pub fn is_installed(scope: Scope) -> bool {
        unit_path(scope).is_ok_and(|path| path.exists())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    fn plist_path(scope: Scope) -> Result<PathBuf> {
        let library = match scope {
            Scope::System => PathBuf::from("/Library/LaunchDaemons"),
            Scope::User => home()
                .ok_or_else(|| Error::Config("cannot locate a home directory".into()))?
                .join("Library/LaunchAgents"),
        };
        Ok(library.join(format!("{LAUNCHD_LABEL}.plist")))
    }

    fn domain(scope: Scope) -> Result<String> {
        match scope {
            Scope::System => Ok("system".into()),
            Scope::User => Ok(format!("gui/{}", run("id", &["-u"])?)),
        }
    }

    pub fn install(service: &Service) -> Result<()> {
        let path = plist_path(service.scope)?;
        let domain = domain(service.scope)?;
        write_definition(&path, &launchd_plist(service))?;

        let _ = run("launchctl", &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")]);
        // The old agent takes a moment to go, and launchd refuses until it has.
        let mut attempts = 0;
        loop {
            match run("launchctl", &["bootstrap", &domain, &path.display().to_string()]) {
                Ok(_) => return Ok(()),
                Err(error) if attempts >= 10 => return Err(error),
                Err(_) => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
        }
    }

    pub fn restart(scope: Scope) -> Result<()> {
        let service = format!("{}/{LAUNCHD_LABEL}", domain(scope)?);
        run("launchctl", &["kickstart", "-k", &service]).map(|_| ())
    }

    pub fn uninstall(scope: Scope) -> Result<()> {
        let path = plist_path(scope)?;
        // Fails when it is not loaded, which is the state being asked for.
        let _ = run("launchctl", &["bootout", &format!("{}/{LAUNCHD_LABEL}", domain(scope)?)]);
        std::fs::remove_file(&path).path_context("remove", &path)
    }

    pub fn is_installed(scope: Scope) -> bool {
        plist_path(scope).is_ok_and(|path| path.exists())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    const WINDOWS_TASK: &str = "EasyBackup Agent";

    /// Tasks share one namespace, so each user's agent needs its own name.
    fn task_name(scope: Scope) -> String {
        match scope {
            Scope::System => WINDOWS_TASK.to_string(),
            Scope::User => {
                format!("{WINDOWS_TASK} ({})", std::env::var("USERNAME").unwrap_or_default())
            }
        }
    }

    pub fn install(service: &Service) -> Result<()> {
        let name = task_name(service.scope);
        // Not from `whoami`, which writes names in the console's old alphabet.
        let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            (Ok(domain), Ok(name)) => format!("{domain}\\{name}"),
            _ => run("whoami", &[])?,
        };
        let definition = service.config.with_extension("task.xml");
        // schtasks wants UTF-16 with a byte order mark, as it exports itself.
        let bytes: Vec<u8> = std::iter::once(0xFEFF)
            .chain(windows_task(service, &user).encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        std::fs::write(&definition, bytes).path_context("write", &definition)?;

        let _ = run("schtasks", &["/End", "/TN", &name]);
        let created = run(
            "schtasks",
            &["/Create", "/F", "/TN", &name, "/XML", &definition.display().to_string()],
        );
        let _ = std::fs::remove_file(&definition);
        created?;
        run("schtasks", &["/Run", "/TN", &name]).map(|_| ())
    }

    pub fn restart(scope: Scope) -> Result<()> {
        let name = task_name(scope);
        let _ = run("schtasks", &["/End", "/TN", &name]);
        run("schtasks", &["/Run", "/TN", &name]).map(|_| ())
    }

    pub fn uninstall(scope: Scope) -> Result<()> {
        let name = task_name(scope);
        let _ = run("schtasks", &["/End", "/TN", &name]);
        run("schtasks", &["/Delete", "/F", "/TN", &name]).map(|_| ())
    }

    pub fn is_installed(scope: Scope) -> bool {
        run("schtasks", &["/Query", "/TN", &task_name(scope)]).is_ok()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;

    fn unsupported<T>() -> Result<T> {
        Err(Error::other(
            "installing a service is not supported on this system; have its init system run \
             `easybackup agent run`",
        ))
    }

    pub fn install(_service: &Service) -> Result<()> {
        unsupported()
    }

    pub fn restart(_scope: Scope) -> Result<()> {
        unsupported()
    }

    pub fn uninstall(_scope: Scope) -> Result<()> {
        unsupported()
    }

    pub fn is_installed(_scope: Scope) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(program: &str, config: &str, scope: Scope) -> Service {
        Service { program: program.into(), config: config.into(), scope }
    }

    #[test]
    fn systemd_units_survive_awkward_paths() {
        let unit = systemd_unit(&service("/opt/my \"apps\"/100%/$x", "/c", Scope::User));
        assert!(
            unit.contains(r#"ExecStart="/opt/my \"apps\"/100%%/$$x" "--config" "/c""#),
            "{unit}"
        );
        assert!(unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("network-online"));
        let unit = systemd_unit(&service("/x", "/c", Scope::System));
        assert!(unit.contains("multi-user.target"));
        assert!(unit.contains("\nAfter=network-online.target"), "{unit}");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_others_can_replace_is_noticed() {
        let system = service("/bin/ls", "/c", Scope::System);
        assert!(!system.is_replaceable());
        // Whoever runs the tests owns this one, or the directory it is in.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("easybackup");
        std::fs::write(&program, b"").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(Service { program, ..system }.is_replaceable());
    }

    #[test]
    fn launchd_definitions_escape_paths() {
        let plist = launchd_plist(&service("/Apps/A&B/<x>", "/c", Scope::User));
        assert!(plist.contains("<string>/Apps/A&amp;B/&lt;x&gt;</string>"), "{plist}");
        #[cfg(target_os = "macos")]
        {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("agent.plist");
            std::fs::write(&path, plist).unwrap();
            run("plutil", &["-lint", &path.display().to_string()]).unwrap();
        }
    }

    #[test]
    fn windows_tasks_run_indefinitely_and_quote_paths() {
        let service =
            service(r"C:\Program Files\EasyBackup\easybackup.exe", r"C:\a b\c.json", Scope::User);
        let task = windows_task(&service, r"PC\Zoë & co");
        assert!(task.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(task.contains(r"<UserId>PC\Zoë &amp; co</UserId>"), "{task}");
        assert!(task.contains(r"&quot;C:\a b\c.json&quot;"), "{task}");
        assert_eq!(windows_quote(r"C:\dir\"), r#""C:\dir\\""#);
    }
}
