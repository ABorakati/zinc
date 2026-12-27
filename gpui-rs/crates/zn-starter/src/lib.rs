//! What the tiny starter program and the app agree on: how the last window
//! looked, and where the starter puts its own window.

use std::fmt;

/// File in Zinc's settings folder that says how the last window looked.
pub const HINT_FILE: &str = "starter-window.txt";

const MIN_SIZE: [i32; 2] = [200, 150];
/// Size of a window without a usable hint, in logical pixels.
const DEFAULT_SIZE: [i32; 2] = [1320, 804];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hint {
    /// x, y, width, height of the visible window frame, in physical pixels.
    pub frame: [i32; 4],
    pub maximized: bool,
    pub dark: bool,
    /// The theme follows the system's light or dark setting.
    pub follows_system: bool,
    /// 0xRRGGBB
    pub background: u32,
    pub text: u32,
}

impl Hint {
    /// `None` if malformed, incomplete, or smaller than 200x150.
    pub fn parse(text: &str) -> Option<Self> {
        let (mut frame, mut maximized, mut dark, mut follows_system) = (None, None, None, None);
        let (mut background, mut foreground) = (None, None);
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let (name, value) = line.split_once(' ')?;
            let value = value.trim();
            match name {
                "frame" => frame = Some(parse_frame(value)?),
                "maximized" => maximized = Some(value.parse().ok()?),
                "dark" => dark = Some(value.parse().ok()?),
                "follows_system" => follows_system = Some(value.parse().ok()?),
                "background" => background = Some(parse_color(value)?),
                "text" => foreground = Some(parse_color(value)?),
                _ => return None,
            }
        }
        Some(Self {
            frame: frame?,
            maximized: maximized?,
            dark: dark?,
            follows_system: follows_system?,
            background: background?,
            text: foreground?,
        })
    }
}

impl fmt::Display for Hint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [x, y, width, height] = self.frame;
        writeln!(f, "frame {x} {y} {width} {height}")?;
        writeln!(f, "maximized {}", self.maximized)?;
        writeln!(f, "dark {}", self.dark)?;
        writeln!(f, "follows_system {}", self.follows_system)?;
        writeln!(f, "background {:06X}", self.background)?;
        writeln!(f, "text {:06X}", self.text)
    }
}

fn parse_frame(value: &str) -> Option<[i32; 4]> {
    let mut numbers = value.split_ascii_whitespace().map(str::parse::<i32>);
    let mut frame = [0; 4];
    for slot in &mut frame {
        *slot = numbers.next()?.ok()?;
    }
    let big_enough = frame[2] >= MIN_SIZE[0] && frame[3] >= MIN_SIZE[1];
    (numbers.next().is_none() && big_enough).then_some(frame)
}

fn parse_color(value: &str) -> Option<u32> {
    let six_digits = value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    six_digits.then(|| u32::from_str_radix(value, 16).ok())?
}

/// Where the starter window goes, as x, y, width, height in physical pixels.
///
/// `hint` is used when at least half of its area lies on `work_areas` (which do
/// not overlap). Otherwise the default size, centred on the `primary` work area.
pub fn place(
    hint: Option<&Hint>,
    work_areas: &[[i32; 4]],
    primary: [i32; 4],
    primary_dpi: u32,
) -> [i32; 4] {
    if let Some(hint) = hint {
        let visible: i64 = work_areas
            .iter()
            .map(|area| overlap(hint.frame, *area))
            .sum();
        if visible.saturating_mul(2) >= i64::from(hint.frame[2]) * i64::from(hint.frame[3]) {
            return hint.frame;
        }
    }
    let scaled = |logical: i32| (i64::from(logical) * i64::from(primary_dpi) / 96) as i32;
    let width = scaled(DEFAULT_SIZE[0]).min(primary[2]);
    let height = scaled(DEFAULT_SIZE[1]).min(primary[3]);
    [
        primary[0] + (primary[2] - width) / 2,
        primary[1] + (primary[3] - height) / 2,
        width,
        height,
    ]
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> i64 {
    let side = |start: usize, length: usize| {
        let from = i64::from(a[start].max(b[start]));
        let to = (i64::from(a[start]) + i64::from(a[length]))
            .min(i64::from(b[start]) + i64::from(b[length]));
        (to - from).max(0)
    };
    side(0, 2) * side(1, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HINT: Hint = Hint {
        frame: [-1900, 40, 1200, 800],
        maximized: false,
        dark: true,
        follows_system: false,
        background: 0x00_1B19,
        text: 0xA8A8A2,
    };
    const PRIMARY: [i32; 4] = [0, 0, 1920, 1040];
    const LEFT: [i32; 4] = [-1920, 0, 1920, 1040];

    #[test]
    fn hint_round_trips() {
        for hint in [
            HINT,
            Hint {
                maximized: true,
                follows_system: true,
                ..HINT
            },
        ] {
            assert_eq!(Hint::parse(&hint.to_string()), Some(hint));
        }
        let crlf = HINT.to_string().replace('\n', "\r\n");
        assert_eq!(Hint::parse(&crlf), Some(HINT));
    }

    #[test]
    fn hint_rejects_damaged_files() {
        let good = HINT.to_string();
        for (from, to) in [
            ("frame -1900 40 1200 800", "frame -1900 40 1200"),
            ("frame -1900 40 1200 800", "frame -1900 40 1200 800 1"),
            ("frame -1900 40 1200 800", "frame -1900 40 199 800"),
            ("frame -1900 40 1200 800", "frame -1900 40 1200 149"),
            ("maximized false", "maximized no"),
            ("background 001B19", "background 1B19"),
            ("background 001B19", "background +01B19"),
            ("text A8A8A2\n", ""),
            ("dark true", "dark"),
            ("dark true", "surprise true"),
        ] {
            assert!(good.contains(from));
            assert_eq!(Hint::parse(&good.replace(from, to)), None, "{to}");
        }
        assert_eq!(Hint::parse(""), None);
    }

    #[test]
    fn keeps_a_frame_that_is_on_screen() {
        assert_eq!(
            place(Some(&HINT), &[PRIMARY, LEFT], PRIMARY, 96),
            HINT.frame
        );
        // Exactly half visible, split over both monitors' edges.
        let half = Hint {
            frame: [1320, 0, 1200, 800],
            ..HINT
        };
        assert_eq!(place(Some(&half), &[PRIMARY], PRIMARY, 96), half.frame);
    }

    #[test]
    fn centres_when_the_monitor_is_gone() {
        assert_eq!(
            place(Some(&HINT), &[PRIMARY], PRIMARY, 96),
            [300, 118, 1320, 804]
        );
    }

    #[test]
    fn default_shrinks_to_a_small_screen() {
        let small = [0, 0, 1366, 728];
        assert_eq!(place(None, &[small], small, 144), small);
    }
}
