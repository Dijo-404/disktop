use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::state::Tab;
use crate::text::{line_width, pad_end};
use crate::theme::{Role, Theme};
use crate::views::Hint;
use crate::views::dialogs::DialogDrawn;
use crate::widgets::dialog::{Dialog, dialog, max_inner_width};

type Keys = &'static [(&'static str, &'static str)];

const TWO_COLUMNS: usize = 66;
const KEY: usize = 10;

const FINDINGS: Keys = &[
    ("Enter", "All about this item"),
    ("Space", "Select or unselect"),
    ("c", "Review a clean-up"),
    ("p", "What was checked"),
    ("r", "Look again"),
];

fn tab_keys(tab: Tab) -> Keys {
    match tab {
        Tab::Disks => &[
            ("Enter", "Open this disk"),
            ("S", "Choose what to scan"),
            ("r", "Read the disks again"),
        ],
        Tab::Explore => &[
            ("Enter", "Open a directory"),
            ("h", "Up one level"),
            ("/", "Filter, see below"),
            ("s", "Sort"),
            ("f", "Find files"),
            ("t", "File types"),
            ("Space", "Select or unselect"),
            ("c", "Review a clean-up"),
            ("S", "Choose what to scan"),
            ("r", "Scan this again"),
            ("A", "Include protected ones"),
        ],
        Tab::Clean | Tab::Developer | Tab::Apps => FINDINGS,
        Tab::History => &[("u", "Undo a move to Trash"), ("r", "Read it again")],
    }
}

const EVERYWHERE: Keys = &[
    ("j k", "Down and up, or arrows"),
    ("g G", "First and last"),
    ("PgUp PgDn", "One page"),
    ("1-6 Tab", "Switch page"),
    ("U", "GiB or GB"),
    ("?", "This help"),
    ("Esc", "Close, stop or go back"),
    ("q", "Quit"),
];

const FILTER: Keys = &[
    ("words", "Name contains"),
    ("ext:log", "File type"),
    (">1GiB", "Larger, < smaller"),
    ("age>30", "Unchanged for 30 days"),
    ("type:dir", "Or file, or link"),
];

const READING: Keys = &[
    ("~1.2 GiB", "An estimate"),
    ("unknown", "Not measured, not zero"),
];

fn block(title: &str, keys: Keys, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(theme.span(Role::Bright, title))];
    lines.extend(keys.iter().map(|(key, label)| {
        Line::from(vec![
            theme.span(Role::Text, &pad_end(key, KEY, theme.glyphs.ellipsis)),
            theme.span(Role::Dim, label),
        ])
    }));
    lines
}

pub fn draw(buf: &mut Buffer, area: Rect, tab: Tab, scroll: usize, theme: Theme) -> DialogDrawn {
    let width = max_inner_width(area);
    let own = block(tab.label(), tab_keys(tab), theme);
    let everywhere = block("Everywhere", EVERYWHERE, theme);
    let filter = (tab == Tab::Explore).then(|| block("Filter", FILTER, theme));
    let reading = tab.shows_findings().then(|| block("Sizes", READING, theme));
    let gap = || std::iter::once(Line::default());

    let mut lines = if width >= TWO_COLUMNS {
        let mut left = own;
        left.extend(reading.into_iter().flat_map(|block| gap().chain(block)));
        let mut right = everywhere;
        right.extend(filter.into_iter().flat_map(|block| gap().chain(block)));
        beside(left, right, width / 2)
    } else {
        let more = [Some(everywhere), filter, reading];
        own.into_iter()
            .chain(
                more.into_iter()
                    .flatten()
                    .flat_map(|block| gap().chain(block)),
            )
            .collect()
    };
    lines.push(Line::default());
    lines.push(Line::from(theme.span(
        Role::Quiet,
        "Nothing changes without a review you confirm. Trash is the default.",
    )));
    let drawn = dialog(
        buf,
        area,
        Dialog {
            title: "Help",
            lines,
            scroll,
            ..Dialog::default()
        },
        theme,
    );
    let mut hints: Vec<Hint> = vec![("Esc", "Close")];
    if drawn.max_scroll > 0 {
        hints.insert(0, (theme.glyphs.arrows, "Scroll"));
    }
    DialogDrawn {
        hints,
        max_scroll: drawn.max_scroll,
        ..DialogDrawn::default()
    }
}

fn beside(
    left: Vec<Line<'static>>,
    right: Vec<Line<'static>>,
    column: usize,
) -> Vec<Line<'static>> {
    let rows = left.len().max(right.len());
    let (mut left, mut right) = (left.into_iter(), right.into_iter());
    (0..rows)
        .map(|_| {
            let mut line = left.next().unwrap_or_default();
            let room = column.saturating_sub(line_width(&line));
            line.spans.push(Span::raw(" ".repeat(room)));
            line.spans.extend(right.next().unwrap_or_default().spans);
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TABS;
    use crate::views::fixtures::*;

    #[test]
    fn help_fits_every_terminal_on_every_page() {
        for tab in TABS {
            let mut state = with_history();
            state.tab = tab;
            state.show_help = true;
            check_everywhere(tab.label(), &state);
            let screen = shown(&state, (80, 24));
            for expected in ["Everywhere", "Quit", "Nothing changes without a review"] {
                assert!(screen.contains(expected), "{screen}");
            }
        }
    }

    #[test]
    fn help_that_does_not_fit_can_be_scrolled_to_its_end() {
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        let theme = themes()[0];
        let first = draw(&mut buf, area, Tab::Explore, 0, theme);
        assert!(first.max_scroll > 0);
        draw(&mut buf, area, Tab::Explore, first.max_scroll, theme);
        assert!(rows(&buf).join("\n").contains("default."));
    }
}
