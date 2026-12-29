## Preview memory and directory scans

The viewer keeps at most three inactive previews with a combined pixel budget
of 32 MiB, measured using Cairo stride and height. It takes a requested preview
before caching the outgoing one to avoid evicting a cache hit. The displayed
surface and temporary decoding buffers are outside this budget. Full-resolution
raster decoding followed by bilinear scaling remains unchanged.

Directory scans filter extensions before calling Rust's portable
`DirEntry::file_type`. This lets filesystems reuse directory entry information
while preserving the rule that directory scans skip symlinks.

## Memory during navigation and playback

Before prefetching, make room for one maximum-size ARGB32 preview by evicting
older entries. This reduces overlap between retained and incoming buffers.
Only prefetch while viewing images. On entry to audio or video, release the
displayed image and cache, clear pending requests and invalidate late results.
An active decoder can finish in the background. Returning to an image after
playback can require another decode. The cache budget does not limit total RSS.

## Large folders and rapid image navigation

Filter and sort directory entry names before joining the parent path. Use the
same natural ordering and exact filename tie-break for binary selection.

A new navigation generation invalidates previous work even on cache hits.
Check after raster loading and before pixel conversion. An in-flight GdkPixbuf
call still finishes. If a superseded decode has a foreground replacement,
the worker waits up to 55 ms once to combine key repeats. The wait releases
the queue lock and does not run on GTK's main thread. Ordinary opens bypass it.

## File opening, playback and editor memory

File opens use GIO's blocking pool for canonicalization, directory enumeration
and sorting. A cancellable belongs to each request. Check it during enumeration,
around sorting and on the GTK thread before publishing results. The selected
item appears when the scan finishes. Save and export refreshes remain synchronous.

Video playback leaves frame presentation to the GTK paintable and disables
the unused GstBaseSink last-sample reference. VA decoder discovery logging
runs once per process. Subtitle lookup keeps exact-name priority, then finds
the lexical minimum among matching files without sorting all candidates.

Drawing, cropping, rotating and redoing an edit advance the current rendering
by one operation. Geometry reads the current surface and creates a new one.
Undo still replays the history, releasing the previous rendering first.
A failed rebuild cannot leave stale pixels available for saving.

## Rapid mixed-media navigation

Every step updates the selection immediately. Steps less than 350 ms apart
skip speculative image decoding. For such steps into audio or video, a single
160 ms timer starts playback only if the selection survives. Opening a file
directly and isolated navigation steps start immediately.

On Linux/glibc the executable sets a 512 KiB mmap threshold before GTK starts,
unless explicit allocator tuning is present. This process-wide choice keeps
large allocations eligible for separate mappings after repeated video teardown.
It can increase mapping overhead. It is not a hard RSS limit. Other platforms
use their normal allocator behavior.

## Shared output publication

Image saves and trim exports reserve a sibling temporary file exclusively.
A shared guard removes incomplete output. A sync failure aborts publication.
Confirmed replacements use rename. New files use renameat2 with RENAME_NOREPLACE
on GNU/Linux. On other targets, publication requires filesystem hard-link support
and fails safely if unavailable. This avoids silently replacing a destination
created by another writer after the save dialog opened.

## Large JPEG previews and image saves

For JPEG previews at or above 12 million pixels, request a reduced decode
bounded by the longer preview edge before applying EXIF orientation. This
trades some preview sharpness for lower peak memory. Keep the oriented
original dimensions for zoom. If scaled loading fails, use the usual full
decode. Full zoom and the editor always use the original.

Keep Cairo surfaces on the GTK thread. Capture the rendered revision into a
single RGB or RGBA buffer in strips, yielding to GTK between batches. Pause
edits during capture and prevent concurrent saves, closing and media switches
until publication finishes. A GIO worker owns the buffer, encodes and commits
the file. Only the captured revision becomes clean on success. Insert the
saved path directly into the current sorted library to avoid a synchronous
rescan. Unrelated external folder changes appear on the next scan.

## Mouse side buttons

Bind the Back and Forward side buttons to previous and next media on press.
Use window capture so the same actions work over images, playback and fullscreen
content. Keep text focus, popover and media switch guards. Filter specifically
for GDK buttons 8 and 9 on Linux to leave scrolling and dragging unchanged.

## On-demand media information

The header button and the I key (including Turkish dotted and dotless forms)
toggle a selectable information panel. Escape dismisses the panel first.
Only an open panel queries file size and content type through asynchronous
GIO. Image dimensions come from the current viewer entry for the same path.
SVG reports rasterized size. Playback uses the current session's duration,
selected track tags and negotiated caps where available. No second decoder,
media cache or persistent timer is needed. A bounded readiness check covers
early opens. Closing the panel or switching files cancels pending work.

## Media information placement

A compact Cairo information icon anchors a rounded GTK popover with an
upward arrow. Keep the header visible while the popover is open in fullscreen.
The editor hides the header, so keyboard requests there use the top of the
editor. Closing cancels the query and detaches the popover from its parent.

## Selective EXIF cleanup

The image-edit shield reviews EXIF categories before the user confirms a new
sibling copy. Cancel is the default. Keep ordinary technical data including
orientation, exposure and camera/lens models. Remove location, identity,
timestamps, free text, manufacturer notes, associated preview directories
and embedded editing records that could reveal personal details. Standalone
XMP, IPTC and other metadata remain outside this operation.

Scan JPEG markers, PNG chunks or WebP chunks on a GIO worker. Reject multiple
EXIF blocks and blocks over 2 MiB. Rebuild TIFF directories in zeroed storage
at the original offsets so removed payloads and preview bytes are discarded.
Stream the remaining file unchanged, including compressed image data and ICC
profiles. Update the PNG EXIF checksum. Check the staged EXIF and source
length and modification time before atomic publication without overwrite.

## Drawing and text sizes

Show one size control in the Draw sidebar for the selected tool. Freehand,
rectangle, ellipse and arrow share a stroke width. Text retains its own font
size. Each GTK adjustment feeds the toolbar display, slider, numeric input,
presets and canvas. Create the corresponding popover on first use and reuse
it. Size changes affect future operations without modifying edit history or
allocating a new image surface. Scrolling on the canvas still zooms.

## Editing annotations in the current session

Keep the operation order and store annotations in the coordinates in which
they were created. Compose subsequent crop and rotation transforms for hit
testing and drawing. Prefer visible strokes over hollow interiors. Use corners
for resizing, endpoints for arrows and proportional font sizing for text.

During a drag, preview only the selected object's changes on the GTK canvas.
On release, repaint the existing output surface from the original. Rerasterizing
a rotated vector can produce slightly different antialiasing at its edges.
Store an inverse geometry and style record per edit. Freehand edits reuse the
point buffer. Keep handles on the canvas and flatten saved and copied images.

## Idle canvas gestures

Pan and Draw with no active tool share object selection. Left-drag moves an
object even when starting on a handle. Empty space still pans. Right-drag
resizes directly from the nearest corner or arrow endpoint, keeping the
opposite one fixed. Opening Draw preserves a Pan selection for recoloring.
Wheel zoom and active drawing and crop gestures keep their existing behavior.

## Canvas text editing

Create the text popover and searchable list of Pango font families on first
use and reuse them. The Text tool opens a draft where the user clicks or
edits text at that point. An idle double-click also reopens existing text.
Enter, Apply or clicking outside commits nonempty text. Shift+Enter inserts a
line break. Esc, Cancel and empty drafts leave the document unchanged.

Keep the typing preview readable at a fixed size. Store the font family,
weight choice, italic flag and pixel size with the annotation. A replacement
keeps its original baseline, color and operation order. Swap only the text
operation on undo and redo. Share Pango layout settings with hit testing and
rendering. Exported images remain flattened.

## Font search, media information and inserted images

Keep font search in the text popover. A case-insensitive substring filter
updates the list while typing. Enter chooses the first match without
committing the text. Keep media information non-modal so I, Escape and
navigation stay available. Dismiss it on a click elsewhere in the window.

Load an inserted local image asynchronously, apply its orientation and
preserve alpha. Limit the longest edge to the smaller of the canvas long
edge and 2048 pixels, with no upscaling at import. This bounds retained ARGB
pixels to 16 MiB per insertion. Decoder scratch buffers are additional.
Share the surface during drags and store geometry changes in undo history.
Right-drag keeps the opposite corner fixed and preserves aspect ratio.

## Visible handles and continued typing

A visible handle now takes priority over moving an object on left-drag.
Left-drag on the body still moves it and right-drag still resizes from the
nearest corner or arrow endpoint. This applies to every selectable object.

Keep one fixed-width, ellipsized label inside the font button. Update that
label in place so long names cannot expand the text popover during selection.
Clicking a result and pressing Enter in search both return to the same draft
and focus its text view.

## Erasing edits and selecting arrows

Erase reveals the underlying original, including transparency, over all
preceding edits. Later edits draw over it. Keep the stroke fixed on the
canvas and record its points, brush settings, shared original surface handle
and original-to-canvas transform. Clip to the union of swept round or square
tips and apply opacity once per stroke. Avoid retaining pixel masks or image
snapshots for undo. Fully erased areas block hits on earlier objects.

Return to idle with the arrow selected after drawing it. Both wings use the
same geometry for rendering and hit testing. The insert button uses a plain
Cairo landscape icon alongside the eraser.

## Pen styles and local image effects

Freehand objects retain a pen style. The highlighter uses a single stroke at
40% opacity. Dash length scales with stroke width.

Blur and pixelation share a round brush and have independent strengths.
Sample the composited image inside the stroke bounds with a small margin.
Align the sampling grid to the canvas so blocks stay put as a stroke grows.
Pixelation uses nearest-neighbor enlargement. Blur smooths the reduced
sample in place before bilinear enlargement. Store the path and settings
for undo. While dragging earlier objects, preview filtered regions from
the committed rendering and recompute on release. A later crop can remove
samples near its edges, so replay those edits in their original order.

## Freehand tool grouping

Group the three pens, Blur and Pixelate as mutually exclusive Freehand modes.
Show a circular brush outline in canvas coordinates. Start pens at 10 px,
preserve the 4 px shape default and keep the shared 96 px effect default.

## Multiple kept ranges in Trim

Store ordered, disjoint kept intervals. Inversion uses their complement
over the whole source. Preview advances on each bounded playback EOS.
One output file contains all kept regions in source order.

Use one Accurate Cut pipeline for multiple intervals. Decode through gaps
between the outer boundaries and discard excluded samples before encoding.
This trades decode time for bounded memory and one encoder/muxer lifetime.
Map each decoded PTS through its GStreamer segment before cutting, so
container offsets do not drop reordered video frames. Both tracks use the
same cumulative kept duration. Preserve single-range export behavior.

## Media information selection and screenshots

Keep the arrow and header anchor on a non-modal in-window GTK overlay
so a compositor focus change cannot dismiss the panel. In-app outside
clicks, the close button, I, Escape and changing files still dismiss it.
Render keys and values in one selectable label. Escape markup and use
plain text for both partial selections and the copy-all button. Handle
Ctrl+A and Ctrl+C before image shortcuts while the panel is visible.

## Canvas shortcuts and reversible object deletion

Middle-click fits and centers the current image in the viewer and editor.
Preserve orientation, document history and selection. Delete in the editor
moves the selected object into undo history with its previous index. Restore
that index before replaying older actions. Undo availability follows history
even when deleting the final object returns the canvas to its initial state.

Request a clipboard texture asynchronously on Ctrl+V. Use premultiplied
ARGB and the same retained size limit, task cancellation and placement as
file insertion. The full clipboard texture and conversion surface can exist
temporarily. Leave text-field shortcuts to GTK.

## Direct editor tools

Expose Crop and the annotation tools in the header. A single optional tool
selection controls input. An empty selection allows dragging objects or
panning the canvas. Keep the color picker available for recoloring objects.
Show only the active tool’s settings below the header. Reduce spacing in
narrow windows and allow horizontal scrolling at smaller widths. Use a
lavender underline for the active tool and keep drawing colors independent
of the application accent.

## Toolbar symbols and screenshot-friendly panels

Use a check mark for Done, a disk for Save and a labeled tag for EXIF.
The mixer opens Tracks. Select kept ranges directly on the timeline.
Use two stacked intervals to represent inversion.

Color, size, text and Tracks popovers do not take an automatic dismissal
grab. While mapped, listen for outside presses on the main window and
Escape. Keep text draft cancellation and font search handling local to the
text editor. A compositor screenshot shortcut must leave the panel open.

## Window focus and live text editing

On Sway with focus following the pointer, a GTK popup may disappear even
with autohide disabled. Place color, size and Tracks in the main overlay.
Attach dismissal controls only while the panel is mapped. Keep the text
editor in a reusable sidebar with live canvas placement and resizing.
Use the same annotation geometry for draft and committed text. Record
one change per accepted draft. Keep Arrow active until explicitly toggled
off or another tool is chosen. Prefer installed serif families for UI labels.

## Interface typography and repeated text placement

Use installed Fira Sans, Noto Sans, Cantarell or system sans-serif, in
that order. Use regular descriptions, medium controls and numeric values,
and semibold titles. Allow GTK to measure labels with vertical padding.
Show lavender underlines on hover, press or persistent active state only.

Keep the Text tool active between placements. Commit a nonempty draft when
another position is chosen. Draw the empty frame and caret on the canvas
only. Preserve separate pen and shape widths, both initially 10 px, and
start the eraser at 96 px.

## Initial Windows x86-64 support

Use MSYS2 UCRT64 to keep Rust, GTK4 and GStreamer on the same ABI. Check
gtk4paintablesink before building. Use the Windows GUI subsystem for release
builds and keep a debug console for diagnostics. Prefer ordinary drive and
UNC paths for GIO only when resolving them returns the same canonical path.
Keep the existing race-safe hard-link publication on Windows.

## Portable Windows test archive

Windows builds ship a native launcher that configures the bundled GTK and
GStreamer runtime for its child process. Load Fira Sans privately through
Pango so testing needs no system font installation. Keep the archive as a
temporary CI artifact and test it on a separate Windows runner without the
build environment before sharing it.

## Versioned desktop releases

A version tag matching Cargo.toml builds the Linux AppImage and lightweight
tar.gz and runs CI including the Windows portable archive test. Publish all
three packages together with SHA-256 checksums. AppImage uses a private
Fontconfig configuration to include the same verified Fira Sans files as
Windows. The lightweight Linux archive uses system fonts.

## Close guards and media export

Ask before closing the window with unsaved edits or an active export.
A save requested on exit closes only after a successful write with no newer
edits. Panel close and Escape also guard a running export. On Windows, release
the player before replacing the current clip and reopen it on failure.
Publish the canonical saved path to the library without a directory rescan.

For multi-range joins use a fixed frame rate only when available. Keep unknown
VFR durations unset and account for long frames intersecting multiple spans.
Round cumulative audio samples while preserving genuine timing discontinuities.

## EXIF and packaging safeguards

Account for discarded TIFF directories, JPEG previews and strip ranges during
overlap checks. Bound recursive directory parsing, support UTF-8 and IFD
entries, and warn about retained JPEG comments or trailing content.
Pin workflow actions and verify both Linux deployment tools before execution.
Quote the executable path in desktop entries and omit synthetic test sources
from the portable Windows runtime.

## Editor memory and decoding

Start the viewer worker on demand and deliver results through a GTK task
woken by the worker. Opening the editor discards speculative previews, shares
an immutable, full-resolution raster when available, or requests the native
image on the same worker. Navigation invalidates outstanding requests. Keep
SVG preview scaling independent of the editor.

Bound inserted pixels held exclusively by undo and redo to 128 MiB. Count
shared surfaces once and discard contiguous runs of distant steps to keep
operation indices and the saved revision valid. During Blur and Pixelate
drags, cache up to 32 MiB of filtered tile pixels with a two-cell border.
Commit strokes from the unchanged source to avoid sampling earlier tiles.

## Pixel conversion performance experiments

Use the same conversion code in the application and standalone benchmark.
Record a portable pilot before comparing portable, AVX2, portable PGO and
AVX2 PGO on the same runner per OS. Train profiles separately on 1279×719
and 4096×3072 buffers with a different seed. Measure 1920×1080 and 6000×4000
in four balanced rounds, each with one warmup and three timed calls per case.
Exclude the pilot from medians and compare output fingerprints across builds.
Portable builds may already use SIMD. Treat these results as evidence for
individual conversion paths only. A release-wide CPU requirement or PGO
profile needs separate compatibility and application-level testing.

## Runtime AVX2 for image input

Check x86-64 AVX2 availability once per conversion. Compile the same checked
loops for both targets. Retain the portable path on all other processors.
Leave PGO off. Compare portable and automatic dispatch inside one release-mode
test executable on Linux and Windows UCRT64. Check full output bytes and
dimensions for every pair. The standalone driver now measures automatic
dispatch in its baseline. Use commit e3a8b17 to reproduce the older experiment.

## Editor SIMD and output buffers

Use the existing runtime AVX2 check for row-wise Blur and packed output.
Keep the portable paths on other hosts. Preserve the two independent
rounding steps and replicated edges in Blur. Pack RGB over white and
append RGBA in blocks with exact inverse alpha. Compare every channel and
alpha combination against the original integer division. Keep the slower
2×2 Pixelate sampler in the benchmark only.

## Portable video playback and memory diagnostics

Keep automatic decoder selection. A native CachyOS H.264 trace showed
`vah264dec` and a GTK sink negotiating DMA-BUF with NV12 at 1920×1080,
60000/1001 fps. Leave the working pipeline intact. With
`MINIMAL_MEDIA_VIDEO_CAPS=1`, observe caps changes at the decoder output
and GTK input without mapping video buffers or running per-frame callbacks.
Endpoint caps alone cannot establish end-to-end zero-copy rendering.

Build the AppImage GTK sink from pinned gst-plugins-rs 0.15.4+fixup with DMA-BUF,
Wayland EGL and X11 EGL/GLX enabled. The v1.2.0 AppImage contained libavfilter
and OpenH264 but its plugin scanner failed to find them on a clean host.
Set the library search path in AppRun so the scanner and viewer both use it.

Before publishing, launch the AppImage and Windows ZIP on separate fresh
runners with a generated 90-frame H.264 MP4. Require negotiated caps, rendered
video and end of stream. Record dropped frames without treating virtual display
timings as hardware benchmarks. Windows GTK advertises GL and system memory.
Check the actual negotiated formats before attempting a D3D11 interop path.

## Playback resource measurements and Windows YUV

Measure the native viewer externally. Keep the sampler and experimental
plugins out of both portable packages. Collect GTK texture and copy diagnostics
in separate warmup runs. Report unavailable GPU counters as unknown.

Keep the stock MSYS2 GTK sink for Windows. In the 1080p60 software playback
[comparison](playback-benchmarks.md), direct I420 input reduced working set
but increased process CPU. The virtual Windows adapter exposed no D3D11 H.264
decoder. Neither the GTK sink nor glupload advertised D3D11 memory input.
Preserve automatic decoder selection and the existing Linux DMA-BUF path.

## Application icon

Use the high-contrast violet menu SVG for desktop installation, AppImage
and the README. Export the same artwork at 16, 20, 24, 32, 40, 48, 64, 96,
128 and 256 pixels as PNG entries in the Windows ICO. Link the icon resource
into the portable launcher and viewer during packaging.

## Fullscreen controls and save formats

Measure displacement from the last accepted position in window coordinates.
Keep one pending timeout and move its deadline on motion. Suspend it during
editing and while Info or Tracks is open. Restart on dismissal. Apply the
hidden cursor across both media pages because GTK can stop cursor inheritance
at an implicit pointer grab. Leave editor cursors alone.

Select RGB for writable PNM-family and XBM encoders alongside JPEG and BMP.
Preserve RGBA for unknown loaders to avoid silently losing transparency.

## Protect editing and export sessions

Validate a new library and its selection before asking to discard edits or
cancel a trim. Rejected opens keep the active session. Confirm before Reset
clears history. Keep the indexed track controls on backends that expose them.

Reserve short sibling names with owner-only permissions on Unix. Preserve
ordinary Unix mode bits on replacement, refuse symbolic link destinations,
and sync the containing directory after publication where supported. A
directory sync warning occurs after publication and must never trigger a retry.

Require a primary media sample in addition to a nonempty file. The worker
and the UI compete for a single transition to publication or cancellation
after data sync. Wait for cleanup before continuing a requested navigation.

Lossless EXIF cleanup copies the source file. For an edited canvas, including
edits already saved under another name, offer a separate PNG export after
confirmation. Write only the rendered pixels and disclose the loss of the
source color profile. Keep undo history and the saved revision unchanged.

## Video export, playback lifetime and modal operations

Use x264 quality mode at 20 with a 100,000 kbit/s VBV ceiling, or MPEG-4
constant quantizer 3 for AVI. OpenH264 and VA H.264 use an 8 Mbit/s bitrate
setting in their respective units. These codecs are lossy. File size alone
does not measure picture quality.

Link all decoded audio tracks before releasing the blocked pads. Reject
unsupported A/V streams and empty encoded branches before publication.
Disclose subtitle omission in the panel and confirm when playback exposes
subtitles or the user replaces a video. Filter each buffer by stream time,
including mixed lists and presentation timestamps with a container offset.

Use weak track controls and cancel the subtitle picker with its session.
Learn duration from playback events, including paused preroll, and stop
the trim job timer when waveform extraction and export have finished.
Guard modal operations through completion. Release the guard before handing
off to another dialog, keep cancellation quiet and log GStreamer debug
details separately from user-facing errors.

## WebP handoff and editor display cost

Keep one short-lived worker-local original when a foreground WebP had to be
downsized. Limit eligibility to 48 MiB and 1.2 seconds. Recheck the generation,
path and modification time. Expire it on the existing worker condition variable
without a polling timer. An edit requested during preview must wait for native
pixels. Keep a fit-view preview in the viewer so leaving the editor releases
the large original. A later edit can therefore require another decode.

Share an untouched editor surface until the first mutation. Read shared pixels
without requiring exclusive Cairo access. For expensive minification cache one
Good-filtered viewport of at most 12 MiB per editor, keyed by document revision,
device scale, size and transform. Keep live overlays outside this cache.
Interactive fallback filtering must not affect saved or copied pixels.

## Shell and export responsibilities

Keep action bindings, fullscreen lifecycle, edit sessions, header drawing and
navigation in separate app modules. MediaLibrary owns next-index selection
for navigation and prefetch. Audio and video share destination validation,
decoder and sink construction and guarded file publication. Keep their stream
discovery, encoder selection and sample checks specific to each pipeline.
Review formats by container, codecs, metadata and packaged runtime before
expanding the extension list. See docs/format-review.md.

## 1.4.0 stability checks

Share pad blocking, seek, progress, cleanup and terminal message handling
across trim pipelines. Filtering only for tags could discard errors or EOS.
Keep encoder choice and stream routing local. Check that closing the editor
releases the original surface, including after undo and redo.

Use a single-file desktop field code to match startup behavior. Exercise GIO
in a temporary prefix. Run codec probes against relocated package libraries
on fresh runners. Report missing optional fixtures separately from passed
checks. Keep library refresh and the extension list unchanged.

## AppImage WebP

The clean Linux runner could play H.264 but could not open a WebP image.
Bundle the GdkPixbuf WebP loader with the AppImage and require a real decode
on both portable runners. Keep the Linux tarball on system loaders.

## 1.5.0 file changes and editing

Check file metadata before reusing pixels and before committing overwrites.
This avoids hashing full images on every navigation. Metadata can miss a change,
and another writer can still race the final rename. New destinations retain
no-replace semantics. Require an explicit crop decision before save or copy.
Validate the incoming image preview before discarding an edit.

The Linux installer records per-prefix checksums. A legacy executable needs
manual verification because the short mm command may belong to another tool.

## 1.5.0 playback and exports

Inspect Ogg page headers in the export worker. Decoders may silently skip tracks,
so reject extra logical streams and chained inputs before remux, transcode or join.
Leave playback unchanged. Resolve sidecar subtitles on the GIO worker pool and
ignore stale results. Later user seeks and track choices override deferred
subtitle restoration independently. Closing trim clears the preview boundary.
Keep edited ranges in absolute time if the reported duration changes.

## 1.5.1 media safety and timing

Verify the audio format in the export worker before decoding or remuxing.
Use GStreamer typefinding on a bounded prefix after ID3v2 and keep the
physical page check for Ogg. Vorbis Fast Cut supplies the setup headers
and one overlap packet after seeking. Use nearest packet boundaries and
never switch to a lossy encoder without an explicit mode change.

Preserve the absolute trim ranges through temporary duration reductions.
Keep an empty selection until the duration recovers or the user resets.
Compare the ranges again after the file and overwrite dialogs.

Resolve destination aliases after rejecting leaf symlinks. Keep the written
image handle through publication and check the open EXIF input against the
editor version. Recheck the trash target on confirmation. Metadata and
path-based filesystem calls still have the limitations recorded in 1.5.0.
Validate side-button image opens before discarding edits. Coalesce requests
during preview validation and cancel obsolete pixel conversion.

Carry Windows recovery state through subtitle discovery and restore the
position after preroll. Keep navigation shortcuts distinct from pending seeks.
Stage installer files beside their targets and check ownership after building.
Use no-replace links for new files and roll back only our own staged inodes.
