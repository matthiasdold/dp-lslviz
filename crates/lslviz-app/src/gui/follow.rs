//! Smooth scrolling: where the right edge of the time axis is, frame by
//! frame, while live.
//!
//! The obvious choice, "the newest sample", moves in jumps: data arrives in
//! chunks (10 ms from a well-behaved source, ≈ 100 ms blocks from some
//! amplifiers), and frames come every 16.7 ms. So the view would stand
//! still for a few frames and then jump: jitter on the x axis.
//!
//! Instead the edge moves at a steady **speed** (data seconds per wall
//! second, 1 when live, 2 for a file played at 2×) and is pulled gently
//! towards the newest data: a small tracking loop (a "PLL"), like
//! `end += speed * dt; speed += k * error` in Python. It averages the
//! arrival steps over ≈ a second, so traces scroll evenly. The edge
//! may run a few tens of ms ahead of the data: that strip is drawn empty
//! and fills as data arrives.
//!
//! - Data far ahead (> 1 s: a stream started ahead, a faster playback
//!   speed) or far behind while still flowing (a source restarted with an
//!   earlier clock): the edge jumps to it.
//! - No new data for 0.5 s (a paused playback, a lost stream): the edge
//!   keeps moving at its speed, so a gap appears (B6).

/// Smoothing time of the loop, in seconds.
const TAU: f64 = 1.0;
/// Errors larger than this are followed at once instead of smoothed.
const SNAP_S: f64 = 1.0;
/// No new data for this long: the data has stalled.
const STALL_S: f64 = 0.5;
const MAX_SPEED: f64 = 32.0;

/// The live view's right edge. See the module documentation.
#[derive(Clone, Debug)]
pub struct Follow {
    /// The edge, on this machine's clock (as data times are).
    end: Option<f64>,
    speed: f64,
    /// Wall time of the last update.
    wall: Option<f64>,
    /// The newest data time seen, and the wall time it last changed.
    newest: Option<f64>,
    data_wall: f64,
    /// The speed when data last arrived: kept while the data stalls.
    flow_speed: f64,
}

impl Default for Follow {
    fn default() -> Self {
        Follow {
            end: None,
            speed: 1.0,
            wall: None,
            newest: None,
            data_wall: 0.0,
            flow_speed: 1.0,
        }
    }
}

impl Follow {
    /// The edge for this frame. `wall`: seconds on a steady clock (any
    /// origin); `newest`: the newest data time of any stream.
    pub fn update(&mut self, wall: f64, newest: Option<f64>) -> Option<f64> {
        let Some(n) = newest else {
            return self.end; // no data yet
        };
        if self.newest != Some(n) {
            self.newest = Some(n);
            self.data_wall = wall;
            self.flow_speed = self.speed;
        }
        let (Some(end), Some(w0)) = (self.end, self.wall) else {
            self.end = Some(n);
            self.wall = Some(wall);
            return self.end;
        };
        self.wall = Some(wall);
        let dt = (wall - w0).max(0.0);
        let predicted = end + self.speed * dt;
        let error = n - predicted;
        let stalled = wall - self.data_wall > STALL_S;
        let next = if error > SNAP_S || (error < -SNAP_S && !stalled) {
            self.speed = 1.0;
            n
        } else if stalled {
            // While waiting for data the loop slowed down; coast at the
            // speed data was flowing with instead.
            self.speed = self.flow_speed;
            end + self.speed * dt
        } else {
            // A critically damped second-order loop: the position takes
            // 2·k of the error, the speed k / TAU of it (k = dt / TAU).
            let k = (dt / TAU).min(0.5);
            self.speed = (self.speed + error * k / TAU).clamp(0.0, MAX_SPEED);
            // Never step back by a little: that would be jitter again.
            (predicted + 2.0 * k * error).max(end)
        };
        self.end = Some(next);
        self.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1.0 / 60.0;

    /// Runs `frames` frames from wall time `t0`; `data(wall)` is the newest
    /// data time at that moment. Returns the edge per frame.
    fn run(f: &mut Follow, t0: f64, frames: usize, data: impl Fn(f64) -> f64) -> Vec<f64> {
        (0..frames)
            .map(|i| {
                let w = t0 + i as f64 * FRAME;
                f.update(w, Some(data(w))).expect("data")
            })
            .collect()
    }

    /// Data that arrives in blocks of `block` seconds, at `speed`.
    fn blocks(block: f64, speed: f64) -> impl Fn(f64) -> f64 {
        move |w: f64| 1000.0 + (w * speed / block).floor() * block
    }

    #[test]
    fn blocky_arrival_scrolls_evenly() {
        let mut f = Follow::default();
        let edges = run(&mut f, 0.0, 600, blocks(0.106, 1.0));
        // After settling, every frame moves the edge by one frame's time,
        // give or take far less than a pixel (≈ 8 ms at a 10 s window);
        // `newest` itself moves by 0 or 106 ms per frame.
        for w in edges[300..].windows(2) {
            let step = w[1] - w[0];
            assert!((step - FRAME).abs() < 0.002, "step {step}");
        }
        // And it stays near the data.
        let last = *edges.last().expect("frames");
        assert!((last - blocks(0.106, 1.0)(599.0 * FRAME)).abs() < 0.12);
    }

    #[test]
    fn follows_a_faster_playback() {
        let mut f = Follow::default();
        let edges = run(&mut f, 0.0, 900, blocks(0.01, 2.0));
        for w in edges[600..].windows(2) {
            assert!((w[1] - w[0] - 2.0 * FRAME).abs() < 0.003);
        }
    }

    #[test]
    fn keeps_scrolling_while_data_stalls_and_resumes_without_a_jump_back() {
        let mut f = Follow::default();
        let live = |w: f64| 1000.0 + w;
        let edges = run(&mut f, 0.0, 120, live);
        let before = *edges.last().expect("frames");
        // Paused for 3 s: the newest data stays at its last value.
        let paused = run(&mut f, 120.0 * FRAME, 180, |_| 1000.0 + 119.0 * FRAME);
        assert!(paused.windows(2).all(|w| w[1] >= w[0]), "never back");
        assert!(
            paused.last().expect("frames") - before > 2.5,
            "a gap appears"
        );
        // Resumed: stamps continue at "now", where the edge already is.
        let resumed = run(&mut f, 300.0 * FRAME, 60, live);
        assert!(resumed[0] >= *paused.last().expect("frames"));
        assert!(resumed.windows(2).all(|w| w[1] - w[0] < 2.0 * FRAME));
    }

    #[test]
    fn real_jumps_are_followed_at_once() {
        let mut f = Follow::default();
        run(&mut f, 0.0, 60, |w| 1000.0 + w);
        // A source restarted with a clock 100 s earlier, data flowing.
        let e = f.update(1.0 + FRAME, Some(900.0)).expect("data");
        assert_eq!(e, 900.0);
        // Data 5 s ahead.
        let e = f.update(1.0 + 2.0 * FRAME, Some(905.0)).expect("data");
        assert_eq!(e, 905.0);
    }
}
