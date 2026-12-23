//! How long the engine itself worked. A clock on the wall also counts how busy the machine is, which
//! fails a limit on work that took a fraction of it.

use std::time::Duration;

/// The processor time of this thread since `start`.
pub struct Work(Duration);

impl Work {
    pub fn start() -> Self {
        Self(spent())
    }

    pub fn elapsed(&self) -> Duration {
        spent() - self.0
    }
}

fn spent() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` is a valid place for the one `timespec` the call writes.
    let done = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut t) };
    assert_eq!(done, 0, "no thread clock");
    Duration::new(t.tv_sec.cast_unsigned(), u32::try_from(t.tv_nsec).unwrap())
}
