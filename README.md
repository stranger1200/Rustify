# Rustify

A fast Spotify client with a native GUI written in Rust (no Electron), for Windows, Linux and macOS.
Rustify is a standalone fork of [Psst](https://github.com/jpochyla/psst). Its main change is that you use your **own Spotify Developer Client ID**, so you get your own Web API rate limits.

> [!IMPORTANT]
> - **Unofficial.** Rustify is not affiliated with, endorsed by or supported by Spotify. "Spotify" is a trademark of Spotify AB.
> - **Spotify Premium is required.**
> - **It can break at any time.** Playback uses unofficial, undocumented Spotify backends (the same approach as [librespot](https://github.com/librespot-org/librespot)). If Spotify changes them, Rustify may stop working without warning.
> - **Personal, non-commercial use only.** You must follow the [Spotify Developer Terms](https://developer.spotify.com/terms) and the rules of your own Developer app.
> - Since February 2026 Spotify [restricts developer access](https://developer.spotify.com/blog/2026-02-06-update-on-developer-access-and-platform-security), so you have to register a Developer app yourself (see [Setup](#spotify-developer-app-setup)).

> [!WARNING]
> **The built-in player is refused by Spotify for many accounts.** Since 2025 Spotify has been
> phasing out the audio-key method that Psst, librespot, ncspot and similar clients use to decrypt
> tracks. On affected accounts every track fails with *"Spotify refused the audio key"*. For that
> reason Rustify plays through Spotify's own **Web Playback SDK** by default on macOS and Windows
> (see [Playback engines](#playback-engines)). On Linux only the built-in player is available. See
> [librespot#1649](https://github.com/librespot-org/librespot/issues/1649) and
> [psst#742](https://github.com/jpochyla/psst/issues/742).

![Screenshot](./rustify-gui/assets/screenshot.png)

*The screenshot shows Psst's UI. Rustify looks the same apart from the setup screen and the name.*

## How Rustify differs from Psst

- **Bring your own Client ID.** Web API calls (search, library, playlists, artist and album pages) use the Client ID of *your* Spotify Developer app, through a separate OAuth2 PKCE login. Each user gets their own rate limits instead of everyone sharing one ID, which is what caused the 429 errors. Rustify ships no *developer* Client ID; the only built-in ID is Spotify's public desktop-client ID used for playback (see [below](#how-to-find-a-new-built-in-client-id-if-spotify-changes-it)).
- **Guided first-run setup screen** that checks your Client ID with a real Web API call before saving it (see [First run](#first-run)).
- **Change the Client ID later** in **Preferences → Account → Save & Re-authorize**. Re-authorizing the Web API no longer needs a log-out.
- **Login can be cancelled and times out.** If Spotify redirects back with an error (e.g. `access_denied`), Rustify reports it immediately instead of hanging.
- **Web player engine** (macOS and Windows, default). Audio is played by Spotify's official Web Playback SDK in a hidden system web view, so it works for accounts that the built-in player is refused for. See [Playback engines](#playback-engines).
- **Separate identity.** Rustify has its own app name, config folder and bundle id (`com.stranger1200.rustify`), so you can install it next to Psst.
- **Same as upstream:** some features still use Spotify's internal endpoints with the built-in session. These are the home page sections, the artist overview, playlists the public API refuses to return, lyrics and credits.

## Playback engines

Choose the engine in **Preferences → General → Playback engine**. The change applies after restarting Rustify.

| | **Web player** (default on macOS and Windows) | **Built-in** (only option on Linux) |
| --- | --- | --- |
| How it works | Rustify starts a small helper process (`rustify --web-player`) that loads Spotify's [Web Playback SDK](https://developer.spotify.com/documentation/web-playback-sdk) in an invisible system web view (WebKit on macOS, WebView2 on Windows). The SDK registers a Spotify Connect device called **Rustify**, and the web view's DRM decrypts the audio. Rustify starts each track on that device through the Web API. | Rustify's own Rust player (from Psst) downloads, decrypts and decodes the audio itself. |
| Works when Spotify refuses audio keys | Yes | No |
| Audio quality | Whatever Spotify serves to web players (the quality setting is ignored) | Set in **Preferences → General** |
| Local files | Not supported (they are skipped with a message) | Supported |
| Gapless | No: there is a short gap between tracks | Yes |
| Needs | Your Developer app's token with the `streaming` scope (requested automatically) and an internet connection to `sdk.scdn.co` | Spotify to hand out audio keys for your account |

Notes on the web player:

- The **Rustify** device also shows up in other Spotify apps' device list. If you move playback to another device from there, Rustify stops tracking it.
- Queue order, shuffle and repeat stay in Rustify. Tracks are started one at a time, so the SDK's own queue is not used.
- Windows support is untested so far. On Windows the helper needs the WebView2 runtime, which ships with Windows 10 (updated) and 11.

## Install

There are **no prebuilt releases yet**, so you need to [build from source](#building).

## Spotify Developer app setup

You need this once per person. One Developer app per person is the intended setup, for personal non-commercial use.

1. Make sure you have **Spotify Premium**. Under the February 2026 rules, the owner of an app in Development Mode must have Premium.
2. Go to the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard) and log in.
3. Click **Create app**. Any name and description will do.
4. Under **Redirect URIs**, enter exactly `http://127.0.0.1:8888/login` and click **Add**.
   It must be `127.0.0.1`, not `localhost`, because Spotify no longer accepts `localhost` redirect URIs.
5. Under **Which API/SDKs are you planning to use?**, tick **Web API**.
6. Accept the terms and click **Save**.
7. Open the app's **Settings** and copy the **Client ID**.
   You don't need the client secret. Never share or commit it.
8. *(Optional)* If other Spotify accounts will use this app, add their email addresses under **User Management**. Development Mode only allows a small allowlist of users. Your own account works without this, because you own the app.
9. Launch Rustify and continue with [First run](#first-run).

## First run

When there is no saved login, Rustify opens a setup window. It explains that you need Spotify Premium and your own Developer app, and lists the steps above. It has:

- an **Open Developer Dashboard** button;
- the redirect URI `http://127.0.0.1:8888/login` in monospace, with a **Copy** button;
- a **Client ID** text box with a live format check (32 hexadecimal characters). **Log in with Spotify** stays disabled until the format is right.

Clicking **Log in with Spotify** opens your browser **twice**:

1. **Your Developer app (Web API).** Rustify immediately verifies the new token with a test call to `GET /v1/me`, before anything is saved, so a wrong Client ID or app setting fails fast with a plain-language error.
2. **Spotify's playback session.** This uses Spotify's built-in desktop client, not your Developer app.

While Rustify waits, it shows *"Waiting for Spotify in your browser…"* with a **Cancel** button. Each step times out after **3 minutes**, with a hint to check for `INVALID_CLIENT` or a wrong redirect URI. On success it shows `Connected as <name> with Client ID abcd…wxyz` (the ID is shortened). The Client ID is written to the config file only after Spotify has accepted it.

### Changing the Client ID or re-authorizing

**Preferences → Account** has the same Client ID section. While you are logged in its buttons are:

- **Save & Re-authorize**: re-runs only the Web API login with the new (or current) Client ID. You don't need to log out, and playback is not affected.
- **Log Out**.

If the Web API token expires or is revoked, Rustify reopens the setup window titled **"Reconnect Rustify to the Spotify Web API"**, with **Re-authorize Web API** and **Log Out** buttons.

## Building

On every platform you need the **latest stable Rust**, installed with [rustup](https://rustup.rs/).

<details>
<summary>Linux</summary>

The GUI library, Druid, can use GTK or pure X11 on Linux. GTK is the default.
Install the dependencies first.

**Debian/Ubuntu**

```shell
sudo apt-get install libssl-dev libgtk-3-dev libcairo2-dev libasound2-dev
```

**RHEL/Fedora**

```shell
sudo dnf install openssl-devel gtk3-devel cairo-devel alsa-lib-devel
```

To cross-compile for `x86_64` or `aarch64` Linux, you can use [`cross`](https://github.com/cross-rs/cross). `Cross.toml` installs the GTK, OpenSSL and ALSA dev packages inside the build container:

```shell
cargo install cross
cross build --release --target aarch64-unknown-linux-gnu
```

</details>

<details>
<summary>macOS</summary>

Install the Xcode Command Line Tools (`xcode-select --install`). The app targets macOS 11.0 or later.

</details>

<details>
<summary>Windows</summary>

Use the default MSVC Rust toolchain from rustup. It needs the Visual Studio C++ Build Tools, and rustup offers to install them.

</details>

<details>
<summary>OpenBSD (WIP, untested in Rustify)</summary>

Upstream support is still work in progress, and only OpenBSD/amd64 has been tried. bindgen must be able to find LLVM:

```shell
doas pkg_add gtk+3 cairo llvm
export LIBCLANG_PATH=/usr/local/lib
```

If `rustc` aborts with `memory allocation of xxxx bytes failed` while compiling large crates such as `gtk`, raise the heap limit:

```shell
ulimit -d $(( 2 * `ulimit -d` ))
```

</details>

### Build and run

```shell
cargo build --release
cargo run --release --bin rustify
```

The binary is written to `target/release/rustify` (`rustify.exe` on Windows).

### macOS app bundle

```shell
cargo install cargo-bundle --version 0.12.0 --locked
cd rustify-gui
cargo bundle --release
```

This produces `target/release/bundle/osx/Rustify.app`.

`cargo bundle` also builds a `.dmg` disk image, which is slow. Add `--format osx` to build only the `.app`.

For development, `scripts/dev-run.sh` builds a debug `Rustify.app` (no `.dmg`), quits the copy that is already running from this checkout and starts the new one. A rebuild after a small change takes a few seconds. The log goes to `target/rustify-dev.log`. Add `--release` for an optimised build.

## Configuration and privacy

Rustify keeps its settings in one file outside the repository:

| OS      | Path                                                  |
| ------- | ----------------------------------------------------- |
| macOS   | `~/Library/Application Support/Rustify/config.json`   |
| Windows | `%APPDATA%\Rustify\config.json`                       |
| Linux   | `~/.config/Rustify/config.json`                       |

This file holds your saved login credentials, your Client ID and the Web API token. On Unix it is written with mode `0600`. Treat it as private. As a safety net, `.gitignore` also ignores `config.json`, token/credential files, `.env` files and private keys.

Rustify connects only to Spotify's servers and sends no telemetry. Caches are stored locally, and you can delete them at any time.

### Environment variables and logs

| Variable | Effect |
| -------- | ------ |
| `RUSTIFY_SPOTIFY_CLIENT_ID` | Overrides the built-in Spotify desktop client ID used for **playback**. Must be 32 hexadecimal characters; anything else is ignored with a warning in the log. It does not change your Web API Client ID. |
| `RUSTIFY_LOG` | Log filter in `RUST_LOG` syntax (default `info`), e.g. `RUSTIFY_LOG=debug`. |
| `RUSTIFY_LOG_STYLE` | Log colouring: `auto`, `always` or `never`. |

To see the logs, start Rustify from a terminal:

```shell
RUSTIFY_LOG=debug ./target/release/rustify
```

On macOS you can run the bundled binary directly: `Rustify.app/Contents/MacOS/rustify`.

## Troubleshooting

| Symptom | Cause / fix |
| ------- | ----------- |
| Browser shows **`INVALID_CLIENT: Invalid redirect URI`** | The redirect URI in your Developer app doesn't match. It must be exactly `http://127.0.0.1:8888/login`, with no trailing slash and not `localhost`. Click **Save** in the dashboard after adding it. |
| Browser shows **`INVALID_CLIENT: Invalid client`**, or Rustify reports `invalid_client` | Spotify doesn't recognise the Client ID. Copy it again from the app's **Settings** page and try again (or use **Preferences → Account → Save & Re-authorize**). |
| **403** from the setup check | The app owner needs Spotify Premium, and any *other* account must be added under **User Management** in the Developer app. |
| **401** from the setup check | Spotify rejected the new token. Log in again. |
| **429** (rate limited) | Spotify is rate limiting this Client ID. Wait a minute and try again. If it keeps happening, check in **Preferences → Account** that you are using *your own* Client ID. |
| "Access was denied in the browser" | You clicked *Cancel* / *Deny* on Spotify's consent page (`access_denied`). Click **Log in** again and accept. |
| "127.0.0.1:8888 is already in use" | Another program is using port **8888**. Close it (e.g. another Rustify, Psst or librespot-based app) and try again. |
| **"Spotify refused the audio key"** | Your account is affected by the audio-key change. Switch to **Preferences → General → Playback engine → Web player** and restart Rustify (macOS and Windows only). |
| Web player: **"account_error"** | Spotify's Web Playback SDK only plays for **Premium** accounts. |
| Web player: **"authentication_error"** | The Web API token lacks the `streaming` scope or has expired. Use **Preferences → Account → Save & Re-authorize**. |
| Web player: nothing plays and the log says the device never became ready | The helper couldn't load `https://sdk.scdn.co/spotify-player.js`. Check your connection, firewall or ad blocker (e.g. a DNS blocker that blocks `scdn.co`). |
| Login times out after 3 minutes | The browser never redirected back. Usually the browser shows an `INVALID_CLIENT` error; check the Client ID and redirect URI above. |

### How to find a new built-in client ID if Spotify changes it

Rustify has two client IDs. Web API calls use **your** Client ID. Playback (the session, Login5 and audio) still uses Spotify's own public desktop-app ("keymaster") client ID, the same one librespot uses. That built-in ID is not a developer ID and it isn't yours, so this README deliberately doesn't print it. If Spotify retires or changes it, playback login will fail even though your Web API setup is fine.

To find the new value:

1. Check librespot's source: the `KEYMASTER_CLIENT_ID` constant (the desktop client ID) in [`core/src/config.rs`](https://github.com/librespot-org/librespot/blob/dev/core/src/config.rs) of the `librespot-core` crate. Look at the latest `dev` branch and recent commits to that file.
2. Check recent issues and commits in [librespot](https://github.com/librespot-org/librespot/issues), [ncspot](https://github.com/hrkfdn/ncspot/issues) and [spotify-player](https://github.com/aome510/spotify-player/issues) for reports of the change and the replacement ID.

Then apply it, either without recompiling (it must be 32 hex characters, or it is ignored with a log warning):

```shell
RUSTIFY_SPOTIFY_CLIENT_ID=<32 hex characters> cargo run --release --bin rustify
```

or change `DEFAULT_CLIENT_ID` in `rustify-core/src/system_info.rs` and rebuild.

## Project structure

- `rustify-core`: the core library. It handles the Spotify session, audio file retrieval, decoding, audio output and the playback queue.
- `rustify-gui`: the GUI application (binary `rustify`), built with [Druid](https://github.com/linebender/druid).
- `rustify-cli`: an example CLI (binary `rustify-cli`) that plays a single track. Its credentials are set in the code.

Contributions are welcome at [stranger1200/Rustify](https://github.com/stranger1200/Rustify).

## Credits and licence

- Rustify is based on **[Psst](https://github.com/jpochyla/psst)** by Jan Pochyla and the [Psst contributors](https://github.com/jpochyla/psst/graphs/contributors). Nearly all of the client is their work.
- Psst first separated the Web API Client ID from the playback client ID in [Psst PR #720](https://github.com/jpochyla/psst/pull/720) by grenaad. That work landed upstream in [#731](https://github.com/jpochyla/psst/pull/731) (and [#769](https://github.com/jpochyla/psst/pull/769)).
- [librespot](https://github.com/librespot-org/librespot) did the Spotify protocol reverse-engineering that `rustify-core` (like Psst's core) is built on.
- [Druid](https://github.com/linebender/druid) provides the native GUI toolkit, and [ncspot](https://github.com/hrkfdn/ncspot) was another source of inspiration for Psst.

Rustify is released under the **MIT licence**. The original copyright (c) 2020 Jan Pochyla is kept; see [LICENSE.md](./LICENSE.md).
