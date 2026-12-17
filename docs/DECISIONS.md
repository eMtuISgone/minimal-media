## Preview memory and directory scans

The viewer keeps at most three inactive previews with a combined pixel budget
of 32 MiB, measured using Cairo stride and height. It takes a requested preview
before caching the outgoing one to avoid evicting a cache hit. The displayed
surface and temporary decoding buffers are outside this budget. Full-resolution
raster decoding followed by bilinear scaling remains unchanged.

Directory scans filter extensions before calling Rust's portable
`DirEntry::file_type`. This lets filesystems reuse directory entry information
while preserving the rule that directory scans skip symlinks.
