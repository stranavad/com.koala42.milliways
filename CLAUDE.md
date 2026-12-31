# Milliways

Personal SSH client for macOS and Arch Linux (Rust, GPUI), meant to grow into the entry point to
more of the user's infrastructure. Read before changing things:

- `README.md`: features and keys.
- `docs/SPEC.md`: intended behavior. Update it when behavior changes.
- `docs/STATUS.md`: what is done, what was never tested, known limits, decisions. Keep it current.
- `docs/INSTALL.md`, `SECURITY.md`: what others are told. Correct them when it stops being true.

## Commands

    dev/check.sh [test name]                    # format, lints and tests at once; before every commit
    dev/visual/run.sh [steps-file ...]          # screenshots with invented data (macOS); all without a file
    dev/arch.sh "cargo test"                    # the same source on the Arch computer in dev/arch-host
    packaging/macos/bundle.sh                   # target/Milliways.app; --install only if asked

Look at the screenshots after every interface change.

## Where things are

Lower layers do not know the ones above them; a test in `src/core/mod.rs` checks the first two.

| | |
|---|---|
| `src/core/` | Works without a window: `ssh/`, `sftp/`, `sync/`, `tailscale`, `gcloud`, `containers`, `hosts` (saved servers), `secrets` (keychain), `import`. No `gpui`. |
| `src/ui/` | The design system: `theme` (colors), `widgets` (controls), `menu`, `text_field`, `icons`, words. |
| `src/module.rs`, `src/actions.rs` | What a module is to the window; every action with its name and keys. |
| `src/pages/` | One file or folder for each page. |
| `src/terminal/` | A terminal (`mod`), its text (`draw`), keys and mouse (`input`), and `panes/`, the splits. |
| `src/workspace/` | The window: what is open (`sessions`), pages (`modules`), actions (`act`), the list (`sidebar`), `search`. |
| `src/app.rs` | `Services`: the only way to the store, keychain, programs and folders of this computer. |

## Adding things

- **A page of its own** (such as deployments): a variant of `Tool` in `module.rs`, a view in `pages/`
  that implements `PageView` and `ToolView`, an arm in `create_tool` in `workspace/modules.rs`. The list,
  search and focus follow from these; the compiler and clippy name what is missing.
- **A page about a server** (such as logs): the same with `ServerPage`, `ServerView` and `create_page`. It
  is then offered in the list, search, terminal headers and the Google Cloud page. For its connection
  use `core::ssh::Keeper`, which logs in and reconnects, and `Connection::run`; `core/tunnel.rs` is an
  example. `login.rs` shows the questions, `connection.rs` the state.
- **An action**: a variant of `Action`, its name in `Offer::new`, its keys in `KEYS`, what it does in
  `Workspace::act`, when it is offered in `Workspace::offers`.
- **Another way to reach machines**, like Google Cloud: a file in `core/` and a variant of
  `Address` in `core/ssh/address.rs`.
- Do not let a page handle an Escape it has no use for: the window leaves the page with it.
- Background work goes through `tasks.rs`, errors are put into words by `ui::words::error`.
- No traits, options or settings for a need that does not exist yet.

## Tests

- Every change of behavior comes with a test, and every fixed bug with one that failed before.
- Logic goes into functions without `gpui`, tested directly. What needs a window goes into
  `src/ui_tests/`, whose fixture touches nothing of this computer. Rules for all pages and actions
  are tested there for new ones too.
- Wait for a condition, never for a fixed time.
- Tests and experiments never use the real `~/.ssh`, ssh-agent, Keychain, `~/.config/milliways` or
  clipboard.

## Rules

- Never reboot the user's servers.
- Private SSH keys never leave a computer, sync included. Passwords are never written to disk.
- Real host names, addresses and personal details do not go to external services or into the
  repo, which is meant to be public. The Arch test computer is in `dev/arch-host`, outside of git.
- On Google Cloud and on servers reached through it only read; never change settings, firewalls or
  containers. `gcloud compute ssh` may register keys, so the app and its tests do not use it.
- On the Arch computer use only `~/terminus-build`: no sudo, no system packages.
- Changing the exit node affects the whole computer: only briefly, and restore it.
- Data written by one version is read by others, also through sync: keep fields you do not know, and
  raise the version when the meaning changes.
- Commit locally; do not push or install unless asked.

## Interface

- Premium, but nothing decorative. One filled button per screen, row actions on hover or selection, no
  gradients or animations. Every icon has a word.
- A color or control made up in a page is a mistake; it belongs in `src/ui/`.
- Say "server", "this computer", "open port", "connect through".
- No `.hidden()` with `.group_hover()`: GPUI aborts if the pointer comes between layout and
  painting. Use `.invisible()`.
- Terminals and the list are drawn with `.cached()`: what they show has to `notify` when it changes.
