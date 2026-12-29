# Changelog

All notable changes to EasyBackup are documented in this file, one line each.
The section of a version becomes the notes of its GitHub release.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- A website with documentation, [easybackup.easysys.io](https://easybackup.easysys.io), kept in `docs/` and published with `deploy.sh`. Reading it sends nothing to GitHub or anybody else.

### Fixed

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

[Unreleased]: https://github.com/easysysio/EasyBackup/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/easysysio/EasyBackup/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/easysysio/EasyBackup/compare/v0.1.0...v0.1.2
[0.1.0]: https://github.com/easysysio/EasyBackup/releases/tag/v0.1.0
