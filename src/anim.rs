//! Shared animation helpers for the splash screen and the now-playing
//! display: logo art, gradient colours, equalizer bars and clocks.
//! Everything here is a pure function of elapsed time so it can be unit
//! tested without a terminal.

pub(crate) const LOGO_ART: &[&str] = &[
    "██╗░░██╗██╗██████╗░██╗",
    "██║░░██║██║██╔══██╗██║",
    "╚██╗██╔╝██║██║░░██║██║",
    "░████╔╝░██║██║░░██║██║",
    "░╚██╔╝░░██║██████╔╝██║",
    "░░╚═╝░░░╚═╝╚═════╝░╚═╝",
];

pub(crate) const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Catppuccin Mocha stops the gradient sweeps through (mauve → green).
const GRADIENT_STOPS: [(u8, u8, u8); 5] = [
    (203, 166, 247),
    (180, 190, 254),
    (137, 180, 250),
    (148, 226, 213),
    (166, 227, 161),
];

/// How long the gradient takes to cycle through every stop.
const GRADIENT_CYCLE_MS: u64 = 2400;

/// Colour at `index` along the gradient, shifted by `elapsed_ms` so the
/// whole sweep appears to travel. Wraps every [`GRADIENT_CYCLE_MS`].
pub(crate) fn gradient_color(elapsed_ms: u64, index: usize) -> (u8, u8, u8) {
    let cycle = GRADIENT_CYCLE_MS as f64;
    gradient_at(((elapsed_ms % GRADIENT_CYCLE_MS) as f64) / cycle + index as f64 * 0.08)
}

/// Colour at fractional position `pos` (wrapped to 0..1) along the gradient.
pub(crate) fn gradient_at(pos: f64) -> (u8, u8, u8) {
    let pos = pos.rem_euclid(1.0);
    let scaled = pos * (GRADIENT_STOPS.len() - 1) as f64;
    let i = (scaled.floor() as usize).min(GRADIENT_STOPS.len() - 2);
    let frac = scaled - i as f64;
    let (r0, g0, b0) = GRADIENT_STOPS[i];
    let (r1, g1, b1) = GRADIENT_STOPS[i + 1];
    let lerp = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * frac).round() as u8;
    (lerp(r0, r1), lerp(g0, g1), lerp(b0, b1))
}

/// Bar heights (1..=max_h) for an equalizer of `bars` columns at
/// `elapsed_ms`. Deterministic: the same time always yields the same bars,
/// and holding the time still (paused playback) freezes the picture.
pub(crate) fn equalizer_heights(elapsed_ms: u64, bars: usize, max_h: usize) -> Vec<usize> {
    if max_h == 0 {
        return vec![0; bars];
    }
    // Quantised to 120 ms steps and kept to gentle frequencies: at display
    // refresh rates the bars should sway, not strobe.
    let t = (elapsed_ms / 120) as f64 * 0.12;
    (0..bars)
        .map(|i| {
            let i = i as f64;
            let a = (t * 1.5 + i * 0.55).sin() * 0.5 + 0.5;
            let b = (t * 2.9 + i * 1.4).sin() * 0.5 + 0.5;
            let v = a * 0.7 + b * 0.3;
            let h = 1 + (v * max_h as f64).round() as usize;
            h.min(max_h)
        })
        .collect()
}

/// A `width`-cell progress bar; `fraction` is clamped to 0..=1.
pub(crate) fn progress_bar(fraction: f64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let frac = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = (frac * width as f64).round() as usize;
    let mut bar = String::with_capacity(width * 3);
    for _ in 0..filled.min(width) {
        bar.push('█');
    }
    for _ in filled.min(width)..width {
        bar.push('░');
    }
    bar
}

/// `m:ss`, or `h:mm:ss` past an hour. Negative/NaN input reads as `0:00`.
pub(crate) fn format_clock(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    let total = secs as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub(crate) fn spinner_frame(elapsed_ms: u64) -> &'static str {
    SPINNER_FRAMES[((elapsed_ms / 100) as usize) % SPINNER_FRAMES.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_starts_at_first_stop_and_wraps() {
        assert_eq!(gradient_color(0, 0), GRADIENT_STOPS[0]);
        assert_eq!(gradient_color(GRADIENT_CYCLE_MS, 0), GRADIENT_STOPS[0]);
        assert_eq!(gradient_color(GRADIENT_CYCLE_MS * 3, 0), GRADIENT_STOPS[0]);
    }

    #[test]
    fn gradient_moves_with_time_and_index() {
        assert_ne!(gradient_color(0, 0), gradient_color(600, 0));
        assert_ne!(gradient_color(0, 0), gradient_color(0, 5));
    }

    #[test]
    fn equalizer_heights_are_bounded_and_deterministic() {
        let a = equalizer_heights(1234, 20, 5);
        let b = equalizer_heights(1234, 20, 5);
        assert_eq!(a, b);
        assert_eq!(a.len(), 20);
        assert!(a.iter().all(|&h| (1..=5).contains(&h)));
    }

    #[test]
    fn equalizer_animates() {
        let early = equalizer_heights(0, 24, 5);
        let later = equalizer_heights(900, 24, 5);
        assert_ne!(early, later);
    }

    #[test]
    fn equalizer_zero_height_is_all_zeros() {
        assert_eq!(equalizer_heights(100, 3, 0), vec![0, 0, 0]);
        assert!(equalizer_heights(100, 0, 5).is_empty());
    }

    #[test]
    fn progress_bar_fills_and_clamps() {
        assert_eq!(progress_bar(0.0, 4), "░░░░");
        assert_eq!(progress_bar(1.0, 4), "████");
        assert_eq!(progress_bar(0.5, 4), "██░░");
        assert_eq!(progress_bar(2.0, 3), "███");
        assert_eq!(progress_bar(-1.0, 3), "░░░");
        assert_eq!(progress_bar(f64::NAN, 3), "░░░");
        assert_eq!(progress_bar(0.5, 0), "");
    }

    #[test]
    fn clock_formats_minutes_and_hours() {
        assert_eq!(format_clock(0.0), "0:00");
        assert_eq!(format_clock(9.9), "0:09");
        assert_eq!(format_clock(65.0), "1:05");
        assert_eq!(format_clock(3665.0), "1:01:05");
        assert_eq!(format_clock(-5.0), "0:00");
        assert_eq!(format_clock(f64::NAN), "0:00");
    }

    #[test]
    fn spinner_cycles() {
        assert_eq!(spinner_frame(0), SPINNER_FRAMES[0]);
        assert_eq!(spinner_frame(100), SPINNER_FRAMES[1]);
        assert_eq!(
            spinner_frame(100 * SPINNER_FRAMES.len() as u64),
            SPINNER_FRAMES[0]
        );
    }
}
