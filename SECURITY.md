# Security

Milliways logs in to servers, so please read this before trusting it with yours.

## Reporting a problem

Do not open a public issue. Use **Security → Report a vulnerability** in this repository on GitHub, which
only the maintainers can read. Say which version (commit) and system you use, and how to repeat it.
Leave out real passwords, keys and server addresses.

This is maintained in spare time: there is no promised response time and no bounty. Only the newest
version gets fixes.

## State

Version 0.1, **not reviewed by an independent security expert**. SSH comes from
[`russh`](https://github.com/Eugeny/russh). The sync protocol is our own, put together from SPAKE2
(`spake2`) and Noise (`snow`); treat it as experimental. You do not have to use it.

## What the app does

- **Private keys** are read where they are and never copied or sent, by sync neither.
- **Passwords** are saved only if you check the box, in the macOS Keychain or the Secret Service.
  Without one they are asked for each time and never written to disk.
- **Server keys** are checked against `known_hosts` before any login. A changed key stops the
  connection until you type "replace". An unknown one is shown for you to confirm, unless your own
  `~/.ssh/config` has `StrictHostKeyChecking no`.
- **Sync** listens on TCP port 28722 only on the Tailscale address and only while the Sync page is open.
  It is encrypted and starts with a one-time code; three wrong attempts replace the code. It sends
  servers, snippets and saved passwords to the other computer.
- **No telemetry**, no account and no server of ours.

## What to know

- Servers, user names and snippets are in `~/.config/milliways`, readable only by you but **not
  encrypted**. Do not put passwords into snippets.
- Server files you open are copied to this computer's cache folder, readable only by you.
- Opening a server's ports looks for its Docker containers. If your user may not use Docker, it tries
  `sudo -n docker`, which works only where sudo asks for no password. It only lists.
- A server that needs a Tailscale exit node sends **all** traffic of this computer through that node
  while it is connected.
- Google Cloud uses the login of your own `gcloud`. The app changes nothing there.
- Programs running as your user can read what you can. The app does not protect against them.
- The macOS app is signed only for the computer that built it. Build it yourself and do not trust
  binaries from elsewhere; we publish none.
