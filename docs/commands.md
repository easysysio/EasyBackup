# Command line

`easybackup --help` lists the client's commands, and `easybackup <command> --help`
explains one. With the machine-wide settings, all of them need `sudo`, or on Windows
a terminal opened as administrator.

## This machine

| Command | What it does |
| --- | --- |
| `register <server>` | Add this machine to a server, with a name and password |
| `trust` | Check and remember the server's certificate |
| `config set`, `show`, `path` | Change or show the stored settings |
| `job add`, `set`, `list` | The [directories to back up](schedules.md) |
| `job run [name]` | Start one job now, or all of them |
| `job pause`, `resume`, `remove` | Stop a job for a while, or for good |
| `agent install`, `status`, `uninstall` | The service that runs the jobs |

## Backups

| Command | What it does |
| --- | --- |
| `backup <path>` | Back up a file or directory once, without a job |
| `snapshots` | List snapshots |
| `ls <id>` | List what is in one |
| `restore <id> --target <directory>` | [Restore](restore.md) one |
| `verify <id>` | Check that one is complete and intact |
| `status`, `repos` | What the server reports about itself |
| `forget <id>`, `gc` | Delete a snapshot, and free its space. These need [full access](users.md#scripts-that-delete) |

`latest` works in place of an `<id>`.

## Options

| Option | For | Meaning |
| --- | --- | --- |
| `--exclude <pattern>` | `backup`, `job add` | Leave matching paths out; repeatable |
| `--tag <name>` | `backup`, `job add` | Label the snapshot; repeatable |
| `--dry-run` | `backup` | Measure without sending anything |
| `--include <pattern>` | `ls`, `restore` | Only matching paths; repeatable |
| `--force` | `restore` | Replace files that exist |
| `--json` | `backup`, `snapshots`, `ls` | Output for scripts |
| `--quiet` | all | No progress output |
| `--yes` | all | Do not ask for confirmation |

## Scripted installs

`register` can do without questions. Take the fingerprint from the server:

```bash
sudo easybackup register https://backup.lan:8787 \
  --user admin --password-stdin --fingerprint <fingerprint> < password-file
```

`EASYBACKUP_SERVER`, `EASYBACKUP_TOKEN`, `EASYBACKUP_FINGERPRINT` and
`EASYBACKUP_REPO` override the stored settings.
