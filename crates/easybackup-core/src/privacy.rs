//! Folders that macOS keeps even from root, until somebody allows a program to
//! read them under Full Disk Access. No program can switch that on by itself.
//!
//! What counts is the program that macOS holds responsible for a process, so
//! the agent, the window and a command in a terminal can each get a different
//! answer. Other systems have nothing like it, and are never blocked.

use std::path::{Component, Path};

/// What to do about it, as part of an error message.
pub const HINT: &str = "macOS protects it. Allow EasyBackup under System Settings > Privacy & \
    Security > Full Disk Access, then restart the Mac. For a command in a terminal, allow the \
    terminal too";

/// Readable for everybody as far as ordinary permissions go, and not worth a
/// prompt to macOS: it simply refuses without Full Disk Access.
const PROBE: &str = "/Library/Application Support/com.apple.TCC";

const EPERM: i32 = 1;

/// The advice, if this is why reading something failed. Ordinary permissions
/// fail with another number, `EACCES`.
pub fn hint(error: &std::io::Error) -> Option<&'static str> {
    (cfg!(target_os = "macos") && error.raw_os_error() == Some(EPERM)).then_some(HINT)
}

/// Whether macOS keeps protected folders from this process. `None` if there is
/// no telling.
pub fn is_blocked() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return Some(false);
    }
    match std::fs::read_dir(PROBE) {
        Ok(_) => Some(false),
        Err(error) if error.raw_os_error() == Some(EPERM) => Some(true),
        Err(_) => None,
    }
}

/// [`is_blocked`] for a process that this one starts now. macOS may stick to
/// what it decided for a process that was running before the switch was turned.
pub fn is_blocked_afresh() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return Some(false);
    }
    let output = std::process::Command::new("/bin/ls").arg(PROBE).output().ok()?;
    if output.status.success() {
        return Some(false);
    }
    String::from_utf8_lossy(&output.stderr).contains("Operation not permitted").then_some(true)
}

/// Whether a backup of `path` would run into folders that macOS protects.
/// Judged by its name alone, as looking at a network disk could take for ever.
pub fn is_protected(path: &Path) -> bool {
    const IN_HOME: [&str; 5] = ["Desktop", "Documents", "Downloads", "Library", "Pictures"];
    let names: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    match names.strip_prefix(&["system", "volumes", "data"]).unwrap_or(&names) {
        // These contain protected folders.
        [] | ["users"] | ["users", _] | ["library"] | ["system"] | ["system", "volumes"] => true,
        ["users", _, folder, ..] => IN_HOME.iter().any(|name| name.eq_ignore_ascii_case(folder)),
        // Removable and network disks.
        ["volumes", ..] => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_that_macos_protects_come_with_advice() {
        let advice = |number| hint(&std::io::Error::from_raw_os_error(number));
        assert_eq!(advice(1).is_some(), cfg!(target_os = "macos"));
        assert!(advice(13).is_none(), "an ordinary permission");
    }

    #[test]
    fn protected_folders_are_known_by_name() {
        for path in [
            "/",
            "/Users",
            "/Users/me",
            "/Users/me/Downloads",
            "/Users/me/documents/work/2026",
            "/System/Volumes/Data/Users/me/Desktop",
            "/Volumes/Photos",
        ] {
            assert!(is_protected(Path::new(path)), "{path}");
        }
        for path in ["/Users/me/Code", "/etc", "/opt/Documents", "/Users/me/Downloads-old"] {
            assert!(!is_protected(Path::new(path)), "{path}");
        }
    }

    /// Whether this process has the access is up to the machine that runs it,
    /// but one that starts now has to get the same answer.
    #[test]
    fn both_ways_of_asking_agree() {
        assert_eq!(is_blocked(), is_blocked_afresh());
        assert!(cfg!(target_os = "macos") || is_blocked() == Some(false));
    }
}
