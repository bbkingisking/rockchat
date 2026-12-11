# rockchat

A rock-solid RocketChat client. A RocketChat client that rocks.

<img width="1809" height="1490" alt="screenshot" src="https://github.com/user-attachments/assets/8f40c4ad-7b52-42f6-b57b-a5d799be6461" />

## Releases

Each release has Linux builds for `aarch64` and `x86_64` (an `.rpm` and a plain `.tar.gz`) and a `.dmg` for macOS.

Mainly tested and maintained on `linux-aarch64`, where Rocket.Chat has no official client. It should run on any Linux with glibc >= 2.39 (Fedora 40+, Ubuntu 24.04+, Debian 13+).

macOS builds are best effort. Windows is not tested. 

## Sandbox

To try the client without a real account, clone the repo and run:

```sh
cargo run --example sandbox --release
```

