# Milliways v1

Personal SSH client for macOS and Arch Linux. Rust, GPUI, `russh`, `alacritty_terminal`.
Out of scope: Windows, mobile, accounts of its own, automatic sync, teams.

## Data

`~/.config/milliways/hosts.json`, version 2 (the version 1 bare array is migrated):

- Host: `id, name, group?, addresses[] (priority order), port?, user?, identity?, jump? (host id),
  exit_node?, forwards[] {local_port, remote_host, remote_port}, forwards_updated_at?, updated_at,
  deleted, password_updated_at?`. `forwards` are only remembered to be offered, never opened by
  themselves.
- Snippet: `id, name, command, updated_at, deleted`

Fields that only a newer version of the app knows are kept.

`settings.json` beside it holds what is not synced: accent color, text size and font of terminals,
whether the list shows addresses and stays visible, folded groups, and the five servers used last.
If it cannot be read, it is renamed to `settings.json.bad` and the defaults apply.

The app was called Terminus until 2026-12-31. If there is no folder `milliways` yet, the files in
`~/.config/terminus` are copied once, without locks and the exit node to restore; the old folder stays as it
is. Passwords and pairing keys saved under "terminus" are still read, and deleted along with the new ones.
Sync still uses the old name inside its protocol, so both versions understand each other.

Passwords live only in macOS Keychain / Linux Secret Service, keyed by host id.
Without a Secret Service they are asked for each time, never written to disk.

## Connecting

1. Exit node, if set, is switched on first (see Tailscale). Behind a jump host, that of the server
   dialed first counts, or else that of the server behind it.
2. Addresses are tried at once, each 300 ms after the one before it, and the first that answers is
   used. Through a jump host they are tried one by one. A server that accepts the connection but
   does not finish the handshake gets 5 s if there are other addresses, otherwise 30 s; never while
   a prompt is open. Google Cloud is asked about an address only when its
   turn comes, so a slow answer does not hold up the others. An unknown key waits up to 5 s for it, as
   the server may be known by that address.
3. No credentials are sent before the server's key is checked against `known_hosts` entries of
   *all* addresses of the host (address and port):
   - a match at any address is accepted;
   - otherwise, if any address has a key of the same type, it is a mismatch: skip to the next
     address with a warning, or fail if none is left. The final error shows both fingerprints and
     offers to replace the key after typing "replace";
   - otherwise it is unknown: ask, showing the fingerprint. With `StrictHostKeyChecking no` it is
     accepted and recorded without asking.
   Key types already known for the host are preferred during negotiation, as OpenSSH does.
4. A jump host is connected the same way, then tunnels with `direct-tcpip`. `ProxyJump` from
   `~/.ssh/config` works too. Cycles are an error.
5. Login: key files, agent, encrypted keys, keyboard-interactive, password. A saved password is
   used once for a password prompt; if rejected, the user is asked. After a successful login with
   a typed password it is saved if the box under the question was checked.
6. The steps (exit node, server to go through, address, key, login) are shown only after 400 ms, or when
   there is a question or a failure, which stands under the step where it happened.

## Auto reconnect

- A session that ends without the shell's exit status (connection lost, killed by reboot) is
  reconnected; a normal `exit` is not.
- The same holds for files and ports, without the keys.
- Keepalive every 10 s, lost after 3. Retry after 1, 2, 4, then every 5 s, for 15 minutes.
  Enter retries now, Escape stops. Scrollback is kept. A connection that lasted less than 30 s counts
  as another failed attempt.
- Passwords and passphrases typed during login are kept in memory for that pane only.
  Keyboard-interactive answers are kept only for a lone hidden prompt containing "password".
- A booting server may refuse logins, so a refusal is retried when the same credentials worked
  before: at most 3 times, 15 s apart, so as not to trip fail2ban. Then it stops.
- A changed host key stops it.

## Tailscale

Uses the `tailscale` CLI (also found inside Tailscale.app). Lists peers for picking addresses
and exit nodes. Exit-node use is reference counted across tabs; the setting found before the
first use is restored after the last one, also when the app quits. SFTP counts as use. If the
user changes the exit node meanwhile, theirs is left alone. A connection needing a different exit
node than the one in use fails with a message naming both; a terminal offers to close the others and
connect. After switching, wait until
`tailscale status` reports the node active. On a permission error show
`sudo tailscale set --operator=$USER`. A crash leaves a state file {previous, managed}; the next
start offers to restore only if the exit node still equals `managed`.

## Google Cloud

Uses the user's own `gcloud` and its login; it is also found when the app starts without the shell's
`PATH`. A page lists projects (the five opened last first, without those made for Apps Script), then
the machines of one. A running machine can be opened as terminal, files or ports, and any can be
added to the list of servers. Its address is `iap://project/zone/name`, which works wherever an address does,
also for a jump host. A jump host of its own is not used for it.

Such an address is connected to through `gcloud compute start-iap-tunnel`, with the key, known hosts
and user name `gcloud compute ssh` would use: the OS Login name if the machine or its project has OS
Login on, otherwise the local one. `~/.ssh/config` does not apply. Everything else, such as host key
checks and reconnecting, is as for other hosts. What is learned about a machine is reused for 5
minutes, unless its key has changed: then it may have been created anew and is looked up again.
Nothing is ever changed in Google Cloud: no key is registered, no API enabled, no machine started.
When a login is refused, the message has the command that registers the key.

## SFTP

A page with this computer on the left and the server on the right, on its own SSH connection. List, navigate, upload, download,
folders, rename, delete, new folder, progress, cancel. Asks before overwriting or deleting.
Overwrite questions have "apply to all". Transfers go to a temporary name and are renamed when
complete, using `posix-rename@openssh.com` where available. Rows can be dragged to the other side or
onto a folder there, and out of the window; files of other programs can be dropped on the server's
side. On macOS, files of the server are given to other programs as file promises: they are
downloaded once dropped. Quitting cancels transfers and waits up to 2 s until unfinished files are
removed from the server. Files dropped on a terminal open a files page that offers to upload them
into the folder chosen there. Names from the server containing
separators or equal to `..` are rejected; symlinks are not followed in recursive downloads.

## Opening files of the server

Double click or Enter downloads the file into a private folder in the user's cache and opens it in
the program chosen by the system, or a text editor if there is none. Copies are never executable,
and scripts always open in the text editor. The copy is checked every second; when it differs, a
bar offers to upload it. Nothing is uploaded without asking. If the server's file has another size
or time than when it was opened, a second question says so. The upload keeps mode and, if allowed,
owner. Closing the page or the window
asks first while there are changes not uploaded, or files still being copied or deleted. Copies are removed a
week after their last change.

## Ports

Not part of a server's settings. A server gets a connection of its own for it, made when its ports
are first shown. Ports it listens on are found with `ss` or `lsof`; any other can be typed as
`port`, `address:port` or `local:address:port`, in the field that also searches the list. Listens on
127.0.0.1 only. A port below 1024 gets 8000 added. For a port in use here, the first free one from
10000 above is taken (5432 becomes 15432), or else any. Change chooses the one here for one port
of one server, also while it is on, which moves it; an empty field means the same as there. It is
remembered with the port, and typing the port without a local one keeps it. Ports stay open while reconnecting,
until switched off, until the server's ports page is closed, or the app quits. The page of all open
ports lists also those used before. The connection is closed when no port is on and no page is open.

Ports of running Docker containers on Linux servers are listed too, published or not, by the names
Coolify gives them if there are any. Only names, images, addresses and ports are read, with `sudo -n`
if Docker needs it. A container is remembered as `docker:NAME`, without the deployment time Coolify
adds to names. Its address is looked up when something connects and trusted for 5 s, because a
restarted container may leave its address to another one.

## Interface

Follows the design system of the user (Claude artifact, 2026-12). Values are in `src/ui/theme.rs` and
components in `src/ui/widgets.rs`.

- The list on the left has all servers by group, with every open terminal, files page and ports page
  under its server, and the tools below. Exactly one row is selected. Clicking a server opens a
  terminal or goes to the open one; under the pointer or the keyboard focus its address gives way
  to Files, Ports and Edit. Servers opened by an address are under "Not in your list". A folded
  group still shows servers with something open.
- Under 1100 px, or if the user wants, the list hides while something is open; Cmd+B or the pointer
  at the left edge brings it over the contents. The smallest window is 900 x 600.
- Terminals form a tree of splits right or down, of any servers. Splitting offers this server and
  the others. A dragged server, list row or header lands on the nearest side of the terminal under
  it, shown while dragging. Panes stay at least 180 px wide or high if there is room; a double click
  on a border makes both sides equal. Panes under 420 px fold their buttons into More.
- Messages about a terminal lie below its text and never cover it.
- Adding and editing a server is one framed form in the middle of the page. Its group is typed or
  chosen: the field offers the groups there are and a new one. Enter takes a row chosen with the
  arrows or the pointer, or else saves what is typed.
- The mark and name of koala42 are small at the end of the list, not on the start page.
- Snippets are put at the prompt of the focused terminal without Enter.
- Nothing says "Loading" before 200 ms, and what was shown stays until something newer is there.
- A server being edited and an unsaved snippet are kept while something else is looked at, until they are
  saved or cancelled. Leaving a page returns to the session it was opened from.
  Escape leaves it, once no menu, question or field uses it.
- Questions over the window keep Tab inside. Deleting is never done by a mere Enter.
- Escape closes what lies over the window, then leaves the search or the question on a page, then the
  page. In a terminal it belongs to the remote program.
- Names that do not fit lose their middle, paths their start.

## Import

Adds concrete `Host` names (no wildcards) from `~/.ssh/config` and its includes, resolved with
`ssh -G`, skipping those already present. Ids are UUIDv5 of the alias, address, user and port, so
importing on both computers does not create duplicates, while different servers with the same alias
stay apart.

## Sync

Both apps are open. One shows a pairing code; the other enters it once. Listens only on the
Tailscale address, only while the sync page is open. The code is used through a PAKE; three wrong
attempts replace it. Pairing stores a shared key in the keychain, which authenticates and encrypts
later syncs; without a Secret Service, pair each time. The other computer is picked from the
Tailscale peer list. Both directions merge per record: newest `updated_at` wins, deletions
included; passwords merge separately by `password_updated_at`, and a missing one never deletes.
Remembered ports merge separately by `forwards_updated_at`, so that using a port on one computer does
not undo an edit made on the other.
More than 60 s of clock difference refuses to sync. Servers, snippets and passwords are sent;
private keys never are.

## Packaging

`Milliways.app` (macOS, ad-hoc signed) and a `PKGBUILD` with desktop file and icon.
