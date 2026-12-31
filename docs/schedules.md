# Scheduled backups

A **job** is a directory or file, a schedule, and patterns to leave out. Jobs are
set on each machine, which decides for itself what it backs up.

```bash
sudo easybackup job add documents /home/me/Documents --schedule "daily 02:00" --exclude '*.tmp'
```

## Schedules

| Schedule | Runs |
| --- | --- |
| `hourly`, `every 30m`, `every 6h`, `every 2d` | That long after the previous run started |
| `daily 02:00` | Every day at that local time |
| `weekdays 18:00` | Monday to Friday |
| `weekly sun 03:00`, `weekly mon,thu 02:00` | On those days |
| `manual` | Only when you start it |

Without `--schedule`, a job runs daily at 02:00.

## Back up now

Start all jobs, whatever their schedules say:

```bash
sudo easybackup job run
```

Add a name to start one, such as `job run documents`. On macOS and Windows you can
also click **Run now** on the window's **Schedule** tab.

A job with a set time still runs at that time afterwards. One with an interval,
such as `every 6h`, runs again 6 hours after your manual start.

## Change a job

```bash
sudo easybackup job set documents --schedule "every 6h"
sudo easybackup job pause documents
sudo easybackup job resume documents
sudo easybackup job remove documents
```

Changes apply within seconds. Removing a job keeps the backups it made.

## Leaving files out

`--exclude` takes a pattern, and can be repeated. `?` stands for one character,
`*` for any number within one part of a path, and `**` for whole directories. A
pattern without `/` matches names at any depth, so `--exclude node_modules` leaves
out every directory of that name, with everything in it.

Files that cannot be read are left out as well. `job list` says how many, and
`job run` names them.

## The agent

The **agent** is the service that runs the jobs. `sudo easybackup agent install`
registers it with systemd, launchd or the Windows Task Scheduler, and
`sudo easybackup agent status` shows whether it is running.

- A new job starts as soon as the agent sees it, unless it is `manual`.
- A run that was missed because the machine was off or asleep happens when it is
  back.
- A failed run is tried again after 5 minutes, then at growing intervals of up to
  an hour. `job list` shows the error.
- A job fails if there is nothing in its directory, so a disk that is not mounted
  does not pass for a good backup.
- Jobs run one at a time.

!!! note "On macOS"
    Documents, Desktop, Downloads and similar folders are protected, and backing
    them up fails until you give **EasyBackup** Full Disk Access. When a scheduled
    backup needs it, EasyBackup shows a notice with buttons that take you there.

    To do it yourself, add EasyBackup from Applications under **System Settings →
    Privacy & Security → Full Disk Access** and turn it on. Scheduled backups
    notice that by themselves; if they still fail, restart the Mac.

    macOS may forget this after an upgrade. Then remove EasyBackup from that list
    and add it again. For `easybackup` commands in a terminal, the terminal needs
    the same access.

On Linux, `agent install` needs systemd. With another init system, have it run
`easybackup agent run`.

## When a machine stops backing up

The server's web page warns about machines that have not backed up for two days,
or as many as you choose. See [late backups](web.md#late-backups).
