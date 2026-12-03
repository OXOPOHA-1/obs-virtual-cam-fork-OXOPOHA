//! A monotonic clock that reads the same in every process: the performance counter in 100 ns units.
//!
//! Both halves use it, which lets the camera line its delivery schedule up with the moment OBS
//! publishes a frame instead of polling for one.

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, Sleep, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

/// Ticks per second of [`now`]: DirectShow's native 100 ns unit.
pub const UNITS_PER_SECOND: u64 = 10_000_000;

fn frequency() -> u64 {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut value = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut value);
        }
        value.max(1) as u64
    })
}

/// Current time in 100 ns units since an arbitrary, system-wide origin.
pub fn now() -> u64 {
    let mut counter = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut counter);
    }
    let counter = counter as u64;
    let frequency = frequency();
    // Split the multiplication so it cannot overflow after long uptimes.
    (counter / frequency) * UNITS_PER_SECOND + (counter % frequency) * UNITS_PER_SECOND / frequency
}

/// Sleeps until an absolute [`now`] deadline with sub-millisecond accuracy where Windows allows it.
pub struct Sleeper {
    timer: Option<HANDLE>,
}

// The handle is only ever used by the thread that owns the sleeper.
unsafe impl Send for Sleeper {}

impl Sleeper {
    pub fn new() -> Self {
        // High-resolution timers exist since Windows 10 1803; older systems fall back to Sleep.
        let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok() };
        Sleeper { timer }
    }

    /// Returns immediately if the deadline has already passed.
    pub fn sleep_until(&self, deadline: u64) {
        let current = now();
        if deadline <= current {
            return;
        }
        let remaining = deadline - current;
        unsafe {
            if let Some(timer) = self.timer {
                // A negative due time is relative, in the same 100 ns units we already have.
                let due = -(remaining as i64);
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    WaitForSingleObject(timer, u32::MAX);
                    return;
                }
            }
            Sleep(remaining.div_ceil(10_000) as u32);
        }
    }
}

impl Default for Sleeper {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            unsafe {
                let _ = CloseHandle(timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_advances_and_sleep_is_accurate() {
        let sleeper = Sleeper::new();
        let start = now();
        sleeper.sleep_until(start + 200_000); // 20 ms
        let elapsed = now() - start;
        assert!(elapsed >= 200_000, "woke early: {elapsed}");
        assert!(elapsed < 3_000_000, "woke far too late: {elapsed}"); // generous: shared CI machines stall
    }
}
