# Native client

Request Help uses Rust and libui with Win32, AppKit and GTK 3 controls.
The first family release targets Windows x64. It is unsigned, and updates
are manual. The optional signed-manifest updater stays off in family builds.

## Windows invitation packages

Two **clean** executables are required. The server personalizes a copy of
`request-help.exe` for each invitation. The generic NSIS installer
`Request-Help-Windows-x64.exe` is available to an approved one-time session
for optional installation. Never put an invitation-bearing executable in the
installer or an artifact store.

Set the build environment on a trusted local machine. Use the exact public
HTTPS origin without a trailing slash and the lowercase SHA-256 of the reviewed
official Windows x64 MeshAgent executable. Do not put a password, profile,
ticket, server identifier or device group in the build environment.

```sh
export REQUEST_HELP_ORIGIN=https://support-agent.example.test
export REQUEST_HELP_AGENT_SHA256=REPLACE_WITH_REVIEWED_AGENT_SHA256
```

### Cross-build from Kubuntu

Use stable Rust, CMake, libclang, NSIS and MinGW-w64 x86-64 with POSIX threads.
On Ubuntu the cross compiler packages include `g++-mingw-w64-x86-64-posix`,
`gcc-mingw-w64-x86-64-posix` and `binutils-mingw-w64-x86-64`. From the
repository root, run the following commands.

```sh
rustup target add x86_64-pc-windows-gnu
desktop/packaging/build-windows-gnu.sh dist/windows
```

The script builds the executable, compiles the Windows tests, checks for
accidental MinGW DLL imports, builds NSIS and prints both checksums.
Use [service staging](../deploy/README.md) to bind this release to the server.

### Build on Windows

Use stable x64 MSVC Rust, Visual Studio C++ Build Tools, CMake, LLVM with
libclang and NSIS. Set the two variables above in PowerShell using `$env:`
and run these commands from the repository root.

```powershell
$env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin'
Remove-Item Env:REQUEST_HELP_UPDATE_KEY -ErrorAction SilentlyContinue
cargo test --manifest-path desktop/Cargo.toml --release --locked
cargo build --manifest-path desktop/Cargo.toml --release --locked
$exe = (Resolve-Path desktop/target/release/request-help.exe).Path
& "${env:ProgramFiles(x86)}\NSIS\makensis.exe" "/DAPP_BINARY=$exe" desktop/packaging/windows.nsi
./desktop/packaging/test-windows-invitation.ps1 -Client $exe
```

The installer is written in `desktop/packaging`. The smoke test appends an
inert ticket, checks the native consent window title and closes it. It does
not approve access. The manual GitHub workflow builds generic packages and
checks upgrades. Those packages lack the family origin and reviewed agent
hash, so they are unsuitable for the invitation service.

## Runtime and removal

- The portable app reads a short footer containing a one-time ticket and a
  SHA-256 checksum. Its server is fixed at build time. The ticket never
  supplies a URL, executable, command line or reusable device token.
- The app checks for approval again after downloading the official agent.
  Managed Windows sessions accept only foreground `connect` mode, a matching
  binary hash and the expected MeshCentral settings. Each session has a
  temporary working directory. Old manual profiles retain their own runtime.
- Installing is a separate choice before opening the desktop or after it
  disconnects. NSIS installs under the user's local app data directory.
  The OS credential store holds pairing data. The login helper checks for
  requests every 20 seconds. It cannot start a session by itself.
- Local stop is independent of the network poll. A Windows job stops the
  agent process tree if its supervisor exits. An installed attended session
  also requires the original app window to stay alive. A timed window is
  a separate, explicit choice. No service starts on boot.
- **Settings → Uninstall** and Windows Installed apps open the same review.
  Uninstall ends access, attempts server unpairing and removes the app,
  login helper, shortcuts, credential and local data. It leaves separate
  MeshCentral installations alone. The optional reinstall link points to
  GitHub Releases. A fresh invitation or setup profile is required.
- **Diagnostics** can export the local error history for private review.
  The app does not automatically upload that history.

For users managing their own signed update feed, the existing optional
`REQUEST_HELP_UPDATE_KEY` is a base64 Ed25519 public key for the GitHub
`latest.json` manifest and its `latest.json.sig` signature. It is independent
of Windows publisher signing. The family release does not set that variable.

## Other platforms and advanced setup

The installed profile workflow remains available for Linux and macOS. Use
the setup profile and verified per-device agent assets described in the
[deployment guide](../deploy/README.md). Windows invitations do not provide
Linux or macOS packages.

- Linux needs GTK 3 development headers, libclang, D-Bus and an unlocked
  Secret Service keyring. From `desktop`, run `cargo build --release --locked`,
  then `packaging/install-linux.sh target/release/request-help` on the
  recipient's computer. The Kubuntu **operator** only needs a browser and
  optionally the inbox notifier.
- macOS uses a universal app bundle with the supplied Info.plist. The macOS
  install script requires a signed, notarized bundle. The CI test artifact
  uses an ad hoc signature and does not meet that installation requirement.

See [the live acceptance checklist](../docs/acceptance.md) for what still
needs a real Windows desktop.
