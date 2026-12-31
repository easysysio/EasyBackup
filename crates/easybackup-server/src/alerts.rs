//! Tells administrators by email when something needs them.
//!
//! What is wrong is worked out afresh every few minutes. What was sent about it
//! is remembered, so that each problem makes one email, and another one a week
//! later if it is still there.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use easybackup_core::protocol::ClientInfo;
use easybackup_core::util::{format_bytes, hostname, write_private};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::auth::Auth;
use crate::mail::Mailer;
use crate::store::Store;

const FIRST_WAIT: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// After an email, so that many problems at once do not make many of them.
const REST: Duration = Duration::from_secs(60 * 60);
/// After one that could not be sent.
const RETRY: Duration = Duration::from_secs(15 * 60);

/// Machines try again at least every hour, so those that could not reach a
/// server that was off get this long before they are called late.
const SETTLED: Duration = Duration::from_secs(90 * 60);

const REMIND_AFTER: SignedDuration = SignedDuration::from_hours(7 * 24);
/// A problem that comes back sooner than this never went away.
const GONE_AFTER: SignedDuration = SignedDuration::from_hours(36);

/// A job that worked after one or two more attempts is not worth an email.
const FAILED_TIMES: u32 = 3;
const MAX_LISTED: usize = 50;
const MAX_NAMED: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    /// The same for as long as it is the same problem.
    key: String,
    /// Fits in the subject of an email.
    title: String,
    text: String,
    /// False if it may be over: that is no reason for an email.
    certain: bool,
}

/// What was sent about a problem, as it is stored.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Sent {
    at: Timestamp,
    seen: Timestamp,
}

type Memory = BTreeMap<String, Sent>;

/// Looks for problems, and sends an email about new ones.
pub struct Alerts {
    store: Arc<Store>,
    auth: Arc<Auth>,
    mail: Arc<Mailer>,
    memory: Memory,
}

impl Alerts {
    pub fn new(store: Arc<Store>, auth: Arc<Auth>, mail: Arc<Mailer>) -> Self {
        let mut alerts = Self { store, auth, mail, memory: Memory::new() };
        // Without it, problems are only sent once more.
        let json = std::fs::read(alerts.path()).unwrap_or_default();
        alerts.memory = serde_json::from_slice(&json).unwrap_or_default();
        alerts
    }

    fn path(&self) -> PathBuf {
        self.store.root().join("alerts.json")
    }

    /// `up` is for how long the server has been running. Returns how long to
    /// wait before the next look.
    pub fn look(&mut self, now: Timestamp, up: Duration) -> Duration {
        if !self.mail.is_set() {
            // Whoever sets one wants to know everything.
            if !self.memory.is_empty() {
                self.memory.clear();
                self.remember();
            }
            return LOOK_EVERY;
        }
        let problems = self.problems(up);
        let news = news(&mut self.memory, &problems, now);
        if news.is_empty() {
            self.remember();
            return LOOK_EVERY;
        }
        let (subject, text) = compose(&news, &hostname());
        if let Err(error) = self.mail.send(&subject, text) {
            tracing::error!(%error, "could not send an alert");
            return RETRY;
        }
        tracing::info!(problems = news.len(), "sent an alert");
        for problem in news {
            self.memory.insert(problem.key.clone(), Sent { at: now, seen: now });
        }
        self.remember();
        REST
    }

    /// Goes on with what is in memory if that fails: a full disk is one of the
    /// things to tell.
    fn remember(&self) {
        let json = serde_json::to_vec(&self.memory).unwrap_or_default();
        let path = self.path();
        if std::fs::read(&path).unwrap_or_else(|_| b"{}".to_vec()) == json {
            return;
        }
        if let Err(error) = write_private(&path, &json) {
            tracing::warn!(path = %path.display(), %error, "could not note which alerts were sent");
        }
    }

    fn problems(&self, up: Duration) -> Vec<Problem> {
        let mut problems = Vec::new();
        problems.extend(self.disk());
        problems.extend(self.damage());
        problems.extend(self.check());
        problems.extend(self.failed_jobs());
        if up >= SETTLED {
            problems.extend(self.late());
        }
        problems
    }

    fn disk(&self) -> Option<Problem> {
        let space = self.store.disk_space().filter(|space| space.low)?;
        Some(Problem {
            key: "disk".into(),
            title: "the server's disk is almost full".into(),
            text: format!(
                "The server's disk is almost full: {} of {} are free. Backups fail once it is \
                 full. Keep fewer old backups, or add space.",
                format_bytes(space.free_bytes),
                format_bytes(space.total_bytes)
            ),
            certain: true,
        })
    }

    fn damage(&self) -> Vec<Problem> {
        let mut repos: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let damaged = self.store.damaged_snapshots().unwrap_or_default();
        let repairable: BTreeSet<&str> =
            damaged.iter().filter(|s| s.files.is_some()).map(|s| s.repo.as_str()).collect();
        for snapshot in damaged.iter() {
            let taken = snapshot.created_at.as_deref().map_or(snapshot.id.clone(), local_time);
            let what = match (snapshot.files, &snapshot.example) {
                (Some(1), Some(path)) => path.clone(),
                (Some(files), Some(path)) => format!("{files} files, such as {path}"),
                _ => "all of it, as its list of files is damaged. The server frees no space until you \
                      forget it on the web page"
                    .into(),
            };
            repos.entry(&snapshot.repo).or_default().push(format!("{taken}: {what}"));
        }
        let describe = |(repo, snapshots): (&str, Vec<String>)| {
            // Nothing brings back a list of files.
            let hope = if repairable.contains(repo) {
                "If the machine still has the same files, its next backup stores their damaged \
                 data again. "
            } else {
                ""
            };
            Problem {
                key: format!("damage {repo}"),
                title: format!("stored backups of {repo} are damaged"),
                text: format!(
                    "Backups of {repo} are damaged on the server's disk, and cannot be restored \
                     in full:\n{}\n  {hope}Check the server's disk.",
                    list(&snapshots)
                ),
                certain: true,
            }
        };
        repos.into_iter().map(describe).collect()
    }

    fn check(&self) -> Option<Problem> {
        let problem = self.store.check().info().problem?;
        Some(Problem {
            key: "check".into(),
            title: "the check of stored data cannot go on".into(),
            text: format!("The check of stored data cannot go on: {problem}"),
            certain: true,
        })
    }

    fn failed_jobs(&self) -> Vec<Problem> {
        let failures = self.store.history().latest(2, true, |_| true).failures;
        let mut problems: Vec<Problem> = Vec::new();
        for failure in failures.into_iter().filter(|failure| failure.times >= FAILED_TIMES) {
            // Newest first, so the first is what is wrong now.
            let key = format!("job {} {}", failure.repo, failure.job);
            if problems.iter().any(|known| known.key == key) {
                continue;
            }
            let last = self.store.last_backup(&failure.repo).ok().flatten();
            let since = failure.at.parse::<Timestamp>().ok();
            problems.push(Problem {
                title: format!("a backup job of {} keeps failing", failure.repo),
                text: format!(
                    "The job {} of {} failed {} times, the last time on {}: {}",
                    one_line(&failure.job),
                    failure.repo,
                    failure.times,
                    local_time(&failure.at),
                    one_line(&failure.error)
                ),
                certain: last < since,
                key,
            });
        }
        problems
    }

    fn late(&self) -> Vec<Problem> {
        let clients = self.auth.clients().map_err(|error| error.to_string());
        let clients = clients.and_then(|mut clients| {
            crate::api::note_last_backups(&self.store, &mut clients)
                .map_err(|error| error.to_string())?;
            Ok(clients)
        });
        let clients = clients.unwrap_or_else(|error| {
            tracing::error!(error, "cannot tell which machines are late");
            Vec::new()
        });
        clients.iter().filter(|client| client.late).map(describe_late).collect()
    }
}

fn describe_late(client: &ClientInfo) -> Problem {
    let name = &client.name;
    let last = client.last_backup.as_deref();
    let since = last.map_or_else(
        || format!("since it was added on {}", local_time(&client.created_at)),
        |last| format!("since {}", local_time(last)),
    );
    Problem {
        // After a backup, being late is news again.
        key: format!("late {name} {}", last.unwrap_or(&client.created_at)),
        title: format!("{name} has stopped backing up"),
        text: format!("{name} has made no backup {since}."),
        certain: true,
    }
}

/// The problems to send an email about. Forgets those that are gone.
fn news<'a>(memory: &mut Memory, problems: &'a [Problem], now: Timestamp) -> Vec<&'a Problem> {
    for problem in problems {
        if let Some(sent) = memory.get_mut(&problem.key) {
            sent.seen = now;
        }
    }
    memory.retain(|_, sent| now.duration_since(sent.seen) < GONE_AFTER);
    let is_news = |problem: &&Problem| {
        let sent = memory.get(&problem.key);
        problem.certain && sent.is_none_or(|sent| now.duration_since(sent.at) >= REMIND_AFTER)
    };
    problems.iter().filter(is_news).collect()
}

fn compose(problems: &[&Problem], host: &str) -> (String, String) {
    let subject = match problems {
        [problem] => format!("EasyBackup: {}", problem.title),
        _ => format!("EasyBackup: {} problems with your backups", problems.len()),
    };
    let mut text = String::new();
    for problem in problems.iter().take(MAX_LISTED) {
        text.push_str(&format!("- {}\n\n", problem.text));
    }
    if problems.len() > MAX_LISTED {
        text.push_str(&format!("- And {} more.\n\n", problems.len() - MAX_LISTED));
    }
    text.push_str(&format!(
        "You can see more on the web page of this EasyBackup server, {host}. It writes again in a \
         week if this goes on.\n"
    ));
    (subject, text)
}

fn list(items: &[String]) -> String {
    let mut lines: Vec<String> =
        items.iter().take(MAX_NAMED).map(|item| format!("  - {}", one_line(item))).collect();
    if items.len() > MAX_NAMED {
        lines.push(format!("  - and {} more", items.len() - MAX_NAMED));
    }
    lines.join("\n")
}

/// Names and errors come from machines, and must not look like another entry.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn local_time(time: &str) -> String {
    time.parse::<Timestamp>().map_or_else(
        |_| time.to_string(),
        |time| time.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string(),
    )
}

/// Looks for problems for as long as the process lives.
pub fn keep_looking(mut alerts: Alerts) {
    std::thread::spawn(move || {
        let started = Instant::now();
        // The store finds out what is damaged first.
        std::thread::sleep(FIRST_WAIT);
        loop {
            std::thread::sleep(alerts.look(Timestamp::now(), started.elapsed()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(key: &str) -> Problem {
        let (key, text) = (key.to_string(), format!("about {key}"));
        Problem { title: key.clone(), key, text, certain: true }
    }

    /// One look, whose email arrives. Returns what was in it.
    fn look(memory: &mut Memory, problems: &[Problem], hour: i64) -> Vec<String> {
        let now = Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hour);
        let sent: Vec<String> =
            news(memory, problems, now).iter().map(|problem| problem.key.clone()).collect();
        for key in &sent {
            memory.insert(key.clone(), Sent { at: now, seen: now });
        }
        sent
    }

    #[test]
    fn each_problem_makes_one_email_and_one_more_a_week() {
        let mut memory = Memory::new();
        let (disk, late) = (problem("disk"), problem("late"));
        assert_eq!(look(&mut memory, std::slice::from_ref(&disk), 0), ["disk"]);
        let both = [disk, late];
        assert_eq!(look(&mut memory, &both, 1), ["late"]);
        for hour in 2..168 {
            assert!(look(&mut memory, &both, hour).is_empty(), "hour {hour}");
        }
        assert_eq!(look(&mut memory, &both, 168), ["disk"]);
    }

    #[test]
    fn a_problem_that_comes_and_goes_is_one() {
        let mut memory = Memory::new();
        let disk = [problem("disk")];
        assert_eq!(look(&mut memory, &disk, 0), ["disk"]);
        assert!(look(&mut memory, &[], 24).is_empty());
        assert!(look(&mut memory, &disk, 25).is_empty());
        assert!(look(&mut memory, &[], 61).is_empty());
        assert_eq!(look(&mut memory, &disk, 62), ["disk"]);
    }

    #[test]
    fn what_may_be_over_is_no_news_but_not_forgotten() {
        let mut memory = Memory::new();
        let maybe = [Problem { certain: false, ..problem("job") }];
        assert!(look(&mut memory, &maybe, 0).is_empty());
        assert_eq!(look(&mut memory, &[problem("job")], 1), ["job"]);
        for hour in 2..50 {
            assert!(look(&mut memory, &maybe, hour).is_empty());
        }
        assert!(look(&mut memory, &[problem("job")], 50).is_empty());
    }

    #[test]
    fn one_entry_cannot_look_like_two() {
        let (one, two) = (problem("disk"), problem("late"));
        let (subject, _) = compose(&[&one], "nas");
        assert_eq!(subject, "EasyBackup: disk");
        let (subject, text) = compose(&[&one, &two], "nas");
        assert_eq!(subject, "EasyBackup: 2 problems with your backups");
        assert!(text.contains("- about disk\n\n- about late\n\n") && text.contains("nas"));
        assert_eq!(one_line("no\r\n- space\tleft\u{7}"), "no - space left");
    }
}
