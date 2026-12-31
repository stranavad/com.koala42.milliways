# Status

State on 2026-12-25: version 0.1.0, everything in `SPEC.md` is implemented, including the wishes
from the user's first use: dragging files, opening server files, port forwarding without setup,
terminals of different servers side by side. The interface was rebuilt after the user's design
system on the same day, and then the code was sorted into layers and modules, so that it can take
more than terminals.

## Checked

- 258 automated tests pass on macOS and Arch, 8 more are ignored by default (below). Some 90 of them use
  the real window without showing it (`src/ui_tests/`), with servers and programs of their own. Not
  among them: a successful sync between two windows, dragging borders, and files dragged between the
  sides or out of the window.
- The new interface in screenshots on macOS (`dev/visual/run.sh`): every page, long and foreign names,
  900 x 600, all questions of a login, a lost connection, two exit nodes, dragging servers, files and
  borders. Before the redesign also a terminal in a virtual Wayland session on Arch.
- Dragging with a real mouse on macOS: a file and a folder of a server into Finder, a local file into
  Finder, a file from Finder to a server; also with the Finder window lying over the app, and
  dropping a Finder file on a terminal. Finder keeps both files if the name is taken.
- Opening a server file, changing the copy and uploading it, with a stand-in for the editor.
- Speed over Tailscale and over a simulated phone hotspot (below).
- Exit node: switched on and restored on a real tailnet.
- Sync between a Mac and an Arch computer over the local network, with throwaway data. Pairing was
  changed after that and is covered only by automated tests since.
- Import from a real `~/.ssh/config`, without saving.
- Google Cloud: a real machine with OS Login, through IAP, and a PostgreSQL container on it whose port
  is not published, up to its first answer. Connected after 2 s, ports listed after 2.6 s.
- `Milliways.app` builds and starts; `makepkg` builds the Arch package.

## Never tested

- Taking over the files and passwords of a real Terminus: only with invented ones.
- Building on Arch since the app was renamed on 2026-12-31.
- The new interface with a real mouse, on a real screen of Linux, and with an input method.
- Google Cloud since addresses are looked up one by one: only with a stand-in for `gcloud`.
- Quitting during a real transfer.
- Google Cloud machines without OS Login, and the real `gcloud` on Linux.
- File transfer speed through IAP; `gcloud` recommends installing NumPy for it.
- Reconnecting after a real server reboot (only a cut connection was simulated).
- Saving passwords in the real macOS Keychain, KWallet or GNOME Keyring.
- Dead keys, Czech accents, and copy and paste with a physical keyboard.
- Sync over Tailscale itself.
- Files on Linux, including dragging files in and out, and opening them with `xdg-open`.
- Dragging into programs other than Finder.
- A real phone hotspot; the simulated one has 2/1 Mbit/s, 70 to 130 ms each way and stalls.
- Installing either package.

## Known limits

- On Linux, files of a server cannot be dragged out of the window, only local ones, and those only on
  Wayland; use Download. X11 only takes files in. This is what GPUI offers.
- There is no local echo: on a slow line a typed letter appears after one round trip.
- Files and ports cannot be placed beside terminals.
- No `ProxyCommand`, host certificates, agent forwarding, or remote and dynamic forwards.
- Both computers need the same version of the sync protocol; since 2026-12-25 it is 2.
- A firewall that blocks TCP port 28722 stops incoming sync; press Sync on that computer instead.
- A server whose key is known only under its Google Cloud address may appear as unknown when one of its
  other addresses answers first. The app asks then; it trusts nothing by itself.
- While the sync page is open, a computer that greets and then goes silent can block others from
  connecting for up to 30 s. It cannot read or change anything.
- The macOS app is signed ad hoc, so macOS may ask about Keychain access again after a new build.

## Decisions

- The app is called Milliways, as Terminus was too close to Termius and other terminal programs. Old files are
  copied and not moved, so that the old app still works beside it.
- Google Cloud goes through the `gcloud` command, so the app has no Google login of its own.
- Containers are reached at their address inside the server, so nothing has to be published there.
- Addresses are tried almost at once, with a head start for the first, because the local one is faster
  but often missing.
- Edited files are uploaded only after a click, because uploading each save can break a live server.
- Terminals use a receive window of 64 KiB, so that Ctrl+C takes effect soon on a slow line. File
  transfers and forwarded ports use 8 MiB; with 2 MiB downloads were three times slower.
- The interface follows the user's own design system. Servers with their sessions replace tabs, so that
  it is always clear what runs where.
- The group field never decides by itself: Enter saves what is typed, unless a row was chosen, so that
  a new group may be part of the name of another.
- Closing a server's ports page switches its ports off, as closing a terminal ends it.
- On Linux the search is Ctrl+Shift+K in terminals, as shells use Ctrl+K.
- While dragging files, the target is framed instead of covered, because folders in it are targets too.
- Inter and JetBrains Mono are part of the app, so that it looks the same everywhere.
- Reconnecting is automatic because the servers are often rebooted after updates.
- Modules are two enums and three small traits (`src/module.rs`), not plugins: the compiler then names
  what is missing. One crate is enough until something without a window needs the core.
- Remembered ports sync by a time of their own, as opening a port must not undo an edit made on the
  other computer.
- Sync is started by hand and sends hosts, snippets and passwords, never private keys.
- An exit node applies to the whole computer; Tailscale cannot limit it to one connection.
- The code is under AGPL-3.0-or-later, so that changed versions stay open. No binaries are published: the
  app is not notarized, and they would have to carry the licenses of all dependencies.
- Interface ideas rejected in review: dividers, more borders, uppercase headers.

## Speed

Measured with `src/link_tests.rs`. Terminal: opening, echo of a key (median), Ctrl+C during a flood
of output. Before is the version from 2026-12-23.

| | Tailscale, direct | | Hotspot, simulated | |
|---|---|---|---|---|
| | before | now | before | now |
| Open a terminal | 165 ms | 179 ms | 1.7 s | 1.7 s |
| Echo | | 11 ms | 205 ms | 205 ms |
| Ctrl+C | 227 ms | 22 ms | 9.5 s | 0.26 s |
| Output | 29 MB/s | 3.4 MB/s | | |
| Upload, MB/s | about 15 | 14 to 18 | 0.10 | 0.10 |
| Download, MB/s | 6 to 10 | 28, at times 10 | 0.19 | 0.19 |

The hotspot's transfer speeds are the limits of the line. The real line varies a lot; OpenSSH's own
`sftp` got 7 to 27 MB/s on it.

Many small files over a line with 20 ms round trip, simulated with the tests' own server: 1000 uploaded
in 9.9 s before 2026-12-25; since then 500 take 1.4 s up and 0.9 s down, as 64 are copied at once
instead of 16 and folders are created together. Terminals on the hotspot are as fast as before.

## Ignored tests

Run with `cargo test -- --ignored NAME`; never all at once.

- Tests that need `sshd` fail without it, unless `MILLIWAYS_SKIP_SSHD` is set.
- `real_config`: prints what would be imported from this computer's `~/.ssh/config`.
- `real_exit_node`: switches this computer's exit node; needs `MILLIWAYS_EXIT_NODE`.
- `real_gcloud`: reaches a PostgreSQL container on a real machine, only reading; needs
  `MILLIWAYS_INSTANCE` and `MILLIWAYS_CONTAINER`.
- `between_computers`: sync of invented data, see the comment in `src/core/sync/tests.rs`.
- `throughput`: measures SFTP speed.
- `over_a_hotspot`: speed over a simulated bad line; run with `--release` and `--nocapture`.
- `over_a_real_link`: the same over a real one, with the user's own login; needs `MILLIWAYS_SERVER`.

## Helpers in `dev/`

- `visual/run.sh`: runs the app in the background with invented hosts and saves screenshots to
  `target/visual/shots`. All `*.txt` beside it run at the same time; a `.json` of the same name gives the servers.
  `visual/sheet.swift` tiles them: `swift dev/visual/sheet.swift out.png COLUMNS WIDTH in.png...`
- `arch.sh`: runs a command on the source copied to an Arch computer. To build the package there:
  `dev/arch.sh 'cd packaging/arch && makepkg -fd'`; `-d` because its Rust is not from pacman.
- `check.sh`: format, lints and tests at the same time. Clippy builds in `target/clippy`.
- `agy-review.sh`: review by the Antigravity CLI. Up to seven files at a time worked. About half of what
  it reports with high confidence is wrong, so check each point in the code.
