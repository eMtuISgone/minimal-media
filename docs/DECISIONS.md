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
