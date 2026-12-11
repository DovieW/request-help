# Native client

The Rust UI uses libui's Win32, AppKit, and GTK 3 backends. There is no
embedded browser. The visible app performs network operations on a worker
thread. The login helper checks for support requests. MeshAgent runs under
its own supervisor during an access window and is checked until the grant
ends or it loses contact with the support service.

## Build and install

Build on the target OS using stable Rust, CMake, a native C toolchain, and
libclang. On Linux host systems install GTK 3 development headers and a
working Secret Service keyring. Enable your platform's OS credential store
before importing a setup profile.

- **Linux x64** · Run `cargo build --release --locked`. Distribute the
  executable and the Linux install script in one archive. The install script
  registers your app launcher, desktop shortcut and login helper.
- **Windows x64** · Build with the MSVC toolchain. Use NSIS to compile
  `packaging/windows.nsi` with `APP_BINARY` pointing to the built executable.
  Sign the executable and installer with a trusted Windows signer. The
  installer creates desktop and Start menu shortcuts and enables the login
  helper.
- **macOS** · Build both Apple Darwin targets with the native toolchain. Use
  `lipo` and install the resulting binary in
  `Request Help.app/Contents/MacOS/request-help`, with the provided Info.plist
  in Contents. Sign with Developer ID, notarize, and staple. The macOS install
  script installs in the user's Applications directory and enables the
  per-user helper at next login.

## About and uninstall

**About** explains each support component and links to the GitHub repository.
Choose **Uninstall** in the app to review the files and components it found
before removing them. On Windows, Installed apps opens the same confirmation.
Choose **Uninstall everything** or **Uninstall and leave reinstall link**.
The second option leaves a desktop shortcut to GitHub Releases.
Uninstall ends local remote access, asks the support server to close the access
window, stops the notification helper, and removes the installed app, its
shortcuts, app data, and saved device credential. A separate MeshCentral
installation uses its own uninstaller. Reinstalling requires a fresh setup
profile.

## Release updates

Use an owner-managed Ed25519 key and set `REQUEST_HELP_UPDATE_KEY` to the base64
encoding of the 32-byte raw public key **at build time**. Never put the private
signing key in Git or ship it to users. Release builds require an updater key.
A development build without one continues to work and reports it cannot check
for updates.

Create tag `v<version>` matching Cargo. Publish a JSON manifest
`latest.json` and its raw Ed25519 signature encoded as base64 in
`latest.json.sig`. Sign the exact manifest bytes. Each entry names a GitHub
release asset and its SHA-256. Use the signed individual exe on Windows, the
single executable on Linux, and a `ditto -c -k --keepParent` zip containing the
signed and notarized bundle on macOS.

```json
{"version":"0.1.1","targets":{"linux-x86_64":{"asset":"request-help-linux-x86_64","sha256":"REPLACE_WITH_HASH"}}}
```

The launcher checks on startup and from its update button. Signed launchers
and MeshAgent update separately. Keep the current agent distribution
checksum and MSH identity stable per device. Stage a newer official agent
artifact on the server and it is downloaded and verified the next time
support starts. A login helper or active session supervisor may continue
using an older executable until that process exits.

## Before releasing

Test normal consent, consent denial, timed access, revocation and reconnect
from an external network on each OS. Verify the native alert identifies the
operator and any local OS permission prompts describe what is needed. Test
a launcher upgrade while MeshAgent runs. Use a locally installed client
for the whole sequence and measure idle RSS and CPU over repeated short
sessions. The packaging scripts are source inputs and are not evidence of
signed packages or live sessions.

## Diagnostics

Use **Diagnostics** to review recent errors. **Save error log** creates a text
file you can review and share privately with Dovie. Request Help keeps a bounded
history on this computer, including setup errors, connection failures, and
agent startup failures. The app does not upload the history automatically.
