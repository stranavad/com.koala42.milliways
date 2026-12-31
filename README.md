# Milliways

SSH client for macOS and Linux: terminals, file transfer, Tailscale and sync between two
computers, without any cloud. Built on GPUI, `alacritty_terminal` and `russh`.

Made by [Koala42](https://koala42.com) for its own use and shared as it is: version 0.1, for macOS and Arch
Linux, with limited support. Read [`SECURITY.md`](SECURITY.md) before trusting it with your servers.

## Install

[`docs/INSTALL.md`](docs/INSTALL.md) has the steps from a fresh computer, and a
[prompt for an AI agent](docs/INSTALL.md#let-an-ai-agent-do-it) that does it for you. With Rust installed:

    packaging/macos/bundle.sh --install      # macOS, into /Applications
    cd packaging/arch && makepkg -si         # Arch Linux
    cargo run --release -- [-i KEY] [[user@]host[:port]]

## What it does

- **Servers** in groups, in a list on the left with everything that is open on each. Each can have
  several addresses, the first that answers is used: put the local one first and the Tailscale one
  second. `~/.ssh/config`, `known_hosts` and ssh-agent are used as OpenSSH would, and servers can be
  imported from `~/.ssh/config`.
- **Reconnects** by itself when the connection is lost or the server reboots, for 15 minutes.
  Enter retries at once, Escape stops.
- **Exit nodes**: a server may need a Tailscale exit node. It is switched on for all traffic of
  this computer while such a server is connected, then the previous setting is restored.
- **Search** (Cmd+K): servers, their files and ports, containers, snippets and every action with its
  keys. An unknown address can be connected to at once.
- **Terminals side by side**, also of different servers: the split buttons in a terminal's header
  offer all servers, or drag a server, a terminal from the list or a header onto half of a
  terminal. Dropped on the list, a terminal gets a place of its own again.
- **Ports** without any setup: open a server's ports, and switch on one that was found, or type
  another. No terminal is needed, and it stays open until switched off. Change gives it another port on
  this computer, which is remembered for that server.
- **Google Cloud**: choose a project and a machine, and open its terminal, files or ports. Uses your
  `gcloud` login and its IAP tunnels, so the machine needs no public address. It can be added to your list.
- **Containers**: a server's Docker containers are listed with its ports, by their Coolify names.
  Switch on a database's port to use it at `localhost`, even if it is not published.
- **Servers behind other servers** (jump hosts).
- **Files**: copies files and folders both ways, by buttons or by dragging, also from and to Finder
  and other programs. Files dropped on a terminal can be uploaded too. Deleting is permanent on
  both sides.
- **Opening server files** with a double click, in the program this computer uses for them. After
  you save, the app offers to upload the change, and warns if the server's file changed too.
- **Snippets**: saved commands, put at the prompt without running them.
- **Sync**: open the Sync page on both computers. The first time, type the code shown on the
  other one. Goes only over Tailscale, encrypted. Key files are never sent.
  If a firewall on one computer blocks TCP port 28722 (firewalld on Arch may), press Sync on that
  computer: it then makes the connection, and servers still go both ways.

Passwords are kept in the macOS Keychain or the Secret Service (KWallet, GNOME Keyring), the rest
in `~/.config/milliways`. The look (accent color, font and size of terminals) is chosen in Settings
and stays on each computer.

Limits are listed in `docs/STATUS.md`.

## Keys

Cmd+K also lists actions, with the keys of those that have some.

| | macOS | Linux |
|---|---|---|
| Search everything | Cmd+K | Ctrl+Shift+K, outside of terminals also Ctrl+K |
| Copy / paste | Cmd+C / V | Ctrl+Shift+C / V |
| Text size | Cmd +/-/0 | Ctrl+Shift +/-/0 |
| Another terminal on the same server | Cmd+T | Ctrl+Shift+T |
| New server | Cmd+N | Ctrl+Shift+N |
| Split right / down | Cmd+D / Cmd+Shift+D | Ctrl+Shift+D / E |
| Go to pane | Cmd+Alt+arrows | Ctrl+Shift+arrows |
| Snippets | Cmd+P | Ctrl+Shift+P |
| Show or hide the list | Cmd+B | Ctrl+Shift+B |
| Settings | Cmd+, | Ctrl+Shift+, |
| Close | Cmd+W | Ctrl+Shift+W |
| Next / previous in the list | Ctrl+Tab / Ctrl+Shift+Tab | same |
| Go to an open one, by its place in the list | Cmd+1..9 | |

Tab reaches every button outside of terminals. In files: Tab changes sides, Enter opens a folder or
file, Backspace goes up, F2 renames, F5 copies to the other side, Delete deletes. Shift+drag selects
text when the remote program uses the mouse.

## Code

`CLAUDE.md` says where things are and how to add to them, `docs/SPEC.md` what the app is meant to do,
`docs/STATUS.md` what was tested and what is known to be missing. `dev/check.sh` runs all checks.
`CONTRIBUTING.md` is for those who want to change something.

## License

Copyright (C) 2026 Koala42 and contributors. Free software under the GNU Affero General Public License,
version 3 or any later one, without any warranty; see [`LICENSE`](LICENSE). The license does not cover
the name and logo of Koala42: replace them in versions of your own.

Fonts in `assets/fonts` are under the SIL Open Font License.
