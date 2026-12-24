# Format and packaging review for 1.4

The library selects a route by extension. Keep scanning independent of codec
discovery. An installed decoder alone cannot establish support in a portable
build. No additional extension is enabled by this review.

## Candidate files

A local Linux check used short generated test patterns or silence. Each file
was type-checked with GIO, inspected with gst-discoverer-1.0 and played to
EOS using GStreamer playbin with fake sinks. That verifies demux and decode
on this machine. It does not exercise the app's extension gate, the GTK sink,
the sound device, the Info overlay or portable builds.

| File and MIME | Local decode and metadata | Portable components to verify | Export work before claiming trim |
| --- | --- | --- | --- |
| WebM, video/webm | VP9, 320×180, 16 fps, seekable, 1 s | matroska + vpx, plus opus/vorbis for audio. Check AV1 separately with dav1d. | WebM muxer and VP8/VP9 with compatible audio. The MKV H.264 preset is unsuitable. |
| Ogg Opus, audio/x-opus+ogg | Opus, mono 48 kHz, seekable, 1.024 s | ogg, opus, opusparse | Verify Ogg Opus headers, pre-skip, tags and end padding. The current accurate OGG preset encodes Vorbis. |
| M4A, audio/mp4 | AAC, mono 44.1 kHz, seekable, 1.138 s | isomp4, audioparsers and an AAC decoder. Check ALAC independently. | AAC inside MP4 needs a muxer. The raw AAC export path does not provide it. |

Start with WebM playback tests containing both video and audio. Include a
silent file and seek across keyframes. For each container check the displayed
codec, duration, dimensions or sample rate, track changes, seeking and EOS.
Probe trim separately and verify exported stream types, timestamps and
duration by decoding the result. Keep an unavailable export mode disabled.

## Package checks

- Linux tar.gz uses system plugins. The AppImage workflow copies the build
  runner's GStreamer plugins, a GTK sink and scanner. Test the extracted
  package on a fresh runner using its own plugin path. Check loader failures
  and dynamic libraries, including the scanner.
- Windows ZIP uses the explicit plugin list in scripts/windows/package.py.
  It includes the component families above. Test the delivered DLLs on a
  clean machine without MSYS2 on PATH. A listed DLL does not prove that its
  external codecs initialize.
- Existing portable H.264 smoke checks do not cover these candidates. For
  stills, verify the packaged GdkPixbuf loader cache with real WebP, AVIF,
  HEIF and JXL samples. Check orientation, alpha, dimensions and PNG fallback
  separately from writing the source format or cleaning EXIF.

## Desktop and refresh

The installer reads MIME types from the desktop file. Keep aliases aligned
with actual extension handling. The desktop advertises image/apng but the
scanner accepts .png and skips .apng. Verify static-frame behavior before
advertising a separate extension. The desktop passes %F while the application
accepts the first path only. Evaluate single-file %f launches with the target
file manager before changing multi-selection behavior. desktop-file-validate
also flags multiple main categories as a possible duplicate menu entry.

MediaLibrary::refresh already rescans synchronously, preserves looping and
selects the same path if it survives. Removing that path clears selection.
Saves and trash already update the current list incrementally. For an explicit
rescan, prepare a replacement on the GIO pool, cancel stale scans and reconcile
the latest selection on GTK. Preserve active edits and playback, invalidate
changed previews and choose a neighbor only after the existing switch guard.
Avoid periodic filesystem scans. Test external rename, deletion during edit,
a failed read and a save completing during the scan before adding a UI action.
