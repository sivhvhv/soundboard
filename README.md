# Soundboard

A Windows soundboard with global hotkeys that mixes your microphone and sounds into Discord.

![Soundboard window with example sounds, their keys, and the microphone and output settings](docs/screenshot.png)

Build it with [Rust](https://rustup.rs): run `cargo build --release`, copy
`target\release\soundboard.exe` to this folder and start it. Click **Set up Discord** in the app for
the one-time setup, which includes installing the free [VB-CABLE](https://vb-audio.com/Cable/).

- **Your sounds and settings:** `%APPDATA%\Soundboard`
- **Closing the window:** the app keeps running next to the clock. Click its icon to open it again, or
  right-click it and choose **Quit**
- **Start with Windows:** `tools\autostart.ps1` turns it on, `tools\autostart.ps1 -Remove` turns it off
- **Test:** `cargo test --release` (add `-- --include-ignored` to use this PC's real audio devices)

## Mic filter

The **Filter** slider keeps typing and background noise out of the microphone only; sounds are not
touched. It uses RNNoise through `nnnoiseless` (BSD-3-Clause, see `assets`) and adds about 30 ms of
delay to your voice. Turn it to 0 to switch it off.

## Fonts

Embedded: Doto (dot-matrix titles) and Space Mono (labels), both under the SIL Open Font License, and
Switzer (ITF Free Font License). See `assets` for the licenses. Nothing's own Ndot font can't be
bundled. If you have it, install it in Windows or put the file (name starting with `ndot`) in
`%APPDATA%\Soundboard\fonts`, and the app uses it for the titles.

Switzer's font files may not be shared, so they are not in this repository. To build with them, get
them from [Fontshare](https://www.fontshare.com/fonts/switzer) and put `Switzer-Regular.ttf`,
`Switzer-Medium.ttf` and `Switzer-Semibold.ttf` in `assets`. Without them, the app uses a default font.

## License

[MIT](LICENSE): free to use, change and share, with no warranty. The fonts and RNNoise keep their own
licenses, which are in `assets`.
