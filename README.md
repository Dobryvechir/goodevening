# Goodevening Manager (gm)

A two-panel console file manager for **Windows, Linux and macOS**, written in
Rust. It was inspired by Midnight Commander and Far Manager. It has taken the best from both
Midnight Commander and Far Manager, and added new features, and can run on Windows, Linux and MacOS.

```
╔n═════════════════════ C:\demo ══════════════════════╗
║           Name            │   Size   │  Date  │Time ║
║..                         │      <Up>│        │     ║
║sub                        │  <Folder>│30.10.26│19:40║
║alpha.txt                  │        26│30.10.26│19:40║
║beta.rs                    │        13│30.10.26│19:40║
╟───────────────────────────┴──────────┴────────┴─────╢
║alpha.txt                           26 30.10.26 19:40║
╚══════════ Bytes: 39, files: 2, folders: 1 ══════════╝
```

## Downloading ready application for Windows, WSL, Linux.
 
   You can choose between building the application by yourself or downloading ready builds at
   our site https://movna-hatka.com/software/

## Building

Before building you must install the Rust toolchain.

```sh
cargo build --release          # the binary is target/release/gm (gm.exe on Windows)
cargo test --workspace
```

The Rust toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it
automatically. A C compiler is needed for the bundled SQLite and the
bzip2/xz decoders (MSVC on Windows, `cc` on Linux/macOS).

Step-by-step guides for installing the toolchain, building and distributing:
[Windows](docs/build/WindowsBuild.md),
[Ubuntu / WSL](docs/build/WSLUbuntuBuild.md),
[macOS](docs/build/MacOSBuild.md).

## Running

```
gm [options] [left_folder [right_folder]]
gm [options] --client=<file> [left_folder [right_folder]]
gm [options] --client-push=<file> <command line>
gm [options] --server=<file> [folder]
gm --e|--d|--pe|--pd <key_file> <input_file> <output_file>

  -v <file>          open the file in the viewer
  -e[line] <file>    open the file in the editor
  -p, --portable     keep settings in gm-profile next to the executable
  --profile <dir>    use <dir> for settings and state
  --lang <name>      interface language (English, Norwegian, Ukrainian, …)
  --colors <mode>    auto, 16 or truecolor
  --pos <where>      move and resize the console window (see below)
  --lpath <dir>      current folder of the left panel (see below)
  --rpath <dir>      current folder of the right panel (see below)
  --client=<file>    send commands to the queue <file> instead of running them
  --client-push=<file>
                     add a command to the queue <file> (see below)
  --server=<file>    run commands from the queue <file> (see below)
  --keytest          show how key presses are decoded (for bug reports)
  --e, --d, --pe, --pd
                     encode / decode a file with a key file (see below)
```

### Encoding files (`--e`, `--d`, `--pe`, `--pd`)

`gm --e key_file input_file output_file` encodes `input_file` into
`output_file`, `gm --d` decodes it back. gm then only runs as this command
line utility (no panels). The result is byte for byte the same as
`python codec.py e|d key_file input_file output_file`.

The key file is scanned for `*`, `+`, `^`, `$`, `#` and `@`, each followed by hex digits;
the operations are applied in key order when encoding and undone in reverse
order when decoding:

| Op | Meaning |
|---|---|
| `^<hex>` | `data[i] ^= code[i % len]` (absolute file position) |
| `+<hex>` | `data[i] = data[i] + code[i % len]` (mod 256) |
| `*<hex>` | big-endian 2-byte numbers forming a permutation of 0..N-1; every full block of N bytes becomes `new[j] = old[code[j]]` |
| `$<hex>` | inserts the bytes at the very beginning of the file |
| `#<hex>` | appends the bytes at the very end of the file |
| `@<hex>` | checksum: appends the N-byte sum of the original data (see below) |

`@` reads at most 4 hex digits (further digits are skipped) as a number N,
which must be a power of 2 (`@1`, `@2`, `@4`, `@08`, …, `@8000`); otherwise
the `@` is ignored. Only the first valid `@` counts, wherever it is in the
key, and it runs before all other operations: the original data is split into
N-byte big-endian words (the last one padded with zeros) and their sum modulo
2^(8·N) is appended as N bytes. `@08` thus appends the 64-bit sum of all
8-byte words. Decoding removes these N bytes, sums the decoded data again and
reports the file as corrupted (nothing is written or opened) when they differ.

`$` and `#` count only before the first or after the last of the `^`, `+`,
`*` operations; between them they are ignored. Leading `$`/`#` bytes are added
first and then transformed together with the data by `^`, `+`, `*` (positions
count from the new beginning); trailing ones are added to the result as they
are. Decoding checks and removes these bytes: if they do not match, the file
is reported as corrupted and the output file is not written (an existing one
is left unchanged).

`--pe` / `--pd` first ask for a password (hidden; read as one line when stdin
is redirected) and unmask the key file with it: `key[i] ^= password[i % len]`.

#### Encoded archives in the panels

**F9 → Commands → Encoded archives** (just above **Module commands**) lists
the configured encoded archives and adds (Ins/+ or *Add new configuration…*),
changes (Enter) or deletes (Del) them. They are saved in `settings.toml`
right away:

```toml
[[encoded_archives]]
newExtension = "zipx"       # up to 7 characters
originalExtension = "zip"   # up to 7 characters
passwordProtected = true    # --pd / --pe
keyFile = "zipx.key"        # relative to the settings folder, or absolute
```

F3, F4 and Enter on a file named exactly `*.<newExtension>` decode it (as
`gm --d`, or `gm --pd` after asking for the password) into a private
temporary folder as `*.<originalExtension>` and open that copy in the viewer,
the editor, or (Enter) as an archive panel / with the system's program.
Whenever the copy is saved (F2 in the editor, files added to or deleted from
the archive panel, or another program writing it), gm encodes it back over
the original (as `gm --e` / `gm --pe`). The password is asked once per file
and kept in memory only, until the decoded copy is deleted.

A decoded copy is deleted (with its folder) as soon as gm no longer uses
it: when its viewer or editor is closed, or when its archive panel is left
(after the last change was encoded back). A copy opened with another
program is first left alone for 10 seconds, since that program starts in the
background; after that, gm tries to delete it after every key press and every
idle second. A copy that is locked (still open in a program) is silently kept
and tried again later. A copy whose encoding failed is never deleted, so the
changes are not lost. Anything left is deleted when gm exits.

### Command queue (`--client`, `--client-push`, `--server`)

One gm can run commands that other gm calls send to it, through a queue
file. `<file>` is a file name in the settings folder, the folder that holds
`settings.toml` (see the end of this section; `--profile` and `--portable`
change it). Both sides lock the file for each access, so any number of
clients and a server can use the same queue at the same time.

**`gm --client-push=<file> <command line>`** does not start the file manager and
does not run anything itself. It locks the queue file (creating it if
needed), reads it, appends the command line as a new last line, unlocks the
file and exits. Everything after `--client-push=<file>` is the command line, so
put the other options (`--profile`, `-p`) **before** it. Quote the command
when it contains shell operators (`&`, `|`, `>`, …), otherwise the calling
shell takes them. Line breaks in the command become spaces.

**`gm --client=<file>`** starts the file manager as usual, with all its
functions, but in *server execution mode*: whatever gm would run through the
shell is not run but added to the queue file, exactly like
`gm --client-push=<file> <command line>` does. This covers commands entered
on the command line at the bottom and files started from the left or right
panel (Enter or a double click); file associations and the user menu queue
their expanded command lines. Each such command is queued with a `cd` to the
folder of the active panel in front of it, so the server runs it where gm
would have: typing `cargo build` in `D:\Projects\demo` queues
`cd /d "D:\Projects\demo" && cargo build` (`cd '<folder>' && …` on Linux and
macOS). A file that is not executable is queued as the command that opens it
with the associated program (`start "" "<path>"` on Windows, `open` on macOS,
`xdg-open` elsewhere). Commands that gm handles itself still work normally:
`cd`, `pushd`/`popd`, drive changes, `exit`, module prefixes such as `proc:`,
the viewer and the editor.

**`gm --server=<file>`** does not show the panels or any window of gm; it
uses the console as a plain screen. It creates the queue file if needed and
waits until the file is not empty (it checks every 0.2 s). Then it locks the
file, reads the first line, removes it from the file and unlocks it, and runs
the line through the user's shell (`%ComSpec%` / `cmd.exe` on Windows,
`$SHELL` / `/bin/sh` elsewhere) in the folder the server was started in, or
in the folder given with `--lpath <dir>` (or as `folder`) when there is one. The
console shows the command itself, as `<folder>> <command>`, followed by all
its output; a non-zero exit code is shown as `[exit code N]`. Commands run one
after another, in the order they were queued; empty lines are skipped. The
server runs until it takes the command `exit_gm_server` from the queue (then
it deletes the queue file and exits; commands queued after it are lost with
the file), or until it is stopped with Ctrl+C or by closing the console.
`gm --client-push=<file> exit_gm_server` stops a server from any console.

```
gm --server=jobs.txt                           # in one console
gm --client-push=jobs.txt cargo build          # in any other console
gm --client-push=jobs.txt "dir /b & echo done" # quoted: & goes to the server
gm --client=jobs.txt                           # panels; Enter sends to the server
```

**F9 → Commands → Execute in other terminal** sets up a server and a
client in one step (see
[Running commands in a second terminal](#running-commands-in-a-second-terminal)).

```
C:\Projects\demo> cargo build
   Compiling demo v0.1.0 (C:\Projects\demo)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.52s
```

The queue is a plain text file with one command per line, so it can also be
filled by other programs, as long as they lock it the same way (or write it
in one go).

### Panel folders (`--lpath`, `--rpath`)

By default each panel opens the folder it showed when gm was last closed
(saved in the settings), or the current folder if that one no longer exists.
`--lpath <dir>` sets the current folder of the left panel and
`--rpath <dir>` the one of the right panel, overriding the saved settings.
Either can be given alone; the other panel then starts as usual.
They also take priority over the positional `left_folder`/`right_folder`.
Relative paths are resolved against the current folder; gm exits with an
error if the path is not an existing folder.

```
gm --lpath C:\Projects --rpath D:\Backup
gm --rpath ../other        # left panel as usual, right panel in ../other
```

### Console window position (`--pos`)

`--pos` moves and resizes the console window when gm starts:

| Value | Window |
|---|---|
| `f` | full size (maximized) |
| `n` | normal: as the system opened it (same as no `--pos`) |
| `l` | left half of the screen |
| `r` | right half of the screen |
| `t` | top half of the screen |
| `b` | bottom half of the screen |
| `lt` or `tl` | left top quarter of the screen |
| `lb` or `bl` | left bottom quarter of the screen |
| `rt` or `tr` | right top quarter of the screen |
| `rb` or `br` | right bottom quarter of the screen |

Example: `gm --pos l` in one console and `gm --pos r` in another.

Halves and quarters are taken from the work area of the screen that holds
the window (the taskbar, Dock or panels are excluded). Positioning is best
effort; where the system does not allow it, the option is silently ignored:

* **Windows**: the classic console window and Windows Terminal (the whole
  Terminal window moves, with all its tabs).
* **WSL**: the Windows console or Windows Terminal window, through
  `powershell.exe` (the window moves a second or two after gm starts).
* **macOS**: Terminal and iTerm2 through AppleScript; other terminals through
  System Events (needs the Accessibility permission), then xterm window
  sequences.
* **Linux on X11**: `wmctrl`, or `xdotool` (with `xprop`, `xwininfo` and
  `xrandr` for the work area and monitor) when installed; otherwise xterm
  window sequences (xterm, and terminals that support them). Wayland does not
  allow applications to place windows, so there only terminals that accept
  xterm window sequences react.

#### Moving the window while gm runs

The same positions are available at any time from the menu:
**F9 → Commands → Terminal position**. It opens a menu in the middle of the
screen with these items:

| Item | Same as |
|---|---|
| Full screen | `--pos f` |
| Left half | `--pos l` |
| Right half | `--pos r` |
| Top half | `--pos t` |
| Bottom half | `--pos b` |
| Left top | `--pos lt` |
| Left bottom | `--pos lb` |
| Right top | `--pos rt` |
| Right bottom | `--pos rb` |

Choosing an item moves and resizes the console window exactly as the
matching `--pos` value does at startup, and the panels are redrawn for the
new size. Where the system does not allow it (see the list above), nothing
happens.

#### Several gm windows side by side

**F9 → Commands → Multiple terminals** splits the screen between several
independent gm instances. It opens a menu in the middle of the screen:

| Item | This gm moves to | New gm instances |
|---|---|---|
| Left and right terminals | `--pos l` | one at `--pos r` |
| Top and bottom terminals | `--pos t` | one at `--pos b` |
| 4 terminals | `--pos lt` | three at `--pos rt`, `--pos lb`, `--pos rb` |

The running gm moves exactly as with **Terminal position**. Each new gm is
the same executable started in a new terminal window, as an independent
application, with

    gm --pos <part> --lpath <left folder> --rpath <right folder> --profile <profile> --lang <language>

so it opens with the same left and right folders, the same settings and the
same interface language. (A panel that shows no local folder, e.g. a network
panel, is not passed; the new gm then uses its saved folder.) Closing one gm
does not affect the others.

The new terminal window is opened with:

* **Windows**: a new console window, which is a new Windows Terminal window
  when Windows Terminal is the default terminal application.
* **WSL**: a new Windows console (or Windows Terminal) window running the same
  distribution (`cmd.exe /c start wsl.exe -d <distro> -e gm …`).
* **macOS**: a new iTerm2 window when gm runs in iTerm2, otherwise a new
  Terminal window.
* **Linux and other Unix desktops**: `$TERMINAL -e`, else the terminal gm runs
  in (kitty, Alacritty, WezTerm, Ghostty, Konsole, GNOME Terminal, foot), else
  the first one installed of `x-terminal-emulator`, `gnome-terminal`,
  `konsole`, `xfce4-terminal`, `mate-terminal`, `kitty`, `alacritty`,
  `wezterm`, `ghostty`, `foot`, `xterm`. Without a graphical session (no
  `DISPLAY` or `WAYLAND_DISPLAY`) no window can be opened.

If no terminal window can be opened, gm shows an error message. How well the
new windows are placed depends on the same system support as `--pos`.

#### Running commands in a second terminal

**F9 → Commands → Execute in other terminal** (just below **Multiple
terminals**) gives gm a second terminal for the programs it starts, using
the [command queue](#command-queue---client---client-push---server). It
opens a menu in the middle of the screen. What the menu shows depends on
whether gm is already in server execution mode (started with
`--client=<file>`, or connected earlier from this menu).

**Not connected.** The menu has four items:

| Item | This gm moves to | New gm (`--server`) at |
|---|---|---|
| Terminal at left | `--pos r` | `--pos l` |
| Terminal at right | `--pos l` | `--pos r` |
| Terminal at bottom | `--pos t` | `--pos b` |
| Terminal at top | `--pos b` | `--pos t` |

Choosing one of them:

1. Creates a new, empty queue file in the settings folder, with a name that
   no other file there has: `gm-queue-<process id>-<n>.txt`. The file is
   created with an exclusive "create new" call, so two gm instances never
   get the same name.
2. Moves this gm to the opposite half, exactly as **Terminal position**
   does.
3. Starts the same executable in a new terminal window (opened the same way
   as for **Multiple terminals**) with

       gm --pos <side> --lpath <folder> --profile <profile> --lang <language> --server=<queue>

   where `<folder>` is the folder of the active panel. A `--server` gm uses
   `--lpath` (or `left_folder`) as its current folder, so its prompt and the
   commands it runs start there.
4. Switches this gm to server execution mode with that queue, as if it had
   been started with `--client=<queue>`: commands typed on the command line,
   files started from the panels, file associations and the user menu are
   now run in the other terminal (each with a `cd` to the folder of the
   active panel in front of it).

If the new terminal window cannot be opened, gm shows an error message,
deletes the queue file it created and keeps running commands itself.

**Connected.** The menu has a single item, **Disconnect other terminal**.
Choosing it adds the command `exit_gm_server` to the queue file and leaves
server execution mode: gm runs commands itself again. The server first runs
the commands queued before `exit_gm_server`, then deletes the queue file and
exits (see `--server` above). This also applies when gm was started with
`--client=<file>`: the server of that queue stops. Choosing **Execute in
other terminal** again then offers the four positions and creates a new
queue.

Settings live in `%APPDATA%\gm`, `~/.config/gm` or
`~/Library/Application Support/gm`:

| File | Content |
|---|---|
| `settings.toml` | all options (also editable with `gm:config` or F9 → Options) |
| `state.db` | command/folder/view histories, file positions, folder shortcuts (SQLite, safe for several instances) |
| `keymap.toml` | key overrides, e.g. `[panels]` `"Alt+Q" = "Quit"` |
| `GmMenu.ini` | the global user menu (F2); a `GmMenu.ini` in a folder is its local menu |
| `<file>` of `--client`/`--client-push`/`--server` | the command queue, one command per line |
| `gm-queue-<pid>-<n>.txt` | queues created by F9 → Commands → Execute in other terminal (deleted by the server on Disconnect) |

Decoded copies of encoded archives live in `<temp>/gm-encoded-<pid>/` while
gm runs.

## What works

* **Panels**: file list with all ten view modes (Ctrl+0…9), Far column strings,
  sorting (Ctrl+F3…F12, natural order), selection (Ins, Shift+arrows, Gray
  `+ - *`, Ctrl+M), fast find (Alt+letters), highlighting rules, descriptions
  (`descript.ion`, Ctrl+Z), filters (Ctrl+I), info panel (Ctrl+L), tree
  panel (Ctrl+T), quick view (Ctrl+Q), hide/swap panels, drive/mount menu
  (Alt+F1/F2), automatic refresh, mouse.
* **File operations**: copy/move (F5/F6, Shift+F5/F6) with progress, speed,
  ETA, conflict dialog (overwrite / skip / rename / append / only newer /
  remember), error retry/skip; delete to the trash or permanently (F8,
  Shift+Del), wipe (Alt+Del), make folders (F7, several at once), hard and
  symbolic links (Alt+F6), attributes or Unix permissions (Ctrl+A), folder
  size (F3 on a folder).
* **Viewer** (F3): any file size (memory-mapped), text / wrap / word wrap /
  hex / dump modes, code pages with auto-detection (UTF-8, UTF-16, OEM, ANSI,
  KOI8…), search for text/hex/regex forward and backward, go to offset or
  percent, bookmarks, tail mode (Ctrl+F).
* **Editor** (F4): rope buffer, undo/redo, stream and vertical blocks,
  clipboard, search and replace (regex), go to line, code pages, line ending
  preservation and conversion (Shift+F2), read-only warning, external change
  detection, remembered positions, line numbers, F11 tools.
  Line endings: new lines follow the first line ending found in the file
  (CR+LF or LF); a new file, or one without line endings, uses the system
  default (CR+LF on Windows, LF elsewhere). **Ctrl+F8** opens the *Line
  endings* menu (`CR + LF` / `LF`): the whole file is converted to the chosen
  ending (undoable with Ctrl+Z) and new lines use it from then on.
* **Find File** (Alt+F7): masks, text/hex/regex content in all standard code
  pages, search areas, streaming results with Go to / View / Edit / Panel.
* **Command line**: shell execution on the user screen (Ctrl+O), `cd`,
  `pushd`/`popd`, history (Alt+F8, Ctrl+E/Ctrl+X), name insertion
  (Ctrl+Enter, Ctrl+F, Ctrl+[ ]), prefixes, `gm:config`, `gm:about`.
* **Menus and options**: F9 menu bar, F2 user menu with Far metasymbols
  (`!.!`, `!\`, `!?prompt?default!`, …), file associations, folder shortcuts,
  histories, screens list (F12, Ctrl+Tab), settings dialogs, colors,
  languages (all 13 of Far's translations plus Bulgarian, Danish, Dutch,
  Estonian, Finnish, French, Greek, Hebrew, Latvian, Norwegian Bokmål,
  Norwegian Nynorsk, Romanian, Swedish and Turkish), help (F1,
  from Far's help files, plus French, Greek, Norwegian Bokmål and Nynorsk
  translations).

### Built-in modules (Far plugins, compiled in)

Each module is a crate behind a Cargo feature of `gm-app` (all on by default):

| Feature | Replaces | What it does |
|---|---|---|
| `archive` | arclite | zip (browse/extract/add/delete), tar, tar.gz/bz2/xz, gz, bz2, xz as panels; Shift+F1/F2 |
| `temp_panel` | tmppanel | temporary panel (`tmp:`), Find File → Panel |
| `process_panel` | proclist | process list (`proc:`), F8 terminates, F3 details |
| `network_panel` | network | network drives/mounts (`net:`, drive menu) |
| `ssh_panel` | NetBox | SSH + SFTP: saved connections in the drive menu (`ssh:`), see below |
| `db_panel` | — | Databases: MariaDB and PostgreSQL tables and views as a panel, see below |
| `s3_panel` | — | S3 Storage: buckets and objects of S3-compatible servers as a panel (`s3:`), see below |
| `compare` | compare | compare folders (selects differing files) |
| `cmd_prefixes` | farcmds | `view:` `edit:` `goto:` `clip:` `run:` `whereis:` `link:` |
| `editor_tools` | editcase, brackets, autowrap, align, drawline | change case, matching bracket, wrap, align, frame |
| `panel_tools` | filecase, samefolder | rename case, same folder in the other panel |
| `shell_menu` | emenu | open with the system handler; Properties on Windows |

Build without modules: `cargo build -p gm-app --no-default-features`.

#### SSH + SFTP

Alt+F1/Alt+F2 → **SSH + SFTP** lists the saved connections (stored in
`ssh.toml` in the gm profile): Enter connects, Ins/+ adds, F4 edits, Del
deletes. A connection has a *machine name*
(`[user@]host[:port][/remote/folder]`, or `host:folder` relative to the
remote home), an optional *user* and an optional *password*. The password is
stored base64-encoded, which is not encryption; leave it empty to use keys.

Jump hosts are fully supported, as with `ProxyJump` / `ssh -J`. Without
anything set in gm, the `ProxyJump` of the machine in `~/.ssh/config` is
used: `ProxyJump a,bob@b:2200` (also `ssh://user@host:port`) connects to
`a`, then to `b` through `a`, then to the machine through `b`. Each jump
host is resolved by its own `Host` block (`HostName`, `User`, `Port`,
`IdentityFile`), and the first one also by its own `ProxyJump`, so chains
defined in the config work. `ProxyJump none` turns it off. A loop in the
config stops with an error after 16 jump hosts.

`ProxyCommand` is supported too: gm starts the command (through `$SHELL -c
"exec …"` on Unix, `cmd /c` on Windows) and runs the SSH connection over its
stdin/stdout, for example `ProxyCommand ssh -W %h:%p bastion` or
`ProxyCommand nc -X 5 -x socks:1080 %h %p`. The tokens `%h` (host name after
`HostName`), `%n` (name as typed), `%p`, `%r` (remote user), `%u` (local
user), `%d` (home folder), `%l` (local machine name) and `%%` are expanded
(also in `IdentityFile`); `ProxyCommand none` turns it off. The command's
stderr is shown if the connection fails, and the command is stopped when the
connection closes. It cannot ask questions (its console is not available while
gm runs), so it must log in with keys or the agent. As in `ssh`, only the
first of `ProxyJump` and `ProxyCommand` for a host counts, and a `ProxyCommand`
of the first jump host is used to reach it.

A saved connection can also set an *SSH tunnel* (stored as
`tunnel_machine`, `tunnel_user` and `tunnel_password`): the tunnel field
takes the same value as `ssh -J` (jump hosts separated by commas, or
`none`) and replaces the `ProxyJump` and `ProxyCommand` from the config
for the machine. The tunnel user is
used for jump hosts written without `user@`; the tunnel password is tried
first on each of them. Every jump host is logged in to with the same rules
as the machine (`known_hosts`, agent, keys, passphrase and password
dialogs), and each connection runs inside the previous one (a
`direct-tcpip` channel), so a machine only has to be reachable from the jump
host before it.

Connecting follows the rules of the `ssh` program: `~/.ssh/config` (`Host`,
`HostName`, `User`, `Port`, `IdentityFile`), the local user name when no user
is given, `known_hosts` (an unknown host is confirmed and added, a changed
host key refuses the connection). With no password set, the ssh-agent
(OpenSSH agent or Pageant on Windows) and the key files in `~/.ssh` are tried.
If a key file is encrypted, gm asks for its passphrase. If nothing works, or
the password is wrong, a password dialog opens.

When connected, the panel works like a local one: F5/F6 copy and move through
SFTP (also between two remote panels), Shift+F6 renames, F7/F8 create and
delete. F3/F4 download the file to a private temporary folder; each save in
the editor uploads it again. Command lines run on the remote machine in the
panel's folder, in a pseudo-terminal (like `ssh -t host 'cd folder && command'`).
`cd` changes the panel's folder. Enter on a file runs it remotely. Errors are
shown in a red box. `ssh:[user@]host[/folder]` on the command line connects
directly.

#### Databases

Alt+F1/Alt+F2 → **Databases** lists the saved configurations (stored in
`db.toml` in the gm profile): Enter opens, Ins/+ adds, F4 edits, Del deletes. A
configuration has a *host* (`host[:port]`, default ports 3306 and 5432), a *Db
name*, a *user*, an optional *password* (stored base64-encoded, which is not
encryption) and a *driver*: **MariaDB (>= 10.0)** or **PostgreSQL**. If the
server refuses the connection because the password is missing or wrong, a
password dialog opens. Other connection errors are shown in a message box.
Connections are not encrypted (no TLS).

When connected, the panel lists the user tables and views (PostgreSQL: of all
non-system schemas, `schema.name` outside `public`), sorted like files, with
*Type* and *Rows* columns. The output files below go to a private temporary
folder; editing and saving them never changes the database.

| Action | What happens |
|---|---|
| F3, Enter | columns, primary key, indexes, foreign keys (both directions) of a table, or the script of a view, in the viewer |
| F4 | `SELECT * … LIMIT 100` in the editor |
| Click | `SELECT count(*)`; the result goes to the *Rows* column |
| Ctrl+F, Ctrl+Enter | inserts the table name (quoted if needed) into the command line |
| Command line | runs the SQL (several statements separated by `;`); all results open in the editor |
| F5, F6 out | writes the first 100 rows to `<table>.txt` in the destination; F6 does not drop anything |
| F5, F6 in | text files under 1 MB run as SQL scripts, statement by statement; results and the first error (which stops the run) open in the editor. The script file is kept |
| F8 | always asks for confirmation, then `DROP TABLE` / `DROP VIEW` |

The connection is checked before every operation and opened again if the
server has closed it. Leaving the panel closes it.

#### S3 Storage

Alt+F1/Alt+F2 → **S3 Storage** lists the saved storages (stored in `s3.toml`
in the gm profile): Enter opens, Ins/+ adds, F4 edits, Del deletes. A storage
has:

- an optional *name*;
- an *endpoint*, `http[s]://host[:port][/route]`. `https` uses the
  certificates the system trusts;
- an optional *region* (`us-east-1` if empty);
- an *access key* and a *secret key* (if the secret key is empty or wrong, gm
  asks for it);
- an optional *folder*, `bucket[/folder]`, where the panel starts. Set it if
  the keys may not list the buckets;
- an optional *command token*, the `S3_EXEC_TOKEN` of the server.

The secret key and the token are stored base64-encoded, which is not
encryption.

The top level of the panel shows the buckets, below them are the objects as
files and folders. F5/F6 copy and move files and folders in both directions
(large files in parts; if some files fail, the rest are still copied and the
failures are listed), Shift+F6 renames or moves inside the storage (it copies
and then deletes, as S3 cannot rename), F7 creates a folder or, at the top, a
bucket, and F8 deletes. Deleting a bucket always asks first; F6 on a bucket
only copies it. F3/F4 work on a local copy, and each save in the editor uploads
it again. S3 has no folders: a folder disappears with its last file unless it
was created with F7. Existing files are overwritten without a question.
`s3:name[/bucket/folder]` on the command line opens a saved storage.

Command lines run on the server in the folder of the panel, if the server has
the `/_exec` extension and the token is set. Output and errors appear as they
come, typed lines go to the program, Ctrl+C ends it, Ctrl+Z or Ctrl+D closes
its input, and an exit code other than 0 is shown; a command ending with `&`
runs in the background. The token gives full access to the server's computer and
is sent as is, so use `https` outside a trusted network. Enter runs `.exe`,
`.com`, `.bat` and `.cmd` files on Windows servers and `.sh` and `.run` files on
others; it views all other files.

## Not included (by design)

Lua macros, the plugin API and DLL loading, Far 1.x/2.x compatibility,
printing. See [docs/parity](docs/parity/README.md) for the detailed status of
every subsystem, and `RUST_PORT_PLAN.md` (in the Far source tree) for the plan.

## Terminals

On Windows every key combination works (native console input). On Linux and
macOS gm enables the kitty keyboard protocol where the terminal supports it
(kitty, WezTerm, foot, Ghostty, iTerm2, Alacritty); elsewhere some Ctrl/Alt
combinations cannot be told apart. `Esc` followed by a digit works as
F1…F10. On macOS Terminal.app enable "Use Option as Meta key". See
[docs/terminal-keys.md](docs/terminal-keys.md).

## Workspace

```
crates/gm-app        the `gm` binary, arguments, module registry
crates/gm-core       window manager, event loop, commands, menus, options
crates/gm-term       crossterm/ratatui backend, keys, palette, headless test mode
crates/gm-ui         frames, menus, key bar, line editor, dialog engine, messages
crates/gm-text       widths, code pages, EOL, Far masks, natural sort, regex
crates/gm-vfs        provider trait + local file system
crates/gm-fs         copy/move/delete/mkdir/links engine
crates/gm-platform   Windows/Unix adapters (the only crate with `unsafe`)
crates/gm-panels     file list, tree, info and quick view panels
crates/gm-viewer     F3 viewer
crates/gm-editor     F4 editor
crates/gm-search     Find File
crates/gm-config     settings.toml and state.db
crates/gm-i18n       messages (generated from Far's farlang.templ.m4)
crates/gm-help       HLF help viewer
crates/modules/*     built-in modules
tools/*              one-time converters for Far's language, help and palette files
tools/i18n-check     lngcheck.py / hlfcheck.py: check translations against English
```

`cargo test -p gm-core --test scripted_ui -- --nocapture gallery` prints the
main screens and dialogs as text.

## License

BSD 3-Clause
