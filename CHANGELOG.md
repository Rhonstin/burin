# Changelog

## v0.1.2

- Builds again on Rust 1.100+: tauri-build 2.8 handles cargo's new build-dir layout
  (the sidecar used to be copied into `target/debug/build` and fail with "Is a directory")
- New `burin-gpui` crate: an experimental native front end on GPUI, sharing
  `burin-core` and `burin-writer` (not part of the installers yet)

## v0.1.1

- Linux AppImage: no longer bundles libwayland, which crashed WebKit on newer
  distros such as Fedora 44 ("Could not create default EGL display: EGL_BAD_PARAMETER")
- Release builds: one draft release per tag (parallel jobs no longer race)

## v0.1.0 — first preview

First release of Burin, a Tauri v2 + Rust port of balenaEtcher.

**Flashing**
- Images from a file or an http(s) URL: raw (`.img`, `.iso`, …), `.gz`, `.xz`, `.bz2`, `.zst`, `.zip`
- Streams and decompresses straight to the drive (no temporary files)
- Several drives at once; a failing drive is dropped while the others finish
- Read-back verification (xxh3-128), optional eject when done
- URLs: exact image size via HTTP range requests, automatic resume after a dropped connection

**Safety**
- The privileged writer re-checks every target on its own: system drives need explicit
  confirmation, write-protected and too-small drives and the drive holding the image are refused
- Drives are opened exclusively (Linux `O_EXCL`), so a still-mounted drive is never written

**Platforms**
- Linux: tested on real drives (pkexec for elevation)
- macOS (Apple silicon, Intel) and Windows: built by CI, not yet tested on real drives;
  installers are unsigned

**Not yet ported:** cloning a drive, `.dmg` images, skipping unused ext partitions,
Raspberry Pi usbboot, auto-update, translations.
