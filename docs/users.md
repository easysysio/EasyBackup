# People and machines

| | Signs in with | Can do |
| --- | --- | --- |
| **Administrator** | Name and password, on the web page | Everything, for every machine: browse, download, delete backups, set the rules for old ones, manage people and machines |
| **User** | Name and password, on the web page | Add machines, browse and download *their* backups, and revoke them. Other people's machines stay hidden |
| **Client**, a machine | Its own token, kept in its settings | Back up to and restore from its own repository. It cannot delete anything |

So malware on a machine can add backups, but cannot destroy the ones already
there. When a machine is lost, revoke it; nothing else changes.

## People

The first account is always an administrator. Administrators add others under
**Users** on the web page, and choose whether each is an administrator too. The last
administrator cannot be removed.

Everybody can change their own password at the top of the page.

## Machines

Anybody with an account can register a machine, with
[`easybackup register`](getting-started.md#2-register-a-machine). To avoid typing a
password on it, add the machine under **Clients** on the web page instead, and run
the command that the page shows. The token in it is shown only once.

- **A machine belongs to whoever registered it,** and so do its backups, even after
  it is revoked.
- **An administrator can hand it to somebody else** with the **Owner** list under
  **Clients**. The machine keeps its token, so if the old owner still has that,
  revoke the machine and register it again.
- **When somebody's account is removed,** their machines keep backing up, but only
  administrators see them until they get a new owner.

A machine's backups are in a **repository** of the same name, unless you choose
another with `--repo`.

## On the server itself

The same can be done from the server's command line:

```bash
sudo easybackup-server --data /var/lib/easybackup user list
sudo easybackup-server --data /var/lib/easybackup client list
```

Both have `add` and `remove` as well. Changes take effect at once, while the server
is running.

### A lost administrator password

```bash
sudo easybackup-server --data /var/lib/easybackup user password admin
```

## Scripts that delete

`easybackup forget` and `easybackup gc` are refused with a machine's token. A script
that needs them uses a full-access token: `easybackup-server --new-token` prints one,
and the server accepts those in a file:

```bash
sudo install -m 0600 -o easybackup /dev/null /etc/easybackup-server.tokens
```

Put the token in that file, one per line, and name the file in the
[server's settings](server.md#settings). `EASYBACKUP_TOKENS` takes the token itself,
but everybody with an account on that machine can read a service's settings.

```ini
[Service]
Environment=EASYBACKUP_TOKEN_FILE=/etc/easybackup-server.tokens
```

Never put it on a machine that only needs to back up.
