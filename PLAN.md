# FlashInjector plan

Status: 2026-12-29. Forked from clean-flash-browser-extension; Milestone 0 is done.

## Goal

Run real Adobe Flash content, and later other retired plugins, in modern browsers without
forking them. Chromium first,
Firefox once Chromium is usable. Two modes (Unsandboxed, Sandboxed) and a choice of
Flash version when more than one is found.

## There is nothing left in the browser to hook into

- Flash support was removed in Chrome 88 and Firefox 85.
- Chromium has since been removing PPAPI, the plugin interface Flash used. The top level
  of [`ppapi/`](https://chromium.googlesource.com/chromium/src/ppapi/) now holds only
  build files and `buildflags/`.
- Injecting DLLs into the browser process would depend on internals that change with every
  release, and browsers and antivirus tools work to block it.

So FlashInjector brings its own plugin host and leaves the browser process alone.
"Injector" describes what it does to the page.

## Architecture

```
web page
  └─ extension content script: replaces <object>/<embed> Flash with a <canvas>
       └─ extension service worker
            └─ FlashInjector host (native process, one per Flash instance)
                 └─ pepflashplayer DLL (supplied by the user)
```

| Part | Job |
| --- | --- |
| Extension (Manifest V3, TypeScript or JavaScript) | Find Flash on the page, draw frames, forward input, bridge `ExternalInterface`, settings UI |
| Host (native) | Implement the browser side of PPAPI that Flash expects: graphics, audio, input, URL loading, files, sockets |
| Installer | Register the native messaging host, scan for Flash |

Only public, stable APIs touch the browser (WebExtensions and native messaging), so browser
updates should rarely break it. The same design carries over to Firefox.

The host implements many interfaces: the installed plugin's `manifest.json` lists about 40
of them. This is most of the work.

### Frame transport

Native messaging limits each host-to-browser message to 1 MB, and an uncompressed
800x600 frame is about 1.9 MB. Options are dirty rectangles with compression, or a
localhost WebSocket protected by a per-session token and an origin check. Measure both
in milestone 1.

## Language: Rust

The upstream code is Rust, and the host never links against browser code.

## Modes

| | Unsandboxed | Sandboxed (experimental) |
| --- | --- | --- |
| Process rights | Same as the user | AppContainer or restricted token, plus a job object |
| Files | What Flash asks for | Only FlashInjector's own storage folder |
| Network | Direct | Through a broker with allow and deny rules |
| Child processes | Allowed | Blocked |

Flash is unpatched, so in Unsandboxed mode a malicious SWF can take over the user's
account on the PC. Proposed default: per-site opt-in for both modes.

Chrome's own Flash ran sandboxed. "Unsandboxed" is closer to the older NPAPI and ActiveX
plugins.

## Version selection

- Scan `System32\Macromed\Flash`, `SysWOW64\Macromed\Flash`, browser `PepperFlash` folders
  and any folder the user adds.
- Read each DLL's version resource and architecture. Run a 32-bit host for a 32-bit DLL.
- Choose a global default, with per-site overrides.
- Flag builds that refuse to run (Adobe blocked Flash content from 2021-01-12) and files
  whose signature no longer matches.

FlashInjector never ships or downloads Flash. Flash is Adobe's software, and China-market
builds have been [reported to carry adware](https://gridinsoft.com/blogs/flash-for-china-turned-into-adware/).

On the development machine: 34.0.0.330, 32-bit and 64-bit, as PPAPI, NPAPI and ActiveX.
The three 64-bit files fail signature verification with `HashMismatch`, so they were
modified after Adobe signed them, as a patched build would be. Where they came from is
not known.

## The fork

Upstream [darktohka/clean-flash-browser-extension](https://github.com/darktohka/clean-flash-browser-extension)
at `34c3a93` is merged in with its history. The `upstream` git remote points to it
(run `git remote add upstream <url>` in a new clone). On the development machine
`player-web` and `player-win32` build with Rust 1.92, the Rust tests pass (only one exists)
and the extension scripts pass a syntax check.

Milestone 0 result: `player-win32` loads the installed 64-bit Flash 34.0.0.330 (Clean Flash)
and draws `test/Hello.swf`. That needed two fixes, both upstream bugs: the player had no
Common Controls 6 manifest, so it did not start, and it never loaded the plugin.

```powershell
$env:FLASH_PLUGIN_PATH = "$env:WINDIR\System32\Macromed\Flash\pepflashplayer64_34_0_0_330.dll"
cargo run --release -p player-win32 -- test\Hello.swf
```

Known issues inherited from upstream:

- Stage3D does not work in `player-win32` here: EGL/GLES2 fails to initialise.

- The Windows sandbox only blocks child processes, despite what its comments say.
- `rustls-platform-verifier` is replaced by darktohka's fork. On Windows it ignores the
  system certificate store (bundled Mozilla roots only) and does no OS revocation check.
- There is no `LICENSE` file, only `license = "MIT"` in `Cargo.toml`.
- The extension ID is still upstream's, so Chrome cannot load both extensions at once. The
  native host name is now `org.flashinjector.host`.
- Upstream's build workflow was left out because it downloads and packages Flash binaries.

## Trying it in Chrome

1. `cargo build --release -p player-web`
2. `.\scripts\install-chrome.ps1`
3. In `chrome://extensions`, turn on Developer mode and load `web-extension/` unpacked.
4. `python -m http.server 8765 --bind 127.0.0.1 --directory test`, then open
   `http://127.0.0.1:8765/logo.html` (needs a `test/test.swf`).

The extension replaces Flash on every site. Per-site opt-in is not built yet.

## Player and versions

- Type `flashinjector`, press Tab in the address bar, then enter a `.swf` address or path. The
  Flash Preview panel also opens the player. Chrome does not let an extension define a
  `flashinjector://` address.
- Settings > Manage Plugins > Adobe Flash has the version list and a preview panel. The version
  list shows the Flash DLLs found, plus any in `%LOCALAPPDATA%\FlashInjector\plugins`, and
  takes a full path. That choice wins over `FLASH_PLUGIN_PATH`, which wins over the newest
  installed.
- A SWF picked from disk is copied to `%TEMP%\FlashInjector`, because Chrome hides a picked
  file's path. Files it loads by relative path are not found; type the full path for those.
- 32-bit DLLs run in a second host, `flash-player-host32.exe`; the 64-bit host passes messages
  to it, so the browser needs no second registration. `scripts/build-host.ps1` builds both.
- TLS uses `ring` instead of `aws-lc`, which needs NASM to build for 32-bit Windows.

## Sandbox status (Windows)

Settings > Sandboxing. "Sandboxed mode" applies to every plugin and has one switch per
restriction. The code is `crates/ppapi-host/src/sandbox.rs` and
`crates/player-web/src/contain.rs`; `cargo run --release -p ppapi-host --example sandbox_probe`
shows what the ordinary sandbox allows.

| Switch | Default | How |
| --- | --- | --- |
| Block starting programs | on | Job object and child-process policy |
| Block changing files | on | Low integrity; saved data moves to `LocalLow\FlashInjector` |
| Block reading the clipboard | on | Job object UI limit |
| Block reading files | off | Windows AppContainer (experimental) |

- The network is never blocked. The HTTP, socket and file lists are filters inside the PPAPI
  interfaces; NPAPI plugins call Windows directly.
- With reading blocked, the host grants the container read access to
  `%LOCALAPPDATA%\FlashInjector\sandbox` and copies there what it must read. Saves live in the
  container's own folder, separate from the ordinary ones.
- Compiled Silverlight apps (`.xap`) need two adjustments inside the container. The player points
  `HKEY_CURRENT_USER` at the container's private registry, because Silverlight's settings key
  cannot be created otherwise. With the Developer version of Silverlight it also hides the
  `*.debug.resources.dll` files from .NET, which is refused when loading them and then halts the
  app; error messages fall back to the ones built into .NET. The ordinary version of Silverlight
  has no such files and has not been tried.
- NPAPI Flash asks about the drive and the folders above its own before saving, which a
  container may not open. The player answers those two questions for it, and only for the
  drive and folders that lead to its own saved data. `test/save.html` checks saving.
- A movie opened from disk can load the files in its folder and below. With reading
  blocked, the player outside the container opens each one and hands in a read-only
  handle (`broker.rs`). A drive, the user profile and folders such as Downloads,
  Documents and Desktop are not shared, only the movie itself: put a game in its own
  folder. `test/files.swf` checks loading.
- Expected to fail when sandboxed, not tested: saving a download, pasting into content.
  Camera, microphone, fullscreen and Silverlight storage are untested.

## NPAPI status

- Settings > Manage Plugins lists NPAPI Flash as experimental. Picking it routes playback through
  `crates/npapi-host`. "Automatic" still uses PPAPI.
- Works: drawing, hover, left click, typing, loading a SWF from a file or web address.
- Page scripting (NPRuntime) works: the plugin reaches the real page through the same requests
  PPAPI uses, and the page can call `ExternalInterface` callbacks. As with PPAPI, calls from
  the page return nothing, because native messaging cannot answer synchronously.
- Plugins can load further files (`NPN_GetURL`) and run `javascript:` URLs. The host fetches
  these itself, without the browser's cookies, and lets only local content read local files.
- Missing: POST requests, the right-click menu, audio control.
- Windowless plugins only. Java, and probably Shockwave, need a real (hidden) window.
- Silverlight 5 works on web pages: XAML and compiled XAP apps, mouse, typing and calls to page
  functions. The installed copy is used automatically for Silverlight `<object>` and `<embed>`
  elements. `test/silverlight.html` and `test/silverlight-xap.html` check it.
- While Silverlight is installed, pages see it in `navigator.plugins`, which is what
  `Silverlight.js` checks (`test/silverlight-check.html`). Tested with a copy of that check,
  not with `Silverlight.js` itself.
- Silverlight gaps: page script cannot
  call into the plugin; the built-in player does not open XAP files; sound, video and
  networking apps are untested.
- `test/input.swf` (built by `test/make_input_swf.py`) checks mouse and keyboard input.
- `test/scripting.html` with `test/script.swf` (built by `test/make_script_swf.py`) checks calls
  between movie and page. Serve `test` over HTTP to use it.

## Other plugins

The existing host speaks PPAPI. Silverlight, Java applets and Shockwave were not PPAPI
plugins: they used NPAPI (or ActiveX). Supporting them needs a second host that implements
NPAPI, sharing the extension, transport, settings and sandbox.

`crates/npapi-host` is a first version. `npapi-shot` loads the installed 64-bit NPAPI Flash and
draws a SWF to a picture:

```powershell
cargo run --release -p npapi-host --bin npapi-shot -- "$env:WINDIR\System32\Macromed\Flash\NPSWF64_34_0_0_330.dll" test\test.swf shot.bmp
```

Java is installed (32-bit) but needs a windowed mode. Shockwave and Authorware are not
installed.

```
extension ── common protocol ──┬─ PPAPI host (exists) ── Flash
                               └─ NPAPI host (started) ── Flash, Shockwave, Silverlight, Java
```

- The sandbox belongs to the host process, so build it once for both hosts.
- NPAPI plugins draw into windows or device contexts, so capturing frames differs.
- Flash ships as NPAPI too, which makes it the first test for the new host.
- Shockwave is 32-bit. Java needs an old runtime that still has the applet plugin.
- All of these are retired and unpatched, so the Sandboxed mode matters even more.

## Milestones

| # | Result | Done when |
| --- | --- | --- |
| 0 | Feasibility | The forked player loads the installed DLL and shows a test SWF |
| 1 | Chromium playback | A SWF on a web page draws in a canvas and takes mouse and keyboard input |
| 2 | Real games work | Audio, loading extra files, saved data, `ExternalInterface`, fullscreen |
| 3 | Version selection | Two installed versions can be switched from the extension |
| 4 | Sandboxed mode | Test SWFs cannot reach files or hosts outside the rules |
| 5 | Usable release | One-step installer and uninstaller, under FlashInjector's own names |
| 6 | Firefox | Milestones 1 to 5 pass in Firefox |
| 7 | NPAPI host | Flash plays through NPAPI, then one other plugin |
