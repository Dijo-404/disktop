use crate::text::{cell_width, center};
use crate::theme::{ColorDepth, Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

pub const MIN_WIDTH: u16 = 40;
pub const MIN_HEIGHT: u16 = 10;
const ROOMY_WIDTH: u16 = 80;
const ROOMY_HEIGHT: u16 = 24;
const MAX_HINTS: usize = 6;
const GLINT: usize = 10;
const NAME: &str = "Disktop";
const NAME_GAP: usize = 4;
const TAB_GAP: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub area: Rect,
    pub index: usize,
}

pub fn hit(hits: &[Hit], column: u16, row: u16) -> Option<usize> {
    hits.iter()
        .find(|hit| hit.area.contains(Position::new(column, row)))
        .map(|hit| hit.index)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub top: Rect,
    pub rail: Rect,
    pub body: Rect,
    pub status: Rect,
    pub footer: Rect,
}

pub fn page(area: Rect) -> Option<Page> {
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        return None;
    }
    let tall = u16::from(area.height >= ROOMY_HEIGHT);
    let margin = Margin::new(if area.width >= ROOMY_WIDTH { 2 } else { 0 }, tall);
    let [top, rail, _, body, _, status, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(tall),
        Constraint::Min(0),
        Constraint::Length(tall),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area.inner(margin));
    Some(Page {
        top,
        rail,
        body,
        status,
        footer,
    })
}

pub fn too_small(buf: &mut Buffer, area: Rect, theme: Theme) {
    let times = if theme.unicode { "×" } else { "x" };
    let lines = [
        (Role::Bright, "Disktop needs at least".to_owned()),
        (
            Role::Dim,
            format!(
                "{MIN_WIDTH}{times}{MIN_HEIGHT}; this is {}{times}{}",
                area.width, area.height
            ),
        ),
        (Role::Dim, "q quits".to_owned()),
    ];
    let top = area.height.saturating_sub(lines.len() as u16) / 2;
    for ((role, text), row) in lines.into_iter().zip(area.rows().skip(usize::from(top))) {
        let text = center(&text, usize::from(area.width), theme.glyphs.ellipsis);
        theme.span(role, &text).render(row, buf);
    }
}

fn cells(area: Rect, start: usize, width: usize) -> Rect {
    let start = u16::try_from(start).unwrap_or(u16::MAX);
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    Rect::new(area.x.saturating_add(start), area.y, width, 1).intersection(area)
}

pub fn topbar(
    buf: &mut Buffer,
    area: Rect,
    tabs: &[(&str, &str)],
    active: usize,
    context: &[&str],
    theme: Theme,
) -> Vec<Hit> {
    let width = usize::from(area.width);
    let gaps = TAB_GAP * tabs.len().saturating_sub(1);
    let long = tabs.iter().map(|tab| cell_width(tab.0)).sum::<usize>() + gaps;
    let short = tabs.iter().map(|tab| cell_width(tab.1)).sum::<usize>() + gaps;
    let named = cell_width(NAME) + NAME_GAP;
    let compact = long > width;
    let shown = if compact { short } else { long };
    let mut column = if named + shown <= width { named } else { 0 };
    if column > 0 {
        theme.span(Role::Bright, NAME).render(area, buf);
    }

    let mut hits = Vec::new();
    for (index, tab) in tabs.iter().enumerate() {
        let label = if compact { tab.1 } else { tab.0 };
        let own = cell_width(label);
        let style = if index != active {
            theme.style(Role::Dim)
        } else if theme.color == ColorDepth::None {
            theme.raise(theme.style(Role::Accent))
        } else {
            theme.style(Role::Accent).add_modifier(Modifier::BOLD)
        };
        Span::styled(label, style).render(cells(area, column, own), buf);
        let from = column.saturating_sub(1);
        hits.push(Hit {
            area: cells(area, from, column + own + 1 - from),
            index,
        });
        column += own + TAB_GAP;
    }

    let room = width.saturating_sub(column);
    if let Some(text) = context.iter().find(|text| cell_width(text) <= room) {
        let own = cell_width(text);
        theme
            .span(Role::Dim, text)
            .render(cells(area, width - own, own), buf);
    }
    hits
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rail {
    Used { percent: f64, threshold: f64 },
    Moving { milliseconds: u64 },
    Unknown,
}

pub fn rail(buf: &mut Buffer, area: Rect, state: Rail, theme: Theme) {
    let width = usize::from(area.width);
    let (from, to, role) = match state {
        Rail::Used { percent, threshold } => {
            let share = percent.clamp(0.0, 100.0) / 100.0;
            let filled = (share * width as f64).round() as usize;
            let filled = if share > 0.0 { filled.max(1) } else { filled };
            (0, filled, usage_role(percent, threshold, Role::Accent))
        }
        Rail::Moving { milliseconds } => {
            let head = (milliseconds / 40) as usize % (width + GLINT);
            (head.saturating_sub(GLINT), head.min(width), Role::Dim)
        }
        Rail::Unknown => (0, 0, Role::Faint),
    };
    let faint = |cells: usize| theme.span(Role::Faint, &theme.glyphs.rail_empty.repeat(cells));
    Line::from(vec![
        faint(from),
        theme.span(role, &theme.glyphs.rail_full.repeat(to - from)),
        faint(width - to),
    ])
    .render(area, buf);
}

pub fn usage_role(percent: f64, threshold: f64, healthy: Role) -> Role {
    if percent >= 95.0 {
        Role::Danger
    } else if percent >= threshold {
        Role::Warn
    } else {
        healthy
    }
}

pub fn footer(buf: &mut Buffer, area: Rect, hints: &[(&str, &str)], theme: Theme) -> Vec<Hit> {
    let gap = if area.width < ROOMY_WIDTH - 4 { 2 } else { 4 };
    let mut hits = Vec::new();
    let mut column = 0;
    for (index, (key, label)) in hints.iter().take(MAX_HINTS).enumerate() {
        let line = Line::from(vec![
            theme.span(Role::Bright, key),
            Span::raw(if key.is_empty() { "" } else { " " }),
            theme.span(Role::Dim, label),
        ]);
        let own = line.width();
        if column + own > usize::from(area.width) {
            break;
        }
        let target = cells(area, column, own);
        line.render(target, buf);
        hits.push(Hit {
            area: target,
            index,
        });
        column += own + gap;
    }
    hits
}

pub fn notice(role: Role, text: &str, theme: Theme) -> Line<'static> {
    let mark = match role {
        Role::Ok => theme.glyphs.ok,
        Role::Warn => theme.glyphs.warn,
        Role::Danger => theme.glyphs.problem,
        _ => return Line::from(theme.span(role, text)),
    };
    Line::from(vec![
        theme.span(role, mark),
        Span::raw(" "),
        theme.span(Role::Text, text),
    ])
}

pub fn spinner(milliseconds: u64, theme: Theme) -> &'static str {
    let frames = theme.glyphs.spinner;
    frames[(milliseconds / 80) as usize % frames.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABS: [(&str, &str); 3] = [("Disks", "Dsk"), ("Explore", "Exp"), ("Developer", "Dev")];

    fn text(buf: &Buffer) -> String {
        buf.content().iter().map(|cell| cell.symbol()).collect()
    }

    fn themes() -> [Theme; 2] {
        [
            Theme::new(ColorDepth::TrueColor, true),
            Theme::new(ColorDepth::None, false),
        ]
    }

    #[test]
    fn the_page_keeps_its_margins_only_where_there_is_room() {
        assert_eq!(page(Rect::new(0, 0, 39, 24)), None);
        assert_eq!(page(Rect::new(0, 0, 40, 9)), None);
        let small = page(Rect::new(0, 0, 40, 10)).unwrap();
        assert_eq!(
            (small.body, small.footer),
            (Rect::new(0, 2, 40, 6), Rect::new(0, 9, 40, 1))
        );
        let normal = page(Rect::new(0, 0, 80, 24)).unwrap();
        assert_eq!(
            (normal.body, normal.footer),
            (Rect::new(2, 4, 76, 16), Rect::new(2, 22, 76, 1))
        );
    }

    #[test]
    fn a_usage_rail_is_proportional_and_warns_before_it_alarms() {
        for theme in themes() {
            for (percent, filled, role) in [
                (0.0, 0, Role::Accent),
                (0.1, 1, Role::Accent),
                (50.0, 10, Role::Accent),
                (90.0, 18, Role::Warn),
                (95.0, 19, Role::Danger),
                (150.0, 20, Role::Danger),
                (-5.0, 0, Role::Accent),
                (f64::NAN, 0, Role::Accent),
            ] {
                let area = Rect::new(0, 0, 20, 1);
                let mut buf = Buffer::empty(area);
                rail(
                    &mut buf,
                    area,
                    Rail::Used {
                        percent,
                        threshold: 90.0,
                    },
                    theme,
                );
                let full = text(&buf).matches(theme.glyphs.rail_full).count();
                assert_eq!(full, filled, "{percent}%");
                if filled > 0 {
                    assert_eq!(
                        Some(buf[(0, 0)].fg),
                        theme.style(role).fg.or(Some(Default::default()))
                    );
                }
            }
        }
    }

    #[test]
    fn a_moving_rail_stays_in_bounds_and_moves() {
        for theme in themes() {
            for width in [1, 5, 40] {
                let area = Rect::new(0, 0, width, 1);
                let frames: std::collections::BTreeSet<String> = (0..200)
                    .map(|step| {
                        let mut buf = Buffer::empty(area);
                        rail(
                            &mut buf,
                            area,
                            Rail::Moving {
                                milliseconds: step * 40,
                            },
                            theme,
                        );
                        text(&buf)
                    })
                    .collect();
                assert!(frames.len() > usize::from(width), "{frames:?}");
                assert!(frames.iter().all(|frame| !frame.contains(' ')));
            }
        }
    }

    #[test]
    fn tabs_lose_the_name_then_their_length_and_stay_clickable() {
        let theme = themes()[0];
        for (width, expected) in [
            (50, "Disktop    Disks  Explore  Developer  412 GiB free"),
            (37, "Disktop    Disks  Explore  Developer "),
            (30, "Disks  Explore  Developer     "),
            (13, "Dsk  Exp  Dev"),
        ] {
            let area = Rect::new(0, 0, width, 1);
            let mut buf = Buffer::empty(area);
            let context = ["root (/)  412 GiB free", "412 GiB free"];
            let hits = topbar(&mut buf, area, &TABS, 1, &context, theme);
            assert_eq!(text(&buf), expected);
            for (index, name) in ["Dsk", "Exp", "Dev"].iter().enumerate() {
                let found = expected
                    .find(name)
                    .or_else(|| expected.find(TABS[index].0))
                    .unwrap();
                assert_eq!(hit(&hits, found as u16, 0), Some(index));
            }
            assert_eq!(hit(&hits, 2, 1), None);
        }
    }

    #[test]
    fn the_current_tab_is_marked_with_and_without_colour() {
        for theme in themes() {
            let area = Rect::new(0, 0, 30, 1);
            let mut buf = Buffer::empty(area);
            topbar(&mut buf, area, &TABS, 1, &[], theme);
            let [disks, explore, developer] = [0, 7, 16].map(|column| buf[(column, 0)].style());
            assert_eq!(disks, developer);
            assert_ne!(explore, disks);
        }
    }

    #[test]
    fn the_configured_threshold_decides_the_warning() {
        assert_eq!(usage_role(52.0, 50.0, Role::Dim), Role::Warn);
        assert_eq!(usage_role(52.0, 90.0, Role::Dim), Role::Dim);
    }

    #[test]
    fn the_footer_shows_whole_hints_only_and_at_most_six() {
        let theme = themes()[0];
        let hints = [
            ("Enter", "Open"),
            ("/", "Filter"),
            ("s", "Scan"),
            ("?", "Help"),
        ];
        let area = Rect::new(0, 0, 30, 1);
        let mut buf = Buffer::empty(area);
        let hits = footer(&mut buf, area, &hints, theme);
        assert_eq!(text(&buf), "Enter Open  / Filter  s Scan  ");
        assert_eq!(
            [hit(&hits, 0, 0), hit(&hits, 11, 0), hit(&hits, 12, 0)],
            [Some(0), None, Some(1)]
        );
        let area = Rect::new(0, 0, 200, 1);
        let mut buf = Buffer::empty(area);
        assert_eq!(footer(&mut buf, area, &[("a", "b"); 9], theme).len(), 6);
    }

    #[test]
    fn a_tiny_terminal_says_what_it_needs_without_panicking() {
        for (width, height) in [(30, 5), (1, 1), (0, 0), (5, 2)] {
            let area = Rect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            too_small(&mut buf, area, themes()[0]);
            if width == 30 {
                assert!(text(&buf).contains("40×10; this is 30×5"));
            }
        }
    }

    #[test]
    fn notices_carry_a_mark_as_well_as_a_colour() {
        let theme = themes()[0];
        for (role, expected) in [
            (Role::Ok, "✓ Done"),
            (Role::Warn, "▲ Done"),
            (Role::Danger, "! Done"),
            (Role::Text, "Done"),
        ] {
            assert_eq!(notice(role, "Done", theme).to_string(), expected);
        }
        assert_ne!(spinner(0, theme), spinner(80, theme));
    }
}
