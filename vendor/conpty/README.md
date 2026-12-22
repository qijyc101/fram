# Bundled Microsoft ConPTY (Windows x86_64)

This directory contains the Microsoft ConPTY binaries that fram ships next to
`fram.exe` on Windows x86_64:

| File | Version | Size (bytes) | SHA-256 |
| --- | --- | --- | --- |
| `win-x64/conpty.dll` | 1.25.2603.03002 (preview) | 110152 | `3319B484B80BB53D1F4D0A9EB0EA60FD0F61DA69DB7280CA43B84215F19245FF` |
| `win-x64/OpenConsole.exe` | 1.25.2603.03002 (preview) | 1062472 | `7F68C840226505004215C0B82D4E502C24B5BC3F4B93C4BAAAA19BD679C0DEF8` |

## Why these files are bundled

Older inbox `kernel32` ConPTY implementations (for example Windows 11 21H2,
build 22000) mis-measure supplementary Unicode characters such as Nerd Font
icons, which causes rendering artifacts. Modern Windows Terminal ConPTY uses
grapheme-cluster widths and emits clean VT output.

`portable-pty` 0.9 tries `LoadLibraryW("conpty.dll")` first, searching the
application directory before the system directories, and then spawns the
`OpenConsole.exe` located next to that DLL. The binaries therefore must sit
flat next to `fram.exe` (not in an x64 subdirectory).

## Origin and license

The binaries come from the Windows Terminal 1.25 preview build as shipped in
the `microsoft/node-pty` prebuilt packages (copied from a local VSCodium
installation's `node-pty/build/Release/conpty/` directory). They are not
downloaded at build time and are checked into this repository byte-for-byte.

Both `microsoft/node-pty` and `microsoft/terminal` are licensed under the MIT
License; the full notices are in [`LICENSE`](LICENSE).

## Build and packaging integration

- The root `build.rs` copies `conpty.dll` and `OpenConsole.exe` into the Cargo
  profile output directory (next to `fram.exe`) when the target is Windows
  x86_64; it is a no-op for all other targets.
- `tools/package.ps1` copies both binaries into the Windows release archive
  root next to `fram.exe`, together with `vendor/conpty/LICENSE` as
  `CONPTY-LICENSE.txt`.

These files are used on Windows x86_64 only.
