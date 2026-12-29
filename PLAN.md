# FlashInjector plan

Status: draft, written 2026-12-29. No code yet.

## Goal

Run real Adobe Flash content in modern browsers without forking them. Chromium first,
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

## Language: Rust (recommended)

The host never links against browser code, so C++ loses its main advantage. The host parses
input from web pages and SWF files, where Rust's memory safety helps. PPAPI is a C API,
which Rust binds to directly. Cargo is already installed on the development machine.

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

## Prior work

[darktohka/clean-flash-browser-extension](https://github.com/darktohka/clean-flash-browser-extension)
already uses this design, in Rust, for Chrome and Firefox on Windows and Linux.

- It has a reusable PPAPI host crate (`ppapi-host`) and an `ExternalInterface` bridge.
- Its Windows sandbox only blocks child processes.
- Its `Cargo.toml` declares MIT, but the repository has no `LICENSE` file.
- Last commit seen: 2026-03-31. We have not built or run it.

[Multiply18/flash-multiplyer](https://github.com/Multiply18/flash-multiplyer) is a fork of
it for Windows with Flash 34.

### Open decision

1. **Build on `ppapi-host` (recommended).** Skips the largest and riskiest part. Our work
   goes into the two modes, version selection, setup and reliability. Keep the author's
   copyright and MIT notice, and ask them to add a `LICENSE` file.
2. **Write our own host**, using theirs as a reference. Full control, much more work.

## Milestones

| # | Result | Done when |
| --- | --- | --- |
| 0 | Feasibility | A host outside the browser loads the installed DLL and shows a test SWF |
| 1 | Chromium playback | A SWF on a web page draws in a canvas and takes mouse and keyboard input |
| 2 | Real games work | Audio, loading extra files, saved data, `ExternalInterface`, fullscreen |
| 3 | Version selection | Two installed versions can be switched from the extension |
| 4 | Sandboxed mode | Test SWFs cannot reach files or hosts outside the rules |
| 5 | Usable release | One-step installer and uninstaller |
| 6 | Firefox | Milestones 1 to 5 pass in Firefox |
