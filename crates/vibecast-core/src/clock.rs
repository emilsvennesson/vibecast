/// Converts between a decoder's clock and Cast presentation seconds for one load.
#[derive(Default)]
pub(super) struct PlayerClock {
    relative: bool,
    origin: f64,
    pending: Option<f64>,
}

impl PlayerClock {
    pub fn offset(
        &mut self,
        relative: bool,
        raw: f64,
        previous: f64,
        available: Option<f64>,
        reported: Option<f64>,
    ) -> f64 {
        self.relative = relative;
        if !relative || reported.is_some() {
            self.origin = if relative {
                reported.unwrap_or_default()
            } else {
                0.0
            };
            self.pending = None;
        } else if let Some(start) = available {
            // A decoder may still be playing data from a previous playlist.
            // Without a reported origin, advance only when the clock sample
            // fits the new timeline better. Allow one outstanding refresh.
            let expected = previous - raw;
            for candidate in self.pending.into_iter().chain([start]) {
                if candidate > self.origin
                    && (candidate - expected).abs() < (self.origin - expected).abs()
                {
                    self.origin = candidate;
                }
            }
            self.pending = (start > self.origin).then_some(start);
        }
        self.origin
    }

    pub fn seek(&mut self, position: f64, start: Option<f64>) -> f64 {
        if self.relative {
            self.origin = start.unwrap_or(self.origin);
            self.pending = None;
        }
        (position - self.origin).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_can_adopt_a_playlist_after_the_next_refresh() {
        let mut clock = PlayerClock::default();
        let mut time = 10.;
        for (start, raw, expected) in [
            (8., 11., 11.),
            (8., 15., 15.),
            (8., 8., 16.),
            (8., 6., 14.),
            (16., 14., 22.),
            (24., 7., 23.),
            (24., 8., 24.),
            (24., 1., 25.),
            (24., 10., 34.),
            (32., 3., 35.),
        ] {
            time = raw + clock.offset(true, raw, time, Some(start), None);
            assert_eq!(time, expected);
        }
        assert_eq!(clock.seek(42., Some(40.)), 2.);
        assert_eq!(clock.offset(true, 2., 42., Some(40.), None), 40.);
    }

    #[test]
    fn explicit_clock_and_player_bounds_take_priority_over_continuity() {
        let mut clock = PlayerClock::default();
        assert_eq!(clock.offset(false, 2., 42., Some(40.), None), 0.);
        assert_eq!(clock.seek(42., Some(40.)), 42.);
        assert_eq!(clock.offset(true, 2., 2., Some(40.), Some(30.)), 30.);
        assert_eq!(clock.offset(true, 1., 32., Some(40.), Some(12.)), 12.);
    }
}
