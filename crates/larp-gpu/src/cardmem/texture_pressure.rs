//! Adjusts the range of streamed texture detail under sustained local-memory pressure.

use super::{Figures, figures};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::time::{Duration, Instant};

const SAMPLE: Duration = Duration::from_millis(250);
const ENTER_MODERATE: Duration = Duration::from_millis(750);
const ENTER_SEVERE: Duration = Duration::from_millis(500);
const RECOVER: Duration = Duration::from_secs(3);
const MAX_SAMPLE_GAP: Duration = Duration::from_secs(1);
const SEVERE_HEADROOM: u64 = 288 << 20;
const SEVERE_RECOVERY_HEADROOM: u64 = 480 << 20;
const MODERATE_HEADROOM: u64 = 512 << 20;
const FULL_RECOVERY_HEADROOM: u64 = 736 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum Level {
    #[default]
    Full = 1,
    Moderate = 2,
    Severe = 4,
}

static PRESSURE: AtomicU8 = AtomicU8::new(Level::Full as u8);

#[derive(Default)]
pub(crate) struct TexturePressure {
    sampled: Option<Instant>,
    pending: Option<(Level, Instant)>,
    level: Level,
}

impl TexturePressure {
    /// Observe on world frames. Streaming jobs only read the published result.
    pub(crate) fn sample_world_frame(&mut self, now: Instant) {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        if !*ENABLED.get_or_init(|| {
            std::env::var_os("LARP_ADAPT_TEXTURE_RADIUS").is_some_and(|value| value == "1")
        }) || self
            .sampled
            .is_some_and(|at| now.duration_since(at) < SAMPLE)
        {
            return;
        }

        let memory = figures().filter(|f| f.budget != 0);
        if let Some((level, memory)) = self.observe(now, memory) {
            PRESSURE.store(level as u8, Relaxed);
            tracing::info!(
                ?level,
                used_mib = memory.used >> 20,
                target_mib = memory.target() >> 20,
                budget_mib = memory.budget >> 20,
                distance_scale = texture_distance_scale(),
                "streamed texture radius (local memory pressure)"
            );
        }
    }

    fn observe(&mut self, now: Instant, memory: Option<Figures>) -> Option<(Level, Figures)> {
        if self
            .sampled
            .replace(now)
            .is_some_and(|at| now.duration_since(at) >= MAX_SAMPLE_GAP)
        {
            self.pending = None;
        }
        let Some(memory) = memory else {
            self.pending = None;
            return None;
        };

        let (next, hold) = self.desired(memory);
        if self.level == next {
            self.pending = None;
            return None;
        }
        let since = match self.pending {
            Some((level, since)) if level == next => since,
            _ => {
                self.pending = Some((next, now));
                now
            }
        };
        if now.duration_since(since) < hold {
            return None;
        }
        self.pending = None;
        self.level = next;
        Some((next, memory))
    }

    fn desired(&self, memory: Figures) -> (Level, Duration) {
        let headroom = memory.budget.saturating_sub(memory.used);
        if headroom == 0 {
            return (Level::Severe, Duration::ZERO);
        }
        if headroom <= SEVERE_HEADROOM {
            return (Level::Severe, ENTER_SEVERE);
        }

        // The heap growth target includes a reserve for future placements.
        // Exhausting that reserve alone should not shrink visible detail.
        match self.level {
            Level::Full if headroom <= MODERATE_HEADROOM => (Level::Moderate, ENTER_MODERATE),
            Level::Severe if headroom >= SEVERE_RECOVERY_HEADROOM => (Level::Moderate, RECOVER),
            Level::Moderate if headroom >= FULL_RECOVERY_HEADROOM => {
                (Level::Full, RECOVER)
            }
            current => (current, Duration::ZERO),
        }
    }
}

/// Scale squared distance. Preserve 89% of each radius under moderate pressure.
pub fn texture_distance_scale() -> f32 {
    match PRESSURE.load(Relaxed) {
        2 => 1.25,
        4 => 4.0,
        _ => 1.0,
    }
}

/// The same hysteresis protects the idle cache when the driver runs out of room.
pub(crate) fn severe_texture_pressure() -> bool {
    PRESSURE.load(Relaxed) == Level::Severe as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(budget_mib: u64, used_mib: u64) -> Option<Figures> {
        Some(Figures {
            budget: budget_mib << 20,
            system: budget_mib << 20,
            used: used_mib << 20,
        })
    }

    fn sample(
        pressure: &mut TexturePressure,
        now: Instant,
        memory: Option<Figures>,
    ) -> Option<Level> {
        pressure.observe(now, memory).map(|(level, _)| level)
    }

    #[test]
    fn crossing_the_soft_target_in_the_recorded_session_keeps_the_wider_radius() {
        let now = Instant::now();
        let mut pressure = TexturePressure::default();
        for i in 0..3 {
            assert_eq!(
                sample(&mut pressure, now + SAMPLE * i, memory(10857, 10281)),
                None
            );
        }
        assert_eq!(
            sample(&mut pressure, now + SAMPLE * 3, memory(10857, 10281)),
            None
        );
        for i in 4..20 {
            assert_eq!(
                sample(&mut pressure, now + SAMPLE * i, memory(10962, 10313)),
                None
            );
        }
        assert_eq!(pressure.level, Level::Full);
    }

    #[test]
    fn moderate_recovers_with_the_headroom_seen_near_the_end_of_the_drive() {
        let now = Instant::now();
        let mut pressure = TexturePressure::default();
        for i in 0..=3 {
            sample(&mut pressure, now + SAMPLE * i, memory(10962, 10460));
        }
        assert_eq!(pressure.level, Level::Moderate);
        for i in 4..=16 {
            sample(&mut pressure, now + SAMPLE * i, memory(10962, 10154));
        }
        assert_eq!(pressure.level, Level::Full);
    }

    #[test]
    fn severe_pressure_debounces_then_recovers_one_band_at_a_time() {
        let now = Instant::now();
        let mut pressure = TexturePressure::default();
        for (i, expected) in [(0, None), (1, None), (2, Some(Level::Severe))] {
            assert_eq!(
                sample(&mut pressure, now + SAMPLE * i, memory(10857, 10600)),
                expected
            );
        }
        // Outside the severe entry band, but too little room to relax it.
        assert_eq!(
            sample(&mut pressure, now + SAMPLE * 3, memory(10857, 10500)),
            None
        );
        for i in 4..16 {
            assert_eq!(
                sample(&mut pressure, now + SAMPLE * i, memory(10857, 9768)),
                None
            );
        }
        assert_eq!(
            sample(&mut pressure, now + SAMPLE * 16, memory(10857, 9768)),
            Some(Level::Moderate)
        );
        for i in 17..29 {
            assert_eq!(
                sample(&mut pressure, now + SAMPLE * i, memory(10857, 9768)),
                None
            );
        }
        assert_eq!(
            sample(&mut pressure, now + SAMPLE * 29, memory(10857, 9768)),
            Some(Level::Full)
        );
    }

    #[test]
    fn no_budget_headroom_sets_severe_immediately() {
        let mut pressure = TexturePressure::default();
        assert_eq!(
            sample(&mut pressure, Instant::now(), memory(10240, 10240)),
            Some(Level::Severe)
        );
    }

    #[test]
    fn missing_samples_and_a_different_level_restart_the_hold() {
        let now = Instant::now();
        let mut pressure = TexturePressure::default();
        for (ms, figures) in [
            (0, memory(10240, 9800)),
            (250, None),
            (1000, memory(10240, 9800)),
            (1250, memory(10240, 10000)),
            (1500, memory(10240, 9800)),
            (2500, memory(10240, 9800)),
            (2750, memory(10240, 9800)),
            (3000, memory(10240, 9800)),
        ] {
            assert_eq!(
                sample(&mut pressure, now + Duration::from_millis(ms), figures),
                None
            );
        }
        assert_eq!(
            sample(
                &mut pressure,
                now + Duration::from_millis(3250),
                memory(10240, 9800)
            ),
            Some(Level::Moderate)
        );
    }
}
