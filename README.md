# EasyBackup

Back up files from any machine to one central server, and restore them from a
desktop window or the command line.

EasyBackup is a client/server backup tool written in Rust. Files are split into
content-defined chunks, addressed by their BLAKE3 hash, and only chunks the
server does not already hold are uploaded — so the second backup of a large
directory usually transfers almost nothing, and a file that moves or is copied
costs no extra space.

- **One server, many machines.** Each machine backs up into a named repository
  on a shared server.
- **Scheduled on every client.** Each machine lists the directories it backs up
  and when; a background agent does the rest on Linux, macOS and Windows.
- **Encrypted in transit.** The server speaks HTTPS out of the box, and clients
  refuse to send anything to a server they have not been told to trust.
- **Deduplicated and resumable.** Re-running a backup after an interruption
  re-uploads only what is genuinely missing.
- **Restore anywhere.** Manifests store portable paths, so a backup taken on
  Linux restores on macOS or Windows.
- **One client.** `easybackup` is a command line program on every system. On
  Windows and macOS, starting it without a command opens a window that works
  with the same settings. The server has a web interface of its own.
- **No database.** The server keeps everything in one
  directory you can copy, snapshot, or replicate.

## Contents

| Crate | Binary | What it is |
| --- | --- | --- |
| `crates/easybackup-core` | — | Chunking, manifests, the HTTP protocol, and the backup/restore engines |
| `crates/easybackup-server` | `easybackup-server` | The storage server and its web interface |
| `crates/easybackup` | `easybackup` | The client |
| `crates/easybackup-gui` | — | The client's window, on Windows and macOS |

```
   client machines                          server
 ┌──────────────────┐                            ┌───────────────────────┐
 │ easybackup       │   HTTPS + bearer token     │ easybackup-server     │
 │ (commands, agent,├───────────────────────────►│  objects/  (chunks)   │
 │ window)          │   chunks + manifests       │  repos/    (snapshots)│
 └──────────────────┘                            └───────────────────────┘
```

## Quick start

The client comes from the [package repository](#installing-the-client). The
server has no package yet: take `easybackup-server` out of the archive for your
system on the [releases page](https://github.com/easysysio/EasyBackup/releases),
or use Docker. Or build both, which is what the commands below assume:

```bash
cargo build --release
```

### 1. Start the server

```bash
./target/release/easybackup-server --data /var/lib/easybackup
```

Then open `https://localhost:8787`, or the server's own address from another
computer. The first time, the page asks you to create the administrator account,
`admin`, and choose its password; add everybody else afterwards under **Users**.

Do this right away: until the account exists, anybody who can reach the server
can create it. To have it in place before the server starts, create it on the
command line instead:

```bash
./target/release/easybackup-server --data /var/lib/easybackup user add admin
```

It listens on `0.0.0.0:8787` by default, and serves its web interface there.
The first start generates a certificate and prints its **fingerprint**, which is
what clients use to recognise this server. To see it again:

```bash
./target/release/easybackup-server --data /var/lib/easybackup --fingerprint
```

If you have a certificate from a public authority, pass `--tls-cert` and
`--tls-key` (PEM) instead and clients need no fingerprint; restart the server
after renewing it. Behind a reverse proxy that adds TLS, use `--no-tls`.

To run it without any sign-in — only sensible on a trusted network — pass
`--allow-anonymous`; to serve the API without the web interface, pass `--no-web`.

With Docker instead:

```bash
docker compose -f deploy/docker-compose.yml up -d
```

### 2. Register a client

[Install the client](#installing-the-client) on the machine you want to back up.
If you built it yourself, put it where root can run it and nobody else can
replace it:

```bash
sudo mkdir -p /usr/local/bin && sudo install -m 0755 target/release/easybackup /usr/local/bin/
```

Then:

```bash
sudo easybackup register https://backup.lan:8787
```

It shows the fingerprint of the server's certificate — compare it with the one
the server printed — and asks for your name and password on the server. The
password is used once and not kept: the server hands out a token that is good
for this machine's repository only, and the client saves it in
`/etc/easybackup/config.json`, readable by root only. On Windows, use an
administrator's terminal and no `sudo`; the file is
`C:\ProgramData\EasyBackup\config.json`.

The machine and its repository are named after the host; `--name` and `--repo`
choose something else. For scripted installs there are `--user`,
`--password-stdin` and `--fingerprint`. On Windows and macOS you can do all of
this in [the window](#the-window) instead.

From then on every `easybackup` command on the machine uses that file, and needs
`sudo`. A machine without one uses a file per user (`easybackup config path`
prints which); `--config` picks another. `EASYBACKUP_SERVER`,
`EASYBACKUP_TOKEN`, `EASYBACKUP_FINGERPRINT` and `EASYBACKUP_REPO` override the
file, and the `--server`, `--token` and `--repo` flags override both.

To hand out a token without typing a password on the machine, add it under
**Clients** on the web page, or with `easybackup-server --data … client add
laptop`, and store the token with `easybackup config set`.

If the server's certificate ever changes, clients stop and say so rather than
carry on. `easybackup trust` accepts the new one.

### 3. Choose what to back up

Each directory is a job, which runs on a schedule or only when you start it:

```bash
sudo easybackup job add documents /home/me/Documents --schedule "daily 02:00" --exclude '*.tmp'
```

```bash
sudo easybackup job add photos /home/me/Photos --schedule manual
```

### 4. Start it

By hand — one job, or without a name all of them:

```bash
sudo easybackup job run documents
```

On schedule, by installing the agent:

```bash
sudo easybackup agent install
```

`sudo easybackup job list` shows when each job last ran and runs next. See
[Scheduled backups](#scheduled-backups) for the details. To back something up
once without making it a job:

```bash
sudo easybackup backup /etc --tag before-upgrade
```

```
snapshot 20260826T195933Z-24a77c3262 stored in laptop
  1204 files, 96 directories, 3 symlinks
  4.1 GiB of data in 4820 chunks (4102 unique)
  uploaded 118.7 MiB — 4.0 GiB saved (97.2%)
```

### 5. Restore

```bash
sudo easybackup snapshots
sudo easybackup ls latest --long
sudo easybackup restore latest --target ~/restored
```

Restore never overwrites an existing file unless you pass `--force`.

## Scheduled backups

A **job** is a directory (or file), a schedule and optional excludes. Jobs live in
the client's config file, so each machine decides what it backs up:

| Schedule | Runs |
| --- | --- |
| `hourly`, `every 30m`, `every 6h`, `every 2d` | That long after the previous run started |
| `daily 02:00` | Every day at that local time |
| `weekdays 18:00` | Monday to Friday |
| `weekly sun 03:00`, `weekly mon,thu 02:00` | On those days |
| `manual` | Only when you start it with `job run` |

The **agent** runs them. `easybackup agent install` registers it with systemd,
launchd or the Windows Task Scheduler, which only keep it running — the schedule
is the agent's own, so it behaves the same everywhere:

- The first backup starts as soon as the agent sees a new job, unless it is
  `manual`.
- A run missed because the machine was off or asleep happens when it is back.
- A failed run is retried after 5 minutes, then at growing intervals up to an
  hour. `job list` shows the error.
- Jobs run one at a time, and changes to the config apply within seconds.

With the machine-wide config file in `/etc/easybackup`, the agent runs as root
(SYSTEM on Windows) from boot. With a user's own config file it runs as that
user, while they are logged in.

Notes per system:

- **Linux** needs systemd for `agent install`. A user's agent stops at logout
  unless you run `loginctl enable-linger`. With another init system, have it run
  `easybackup agent run`.
- **macOS** protects Documents, Desktop and similar folders: give the
  `easybackup` program Full Disk Access in System Settings, or those jobs fail.
- **Windows** opens a console window for a moment when the agent starts.

If you would rather use cron or your own timer, `easybackup backup` is all it
takes; [deploy/](deploy) has a systemd timer example.

## Command line

```
easybackup register <server>       Add this machine, with a name and password
easybackup config set|show|path    Store the server address, token and repository
easybackup trust                   Check and remember the server's certificate
easybackup job add|list|set        Directories to back up
easybackup job run [name]          Start one now, or all of them
easybackup job pause|resume|remove
easybackup agent install|status    The background agent that runs the jobs
easybackup agent uninstall|run
easybackup status                  What the server reports about itself
easybackup repos                   Repositories on the server
easybackup backup <path>           Back up a file or directory
easybackup snapshots               List snapshots
easybackup ls <id|latest>          List what is inside a snapshot
easybackup restore <id|latest>     Restore into a directory
easybackup verify <id|latest>      Check every chunk is still on the server
easybackup forget <id|latest>      Delete a snapshot
easybackup gc                      Delete chunks no snapshot references
```

Useful flags:

| Flag | Applies to | Meaning |
| --- | --- | --- |
| `--exclude <glob>` | `backup` | Skip matching paths; repeatable |
| `--tag <name>` | `backup` | Label the snapshot; repeatable |
| `--dry-run` | `backup` | Measure the tree without uploading |
| `--include <glob>` | `ls`, `restore` | Only act on matching paths |
| `--force` | `restore` | Replace files that already exist |
| `--json` | `backup`, `snapshots`, `ls` | Machine-readable output |
| `--yes` | anything that asks | Skip the confirmation prompt |

Globs support `?`, `*` within a path segment and `**` across segments. A pattern
with no `/` matches file names at any depth, so `--exclude node_modules` works
the way it does in `.gitignore`.

`forget` removes the snapshot; the space comes back on the next `gc`. Garbage
collection spares any chunk a backup used in the last day, so it is safe to run
while another machine is mid-backup.

## People and machines

| | Signs in with | Can do |
| --- | --- | --- |
| **Administrator** — a person | name and password, on the web page | Everything, on every machine: browse, download, delete snapshots, collect garbage, manage users and clients |
| **User** — a person | name and password, on the web page | Add machines, browse and download *their* backups, and revoke them. Other people's machines do not exist for them |
| **Client** — a machine | its own token, kept in its config file | Back up to and restore from *one* repository. It cannot delete anything or see other repositories |

So malware on a client can add backups, but cannot destroy the ones already
there. Losing a machine means revoking one client; nothing else changes.

A machine belongs to whoever registered it, and so do its backups, even after it
is revoked. Nobody can register a machine under a name whose backups are not
theirs. An administrator can hand a machine to somebody else with the **Owner**
list under **Clients**; do that for machines from before there were owners, which
only administrators see. When somebody's account is removed, their machines are
back to being seen by administrators only.

The first account is always an administrator, and the last one cannot be removed.
Administrators add people under **Users** on the web page, and choose there
whether each is an administrator too. The same can be done on the server itself,
which is also the way back in if the administrator's password is lost:

```
easybackup-server user add|password|remove|list      People (add --admin for administrators)
easybackup-server client add|remove|list             Machines (add --owner for whose it is)
```

Pass these the same `--data` directory the server uses. They work while it is
running, and take effect at once. Several machines can share a repository: add
each as its own client with the same `--repo`.

Deleting snapshots is done on the web page, so `easybackup forget` and
`easybackup gc` are refused with a client's token. For scripts that need them,
start the server with a full-access token (`--new-token` prints one; `--token`,
`--token-file` or `EASYBACKUP_TOKENS` set it) and never put it on a machine that
only needs to back up.

## Web interface

Open the server's address in a browser: `https://backup.lan:8787`, and
sign in with your name and password. A session ends after two hours without use,
or twelve in all. With the generated certificate
the browser warns that it does not know the server; compare the SHA-256
fingerprint in its certificate details before continuing.

The page has these tabs: **Overview** (storage totals and garbage collection),
**Repositories**, **Snapshots** (browse a snapshot's contents, filter it,
download individual files, forget a snapshot), **Clients** (add and revoke
machines, and see when each was last heard from), and **Users** (add and remove
people, reset passwords). Only administrators see **Users**, the server's totals
and what deletes snapshots; everybody else sees their own machines. Downloading a
file asks the server to reassemble it from its chunks, so nothing needs to be
installed on the machine you are sitting at.

It is deliberately a viewer and a restorer, not a backup client: a web page
cannot read the filesystem it would need to back up. Use the client for that,
and for restoring a whole tree.

The interface is built into the server binary — no separate files to deploy, no
CDN, no network access beyond the server itself. `--no-web` turns it off.

## The window

On Windows and macOS, start the client without a command:

```bash
easybackup
```

Other systems have the commands only; there, and over SSH, this prints the help.

The window works with the same machine-wide settings as `sudo easybackup`, so
what you register, add or change in one shows up in the other. Those settings
belong to an administrator, so the window first asks you to **Unlock** them, and
the system asks for an administrator's password. The window itself keeps your own
rights: a helper process with administrator rights reads and writes the settings,
runs the jobs and turns the schedule on or off, and ends with the window. **Back
up** and **Restore** act as you, on files you can read and write.

If you registered with a config file of your own before there was a machine-wide
one, the window keeps using that, and `--config` picks another.

There are five tabs: **Back up** (pick a folder, set excludes, watch
progress), **Schedule** (choose folders and times, and turn the schedule on),
**Snapshots** (browse snapshots and their contents, forget one),
**Restore** (choose a target folder and an optional filter), and **Server**
(totals and garbage collection).

## Storage layout

Everything the server owns lives under one directory:

```
<data>/objects/<first two hex digits>/<hash>   chunk contents, BLAKE3-addressed
<data>/repos/<repo>/snapshots/<id>.json        full manifests
<data>/repos/<repo>/index/<id>.json            summaries, for fast listings
<data>/tmp/                                    staging for atomic writes
<data>/tls/                                    generated certificate and private key
<data>/auth/credentials.json                   users and clients, as hashes
```

Backing up the server itself means copying that directory. Chunk files are
immutable and named after their contents, so an interrupted copy or an
rsync-style replica converges.

## Protocol

Clients talk HTTPS with a bearer token; see [docs/protocol.md](docs/protocol.md)
for the endpoints, the manifest schema and what a third-party client has to do.

## Security

- **Passwords** are stored as Argon2id hashes. After 10 failed sign-ins an
  address has to wait up to 15 minutes. Behind a reverse proxy everybody shares
  the proxy's address, so rate-limit there instead.
- **Web sessions** use a cookie that scripts cannot read and other sites cannot
  use. Signing out, changing the password or removing the user ends them.
- **Transport.** TLS 1.2 or 1.3. A client accepts either a publicly signed
  certificate for the server's name, or exactly the one whose fingerprint you
  confirmed — checked before the token is sent. Plain `http://` is refused
  except to the same machine, unless you `config set --allow-http true`.
- **The server's private key** is in `<data>/tls/`, readable by its owner only.
  Copies of the data directory contain it, so protect them the same way.
- **Tokens** are random, stored only as hashes, and limited to one repository.
  Registering a machine sends the password over the same checked connection, and
  leaves only the token behind.
- **Shared storage.** Every repository draws on one pool of chunks, which is
  what makes deduplication work across machines. It also means a client that
  knows a chunk's hash can tell whether it is stored, and fetch it. Knowing the
  hash takes having had the contents, or a snapshot that lists it.
- **At rest.** Chunks are stored as-is. There is no client-side encryption yet,
  so anyone who can read the data directory can read the backups. Use an
  encrypted filesystem underneath if that matters.
- **Restores.** Manifest paths are validated before anything is written, so a
  hostile or corrupted manifest cannot escape the restore target.

## Installing the client

Packages and installers are published, signed, at
[repo.easysys.io/easybackup](https://repo.easysys.io/easybackup/stable/). Your
package manager picks the right processor, and brings later versions along with
the system's other updates.

**Debian / Ubuntu / 64-bit Raspberry Pi OS**

```bash
curl -fsSL https://repo.easysys.io/easybackup/stable/debian/key.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/easysys.gpg
echo "deb [signed-by=/usr/share/keyrings/easysys.gpg] https://repo.easysys.io/easybackup/stable/debian ./" \
  | sudo tee /etc/apt/sources.list.d/easybackup.list
sudo apt update && sudo apt install easybackup
```

**RHEL / Fedora**

```bash
sudo tee /etc/yum.repos.d/easybackup.repo >/dev/null <<'EOF'
[easybackup]
name=EasyBackup
baseurl=https://repo.easysys.io/easybackup/stable/redhat
enabled=1
gpgcheck=1
gpgkey=https://repo.easysys.io/easybackup/stable/redhat/key.gpg
EOF
sudo dnf install easybackup
```

**openSUSE / SLES**

```bash
sudo zypper addrepo -fg https://repo.easysys.io/easybackup/stable/redhat easybackup
sudo zypper install easybackup
```

**macOS and Windows**

Download the newest installer for
[macOS](https://repo.easysys.io/easybackup/stable/macos/) or
[Windows](https://repo.easysys.io/easybackup/stable/windows/) and open it. To
upgrade, install the newer one over it. `SHA256SUMS` beside it lists its
checksum, signed with the key in `key.gpg`.

The same files are on the
[releases page](https://github.com/easysysio/EasyBackup/releases). Then
[register the machine](#2-register-a-client).

### What gets installed

The installers put `easybackup` on the PATH, keep the settings and a running
agent across upgrades, and make sure that only an administrator can change the
program the agent runs as root.

| System | File | Installs |
| --- | --- | --- |
| 64-bit Windows 10 and later | `EasyBackup-<version>-windows-setup.exe` | Start menu entry and command |
| macOS 11 and later | `EasyBackup-<version>-macos.pkg` | EasyBackup in Applications and the command; Apple silicon and Intel in one |
| Debian, Ubuntu, 64-bit Raspberry Pi OS | `easybackup_<version>-1_<arch>.deb` | The command; amd64, arm64 |
| Fedora, RHEL, openSUSE | `easybackup-<version>-1.<arch>.rpm` | The command; x86_64, aarch64 |

The macOS and Windows installers are not signed with a certificate from Apple or
Microsoft, so both systems warn about an unknown developer. On macOS, allow it under System Settings →
Privacy & Security; on Windows, choose **More info**, then **Run anyway**.

To remove the client, use the package manager or, on Windows, the list of
installed apps. Settings are kept, except by `apt purge`. On macOS:

```bash
sudo easybackup --system agent uninstall
sudo rm -rf /Applications/EasyBackup.app /usr/local/bin/easybackup
sudo pkgutil --forget io.easysys.easybackup
```

### Making a release

The release workflow builds all of them, and installs and tries each on a real
machine before anything is published. It runs when a tag such as `v0.1.0` is
pushed, or by hand from the Actions page. The notes of a release are its section
in [CHANGELOG.md](CHANGELOG.md), which has to be there before the tag is pushed.
The `github2repo.sh` script of the EasyBackup-repo project then copies the
release to the package repository.

To build them yourself, see the scripts in `packaging/`;
`packaging/macos/build.sh` needs only a Mac and Rust.

## Platforms

Linux, macOS and Windows, on 64-bit processors. The CI workflow runs the full
test suite on all three operating systems. Releases ship the server and the client,
which has a window on Windows and macOS:

| System | Processor | Window |
| --- | --- | --- |
| Linux | 64-bit Intel/AMD (`x86_64`) and 64-bit ARM (`aarch64`); static, so any distribution | no |
| macOS | Apple silicon and Intel | yes |
| Windows | 64-bit Intel/AMD; Windows 11 on ARM runs it too | yes |

More will follow once these have proven themselves. The code is not tied to them,
so other systems that Rust supports can be tried by building from source.

Platform differences are handled rather than ignored: Unix permission bits and
symlinks are stored and reapplied, Windows restores what it can and reports what
it cannot, and manifest paths are always `/`-separated.

Cross-compiling the client from macOS to musl needs a musl C toolchain (`ring`,
via rustls, builds C code). The release workflow builds each target on a matching
runner instead.

## Development

```bash
cargo test --workspace     # unit tests plus the end-to-end suite
cargo clippy --workspace --all-targets -- -D warnings
cargo audit                # known vulnerabilities in the dependencies
cargo fmt --all
```

`crates/easybackup-server/tests/end_to_end.rs` starts a real server on a real
socket and drives it with the real client: backup, restore, deduplication,
filters, authentication and path-traversal defences.

## What EasyBackup does not do

Nothing below is a bug — it is scope. Read it before you rely on this for
anything you cannot afford to lose.

**Protecting the data**

- **No client-side encryption.** Chunks reach the server as plain bytes and are
  stored that way. Anyone who can read the data directory can read your files.
  Put an encrypted filesystem underneath if that matters.
- **No compression.** A gigabyte of logs costs a gigabyte, minus whatever
  deduplication saves.
- **No scrub.** `verify` checks that every chunk a snapshot needs is *present*,
  not that it still hashes correctly, so bit rot on the server is not detected
  in advance. The client does verify each chunk as it downloads
  it, so corruption surfaces during a restore — the worst moment to learn about
  it. Downloads through the web interface are not verified client-side.
- **No off-site copy, no replication.** Copying the data directory somewhere
  else is your job (it is safe to copy: chunk files are immutable).

**Access control**

- **A machine has one owner.** It cannot be shared between two people, short of
  making both administrators, who see everything.
- **Names are shared.** Machine names are unique on the server, so somebody who
  picks one that is taken learns that it exists, and nothing else.
- **Passwords are the only factor.** No two-factor or single sign-on.
- **A client can still add.** It cannot delete, but a hacked one can fill the
  disk or store worthless snapshots beside the good ones.
- **Repositories share one object store.** Deduplication spans every
  repository, so two machines backing up the same file store it once — and a
  client can tell whether a given chunk already exists on the server.
- **No quotas, and no audit log** beyond the server's ordinary log, which does
  record sign-ins, deletions, and users and clients being added or removed.

**What a snapshot records**

- **Permissions and modification time only.** Ownership (uid/gid), ACLs,
  extended attributes, Windows ACLs, creation times and flags are not stored,
  and a restore does not reinstate them.
- **Hard links become separate files** on restore (their contents still
  deduplicate), and **sparse files are stored and restored expanded**.
- **Sockets, FIFOs and device nodes are skipped**, since they have no portable
  meaning in a restore.
- **No filesystem snapshotting** — no VSS, LVM or APFS snapshots. A file that
  changes while it is being read can be captured half-old and half-new. Back up
  trees that are at rest, or quiesce the application first. Live databases need
  a dump, not this.

**Running backups**

- **Nothing is managed centrally.** Schedules are set on each client. The server
  does not know what a client is supposed to back up, and does not tell anyone
  when one goes quiet.
- **No notifications.** A failing job shows up in `job list`, the window
  and the agent's log, but nobody gets an email.
- **No local index.** Every run re-reads and re-hashes every file, so a backup
  of a large tree is I/O-bound even when nothing changed. Unchanged data is not
  uploaded — but it is read.
- **Sequential.** One file, one chunk, one connection at a time. There is no
  parallel hashing or uploading, and no bandwidth limit.
- **Excludes only.** `backup` takes `--exclude`; there is no include-only mode
  and no ignore file. (`ls` and `restore` do take `--include`.)

**Managing snapshots**

- **No retention policies.** `forget` deletes one snapshot at a time; there is
  no "keep the last 7 daily, 4 weekly". Scheduled jobs therefore add snapshots
  forever. Unchanged data costs nothing extra, but changed and deleted files are
  kept until you forget the snapshots that hold them.
- **No repository deletion or renaming**, and no way to move a snapshot between
  repositories.
- **No diff between snapshots**, and no mount or FUSE view of one.

**The web interface**

- **It cannot create backups.** A web page cannot read the filesystem it would
  need to back up; that is what the client is for.
- **One file at a time.** There is no folder download, no zip of a whole
  snapshot, and no way to restore a tree with its permissions and timestamps
  from the browser.

## License

MIT — see [LICENSE](LICENSE).
