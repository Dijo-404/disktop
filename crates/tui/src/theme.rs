use crate::text::strip_controls;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorDepth {
    None,
    Ansi16,
    Ansi256,
    TrueColor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Bright,
    Text,
    Dim,
    Quiet,
    Faint,
    Accent,
    Warn,
    Danger,
    Ok,
}

#[derive(Debug, PartialEq)]
pub struct Glyphs {
    pub pointer: &'static str,
    pub ok: &'static str,
    pub problem: &'static str,
    pub warn: &'static str,
    pub rail_full: &'static str,
    pub rail_empty: &'static str,
    pub bar_steps: &'static [&'static str],
    pub bar_full: &'static str,
    pub bar_empty: &'static str,
    pub series: [&'static str; SERIES],
    pub spark: &'static [&'static str],
    pub spinner: &'static [&'static str],
    pub checked: &'static str,
    pub unchecked: &'static str,
    pub scroll: &'static str,
    pub mask: &'static str,
    pub cursor: &'static str,
    pub ellipsis: &'static str,
    pub crumb: &'static str,
    pub separator: &'static str,
    pub arrows: &'static str,
    pub border: border::Set<'static>,
}

static UNICODE: Glyphs = Glyphs {
    pointer: "›",
    ok: "✓",
    problem: "!",
    warn: "▲",
    rail_full: "━",
    rail_empty: "─",
    bar_steps: &["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"],
    bar_full: "█",
    bar_empty: "░",
    series: ["█", "▓", "▒", "▚", "▞", "▤"],
    spark: &["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"],
    spinner: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    checked: "■",
    unchecked: "□",
    scroll: "│",
    mask: "•",
    cursor: "▏",
    ellipsis: "…",
    crumb: " › ",
    separator: " · ",
    arrows: "↑↓",
    border: border::ROUNDED,
};

static ASCII: Glyphs = Glyphs {
    pointer: ">",
    ok: "+",
    problem: "!",
    warn: "!",
    rail_full: "=",
    rail_empty: "-",
    bar_steps: &["#"],
    bar_full: "#",
    bar_empty: ".",
    series: ["#", "=", "+", ":", "%", "o"],
    spark: &["_", ".", "-", "~", "=", "+", "*", "#"],
    spinner: &["|", "/", "-", "\\"],
    checked: "x",
    unchecked: "-",
    scroll: "|",
    mask: "*",
    cursor: "_",
    ellipsis: "~",
    crumb: " > ",
    separator: " | ",
    arrows: "Up/Down",
    border: border::Set {
        top_left: "+",
        top_right: "+",
        bottom_left: "+",
        bottom_right: "+",
        vertical_left: "|",
        vertical_right: "|",
        horizontal_top: "-",
        horizontal_bottom: "-",
    },
};

type Shade = (Color, Color, Option<Color>);

const BASE: Shade = (Color::Rgb(30, 30, 46), Color::Indexed(235), None);
const TEXT: Shade = (Color::Rgb(205, 214, 244), Color::Indexed(189), None);
const DIM: Shade = (
    Color::Rgb(166, 173, 200),
    Color::Indexed(146),
    Some(Color::Gray),
);
const QUIET: Shade = (
    Color::Rgb(147, 153, 178),
    Color::Indexed(246),
    Some(Color::Gray),
);
const FAINT: Shade = (
    Color::Rgb(69, 71, 90),
    Color::Indexed(239),
    Some(Color::DarkGray),
);
const RAISED: Shade = (Color::Rgb(49, 50, 68), Color::Indexed(237), None);
const ACCENT: Shade = (
    Color::Rgb(203, 166, 247),
    Color::Indexed(183),
    Some(Color::LightMagenta),
);
const WARN: Shade = (
    Color::Rgb(250, 179, 135),
    Color::Indexed(216),
    Some(Color::LightYellow),
);
const DANGER: Shade = (
    Color::Rgb(243, 139, 168),
    Color::Indexed(211),
    Some(Color::LightRed),
);
const OK: Shade = (
    Color::Rgb(166, 227, 161),
    Color::Indexed(151),
    Some(Color::LightGreen),
);

pub const SERIES: usize = 6;
const SERIES_SHADES: [Shade; SERIES] = [
    (
        Color::Rgb(137, 180, 250),
        Color::Indexed(111),
        Some(Color::LightBlue),
    ),
    (
        Color::Rgb(250, 179, 135),
        Color::Indexed(216),
        Some(Color::Yellow),
    ),
    (
        Color::Rgb(148, 226, 213),
        Color::Indexed(116),
        Some(Color::LightCyan),
    ),
    (
        Color::Rgb(249, 226, 175),
        Color::Indexed(223),
        Some(Color::LightYellow),
    ),
    (
        Color::Rgb(245, 194, 231),
        Color::Indexed(218),
        Some(Color::LightMagenta),
    ),
    (
        Color::Rgb(166, 227, 161),
        Color::Indexed(151),
        Some(Color::LightGreen),
    ),
];

#[derive(Clone, Debug, Default)]
pub struct TerminalEnvironment {
    pub no_color: Option<String>,
    pub term: Option<String>,
    pub colorterm: Option<String>,
    pub lang: Option<String>,
    pub lc_all: Option<String>,
    pub lc_ctype: Option<String>,
    pub disktop_ascii: Option<String>,
    pub colorfgbg: Option<String>,
}

impl TerminalEnvironment {
    pub fn from_env() -> Self {
        let read = |name| std::env::var(name).ok();
        Self {
            no_color: read("NO_COLOR"),
            term: read("TERM"),
            colorterm: read("COLORTERM"),
            lang: read("LANG"),
            lc_all: read("LC_ALL"),
            lc_ctype: read("LC_CTYPE"),
            disktop_ascii: read("DISKTOP_ASCII"),
            colorfgbg: read("COLORFGBG"),
        }
    }

    fn has_light_background(&self) -> bool {
        self.colorfgbg
            .as_deref()
            .and_then(|colors| colors.rsplit(';').next()?.parse().ok())
            .is_some_and(|background: u8| matches!(background, 7 | 9..=15))
    }

    pub fn supports_full_screen(&self) -> bool {
        !matches!(self.term.as_deref(), None | Some("" | "dumb"))
    }

    pub fn locale_is_utf8(&self) -> bool {
        [&self.lc_all, &self.lc_ctype, &self.lang]
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty())
            .is_some_and(|value| {
                let value = value.to_ascii_lowercase();
                value.contains("utf-8") || value.contains("utf8")
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub color: ColorDepth,
    pub unicode: bool,
    pub painted: bool,
    pub glyphs: &'static Glyphs,
}

impl Theme {
    pub fn new(color: ColorDepth, unicode: bool) -> Self {
        Self {
            color,
            unicode,
            painted: false,
            glyphs: if unicode { &UNICODE } else { &ASCII },
        }
    }

    pub fn select(environment: &TerminalEnvironment, is_tty: bool) -> Self {
        if !is_tty || !environment.supports_full_screen() {
            return Self::new(ColorDepth::None, false);
        }
        let set = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty());
        let term = environment
            .term
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let colorterm = environment
            .colorterm
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let color = if set(&environment.no_color) {
            ColorDepth::None
        } else if term.contains("truecolor")
            || term.contains("direct")
            || matches!(colorterm.as_str(), "truecolor" | "24bit")
        {
            ColorDepth::TrueColor
        } else if term.contains("256") {
            ColorDepth::Ansi256
        } else {
            ColorDepth::Ansi16
        };
        let ascii =
            set(&environment.disktop_ascii) && environment.disktop_ascii.as_deref() != Some("0");
        Self {
            painted: environment.has_light_background(),
            ..Self::new(
                color,
                !ascii && term != "linux" && environment.locale_is_utf8(),
            )
        }
    }

    fn shade(self, (rgb, indexed, ansi): Shade) -> Option<Color> {
        match self.color {
            ColorDepth::None => None,
            ColorDepth::Ansi16 => ansi,
            ColorDepth::Ansi256 => Some(indexed),
            ColorDepth::TrueColor => Some(rgb),
        }
    }

    pub fn style(self, role: Role) -> Style {
        let shade = match role {
            Role::Bright | Role::Text => TEXT,
            Role::Dim => DIM,
            Role::Quiet => QUIET,
            Role::Faint => FAINT,
            Role::Accent => ACCENT,
            Role::Warn => WARN,
            Role::Danger => DANGER,
            Role::Ok => OK,
        };
        let style = Style {
            fg: self.shade(shade),
            ..Style::new()
        };
        if role == Role::Bright || (role == Role::Danger && self.color == ColorDepth::None) {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }

    pub fn ground(self) -> Option<Color> {
        self.shade(BASE).filter(|_| self.painted)
    }

    pub fn receded(self) -> Style {
        let style = self.style(Role::Faint).remove_modifier(Modifier::BOLD);
        if self.color == ColorDepth::None {
            style.add_modifier(Modifier::DIM)
        } else {
            style
        }
    }

    pub fn span(self, role: Role, text: &str) -> Span<'static> {
        Span::styled(strip_controls(text), self.style(role))
    }

    pub fn raise(self, style: Style) -> Style {
        match self.shade(RAISED) {
            None => Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD),
            Some(raised) => {
                let fg = if style.fg == self.shade(QUIET) {
                    self.shade(DIM)
                } else {
                    style.fg
                };
                Style {
                    fg,
                    bg: style.bg.or(Some(raised)),
                    ..style
                }
            }
        }
    }

    pub fn track(self) -> (Style, &'static str) {
        match self.color {
            ColorDepth::TrueColor | ColorDepth::Ansi256 => (
                Style {
                    bg: self.shade(FAINT),
                    ..Style::new()
                },
                " ",
            ),
            _ => (self.style(Role::Faint), self.glyphs.bar_empty),
        }
    }

    pub fn series(self, index: usize) -> (Style, &'static str) {
        let style = Style {
            fg: self.shade(SERIES_SHADES[index % SERIES]),
            ..Style::new()
        };
        let glyph = if self.color == ColorDepth::None {
            self.glyphs.series[index % SERIES]
        } else {
            self.glyphs.bar_full
        };
        (style, glyph)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTF8: &str = "en_US.UTF-8";

    fn environment(pairs: &[(&str, &str)]) -> TerminalEnvironment {
        let read = |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        };
        TerminalEnvironment {
            no_color: read("NO_COLOR"),
            term: read("TERM"),
            colorterm: read("COLORTERM"),
            lang: read("LANG"),
            lc_all: read("LC_ALL"),
            lc_ctype: read("LC_CTYPE"),
            disktop_ascii: read("DISKTOP_ASCII"),
            colorfgbg: read("COLORFGBG"),
        }
    }

    #[test]
    fn colour_depth_follows_the_terminal_and_no_color_removes_only_colour() {
        for (pairs, color) in [
            (vec![("TERM", "xterm-256color")], ColorDepth::Ansi256),
            (
                vec![("TERM", "xterm"), ("COLORTERM", "truecolor")],
                ColorDepth::TrueColor,
            ),
            (
                vec![("TERM", "xterm-256color"), ("COLORTERM", "24bit")],
                ColorDepth::TrueColor,
            ),
            (vec![("TERM", "xterm-direct")], ColorDepth::TrueColor),
            (vec![("TERM", "xterm")], ColorDepth::Ansi16),
            (
                vec![("TERM", "xterm-256color"), ("NO_COLOR", "1")],
                ColorDepth::None,
            ),
            (
                vec![("TERM", "xterm-256color"), ("NO_COLOR", "")],
                ColorDepth::Ansi256,
            ),
            (
                vec![
                    ("TERM", "xterm"),
                    ("COLORTERM", "truecolor"),
                    ("NO_COLOR", "1"),
                ],
                ColorDepth::None,
            ),
        ] {
            let mut pairs = pairs;
            pairs.push(("LANG", UTF8));
            let theme = Theme::select(&environment(&pairs), true);
            assert_eq!((theme.color, theme.unicode), (color, true), "{pairs:?}");
        }
    }

    #[test]
    fn glyphs_follow_the_locale_the_kernel_console_and_disktop_ascii() {
        for (pairs, unicode) in [
            (vec![("TERM", "xterm"), ("LANG", "C")], false),
            (vec![("TERM", "xterm")], false),
            (
                vec![("TERM", "xterm"), ("LANG", "C"), ("LC_ALL", "C.UTF-8")],
                true,
            ),
            (vec![("TERM", "xterm"), ("LC_CTYPE", "en_GB.utf8")], true),
            (vec![("TERM", "linux"), ("LANG", UTF8)], false),
            (
                vec![("TERM", "xterm"), ("LANG", UTF8), ("DISKTOP_ASCII", "1")],
                false,
            ),
            (
                vec![("TERM", "xterm"), ("LANG", UTF8), ("DISKTOP_ASCII", "0")],
                true,
            ),
        ] {
            assert_eq!(
                Theme::select(&environment(&pairs), true).unicode,
                unicode,
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn only_a_background_known_to_be_light_is_painted_over() {
        for (colors, painted) in [
            ("0;15", true),
            ("0;default;15", true),
            ("0;7", true),
            ("15;0", false),
            ("7;8", false),
            ("15;default", false),
            ("", false),
        ] {
            let theme = |term| {
                let pairs = [("TERM", term), ("LANG", UTF8), ("COLORFGBG", colors)];
                Theme::select(&environment(&pairs), true)
            };
            assert_eq!(
                theme("xterm-direct").ground(),
                painted.then_some(Color::Rgb(30, 30, 46)),
                "{colors}"
            );
            assert_eq!(theme("xterm").ground(), None);
        }
        assert_eq!(Theme::new(ColorDepth::TrueColor, true).ground(), None);
    }

    #[test]
    fn a_dumb_or_missing_terminal_is_not_driven_full_screen() {
        for (pairs, supported) in [
            (vec![("TERM", "dumb")], false),
            (vec![("TERM", "")], false),
            (vec![], false),
            (vec![("TERM", "xterm")], true),
        ] {
            assert_eq!(environment(&pairs).supports_full_screen(), supported);
        }
        let plain = Theme::new(ColorDepth::None, false);
        assert_eq!(
            Theme::select(
                &environment(&[("TERM", "xterm-256color"), ("LANG", UTF8)]),
                false
            ),
            plain
        );
    }

    fn luminance(color: Color) -> f64 {
        let (red, green, blue) = match color {
            Color::Rgb(red, green, blue) => (red, green, blue),
            Color::Indexed(index @ 232..) => {
                let level = 8 + 10 * (index - 232);
                (level, level, level)
            }
            Color::Indexed(index) => {
                let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
                let index = index - 16;
                (level(index / 36), level(index / 6 % 6), level(index % 6))
            }
            other => panic!("{other:?} has no fixed value"),
        };
        [(red, 0.2126), (green, 0.7152), (blue, 0.0722)]
            .into_iter()
            .map(|(channel, weight)| {
                let channel = f64::from(channel) / 255.0;
                weight
                    * if channel <= 0.04045 {
                        channel / 12.92
                    } else {
                        ((channel + 0.055) / 1.055).powf(2.4)
                    }
            })
            .sum()
    }

    #[test]
    fn every_text_role_is_readable_on_the_base_and_on_a_selected_row() {
        for depth in [ColorDepth::TrueColor, ColorDepth::Ansi256] {
            let theme = Theme::new(depth, true);
            for role in [
                Role::Bright,
                Role::Text,
                Role::Dim,
                Role::Quiet,
                Role::Accent,
                Role::Warn,
                Role::Danger,
                Role::Ok,
            ] {
                let plain = theme.style(role);
                let raised = theme.raise(plain);
                for (style, ground) in [
                    (plain, theme.shade(BASE).unwrap()),
                    (raised, raised.bg.unwrap()),
                ] {
                    let ratio = (luminance(style.fg.unwrap()) + 0.05) / (luminance(ground) + 0.05);
                    assert!(
                        ratio >= 4.5,
                        "{role:?} {depth:?} is {ratio:.2}:1 on {ground:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn no_color_keeps_emphasis_and_selection_without_any_colour() {
        let theme = Theme::new(ColorDepth::None, true);
        for role in [Role::Bright, Role::Quiet, Role::Accent, Role::Danger] {
            for style in [theme.style(role), theme.raise(theme.style(role))] {
                assert_eq!((style.fg, style.bg), (None, None));
            }
        }
        assert!(
            theme
                .style(Role::Bright)
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            theme
                .raise(Style::new())
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        for theme in [theme, Theme::new(ColorDepth::None, false)] {
            let glyphs: std::collections::BTreeSet<_> =
                (0..SERIES).map(|index| theme.series(index).1).collect();
            assert_eq!(glyphs.len(), SERIES);
        }
    }

    #[test]
    fn a_span_never_carries_a_control_character() {
        let theme = Theme::new(ColorDepth::None, true);
        assert_eq!(theme.span(Role::Text, "a\u{1b}[2J").content, "a\u{fffd}[2J");
    }
}
