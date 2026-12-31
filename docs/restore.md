# Restoring files

Every run of a job makes a **snapshot**: the directory as it was at that moment.
Restore a whole one with the client, or single files from the web page.

## Find the snapshot

```bash
sudo easybackup snapshots
```

This lists the machine's snapshots, each with its id. `latest` stands for the
newest one, of any job. See what is in one with:

```bash
sudo easybackup ls latest --long
```

## Restore it

```bash
sudo easybackup restore latest --target ~/restored
```

Only some of the files:

```bash
sudo easybackup restore <id> --target ~/restored --include '*.pdf'
```

- Existing files are left alone. `--force` replaces them, each one only when the
  stored one has arrived whole.
- `--include` takes [patterns](schedules.md#leaving-files-out). Naming a directory
  restores everything in it.
- If something could not be restored, the command says what, and fails.
- Permissions and modification times come back too, unless you add `--no-metadata`.
  [What a snapshot records](limitations.md#what-a-snapshot-records) lists what
  does not.
- A backup made on one system restores on another. What does not exist there, such
  as Unix permissions on Windows, is skipped.

Files restored with `sudo` belong to root. To make them yours:

```bash
sudo chown -R "$USER" ~/restored
```

On macOS and Windows, the window's **Restore** tab does the same as you, so there
the files are yours already.

## One file, from any browser

1. Open the server's web page and sign in.
2. Under **Snapshots**, choose the machine and click **Browse**.
3. Filter by name, and download the file.

Nothing has to be installed on the computer you are sitting at. The web page
restores one file at a time; for a whole directory, use the client.

![The snapshots of one machine on the web page](assets/screenshots/snapshots.jpg)

## On a new machine

If the old machine is gone, install the client on the new one and register it. The
old name is taken by its backups, so you have to be their owner to use it again:

```bash
sudo easybackup register https://backup.lan:8787 --name laptop
```

Then restore as above. If the old machine still counts as registered, an
administrator or its owner revokes it first, under **Clients** on the web page. Its
backups stay.

## Check a backup

```bash
sudo easybackup verify latest
```

The server reads everything the snapshot needs and names what is missing or
damaged. The next backup stores damaged data again, if the file has not changed on
the machine since.

The server also checks everything by itself, [once a month](web.md#automatic-check).

The best check is still a restore. Try one now and then, before you need it.
