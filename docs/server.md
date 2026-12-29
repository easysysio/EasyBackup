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

This listens on the machine itself only, so the proxy has to run there too. Sign-in attempts are limited by address, and behind a proxy everybody shares
the proxy's, so limit them there instead.

## What it stores

```
/var/lib/easybackup/
├── objects/        file contents, split into chunks named after their hash
├── packed/         the same, compressed
├── repos/          the snapshots of each machine
├── auth/           people and machines, with hashes of their secrets
├── tls/            the generated certificate and its private key
├── retention.json  how many backups to keep
└── settings.json   how to compress
```

Data that several files, backups or machines share is stored once. When backups are
deleted, what no other backup needs is cleaned up a day later.

## Back up the server

If the server is lost, so are its backups. Copy `/var/lib/easybackup` to another
place regularly, for example with `rsync`. Chunks never change once written, so the
copy may run while the server does.

The copy contains the server's private key and, unencrypted, everything that was
backed up. Protect it the same way.
