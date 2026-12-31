# Security

## On the network

- **Encrypted.** Clients and browsers talk to the server over TLS 1.2 or 1.3.
- **Checked first.** A client accepts either a publicly signed certificate for the
  server's name, or exactly the one whose fingerprint you confirmed. It checks before
  it sends its token.
- **No plain HTTP** to other machines, unless you allow it with
  `easybackup config set --allow-http true`.

## Secrets

- **Passwords** are stored as Argon2id hashes. After 10 failed sign-ins, an address
  has to wait up to 15 minutes.
- **A machine's token** is random and stored on the server only as a hash. It is good
  for one repository, and cannot delete anything.
- **Web sessions** use a cookie that scripts cannot read and other sites cannot use.
  Signing out, changing the password or removing the user ends them.

## On the server

!!! warning "Backups are not encrypted on the server's disk"
    Files are compressed there, not encrypted. Anyone who can read the data directory
    can read the backups. Put it on an encrypted disk if that matters to you.

All machines share one store, so that data they have in common is kept once. A
client that knows the hash of a piece of data can therefore tell whether the server
has it, and fetch it. Knowing the hash takes having had the data, or a snapshot that
lists it.

## The mail server's password

If you set up [email alerts](web.md#email-alerts), the server has to store that password
as it is. It is in a file that only the server's account can read, and the web page never
shows it. It is only sent over an encrypted connection, or to a mail server on the same
machine. Use an app password, or an account just for this.

## If a machine is hacked

It can read its own backups, and add new ones. It cannot delete backups, or see
those of other machines. It could fill the server's disk.

1. Revoke it under **Clients** on the web page. This takes effect immediately.
2. Restore from a snapshot made before the problem started.

[Rules for old backups](web.md#old-backups) should reach back further than such a
problem may go unnoticed.

## Restoring

Paths in a backup are checked before anything is written, and links are not followed,
so a damaged or hostile backup cannot write outside the directory you restore into.

Files can be read by you alone until they are complete. Setuid and setgid bits, which
let a program run as its owner, do not come back: the owner is whoever restores.
