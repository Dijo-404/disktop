pub mod bars;
pub mod chrome;
pub mod dialog;
pub mod list;

#[cfg(test)]
mod tests {
    use super::bars::{share_percent, type_bar, usage_bar};
    use super::chrome::{Rail, footer, notice, page, rail, topbar};
    use super::dialog::{Choice, picker};
    use super::list::{Row, list, panes};
    use crate::text::spread;
    use crate::theme::{ColorDepth, Role, Theme};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;
    use ratatui::text::Line;
    use ratatui::widgets::{Paragraph, Widget};

    const TABS: [(&str, &str); 6] = [
        ("Disks", "Disks"),
        ("Explore", "Expl"),
        ("Clean", "Clean"),
        ("Developer", "Dev"),
        ("Apps", "Apps"),
        ("History", "Hist"),
    ];
    const FILES: [(&str, u64); 5] = [
        ("node_modules/", 700),
        ("日本語の写真/", 200),
        ("emoji-🎉.iso", 60),
        ("notes.txt", 39),
        ("empty/", 1),
    ];

    fn draw(width: u16, height: u16, theme: Theme, dialog: bool) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let page = page(frame.area()).unwrap();
                let buf = frame.buffer_mut();
                topbar(
                    buf,
                    page.top,
                    &TABS,
                    1,
                    &["root (/)  412 GiB free", "412 GiB free"],
                    theme,
                );
                rail(
                    buf,
                    page.rail,
                    Rail::Used {
                        percent: 60.0,
                        threshold: 90.0,
                    },
                    theme,
                );
                let panes = panes(page.body);
                list(
                    buf,
                    panes.list,
                    FILES.len(),
                    Some(1),
                    0,
                    theme,
                    |index, width| {
                        let (name, size) = FILES[index];
                        let mut right = vec![theme.span(Role::Quiet, &format!("{size} MiB  "))];
                        right.extend(usage_bar(share_percent(size, 1000), 8, Role::Dim, theme));
                        Row::Item(spread(
                            vec![theme.span(Role::Text, name)],
                            right,
                            width,
                            theme.glyphs.ellipsis,
                        ))
                    },
                );
                if let Some(detail) = panes.detail {
                    let types = [(".js".to_owned(), 600), (".ts".to_owned(), 300)];
                    let (bar, mut legend) =
                        type_bar(&types, 1000, usize::from(detail.width), 1, theme);
                    Paragraph::new(vec![
                        Line::from(theme.span(Role::Bright, "node_modules/")),
                        bar,
                        legend.remove(0),
                    ])
                    .render(detail, buf);
                }
                notice(Role::Ok, "Scan finished.", theme).render(page.status, buf);
                let hints = [
                    ("Enter", "Open"),
                    ("/", "Filter"),
                    ("s", "Scan"),
                    ("Space", "Select"),
                    ("?", "Help"),
                ];
                footer(buf, page.footer, &hints, theme);
                if dialog {
                    let choices = [
                        Choice {
                            label: "Size",
                            note: "largest first",
                        },
                        Choice {
                            label: "Name",
                            note: "",
                        },
                    ];
                    picker(buf, page.body, "Sort", &choices, 0, theme);
                }
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        buf.content()
            .chunks(usize::from(buf.area.width))
            .map(|row| {
                let mut skip = 0;
                let mut text = String::new();
                for cell in row {
                    if skip == 0 {
                        text.push_str(cell.symbol());
                        skip = crate::text::cell_width(cell.symbol()).max(1);
                    }
                    skip -= 1;
                }
                text.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn the_smallest_screen_in_ascii() {
        let screen = rows(&draw(40, 10, Theme::new(ColorDepth::None, false), false));
        assert_eq!(screen, SMALL, "\n{}", screen.join("\n"));
    }

    #[test]
    fn a_normal_screen() {
        let screen = rows(&draw(80, 24, Theme::new(ColorDepth::None, true), false));
        assert_eq!(screen, NORMAL, "\n{}", screen.join("\n"));
    }

    #[test]
    fn a_wide_screen_with_a_picker() {
        let screen = rows(&draw(
            120,
            36,
            Theme::new(ColorDepth::TrueColor, true),
            true,
        ));
        assert_eq!(screen, WIDE, "\n{}", screen.join("\n"));
    }

    #[test]
    fn every_size_and_theme_holds_its_promises() {
        for (width, height) in [(40, 10), (80, 24), (120, 36)] {
            for (color, unicode) in [
                (ColorDepth::TrueColor, true),
                (ColorDepth::Ansi256, true),
                (ColorDepth::Ansi16, true),
                (ColorDepth::None, true),
                (ColorDepth::None, false),
            ] {
                for dialog in [false, true] {
                    let buf = draw(width, height, Theme::new(color, unicode), dialog);
                    for cell in buf.content() {
                        if color == ColorDepth::None {
                            assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
                        }
                        let from_disk = "日本語の写真🎉".contains(cell.symbol());
                        assert!(
                            unicode || from_disk || cell.symbol().is_ascii(),
                            "{:?}",
                            cell.symbol()
                        );
                    }
                    let accents = buf
                        .content()
                        .iter()
                        .filter(|cell| cell.fg == Color::Rgb(203, 166, 247));
                    assert_eq!(accents.count() > 0, color == ColorDepth::TrueColor);
                }
            }
        }
    }

    const SMALL: [&str; 10] = [
        "Disks  Expl  Clean  Dev  Apps  Hist",
        "========================----------------",
        "  node_modules/        700 MiB  ######..",
        "> 日本語の写真/        200 MiB  ##......",
        "  emoji-🎉.iso          60 MiB  ........",
        "  notes.txt             39 MiB  ........",
        "  empty/                 1 MiB  ........",
        "",
        "+ Scan finished.",
        "Enter Open  / Filter  s Scan",
    ];
    const NORMAL: [&str; 24] = [
        "",
        "  Disktop    Disks  Explore  Clean  Developer  Apps  History      412 GiB free",
        "  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━──────────────────────────────",
        "",
        "    node_modules/                                            700 MiB  █████▋░░",
        "  › 日本語の写真/                                            200 MiB  █▋░░░░░░",
        "    emoji-🎉.iso                                              60 MiB  ▌░░░░░░░",
        "    notes.txt                                                 39 MiB  ▎░░░░░░░",
        "    empty/                                                     1 MiB  ░░░░░░░░",
        "",
        "",
        "",
        "",
        "",
        "",
        "  node_modules/",
        "  █████████████████████████████████████████████▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓░░░░░░░░",
        "  █ .js 60%  ▓ .ts 30%",
        "",
        "",
        "",
        "  ✓ Scan finished.",
        "  Enter Open    / Filter    s Scan    Space Select    ? Help",
        "",
    ];
    const WIDE: [&str; 36] = [
        "",
        "  Disktop    Disks  Explore  Clean  Developer  Apps  History                                    root (/)  412 GiB free",
        "  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────────",
        "",
        "    node_modules/                                       700 MiB  █████▋     node_modules/",
        "  › 日本語の写真/                                       200 MiB  █▋         ██████████████████████████████████████",
        "    emoji-🎉.iso                                         60 MiB  ▌          █ .js 60%  █ .ts 30%",
        "    notes.txt                                            39 MiB  ▎",
        "    empty/                                                1 MiB",
        "",
        "",
        "",
        "",
        "",
        "",
        "                               ╭ Sort ──────────────────────────────────────────────────╮",
        "                               │                                                        │",
        "                               │  › Size   largest first                                │",
        "                               │    Name                                                │",
        "                               │                                                        │",
        "                               ╰────────────────────────────────────────────────────────╯",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "  ✓ Scan finished.",
        "  Enter Open    / Filter    s Scan    Space Select    ? Help",
        "",
    ];
}
