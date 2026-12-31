# The EasyBackup protocol

Version 1.

Clients talk to the server over HTTPS (HTTP/1.1) with JSON bodies, except for
chunk contents, which are sent as raw bytes. Everything is idempotent apart from
creating and deleting snapshots, so a client that loses its connection can retry
without thinking hard.

## Authentication

Every endpoint except `GET /v1/info`, `/v1/session`, `/v1/setup` and `/v1/register` requires credentials,
unless the server was deliberately started without any. Machines send a token:

```
Authorization: Bearer <token>
```

- A **client token** belongs to one machine and one repository. It can use the
  repository's routes except `DELETE`, and the chunk routes. `/v1/repos` and
  `/v1/snapshots` list only that repository.
- A **full-access token**, configured when the server starts, can do everything.

Browsers `POST /v1/session` with `{"username": "…", "password": "…"}` and get an
`HttpOnly` cookie. Requests other than `GET` that rely on the cookie must also
carry an `X-EasyBackup` header with any value, which other web sites cannot add.
`DELETE /v1/session` signs out. Too many failed attempts answer `429`.

People are administrators, who may use everything, or ordinary users, who may use
the repositories they own: those of the clients they added. `/v1/repos`,
`/v1/snapshots` and `/v1/clients` list only these, other people's repositories
answer `403`, and adding a client to one answers `409`. Accounts and owners are
managed by administrators signed in with a password; a full-access token is
refused there.

`GET /v1/whoami` tells a caller what it is: `{"kind": "client", "name": "laptop",
"repo": "laptop", "admin": false}`; `kind` is `client`, `user`, `token` or
`anonymous`. Missing or unrecognised credentials answer `401`; valid ones that do
not allow the request answer `403`.

A client must establish that it is talking to the right server *before* sending
the token. Servers usually have a self-signed certificate, so besides normal
certificate validation a client should support pinning: accept exactly the
certificate whose SHA-256 fingerprint (over the DER encoding) the user confirmed,
whatever name it carries, and refuse any other.

## Names and addresses

- **Chunk address** — 64 lowercase hex characters: the BLAKE3 hash of the chunk
  contents. The server verifies uploads against their address and rejects
  mismatches with `400`.
- **Repository name** — 1–64 characters from `A-Za-z0-9._-`, not starting with
  `.`. Repositories are created implicitly by the first snapshot stored in them.
- **Snapshot id** — assigned by the server, `YYYYMMDDTHHMMSSZ-<10 hex digits>`.
  Clients must treat it as opaque and never construct one.

## Endpoints

| Method | Path | Body | Returns |
| --- | --- | --- | --- |
| `GET` | `/v1/info` | — | `ServerInfo`; unauthenticated |
| `GET` | `/v1/repos` | — | `RepoInfo[]` |
| `GET` | `/v1/whoami` | — | `Identity` |
| `POST` | `/v1/session` | name and password | `Identity`, and a cookie; unauthenticated |
| `DELETE` | `/v1/session` | — | `204` |
| `POST` | `/v1/setup` | name and password | `Identity`, and a cookie; creates the first account, an administrator; unauthenticated, but `409` unless `ServerInfo` says `needs_setup` |
| `POST` | `/v1/session/password` | `{"current": "…", "password": "…"}` | `Identity`, and a new cookie; ends the caller's other sessions |
| `GET` | `/v1/users` | — | `UserInfo[]`; signed-in administrators |
| `POST` | `/v1/users` | `{"name": "…", "password": "…", "admin": false}` | `201` `UserInfo`; signed-in administrators |
| `DELETE` | `/v1/users/{name}` | — | `204`; signed-in administrators |
| `PUT` | `/v1/users/{name}/password` | `{"password": "…"}` | `204`; signed-in administrators, for others |
| `GET` | `/v1/clients` | — | `ClientInfo[]`; people |
| `POST` | `/v1/clients` | `{"name": "…", "repo": "…"}` | `201` with the token, shown only here; people. The caller owns the repository if it is new |
| `DELETE` | `/v1/clients/{name}` | — | `204`; people |
| `PUT` | `/v1/clients/{name}/late-after` | `{"days": 2}`, or `0` for never | `204`; administrators. `ClientInfo` has it as `late_after_days`, with `last_backup` by the server's clock, and whether the client is `late` |
| `PUT` | `/v1/repos/{repo}/owner` | `{"owner": "…"}`, or `null` | `204`; signed-in administrators |
| `POST` | `/v1/register` | `{"username": "…", "password": "…", "name": "…", "repo": "…"}` | the same as `POST /v1/clients`, on a password instead of a session |
| `GET` | `/v1/stats` | — | `ServerStats`; administrators |
| `POST` | `/v1/repos/{repo}/chunks/missing` | `{"hashes": [...]}` | `{"missing": [...]}` |
| `POST` | `/v1/repos/{repo}/chunks/check` | `{"hashes": [...]}`, at most 64 | `{"missing": [...]}`: those that are missing, or damaged |
| `PUT` | `/v1/chunks/{hash}` | raw chunk bytes | `201` stored, `200` already present |
| `GET` | `/v1/chunks/{hash}` | — | raw chunk bytes |
| `GET` | `/v1/history?days=30` | — | `History`: the latest 1 to 366 days, oldest first, with `backups`, `failed`, `uploaded_bytes` and the like for each repository of the caller, and the jobs that failed, newest first |
| `GET` | `/v1/health` | — | `Health`: how far the monthly `check` of all data is, the `damaged` snapshots of the caller, and for administrators the free space on the `disk` |
| `GET` | `/v1/mail` | — | `MailInfo`, without the password, or `null`; signed-in administrators |
| `PUT` | `/v1/mail` | `{"host": "…", "port": 587, "security": "starttls", "username": "…", "password": "…", "from": "…", "to": ["…"]}` | `204`; signed-in administrators. `security` may also be `tls` or `none`. Without `password`, the stored one stays, if host, port, security and user name do |
| `DELETE` | `/v1/mail` | — | `204`; signed-in administrators |
| `POST` | `/v1/mail/test` | — | `204` once the mail server took it, `502` with the reason if not; signed-in administrators |
| `POST` | `/v1/repos/{repo}/failures` | `{"job": "…", "error": "…", "seconds_ago": 0}` | `204`; a machine tells that a job failed, for people to see. Servers before 0.1.5 answer `404` |
| `GET` | `/v1/snapshots` | — | `SnapshotSummary[]`, newest first, all repositories |
| `POST` | `/v1/repos/{repo}/snapshots` | `Snapshot` | `201` with the stored `SnapshotSummary` |
| `GET` | `/v1/repos/{repo}/snapshots` | — | `SnapshotSummary[]`, newest first |
| `GET` | `/v1/repos/{repo}/snapshots/{id}` | — | `Snapshot` |
| `DELETE` | `/v1/repos/{repo}/snapshots/{id}` | — | `204`; administrators |
| `GET` | `/v1/repos/{repo}/snapshots/{id}/file?path=…` | — | one file, reassembled and streamed |
| `GET` | `/v1/settings` | — | `{"compression": "balanced"}`, or `speed` or `size`; administrators |
| `PUT` | `/v1/settings` | the same | `204`; administrators. For new data only |
| `GET` | `/v1/retention` | — | `RetentionRules`; administrators |
| `PUT` | `/v1/retention` | `RetentionRules`, all of them | `204`; administrators. Deletes nothing until the next daily run |
| `POST` | `/v1/retention/preview` | `RetentionRules` | `{"due": 12, "snapshots": 90}`: how many they would delete now; administrators |
| `POST` | `/v1/maintenance/gc` | — | `GcReport`; administrators |

`RetentionRules` is `{"default": {"daily": 7, "weekly": 4, "monthly": 6}, "repos":
{"archive": null}}`: a rule for each repository named in `repos`, and `default`
for the others. `null` keeps every snapshot, and is the default until it is set.
`RepoInfo` has the rule that applies to it as `retention`. Rules go by the time in
a snapshot's id, which the server assigns, and not by `created_at`.

At most 10 000 hashes may be asked about in one `chunks/missing` call. Chunk
uploads are limited to the server's `max_chunk_bytes` (8 MiB by default, reported
by `/v1/info`); manifests to 512 MiB.

`GET .../file` names an entry with a `path` query parameter, matched against the
manifest — it is never turned into a filesystem path. It answers `400` for
anything that is not a regular file and `404` for a path the snapshot does not
contain, and streams the chunks in order with `Content-Length` and a
`Content-Disposition` naming the file. It exists for one-file restores, such as
the ones the web interface offers; a client restoring a whole tree should fetch
chunks itself and write them to disk.

The server also serves its web interface at `/`, with `/app.js`,
`/charts.js` and `/styles.css`. Those four are the only non-`/v1` paths, they are unauthenticated
(the page holds no data of its own), and `--no-web` removes them.

Failures carry `{"error": "<human readable>"}`, except those found before a request is
understood, such as a body that is not valid JSON, which are plain text. Storing a snapshot that refers to chunks the
server does not hold answers `409`; upload them and try again. A chunk that turns
out to be damaged on the server's disk answers `410`, and is missing from then on,
so that the next backup uploads it again. A snapshot whose manifest is damaged there
answers `410` too. `507` means that the server's disk is
full.

## Backing up

1. `GET /v1/info`, and refuse to continue if `protocol` is not the version the
   client speaks.
2. Walk the source tree. For each file, split it into chunks and hash each one.
3. Collect hashes into batches, `POST .../chunks/missing`, and `PUT` only the
   chunks the server names. Remember which hashes the server has confirmed so
   the same chunk is never asked about twice in one run.
4. `POST .../snapshots` with the manifest. The server assigns the id, so send
   `"id": ""`. Sending exactly the same manifest again within 12 hours, because the
   answer was lost, returns the snapshot that is there instead of storing another.

Chunks may be uploaded long before the manifest that references them. Garbage
collection spares any chunk that was uploaded, or that `chunks/missing` reported
as present, in the last 18 hours or more. A backup that takes longer has to ask about
its chunks again every few hours, and be ready for a `409` in the end.

## Restoring

1. `GET .../snapshots/{id}` for the manifest.
2. Create directories in path order, then write files, then apply metadata.
3. For each file, `GET /v1/chunks/{hash}` in order and concatenate. **Verify each
   chunk against the address you asked for** before writing it.
4. **Validate every manifest path** before touching the filesystem: reject
   absolute paths, `..`, empty segments, and anything that would resolve outside
   the restore target. Do not write through symlinks either, whether they were there
   before or came with the snapshot. The manifest is data from the server, not a
   trusted instruction.

## Chunking

Boundaries are chosen by content, not offset, so an insertion near the start of a
file does not rewrite the chunks after it.

- Rolling hash: gear hash over a 256-entry table, `h = (h << 1) + gear[byte]`.
- Two masks, FastCDC style: a stricter mask before the average size, a looser one
  after it.
- Defaults: 128 KiB minimum, 1 MiB average, 4 MiB maximum.

The chunker is an implementation detail of the client — a client is free to
choose any boundaries at all, since chunks are addressed by content. Matching
these defaults simply means better deduplication against other EasyBackup
clients.

## Manifest schema

```jsonc
{
  "id": "20260826T195933Z-24a77c3262",  // assigned by the server
  "repo": "laptop",
  "hostname": "workstation.lan",
  "root": "/home/me/documents",          // where the backup was taken from
  "created_at": "2026-08-26T19:59:33.412Z",
  "tags": ["daily"],
  "protocol": 1,
  "entries": [
    {
      "path": "reports/q3.pdf",  // relative to root, always '/' separated
      "kind": "file",            // "file" | "dir" | "symlink"
      "size": 148213,
      "mode": 420,               // Unix permission bits; absent on Windows
      "mtime": 1756238373,       // seconds since the Unix epoch
      "chunks": ["<hash>", "…"], // in order; files only
      "target": null             // link target; symlinks only
    }
  ],
  "stats": {
    "files": 1204, "dirs": 96, "symlinks": 3,
    "total_bytes": 4402341888,
    "chunks": 4820, "unique_chunks": 4102,
    "uploaded_bytes": 124487680
  }
}
```

Unknown fields are ignored, and missing optional fields fall back to their
defaults, so a newer client can add information without breaking an older
server's ability to store and return the manifest.

On its disk, the server ends each manifest with a field `checksum`: the BLAKE3 hash of
all bytes before that field. It is for the server alone, which checks it on every read.
