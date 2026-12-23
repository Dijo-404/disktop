use crate::text::{cell_width, line_width, pad_end, strip_controls, truncate_start, wrap_line};
use crate::theme::{Role, Theme};
use crate::widgets::chrome::Hit;
use crate::widgets::list::{Row, list};
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Widget};

const MIN_DIALOG: usize = 58;
const MAX_DIALOG: usize = 76;
const SIDES: usize = 6;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dialog<'a> {
    pub title: &'a str,
    pub lines: Vec<Line<'a>>,
    pub pinned: Vec<Line<'a>>,
    pub scroll: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub area: Rect,
    pub scroll: usize,
    pub max_scroll: usize,
    pub hits: Vec<Hit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice<'a> {
    pub label: &'a str,
    pub note: &'a str,
}

pub fn max_inner_width(page: Rect) -> usize {
    usize::from(page.width.saturating_sub(4))
        .min(MAX_DIALOG)
        .saturating_sub(SIDES)
}

fn inner_width(page: Rect, content: usize) -> usize {
    content.max(MIN_DIALOG - SIDES).min(max_inner_width(page))
}

fn open(
    buf: &mut Buffer,
    page: Rect,
    title: &str,
    inner: usize,
    rows: usize,
    theme: Theme,
) -> (Rect, Rect) {
    let page = page.intersection(buf.area);
    let available = usize::from(page.height.saturating_sub(2));
    let padding = u16::from(rows + 2 <= available);
    let height = rows.min(available) as u16 + 2 + padding * 2;
    let width = ((inner + SIDES) as u16).min(page.width);
    let area = Rect {
        x: page.x + (page.width - width) / 2,
        y: page.y + (page.height - height.min(page.height)) / 2,
        width,
        height: height.min(page.height),
    };
    if area.x > buf.area.x {
        for y in area.top()..area.bottom() {
            let beside = &mut buf[(area.x - 1, y)];
            if beside.cell_width() > 1 {
                beside.set_symbol(" ");
            }
        }
    }
    Clear.render(area, buf);
    let title = format!(" {} ", strip_controls(title));
    Block::bordered()
        .border_set(theme.glyphs.border)
        .border_style(theme.style(Role::Dim))
        .title(Span::styled(title, theme.style(Role::Bright)))
        .render(area, buf);
    (area, area.inner(Margin::new(3, 1 + padding)))
}

fn wrapped(lines: Vec<Line<'_>>, width: usize) -> Vec<Line<'_>> {
    lines
        .into_iter()
        .flat_map(|line| wrap_line(line, width))
        .collect()
}

pub fn dialog(buf: &mut Buffer, page: Rect, dialog: Dialog<'_>, theme: Theme) -> Shown {
    let content = dialog
        .lines
        .iter()
        .chain(&dialog.pinned)
        .map(line_width)
        .max();
    let width = inner_width(page, content.unwrap_or(0));
    let lines = wrapped(dialog.lines, width);
    let mut pinned = wrapped(dialog.pinned, width);
    if !pinned.is_empty() && !lines.is_empty() {
        pinned.insert(0, Line::default());
    }
    let (area, inner) = open(
        buf,
        page,
        dialog.title,
        width,
        lines.len() + pinned.len(),
        theme,
    );
    let room = usize::from(inner.height).saturating_sub(pinned.len());
    let max_scroll = lines.len().saturating_sub(room);
    let scroll = dialog.scroll.min(max_scroll);
    let visible = lines.into_iter().skip(scroll).take(room).chain(pinned);
    for (line, row) in visible.zip(inner.rows()) {
        line.render(row, buf);
    }
    if scroll < max_scroll && area.width > 4 && area.height > 0 {
        let more = format!(" {} more below ", max_scroll - scroll);
        let edge = Rect {
            x: area.x + 2,
            y: area.bottom() - 1,
            width: area.width - 4,
            height: 1,
        };
        theme.span(Role::Bright, &more).render(edge, buf);
    }
    Shown {
        area,
        scroll,
        max_scroll,
        hits: Vec::new(),
    }
}

pub fn picker(
    buf: &mut Buffer,
    page: Rect,
    title: &str,
    choices: &[Choice<'_>],
    selected: usize,
    theme: Theme,
) -> Shown {
    let widest = |part: fn(&Choice<'_>) -> usize| choices.iter().map(part).max().unwrap_or(0);
    let labels = widest(|choice| cell_width(choice.label));
    let notes = widest(|choice| cell_width(choice.note));
    let width = inner_width(page, 2 + labels + 3 + notes);
    let (area, inner) = open(buf, page, title, width, choices.len(), theme);
    let mark = theme.glyphs.ellipsis;
    let drawn = list(
        buf,
        inner,
        choices.len(),
        Some(selected),
        0,
        theme,
        |index, _| {
            let choice = &choices[index];
            let role = if index == selected {
                Role::Bright
            } else {
                Role::Text
            };
            Row::Item(Line::from(vec![
                theme.span(role, &pad_end(choice.label, labels, mark)),
                Span::raw("   "),
                theme.span(Role::Dim, choice.note),
            ]))
        },
    );
    Shown {
        area,
        hits: drawn.hits,
        ..Shown::default()
    }
}

pub fn field(text: &str, width: usize, theme: Theme) -> Line<'static> {
    let glyphs = theme.glyphs;
    let shown = truncate_start(
        &strip_controls(text),
        width.saturating_sub(3),
        glyphs.ellipsis,
    );
    Line::from(vec![
        theme.span(Role::Accent, glyphs.pointer),
        Span::raw(" "),
        theme.span(Role::Bright, &shown),
        theme.span(Role::Accent, glyphs.cursor),
    ])
}

pub fn masked_field(count: usize, width: usize, theme: Theme) -> Line<'static> {
    field(
        &theme.glyphs.mask.repeat(count.min(width.saturating_sub(3))),
        width,
        theme,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorDepth;
    use crate::widgets::chrome::hit;
    use ratatui::style::{Color, Style};

    const PAGE: Rect = Rect::new(0, 0, 80, 22);

    fn rows(buf: &Buffer) -> Vec<String> {
        buf.content()
            .chunks(usize::from(buf.area.width))
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .filter(|row| !row.is_empty())
            .collect()
    }

    fn theme() -> Theme {
        Theme::new(ColorDepth::TrueColor, true)
    }

    #[test]
    fn the_password_popup_matches_the_design() {
        let mut buf = Buffer::empty(PAGE);
        let shown = dialog(
            &mut buf,
            PAGE,
            Dialog {
                title: "Administrator access",
                lines: vec![
                    Line::raw("Enter your password to scan every directory."),
                    Line::raw("Disktop only reads. Nothing is changed."),
                ],
                pinned: vec![masked_field(8, 52, theme())],
                scroll: 0,
            },
            theme(),
        );
        assert_eq!(
            rows(&buf),
            [
                "╭ Administrator access ──────────────────────────────────╮",
                "│                                                        │",
                "│  Enter your password to scan every directory.          │",
                "│  Disktop only reads. Nothing is changed.               │",
                "│                                                        │",
                "│  › ••••••••▏                                           │",
                "│                                                        │",
                "╰────────────────────────────────────────────────────────╯",
            ]
        );
        assert_eq!((shown.area, shown.max_scroll), (Rect::new(11, 7, 58, 8), 0));
    }

    #[test]
    fn every_line_of_a_long_dialog_is_reachable_and_the_pinned_line_stays() {
        for page in [
            Rect::new(0, 0, 40, 9),
            Rect::new(0, 0, 80, 12),
            Rect::new(0, 0, 120, 20),
        ] {
            let lines: Vec<Line> = (0..30)
                .map(|index| Line::raw(format!("warning {index:02}")))
                .collect();
            let mut seen = String::new();
            let mut scroll = 0;
            loop {
                let mut buf = Buffer::empty(page);
                let shown = dialog(
                    &mut buf,
                    page,
                    Dialog {
                        title: "Review",
                        lines: lines.clone(),
                        pinned: vec![Line::raw("Type yes")],
                        scroll,
                    },
                    theme(),
                );
                let text = rows(&buf).join("\n");
                assert!(text.contains("Type yes"), "{text}");
                assert_eq!(text.contains("more below"), scroll < shown.max_scroll);
                seen.push_str(&text);
                if scroll == shown.max_scroll {
                    break;
                }
                scroll += 1;
            }
            assert!((0..30).all(|index| seen.contains(&format!("warning {index:02}"))));
        }
    }

    #[test]
    fn a_scroll_past_the_end_comes_back_clamped() {
        let mut buf = Buffer::empty(PAGE);
        let lines = vec![Line::raw("text"); 50];
        let request = Dialog {
            title: "Finding",
            lines,
            scroll: 10_000,
            ..Dialog::default()
        };
        let shown = dialog(&mut buf, PAGE, request, theme());
        assert_eq!((shown.scroll, shown.max_scroll), (30, 30));
    }

    #[test]
    fn long_lines_wrap_and_keep_their_style() {
        let page = Rect::new(0, 0, 40, 20);
        let mut buf = Buffer::empty(page);
        let red = Style::new().fg(Color::Red);
        let line = Line::from(vec![
            Span::raw("This data is in use "),
            Span::styled("by a program that is running", red),
        ]);
        dialog(
            &mut buf,
            page,
            Dialog {
                title: "Review",
                lines: vec![line],
                ..Dialog::default()
            },
            theme(),
        );
        assert_eq!(
            rows(&buf)[2..4],
            [
                "│  This data is in use by a        │",
                "│  program that is running         │"
            ]
        );
        assert_eq!(buf[(5, 10)].fg, Color::Red);
    }

    #[test]
    fn a_wide_character_under_the_border_does_not_hide_it() {
        let mut buf = Buffer::empty(PAGE);
        for row in PAGE.rows() {
            Line::raw("日".repeat(40)).render(row, &mut buf);
        }
        let request = Dialog {
            title: "Review",
            lines: vec![Line::raw("text")],
            ..Dialog::default()
        };
        let area = dialog(&mut buf, PAGE, request, theme()).area;
        assert_eq!(buf[(area.x - 1, area.y)].symbol(), " ");
        assert_eq!(buf[(area.x, area.y)].symbol(), "╭");
    }

    #[test]
    fn a_picker_lists_choices_and_each_is_clickable() {
        let choices = [
            Choice {
                label: "Everything on this computer",
                note: "2 disks",
            },
            Choice {
                label: "Home directory",
                note: "~",
            },
        ];
        let mut buf = Buffer::empty(PAGE);
        let shown = picker(&mut buf, PAGE, "Scan", &choices, 1, theme());
        assert_eq!(
            rows(&buf)[2..4],
            [
                "│    Everything on this computer   2 disks               │",
                "│  › Home directory                ~                     │",
            ]
        );
        assert_eq!(hit(&shown.hits, 20, shown.area.y + 3), Some(1));
        assert_eq!(hit(&shown.hits, 20, shown.area.y), None);
    }

    #[test]
    fn a_field_shows_the_end_of_what_was_typed() {
        assert_eq!(field("abc", 10, theme()).to_string(), "› abc▏");
        assert_eq!(
            field("/home/example", 10, theme()).to_string(),
            "› …xample▏"
        );
        assert_eq!(field("a\u{1b}b", 10, theme()).to_string(), "› a\u{fffd}b▏");
        assert_eq!(masked_field(200, 10, theme()).to_string(), "› •••••••▏");
    }

    #[test]
    fn no_page_size_panics() {
        for width in 0..12 {
            for height in 0..8 {
                let page = Rect::new(0, 0, width, height);
                let mut buf = Buffer::empty(page);
                let request = Dialog {
                    title: "Review",
                    lines: vec![Line::raw("日本 some text"); 9],
                    pinned: vec![field("x", 5, theme())],
                    scroll: 2,
                };
                dialog(&mut buf, page, request, theme());
                picker(
                    &mut buf,
                    page,
                    "Sort",
                    &[Choice {
                        label: "Size",
                        note: "",
                    }],
                    0,
                    theme(),
                );
            }
        }
    }
}
