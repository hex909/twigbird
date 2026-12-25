//! How much memory the app uses.

use std::ffi::c_void;

/// All of it in bytes, the number that Activity Monitor shows. Takes a few microseconds.
pub fn used() -> u64 {
    // SAFETY: the kernel fills in the version of the struct that is asked for. All its fields are
    // numbers, so zeros are fine when it fails.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        libc::proc_pid_rusage(
            std::process::id() as i32,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast(),
        );
        info.ri_phys_footprint
    }
}

/// Gives freed memory back to macOS. Until then it counts as ours.
pub fn tidy() {
    // SAFETY: has no conditions; null stands for all of it.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}
