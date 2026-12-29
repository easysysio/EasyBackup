# Getting started

From an [installed](install.md) server and client to a first backup, and a first
restore.

## 1. Set up the server

Open `https://<the server's address>:8787` in a browser. The first time, the page
asks you to create the administrator account, `admin`, and choose its password.

The browser warns about the certificate, because the server made its own. The
clients recognise it by its **fingerprint**. Print it on the server, to compare in
the next step:

```bash
sudo easybackup-server --data /var/lib/easybackup --fingerprint
```

Add other people afterwards, under [Users](users.md).

## 2. Register a machine

On the machine you want to back up:

```bash
sudo easybackup register https://backup.lan:8787
```

It shows the fingerprint of the server's certificate. Compare it with the one the
server printed, then enter your name and password on the server.

The password is used once and not kept. The server hands out a token that is good
for this machine's backups only, and the client saves it in
`/etc/easybackup/config.json`, readable by root only. From then on, every
`easybackup` command on the machine needs `sudo`.

!!! note "On Windows"
    Use a terminal opened as administrator, and leave out `sudo`. The settings are
    in `C:\ProgramData\EasyBackup\config.json`.

On macOS and Windows you can do all of this in [the window](#in-the-window)
instead.

## 3. Choose what to back up

Each directory is a **job**, which runs on a schedule or only when you start it:

```bash
sudo easybackup job add documents /home/me/Documents --schedule "daily 02:00"
```

```bash
sudo easybackup job add photos /home/me/Photos --schedule manual
```

[Scheduled backups](schedules.md) lists every kind of schedule.

## 4. Start it

Have the schedule run from now on, also after a restart:

```bash
sudo easybackup agent install
```

Scheduled jobs that never ran start within seconds. To start one now, whatever
its schedule says:

```bash
sudo easybackup job run documents
```

Leave out the name to run all of them. See when each one last ran and runs next
with:

```bash
sudo easybackup job list
```

## 5. Get a file back

```bash
sudo easybackup restore latest --target ~/restored
```

This restores the machine's newest backup into a directory of its own. Existing
files are never replaced unless you add `--force`.
[Restoring files](restore.md) has the rest, also from a browser.

## In the window

On macOS and Windows, open **EasyBackup**, or start the client without a command:

```bash
easybackup
```

| Tab | What it does |
| --- | --- |
| **Back up** | Pick a folder, leave things out, watch the progress |
| **Schedule** | Choose folders and times, start one with **Run now**, and turn the schedule on |
| **Snapshots** | Browse backups and what is in them |
| **Restore** | Choose where to restore to, and an optional filter |
| **Server** | Totals |

The window works with the same settings as `sudo easybackup`, so what you change in
one shows up in the other. Those settings belong to an administrator: click
**Unlock…** and the system asks for an administrator's password. The window itself
keeps your own rights, so **Back up** and **Restore** work on files you can read
and write.
