//! Terminal output helpers: tables and a one-line progress display.

use std::io::{IsTerminal, Write};

use easybackup_core::util::format_bytes;

/// Prints a left-aligned table with a header row.
pub fn table(headers: &[&str], rows: &[Vec<String>]) {
    if rows.is_empty() {
        return;
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < widths.len() {
                widths[index] = widths[index].max(cell.chars().count());
            }
        }
    }

    let line = |cells: &[String]| {
        let rendered: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                if index + 1 == cells.len() {
                    cell.clone()
                } else {
                    format!("{cell:<width$}", width = widths[index])
                }
            })
            .collect();
        println!("{}", rendered.join("  "));
    };

    line(&headers.iter().map(|h| h.to_string()).collect::<Vec<_>>());
    for row in rows {
        line(row);
    }
}

/// Overwrites a single line while work is in progress, and leaves the terminal
/// tidy when it finishes. Silent when output is redirected or `--quiet` is set.
pub struct StatusLine {
    enabled: bool,
    width: usize,
}

impl StatusLine {
    pub fn new(quiet: bool) -> Self {
        Self { enabled: !quiet && std::io::stderr().is_terminal(), width: 0 }
    }

    pub fn set(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        let mut stderr = std::io::stderr();
        let padding = self.width.saturating_sub(text.chars().count());
        let _ = write!(stderr, "\r{text}{}", " ".repeat(padding));
        let _ = stderr.flush();
        self.width = text.chars().count();
    }

    /// Clears the line so ordinary output starts from a clean row.
    pub fn clear(&mut self) {
        if !self.enabled || self.width == 0 {
            return;
        }
        let mut stderr = std::io::stderr();
        let _ = write!(stderr, "\r{}\r", " ".repeat(self.width));
        let _ = stderr.flush();
        self.width = 0;
    }
}

impl Drop for StatusLine {
    fn drop(&mut self) {
        self.clear();
    }
}

/// `42%` style completion, guarding against a zero total.
pub fn percent(done: usize, total: usize) -> String {
    if total == 0 {
        return "  0%".to_string();
    }
    format!("{:3}%", done * 100 / total)
}

/// How much of the data did not have to be uploaded.
pub fn dedup_ratio(total_bytes: u64, uploaded_bytes: u64) -> String {
    if total_bytes == 0 {
        return "nothing to store".to_string();
    }
    let saved = total_bytes.saturating_sub(uploaded_bytes);
    format!("{} saved ({:.1}%)", format_bytes(saved), saved as f64 * 100.0 / total_bytes as f64)
}

/// Truncates a long path from the left so the interesting end stays visible.
pub fn shorten(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count - max.saturating_sub(1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_handle_an_empty_workload() {
        assert_eq!(percent(0, 0), "  0%");
        assert_eq!(percent(1, 4), " 25%");
        assert_eq!(percent(4, 4), "100%");
    }

    #[test]
    fn dedup_ratio_reports_savings() {
        assert_eq!(dedup_ratio(0, 0), "nothing to store");
        assert!(dedup_ratio(1000, 100).contains("90.0%"));
        assert!(dedup_ratio(1000, 1000).starts_with("0 B"));
    }

    #[test]
    fn long_paths_keep_their_tail() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("abcdefghij", 5), "…ghij");
    }
}
