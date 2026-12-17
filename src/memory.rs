//! Process-local allocator policy for large, short-lived media buffers.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn configure() {
    // Respect explicit allocator tuning, including settings that also disable
    // glibc's adaptive mmap threshold.
    if [
        "MALLOC_MMAP_THRESHOLD_",
        "MALLOC_TRIM_THRESHOLD_",
        "MALLOC_TOP_PAD_",
        "MALLOC_MMAP_MAX_",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
        || std::env::var("GLIBC_TUNABLES").is_ok_and(|s| s.contains("glibc.malloc."))
    {
        return;
    }

    // glibc <malloc.h>. Keep large frame buffers eligible for independent
    // mappings after repeated frees would otherwise raise the threshold.
    const M_MMAP_THRESHOLD: i32 = -3;
    const BUFFER_THRESHOLD: i32 = 512 * 1024;
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // SAFETY: Called once from main before GTK, GStreamer or workers start.
    // Both arguments are by-value integers, using the GNU libc ABI.
    if unsafe { mallopt(M_MMAP_THRESHOLD, BUFFER_THRESHOLD) } == 0 {
        eprintln!("Could not configure the glibc allocation threshold");
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn configure() {}
