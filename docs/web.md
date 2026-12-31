# The web page

Open the server's address in a browser, such as `https://backup.lan:8787`, and
sign in. With the certificate the server made for itself, the browser warns that
it does not know the server; compare the SHA-256 fingerprint in the certificate's
details before you continue.

A session ends after two hours without use, or twelve in all.

![The Overview tab, with one machine that stopped backing up](assets/screenshots/overview.jpg)

| Tab | What it is for |
| --- | --- |
| **Overview** | Late machines, damaged backups, statistics, email alerts, old backups, compression |
| **Repositories** | What is kept of each machine |
| **Snapshots** | Browse a backup, filter it, download files, delete it |
| **Clients** | Add and revoke machines, and see when each last backed up |
| **Users** | Add and remove people, reset passwords |

Only administrators see the server's totals, **Users**, and anything that deletes
backups. Everybody else sees their own machines.

The web page cannot start a backup, because a browser cannot read a machine's
files. Do that [on the machine](schedules.md#back-up-now).

## Late backups

**Overview** starts with the machines that stopped backing up, and since when. A
machine is late after two days without a backup.

Administrators can choose another number for each machine under **Clients → Late
after**. Make it longer than the time between its backups, such as 8 days for a
weekly one. Choose **never** for a machine you only back up by hand.

The server goes by when it received a backup, so a wrong clock on a machine hides
nothing.

![The Clients tab, with the owner, last backup and late setting of each machine](assets/screenshots/clients.jpg)

## Statistics

**Overview** has graphs of the last 7, 30 or 90 days. Administrators see all
machines, and everybody else their own.

| Graph | What it shows |
| --- | --- |
| **Backups each day** | How many finished, and how many jobs failed |
| **New data each day** | What machines sent because the server did not have it |
| **Storage of each repository** | What its backups take on the server's disk |
| **Storage saved** | That space, next to what the backups would take as full copies |

![The graphs of the last 30 days on the Overview tab](assets/screenshots/statistics.jpg)

Point at a day to see its numbers, or open **Show the numbers** below a graph.
Under the graphs is a list of the jobs that failed, with the error.

- **A failed job counts once a day,** however often it was tried, and even if it
  worked later.
- **Failures come from the machines,** so only those with version 0.1.5 or later
  report them. If the server cannot be reached, they are sent once a later job gets
  through. A machine that is switched off reports nothing; it shows up as
  [late](#late-backups).
- **Storage is measured in the background,** a few minutes after a backup, or less
  often on a server with very many files.
- **Shared data counts in each repository** that uses it, so the repositories can add
  up to more than the disk holds.
- **Deleted backups stay in the graphs** of the days they were made on.

## Old backups

Every backup is kept until an administrator decides otherwise:

- **Overview → Old backups** is the rule for every machine without one of its own.
- **Repositories → Keeps** shows the rule of each machine. Click it to give that
  one its own.

A rule such as *7 days, 4 weeks and 6 months* keeps the last backup of each of the
latest seven days, four weeks and six months that have one. It counts separately for
each directory of each machine, and always keeps the last 24 hours.

Before a rule is saved, the page says how many backups it would delete. They are
deleted once a day, and their space is free a day later.

- **A machine that stops backing up keeps what it has.** Only days, weeks and
  months with a backup count.
- **Malware on a machine cannot push good backups out** by sending many, or by
  making up dates. It can still replace the backup of the current day, and in time
  those of later weeks and months, so choose rules that reach back further than a
  problem may go unnoticed.

## Automatic check

Once a month, the server reads all stored data, to find out what its disk has damaged
while a machine may still have the same files. It does so slowly, so backups hardly
notice. **Overview** shows when the last check finished, and names the backups that
cannot be restored in full, with the files. Administrators see all of them, and
everybody else their own.

- **Damaged data is stored again** by the next backup, if the file has not changed on
  the machine since. Otherwise that version of the file is lost.
- **A backup whose list of files is damaged** cannot be repaired. Click **Forget** next
  to it: until then, the server frees no space, as it cannot tell what that backup
  needs.
- **Damage in one place can mean more to come.** Check the health of the server's disk,
  and have [a second copy](server.md#back-up-the-server) of the server's data.

## Disk space

Administrators see how much is free on the server's disk. **Overview** warns when it is
less than a tenth, or less than 100 GiB on a big disk. Backups fail once the disk is
full, so set a [rule for old backups](#old-backups) or add space before that.

## Email alerts

Under **Overview → Email alerts**, an administrator enters a mail server and one or more
addresses to write to. **Send a test** tells whether it works.

An email comes when:

- a machine is [late](#late-backups);
- a job failed three times in a day, with no backup of that machine since;
- a stored backup is damaged, or the automatic check cannot go on;
- the server's disk is almost full.

Each problem makes one email, and another one a week later if it is still there.

- **Many providers want an app password** instead of the one you sign in with, such as
  Gmail. Look for it in the security settings of your account there.
- **The password stays on the server,** in a file that only the server's account can read.
  The page never shows it again.
- **If the server is off, nobody writes.** After it starts, late machines have 90 minutes
  to catch up before you hear about them.

## Compression

The server compresses new data before storing it. Administrators choose how hard
it tries, under **Overview → Compression**:

| Option | Source code shrinks to | Programs shrink to | Speed on one core |
| --- | --- | --- | --- |
| Best for speed | 17% | 46% | 600 MB/s |
| Balanced, the default | 13% | 40% | 150 MB/s |
| Best for size | 12% | 36% | 8 MB/s |

Measured on an Apple M2; a small server is several times slower. Photos, videos and
archives are compressed already, so they are stored as they are. Restores are as
fast with each option.
