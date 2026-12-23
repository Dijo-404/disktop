use crate::text::cell_width;
use crate::theme::{Role, SERIES, Theme};
use ratatui::text::{Line, Span};

pub fn usage_bar(percent: f64, width: usize, role: Role, theme: Theme) -> Vec<Span<'static>> {
    let glyphs = theme.glyphs;
    let steps = glyphs.bar_steps.len();
    let share = percent.clamp(0.0, 100.0) / 100.0;
    let parts = (share * (width * steps) as f64).round() as usize;
    let mut filled = glyphs.bar_full.repeat(parts / steps);
    if !parts.is_multiple_of(steps) {
        filled.push_str(glyphs.bar_steps[parts % steps - 1]);
    }
    let (track, empty) = theme.track();
    let mut style = theme.style(role);
    style.bg = track.bg;
    vec![
        Span::styled(filled, style),
        Span::styled(empty.repeat(width - parts.div_ceil(steps)), track),
    ]
}

pub fn share_percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    (u128::from(part) * 10_000 / u128::from(whole)) as f64 / 100.0
}

pub fn allocate_cells(values: &[u64], total: u64, width: usize) -> Vec<usize> {
    if width == 0 || total == 0 {
        return vec![0; values.len()];
    }
    let (cells_wide, whole) = (width as u128, u128::from(total));
    let scaled: Vec<u128> = values
        .iter()
        .map(|value| u128::from(*value) * cells_wide * 1000 / whole)
        .collect();
    let mut cells: Vec<usize> = scaled.iter().map(|value| (value / 1000) as usize).collect();
    let covered: u128 = values.iter().map(|value| u128::from(*value)).sum();
    let target = width.min(((covered * cells_wide * 2 + whole) / (whole * 2)) as usize);
    let mut assigned: usize = cells.iter().sum();
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by_key(|index| std::cmp::Reverse(scaled[*index] % 1000));
    for index in order {
        if assigned >= target {
            break;
        }
        if scaled[index] % 1000 >= 500 || cells[index] > 0 {
            cells[index] += 1;
            assigned += 1;
        }
    }
    cells
}

pub fn type_bar(
    entries: &[(String, u64)],
    total: u64,
    width: usize,
    legend_rows: usize,
    theme: Theme,
) -> (Line<'static>, Vec<Line<'static>>) {
    let mut shown = entries.to_vec();
    if shown.len() > SERIES {
        let rest = shown.split_off(SERIES - 1);
        let bytes = rest
            .iter()
            .fold(0, |sum: u64, entry| sum.saturating_add(entry.1));
        shown.push(("other".into(), bytes));
    }
    let values: Vec<u64> = shown.iter().map(|entry| entry.1).collect();
    let cells = allocate_cells(&values, total, width);
    let mut bar = Vec::new();
    let mut legend = vec![Line::default()];
    for (index, (label, bytes)) in shown.iter().enumerate() {
        let (style, glyph) = theme.series(index);
        bar.push(Span::styled(glyph.repeat(cells[index]), style));
        let percent = share_percent(*bytes, total);
        let share = if *bytes > 0 && percent < 1.0 {
            " <1%".to_owned()
        } else {
            format!(" {percent:.0}%")
        };
        let own = cell_width(label) + share.len() + 2;
        let fits = |line: &Line<'_>| line.width() == 0 || line.width() + 2 + own <= width;
        if !legend.last().is_some_and(fits) && legend.len() < legend_rows {
            legend.push(Line::default());
        }
        if let Some(line) = legend.last_mut().filter(|line| fits(line)) {
            line.extend([
                Span::raw(if line.width() == 0 { "" } else { "  " }),
                Span::styled(glyph, style),
                Span::raw(" "),
                theme.span(Role::Text, label),
                theme.span(Role::Dim, &share),
            ]);
        }
    }
    let (track, empty) = theme.track();
    let spare = width.saturating_sub(cells.iter().sum());
    bar.push(Span::styled(empty.repeat(spare), track));
    (Line::from(bar), legend)
}

pub fn sparkline(values: &[f64], theme: Theme) -> String {
    let levels = theme.glyphs.spark;
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    values
        .iter()
        .map(|value| {
            if high <= low {
                return levels[levels.len() / 2];
            }
            let step = (value - low) / (high - low) * (levels.len() - 1) as f64;
            levels[(step.round() as usize).min(levels.len() - 1)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::line_width;
    use crate::theme::ColorDepth;

    fn themes() -> [Theme; 4] {
        [
            Theme::new(ColorDepth::TrueColor, true),
            Theme::new(ColorDepth::Ansi16, true),
            Theme::new(ColorDepth::None, true),
            Theme::new(ColorDepth::None, false),
        ]
    }

    fn bar(percent: f64, width: usize, theme: Theme) -> String {
        Line::from(usage_bar(percent, width, Role::Dim, theme)).to_string()
    }

    #[test]
    fn a_usage_bar_is_proportional_and_exactly_as_wide_as_asked() {
        let [colour, _, unicode, ascii] = themes();
        for theme in themes() {
            for percent in [0.0, 1.0, 12.5, 50.0, 99.0, 100.0, 150.0, -5.0, f64::NAN] {
                assert_eq!(cell_width(&bar(percent, 10, theme)), 10, "{percent}%");
            }
            assert_eq!(bar(50.0, 0, theme), "");
        }
        assert_eq!(bar(50.0, 10, ascii), "#####.....");
        assert_eq!(bar(100.0, 4, ascii), "####");
        assert_eq!(bar(56.25, 2, unicode), "█▏");
        assert_eq!(bar(56.25, 4, unicode), "██▎░");
        assert_eq!(bar(56.25, 4, colour), "██▎ ");
    }

    #[test]
    fn stacked_cells_add_up_exactly_and_a_sliver_gets_none() {
        assert_eq!(allocate_cells(&[50, 30, 20], 100, 10), [5, 3, 2]);
        assert_eq!(allocate_cells(&[1, 999], 1000, 10), [0, 10]);
        assert_eq!(
            allocate_cells(&[333, 333, 334], 1000, 10)
                .iter()
                .sum::<usize>(),
            10
        );
        assert_eq!(allocate_cells(&[1, 2], 0, 10), [0, 0]);
        assert_eq!(allocate_cells(&[u64::MAX, u64::MAX], u64::MAX, 10).len(), 2);
    }

    #[test]
    fn a_type_bar_fills_its_width_and_names_what_it_can() {
        let entries: Vec<(String, u64)> = [(".rs", 700), (".js", 100), (".md", 4)]
            .map(|(name, bytes)| (name.to_owned(), bytes))
            .into();
        for theme in themes() {
            let (bar, legend) = type_bar(&entries, 1000, 40, 1, theme);
            let legend = &legend[0];
            assert_eq!(line_width(&bar), 40);
            assert!(legend.to_string().ends_with(".md <1%"), "{legend}");
            let (bar, legend) = type_bar(&entries, 1000, 12, 1, theme);
            let legend = &legend[0];
            assert_eq!(line_width(&bar), 12);
            assert!(legend.to_string().ends_with(".rs 70%"), "{legend}");
        }
        let (bar, legend) = type_bar(&entries, 1000, 10, 1, themes()[3]);
        let legend = &legend[0];
        assert_eq!(
            (bar.to_string().as_str(), legend.to_string().as_str()),
            ("#######=..", "# .rs 70%")
        );
    }

    #[test]
    fn everything_past_the_last_colour_is_one_entry_so_the_bar_is_full() {
        let entries: Vec<(String, u64)> = (0..9).map(|index| (format!(".{index}"), 100)).collect();
        for theme in themes() {
            let (bar, legend) = type_bar(&entries, 900, 90, 1, theme);
            let legend = &legend[0];
            assert!(!bar.to_string().contains([' ', '.', '░']), "{bar}");
            assert!(legend.to_string().ends_with("other 44%"), "{legend}");
            let (_, legend) = type_bar(&entries, 900, 32, 3, theme);
            let named = legend
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.content.len() > 1 && span.content.ends_with('%'))
                .count();
            assert_eq!((legend.len(), named), (2, SERIES));
        }
    }

    #[test]
    fn a_sparkline_has_one_cell_per_value_and_a_flat_series_stays_flat() {
        let theme = themes()[0];
        assert_eq!(sparkline(&[1.0, 2.0, 3.0, 4.0], theme), "▁▃▆█");
        assert_eq!(sparkline(&[5.0, 5.0, 5.0], theme), "▅▅▅");
        assert_eq!(sparkline(&[], theme), "");
        assert_eq!(share_percent(1, 3), 33.33);
        assert_eq!(share_percent(1, 0), 0.0);
    }
}
