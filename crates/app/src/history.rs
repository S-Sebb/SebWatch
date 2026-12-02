//! The tiles' last minute: a fixed ring of readings per tile, in memory only and never saved.
//! A pause (minimised window, failed reads) leaves a gap, never a line across it.

use std::collections::HashMap;
use std::time::Instant;

use crate::REFRESH;

/// Fixed graphed series, one per `Measure`.
pub const MEASURES: usize = 6;

/// Readings in a tile's graph: the last 60 s at one per refresh.
pub const SAMPLES: usize = 30;

/// The fixed graphed series, in `History`'s order.
#[derive(Clone, Copy)]
pub enum Measure {
    Cpu,
    Gpu,
    /// The Intel or AMD GPU (`linux/drm.rs`), beside the NVIDIA one.
    Igpu,
    /// Total disk throughput (bytes/s) fallback when per-disk counters are absent.
    Disk,
    /// System-wide network download throughput (bytes/s).
    NetDown,
    /// System-wide network upload throughput (bytes/s).
    NetUp,
}

/// Each series' readings as a share of its whole (Disk and Network in bytes/s), `None` where
/// there was none. Per-disk series live in `disks` keyed by stable disk id so multi-disk tiles
/// track all physical disks dynamically.
pub struct History {
    rings: [[Option<f32>; SAMPLES]; MEASURES],
    disks: HashMap<String, [Option<f32>; SAMPLES]>,
    /// The slot of the newest reading.
    newest: usize,
    last: Option<Instant>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            rings: [[None; SAMPLES]; MEASURES],
            disks: HashMap::new(),
            newest: 0,
            last: None,
        }
    }
}

impl History {
    /// Adds a reading taken at `at`, after one gap per refresh missed since the last. A reading
    /// less than half a refresh after the last (an app expanded) replaces it.
    pub fn push(
        &mut self,
        at: Instant,
        readings: [Option<f32>; MEASURES],
        disk_readings: &[(&str, f32)],
    ) {
        let steps = match self.last {
            Some(last) => {
                let elapsed = at.saturating_duration_since(last).as_secs_f32();
                (elapsed / REFRESH.as_secs_f32()).round() as usize
            }
            None => 1,
        };
        for _ in 1..steps.min(SAMPLES + 1) {
            self.advance([None; MEASURES], &[]);
        }
        if steps == 0 {
            self.set(readings, disk_readings);
        } else {
            self.advance(readings, disk_readings);
            self.last = Some(at);
        }
        // Drop rings for disks that vanished more than a minute ago.
        self.disks
            .retain(|_, ring| ring.iter().any(Option::is_some));
    }

    fn advance(&mut self, readings: [Option<f32>; MEASURES], disk_readings: &[(&str, f32)]) {
        self.newest = (self.newest + 1) % SAMPLES;
        self.set(readings, disk_readings);
    }

    fn set(&mut self, readings: [Option<f32>; MEASURES], disk_readings: &[(&str, f32)]) {
        for (ring, reading) in self.rings.iter_mut().zip(readings) {
            ring[self.newest] = reading;
        }
        for ring in self.disks.values_mut() {
            ring[self.newest] = None;
        }
        for &(id, value) in disk_readings {
            let ring = self.disks.entry(id.to_string()).or_insert([None; SAMPLES]);
            ring[self.newest] = Some(value);
        }
    }

    /// The series' readings, oldest first.
    pub fn readings(&self, measure: Measure) -> impl Iterator<Item = Option<f32>> + '_ {
        let ring = &self.rings[measure as usize];
        (1..=SAMPLES).map(move |i| ring[(self.newest + i) % SAMPLES])
    }

    /// One physical disk's readings over the last minute, oldest first.
    pub fn disk_readings(&self, id: &str) -> impl Iterator<Item = Option<f32>> + '_ {
        let ring = self.disks.get(id);
        let newest = self.newest;
        (1..=SAMPLES).map(move |i| ring.and_then(|r| r[(newest + i) % SAMPLES]))
    }

    /// Peak bytes/s of physical disk `id` over the last minute, or `0.0` if unseen.
    pub fn disk_peak(&self, id: &str) -> f32 {
        self.disk_readings(id).flatten().fold(0.0, f32::max)
    }

    /// The series as a line and the area under it, in SVG path commands for a 290 x 100 box with
    /// the newest reading on the right edge; empty without two readings in a row. CPU and GPU as
    /// their share of the whole; Disk and Network scaled to their own peak in the minute.
    pub fn graph(&self, measure: Measure) -> (String, String) {
        let scale = match measure {
            Measure::Disk | Measure::NetDown | Measure::NetUp => auto_scale(self.readings(measure)),
            Measure::Cpu | Measure::Gpu | Measure::Igpu => 1.0,
        };
        render_series(self.readings(measure), scale)
    }

    /// Network download (filled area + line) and upload (second line) sharing one auto-scaled Y
    /// peak over the last minute.
    pub fn graph_network(&self) -> (String, String, String) {
        let peak = self
            .readings(Measure::NetDown)
            .chain(self.readings(Measure::NetUp))
            .flatten()
            .fold(0.0, f32::max);
        let scale = if peak > 0.0 { 0.9 / peak } else { 0.0 };
        let (line1, area1) = render_series(self.readings(Measure::NetDown), scale);
        let (line2, _) = render_series(self.readings(Measure::NetUp), scale);
        (line1, area1, line2)
    }

    /// Single physical disk auto-scaled to its own 60 s peak.
    pub fn graph_disk(&self, id: &str) -> (String, String) {
        let scale = auto_scale(self.disk_readings(id));
        render_series(self.disk_readings(id), scale)
    }

    /// Two physical disks sharing one auto-scaled Y peak over the last minute: `a` filled, `b` as
    /// the second line.
    pub fn graph_disk_pair(&self, a: &str, b: &str) -> (String, String, String) {
        let peak = self.disk_peak(a).max(self.disk_peak(b));
        let scale = if peak > 0.0 { 0.9 / peak } else { 0.0 };
        let (line1, area1) = render_series(self.disk_readings(a), scale);
        let (line2, _) = render_series(self.disk_readings(b), scale);
        (line1, area1, line2)
    }
}

fn auto_scale(readings: impl Iterator<Item = Option<f32>>) -> f32 {
    let peak = readings.flatten().fold(0.0, f32::max);
    if peak > 0.0 { 0.9 / peak } else { 0.0 }
}

fn render_series(readings: impl Iterator<Item = Option<f32>>, scale: f32) -> (String, String) {
    let point = |i: usize, v: f32| {
        // A floor of 2 % keeps an idle line visible along the bottom.
        let y = 100.0 - (v * scale).clamp(0.02, 1.0) * 100.0;
        (i as f32 * 10.0, y)
    };
    let (mut line, mut area) = (String::new(), String::new());
    // The previous point, and whether its run is drawn: a run starts at its second point.
    let mut previous: Option<((f32, f32), bool)> = None;
    let close = |area: &mut String, previous: Option<((f32, f32), bool)>| {
        if let Some(((x, _), true)) = previous {
            area.push_str(&format!("L {x} 100 Z "));
        }
    };
    for (i, reading) in readings.enumerate() {
        let Some(v) = reading else {
            close(&mut area, previous.take());
            continue;
        };
        let (x, y) = point(i, v);
        if let Some(((x0, y0), drawn)) = previous {
            if !drawn {
                line.push_str(&format!("M {x0} {y0:.1} "));
                area.push_str(&format!("M {x0} 100 L {x0} {y0:.1} "));
            }
            line.push_str(&format!("L {x} {y:.1} "));
            area.push_str(&format!("L {x} {y:.1} "));
        }
        previous = Some(((x, y), previous.is_some()));
    }
    close(&mut area, previous);
    (line.trim_end().into(), area.trim_end().into())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn cpu(history: &History) -> Vec<Option<f32>> {
        history.readings(Measure::Cpu).collect()
    }

    #[test]
    fn keeps_the_last_minute_newest_last() {
        let start = Instant::now();
        let mut history = History::default();
        for i in 0..40 {
            history.push(
                start + REFRESH * i,
                [Some(i as f32), None, None, None, None, None],
                &[],
            );
        }
        let expected: Vec<_> = (10..40).map(|i| Some(i as f32)).collect();
        assert_eq!(cpu(&history), expected);
    }

    #[test]
    fn a_pause_leaves_a_gap_and_a_long_one_restarts() {
        let start = Instant::now();
        let mut history = History::default();
        history.push(start, [Some(1.0); MEASURES], &[]);
        history.push(start + REFRESH, [Some(2.0); MEASURES], &[]);
        // Minimised for three refreshes.
        history.push(start + REFRESH * 4, [Some(3.0); MEASURES], &[]);
        let readings = cpu(&history);
        assert_eq!(
            readings[SAMPLES - 5..],
            [Some(1.0), Some(2.0), None, None, Some(3.0)]
        );
        let (line, area) = history.graph(Measure::Cpu);
        assert_eq!(
            line.matches('M').count(),
            1,
            "no line across the gap: {line}"
        );
        assert_eq!(area.matches('Z').count(), 1);

        // Ten minutes away: only the newest reading is left, no line yet.
        history.push(start + REFRESH * 300, [Some(4.0); MEASURES], &[]);
        assert_eq!(cpu(&history).iter().flatten().count(), 1);
        assert_eq!(history.graph(Measure::Cpu), (String::new(), String::new()));
    }

    #[test]
    fn a_reading_right_after_another_replaces_it() {
        let start = Instant::now();
        let mut history = History::default();
        history.push(start, [Some(1.0); MEASURES], &[]);
        history.push(
            start + Duration::from_millis(300),
            [Some(2.0); MEASURES],
            &[],
        );
        history.push(start + REFRESH, [Some(3.0); MEASURES], &[]);
        assert_eq!(cpu(&history)[SAMPLES - 2..], [Some(2.0), Some(3.0)]);
    }

    #[test]
    fn disk_scales_to_its_peak_and_idle_stays_visible() {
        let start = Instant::now();
        let mut history = History::default();
        for (i, disk) in [0.0, 5e6, 10e6].into_iter().enumerate() {
            history.push(
                start + REFRESH * i as u32,
                [None, None, None, Some(disk), None, None],
                &[],
            );
        }
        let (line, _) = history.graph(Measure::Disk);
        assert_eq!(line, "M 270 98.0 L 280 55.0 L 290 10.0");
    }

    #[test]
    fn network_and_multi_disk_pairs_share_a_common_y_peak() {
        let start = Instant::now();
        let mut history = History::default();
        // Down peaks at 10 MB/s, Up at 5 MB/s -> Up hits 45% (y = 55.0) while Down hits 90% (y = 10.0).
        for (i, (down, up, d0, d1)) in [
            (0.0, 0.0, 0.0, 0.0),
            (10e6, 5e6, 2e6, 8e6),
            (5e6, 0.0, 4e6, 0.0),
        ]
        .into_iter()
        .enumerate()
        {
            history.push(
                start + REFRESH * i as u32,
                [None, None, None, None, Some(down), Some(up)],
                &[("nvme0n1", d0), ("nvme1n1", d1)],
            );
        }
        let (down_line, down_area, up_line) = history.graph_network();
        assert_eq!(down_line, "M 270 98.0 L 280 10.0 L 290 55.0");
        assert!(!down_area.is_empty());
        assert_eq!(up_line, "M 270 98.0 L 280 55.0 L 290 98.0");

        let (d0_line, d0_area, d1_line) = history.graph_disk_pair("nvme0n1", "nvme1n1");
        assert_eq!(d0_line, "M 270 98.0 L 280 77.5 L 290 55.0");
        assert!(!d0_area.is_empty());
        assert_eq!(d1_line, "M 270 98.0 L 280 10.0 L 290 98.0");
        assert_eq!(history.disk_peak("nvme0n1"), 4e6);
        assert_eq!(history.disk_peak("nvme1n1"), 8e6);
    }
}
