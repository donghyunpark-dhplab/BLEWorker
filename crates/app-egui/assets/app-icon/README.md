# BLEWorker app icon

The BLEWorker app icon, made for BLEWorker by its owner's company (DHPLab). It is the product's
own artwork, **not** a third-party asset, so it has no entry in `THIRD-PARTY-NOTICES.txt`.

The files below are the delivered set, kept unchanged. The SHA-256 list at the end records them.

## Files

- `bleworker-icon.svg`: master, 1024 grid.
- `bleworker-icon-small.svg`: simplified drawing, the source of the 16 and 24 px images.
- `bleworker-icon-{16,24,32,48,64,128,256,512,1024}.png`: transparent RGBA.
- `icon.ico`: 16 to 256 px, PNG inside.

## Rule: use the PNG and ICO as delivered

Never re-render, resize or re-encode them from the SVGs. The 16 and 24 px images come from the
simplified SVG on purpose; scaling the master down gives a worse result. Replace files only with a
new delivery from the designer, and update the list below in the same change.

## Where it is used

- Window icon: `bleworker-icon-256.png`, embedded in `src/app_icon.rs`.
- Windows exe icon and version info: `icon.ico`, embedded by `build.rs` (`winresource`).
- The sized PNGs are kept for the Linux packaging (.deb / AppImage, stage 4).

## SHA-256

`cargo test -p app-egui` (`app_icon::tests::delivered_files_match_the_recorded_sha256`) checks every
file in this folder against this list, and that no unlisted file is present.

```
c87b3765ccf194c41e37674f87ee1566ff27f4f28c04679893f95f3c8e4b356b  bleworker-icon-1024.png
96705bd4cc6e9a41ff0b44ffc7118f2b828f63301e6aa597a35321081252fb42  bleworker-icon-128.png
abf4e10b64d6c5b4e0f72f800eda092fe5595014dce5a4b280bdda1f3be88af2  bleworker-icon-16.png
d451124521db9dbd6d06b154edd3e6ff12a9d67cc69d620f5c8ec922a73bcb4f  bleworker-icon-24.png
3bba79d3e2b6a0d4d51df075d9047f402901851654092f450f21030615594874  bleworker-icon-256.png
28bb166040a7160ec86f87e79641496eaca8fe4420779126ba001e38c770e432  bleworker-icon-32.png
4edfb8198fcdce42333b516e62f58435a230b1d3e088b3c071a134c9bf02799e  bleworker-icon-48.png
e4c3dc62e16e85c0feeb37b1ed4d91c9ef7217cb2b1799a0045f564d740096b4  bleworker-icon-512.png
147d3183e130a635f22144ebc059d6ac318b95d514bde09ee249591617e5e071  bleworker-icon-64.png
b602de4990d1b79724b85b7cb4a2a849dabab0fceb967669c6810057ffd62694  bleworker-icon-small.svg
766398a748ca3729b1d562e3eb2b6a27df0d76eb50a31957fcf231c66d4368f0  bleworker-icon.svg
8ed2b3002af26d723742971f7cdd85beb318705ef4d768f4c5c1e61b25f618ec  icon.ico
```
