//! Small helpers shared by the client, the server and the interfaces.

use std::sync::atomic::{AtomicU64, Ordering};

/// Name of this machine, recorded in every snapshot.
pub fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// A name for this machine that the server accepts for a client and for its
/// repository: the host name, without its domain and unusual characters.
pub fn machine_name() -> String {
    client_name_from(&hostname())
}

fn client_name_from(hostname: &str) -> String {
    let short = hostname.split('.').next().unwrap_or_default();
    let name: String = short
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' })
        .take(64)
        .collect();
    let name = name.trim_matches('-');
    if name.is_empty() { "machine".into() } else { name.to_string() }
}

/// Current time as an RFC 3339 timestamp in UTC.
pub fn now_rfc3339() -> String {
    jiff::Timestamp::now().to_string()
}

/// Modification time in whole seconds since the Unix epoch.
pub fn unix_mtime(metadata: &std::fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(delta) => Some(delta.as_secs() as i64),
        // Timestamps before 1970 are rare but legal.
        Err(err) => Some(-(err.duration().as_secs() as i64)),
    }
}

/// A sortable, collision-resistant snapshot id: `YYYYMMDDTHHMMSSZ-<random>`.
pub fn new_snapshot_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let now = jiff::Timestamp::now();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{}-{}-{}", now.as_nanosecond(), std::process::id(), counter);
    let suffix = &blake3::hash(seed.as_bytes()).to_hex()[..10];
    let stamp = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    format!("{stamp}-{suffix}")
}

/// Replaces a file in one step, readable by its owner only.
///
/// The agent re-reads files the CLI and the desktop app write, so none of them
/// may ever see half of one.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}-{counter}.tmp", std::process::id()));
    let temp = path.with_file_name(name);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options.open(&temp).and_then(|mut file| {
        file.write_all(data)?;
        file.sync_all()
    });
    written.and_then(|()| std::fs::rename(&temp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// A program to run behind the scenes. Without this, each one would open a
/// console window for a moment when the client itself has none.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Human-readable byte counts, e.g. `1.4 GiB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

/// Renders an RFC 3339 timestamp in the viewer's local time zone.
/// Returns the input unchanged if it cannot be parsed.
pub fn format_local_time(rfc3339: &str) -> String {
    match rfc3339.parse::<jiff::Timestamp>() {
        Ok(timestamp) => {
            timestamp.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string()
        }
        Err(_) => rfc3339.to_string(),
    }
}

/// Renders a Unix timestamp in the viewer's local time zone.
pub fn format_unix_time(seconds: i64) -> String {
    match jiff::Timestamp::from_second(seconds) {
        Ok(timestamp) => {
            timestamp.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string()
        }
        Err(_) => seconds.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_become_client_names() {
        assert_eq!(client_name_from("Yarivs-Mac-mini.local"), "Yarivs-Mac-mini");
        assert_eq!(client_name_from("web1.example.com"), "web1");
        assert_eq!(client_name_from("Zoë's PC"), "Zo--s-PC");
        for odd in ["", ".local", "---", "日本"] {
            assert_eq!(client_name_from(odd), "machine", "{odd}");
        }
        assert!(crate::manifest::validate_repo_name(&client_name_from(&"x".repeat(99))).is_ok());
    }

    #[test]
    fn byte_counts_are_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn snapshot_ids_are_unique_and_sortable() {
        let ids: Vec<String> = (0..64).map(|_| new_snapshot_id()).collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.iter().all(|id| id.len() == 27 && id.contains('-')), "{ids:?}");
    }

    #[test]
    fn timestamps_round_trip() {
        let now = now_rfc3339();
        assert!(now.parse::<jiff::Timestamp>().is_ok(), "{now}");
        assert_ne!(format_local_time(&now), now);
        assert_eq!(format_local_time("not a time"), "not a time");
    }

    #[test]
    fn unix_times_are_rendered_locally() {
        assert_eq!(format_unix_time(0).len(), "2026-01-01 00:00".len());
        // Far outside the representable range, so the raw value comes back.
        assert_eq!(format_unix_time(i64::MAX), i64::MAX.to_string());
    }
}
