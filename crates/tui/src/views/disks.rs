use disktop_core::domain::models::{
    AlertKind, DeviceKind, Filesystem, StorageDevice, StorageVolume, VolumeState, Warning,
};
use disktop_core::domain::paths::RawPath;
use disktop_core::domain::sizes::{
    Units, format_bytes, used_percent_of_inodes, used_percent_of_space,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::{Drawn, Hint, ViewContext, empty_state, labelled, paint, plural};
use crate::state::{DiskRow, disk_rows};
use crate::text::{cell_width, group_digits, pad_end, pad_start, truncate_middle, wrap};
use crate::theme::Role;
use crate::widgets::bars::usage_bar;
use crate::widgets::chrome::{Hit, notice, usage_role};
use crate::widgets::list::{Row, list, panes};

const LABEL: usize = 11;
const FREE: usize = 10;
const TOTAL: usize = 13;
const PERCENT: usize = 4;
const MIN_BAR: usize = 8;
const MAX_BAR: usize = 32;

#[derive(Clone, Copy)]
enum Entry {
    Heading(&'static str),
    Gap,
    Disk(usize),
}

#[derive(Clone, Copy)]
struct Columns {
    name: usize,
    bar: usize,
    free: usize,
    total: usize,
}

pub fn used_percent(filesystem: &Filesystem) -> f64 {
    used_percent_of_space(
        filesystem.total_bytes,
        filesystem.free_bytes,
        filesystem.available_bytes,
    )
}

pub fn disk_name(row: DiskRow<'_>) -> String {
    match row {
        DiskRow::Filesystem(filesystem) => match filesystem.mounts.first() {
            Some(mount) if mount.bytes() == b"/" => "root (/)".into(),
            Some(mount) => mount.display(),
            None => filesystem.source.clone(),
        },
        DiskRow::Volume(volume) => volume.label.clone().unwrap_or_else(|| volume.id.clone()),
    }
}

fn row_name(row: DiskRow<'_>) -> String {
    let name = disk_name(row);
    match row {
        DiskRow::Filesystem(filesystem) if filesystem.mounts.len() > 1 => {
            format!("{name} and {} more", filesystem.mounts.len() - 1)
        }
        _ => name,
    }
}

pub fn volume_status(volume: &StorageVolume) -> &'static str {
    match volume.state {
        VolumeState::Mounted => "usage unreadable",
        VolumeState::Unmounted => "not mounted",
        VolumeState::Locked => "locked",
        VolumeState::Swap => "swap",
        VolumeState::InUse => "used by another disk",
        VolumeState::Unknown => "contents unknown",
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>) -> Drawn {
    let (state, theme) = (ctx.state, ctx.theme);
    let view = &state.disks.view;
    let rows = disk_rows(view);
    if rows.is_empty() {
        let reason = if view.capability.explanation.is_empty() {
            "Nothing is mounted that Disktop can read."
        } else {
            &view.capability.explanation
        };
        let mut lines = vec![(Role::Bright, "No disk could be read"), (Role::Dim, reason)];
        lines.extend(
            view.warnings
                .iter()
                .take(3)
                .map(|warning| (Role::Dim, warning.message.as_str())),
        );
        empty_state(buf, area, &lines, theme);
        return Drawn {
            hints: vec![("r", "Try again"), ("?", "Help"), ("q", "Quit")],
            ..Drawn::default()
        };
    }

    let mut panes = panes(area);
    let entries = entries(&rows, panes.list.height);
    panes.give_spare_rows_to_detail(entries.len());
    let width = usize::from(panes.list.width).saturating_sub(
        if entries.len() > usize::from(panes.list.height) {
            4
        } else {
            2
        },
    );
    let columns = columns(&rows, width);
    let selected = entries
        .iter()
        .position(|entry| matches!(entry, Entry::Disk(index) if *index == state.disks.selected));
    let drawn = list(
        buf,
        panes.list,
        entries.len(),
        selected,
        ctx.offset,
        theme,
        |index, _| match entries[index] {
            Entry::Heading(text) => Row::Heading(Line::from(theme.span(Role::Dim, text))),
            Entry::Gap => Row::Heading(Line::default()),
            Entry::Disk(disk) => {
                Row::Item(row_line(rows[disk], selected == Some(index), columns, ctx))
            }
        },
    );
    if let Some(detail) = panes.detail
        && let Some(row) = rows.get(state.disks.selected)
    {
        paint(buf, detail, detail_lines(*row, detail, ctx), theme);
    }

    let open: Option<Hint> = rows
        .get(state.disks.selected)
        .and_then(|row| row.mount())
        .map(|_| ("Enter", "Explore"));
    Drawn {
        hits: drawn
            .hits
            .into_iter()
            .filter_map(|hit| match entries[hit.index] {
                Entry::Disk(index) => Some(Hit { index, ..hit }),
                _ => None,
            })
            .collect(),
        offset: drawn.offset,
        rows: usize::from(panes.list.height),
        status: Some(status(&rows, ctx)),
        hints: open
            .into_iter()
            .chain([
                ("S", "Scan"),
                ("r", "Refresh"),
                ("?", "Help"),
                ("q", "Quit"),
            ])
            .collect(),
        ..Drawn::default()
    }
}

fn entries(rows: &[DiskRow<'_>], height: u16) -> Vec<Entry> {
    let mounted = rows
        .iter()
        .take_while(|row| match row {
            DiskRow::Filesystem(_) => true,
            DiskRow::Volume(volume) => volume.state == VolumeState::Mounted,
        })
        .count();
    let disks = |range: std::ops::Range<usize>| range.map(Entry::Disk);
    if height < 8 {
        return disks(0..rows.len()).collect();
    }
    let mut entries = Vec::new();
    if mounted > 0 {
        entries.push(Entry::Heading("Mounted"));
        entries.extend(disks(0..mounted));
    }
    if mounted < rows.len() {
        if mounted > 0 {
            entries.push(Entry::Gap);
        }
        entries.push(Entry::Heading("Not mounted"));
        entries.extend(disks(mounted..rows.len()));
    }
    entries
}

fn columns(rows: &[DiskRow<'_>], width: usize) -> Columns {
    let free = if width >= 50 { FREE + 5 } else { FREE };
    let total = if width >= 62 { TOTAL + 2 } else { 0 };
    let room = width.saturating_sub(PERCENT + 2 + free + total);
    let least = if width >= 46 { MIN_BAR + 2 } else { 0 };
    let longest = rows
        .iter()
        .map(|row| cell_width(&row_name(*row)))
        .max()
        .unwrap_or(0);
    let name = longest.min(room.saturating_sub(least + 2));
    let bar = if least == 0 {
        0
    } else {
        room.saturating_sub(name + 4).min(MAX_BAR)
    };
    Columns {
        name,
        bar,
        free,
        total,
    }
}

fn of_total(bytes: u64, columns: Columns, ctx: &ViewContext<'_>) -> Span<'static> {
    if columns.total == 0 {
        return Span::raw("");
    }
    let text = format!("of {}", format_bytes(bytes, ctx.state.units));
    ctx.theme.span(
        Role::Quiet,
        &pad_start(&text, columns.total, ctx.theme.glyphs.ellipsis),
    )
}

fn row_line(
    row: DiskRow<'_>,
    selected: bool,
    columns: Columns,
    ctx: &ViewContext<'_>,
) -> Line<'static> {
    let theme = ctx.theme;
    let mark = theme.glyphs.ellipsis;
    let name = truncate_middle(&row_name(row), columns.name, mark);
    let role = match row {
        _ if selected => Role::Bright,
        DiskRow::Filesystem(_) => Role::Text,
        DiskRow::Volume(_) => Role::Dim,
    };
    let mut spans = vec![
        theme.span(role, &pad_end(&name, columns.name, mark)),
        Span::raw("  "),
    ];
    match row {
        DiskRow::Filesystem(filesystem) => {
            let percent = used_percent(filesystem);
            if columns.bar > 0 {
                spans.extend(usage_bar(
                    percent,
                    columns.bar,
                    usage_role(percent, ctx.threshold, Role::Dim),
                    theme,
                ));
                spans.push(Span::raw("  "));
            }
            let free = format_bytes(filesystem.available_bytes, ctx.state.units);
            let free = if columns.free > FREE {
                format!("{free} free")
            } else {
                free
            };
            spans.extend([
                theme.span(
                    usage_role(percent, ctx.threshold, Role::Text),
                    &format!("{percent:>3}%"),
                ),
                Span::raw("  "),
                theme.span(Role::Text, &pad_start(&free, columns.free, mark)),
                of_total(filesystem.total_bytes, columns, ctx),
            ]);
        }
        DiskRow::Volume(volume) => {
            let gap = if columns.bar > 0 { columns.bar + 2 } else { 0 };
            let room = gap + PERCENT + 2 + columns.free;
            let role = if volume.state == VolumeState::Locked {
                Role::Warn
            } else {
                Role::Quiet
            };
            spans.push(theme.span(role, &pad_end(volume_status(volume), room, mark)));
            if columns.total > 0 {
                let size = format_bytes(volume.size_bytes, ctx.state.units);
                spans.push(theme.span(Role::Quiet, &pad_start(&size, columns.total, mark)));
            }
        }
    }
    Line::from(spans)
}

fn detail_lines(row: DiskRow<'_>, area: Rect, ctx: &ViewContext<'_>) -> Vec<Line<'static>> {
    let theme = ctx.theme;
    let width = usize::from(area.width);
    let mut lines = vec![Line::from(theme.span(
        Role::Bright,
        &truncate_middle(&disk_name(row), width, theme.glyphs.ellipsis),
    ))];
    let (sentences, fields) = match row {
        DiskRow::Filesystem(filesystem) => filesystem_detail(filesystem, ctx),
        DiskRow::Volume(volume) => volume_detail(volume, ctx),
    };
    for (role, text) in sentences {
        lines.extend(
            wrap(&text, width)
                .iter()
                .map(|piece| Line::from(theme.span(role, piece))),
        );
    }
    if area.height >= 8 {
        lines.push(Line::default());
    }
    for (label, text) in fields {
        lines.extend(labelled(label, Role::Text, &text, LABEL, width, theme));
    }
    lines
}

type Detail = (Vec<(Role, String)>, Vec<(&'static str, String)>);

fn filesystem_detail(filesystem: &Filesystem, ctx: &ViewContext<'_>) -> Detail {
    let units = ctx.state.units;
    let view = &ctx.state.disks.view;
    let size = |bytes: u64| format_bytes(bytes, units);
    let used = filesystem.total_bytes.saturating_sub(filesystem.free_bytes);
    let reserved = filesystem
        .free_bytes
        .saturating_sub(filesystem.available_bytes);
    let mut sentences = vec![(
        Role::Dim,
        format!(
            "{} used, {} free, {} in total.",
            size(used),
            size(filesystem.available_bytes),
            size(filesystem.total_bytes)
        ),
    )];
    let percent = used_percent(filesystem);
    sentences.extend(
        view.alerts
            .iter()
            .filter(|alert| alert.filesystem_id == filesystem.id)
            .map(|alert| {
                (
                    usage_role(percent, ctx.threshold, Role::Warn),
                    alert.message.clone(),
                )
            }),
    );

    let device = view.devices.iter().find(|device| {
        filesystem
            .device_id
            .as_ref()
            .is_some_and(|id| *id == device.id || *id == device.name)
    });
    let mut fields = vec![(
        "Device",
        device.map_or_else(
            || filesystem.source.clone(),
            |device| format!("{}, {}", filesystem.source, device_text(device, units)),
        ),
    )];
    if filesystem.mounts.len() > 1 {
        let others: Vec<String> = filesystem.mounts[1..]
            .iter()
            .map(|mount| mount.display())
            .collect();
        fields.push(("Also at", others.join(", ")));
    }
    let mut kind = vec![filesystem.r#type.clone()];
    kind.extend(filesystem.removable.then(|| "removable".into()));
    kind.extend(filesystem.network.then(|| "network".into()));
    kind.extend((filesystem.read_only == Some(true)).then(|| "read-only".into()));
    fields.push(("Type", kind.join(", ")));
    if reserved > 0 {
        fields.push((
            "Reserved",
            format!("{} kept back for the system", size(reserved)),
        ));
    }
    fields.push((
        "Inodes",
        match (filesystem.total_inodes, filesystem.free_inodes) {
            (Some(total), Some(free)) if total > 0 => format!(
                "{}% of {} used",
                used_percent_of_inodes(total, free),
                group_digits(total)
            ),
            _ => "not reported by this filesystem".into(),
        },
    ));
    (sentences, fields)
}

fn device_text(device: &StorageDevice, units: Units) -> String {
    let kind = match device.kind {
        DeviceKind::Ssd => Some("SSD"),
        DeviceKind::Hdd => Some("HDD"),
        DeviceKind::Unknown => None,
    };
    let name = device.model.as_deref().unwrap_or(&device.name).trim();
    let size = format_bytes(device.size_bytes, units);
    std::iter::once(name)
        .chain(kind)
        .chain(device.transport.as_deref())
        .chain([size.as_str()])
        .collect::<Vec<_>>()
        .join(", ")
}

fn volume_detail(volume: &StorageVolume, ctx: &ViewContext<'_>) -> Detail {
    let (description, next) = match volume.state {
        VolumeState::Locked => (
            "Encrypted and locked: its contents and usage are unknown.",
            "Unlock and mount it in your file manager, then press r.",
        ),
        VolumeState::Unmounted => (
            "Not mounted: how full it is is unknown.",
            "Mount it in your file manager, then press r to measure it.",
        ),
        VolumeState::Mounted => (
            "Mounted, but its capacity could not be read.",
            "Check mount permissions and device availability, then press r.",
        ),
        VolumeState::Swap => (
            "Swap storage: this is used for virtual memory, not files.",
            "Disktop lists it for inventory and never offers to clean it.",
        ),
        VolumeState::InUse => (
            "Another disk is built on this one, with encryption, RAID or LVM.",
            "That disk is listed on its own. Do not format this one.",
        ),
        VolumeState::Unknown => (
            "No readable filesystem signature: its contents are unknown.",
            "Inspect it with your system's disk utility; do not assume it is empty.",
        ),
    };
    let units = ctx.state.units;
    let kind = match volume.filesystem_type.as_deref() {
        Some("crypto_LUKS") => "LUKS",
        Some(kind) => kind,
        None if volume.r#type == "part" => "partition",
        None => &volume.r#type,
    };
    let device = ctx
        .state
        .disks
        .view
        .devices
        .iter()
        .find(|device| device.id == volume.device_id);
    let mut fields = vec![
        (
            "Device",
            device.map_or_else(
                || volume.device_path.clone(),
                |device| format!("{}, {}", volume.device_path, device_text(device, units)),
            ),
        ),
        ("Type", kind.to_owned()),
        ("Size", format_bytes(volume.size_bytes, units)),
    ];
    if !volume.mounts.is_empty() {
        let mounts: Vec<String> = volume.mounts.iter().map(|mount| mount.display()).collect();
        fields.push(("Mounted at", mounts.join(", ")));
    }
    (
        vec![(Role::Dim, description.into()), (Role::Dim, next.into())],
        fields,
    )
}

fn status(rows: &[DiskRow<'_>], ctx: &ViewContext<'_>) -> Line<'static> {
    let view = &ctx.state.disks.view;
    if let Some(alert) = view.alerts.first() {
        let low = view.filesystems.iter().find(|filesystem| {
            alert.kind == AlertKind::LowSpace && filesystem.id == alert.filesystem_id
        });
        let mut text = low.map_or_else(
            || alert.message.clone(),
            |filesystem| {
                format!(
                    "{} is {}% full, {} free.",
                    truncate_middle(
                        &disk_name(DiskRow::Filesystem(filesystem)),
                        36,
                        ctx.theme.glyphs.ellipsis
                    ),
                    alert.used_percent,
                    format_bytes(filesystem.available_bytes, ctx.state.units)
                )
            },
        );
        if view.alerts.len() > 1 {
            text.push_str(&format!(
                " {} in total.",
                plural(view.alerts.len() as u64, "warning", "warnings")
            ));
        }
        if !view.complete {
            text.push_str(" Some disks could not be read.");
        }
        return notice(Role::Warn, &text, ctx.theme);
    }
    let healthy = format!("Every disk is below {}% full.", ctx.threshold);
    if !view.complete {
        let only_mounts = view
            .warnings
            .iter()
            .all(|warning| warning.code == "statfs-unreadable");
        let named = |warning: &Warning| warning.path.as_ref().map(RawPath::display);
        return match view.warnings.as_slice() {
            [] => notice(Role::Warn, "Some disks could not be read.", ctx.theme),
            warnings if only_mounts => {
                let left_out = match (warnings, named(&warnings[0])) {
                    ([_], Some(path)) => path,
                    _ => plural(warnings.len() as u64, "mount", "mounts"),
                };
                let text = format!("{healthy} {left_out} could not be read.");
                notice(Role::Dim, &text, ctx.theme)
            }
            [warning] => notice(Role::Warn, &warning.message, ctx.theme),
            [warning, rest @ ..] => notice(
                Role::Warn,
                &format!("{} ({} more)", warning.message, rest.len()),
                ctx.theme,
            ),
        };
    }
    let unmounted = rows
        .iter()
        .filter(|row| {
            matches!(row, DiskRow::Volume(volume)
                if matches!(volume.state, VolumeState::Unmounted | VolumeState::Locked))
        })
        .count();
    let text = match unmounted {
        0 => healthy,
        count => format!("{healthy} {count} not mounted."),
    };
    notice(Role::Dim, &text, ctx.theme)
}
