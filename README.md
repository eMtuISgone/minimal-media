<div align="center">
  <img src="data/icons/app.minimalmedia.viewer.svg" alt="Minimal Media Icon" width="96" height="96" />
  <h1>Minimal Media (<code>mm</code>)</h1>
  <p>A fast, lightweight GTK4 &amp; GStreamer media viewer, image annotator, and lossless audio/video trimmer for Linux with experimental Windows support.</p>
</div>

## Screenshots

| Video Playback & Trim Timeline | Audio Playback & Waveform Trim |
| :---: | :---: |
| ![Video Playback & Trim Timeline](data/screenshots/ss4.png) | ![Audio Playback & Waveform Trim](data/screenshots/ss2.png) |

| Image Annotation & Crop Editor | Clean Launch Screen |
| :---: | :---: |
| ![Image Annotation & Crop Editor](data/screenshots/ss3.png) | ![Clean Launch Screen](data/screenshots/ss1.png) |

---

## Features

- **Unified Media Library:** Opens single files, directories, or drag-and-drop media in one naturally sorted, looping folder collection. Opening a file scans its folder in the background.
- **Fast Image Viewer & Annotator (`image-edit`):**
  - The **EXIF** tag in the right-hand toolbar reviews private EXIF fields in JPEG, PNG and WebP. Confirm to save a separate `_private` copy without recompressing the image. Cancel leaves the folder unchanged.
  - Background decoding with EXIF orientation support, smooth cursor-centered zoom (up to `16x`), pan, rotation, and `Ctrl+C` clipboard copy.
  - JPEG previews from 12 megapixels up request a smaller decode to reduce peak memory. Zooming in and editing still load the full image.
  - The preview cache keeps up to three images within a 32 MiB pixel budget. The displayed image and decoder buffers are separate. Starting audio or video releases the image cache, so returning to a photo can require reloading it.
  - Cropping, rotation, and redoing an added operation reuse the current rendering to avoid replaying previous edits.
  - The check mark closes the editor. The disk saves a copy or asks before overwriting. Color, size and Tracks open inside the window and stay open when focus moves to another window or a screenshot tool. Press Esc or click outside the panel within the window to dismiss it.
  - Built-in editor with crop, freehand brush, shapes, arrows, text annotations, undo/redo, and safe saving (`original_edited.ext`).
  - Select any tool directly in the top bar. Click the active tool again to pan. Select a pen or shape for stroke width (1–48 px, initially 10 px). Click the size to drag a slider, pick a preset or type a number and press Enter. Scroll over the size for 1 px steps. Changes apply to new annotations.
  - Select **Crop**, drag a rectangle and choose **Apply Crop** or **Cancel**. Both return to panning.
  - Choose **Text** and click the image to place an empty frame, or type immediately for centered text. Click another spot to accept the current text and start the next one. Empty frames are never saved. Drag it to move, drag a corner to resize, or set the size directly (10–160 px). Adjust the color in the toolbar. Click the font name to search and press Enter to choose the first result. Use Shift+Enter for a new line. Enter and Apply accept the current text and keep the tool open. Switching tools or saving also accepts nonempty text. Each accepted change is one undo step. Esc or Cancel discards the draft. Click existing text in Text mode or double-click it in pan mode to edit it.
  - **Freehand** offers a round pen, a highlighter (40% opacity) and a dashed pen. All three create editable strokes and start at 10 px. A circular outline follows the pointer and shows the brush diameter at the current zoom. Shapes keep a separate width.
  - Select **Blur** or **Pixelate** under **Freehand**. Choose a width (1–512 px) and strength (1–100%), then click or drag. Higher strengths soften a wider area or create larger blocks. Each mode remembers its strength during the session. Each stroke stays in place and can be undone. Blur and pixelation can leave sensitive details recognizable.
  - **Eraser** restores the original image under earlier annotations and inserted images. Choose a round or square tip, width (1–512 px, initially 96 px) and opacity (1–100%). Drag or click to erase. Each stroke is one undo step. Erased regions stay in place if you move an earlier object.
  - Arrow stays active for consecutive arrows. Toggle it off to move an arrow by its body or resize it by either endpoint. Both wings of the arrowhead are selectable. Saved images are flattened.
  - Use the **Insert image** icon in the toolbar to add a local image or press **Ctrl+V** in the editor to paste a clipboard image. Drag its body to move it. Drag a corner with the left button or right-drag the image to resize it proportionally. Transparency is preserved. Each inserted image is stored at up to 2048 pixels on its longest edge. Pasting may temporarily need the full clipboard image. Enlarging it beyond this can soften details. The base image keeps its resolution.
  - With no tool active, left-click a drawing or text to select it. Left-drag its body to move it, a visible handle to resize it, or empty space to pan. Right-drag an object to resize it from the nearest corner or arrow endpoint. Use the color circle in the toolbar to recolor the selection. Click empty space or press Esc to deselect. One drag is one undo step. Objects stay editable during the session. Saved images and clipboard copies are flattened.
  - Saving briefly pauses editing while pixels are captured. You can continue editing during background encoding and writing. Later edits remain unsaved.
- **Audio & Video Playback (`playback`):**
  - Powered by GStreamer with lazy initialization (zero GStreamer overhead when viewing images) and hardware-accelerated video rendering.
  - Rapid navigation skips speculative image loads and briefly defers playback so skipped clips do not each start a decoder.
  - The speaker icon toggles mute. The header displays the current media position and folder total as `[index ~ total]`. The interface uses the first available family in this order — Fira Sans, Noto Sans, Cantarell, system sans-serif.
  - Open **Tracks** with the mixer icon beside the time display to change audio or subtitles.
  - Multi-track audio switching, volume/mute control, fullscreen mode, and `0%` idle CPU usage when stopped or exited.
- **Lossless & Accurate Media Trimming (`trim`):**
  - Interactive Cairo waveform and video timeline with draggable start/end handles and **Preview Selection**.
  - Left-click or drag to set the active start, right-click or drag for the end. Shorten the initial full range, then use **+** to add a kept range in an available gap. Click inside another kept range on the timeline to select it. **−** removes the active range. **Reset** restores the whole file.
  - **Invert Selection** (two stacked intervals) swaps the kept regions and gaps. To remove a mistake, mark just the mistake and invert. The total shows the combined duration. Preview skips the gaps and export joins the kept regions in chronological order into one file.
  - Multiple regions use **Accurate Cut**. The exporter decodes from the first start to the last end, including gaps, and encodes only the kept material. Long gaps can increase processing time.
  - **Fast Cut** mode trims at keyframe/frame boundaries without re-encoding, while **Accurate Cut** performs frame-exact re-encoding with atomic file output.
  - Image saves and media exports sync a temporary file before publication and protect new destinations against concurrent overwrites.
- **Native Desktop Integration:**
  - Ships with a `256x256` scalable SVG icon, Wayland `app_id` (`app.minimalmedia.viewer`), `.desktop` entry, and one-command default MIME registration.

---

## Downloads

Get the [latest release](https://github.com/eMtuISgone/minimal-media/releases/latest).
Verify downloads with the SHA-256 hashes in `SHA256SUMS.txt`.

- **Linux x86-64 AppImage** includes Fira Sans. Run `chmod +x MinimalMedia-*.AppImage`
  on the downloaded file and open it.
- **Linux x86-64 tar.gz** uses system fonts, GTK4 and GStreamer (see the
  prerequisites below). Extract it and run `./target/release/mm` from its folder.
- **Windows x64 ZIP** includes the runtime and Fira Sans.

## Windows x86-64 (experimental)

### Portable build

Extract the **Windows x64 ZIP** in full and open **Minimal Media.exe**
from the extracted folder. You can also drop a file onto the launcher.
Keep all subfolders together. GTK, GStreamer, image loaders and Fira Sans
are included. The fonts load privately for this app. Use a local NTFS
folder for exports. The unsigned build is checked on a separate Windows runner.

### Building from source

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

## 1. Linux prerequisites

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

## 2. Build & Install

Clone the repository and install `mm`, its icon, `.desktop` file, and default MIME associations in one command:

```bash
git clone https://github.com/eMtuISgone/minimal-media
cd minimal-media
make install
```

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

The **EXIF** tag lists the categories found before writing a copy. These may include GPS,
timestamps, author and copyright text, device identifiers, comments, software
history, maker notes and embedded previews. Camera and lens models, orientation,
color profiles and exposure settings are preserved when stored separately from
the removed fields. Existing files are never replaced. A numeric suffix avoids
name conflicts.

This is a targeted EXIF tool. Other metadata such as standalone XMP, IPTC,
PNG text, custom fields, the filename and visible image content can still
identify people or places. Review these separately before sharing.

## 3. Controls & Shortcuts

- **Navigation & Window:**
  - `Left` / `Right`: Previous / next media item in the folder
  - `Mouse 4` / `Mouse 5` (Back / Forward side buttons) navigate to the previous / next file, including in fullscreen.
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
  - `R`: Rotate clockwise
  - `Ctrl+C`: Copy current view to clipboard
  - `Ctrl+S`: Save edited image
- **Audio & Video:**
  - `Space` or `Click`: Play / pause
  - `Mouse wheel`: controls the sound

---

## 4. Supported Formats

Media detection is extension-based (ASCII case-insensitive):

- **Images:** `jpg`, `jpeg`, `png`, `apng`, `webp`, `bmp`, `gif`, `svg`, `heic`, `heif`, `jxl`, `avif`, `tiff`
- **Audio:** `mp3`, `flac`, `wav`, `ogg`, `aac`
- **Video:** `mp4`, `mkv`, `avi`, `mov`

---

## License

Licensed under the [MIT License](LICENSE).
