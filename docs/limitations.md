# Limitations

Read this before you rely on EasyBackup for anything you cannot afford to lose.

## Protecting the data

- **No encryption on the server's disk.** See [Security](security.md#on-the-server).
- **No second copy.** Copying the server's data to another place is
  [your job](server.md#back-up-the-server).
- **Damage is found, not always repaired.** The server
  [checks everything](web.md#automatic-check) once a month. Damaged data comes back with
  the next backup only if a machine still has the same file.
- **Compression does not save network traffic.** The server does it, so data travels
  as it is. Only data the server does not have is sent.

## What a snapshot records

- **Contents, permissions, modification times and symlinks.** Owners, ACLs, extended
  attributes and creation times are not stored, and setuid and setgid bits are not
  restored.
- **Hard links** come back as separate files, and **sparse files** at full size.
- **Sockets, pipes and devices** are skipped.
- **Files that change while they are read** can be captured half old and half new.
  Do not back up a live database this way: make a dump, and back that up.

## Running backups

- **Nothing is managed centrally.** Each machine has its own jobs and schedule, and
  the server cannot start them.
- **Only administrators get [email](web.md#email-alerts).** Other people see their late
  machines and failed jobs on the web page, in `job list` and in the window.
- **A machine counts as on time as long as any of its backups arrives,** even if
  another of its jobs fails.
- **Every run reads every file,** even when nothing changed. It sends only what is
  new.
- **One file at a time,** with no limit on bandwidth.
- **Very large backups have to be split.** The list of files of one backup can have
  up to 512 MiB, enough for a few million files. Beyond that, make several jobs.
- **An empty directory cannot be backed up.** The job fails, as this mostly means that
  a disk is not mounted.

## People and access

- **One owner per machine.** Only administrators see machines of others.
- **Passwords only.** No two-factor sign-in, and no single sign-on.
- **No quotas,** and no audit log beyond the server's ordinary one.

## The web page

- **It cannot start backups,** and downloads one file at a time. Use the client for
  whole directories.

## Whole disks

EasyBackup backs up files, not disk images. It cannot bring back a machine that no
longer starts: reinstall the system, then restore the files.
