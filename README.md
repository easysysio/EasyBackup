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
- **Deduplicated and resumable.** Re-running a backup after an interruption
  re-uploads only what is genuinely missing.
- **Restore anywhere.** Manifests store portable paths, so a backup taken on
  Linux restores on macOS or Windows.
- **Three ways in.** A command line client, a desktop app, and a web interface
  the server itself serves — the CLI and the desktop app share one engine.
- **No database, no daemon on the client.** The server keeps everything in one
  directory you can copy, snapshot, or replicate.

## Contents

| Crate | Binary | What it is |
| --- | --- | --- |
| `crates/easybackup-core` | — | Chunking, manifests, the HTTP protocol, and the backup/restore engines |
| `crates/easybackup-server` | `easybackup-server` | The storage server and its web interface |
| `crates/easybackup-cli` | `easybackup` | The command line client |
| `crates/easybackup-gui` | `easybackup-gui` | The desktop client |

```
   client machines                          server
 ┌──────────────────┐
 │ easybackup (CLI) │──┐
 └──────────────────┘  │   HTTP + bearer token   ┌───────────────────────┐
 ┌──────────────────┐  ├────────────────────────►│ easybackup-server     │
 │ easybackup-gui   │──┘   chunks + manifests    │  objects/  (chunks)   │
 └──────────────────┘                            │  repos/    (snapshots)│
                                                 └───────────────────────┘
```

## Quick start

Build everything:

```bash
cargo build --release
```

### 1. Start the server

Generate an access token, then run the server with it:

```bash
./target/release/easybackup-server --new-token
```

```bash
./target/release/easybackup-server --data /var/lib/easybackup --token <token>
```

It listens on `0.0.0.0:8787` by default, and serves its web interface there.
To run it without any token — only sensible on a trusted network — pass
`--allow-anonymous`; to serve the API without the web interface, pass `--no-web`.

With Docker instead:

```bash
docker compose -f deploy/docker-compose.yml up -d
```

### 2. Point a client at it

```bash
easybackup config set --server http://backup.lan:8787 --token <token> --repo laptop
```

Settings land in a config file (`easybackup config path` prints where), and the
token is written with owner-only permissions. `EASYBACKUP_SERVER`,
`EASYBACKUP_TOKEN` and `EASYBACKUP_REPO` override the file, and the `--server`,
`--token` and `--repo` flags override both.

### 3. Back up

```bash
easybackup backup ~/Documents --exclude '*.tmp' --tag daily
```

```
snapshot 20260826T195933Z-24a77c3262 stored in laptop
  1204 files, 96 directories, 3 symlinks
  4.1 GiB of data in 4820 chunks (4102 unique)
  uploaded 118.7 MiB — 4.0 GiB saved (97.2%)
```

### 4. Restore

```bash
easybackup snapshots
easybackup ls latest --long
easybackup restore latest --target ~/restored
```

Restore never overwrites an existing file unless you pass `--force`.

## Command line

```
easybackup config set|show|path    Store the server address, token and repository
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
collection spares any chunk written in the last hour, so it is safe to run while
another machine is mid-backup.

## Web interface

Open the server's address in a browser: `http://backup.lan:8787`. Paste an
access token once and it stays in that browser.

The page has three tabs: **Overview** (storage totals and garbage collection),
**Repositories**, and **Snapshots** (browse a snapshot's contents, filter it,
download individual files, forget a snapshot). Downloading a file asks the
server to reassemble it from its chunks, so nothing needs to be installed on the
machine you are sitting at.

It is deliberately a viewer and a restorer, not a backup client: a web page
cannot read the filesystem it would need to back up. Use the CLI or the desktop
app for that, and for restoring a whole tree.

The interface is built into the server binary — no separate files to deploy, no
CDN, no network access beyond the server itself. `--no-web` turns it off.

## Desktop app

```bash
cargo run --release -p easybackup-gui
```

The window has four tabs: **Back up** (pick a folder, set excludes, watch
progress), **Snapshots** (browse snapshots and their contents, forget one),
**Restore** (choose a target folder and an optional filter), and **Server**
(totals and garbage collection). It reads and writes the same config file as the
CLI, so configuring either one configures both.

## Storage layout

Everything the server owns lives under one directory:

```
<data>/objects/<first two hex digits>/<hash>   chunk contents, BLAKE3-addressed
<data>/repos/<repo>/snapshots/<id>.json        full manifests
<data>/repos/<repo>/index/<id>.json            summaries, for fast listings
<data>/tmp/                                    staging for atomic writes
```

Backing up the server itself means copying that directory. Chunk files are
immutable and named after their contents, so an interrupted copy or an
rsync-style replica converges.

## Protocol

Clients talk plain HTTP with a bearer token; see [docs/protocol.md](docs/protocol.md)
for the endpoints, the manifest schema and what a third-party client has to do.

## Security

- **The web interface** keeps its token in the browser's `localStorage` and
  sends it as a bearer token, the same way the CLI does. On a shared computer,
  use "Sign out" — or `--no-web`.
- **Transport.** The server speaks HTTP, not HTTPS. Run it behind a reverse
  proxy that terminates TLS, or keep it on a private network or VPN. Tokens are
  sent in a header, so plain HTTP over the open internet would expose them.
- **Tokens.** Any valid token can read and write every repository — tokens
  separate "who may talk to this server" from the outside world, not one client
  from another. Give each machine its own token so you can revoke one of them.
- **Shared storage.** Every repository draws on one pool of chunks, which is
  what makes deduplication work across machines. It also means a client can
  discover whether a particular chunk is already stored.
- **At rest.** Chunks are stored as-is. There is no client-side encryption yet,
  so anyone who can read the data directory can read the backups. Use an
  encrypted filesystem underneath if that matters.
- **Restores.** Manifest paths are validated before anything is written, so a
  hostile or corrupted manifest cannot escape the restore target.

## Platforms

Linux, macOS and Windows, on x86-64 and arm64. The CI workflow runs the full
test suite on all three operating systems. Releases ship the server and CLI for
every target and the GUI for the desktop ones:

| Target | Server + CLI | GUI |
| --- | --- | --- |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | yes | yes |
| `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | yes (static) | no |
| `x86_64-apple-darwin`, `aarch64-apple-darwin` | yes | yes |
| `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` | yes | yes |

Platform differences are handled rather than ignored: Unix permission bits and
symlinks are stored and reapplied, Windows restores what it can and reports what
it cannot, and manifest paths are always `/`-separated.

Cross-compiling the client from macOS to musl needs a musl C toolchain (`ring`,
via rustls, builds C code). The release workflow builds each target on a matching
runner instead.

## Development

```bash
cargo test --workspace     # unit tests plus the end-to-end suite
cargo clippy --workspace --all-targets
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
  in advance. The CLI and the desktop app do verify each chunk as they download
  it, so corruption surfaces during a restore — the worst moment to learn about
  it. Downloads through the web interface are not verified client-side.
- **No off-site copy, no replication.** Copying the data directory somewhere
  else is your job (it is safe to copy: chunk files are immutable).

**Access control**

- **One token, full access.** Any valid token can read, write and delete in
  every repository, and can run garbage collection. There are no users, roles
  or per-repository scopes. Separate tokens exist so you can revoke one machine,
  not so you can limit one.
- **Repositories share one object store.** Deduplication spans every
  repository, so two machines backing up the same file store it once — and a
  client can tell whether a given chunk already exists on the server.
- **No TLS, no rate limits, no quotas, no audit log.** Terminate TLS in a
  reverse proxy and put the server on a network you trust.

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

- **No scheduler and no agent.** Nothing runs in the background on a client;
  drive `easybackup backup` from cron, a systemd timer or launchd. There are
  examples in [deploy/](deploy).
- **No local index.** Every run re-reads and re-hashes every file, so a backup
  of a large tree is I/O-bound even when nothing changed. Unchanged data is not
  uploaded — but it is read.
- **Sequential.** One file, one chunk, one connection at a time. There is no
  parallel hashing or uploading, and no bandwidth limit.
- **Excludes only.** `backup` takes `--exclude`; there is no include-only mode
  and no ignore file. (`ls` and `restore` do take `--include`.)

**Managing snapshots**

- **No retention policies.** `forget` deletes one snapshot at a time; there is
  no "keep the last 7 daily, 4 weekly".
- **No repository deletion or renaming**, and no way to move a snapshot between
  repositories.
- **No diff between snapshots**, and no mount or FUSE view of one.

**The web interface**

- **It cannot create backups.** A web page cannot read the filesystem it would
  need to back up; that is what the CLI and desktop app are for.
- **One file at a time.** There is no folder download, no zip of a whole
  snapshot, and no way to restore a tree with its permissions and timestamps
  from the browser.

## License

MIT — see [LICENSE](LICENSE).
