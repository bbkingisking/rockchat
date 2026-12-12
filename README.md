# rockchat

A rock-solid RocketChat client. A RocketChat client that rocks.

<img width="1809" height="1490" alt="screenshot" src="./crates/rockchat/assets/screenshot.png " />

## Releases

Each release has Linux builds for `aarch64` and `x86_64` (an `.rpm` and a plain `.tar.gz`) and a `.dmg` for macOS.

Mainly tested and maintained on `linux-aarch64`, where Rocket.Chat has no official client. It should run on any Linux with glibc >= 2.39 (Fedora 40+, Ubuntu 24.04+, Debian 13+).

macOS builds are best effort. Windows is not tested. 

## Sandbox

To try the client without a real account, clone the repo and run:

```sh
cargo run --example sandbox --release
```

## Features

A full feature breakdown between rockchat and the official Electron client can be seen on the [feature parity page](https://rockchat-parity.surge.sh/). The current TL;DR is that if you use RocketChat for basic text messaging, file attachments, and status management, then rockchat is ready to be your daily driver. If you rely on RocketChat's paid features, including voice/video calls, or on integrations with external plugins (Rocket.Chat Apps), it is not, and won't be: those are not planned, and neither is anything from Rocket.Chat's paid Enterprise edition, such as read receipts and Matrix federation.

The goal for v1.0.0 is to support all features currently marked as "No" on the feature parity page.

Rockchat also has several features not present in the official client:

- Name and avatar overrides for contacts. Kept client side.
- Vim keys for navigating the client.
- Portable settings (all settings are stored in a single YAML file).
- Custom animated logos for your server. Kept client side.
- `linux-aarch64` native client.
