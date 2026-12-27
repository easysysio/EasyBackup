//! Starting the helper through the system's administrator prompt.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use easybackup_core::Error;

/// Returns the process that shows the prompt. It fails if nobody agrees.
pub fn start_helper(port: u16, secret: &Path) -> Result<Child, Error> {
    let program = std::env::current_exe()
        .map_err(|e| Error::io("could not find this program's own location", e))?;
    command(&program, port, secret)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::io("could not ask for an administrator", e))
}

/// Paths are handed over as arguments and quoted by AppleScript itself, so
/// that nothing in them is ever taken for a command.
#[cfg(target_os = "macos")]
fn command(program: &Path, port: u16, secret: &Path) -> Command {
    const SCRIPT: &str = r#"on run argv
    do shell script (quoted form of item 1 of argv) & " --system helper " & (quoted form of item 2 of argv) & " " & (quoted form of item 3 of argv) with prompt "EasyBackup needs an administrator to use this Mac’s backup settings." with administrator privileges
end run"#;
    let mut command = Command::new("/usr/bin/osascript");
    command.args(["-e", SCRIPT, "--"]).arg(program).arg(port.to_string()).arg(secret);
    command
}

/// The values travel in the environment, so that PowerShell never parses them.
#[cfg(windows)]
fn command(program: &Path, port: u16, secret: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
        Start-Process -Verb RunAs -WindowStyle Hidden \
        -FilePath $env:EASYBACKUP_HELPER -ArgumentList $env:EASYBACKUP_HELPER_ARGUMENTS";

    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let powershell = Path::new(&root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let mut command = Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("EASYBACKUP_HELPER", program)
        // Windows paths cannot contain quotes.
        .env(
            "EASYBACKUP_HELPER_ARGUMENTS",
            format!("--system helper {port} \"{}\"", secret.display()),
        )
        .creation_flags(CREATE_NO_WINDOW);
    command
}
