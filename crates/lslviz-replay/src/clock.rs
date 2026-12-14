//! The playback clock: file position ↔ wall clock ↔ republished timestamps.
//!
//! - The **position** is seconds from the start of the file. While playing
//!   it advances with the wall clock times the speed.
//! - The **wall clock** is liblsl's `local_clock()`; the player passes
//!   "now" in, so this module stays pure and testable.
//! - **Republished timestamps** advance with the *file*:
//!   `out = out_base + (position − pos_base)`. A recording's spacing, gaps
//!   and jitter are kept, also at other speeds (the viewer's windows are
//!   in samples of the nominal rate, so file-paced stamps keep times and
//!   samples consistent). On play and seek the base is set to "now", but
//!   never before a stamp already handed out: stamps never step back, so
//!   receivers' time maps stay monotonic after a seek back or a loop.

/// See the module documentation. All times in seconds.
#[derive(Clone, Debug)]
pub struct PlayClock {
    speed: f64,
    running: bool,
    /// Position at `wall_anchor`.
    pos_anchor: f64,
    wall_anchor: f64,
    /// Stamps: `out = out_base + (pos − pos_base)`.
    out_base: f64,
    pos_base: f64,
    /// Latest stamp handed out.
    last_out: f64,
}

impl Default for PlayClock {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayClock {
    /// Stopped at position 0, speed 1.
    pub fn new() -> PlayClock {
        PlayClock {
            speed: 1.0,
            running: false,
            pos_anchor: 0.0,
            wall_anchor: 0.0,
            out_base: 0.0,
            pos_base: 0.0,
            last_out: f64::NEG_INFINITY,
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// The position at wall time `now`.
    pub fn position(&self, now: f64) -> f64 {
        if self.running {
            self.pos_anchor + self.speed * (now - self.wall_anchor)
        } else {
            self.pos_anchor
        }
    }

    /// Starts (or resumes) at the current position.
    pub fn play(&mut self, now: f64) {
        if self.running {
            return;
        }
        self.wall_anchor = now;
        self.rebase(now);
        self.running = true;
    }

    /// Stops the position where it is.
    pub fn pause(&mut self, now: f64) {
        self.pos_anchor = self.position(now);
        self.running = false;
    }

    /// Jumps to `pos` (keeps playing if it was).
    pub fn seek(&mut self, pos: f64, now: f64) {
        self.pos_anchor = pos;
        self.wall_anchor = now;
        self.rebase(now);
    }

    /// Changes the speed without moving the position.
    pub fn set_speed(&mut self, speed: f64, now: f64) {
        self.pos_anchor = self.position(now);
        self.wall_anchor = now;
        self.speed = speed;
    }

    /// The republished timestamp of the sample at position `pos`.
    pub fn stamp(&mut self, pos: f64) -> f64 {
        let t = self.out_base + (pos - self.pos_base);
        self.last_out = self.last_out.max(t);
        t
    }

    /// Stamps continue from here: now, or just after the last stamp.
    fn rebase(&mut self, now: f64) {
        self.out_base = now.max(self.last_out + 1e-6);
        self.pos_base = self.pos_anchor;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_follows_the_wall_clock_times_the_speed() {
        let mut c = PlayClock::new();
        assert_eq!(c.position(100.0), 0.0);
        c.play(100.0);
        assert_eq!(c.position(101.5), 1.5);
        c.set_speed(2.0, 102.0);
        assert_eq!(c.position(103.0), 4.0);
        c.pause(103.0);
        assert_eq!(c.position(200.0), 4.0, "paused");
        c.seek(10.0, 200.0);
        assert_eq!(c.position(300.0), 10.0, "still paused after a seek");
        c.play(300.0);
        assert_eq!(c.position(300.5), 11.0);
    }

    #[test]
    fn stamps_keep_the_recording_spacing_and_never_step_back() {
        let mut c = PlayClock::new();
        c.play(1000.0);
        // At 1×: stamps run with the wall clock, spacing as recorded.
        assert_eq!(c.stamp(0.0), 1000.0);
        assert!((c.stamp(0.25) - 1000.25).abs() < 1e-12);
        // At 4×, stamps still advance with the file.
        c.set_speed(4.0, 1000.25);
        let a = c.stamp(1.0);
        assert!((a - 1001.0).abs() < 1e-12);
        // Seek back at wall time 1000.5: the base would be 1000.5, before
        // stamp 1001.0 handed out already; continues after it instead.
        c.seek(0.0, 1000.5);
        let b = c.stamp(0.0);
        assert!(b > a && b - a < 1e-5, "{b} after {a}");
        // Pause 10 s: resuming stamps at the new "now" (a gap, as a pause).
        c.pause(1001.0);
        c.play(1011.0);
        let p = c.position(1011.0);
        assert!((c.stamp(p) - 1011.0).abs() < 1e-9);
    }
}
