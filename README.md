<div align="center">
  <img src="data/icons/app.minimalmedia.viewer.svg" alt="" width="80" height="80">
  <h1>Minimal Media</h1>
  <p>Browse a folder, annotate images and trim audio or video in one lightweight desktop app.</p>
  <p>
    <a href="https://github.com/eMtuISgone/minimal-media/releases/download/v1.5.1/MinimalMedia-v1.5.1-Windows-x64.zip"><img src="data/icons/download-windows.svg" alt="Download Windows x64 portable ZIP" width="220" height="60"></a>
    &nbsp;
    <a href="https://github.com/eMtuISgone/minimal-media/releases/download/v1.5.1/MinimalMedia-v1.5.1-x86_64.AppImage"><img src="data/icons/download-linux.svg" alt="Download Linux x86-64 AppImage" width="220" height="60"></a>
  </p>
  <p>
    <a href="https://github.com/eMtuISgone/minimal-media/releases/tag/v1.5.1">v1.5.1</a> ·
    <a href="https://github.com/eMtuISgone/minimal-media/releases/download/v1.5.1/minimal-media-v1.5.1-linux-x86_64.tar.gz">Linux tar.gz</a> ·
    <a href="https://github.com/eMtuISgone/minimal-media/releases/download/v1.5.1/SHA256SUMS.txt">SHA-256</a> ·
    <a href="https://github.com/eMtuISgone/minimal-media/releases/latest">Latest release</a>
  </p>
</div>

## Screenshots

| Image editor | Video trimming |
| :---: | :---: |
| [![Editing a text label and arrow on a landscape](data/screenshots/ss3.png)](data/screenshots/ss3.png) | [![Selecting a video segment with Accurate Cut](data/screenshots/ss4.png)](data/screenshots/ss4.png) |
| **Media information** | **Audio trimming** |
| [![Viewing image dimensions and file details](data/screenshots/ss1.png)](data/screenshots/ss1.png) | [![Keeping two ranges on an audio waveform](data/screenshots/ss2.png)](data/screenshots/ss2.png) |

## Downloads

| Package | Getting started |
| --- | --- |
| **Windows ZIP** (experimental) | Extract the entire archive and open **Minimal Media.exe**. Keep all subfolders together. The portable build is unsigned. Use a local NTFS folder for exports. |
| **Linux AppImage** | Run `chmod +x MinimalMedia-v1.5.1-x86_64.AppImage` in the download folder, then open the file. |
| **Linux tar.gz** | Extract the archive and run `./target/release/mm`. This smaller package uses system fonts, GTK4 and [GStreamer plugins](#linux-prerequisites). |

The ZIP and AppImage include Fira Sans. Drop a supported media file onto the window to browse its folder.

## Features

> [!IMPORTANT]
> Keep your originals and export to a new file. Video trims re-encode the picture and audio, so quality and file size can change. The exporter includes all decoded audio tracks, regardless of the playback selection. It stops if a required track cannot be encoded or linked. Subtitles are omitted. The trim panel shows a reminder and asks for confirmation when the player detects subtitles or you replace an existing video.
>
> Saving an edited image does not carry over the original EXIF or ICC profile. On Linux, new files are private to your account by default. Replacing a regular file preserves its Unix permission bits. Choose a regular file or a new name when the destination is a symbolic link. Check ownership and access rules before sharing sensitive files.

Closing the window with unsaved image edits offers **Save**, **Discard** or
**Cancel**. Closing the trim panel or the window during export asks before
cancelling. Switching files waits for the export worker to finish. You can cancel
through the data sync. Once the final file replacement starts, the app reports
that it is finishing the save. On Windows, replacing the playing file stops playback first.
Wait for audio waveform analysis to finish before replacing the original.

Open a file to browse its folder in natural order. Minimal Media scans the folder in the background and loops back to the first item after the last.

<details>
<summary><strong>Edit images and remove private EXIF data</strong></summary>

- The **EXIF** tag in the right-hand toolbar reviews private EXIF fields in JPEG, PNG and WebP. If the original has changed on disk, reopen it before cleaning EXIF. With an untouched image, confirm to save a separate `_private` copy without recompressing it. After editing, the tag offers a PNG of the edited canvas. Cancel leaves the folder unchanged.
- Background decoding with EXIF orientation support, smooth cursor-centered zoom (up to `16x`), pan, rotation, and `Ctrl+C` clipboard copy.
- JPEG previews from 12 megapixels up request a smaller decode to reduce peak memory. Zooming in and editing still use full resolution. The editor reuses decoded pixels when available and otherwise loads the original in the background. A downsized WebP preview can keep one native buffer of up to 48 MiB for 1.2 seconds to speed up an immediate edit or zoom. After that, editing can require another decode.
- Cached images are checked against file metadata before reuse. If you open another image while editing, Minimal Media decodes its preview before asking you to discard changes. The preview cache keeps up to three images within a 32 MiB pixel budget. The displayed image and decoder buffers are separate. Starting audio or video releases the image cache, so returning to a photo can require reloading it.
- Opening the editor shares the original until the first change. At reduced zoom, a display-only background of up to 12 MiB avoids rescaling the entire canvas on every brush movement. Save and copy use the full rendered canvas. Closing a fit-view edit returns to the preview.
- Cropping, rotation, and redoing an added operation reuse the current rendering to avoid replaying previous edits.
- The check mark closes the editor. The disk saves a copy or asks before overwriting. Color, size and Tracks open inside the window and stay open when focus moves to another window or a screenshot tool. Press Esc or click outside the panel within the window to dismiss it.
- Built-in editor with crop, freehand brush, shapes, arrows, text annotations, undo/redo, and safe saving (`original_edited.ext`).
- Select any tool directly in the top bar. Click the active tool again to pan. Select a pen or shape for stroke width (1–48 px, initially 10 px). Click the size to drag a slider, pick a preset or type a number and press Enter. Scroll over the size for 1 px steps. Changes apply to new annotations.
- Select **Crop**, drag a rectangle and choose **Apply Crop** or **Cancel**. Both return to panning. While the crop is pending, apply or cancel it before saving or copying.
- Choose **Text** and click the image to place an empty frame, or type immediately for centered text. Click another spot to accept the current text and start the next one. Empty frames are never saved. Drag it to move, drag a corner to resize, or set the size directly (10–160 px). Adjust the color in the toolbar. Click the font name to search and press Enter to choose the first result. Use Shift+Enter for a new line. Enter and Apply accept the current text and keep the tool open. Switching tools or saving also accepts nonempty text. Each accepted change is one undo step. Esc or Cancel discards the draft. Click existing text in Text mode or double-click it in pan mode to edit it.
- **Freehand** offers a round pen, a highlighter (40% opacity) and a dashed pen. All three create editable strokes and start at 10 px. A circular outline follows the pointer and shows the brush diameter at the current zoom. Shapes keep a separate width.
- Select **Blur** or **Pixelate** under **Freehand**. Choose a width (1–512 px) and strength (1–100%), then click or drag. Higher strengths soften a wider area or create larger blocks. Each mode remembers its strength during the session. Each stroke stays in place and can be undone. Blur and pixelation can leave sensitive details recognizable.
- **Eraser** restores the original image under earlier annotations and inserted images. Choose a round or square tip, width (1–512 px, initially 96 px) and opacity (1–100%). Drag or click to erase. Each stroke is one undo step. Erased regions stay in place if you move an earlier object.
- Arrow stays active for consecutive arrows. Toggle it off to move an arrow by its body or resize it by either endpoint. Both wings of the arrowhead are selectable. Saved images are flattened.
- Use the **Insert image** icon in the toolbar to add a local image or press **Ctrl+V** in the editor to paste a clipboard image. Drag its body to move it. Drag a corner with the left button or right-drag the image to resize it proportionally. Transparency is preserved. Each inserted image is stored at up to 2048 pixels on its longest edge. Pasting may temporarily need the full clipboard image. Enlarging it beyond this can soften details. The base image keeps its resolution. Undo and redo keep up to 128 MiB of inserted image pixels beyond those currently in use. Older steps can expire when you delete or undo many large images.
- With no tool active, left-click a drawing or text to select it. Left-drag its body to move it, a visible handle to resize it, or empty space to pan. Right-drag an object to resize it from the nearest corner or arrow endpoint. Use the color circle in the toolbar to recolor the selection. Click empty space or press Esc to deselect. One drag is one undo step. Objects stay editable during the session. Saved images and clipboard copies are flattened.
- Saving briefly pauses editing while pixels are captured. You can continue editing during background encoding and writing. Later edits remain unsaved.

</details>

<details>
<summary><strong>Play audio and video</strong></summary>

- GStreamer starts when you open audio or video. It selects a decoder automatically and can share video frames with GTK on supported hardware.
- Rapid navigation skips speculative image loads and briefly defers playback so skipped clips do not each start a decoder.
- The speaker icon toggles mute. The header displays the current media position and folder total as `[index ~ total]`. The interface uses the first available family in this order — Fira Sans, Noto Sans, Cantarell, system sans-serif.
- Open **Tracks** with the mixer icon beside the time display to change audio or subtitles.
- Multi-track audio switching, volume/mute control, fullscreen mode, and `0%` idle CPU usage when stopped or exited.

</details>

<details>
<summary><strong>Trim and join selected ranges</strong></summary>

- Interactive Cairo waveform and video timeline with draggable start/end handles and **Preview Selection**.
- Left-click or drag to set the active start, right-click or drag for the end. Shorten the initial full range, then use **+** to add a kept range in an available gap. Click inside another kept range on the timeline to select it. **−** removes the active range. **Reset** restores the whole file.
- **Invert Selection** (two stacked intervals) swaps the kept regions and gaps. To remove a mistake, mark just the mistake and invert. The total shows the combined duration. Preview skips the gaps and export joins the kept regions in chronological order into one file.
- Multiple regions use **Accurate Cut**. The exporter decodes from the first start to the last end, including gaps, and encodes only the kept material. Long gaps can increase processing time.
- **Fast Cut** is available for supported single-range audio exports. Cuts follow packet boundaries. For precise timing, especially in short Vorbis clips, use **Accurate Cut**. Video uses **Accurate Cut** and is always re-encoded.
- Image saves and media exports sync a temporary file before publication and protect new destinations against concurrent overwrites. If an existing destination changes after confirmation, a final metadata check can stop the save. Reopen a changed original or save under a new name.
- Audio export checks the file contents before cutting. If the format cannot be verified, check the extension and keep the original.
- Trimming and joining Ogg files requires a single logical audio stream. Multiple or chained streams are rejected to prevent silent track loss.
- Closing the trim panel clears the preview stop point. If playback reports a corrected duration, review the adjusted ranges. If all ranges are outside the media, use **Reset** to select the full file. If the duration changes during an export dialog, review the selection and export again.

</details>

<details>
<summary><strong>Integrate with the Linux desktop</strong></summary>

- Ships with a scalable SVG icon, Wayland `app_id` (`app.minimalmedia.viewer`), `.desktop` entry, and one-command default MIME registration.
- The Linux desktop entry opens each selected file separately. Use `--no-mime` during installation to keep your current defaults.

</details>

## Check video memory on a development build

Run the same video with automatic and software decoding. Close the viewer between runs.

```bash
env MINIMAL_MEDIA_VIDEO_CAPS=1 ./target/release/mm video.mp4
env MINIMAL_MEDIA_VIDEO_CAPS=1 MINIMAL_MEDIA_FORCE_SW_DECODERS=1 ./target/release/mm video.mp4
```

For a development AppImage, substitute its path for `./target/release/mm`. On Windows use
`cargo run --locked -- video.mp4` with the same environment variables in UCRT64.
The software override applies to the default `playbin`.

Compare the **Negotiated video caps** lines for the decoder (`src`) and GTK (`sink`).
Matching `DMABuf` and `drm_format` values indicate a compatible shared-buffer path.
`SystemMemory` with I420 at the decoder and RGB at GTK indicates a format conversion.
These logs describe each endpoint. They cannot count copies inside the driver or compositor.

To compare playback CPU, memory and available GPU engine counters, build `mm` in release
mode and run `python3 scripts/playback-benchmark.py video.mp4` from the repository root.
Use a clip longer than seven seconds. The script opens and closes its own viewer
windows and writes `target/playback-report.json`. Python is only needed for the test.
See [video playback measurements](docs/playback-benchmarks.md) for details.
See [viewer measurements](docs/viewer-benchmarks.md) for 4K startup, navigation memory and idle CPU.

## Image decode benchmarks

The benchmark also compares Blur, Pixelate sampling and pixel preparation for saving and copying. Supported x86-64 systems use AVX2 paths for blur and RGB/RGBA output. Pixelate keeps Cairo sampling.

On x86-64, the viewer and editor automatically use AVX2 when the CPU and OS support it. Other systems use the portable conversion. Both paths use the same rounding rules.

[Linux and Windows measurements](docs/pixel-benchmarks.md) cover file reading, JPEG or PNG decoding, orientation, preview scaling and conversion to Cairo pixels. They exclude window startup and painting.

The **Image decode benchmarks** workflow runs the comparison on Linux and Windows UCRT64. On an AVX2 x86-64 host with the build prerequisites installed, run `cargo test --release --locked --lib paired_file_decodes -- --ignored --nocapture`. The summary and raw timings go to `target/decode-report/`.

## Build on Windows

Use the **UCRT64** terminal from [MSYS2](https://www.msys2.org/).
Update with `pacman -Syu` and restart UCRT64 if prompted. In the repository root run

```bash
pacman -S --needed mingw-w64-ucrt-x86_64-{gcc,rust,pkgconf,gtk4,adwaita-icon-theme,gstreamer,gst-plugins-base,gst-plugins-good,gst-plugins-bad,gst-plugins-ugly,gst-plugins-rs,gst-libav,librsvg,webp-pixbuf-loader,libheif,libavif,libjxl}
gst-inspect-1.0 gtk4paintablesink
cargo test --locked
cargo build --release --locked --bin mm
./target/release/mm.exe
```

Run from UCRT64 so the program can find the GTK and GStreamer DLLs and plugins.
The release executable hides its console. Use `cargo run --locked` for diagnostics.
Use an NTFS directory for saves and exports. Publishing a new file requires
hard links to avoid replacing a file created concurrently.
For a portable copy, use the Windows CI artifact instead of copying the build output alone.

## Linux prerequisites

On **Arch / CachyOS**, install Rust, GTK4, build tools, and GStreamer plugins:

```bash
sudo pacman -S --needed \
  gtk4 base-devel pkgconf rustup \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-libav gst-plugin-gtk4 gst-plugin-va
```

On **Debian / Ubuntu**:

```bash
sudo apt install --no-install-recommends \
  libgtk-4-dev build-essential pkg-config \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
  gstreamer1.0-libav gstreamer1.0-gtk4 gstreamer1.0-vaapi
```

On **Fedora**:

```bash
sudo dnf install \
  gtk4-devel gcc pkgconf-pkg-config \
  gstreamer1-devel gstreamer1-plugins-base-devel \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free \
  gstreamer1-plugins-ugly-free gstreamer1-libav gstreamer1-plugin-gtk4
```

*(Optional)* Verify your local toolchain, GTK4, and GStreamer plugins before building:

```bash
bash scripts/preflight.sh
```

---

## Build and install on Linux

Clone the repository and install `mm`, its icon, `.desktop` file, and default MIME associations in one command:

```bash
git clone https://github.com/eMtuISgone/minimal-media
cd minimal-media
make install
```

### Updating a Linux installation

The installer stages the binary, desktop entry and icon, checks ownership again after building and records checksums. Use a prefix on a filesystem that supports hard links. Updates and removal stop if they encounter an unrecognized or modified regular file. For installations made before 1.5.0, verify and move the old files to a backup location first, or choose a separate prefix. Check which program owns `bin/mm` before moving it.

### Additional Install Options

- **Install without setting default MIME handlers:**
  ```bash
  make install-no-mime
  ```
- **Install system-wide under `/usr/local`:**
  ```bash
  make build && make install-system
  ```
- **Use the install script directly:**
  ```bash
  bash scripts/install.sh --help
  ```
- **Uninstall:**
  ```bash
  make uninstall
  ```

---

### Private EXIF cleanup

After editing, use **EXIF → Save edited PNG** to export the visible result,
including applied crops, blur and pixelation. This also works after Save As.
The new `_private.png` omits source metadata, including the ICC color profile,
so colors can change. Exporting this copy leaves your editing history and
unsaved status intact. Check the saved pixels before sharing.

For an untouched image, the **EXIF** tag lists the categories found before writing a copy. These may include GPS,
timestamps, author and copyright text, device identifiers, comments, software
history, maker notes and embedded previews. Camera and lens models, orientation,
color profiles and exposure settings are preserved when stored separately from
the removed fields. Existing files are never replaced. A numeric suffix avoids
name conflicts.

JPEG comments and data appended after the main image are preserved. The
review warns when it detects these alongside fields selected for removal.

This is a targeted EXIF tool. Other metadata such as standalone XMP, IPTC,
PNG text, custom fields, the filename and visible image content can still
identify people or places. XMP can contain GPS coordinates. Review these separately before sharing.

## Controls and shortcuts

- **Navigation & Window:**
  - Use `Alt+Left` / `Alt+Right` or `Page Up` / `Page Down` to switch files. In the image viewer, `Left` / `Right` also switch files. During playback they seek back or forward 10 seconds.
  - `Mouse 4` / `Mouse 5` (Back / Forward side buttons) navigate to the previous / next file, including in fullscreen.
  - In fullscreen, controls and the pointer hide after three seconds of inactivity. They remain visible while you drag the playhead or a trim handle. Move the pointer to show them. Closing Info, Tracks or the image editor restarts the delay.
  - `I` or the small circled `i` in the header toggles a media information panel below the button. It stays open when another app or a screenshot tool takes focus. Click elsewhere in the window, press `Esc` or switch files to close it.
  - Drag across rows to select labels and values together. With the panel open, `Ctrl+A` selects all details and `Ctrl+C` copies the selection, or all details if nothing is selected. The copy icon always copies all details as plain text.
  - File details include size, extension and MIME type. Images show dimensions (rendered size for SVG). Audio and video show available playback details such as duration, codecs, bitrate, resolution, frame rate, sample rate and channels.
  - `Esc`: Exit fullscreen or close active editor
  - `Delete` outside the image editor asks to move the current file to Trash (guarded during active exports).
- **Images:**
  - `Mouse Wheel` / `+` / `-`: Cursor-centered zoom
  - Middle-click the image to center it and fit it to the window in the viewer or editor. Rotation and edits are preserved.
  - `Delete` in the editor removes the selected object. Use `Ctrl+Z` to restore it and `Ctrl+Y` to redo.
  - `Ctrl+V` in the editor pastes an image as a selected object. Text fields keep normal text editing shortcuts.
  - `R` rotates clockwise in the image viewer.
  - `Ctrl+C`: Copy current view to clipboard
  - `Ctrl+S`: Save edited image
- **Audio & Video:**
  - `Space` or `Click`: Play / pause
  - `Mouse wheel`: controls the sound

---

## Supported formats

The list describes recognized extensions. Decoding depends on installed image loaders and GStreamer plugins. Export uses separate format checks. See the [format and packaging review](docs/format-review.md) and [editor measurements](docs/editor-performance.md).

Media detection is extension-based (ASCII case-insensitive):

- **Images:** `jpg`, `jpeg`, `png`, `webp`, `bmp`, `gif`, `svg`, `heic`, `heif`, `jxl`, `avif`, `tif`, `tiff`
- **Audio:** `mp3`, `flac`, `wav`, `ogg`, `aac`
- **Video:** `mp4`, `mkv`, `avi`, `mov`

---

## License

Minimal Media is licensed under the [MIT License](LICENSE).

The screenshots use sample photos from Unsplash
([mountains](https://images.unsplash.com/photo-1464822759023-fed622ff2c3b),
[lake](https://images.unsplash.com/photo-1470770841072-f978cf4d019e) and
[stars](https://images.unsplash.com/photo-1475274047050-1d0c0975c63e)).
See the [Unsplash License](https://unsplash.com/license).
