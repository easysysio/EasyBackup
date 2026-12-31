# The server

The package installs `easybackup-server` and a systemd service of that name. It
runs under its own account, `easybackup`, listens on port **8787**, and keeps
everything in `/var/lib/easybackup`. There is no database to set up.

```bash
systemctl status easybackup-server
```

```bash
journalctl -u easybackup-server
```

## Settings

Add settings as variables of the service:

```bash
sudo systemctl edit easybackup-server
```

```ini
[Service]
Environment=EASYBACKUP_LISTEN=0.0.0.0:9000
```

```bash
sudo systemctl restart easybackup-server
```

| Variable | Meaning |
| --- | --- |
| `EASYBACKUP_LISTEN` | Address and port, by default `0.0.0.0:8787` |
| `EASYBACKUP_TLS_CERT`, `EASYBACKUP_TLS_KEY` | A certificate of your own |
| `EASYBACKUP_TOKENS`, `EASYBACKUP_TOKEN_FILE` | Full-access tokens, [for scripts](users.md#scripts-that-delete) |

`easybackup-server --help` lists everything.

## Keep the backups somewhere else

For example on a disk mounted at `/mnt/backups`. Stop the server, and move what it
has so far:

```bash
sudo systemctl stop easybackup-server
```

```bash
sudo mkdir -p /mnt/backups/easybackup && sudo cp -a /var/lib/easybackup/. /mnt/backups/easybackup/
```

```bash
sudo chown -R easybackup: /mnt/backups/easybackup && sudo chmod 700 /mnt/backups/easybackup
```

Then tell the service, with `sudo systemctl edit easybackup-server`. It may write
nowhere else, so both lines about the directory are needed, and `RequiresMountsFor`
keeps it from starting without the disk:

```ini
[Unit]
RequiresMountsFor=/mnt/backups/easybackup

[Service]
Environment=EASYBACKUP_DATA=/mnt/backups/easybackup
ReadWritePaths=/mnt/backups/easybackup
```

```bash
sudo systemctl start easybackup-server
```

Once it shows the backups you had, delete the old copy. Commands on the server then
need `--data /mnt/backups/easybackup`.

## The certificate

The server makes its own certificate on its first start, and each client accepts
exactly the one whose fingerprint was confirmed on it.

With a certificate from a public authority, clients need no fingerprint and
browsers do not warn:

```ini
[Service]
Environment=EASYBACKUP_TLS_CERT=/etc/easybackup-tls/cert.pem
Environment=EASYBACKUP_TLS_KEY=/etc/easybackup-tls/key.pem
```

The `easybackup` account has to be able to read both files. Restart the service
after renewing them.

If the server's certificate changes, clients that confirmed the old one stop and
say so. Accept the new one on each with:

```bash
sudo easybackup trust
```

## Behind a reverse proxy

Let the proxy add TLS, and have the server speak plain HTTP to it. With
`sudo systemctl edit easybackup-server`:

```ini
[Service]
Environment=EASYBACKUP_LISTEN=127.0.0.1:8787
ExecStart=
ExecStart=/usr/bin/easybackup-server --no-tls
```

This listens on the machine itself only, so the proxy has to run there too. Sign-in
attempts are limited by address, and behind a proxy everybody shares the proxy's, so
limit them there instead. Let the proxy accept requests of up to 512 MiB, which the
list of files of a very large backup can reach.

## What it stores

```
/var/lib/easybackup/
├── objects/        file contents, split into chunks named after their hash
├── packed/         the same, compressed
├── repos/          the snapshots of each machine
├── auth/           people and machines, with hashes of their secrets, and the mail server
├── tls/            the generated certificate and its private key
├── history/        a small file for each day, for the graphs
├── check.json      how far the automatic check is
├── alerts.json     which problems an email was sent about
├── retention.json  how many backups to keep
└── settings.json   how to compress
```

Data that several files, backups or machines share is stored once. The server cleans
up once a day: what no backup needs any more goes a day after the last one that did.

Only one server at a time can use the directory. A second one refuses to start.

## Back up the server

If the server is lost, so are its backups. Copy `/var/lib/easybackup` to another
place regularly, for example with `rsync`. Chunks never change once written, so the
copy may run while the server does.

To start from a copy, put it in place and make it belong to the server's account:

```bash
sudo chown -R easybackup: /var/lib/easybackup
```

If the copy has backups but no accounts, the web page does not offer to create one,
since that would hand the backups to the first visitor. Create it on the server:

```bash
sudo easybackup-server --data /var/lib/easybackup user add admin --admin
```

The copy contains the server's private key and, unencrypted, everything that was
backed up. Protect it the same way.
