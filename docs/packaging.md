# Release packaging

Tag builds compile the app and package its artifacts directly. PR/main checks
remain separate from the tag release graph.

## Linux AppImage tools

`.github/scripts/package-linux.sh` uses dated upstream assets, with SHA-256
verification before execution. The pins match Reader's reviewed packaging tools:

| Tool | Upstream release | Arch | SHA-256 |
| --- | --- | --- | --- |
| linuxdeploy | `1-alpha-20251107-1` | x86_64 | `c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d` |
| linuxdeploy-plugin-appimage | `1-alpha-20250213-1` | x86_64 | `992d502a248e14ab185448ddf6f6e7d25558cb84d4623c354c3af350c25fccb3` |
| linuxdeploy | `1-alpha-20251107-1` | aarch64 | `620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff` |
| linuxdeploy-plugin-appimage | `1-alpha-20250213-1` | aarch64 | `83c292149274965a865dcd44c135cfca8ba28c6b7de3eb628d4b8b5f248af17c` |

The aarch64 pins (added for v0.0.77) match GitHub's published digest for
linuxdeploy and a direct download for the plugin, whose release publishes no
digests; the same method reproduced the x86_64 plugin pin.

Both downloads were checked against these hashes when fixing v0.0.53's checksum
failure. `continuous` assets change in place and must not be combined with a
static checksum. Dated URLs select a particular release; checksum verification
still rejects any replacement of that asset. `test_package_linux.py` exercises
the real download verifier with valid and invalid bytes and locks both pins.

## Linux AppImage library search paths

linuxdeploy writes `DT_RUNPATH`, which the loader reads only after
`LD_LIBRARY_PATH`. Launchers that export their own libraries (Steam puts its
trimmed FFmpeg there) then mix a host `libavformat` with the bundled
`libavdevice`. FFmpeg's private `avpriv_*` symbols only match within one build,
so playback fails with `undefined symbol: avpriv_mpegts_parse_open`.
`package-linux.sh` therefore deploys first, rewrites every bundled ELF object's
search path as `DT_RPATH` (searched before `LD_LIBRARY_PATH`), and then builds
the AppImage with the plugin. The build fails if any object keeps a RUNPATH, or
if a decoy copy of the bundled libraries on `LD_LIBRARY_PATH` resolves ahead of
the AppDir's own.

## Android compilation versus assembly

The three ABI builds use `nix develop .#android`, including Rust targets, the
NDK, cargo-apk2 and native media. The separate assembly job uses
`nix develop .#android-package`: SDK build-tools 35.0.0, JDK 17 and Python only.
It needs `aapt`, `aapt2`, `zipalign` and `apksigner`; it never compiles Rust or
native libraries. Its SDK excludes platforms, the NDK, emulator and system images.
The job also removes the runner's unused preinstalled Android SDK before Nix.

v0.0.53's assembly failed before the packager started: installing the compilation
shell exhausted disk space while unpacking the NDK. The lightweight shell avoids
that redundant closure while keeping the same pinned SDK tools, payload checks,
16 KiB alignment, signing identity and universal/per-ABI compression policies.

PR/main Android checks run `.github/scripts/check-android-packaging-tools.sh` in
the lightweight shell. It rejects an SDK containing an NDK/emulator and uses the
actual tools to align, sign and verify a compiled-manifest fixture with the public
debug key. Python packaging regressions independently cover ABI merging, native
layout, manifest extraction policy, certificates and version validation.

## Android in-app updates and the signing key

With the `update-check` feature, the Android build can download the matching
release APK (`Nova-Android-<abi|universal>-<version>.apk`, chosen by the
device's `Build.SUPPORTED_ABIS` order) and hand it to the system installer.
Android installs an update over an existing app only when it is signed with the
same key, so every published release must keep using the key the installed
copies were signed with (see AGENTS.md on `android/keystore`); a release signed
differently makes the installer refuse the update and users must reinstall.
The updater verifies the asset size and, when GitHub reports a `digest`
(`sha256:…`) for the asset, its SHA-256; the release workflow publishes no
separate checksum file. Packagers building without `update-check` get none of
this (the install permission and the provider stay in the manifest, unused).

## Windows in-app updates (portable zip)

The same dialog (Update / Later / Skip this version, notes, progress) updates the
portable Windows build; there is no installer. Flow, all inside `update-check`:

1. The release's `Nova-Windows-x86_64-<tag>.zip` is downloaded to
   `<install>\.update-<tag>\`; its size and, when GitHub reports a `digest`, its
   SHA-256 are checked, then it is unpacked there (entries that would escape the
   folder are refused) and must contain `nova.exe` and `libmpv-2.dll`.
2. The new `nova.exe` inside the staging folder starts as
   `--apply-update <staging> <install> <pid> <old version>` and Nova quits. The
   helper waits until the old `nova.exe` can be written (the process is gone, so
   loaded DLLs are free), renames each installed file to `<name>.old`, copies the
   new one in, and on any failed step restores every `.old` file. It then starts
   the installed `nova.exe --after-update <old version>`; after a rollback it
   starts the old Nova and leaves `update-error.log` beside it.
3. Nova deletes `*.old` and `.update-*` on the next start (ten seconds in, then
   again at the next update), so a still-exiting helper does not block it.

A folder Nova cannot write to (for example Program Files) cannot self-update:
the dialog says so and opens the release page. Kit `nova-update` holds the
swap, rollback and unpack code (`swap`, host-tested) and the dialog flow (`flow`);
`src/self_update.rs` only passes Nova's product to the helper. The zip layout comes from `.github/scripts/package-windows.sh`;
keep `nova.exe` and `libmpv-2.dll` in its root or the updater refuses the bundle.
Windows builds are not code-signed at the moment, so SmartScreen behaviour for the
relaunched helper is untested.
