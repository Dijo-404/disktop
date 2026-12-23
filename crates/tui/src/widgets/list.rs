use crate::text::clip_line;
use crate::theme::{Role, Theme};
use crate::widgets::chrome::Hit;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Widget;

const GUTTER: u16 = 2;
const WIDE_BODY: u16 = 106;
const TALL_BODY: u16 = 16;
const MAX_DETAIL: u16 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panes {
    pub list: Rect,
    pub detail: Option<Rect>,
}

pub fn panes(body: Rect) -> Panes {
    if body.width >= WIDE_BODY {
        let width = body.width * 62 / 100;
        let detail = Rect {
            x: body.x + width + 3,
            width: body.width - width - 3,
            ..body
        };
        return Panes {
            list: Rect { width, ..body },
            detail: Some(detail),
        };
    }
    if body.height >= TALL_BODY {
        let height = (body.height / 3).min(MAX_DETAIL);
        let detail = Rect {
            y: body.bottom() - height,
            height,
            ..body
        };
        return Panes {
            list: Rect {
                height: body.height - height - 1,
                ..body
            },
            detail: Some(detail),
        };
    }
    Panes {
        list: body,
        detail: None,
    }
}

impl Panes {
    pub fn give_spare_rows_to_detail(&mut self, listed: usize) {
        if let Some(detail) = self.detail.as_mut().filter(|detail| detail.y > self.list.y) {
            let used = u16::try_from(listed).unwrap_or(u16::MAX);
            let spare = self.list.height.saturating_sub(used);
            self.list.height -= spare;
            detail.y -= spare;
            detail.height += spare;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row<'a> {
    Item(Line<'a>),
    Heading(Line<'a>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drawn {
    pub offset: usize,
    pub hits: Vec<Hit>,
}

pub fn window(len: usize, height: usize, selected: Option<usize>, offset: usize) -> usize {
    let offset = offset.min(len.saturating_sub(height));
    match selected {
        Some(selected) if selected < offset => selected,
        Some(selected) if height > 0 && selected >= offset + height => selected + 1 - height,
        _ => offset,
    }
}

pub fn list<'a>(
    buf: &mut Buffer,
    area: Rect,
    len: usize,
    selected: Option<usize>,
    offset: usize,
    theme: Theme,
    mut row: impl FnMut(usize, usize) -> Row<'a>,
) -> Drawn {
    let height = usize::from(area.height);
    let overflows = len > height;
    let outer = area.width.saturating_sub(if overflows { 2 } else { 0 });
    let width = usize::from(outer.saturating_sub(GUTTER));
    let mut offset = window(len, height, selected, offset);
    if height > 1
        && offset > 0
        && selected == Some(offset)
        && matches!(row(offset - 1, width), Row::Heading(_))
    {
        offset -= 1;
    }

    let mut hits = Vec::new();
    for (target, index) in area.rows().zip(offset..len) {
        let target = Rect {
            width: outer,
            ..target
        };
        let content = target.intersection(Rect {
            x: target.x + GUTTER,
            ..target
        });
        match row(index, width) {
            Row::Heading(line) => {
                clip_line(line, width, theme.glyphs.ellipsis).render(content, buf)
            }
            Row::Item(line) => {
                clip_line(line, width, theme.glyphs.ellipsis).render(content, buf);
                if selected == Some(index) {
                    theme
                        .span(Role::Bright, theme.glyphs.pointer)
                        .render(target, buf);
                    for position in target.positions() {
                        let cell = &mut buf[position];
                        let raised = theme.raise(cell_style(cell));
                        cell.fg = raised.fg.unwrap_or_default();
                        cell.bg = raised.bg.unwrap_or_default();
                        cell.modifier |= raised.add_modifier;
                    }
                }
                hits.push(Hit {
                    area: target,
                    index,
                });
            }
        }
    }

    if overflows && height > 0 && area.width > GUTTER {
        let thumb = (height * height / len).max(1);
        let start = offset * (height - thumb) / (len - height);
        for target in area.rows().skip(start).take(thumb) {
            let edge = Rect {
                x: target.right() - 1,
                width: 1,
                ..target
            };
            theme
                .span(Role::Quiet, theme.glyphs.scroll)
                .render(edge, buf);
        }
    }
    Drawn { offset, hits }
}

fn cell_style(cell: &ratatui::buffer::Cell) -> ratatui::style::Style {
    use ratatui::style::{Color, Style};
    let set = |color| (color != Color::Reset).then_some(color);
    Style {
        fg: set(cell.fg),
        bg: set(cell.bg),
        ..Style::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorDepth;
    use crate::widgets::chrome::hit;
    use ratatui::style::{Color, Modifier};

    fn rows(buf: &Buffer) -> Vec<String> {
        buf.content()
            .chunks(usize::from(buf.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn grouped(index: usize, _: usize) -> Row<'static> {
        if index.is_multiple_of(5) {
            Row::Heading(Line::raw(format!("Group {}", index / 5)))
        } else {
            Row::Item(Line::raw(format!("item {index}")))
        }
    }

    #[test]
    fn the_window_always_holds_the_selection() {
        for (len, height, selected, offset, expected) in [
            (3, 5, Some(2), 9, 0),
            (100, 10, Some(0), 40, 0),
            (100, 10, Some(45), 40, 40),
            (100, 10, Some(50), 40, 41),
            (100, 10, Some(99), 0, 90),
            (100, 10, None, 95, 90),
            (0, 10, None, 3, 0),
            (5, 0, Some(3), 0, 0),
        ] {
            assert_eq!(window(len, height, selected, offset), expected);
        }
    }

    #[test]
    fn a_heading_shows_above_its_first_item_and_is_not_clickable() {
        let theme = Theme::new(ColorDepth::TrueColor, true);
        let area = Rect::new(0, 0, 14, 4);
        let mut buf = Buffer::empty(area);
        let drawn = list(&mut buf, area, 20, Some(6), 9, theme, grouped);
        assert_eq!(drawn.offset, 5);
        assert_eq!(
            rows(&buf),
            [
                "  Group 1    │",
                "› item 6      ",
                "  item 7      ",
                "  item 8      "
            ]
        );
        assert_eq!(
            (hit(&drawn.hits, 3, 0), hit(&drawn.hits, 3, 2)),
            (None, Some(7))
        );
        assert_eq!(buf[(5, 1)].bg, Color::Rgb(49, 50, 68));
        assert_eq!(buf[(5, 2)].bg, Color::Reset);
    }

    #[test]
    fn selection_shows_without_colour_and_rows_are_cut_with_a_mark() {
        let theme = Theme::new(ColorDepth::None, false);
        let area = Rect::new(0, 0, 10, 2);
        let mut buf = Buffer::empty(area);
        list(&mut buf, area, 2, Some(1), 0, theme, |_, width| {
            assert_eq!(width, 8);
            Row::Item(Line::raw("node_modules"))
        });
        assert_eq!(rows(&buf), ["  node_mo~", "> node_mo~"]);
        assert!(buf[(9, 1)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(9, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn no_size_panics() {
        let theme = Theme::new(ColorDepth::TrueColor, true);
        for width in 0..6 {
            for height in 0..4 {
                let area = Rect::new(0, 0, width, height);
                let mut buf = Buffer::empty(area);
                list(&mut buf, area, 20, Some(6), 3, theme, grouped);
            }
        }
    }

    #[test]
    fn the_detail_goes_beside_then_below_then_away() {
        let wide = panes(Rect::new(2, 4, 116, 28));
        assert_eq!((wide.list.width, wide.detail.unwrap().x), (71, 76));
        assert_eq!(wide.detail.unwrap().right(), 118);
        let normal = panes(Rect::new(2, 4, 76, 16));
        assert_eq!(
            (normal.list.height, normal.detail.unwrap()),
            (10, Rect::new(2, 15, 76, 5))
        );
        assert_eq!(panes(Rect::new(0, 2, 40, 6)).detail, None);
    }
}
