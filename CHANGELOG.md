# Changelog

All notable changes to EasyBackup are documented in this file, one line each.
The section of a version becomes the notes of its GitHub release.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.6] — 2026-12-31

### Added

- On a Mac, EasyBackup notices when macOS blocks it from folders such as Downloads, takes you to the setting that allows it, and restarts scheduled backups once it is allowed.
- The last page of the Mac installer explains Full Disk Access.
- The server reads all stored data once a month, slowly, to find what its disk has damaged while a machine may still have the same data. **Overview** shows when it last finished.
- **Overview** names the backups that cannot be restored in full, with the files.
- The list of files of each new backup has a checksum, so a damaged name, folder or date is noticed too.
- Email alerts when a machine stops backing up, a job keeps failing, a stored backup is damaged, or the disk is almost full. Set them up under **Overview → Email alerts**.
- **Overview** shows the free space on the server's disk, and warns when it runs low.

### Changed

- When macOS protects a folder such as Downloads, the error says to allow EasyBackup under Full Disk Access.

## [0.1.5] — 2026-12-31

### Added

- Graphs under **Overview**: backups and failed jobs each day, new data each day, the storage of each repository, and the storage saved. For the last 7, 30 or 90 days, and for everybody's own machines.
- Machines tell the server when a job fails, also afterwards if it was away. The web page lists these jobs with the error. This needs the new version on both.

### Changed

- A push no longer waits for one of GitHub's Macs: the code for the Mac is checked on Linux, and the tests run on a Mac when a release is built.
- The Mac programs are built on an Intel Mac, for both kinds of processor, as GitHub is often short of the others.

## [0.1.4] — 2026-12-29

### Added

- A website with documentation, [easybackup.easysys.io](https://easybackup.easysys.io), kept in `docs/` and published with `deploy.sh`. Reading it sends nothing to GitHub or anybody else.
- The window can leave files out of every backup of the computer, apart from those left out of a single one.

### Security

- Restoring no longer follows links out of the folder it restores into, whether they were there before or are part of the backup.
- Restored files can be read by nobody else until they are complete, and setuid and setgid bits are not put back.
- A server that has backups but no accounts no longer lets the first visitor create the administrator.
- On Windows, only administrators can change the machine-wide settings, even if somebody else created their folder first.
- On Windows, the program is always installed where only administrators can change it.
- `easybackup trust --yes` no longer accepts a certificate that nobody compared; scripts pass `--fingerprint`.
- `agent install` also warns when other users can change a folder that the program is in, not only the program itself.

### Changed

- A backup of an empty folder fails, because that usually means a disk that is not mounted.
- Restoring with `--include` and the name of a folder restores everything in it, and so does the filter on the web page.
- `easybackup restore` fails if anything could not be restored, and the window says what is missing.
- `job list`, the window and the web page say more: files that were left out, and the name of a file that is backed up on its own.
- `easybackup job run` and `agent install` refuse `--server`, `--token` and `--repo`, which they used to ignore.
- The server cleans up unused data every day, also without a rule for old backups.
- The server refuses to start if another one uses the same data.

### Fixed

- Replacing a file during a restore no longer deletes it before the stored one has arrived.
- Rules for old backups treat single files from the same folder as separate backups. They could delete all but one.
- Backing up a single file that cannot be read fails, instead of storing an empty backup.
- Backups that take longer than a day no longer lose data to the server's cleanup.
- A big backup on a slow connection no longer gives up after five minutes, and is not stored twice when an answer is lost.
- One damaged piece of new data on the server no longer stops all backups, and data on bad disk sectors is replaced by the next backup.
- The window no longer overwrites settings that were changed elsewhere, such as a new token or patterns to leave out.
- The window keeps the result of a backup or restore on screen, and no longer calls a dry run stored.
- The Windows programs run without Microsoft's Visual C++ runtime.
- The agent does not repeat a backup every few seconds when the machine's own disk is full, and one job with a wrong schedule no longer stops the others.
- Backups on Linux skip `/proc`, `/sys` and the like, and do not hang on pipes.
- Following symbolic links stops at links that lead back to a folder they are in.
- The web page keeps working for administrators when the rules for old backups cannot be read.
- The command that the web page shows for a new machine works on the machine-wide settings.
- Installing the server package restarts a server that was running already, and installing it again after removing it starts it.
- Cancelling an upgrade on Windows starts the agent again.
- The server can create accounts and its certificate in a directory that it may write to but does not own, such as a network share.
- A client that is refused while it is still sending, for example because its token was revoked, is told why. It could see a broken connection instead, and keep trying for minutes.

## [0.1.3] — 2026-12-29

### Added

- The web page warns about machines that stopped backing up: after two days, or as many as administrators choose for each.
- Old backups can be deleted automatically: keep the last ones of so many days, weeks and months, for all machines or for one.
- The server compresses new data. Administrators choose between best for speed, balanced and best for size.
- The web page shows how many backups are kept of each machine, and says how many a new rule would delete before it applies.

### Security

- The build uses the exact code of each GitHub action that was checked, rather than whatever its version tag points to.

### Changed

- Do not go back to an older server after this one has stored backups: it cannot restore compressed ones. Updating again brings them back.
- Cleaned up the web page and the build scripts where SonarQube suggested it.
- SonarQube analyses every push to `main`.

### Fixed

- On the web page, confirming right after cancelling something else could do nothing.

## [0.1.2] — 2026-12-28

Includes everything meant for 0.1.1, which was never released.

### Security

- Updated `rustls` to 0.23.49 (RUSTSEC-2026-0285, RUSTSEC-2026-0346, RUSTSEC-2026-0348, RUSTSEC-2026-0349).
- Updated `rustls-webpki` to 0.103.17 (RUSTSEC-2026-0382).
- Updated `webpki-roots` to 1.0.12 (RUSTSEC-2026-0381).
- Updated `serde_json` to 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659).
- Updated `cookie` to 0.18.4 (RUSTSEC-2026-0594).
- Updated `time` to 0.3.55 (RUSTSEC-2026-0009).
- Updated `url` to 2.5.9 (RUSTSEC-2026-0592).
- Updated `rustix` to 1.1.7 (RUSTSEC-2026-0486) and `tokio` to 1.55.1 (RUSTSEC-2026-0386).

### Added

- Packages for the server, `easybackup-server`, as `.deb` and `.rpm` for x86_64 and arm64.
- Installing the server package starts it as a service, under an account of its own.
- `easybackup verify` has the server read the data, and finds what is damaged as well as what is missing.
- A backup or restore waits up to 5 minutes for a server that restarts, instead of failing within a second.
- `cargo audit` runs on every push and every week, and a release is only built when it passes.
- Release notes, with a line for each change.
- The README explains how to install from the package repository at repo.easysys.io.

### Changed

- The server makes sure that new data is on the disk before a backup counts as done; a first backup of many small files takes longer.
- The service keeps its data directory, `/var/lib/easybackup`, readable by itself and root only.
- The README covers installing and using EasyBackup, and no longer how to build it.
- `cargo clippy` runs on Linux, macOS and Windows on every push, and must pass on Linux before a release is built.
- Each push and each release needs one Mac at GitHub instead of three, as there are often none free.
- Replaced withdrawn versions of `clipboard-win`, `pin-project-lite` and `serde`.

### Fixed

- A chunk damaged on the server's disk was never replaced, so later backups of the same file could not be restored either.
- A power cut on the server could leave empty chunks that looked stored.
- Cleanup could delete the data of a snapshot whose index entry was lost; such a snapshot was also missing from the lists.
- A full disk on the server is reported as such, instead of as an internal error.
- Installing the client no longer prints `Unit easybackup-agent.service not found`.
- Uninstalling on Windows could leave the program behind while its service was still stopping.

## [0.1.0] — 2026-12-27

The first release.

### Added

- Backups to a central server, which stores data that several files or machines have in common only once.
- One client, `easybackup`: commands on every system, and a window on Windows and macOS.
- Restoring whole snapshots or single files, from the command line, the window or the web page.
- Folders to back up by hand or on a schedule, run by a background service.
- HTTPS out of the box, with a certificate that each client confirms once by its fingerprint.
- Registering a machine with a user name and password; it gets a token of its own.
- User accounts: administrators see every machine, everybody else only their own.
- Tokens that can back up and restore one machine, but cannot delete anything.
- A web page for browsing backups, downloading files, and managing users and machines.
- Installers for 64-bit Windows, macOS (Apple silicon and Intel) and Linux (`.deb` and `.rpm`, x86_64 and arm64).

[Unreleased]: https://github.com/easysysio/EasyBackup/compare/v0.1.6...HEAD
[0.1.6]: https://github.com/easysysio/EasyBackup/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/easysysio/EasyBackup/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/easysysio/EasyBackup/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/easysysio/EasyBackup/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/easysysio/EasyBackup/compare/v0.1.0...v0.1.2
[0.1.0]: https://github.com/easysysio/EasyBackup/releases/tag/v0.1.0
