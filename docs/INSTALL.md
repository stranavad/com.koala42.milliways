# Installing

There is no download; the app is built from source. The first build takes several minutes.

| | |
|---|---|
| macOS | works, used daily on Apple silicon; Intel not tested |
| Arch Linux | builds and passes the tests; the package itself was not tried much |
| Other Linux | not tested, may work |
| Windows | does not work |

## macOS

1. Apple's command line tools, if you do not have them. A window opens; wait until it finishes.

       xcode-select --install

2. Rust, from <https://rustup.rs>, if `rustup --version` finds nothing. Open a new terminal afterwards.
   The right version of Rust is then downloaded by itself.

3. The app, into `/Applications`:

       git clone https://github.com/stranavad/com.koala42.milliways.git milliways
       cd milliways
       packaging/macos/bundle.sh --install

4. Open **Milliways** from Applications. macOS may ask about devices on the local network: allow it, or
   servers near you cannot be reached. After an update it may also ask about the Keychain again.

## Arch Linux

    sudo pacman -S --needed base-devel git rustup
    git clone https://github.com/stranavad/com.koala42.milliways.git milliways
    cd milliways/packaging/arch
    makepkg -si

`rustup` replaces the `rust` package; pacman asks if you have that one. You also need a Vulkan driver
for your graphics card (`vulkan-radeon`, `vulkan-intel`, `nvidia-utils`), and KWallet or GNOME Keyring if
passwords should be saved.

Then start **Milliways** from the menu, or `milliways` in a terminal.

## Other Linux

Install Rust from <https://rustup.rs>, a C compiler, `cmake`, `pkg-config` and the development packages of
fontconfig, freetype, libxcb, libxkbcommon (with its X11 part) and wayland, and a Vulkan driver. Then:

    cargo build --release --locked
    target/release/milliways

## First steps

- **Import** offers the servers from your `~/.ssh/config`, or press Cmd+N (Ctrl+Shift+N) for a new one.
- Cmd+K (Ctrl+Shift+K) finds everything else.
- Optional: [Tailscale](https://tailscale.com) for sync and exit nodes, `gcloud` for Google Cloud.

## Updating and removing

Update: `git pull --ff-only` in the folder, then the build command again. Quit the app before; that closes
its connections.

Remove the app from `/Applications`, or `sudo pacman -R milliways`. Your servers and settings stay in
`~/.config/milliways`, saved passwords in the keychain under "milliways".

## Coming from Terminus

That is what the app was called before. Quit it, then start Milliways: it copies your servers and settings
the first time and finds your saved passwords, for which the system may ask you once more. When all is
there, remove the old app (`/Applications/Terminus.app`, or `sudo pacman -R terminus`). Its folder
`~/.config/terminus` is not used any more; keep its passwords in the keychain, they are still read there.

## Let an AI agent do it

Paste this into Claude Code or another agent that can run commands on your computer:

```text
Install Milliways, an SSH client built from source, on this computer.
Repository: https://github.com/stranavad/com.koala42.milliways.git

1. Find out my system. It supports macOS and Arch Linux. On another Linux tell me it is untested and ask
   whether to try. On Windows stop and tell me it does not work there.
2. Clone the repository into a folder that does not exist yet; ask me where if unsure. If I have it
   already, use that one and do not discard changes in it.
3. Read docs/INSTALL.md and SECURITY.md there and follow the steps for my system.
4. Check what is already installed first and install only what is missing. Before installing anything
   on the system, show me the command and wait for my yes. If a command needs sudo or opens a window,
   let me run it myself.
5. Build and install the app. The first build takes several minutes; that is normal.
6. If a step fails, show me the error and fix the cause. Do not change the source code, turn off
   security features of the system or download a ready-made binary from elsewhere.
7. Check that the app is installed and starts, then tell me in a few sentences what you installed,
   where it is, how to update it, and what SECURITY.md says I should know.

Do not read or change my SSH keys, ~/.ssh, saved passwords or keychain, and do not connect to any
server. I add servers myself in the app.
```
