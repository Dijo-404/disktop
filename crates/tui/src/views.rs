use disktop_core::domain::paths::{RawPath, is_within};
use disktop_core::domain::sizes::format_bytes;
use disktop_core::domain::time::Timestamp;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::state::{AppState, DiskRow, TABS, Tab, Tone};
use crate::text::{
    cell_width, clip_line, elapsed, group_digits, line_width, pad_end, spread, truncate_middle,
    wrap,
};
use crate::theme::{Role, Theme};
use crate::widgets::chrome::{self, Hit, Rail};
use crate::widgets::dialog::field;

pub mod dialogs;
pub mod disks;
pub mod explore;
pub mod findings;
#[cfg(test)]
pub(crate) mod fixtures;
pub mod help;
pub mod history;
pub mod password;

const FILTER_ROOM: usize = 16;

pub type Hint = (&'static str, &'static str);

#[derive(Clone, Copy)]
pub struct ViewContext<'a> {
    pub state: &'a AppState,
    pub theme: Theme,
    pub now: Timestamp,
    pub threshold: f64,
    pub home: &'a str,
    pub offset: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawn {
    pub hits: Vec<Hit>,
    pub keys: Vec<(Rect, &'static str)>,
    pub hints: Vec<Hint>,
    pub status: Option<Line<'static>>,
    pub status_key: Option<&'static str>,
    pub offset: usize,
    pub rows: usize,
    pub max_scroll: usize,
}

pub fn home_relative(display: &str, home: &str) -> String {
    match display.strip_prefix(home) {
        Some(rest) if home.len() > 1 && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => display.into(),
    }
}

pub fn labelled(
    label: &str,
    role: Role,
    text: &str,
    label_width: usize,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    wrap(text, width.saturating_sub(label_width).max(1))
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            let label = if index == 0 { label } else { "" };
            Line::from(vec![
                theme.span(
                    Role::Dim,
                    &pad_end(label, label_width, theme.glyphs.ellipsis),
                ),
                theme.span(role, piece),
            ])
        })
        .collect()
}

pub fn message(lines: &[(Role, &str)], width: usize, theme: Theme) -> Vec<Line<'static>> {
    let mut drawn = Vec::new();
    for (index, (role, text)) in lines.iter().enumerate() {
        if index == 1 {
            drawn.push(Line::default());
        }
        drawn.extend(
            wrap(text, width.min(72))
                .iter()
                .map(|piece| Line::from(vec![Span::raw("  "), theme.span(*role, piece)])),
        );
    }
    drawn
}

pub fn paint(buf: &mut Buffer, area: Rect, mut lines: Vec<Line<'_>>, theme: Theme) {
    let mark = theme.glyphs.ellipsis;
    let height = usize::from(area.height);
    if lines.len() > height && height > 1 {
        let last = &mut lines[height - 1];
        let room = usize::from(area.width).saturating_sub(cell_width(mark) + 1);
        *last = clip_line(std::mem::take(last), room, "");
        last.push_span(theme.span(Role::Dim, &format!(" {mark}")));
    }
    for (line, row) in lines.into_iter().zip(area.rows()) {
        clip_line(line, usize::from(row.width), mark).render(row, buf);
    }
}

pub fn waiting(theme: Theme) -> &'static str {
    if theme.unicode { "…" } else { "..." }
}

pub fn plural(count: u64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        group_digits(count),
        if count == 1 { one } else { many }
    )
}

pub fn upper_third(area: Rect, rows: usize) -> Rect {
    let rows = u16::try_from(rows).unwrap_or(u16::MAX).min(area.height);
    let top = (area.height - rows) / 3;
    Rect {
        y: area.y + top,
        height: area.height - top,
        ..area
    }
}

pub fn empty_state(buf: &mut Buffer, area: Rect, lines: &[(Role, &str)], theme: Theme) {
    let lines = message(lines, usize::from(area.width).saturating_sub(2), theme);
    paint(buf, upper_third(area, lines.len()), lines, theme);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Tab(usize),
    Row(usize),
    Key(&'static str),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub offsets: [usize; TABS.len()],
    pub help_scroll: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    pub hits: Vec<(Rect, Target)>,
    pub rows: usize,
    pub max_scroll: usize,
}

impl Screen {
    pub fn target(&self, column: u16, row: u16) -> Option<Target> {
        self.hits
            .iter()
            .find(|(area, _)| area.contains(Position::new(column, row)))
            .map(|(_, target)| *target)
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>, memory: &mut Memory) -> Screen {
    let screen = compose(buf, area, ctx, memory);
    if let Some(ground) = ctx.theme.ground() {
        for position in area.positions() {
            let cell = &mut buf[position];
            if cell.bg == Color::Reset {
                cell.bg = ground;
            }
        }
    }
    screen
}

fn compose(buf: &mut Buffer, area: Rect, ctx: &ViewContext<'_>, memory: &mut Memory) -> Screen {
    let (state, theme) = (ctx.state, ctx.theme);
    let Some(page) = chrome::page(area) else {
        chrome::too_small(buf, area, theme);
        return Screen::default();
    };
    let tabs = TABS.map(|tab| (tab.label(), short_label(tab)));
    let (context, rail) = header(ctx);
    let context: Vec<&str> = context.iter().map(String::as_str).collect();
    let tab_hits = chrome::topbar(buf, page.top, &tabs, state.tab.index(), &context, theme);
    chrome::rail(buf, page.rail, rail, theme);

    let offset = &mut memory.offsets[state.tab.index()];
    let view = ViewContext {
        offset: *offset,
        ..*ctx
    };
    let body = match state.tab {
        Tab::Disks => disks::draw(buf, page.body, &view),
        Tab::Explore => explore::draw(buf, page.body, &view),
        Tab::Clean | Tab::Developer | Tab::Apps => findings::draw(buf, page.body, &view),
        Tab::History => history::draw(buf, page.body, &view),
    };
    *offset = body.offset;

    let above = Rect {
        height: page.status.y - area.y,
        ..area
    };
    if state.show_help || state.dialog.is_some() {
        buf.set_style(above, theme.receded());
    }
    let front = if state.show_help {
        Some(help::draw(buf, above, state.tab, memory.help_scroll, theme))
    } else {
        state
            .dialog
            .as_ref()
            .map(|dialog| dialogs::draw(buf, above, dialog, ctx))
    };
    let front = front.map(|front| Drawn {
        hits: front.hits,
        hints: front.hints,
        status: front.status,
        max_scroll: front.max_scroll,
        ..Drawn::default()
    });
    let behind = front.is_some();
    let shown = match front {
        Some(front) => Drawn {
            status: front.status.or(body.status),
            ..front
        },
        None => body,
    };
    memory.help_scroll = memory
        .help_scroll
        .min(if state.show_help { shown.max_scroll } else { 0 });
    let (status, status_key) = status_line(
        ctx,
        shown.status.as_ref(),
        shown.status_key,
        page.status.width,
    );
    paint(buf, page.status, vec![status], theme);

    let prompt: [Hint; 2] = [("Enter", "Apply filter"), ("Esc", "Cancel")];
    let typing = !behind && state.prompt.is_some();
    let mut hints = if typing { prompt.into() } else { shown.hints };
    while hints.len() > 2
        && chrome::footer(&mut Buffer::empty(page.footer), page.footer, &hints, theme).len()
            < hints.len()
    {
        hints.remove(hints.len() - 2);
    }
    let keys = chrome::footer(buf, page.footer, &hints, theme);

    let mut hits: Vec<(Rect, Target)> = keys
        .iter()
        .map(|hit| (hit.area, Target::Key(hints[hit.index].0)))
        .collect();
    hits.extend(
        shown
            .keys
            .iter()
            .map(|(area, key)| (*area, Target::Key(key))),
    );
    hits.extend(
        shown
            .hits
            .iter()
            .map(|hit| (hit.area, Target::Row(hit.index))),
    );
    if !behind {
        hits.extend(
            tab_hits
                .iter()
                .map(|hit| (hit.area, Target::Tab(hit.index))),
        );
        hits.extend(status_key.map(|key| (page.status, Target::Key(key))));
    }
    Screen {
        hits,
        rows: shown.rows,
        max_scroll: shown.max_scroll,
    }
}

fn short_label(tab: Tab) -> &'static str {
    match tab {
        Tab::Developer => "Dev",
        Tab::History => "Hist",
        tab => tab.label(),
    }
}

fn disk_in_view<'a>(ctx: &ViewContext<'a>) -> Option<DiskRow<'a>> {
    let state = ctx.state;
    if state.tab == Tab::Disks {
        return state.selected_disk();
    }
    let explore = &state.explore;
    let open = explore.directory.as_ref().map(|open| &open.path);
    let path = open
        .or(explore.root.as_ref())
        .filter(|_| state.tab == Tab::Explore)
        .map_or(ctx.home.as_bytes(), RawPath::bytes);
    let held = |mount: &RawPath| is_within(mount.bytes(), path).then_some(mount.bytes().len());
    state
        .disks
        .view
        .filesystems
        .iter()
        .filter_map(|filesystem| {
            let depth = filesystem.mounts.iter().filter_map(held).max()?;
            Some((depth, filesystem))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, filesystem)| DiskRow::Filesystem(filesystem))
}

fn header(ctx: &ViewContext<'_>) -> (Vec<String>, Rail) {
    if let Some(scan) = &ctx.state.explore.scan {
        let started = scan.started_at.millis();
        let time = elapsed(started, ctx.now.millis());
        let milliseconds = ctx
            .now
            .millis()
            .saturating_sub(started)
            .max(0)
            .unsigned_abs();
        let entries = plural(scan.entries, "entry", "entries");
        return (
            vec![format!("{entries}  {time}"), time],
            Rail::Moving { milliseconds },
        );
    }
    let Some(row) = disk_in_view(ctx) else {
        return (Vec::new(), Rail::Unknown);
    };
    let name = truncate_middle(&disks::disk_name(row), 24, ctx.theme.glyphs.ellipsis);
    match row {
        DiskRow::Filesystem(filesystem) => {
            let free = format!(
                "{} free",
                format_bytes(filesystem.available_bytes, ctx.state.units)
            );
            let rail = Rail::Used {
                percent: disks::used_percent(filesystem),
                threshold: ctx.threshold,
            };
            (vec![format!("{name}  {free}"), free], rail)
        }
        DiskRow::Volume(volume) => {
            let status = disks::volume_status(volume).to_owned();
            (vec![format!("{name}  {status}"), status], Rail::Unknown)
        }
    }
}

fn status_line(
    ctx: &ViewContext<'_>,
    body: Option<&Line<'static>>,
    body_key: Option<&'static str>,
    width: u16,
) -> (Line<'static>, Option<&'static str>) {
    let (state, theme) = (ctx.state, ctx.theme);
    let width = usize::from(width);
    let mark = theme.glyphs.ellipsis;
    if let Some(prompt) = &state.prompt {
        let line = match &prompt.error {
            Some(error) => chrome::notice(Role::Danger, error, theme),
            None if prompt.text.is_empty() => {
                Line::from(theme.span(Role::Dim, "a name, ext:log or >1GiB"))
            }
            None => Line::default(),
        };
        let mut spans = vec![theme.span(Role::Dim, "Filter ")];
        let line = clip_line(line, width.saturating_sub(7 + FILTER_ROOM + 2), mark);
        let room = width.saturating_sub(
            7 + if line.spans.is_empty() {
                0
            } else {
                line_width(&line) + 2
            },
        );
        spans.extend(field(&prompt.text, room.max(FILTER_ROOM), theme).spans);
        return (spread(spans, line.spans, width, mark), None);
    }
    if let Some(busy) = &state.busy {
        if state.explore.scan.is_some()
            && state.tab == Tab::Explore
            && state.explore.snapshot.is_none()
        {
            return (Line::default(), None);
        }
        let started = busy.started_at.millis();
        let running = ctx.now.millis().saturating_sub(started).max(0);
        let mut left = vec![
            theme.span(Role::Accent, chrome::spinner(running.unsigned_abs(), theme)),
            Span::raw(" "),
            theme.span(Role::Text, &busy.label),
        ];
        if let Some(detail) = &busy.detail {
            left.extend([
                theme.span(Role::Dim, theme.glyphs.separator),
                theme.span(Role::Dim, detail),
            ]);
        }
        let ends = if busy.cancellable {
            "Esc stops"
        } else {
            "finishing the current item"
        };
        let right = format!("{}  {ends}", elapsed(started, ctx.now.millis()));
        let key = busy.cancellable.then_some("Esc");
        return (
            spread(left, vec![theme.span(Role::Dim, &right)], width, mark),
            key,
        );
    }
    if let Some(shown) = &state.notice {
        let role = match shown.tone {
            Tone::Info => Role::Text,
            Tone::Ok => Role::Ok,
            Tone::Warn => Role::Warn,
            Tone::Danger => Role::Danger,
        };
        return (chrome::notice(role, &shown.text, theme), None);
    }
    (body.cloned().unwrap_or_default(), body_key)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::state::{
        Busy, DuplicateTotals, ExploreMode, ExploreRow, OpenDirectory, Prompt, ScanRun, Trend,
    };
    use crate::theme::ColorDepth;
    use disktop_app::dashboard::InventoryView;
    use disktop_app::duplicates::DecidedGroup;
    use disktop_core::domain::duplicates::{DuplicateFile, DuplicateGroup, KeepDecision};
    use disktop_core::domain::models::*;
    use disktop_core::domain::sizes::Units;
    use disktop_core::ports::scan::{Accounting, ScanTotals, TypeTotal};
    use disktop_core::ports::snapshots::{SnapshotScope, SnapshotSummary};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    const NOW: Timestamp = Timestamp::from_millis(1_790_000_000_000);
    const HOME: &str = "/home/me";
    const GIB: u64 = 1 << 30;
    const DAY: i128 = 86_400_000_000_000;
    const SIZES: [(u16, u16); 5] = [(40, 10), (60, 20), (80, 24), (132, 43), (220, 60)];

    fn path(text: &str) -> RawPath {
        RawPath::from_utf8(text)
    }

    fn filesystem(
        source: &str,
        kind: &str,
        mounts: &[&str],
        total: u64,
        available: u64,
    ) -> Filesystem {
        Filesystem {
            id: source.into(),
            r#type: kind.into(),
            source: source.into(),
            mounts: mounts.iter().map(|mount| path(mount)).collect(),
            total_bytes: total * GIB,
            free_bytes: (available + total / 20) * GIB,
            available_bytes: available * GIB,
            total_inodes: Some(61_054_976),
            free_inodes: Some(53_000_000),
            device_id: Some("nvme0n1".into()),
            ..Filesystem::default()
        }
    }

    fn volume(id: &str, state: VolumeState, label: Option<&str>) -> StorageVolume {
        StorageVolume {
            id: id.into(),
            device_path: format!("/dev/{id}"),
            device_id: "sda".into(),
            device_ids: vec!["sda".into()],
            r#type: "part".into(),
            size_bytes: 465 * GIB,
            filesystem_type: (state == VolumeState::Locked).then(|| "crypto_LUKS".into()),
            label: label.map(Into::into),
            mounts: Vec::new(),
            state,
        }
    }

    pub(crate) fn inventory() -> InventoryView {
        let device = |id: &str, kind, model: &str| StorageDevice {
            id: id.into(),
            name: id.into(),
            kind,
            removable: false,
            size_bytes: 1000 * GIB,
            model: Some(model.into()),
            transport: Some("nvme".into()),
            partitions: Vec::new(),
        };
        InventoryView {
            capability: Capability {
                status: CapabilityStatus::Available,
                explanation: String::new(),
            },
            filesystems: vec![
                filesystem("/dev/nvme0n1p2", "btrfs", &["/", "/var/log"], 931, 412),
                filesystem("/dev/nvme0n1p3", "ext4", &["/home"], 1800, 96),
                filesystem("/dev/sdb1", "exfat", &["/run/media/me/Photos and videos 2024"], 58, 1),
            ],
            alerts: vec![Alert {
                filesystem_id: "/dev/sdb1".into(),
                kind: AlertKind::LowSpace,
                used_percent: 98.0,
                threshold_percent: 90.0,
                message: "/run/media/me/Photos and videos 2024 exfat filesystem is 98% used with 1.0 GiB available."
                    .into(),
            }],
            warnings: Vec::new(),
            complete: true,
            devices: vec![
                device("nvme0n1", DeviceKind::Ssd, "Samsung SSD 990 PRO"),
                device("sda", DeviceKind::Hdd, "WDC WD40EZRZ"),
            ],
            volumes: vec![
                volume("sda1", VolumeState::Unmounted, Some("Archive")),
                volume("sda2", VolumeState::Locked, None),
                volume("sda3", VolumeState::Swap, None),
            ],
            unmounted: Vec::new(),
        }
    }

    fn entry(name: &str, kind: EntryKind, bytes: u64, days: i128) -> IndexedEntry {
        IndexedEntry {
            id: name.into(),
            parent_id: None,
            path: path(name),
            kind,
            device: 1,
            inode: 1,
            mount_id: "1".into(),
            link_count: 1,
            apparent_bytes: bytes / 10 * 9,
            allocated_bytes: bytes,
            owner_id: 1000,
            modified_nanoseconds: i128::from(NOW.millis()) * 1_000_000 - days * DAY,
            shared: false,
            child_entries: (kind == EntryKind::Directory).then_some(1234),
            not_entered: None,
            broken: None,
        }
    }

    fn closed(name: &str, reason: NotEntered) -> IndexedEntry {
        IndexedEntry {
            child_entries: None,
            not_entered: Some(reason),
            ..entry(name, EntryKind::Directory, 4096, 3)
        }
    }

    fn state(tab: Tab) -> AppState {
        let mut state = AppState::new(inventory(), Units::Iec, 183);
        state.tab = tab;
        state
    }

    fn snapshot() -> SnapshotSummary {
        SnapshotSummary {
            id: "s".into(),
            scan_id: "s".into(),
            scanned_at: Timestamp::from_millis(NOW.millis() - 7_200_000).to_iso(),
            scope: SnapshotScope {
                roots: vec![path("/")],
                excludes: Vec::new(),
                accounting: Accounting::Allocated,
                cross_filesystems: false,
                max_depth: None,
                filesystems: Vec::new(),
                same_filesystem_mounts: Some(true),
                administrator: false,
            },
            totals: ScanTotals {
                allocated_bytes: 400 * GIB,
                apparent_bytes: 380 * GIB,
                shared_bytes: 0,
            },
            completeness: ScanCompleteness {
                complete: true,
                scanned_entries: 1_284_311,
                ..ScanCompleteness::default()
            },
            directories: Vec::new(),
        }
    }

    fn explore() -> AppState {
        let mut state = state(Tab::Explore);
        let explore = &mut state.explore;
        let here = "/home/me/projects";
        explore.root = Some(path("/"));
        explore.snapshot = Some(snapshot());
        explore.directory = Some(OpenDirectory {
            path: path(here),
            id: "d".into(),
            entry: IndexedEntry {
                child_entries: Some(9),
                ..entry(here, EntryKind::Directory, 96 * GIB, 0)
            },
        });
        let at = |name: &str| format!("{here}/{name}");
        let link = entry(&at("latest"), EntryKind::Symlink, 0, 40);
        let shared = IndexedEntry {
            shared: true,
            ..entry(&at("backup.img"), EntryKind::File, 12 * GIB, 90)
        };
        explore.rows = [
            entry(&at("disktop"), EntryKind::Directory, 61 * GIB, 0),
            entry(&at("日本語のとても長いディレクトリ名です"), EntryKind::Directory, 18 * GIB, 3),
            entry(
                &at("a-directory-with-a-name-that-is-much-longer-than-any-column-could-hold-at-once"),
                EntryKind::Directory,
                4 * GIB,
                400,
            ),
            shared,
            entry(&at("notes.txt"), EntryKind::File, 12_288, 900),
            closed(&at("private"), NotEntered::Permission),
            closed(&at("usb"), NotEntered::OtherFilesystem),
            IndexedEntry {
                broken: Some(true),
                ..link.clone()
            },
            link,
        ]
        .map(ExploreRow::Entry)
        .into();
        explore.growth = [(path(&at("disktop")), 3 * i128::from(GIB))].into();
        explore.type_totals = Some(
            [
                ("js", 40),
                ("o", 22),
                ("rs", 11),
                ("", 9),
                ("png", 4),
                ("mp4", 1),
            ]
            .map(|(extension, size)| TypeTotal {
                extension: extension.into(),
                entries: 10,
                allocated_bytes: size * GIB,
                apparent_bytes: size * GIB,
            })
            .into(),
        );
        explore.trend = Some(Trend {
            values: vec![70 * GIB, 72 * GIB, 80 * GIB, 78 * GIB, 96 * GIB],
            since: "Aug 4".into(),
            delta: 26 * i128::from(GIB),
        });
        state
    }

    fn blocked() -> AppState {
        let mut state = explore();
        state.explore.selected = 5;
        let snapshot = state.explore.snapshot.as_mut().unwrap();
        snapshot.completeness.complete = false;
        snapshot.completeness.inaccessible_directories = 12;
        state
    }

    fn scanning(rows: bool) -> AppState {
        let mut state = if rows { explore() } else { state(Tab::Explore) };
        let started_at = Timestamp::from_millis(NOW.millis() - 72_400);
        state.explore.scan = Some(ScanRun {
            roots: vec![path("/"), path("/home")],
            administrator: true,
            entries: 1_284_311,
            bytes: 84 * GIB,
            inaccessible: 2,
            current: Some("/home/me/projects/disktop/node_modules/typescript/lib".into()),
            started_at,
        });
        state.busy = Some(Busy {
            label: "Scanning everything on this computer".into(),
            started_at,
            detail: Some("/home/me/projects/disktop/node_modules/typescript/lib".into()),
            cancellable: true,
        });
        state
    }

    fn duplicates() -> AppState {
        let mut state = explore();
        let file = |name: &str| DuplicateFile {
            path: path(name),
            device: 1,
            inode: 1,
            apparent_bytes: 2 * GIB,
            modified_nanoseconds: i128::from(NOW.millis()) * 1_000_000 - 9 * DAY,
            owner_id: 1000,
            group_id: 1000,
            permissions: 0o644,
        };
        let files = vec![
            file("/home/me/Videos/a.mp4"),
            file("/home/me/Downloads/copy of a.mp4"),
        ];
        let group = DecidedGroup {
            group: DuplicateGroup {
                apparent_bytes: 2 * GIB,
                digest: "ab".into(),
                files: files.clone(),
            },
            decision: KeepDecision::Decided {
                kept: files[0].clone(),
                others: vec![files[1].clone()],
                basis:
                    "the earliest modification time, which is when the file's contents last changed"
                        .into(),
                arbitrary: false,
            },
            reclaimable_bytes: 2 * GIB,
        };
        let explore = &mut state.explore;
        explore.mode = ExploreMode::Duplicates;
        explore.duplicates = Some(DuplicateTotals {
            reclaimable: 2 * GIB,
            complete: true,
            warnings: Vec::new(),
        });
        explore.rows = vec![ExploreRow::Group {
            group,
            index: 0,
            total_files: None,
        }];
        explore
            .rows
            .extend(
                files
                    .into_iter()
                    .zip([true, false])
                    .map(|(file, keep)| ExploreRow::Member {
                        file,
                        keep,
                        undecided: false,
                        group_index: 0,
                    }),
            );
        state
    }

    fn cases() -> Vec<(&'static str, AppState)> {
        let mut nothing = state(Tab::Disks);
        nothing.disks.view.filesystems.clear();
        nothing.disks.view.volumes.clear();
        nothing.disks.view.capability.explanation = "lsblk is not installed.".into();
        let mut volume = state(Tab::Disks);
        volume.disks.selected = 4;
        let mut empty = explore();
        empty.explore.rows.clear();
        empty.explore.mode = ExploreMode::Broken;
        let mut loading = state(Tab::Explore);
        loading.explore.loading = true;
        let mut filtering = explore();
        filtering.prompt = Some(Prompt {
            text: "node_modules >1GiB".into(),
            error: None,
        });
        let mut checked = explore();
        checked.explore.checked = [0, 1]
            .map(|index| checked.explore.rows[index].path().unwrap().clone())
            .into();
        checked.explore.selected = 1;
        let mut help = explore();
        help.show_help = true;
        vec![
            ("disks", state(Tab::Disks)),
            ("volume", volume),
            ("no disks", nothing),
            ("first run", state(Tab::Explore)),
            ("loading", loading),
            ("scanning", scanning(false)),
            ("rescanning", scanning(true)),
            ("explore", explore()),
            ("blocked", blocked()),
            ("checked", checked),
            ("duplicates", duplicates()),
            ("empty", empty),
            ("filtering", filtering),
            ("help", help),
        ]
    }

    pub(crate) fn screen(
        state: &AppState,
        theme: Theme,
        columns: u16,
        rows: u16,
    ) -> (Vec<String>, Buffer, Screen) {
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        let mut screen = Screen::default();
        let ctx = ViewContext {
            state,
            theme,
            now: NOW,
            threshold: 90.0,
            home: HOME,
            offset: 0,
        };
        terminal
            .draw(|frame| {
                let area = frame.area();
                screen = draw(frame.buffer_mut(), area, &ctx, &mut Memory::default());
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let lines = (0..rows)
            .map(|y| {
                let mut line = String::new();
                let mut x = 0;
                while x < columns {
                    let symbol = buffer[(x, y)].symbol();
                    line.push_str(symbol);
                    x += u16::try_from(cell_width(symbol)).unwrap().max(1);
                }
                line.trim_end().to_owned()
            })
            .collect();
        (lines, buffer, screen)
    }

    fn text(state: &AppState, columns: u16, rows: u16) -> String {
        screen(
            state,
            Theme::new(ColorDepth::TrueColor, true),
            columns,
            rows,
        )
        .0
        .join("\n")
    }

    fn assert_shows(state: &AppState, (columns, rows): (u16, u16), wanted: &[&str]) {
        let shown = text(state, columns, rows);
        for wanted in wanted {
            assert!(
                shown.contains(wanted),
                "{wanted:?} is missing at {columns}x{rows}:\n{shown}"
            );
        }
    }

    #[test]
    fn every_screen_is_drawn_at_every_size_and_colour_depth() {
        use ColorDepth::*;
        let themes = [
            Theme::new(TrueColor, true),
            Theme::new(Ansi256, true),
            Theme::new(Ansi16, true),
            Theme::new(None, true),
            Theme::new(None, false),
            Theme::new(Ansi16, false),
        ];
        for (name, state) in cases() {
            let typed = format!("{:?}", state.explore.rows);
            for (columns, rows) in SIZES {
                for theme in themes {
                    let (lines, buffer, screen) = screen(&state, theme, columns, rows);
                    let at = format!("{name} at {columns}x{rows} {theme:?}");
                    assert_eq!(lines.len(), usize::from(rows), "{at}");
                    for line in &lines {
                        assert!(cell_width(line) <= usize::from(columns), "{at}: {line}");
                        assert!(!line.chars().any(char::is_control), "{at}: {line:?}");
                        let foreign = line
                            .chars()
                            .find(|shown| !shown.is_ascii() && !typed.contains(*shown));
                        assert!(theme.unicode || foreign.is_none(), "{at}: {line}");
                    }
                    for (area, target) in &screen.hits {
                        assert_eq!(buffer.area.intersection(*area), *area, "{at}: {target:?}");
                    }
                    let tabs = screen
                        .hits
                        .iter()
                        .filter(|hit| matches!(hit.1, Target::Tab(_)))
                        .count();
                    assert_eq!(tabs, if state.show_help { 0 } else { TABS.len() }, "{at}");
                    if theme.color == None {
                        for cell in buffer.content() {
                            assert_eq!((cell.fg, cell.bg), Default::default(), "{at}");
                        }
                    }
                    for color in buffer.content().iter().flat_map(|cell| [cell.fg, cell.bg]) {
                        assert!(
                            match color {
                                Color::Rgb(..) => theme.color == TrueColor,
                                Color::Indexed(_) => theme.color == Ansi256,
                                _ => true,
                            },
                            "{at}: {color:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_terminal_that_is_too_small_says_so_and_takes_no_clicks() {
        for (columns, rows) in [(39, 24), (80, 9), (1, 1)] {
            let (lines, _, screen) = screen(
                &explore(),
                Theme::new(ColorDepth::None, true),
                columns,
                rows,
            );
            assert!(screen.hits.is_empty());
            assert_eq!(lines.join("").contains("needs at least"), columns > 30);
        }
    }

    #[test]
    fn every_row_that_is_drawn_can_be_clicked() {
        for tab in [Tab::Disks, Tab::Explore] {
            let mut state = if tab == Tab::Disks {
                state(tab)
            } else {
                explore()
            };
            for index in 0..state.list_length() {
                state.select_row(index);
                for (columns, rows) in SIZES {
                    let theme = Theme::new(ColorDepth::TrueColor, true);
                    let (lines, _, screen) = screen(&state, theme, columns, rows);
                    let row = lines
                        .iter()
                        .position(|line| line.trim_start().starts_with('›'))
                        .unwrap();
                    assert_eq!(
                        screen.target(columns / 3, u16::try_from(row).unwrap()),
                        Some(Target::Row(index)),
                        "{tab:?} {index} at {columns}x{rows}"
                    );
                }
            }
        }
    }

    #[test]
    fn help_is_always_offered_and_every_hint_can_be_clicked() {
        for (name, state) in cases()
            .into_iter()
            .filter(|(name, _)| !matches!(*name, "help" | "filtering"))
        {
            for (columns, rows) in [(40, 10), (60, 20), (80, 24)] {
                let theme = Theme::new(ColorDepth::TrueColor, true);
                let (_, _, screen) = screen(&state, theme, columns, rows);
                let keys: Vec<&str> = screen
                    .hits
                    .iter()
                    .filter_map(|(area, target)| match target {
                        Target::Key(key) if area.y + 1 + u16::from(rows > 20) == rows => Some(*key),
                        _ => None,
                    })
                    .collect();
                let last = if matches!(
                    name,
                    "disks" | "volume" | "no disks" | "first run" | "loading" | "scanning"
                ) {
                    "q"
                } else {
                    "?"
                };
                assert_eq!(keys.last(), Some(&last), "{name} at {columns}x{rows}");
            }
        }
    }

    #[test]
    fn the_first_run_invites_a_scan_and_its_choices_can_be_clicked() {
        let state = state(Tab::Explore);
        for size in SIZES {
            assert_shows(
                &state,
                size,
                &[
                    "Nothing scanned yet",
                    "Enter  Scan everything",
                    "h      Scan only your home",
                ],
            );
        }
        let (lines, _, screen) = screen(&state, Theme::new(ColorDepth::TrueColor, true), 80, 24);
        for (label, key) in [("Scan everything on", "Enter"), ("Scan only your", "h")] {
            let row = lines.iter().position(|line| line.contains(label)).unwrap();
            assert_eq!(
                screen.target(12, u16::try_from(row).unwrap()),
                Some(Target::Key(key))
            );
        }
        assert_shows(&state, (80, 24), &["It only reads."]);
    }

    #[test]
    fn a_scan_says_what_it_found_so_far_and_keeps_earlier_results_on_screen() {
        for size in SIZES {
            assert_shows(
                &scanning(false),
                size,
                &[
                    "Scanning everyt",
                    "1,284,311 entries",
                    "2 directories",
                    "Esc Stop scan",
                ],
            );
            assert_shows(
                &scanning(true),
                size,
                &[
                    "disktop/",
                    "61.0 GiB",
                    "Scanning everyt",
                    "1m 12s",
                    "Esc stops",
                ],
            );
        }
        assert_shows(
            &scanning(false),
            (80, 24),
            &[
                "Protected directories are counted too",
                "~/projects/disktop/node_modules",
            ],
        );
        let mut home = scanning(false);
        let scan = home.explore.scan.as_mut().unwrap();
        scan.roots = vec![path(HOME)];
        scan.administrator = false;
        let shown = text(&home, 80, 24);
        assert!(
            shown.contains("Scanning ~\n") && !shown.contains("Protected"),
            "{shown}"
        );
    }

    #[test]
    fn a_directory_nobody_entered_is_never_shown_as_empty() {
        for (reason, label, sentence) in [
            (
                NotEntered::Permission,
                "no access",
                "Only an administrator can look inside",
            ),
            (
                NotEntered::OtherFilesystem,
                "other disk",
                "another disk or mount",
            ),
            (NotEntered::Snapshot, "snapshot", "shares its data"),
            (NotEntered::Depth, "too deep", "deeper than this scan"),
            (NotEntered::Excluded, "excluded", "Your settings leave"),
            (
                NotEntered::Changed,
                "changed",
                "changed while it was being scanned",
            ),
            (NotEntered::Error, "unreadable", "could not be read"),
        ] {
            let mut state = explore();
            state.explore.rows = vec![ExploreRow::Entry(closed("/home/me/projects/shut", reason))];
            let shown = text(&state, 80, 24).replace("\n  ", " ");
            assert!(
                shown.contains(&format!("{label}  ")) && shown.contains(sentence),
                "{shown}"
            );
            assert!(
                !shown.contains("4.0 KiB") && !shown.contains(" 0 B"),
                "{shown}"
            );
        }

        let mut old = explore();
        old.explore
            .snapshot
            .as_mut()
            .unwrap()
            .completeness
            .excluded_mounts = vec![path("/mnt/usb")];
        for (name, label) in [("/mnt/usb", "other disk"), ("/mnt/root", "no access")] {
            let entry = IndexedEntry {
                not_entered: None,
                ..closed(name, NotEntered::Error)
            };
            old.explore.rows = vec![ExploreRow::Entry(entry)];
            assert_shows(&old, (80, 24), &[label]);
        }
    }

    #[test]
    fn the_status_line_offers_what_to_do_about_missing_directories() {
        let theme = Theme::new(ColorDepth::TrueColor, true);
        let mut state = blocked();
        for (columns, rows) in SIZES {
            let (lines, _, screen) = screen(&state, theme, columns, rows);
            let row = lines
                .iter()
                .position(|line| line.contains("Press A to include 12 protected"));
            let row = u16::try_from(row.unwrap()).unwrap();
            assert_eq!(screen.target(columns / 4, row), Some(Target::Key("A")));
        }
        let snapshot = state.explore.snapshot.as_mut().unwrap();
        snapshot.scope.administrator = true;
        assert_shows(
            &state,
            (80, 24),
            &["12 directories could not be read, even as administrator."],
        );
        let snapshot = state.explore.snapshot.as_mut().unwrap();
        snapshot.completeness.inaccessible_directories = 0;
        snapshot.scope.roots = vec![path("/run/media/me/Windows-SSD")];
        snapshot.completeness.warnings = vec![
            Warning {
                path: Some(path("/run/media/me/Windows-SSD/Temp/a.tmp")),
                ..Warning::new("unreadable-entry", "Invalid argument")
            };
            25
        ];
        assert_shows(
            &state,
            (80, 24),
            &["25 items on Windows-SSD could not be read: the disk reported an error."],
        );
        let snapshot = state.explore.snapshot.as_mut().unwrap();
        snapshot.completeness.warnings = vec![Warning::new("cancelled", "Stopped.")];
        assert_shows(
            &state,
            (80, 24),
            &["Stopped early, so sizes are too small."],
        );
    }

    #[test]
    fn a_selection_is_counted_with_its_size_when_every_size_is_known() {
        let mut state = explore();
        let pick =
            |state: &AppState, index: usize| state.explore.rows[index].path().unwrap().clone();
        state.explore.checked = [pick(&state, 0), pick(&state, 1)].into();
        assert_shows(
            &state,
            (80, 24),
            &["2 selected, 79.0 GiB. Press c to clean up."],
        );
        state.explore.checked.insert(pick(&state, 5));
        assert_shows(&state, (80, 24), &["3 selected. Press c to clean up."]);
    }

    #[test]
    fn columns_line_up_with_names_of_any_width() {
        for (columns, rows) in SIZES.into_iter().filter(|size| size.0 >= 60) {
            let (lines, _, _) = screen(
                &explore(),
                Theme::new(ColorDepth::None, true),
                columns,
                rows,
            );
            let ends: Vec<usize> = lines
                .iter()
                .filter_map(|line| {
                    let end = line
                        .find(" ago")
                        .or(line.find("just now").map(|at| at + 4))?;
                    line.contains("/  ").then(|| cell_width(&line[..end]))
                })
                .collect();
            assert!(
                ends.len() > 2 && ends.iter().all(|end| *end == ends[0]),
                "{ends:?}"
            );
        }
    }

    #[test]
    fn the_rail_follows_the_disk_in_view() {
        let theme = Theme::new(ColorDepth::TrueColor, true);
        let rail = |state: &AppState| {
            let (lines, buffer, _) = screen(state, theme, 80, 24);
            (
                lines[2].matches('━').count(),
                buffer[(2, 2)].fg,
                lines[1].clone(),
            )
        };
        let color = |role| theme.style(role).fg.unwrap();
        let mut state = state(Tab::Disks);
        for (selected, filled, role, context) in [
            (0, 40, Role::Accent, "412.0 GiB free"),
            (1, 71, Role::Warn, "96.0 GiB free"),
            (2, 74, Role::Danger, "1.0 GiB free"),
            (4, 0, Role::Faint, "sda2  locked"),
        ] {
            state.disks.selected = selected;
            let (cells, shown, top) = rail(&state);
            assert_eq!((cells, shown), (filled, color(role)), "row {selected}");
            assert!(top.ends_with(context), "{top}");
        }
        let mut state = explore();
        assert_eq!(rail(&state).1, color(Role::Warn));
        state.explore.directory.as_mut().unwrap().path = path("/usr");
        assert_eq!(rail(&state).1, color(Role::Accent));
        assert_eq!(rail(&scanning(true)).0, 4);
    }

    #[test]
    fn disks_say_what_is_wrong_and_what_to_do_next() {
        let mut state = state(Tab::Disks);
        assert_shows(
            &state,
            (80, 24),
            &["2024 is 98% full, 1.0 GiB free.", "not mounted", "Reserved"],
        );
        state.disks.selected = 4;
        assert_shows(
            &state,
            (80, 24),
            &["Encrypted and locked", "Unlock and mount it"],
        );
        assert!(!text(&state, 80, 24).contains("Enter Explore"));
        state.disks.view.alerts.clear();
        assert_shows(
            &state,
            (80, 24),
            &["Every disk is below 90% full. 2 not mounted."],
        );
        state.disks.view.complete = false;
        state.disks.view.warnings = vec![
            Warning::new("a", "sdb could not be read."),
            Warning::new("b", "b"),
        ];
        assert_shows(&state, (80, 24), &["sdb could not be read. (1 more)"]);
    }

    #[test]
    fn mounts_nobody_could_measure_are_counted_or_named_without_alarm() {
        let mut state = state(Tab::Disks);
        state.disks.view.alerts.clear();
        state.disks.view.complete = false;
        let unreadable = |mount: &str| Warning {
            path: Some(path(mount)),
            ..Warning::new("statfs-unreadable", "EACCES")
        };
        state.disks.view.warnings = vec![unreadable("/mnt/a"); 9];
        let shown = text(&state, 80, 24);
        assert!(shown.contains("90% full. 9 mounts could not be read."));
        assert!(!shown.contains('▲') && !shown.contains("EACCES"), "{shown}");
        state.disks.view.warnings.truncate(1);
        assert_shows(&state, (80, 24), &["/mnt/a could not be read."]);
    }

    #[test]
    fn a_disk_says_where_else_it_is_mounted_and_a_cut_detail_says_so() {
        let mut state = state(Tab::Disks);
        assert_shows(
            &state,
            (80, 24),
            &["root (/) and 1 more", "Also at    /var/log"],
        );
        let mounts = (0..40).map(|index| path(&format!("/srv/mount-{index}")));
        state.disks.view.filesystems[0].mounts.extend(mounts);
        assert_shows(&state, (80, 24), &["root (/) and 41 more", " …\n"]);
    }

    #[test]
    fn a_page_behind_a_dialog_recedes() {
        let mut state = explore();
        state.show_help = true;
        for depth in [ColorDepth::TrueColor, ColorDepth::None] {
            let theme = Theme::new(depth, true);
            let (lines, buffer, _) = screen(&state, theme, 132, 43);
            assert!(lines[1].contains("Explore"));
            assert_eq!(buffer[(2, 1)].fg, theme.receded().fg.unwrap_or_default());
            assert_eq!(
                buffer[(2, 1)].modifier.contains(Modifier::DIM),
                depth == ColorDepth::None
            );
        }
    }

    #[test]
    fn a_light_terminal_gets_the_ground_the_colours_were_made_for() {
        let mut state = explore();
        state.show_help = true;
        let mut theme = Theme::new(ColorDepth::TrueColor, true);
        for painted in [false, true] {
            theme.painted = painted;
            for (columns, rows) in [(80, 24), (20, 5)] {
                let (_, buffer, _) = screen(&state, theme, columns, rows);
                let bare = buffer.content().iter().any(|cell| cell.bg == Color::Reset);
                assert_eq!(bare, !painted, "{columns}x{rows}");
            }
        }
    }

    #[test]
    fn an_alert_never_hides_that_some_disks_were_not_read() {
        let mut state = state(Tab::Disks);
        state.disks.view.complete = false;
        assert_shows(
            &state,
            (132, 43),
            &["2024 is 98% full", "Some disks could not be read."],
        );
    }

    #[test]
    fn sizes_are_shown_in_the_chosen_units() {
        let mut state = state(Tab::Disks);
        assert_shows(&state, (80, 24), &["412.0 GiB free"]);
        state.units = Units::Si;
        assert_shows(&state, (80, 24), &["442.3 GB free"]);
        assert!(!text(&state, 80, 24).contains("iB"));
    }

    #[test]
    fn disks_nobody_could_measure_are_listed_and_never_look_empty() {
        for (kind, status, detail) in [
            (VolumeState::Unmounted, "not mounted", "how full it is"),
            (VolumeState::Locked, "locked", "Encrypted and locked"),
            (VolumeState::Swap, "swap", "virtual memory"),
            (VolumeState::InUse, "used by another disk", "RAID or LVM"),
            (VolumeState::Unknown, "contents unknown", "do not assume"),
            (
                VolumeState::Mounted,
                "usage unreadable",
                "could not be read",
            ),
        ] {
            let mut state = state(Tab::Disks);
            state.disks.view.filesystems.clear();
            state.disks.view.volumes = vec![volume("sdd1", kind, None)];
            assert_shows(&state, (100, 24), &["sdd1", status, detail]);
            let shown = text(&state, 100, 24);
            assert!(!shown.contains(" 0 B") && !shown.contains("No disk could"));
        }
    }

    #[test]
    fn explore_shows_where_it_is_what_grew_and_what_kinds_of_file_there_are() {
        for size in [(132, 43), (220, 60)] {
            assert_shows(
                &explore(),
                size,
                &[
                    "~ › projects",
                    "96.0 GiB · 9 items",
                    "disktop/",
                    "64% of projects",
                    "+3.0 GiB",
                    "+26.0 GiB since Aug 4",
                    "What is in projects",
                    ".js 46%",
                    "no extension 10%",
                    "broken link",
                    "not counted",
                ],
            );
        }
        assert_shows(&explore(), (80, 24), &["What is in projects  █"]);
        let mut home = explore();
        home.explore.directory.as_mut().unwrap().path = path(HOME);
        assert_shows(&home, (80, 24), &["% of ~, changed", "What is in ~  █"]);
    }

    #[test]
    fn a_result_list_names_the_directory_that_was_searched() {
        let mut state = explore();
        state.explore.mode = ExploreMode::Search;
        state.explore.search = crate::search::parse_search("mp4").ok();
        assert_shows(
            &state,
            (80, 24),
            &["Matching mp4 in ~ › projects\n", "  disktop/"],
        );
    }

    #[test]
    fn the_footer_shows_the_way_back_and_nothing_an_empty_list_cannot_do() {
        let mut state = explore();
        let footer = |state: &AppState| text(state, 80, 24).lines().nth(22).unwrap().to_owned();
        assert!(footer(&state).contains("Esc Back") && !footer(&state).contains("S Scan"));
        state.explore.directory.as_mut().unwrap().path = path("/");
        assert!(!footer(&state).contains("Esc Back") && footer(&state).contains("S Scan"));
        state.explore.rows.clear();
        assert_eq!(footer(&state).trim(), "S Scan    / Filter    ? Help");
    }

    #[test]
    fn an_opened_directory_nobody_entered_has_no_size_in_its_heading() {
        let mut state = explore();
        let explore = &mut state.explore;
        explore.directory.as_mut().unwrap().entry =
            closed("/home/me/projects", NotEntered::Permission);
        explore.rows.clear();
        assert_shows(&state, (80, 24), &["size unknown", "Only an administrator"]);
        assert!(!text(&state, 80, 24).contains("4.0 KiB"));
    }

    #[test]
    fn a_hostile_name_reaches_the_screen_as_text() {
        let hostile = "x\u{1b}[2J\u{9b}31m\u{202e}y";
        let mut files = explore();
        files.explore.rows = vec![ExploreRow::Entry(entry(
            &format!("/home/me/projects/{hostile}"),
            EntryKind::File,
            1,
            0,
        ))];
        let mut disks = state(Tab::Disks);
        disks.disks.view.volumes = vec![volume(hostile, VolumeState::Unmounted, Some(hostile))];
        disks.disks.view.alerts[0].message = hostile.into();
        disks.disks.selected = 3;
        disks.notify(hostile, Tone::Danger);
        for state in [files, disks] {
            let shown = text(&state, 80, 24);
            assert!(shown.contains("[2J"), "{shown}");
            for line in shown.lines() {
                assert_eq!(crate::text::strip_controls(line), line);
            }
        }
    }

    #[test]
    fn a_filter_shows_what_was_typed_and_why_it_was_refused() {
        let mut state = explore();
        state.prompt = Some(Prompt::default());
        assert_shows(
            &state,
            (80, 24),
            &["Filter ›", "ext:log", "Enter Apply filter"],
        );
        state.prompt = Some(Prompt {
            text: "a-very-long-query-that-does-not-fit-on-forty-columns >1GiB".into(),
            error: Some("'>x' needs a size.".into()),
        });
        assert_shows(&state, (40, 10), &["GiB▏", "'>x' needs"]);
    }

    #[test]
    fn a_scrolled_list_stays_where_it_was() {
        let mut state = explore();
        let mut memory = Memory::default();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 10));
        for (selected, offset) in [(0, 0), (6, 2), (5, 2), (2, 2), (1, 1)] {
            state.explore.selected = selected;
            let ctx = ViewContext {
                state: &state,
                theme: Theme::new(ColorDepth::None, true),
                now: NOW,
                threshold: 90.0,
                home: HOME,
                offset: 0,
            };
            let area = buffer.area;
            draw(&mut buffer, area, &ctx, &mut memory);
            assert_eq!(
                memory.offsets[Tab::Explore.index()],
                offset,
                "row {selected}"
            );
        }
    }
}
