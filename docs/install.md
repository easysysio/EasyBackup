# Installation

EasyBackup has two parts. Install the **server** on the one machine that will
hold the backups, and the **client** on every machine you want to back up. Both
come from the signed EasySYS package repository, so upgrades arrive with the
rest of the system's updates.

## Linux

=== "Debian / Ubuntu / Raspberry Pi OS"

    Add the repository, on each machine:

    ```bash
    curl -fsSL https://repo.easysys.io/easybackup/stable/debian/key.gpg \
      | sudo gpg --dearmor -o /usr/share/keyrings/easysys.gpg
    echo "deb [signed-by=/usr/share/keyrings/easysys.gpg] https://repo.easysys.io/easybackup/stable/debian ./" \
      | sudo tee /etc/apt/sources.list.d/easybackup.list
    sudo apt update
    ```

    On the machine that will hold the backups:

    ```bash
    sudo apt install easybackup-server
    ```

    On each machine to back up:

    ```bash
    sudo apt install easybackup
    ```

=== "RHEL / Fedora"

    Add the repository, on each machine:

    ```bash
    sudo tee /etc/yum.repos.d/easybackup.repo >/dev/null <<'EOF'
    [easybackup]
    name=EasyBackup
    baseurl=https://repo.easysys.io/easybackup/stable/redhat
    enabled=1
    gpgcheck=1
    gpgkey=https://repo.easysys.io/easybackup/stable/redhat/key.gpg
    EOF
    ```

    On the machine that will hold the backups:

    ```bash
    sudo dnf install easybackup-server
    ```

    On each machine to back up:

    ```bash
    sudo dnf install easybackup
    ```

=== "openSUSE / SLES"

    Add the repository, on each machine:

    ```bash
    sudo zypper addrepo -fg https://repo.easysys.io/easybackup/stable/redhat easybackup
    ```

    On the machine that will hold the backups:

    ```bash
    sudo zypper install easybackup-server
    ```

    On each machine to back up:

    ```bash
    sudo zypper install easybackup
    ```

The server starts right away, and again with the machine. The client does
nothing until you [register it](getting-started.md#2-register-a-machine).

!!! warning "Create the administrator account right away"
    Open `https://<the server's address>:8787` as soon as the server is
    installed. Until the account exists, anybody who can reach the server can
    create it.

If the server's machine has a firewall, let the others in on port 8787:

=== "Debian / Ubuntu / Raspberry Pi OS"

    ```bash
    sudo ufw allow 8787/tcp
    ```

=== "RHEL / Fedora / openSUSE"

    ```bash
    sudo firewall-cmd --permanent --add-port=8787/tcp && sudo firewall-cmd --reload
    ```

## macOS and Windows

Download the newest client and open it:

- [macOS](https://repo.easysys.io/easybackup/stable/macos/) 11 or later, one
  installer for Apple silicon and Intel
- [Windows](https://repo.easysys.io/easybackup/stable/windows/) 10 or later,
  64-bit

Both add the EasyBackup app and the `easybackup` command. `SHA256SUMS` beside the
installers lists their checksums, signed with the key in `key.gpg`.

!!! note "Your system will warn about an unknown developer"
    The installers are not signed with a certificate from Apple or Microsoft. On
    macOS, allow it under **System Settings → Privacy & Security**. On Windows,
    choose **More info**, then **Run anyway**.

The server runs on macOS and Windows too, but has no installer there. Take
`easybackup-server` out of the archive on the
[releases page](https://github.com/easysysio/EasyBackup/releases) and start it
with `--data <directory>`.

## Supported systems

| System | Processor | Client | Server |
| --- | --- | --- | --- |
| Linux | 64-bit Intel/AMD and 64-bit ARM | Commands | Package |
| macOS 11 and later | Apple silicon and Intel | Window and commands | Archive |
| Windows 10 and later | 64-bit Intel/AMD; Windows 11 on ARM runs it too | Window and commands | Archive |

A Raspberry Pi needs the 64-bit Raspberry Pi OS.

## Upgrading

On Linux, both parts upgrade with the system's other packages. On macOS and
Windows, install the newer version over the old one. Settings are kept, and a
running service is restarted.

!!! warning "Do not go back to a server before 0.1.3"
    Since 0.1.3 the server [compresses](web.md#compression) what it stores. Older
    versions do not see compressed data, so they cannot restore those backups.
    Updating again brings them back.

## Removing

Use the package manager or, on Windows, the list of installed apps. The client's
settings are kept, except by `apt purge`. On macOS:

```bash
sudo easybackup --system agent uninstall
sudo rm -rf /Applications/EasyBackup.app /usr/local/bin/easybackup
sudo pkgutil --forget io.easysys.easybackup
```

Removing the server leaves the backups in `/var/lib/easybackup`, even with
`apt purge`. Deleting them is up to you.
