# SSH: servers in the panels (design, approved 2026-12-10)

## Intent
Work on a server from Rust Commander: its files in a panel like a drive, and a console on it
in a tab. The user's words: an SSH console "as a panel in the drives", then "console and
files at once".

## Behaviour
### The button
- An `ssh` button at the end of each drive bar. It opens a menu: the servers, each with
  **Files** and **Console**; then PowerShell and cmd (a local console in the panel's
  folder); then Add Server.
- Servers come from `~/.ssh/config` (host names without wildcards; the file is only read)
  and from our own list in `RustCommander.ini` (name, host, user, port, key file). No
  password is ever saved.
- What is picked opens as a new tab of that panel. A drive button or another tab brings the
  local files back; the connection and the console go on meanwhile.

### Files
- The tab lists the server's folder, starting at the home folder. The path bar shows
  `server:/path`. The Attr column shows permissions (`rwxr-xr-x`).
- F5 copies and F6 moves between the server and a local folder, both ways, with our copy
  windows: progress, pause, queue, conflicts. F6 within one server renames or moves there.
- F3 views and Enter opens a downloaded temporary copy. F4 edits one, and offers to upload
  it when it has changed, as for files in a zip.
- F7, Shift+F6 and F8 work. There is no Recycle Bin on a server, so F8 always asks.
- F11 opens a console on the server in the folder shown.
- The list refreshes after our own operations and on Ctrl+R; servers do not report changes.
- A lost connection says so in the panel; Ctrl+R connects again. After a restart a server tab
  is there but connects only when it is used.

### Console
- A real terminal: colors, full-screen programs (`vim`, `htop`), scrolling back 10,000 lines,
  resizing with the panel. Mouse selection; Ctrl+Shift+C / Ctrl+Shift+V copy and paste.
- While it has the focus all keys go to it, F-keys and Tab too, except Ctrl+Tab (next tab)
  and Ctrl+` (over to the other panel).
- When the program ends the tab says so and Enter starts it again. Closing a tab with a
  running program, or the app, asks first. Consoles are not reopened at the next start.

### Connecting
- Windows' own `ssh.exe` makes every connection, so keys, the agent, `~/.ssh/config`, jump
  hosts and known hosts work as in a terminal.
- Files: our dialogs ask for a password, a key's passphrase, a one-time code, and whether to
  trust a new server (its fingerprint shown). A changed server key is refused, with ssh's own
  warning. A password is kept in memory while a tab of that server is open.
- Console: ssh asks in the console itself.

## Non-goals (this round)
Copying straight between two servers; dragging from a server to Explorer; search, folder
compare and archives on a server; changing permissions; FTP; an embedded console on Windows
10 before 1809 (F11/F12 open windows there as now).

## Approaches
- **`ssh.exe` for the connection, our own SFTP client over it, a terminal library for the
  console (chosen).** Nothing secret is handled by us beyond passing a password on, no new
  cryptography in the exe, and the user's existing ssh setup works unchanged. Costs: files
  and console are two connections; ssh must be installed (Windows 10 1809+ has it).
- An SSH library in the exe (`russh`): one connection for both. We would have to read keys,
  config, known hosts, the agent and jump hosts ourselves, and answer for their security; it
  also brings an async runtime.
- Mounting the server as a drive letter (SSHFS + WinFsp): no SFTP work at all, but a driver
  to install, and a slow server freezes everything that touches the drive.

## Checked
- `ssh` 9.5 on this computer asks for passphrases through `SSH_ASKPASS` with
  `SSH_ASKPASS_REQUIRE=force`, so our dialog can answer (tried with a throwaway key).
- Git for Windows brings `sftp-server.exe`, which speaks SFTP over pipes: the client can be
  tested without a server.
- Archives already are folders that are not on a disk: listing, extracting to a temp copy for
  F3/F4, and copy jobs with such a source or target have their place in the code.

## Safety
- A server is not trusted: names it sends that hold `\`, `/`, `..` or characters Windows does
  not allow never become a path outside the target folder; they are renamed or refused.
- Deleting a folder tree never follows links.
- An upload goes to a temporary name and then replaces the file, so a broken connection
  leaves the old one whole. The old file's permissions are kept.
- A server's location is a type of its own, so it cannot reach a Windows file function.
- Server names go to `ssh.exe` after `--`, so none is taken for an option. The folder of a
  console is quoted for the server's shell.
- The console cannot write the clipboard by itself (OSC 52 is ignored).
- The program asking for the password is our own exe; it takes requests only from the ssh it
  was started for (a one-time token in the environment).

## Builder's calls
- `sc-core::sftp`: protocol 3, blocking, several requests under way at a time, over any pair
  of streams (tests: `sftp-server.exe` if there is one, and a scripted server).
- `sc-core::remote`: server list, reading `~/.ssh/config`, locations (`server`, bytes of the
  path: a server's names need not be UTF-8).
- `sc-app::terminal`: ConPTY and `alacritty_terminal` (the terminal Zed uses) for the screen;
  painting is ours.
- Copy jobs get a remote source or target next to their archive ones.

## Changed while building
- A password is not kept in memory at all: the connection is shared by the tabs and jobs of a
  server, so it is asked for once for each connection.
- The Attr column shows permissions as a number (`755`): the column is narrow.
- The menu has Files and Console under each server.

## Order
Two pull requests, each useful alone:
1. The console, with the button and the servers.
2. The files.
