//! Processes page: system history, filter tabs, Apps / Background groups with an expandable
//! process tree, trend columns, heat-map cells, real shell icons, the process details view and
//! the actions.

use super::icons::IconCache;
use super::kit;
use super::pro_pages::{page_layout, toolbar};
use super::table::{self, Cell as TableCell, Col, TableState};
use super::theme::{self, with_alpha, Palette};
use super::graph_map;
use super::widgets::{self, Button, ButtonKind, ButtonSize, Dot, Icon};
use super::{App, FrameData};
use crate::metrics::reading::{Total, NONE_TEXT};
use crate::metrics::{Clock, History, SampleStamps, Series};
use crate::pro::connections::{Conn, Proto};
use crate::platform::{Os, OS};
use crate::process::group as pgroup;
use crate::process::highlight::{self, Highlights, Mark};
use crate::process::tree::{self as ptree, TreeRow};
use crate::process::{self, format_bytes, format_cpu_time, format_rate, Action, Column, Priority, ProcessRow, Status};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, RichText, Sense, Stroke};
use super::widgets::ScrollArea029 as _;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ROW_H: f32 = table::ROW_H;
const CHILD_H: f32 = 28.0;
/// Samples kept per row for the trend columns.
const SPARK_LEN: usize = 60;
const SPARK_W: f32 = 84.0;
const SPARK_H: f32 = 24.0;
/// A group shows this many member rows before "+ n more processes".
const SHOWN_MEMBERS: usize = 3;
/// Tree view: indentation per level, and the level beyond which deeper rows indent no further
/// (eight levels, so a default-width Name column keeps room for the name).
const TREE_STEP: f32 = 16.0;
const TREE_MAX_INDENT: usize = 8;
/// Height of the system history strip.
const STRIP_H: f32 = 108.0;

/// Height of the history strip in a page area `area_h` high: dropped (0) when the table below it
/// (with its tabs) would get less than [`kit::MIN_LIST_H`].
fn strip_height(area_h: f32) -> f32 {
    if area_h >= STRIP_H + 14.0 + 36.0 + 12.0 + kit::MIN_LIST_H {
        STRIP_H
    } else {
        0.0
    }
}
/// Network use (bytes/s, sent and received) that the Network column marks hot; its heat grows towards it.
const NET_HOT: f32 = 10.0 * 1048576.0;
/// Estimated watts the "Power (est.)" column marks hot; its heat grows towards it.
const POWER_HOT: f32 = 15.0;
/// Width of the "Columns" button at the right end of the filter tabs.
const COLUMNS_W: f32 = 140.0;
/// The filter tabs; the fourth holds the OS's own processes ("Windows", else "System").
/// What the Processes page and the Summary's app list say before the first sample has a process list.
pub(super) const FIRST_LIST: &str = "Reading the processes\u{2026}";

const VIEWS: [&str; 6] = ["All", "Apps", "Background", process::os_group(), "Services", "Suspended"];

/// Column display order; the first entries are the ones shown by default.
const ORDER: [Column; 25] = [
    Column::Name,
    Column::Pid,
    Column::Status,
    Column::User,
    Column::Cpu,
    Column::Memory,
    Column::Disk,
    Column::DiskRead,
    Column::DiskWrite,
    Column::Network,
    Column::Gpu,
    Column::Power,
    Column::Threads,
    Column::Handles,
    Column::PeakMemory,
    Column::CpuTime,
    Column::PageFaults,
    Column::Priority,
    Column::Architecture,
    Column::Session,
    Column::ParentPid,
    Column::Commit,
    Column::CommandLine,
    Column::Path,
    Column::Description,
];

/// The process table, for [`table::request_relayout`] (its widths come from the settings).
fn proc_table_id() -> egui::Id {
    egui::Id::unique("tmop-proc-table")
}

/// The "Power (est.)" line of the process details: the estimate and the package figure it is a
/// share of ("0.4 W of 31 W CPU package"), a dash without a reading.
fn power_fact(w: Option<f32>, package_w: Option<f32>) -> String {
    match (w, package_w.filter(|p| p.is_finite())) {
        (Some(_), Some(p)) => format!("{} of {} CPU package", process::power::format_watts(w), process::power::format_watts(Some(p))),
        _ => process::power::format_watts(None),
    }
}

/// Whether a backend with `caps` offers the column `c`; "Power (est.)" only once the CPU package
/// power was read (`power_known`).
fn column_offered(c: Column, caps: &process::ProcCaps, power_known: bool) -> bool {
    c.supported(caps) && (c != Column::Power || power_known)
}

/// Columns not shown until the user enables them.
fn default_hidden(c: Column) -> bool {
    !matches!(c, Column::Name | Column::Pid | Column::Status | Column::Cpu | Column::Memory | Column::Disk | Column::Gpu | Column::Description)
}

/// Per-page state.
#[derive(Default)]
pub struct ProcState {
    pub expanded: HashSet<(u32, i64)>,
    /// Tree view: the nodes whose children are hidden (everything starts expanded). For the
    /// session only; processes that are gone are forgotten.
    pub collapsed: HashSet<(u32, i64)>,
    /// Groups listing all their members instead of the first few.
    pub show_all: HashSet<(u32, i64)>,
    /// Filter tab (index into [`VIEWS`]).
    pub view: usize,
    /// The details view of the selected process replaces the list.
    pub details: bool,
    /// Details tab: 0 Summary, 1 Network.
    pub details_tab: usize,
    /// CPU, memory, disk and GPU history of the selected process.
    pub sel_key: Option<(u32, i64)>,
    pub sel_cpu: Option<Series>,
    pub sel_mem: Option<Series>,
    pub sel_disk: Option<Series>,
    pub sel_gpu: Option<Series>,
    /// When those samples were taken (#210): one ring for all four, started anew with them.
    sel_times: SampleStamps,
    /// CPU and memory trend of every process, one sample per snapshot. An exited process still
    /// listed reads NaN (no data) from then on, so every trend ends at the newest sample.
    pub spark: HashMap<(u32, i64), (Series, Series)>,
    /// When the trend samples were taken (#208): one ring for all of them.
    spark_times: SampleStamps,
    conns_table: TableState,
    /// The header search text seen last frame (editing it closes the details view).
    filter_seen: String,
    /// New and exited processes ("Highlight new and exited processes").
    pub highlights: Highlights,
    /// The table model of the last frame and what it was built from ([`cached_model`]).
    model: Option<(ModelKey, std::sync::Arc<Model>)>,
    /// The CPU package power was read this session: the "Power (est.)" column is offered (#226).
    pub power_known: bool,
}

#[derive(Debug, PartialEq)]
enum Entry {
    Group(&'static str, usize),
    Row { idx: usize, depth: usize, kids: usize, open: bool },
    /// "+ n more processes" of the group `key`.
    More { key: (u32, i64), n: usize },
}

/// Activity totals of a subtree: each the figure of the members with a reading, marked as a
/// lower bound when some member has none, none when no member has one (#243, rule 47). Copy and
/// allocation free: a table of hundreds of rows builds one per group row every frame.
#[derive(Clone, Copy, Default)]
struct Agg {
    cpu: Total,
    mem: Total,
    read: Total,
    write: Total,
    /// Network send + receive.
    net: Total,
    /// GPU use (%): the busiest member's, a lower bound when several used the GPU (rule 47).
    gpu: Total,
    /// Estimated watts (#226).
    power: Total,
}

impl Agg {
    /// The values of `r` alone.
    fn own(r: &ProcessRow) -> Self {
        Self {
            cpu: Total::of_reading(r.cpu()),
            mem: Total::of_reading(r.memory()),
            read: Total::of_reading(r.disk_read()),
            write: Total::of_reading(r.disk_write()),
            net: Total::of_reading(r.net()),
            gpu: Total::of_reading(r.gpu()),
            power: Total::of_reading(r.power()),
        }
    }

    /// Both together: the sums, and the busiest member's GPU use.
    fn add(self, b: Self) -> Self {
        Self { cpu: self.cpu.sum(b.cpu), mem: self.mem.sum(b.mem), read: self.read.sum(b.read), write: self.write.sum(b.write), net: self.net.sum(b.net), gpu: self.gpu.busiest(b.gpu), power: self.power.sum(b.power) }
    }

    /// Read plus write.
    fn disk(&self) -> Total {
        self.read.sum(self.write)
    }

    /// The figure of column `col`, `None` for a column that is not a figure.
    fn of(&self, col: Column) -> Option<Total> {
        Some(match col {
            Column::Cpu => self.cpu,
            Column::Memory => self.mem,
            Column::DiskRead => self.read,
            Column::DiskWrite => self.write,
            Column::Disk => self.disk(),
            Column::Network => self.net,
            Column::Gpu => self.gpu,
            Column::Power => self.power,
            _ => return None,
        })
    }
}

/// Totals of `i` and every process below it. Rows from index `live` on are exited processes still
/// listed: a dead process uses nothing, so they add nothing (their own row still shows its last
/// values).
fn agg_of(i: usize, rows: &[ProcessRow], live: usize, children: &HashMap<usize, Vec<usize>>, depth: usize) -> Agg {
    let mut a = if i < live { Agg::own(&rows[i]) } else { Agg::default() };
    if depth < 32 {
        for c in children.get(&i).into_iter().flatten() {
            a = a.add(agg_of(*c, rows, live, children, depth + 1));
        }
    }
    a
}

/// `i` and every process below it.
fn members_of(i: usize, children: &HashMap<usize, Vec<usize>>, out: &mut Vec<usize>, depth: usize) {
    out.push(i);
    if depth < 32 {
        for c in children.get(&i).into_iter().flatten() {
            members_of(*c, children, out, depth + 1);
        }
    }
}

fn mark_app(i: usize, children: &HashMap<usize, Vec<usize>>, in_app: &mut [bool], depth: usize) {
    in_app[i] = true;
    if depth < 32 {
        for c in children.get(&i).into_iter().flatten() {
            mark_app(*c, children, in_app, depth + 1);
        }
    }
}

/// Parent of row `i` among the processes in `by_pid` (the creation time must not precede the parent's).
fn parent_in(rows: &[ProcessRow], by_pid: &HashMap<u32, usize>, i: usize) -> Option<usize> {
    pgroup::real_parent(OS, rows, by_pid, i)
}

/// Sorts entries by `col`; an entry in `aggs` (a group) sorts by the totals it shows instead of its
/// own process's value, so a group of busy children ranks by what its row reads (a lower bound by
/// its known part). No reading comes after every figure in either direction, and equal figures
/// fall back to the name and PID: a total order, so the list does not shuffle between updates
/// (rule 48).
fn sort_entries(v: &mut [usize], rows: &[ProcessRow], aggs: &HashMap<usize, Agg>, col: Column, desc: bool) {
    v.sort_by(|a, b| {
        let (x, y) = (aggs.get(a).and_then(|x| x.of(col)), aggs.get(b).and_then(|y| y.of(col)));
        let key = |t: Option<Total>, i: usize| t.map_or_else(|| process::sort_key(&rows[i], col), Total::key);
        let (ka, kb) = (key(x, *a), key(y, *b));
        // Text columns have no figure at all (every key is "none"): they tie here.
        let none_last = (ka == f64::NEG_INFINITY).cmp(&(kb == f64::NEG_INFINITY));
        let o = match (x, y) {
            (None, None) => process::compare(&rows[*a], &rows[*b], col),
            _ => ka.total_cmp(&kb),
        };
        let o = o.then_with(|| process::compare(&rows[*a], &rows[*b], Column::Name)).then_with(|| rows[*a].pid.cmp(&rows[*b].pid));
        none_last.then(if desc { o.reverse() } else { o })
    })
}

/// Apps (windowed processes with everything started below them) and background processes.
#[derive(Default)]
struct Groups {
    apps: Vec<usize>,
    bg: Vec<usize>,
    children: HashMap<usize, Vec<usize>>,
    /// Totals of each entry with children.
    aggs: HashMap<usize, Agg>,
    /// Indexed like the rows: the process belongs to an app (windowed, or nested under one).
    in_app: Vec<bool>,
}

impl Groups {
    /// Processes of the apps and in the background among `visible`, the ones nested under an
    /// entry included and the rows from index `live` on (exited processes still listed) left out.
    fn live_procs(&self, visible: &[usize], live: usize) -> (usize, usize) {
        let apps = visible.iter().filter(|i| **i < live && self.in_app[**i]).count();
        (apps, visible.iter().filter(|i| **i < live).count() - apps)
    }
}

/// Groups `visible` as on `os` (which links fold a process into a group: [`pgroup::group_parent`]);
/// rows from index `live` on are exited processes still listed, which add nothing to the totals
/// (see [`agg_of`]).
fn group_rows(os: Os, rows: &[ProcessRow], visible: &[usize], tree: bool, col: Column, desc: bool, live: usize) -> Groups {
    // The first row with a PID wins: live rows come before exited ones (`Highlights::shown_rows`),
    // so the new holder of a reused PID is found, not the ghost.
    let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(visible.len());
    for &i in visible {
        by_pid.entry(rows[i].pid).or_insert(i);
    }
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut is_child = vec![false; rows.len()];
    if tree {
        for &i in visible {
            // Windowed processes always start their own app entry; off Windows so do the
            // processes the init system or a service manager started.
            if let Some(p) = pgroup::group_parent(os, rows, &by_pid, i) {
                children.entry(p).or_default().push(i);
                is_child[i] = true;
            }
        }
    }
    // Totals of every group, the ones its row shows; groups sort by them.
    let aggs: HashMap<usize, Agg> = children.keys().map(|&i| (i, agg_of(i, rows, live, &children, 0))).collect();
    for v in children.values_mut() {
        sort_entries(v, rows, &aggs, col, desc);
    }
    // App membership: windowed processes and everything below them.
    let mut in_app = vec![false; rows.len()];
    for &i in visible {
        if rows[i].has_window && !is_child[i] {
            mark_app(i, &children, &mut in_app, 0);
        }
    }
    let mut apps: Vec<usize> = visible.iter().copied().filter(|i| rows[*i].has_window && !is_child[*i]).collect();
    let mut bg: Vec<usize> = visible.iter().copied().filter(|i| !in_app[*i] && !is_child[*i]).collect();
    sort_entries(&mut apps, rows, &aggs, col, desc);
    sort_entries(&mut bg, rows, &aggs, col, desc);
    Groups { apps, bg, children, aggs, in_app }
}

/// The list rows and what they aggregate.
#[derive(Default)]
struct Built {
    entries: Vec<Entry>,
    /// Totals of a group row (top-level groups always, nested ones while collapsed).
    agg: HashMap<usize, Agg>,
    /// Processes in a group row, itself included.
    size: HashMap<usize, usize>,
}

struct TreeCtx<'a> {
    rows: &'a [ProcessRow],
    children: &'a HashMap<usize, Vec<usize>>,
    expanded: &'a HashSet<(u32, i64)>,
    show_all: &'a HashSet<(u32, i64)>,
    /// Rows from this index on are exited processes still listed (no totals).
    live: usize,
}

fn push_entry(i: usize, depth: usize, t: &TreeCtx<'_>, out: &mut Built) {
    let kids = t.children.get(&i).map(|v| v.len()).unwrap_or(0);
    let key = (t.rows[i].pid, t.rows[i].create_time);
    let open = t.expanded.contains(&key);
    out.entries.push(Entry::Row { idx: i, depth, kids, open });
    if kids > 0 {
        let mut all = Vec::new();
        members_of(i, t.children, &mut all, 0);
        out.size.insert(i, all.len());
        if !open || depth == 0 {
            out.agg.insert(i, agg_of(i, t.rows, t.live, t.children, 0));
        }
    }
    if open && depth < 16 {
        for c in t.children.get(&i).into_iter().flatten() {
            push_entry(*c, depth + 1, t, out);
        }
    }
}

/// A top-level entry; an open group with many members lists the first few and a "more" line.
fn push_root(i: usize, t: &TreeCtx<'_>, out: &mut Built) {
    let start = out.entries.len();
    push_entry(i, 0, t, out);
    let key = (t.rows[i].pid, t.rows[i].create_time);
    let Some(&size) = out.size.get(&i) else { return };
    let shown = out.entries.len() - start - 1;
    if t.expanded.contains(&key) && !t.show_all.contains(&key) && size > SHOWN_MEMBERS + 1 && shown > SHOWN_MEMBERS {
        out.entries.truncate(start + 1 + SHOWN_MEMBERS);
        out.entries.push(Entry::More { key, n: size - 1 - SHOWN_MEMBERS });
    }
}

/// CPU and memory trend of a group: its members' samples added up, newest aligned. A moment no
/// member has a reading of is a gap (rule 47); an exited member, or one without a reading then,
/// adds nothing.
fn summed_spark(rows: &[ProcessRow], members: &[usize], spark: &HashMap<(u32, i64), (Series, Series)>) -> (Series, Series) {
    let mut cpu = [f32::NAN; SPARK_LEN];
    let mut mem = [f32::NAN; SPARK_LEN];
    let mut len = 0;
    let add = |sum: &mut [f32; SPARK_LEN], s: &Series| {
        let n = s.values.len().min(SPARK_LEN);
        for (k, v) in s.values.iter().skip(s.values.len() - n).enumerate() {
            if !v.is_nan() {
                let at = &mut sum[SPARK_LEN - n + k];
                *at = if at.is_nan() { *v } else { *at + v };
            }
        }
        n
    };
    for m in members {
        let Some((c, mm)) = spark.get(&(rows[*m].pid, rows[*m].create_time)) else { continue };
        len = len.max(add(&mut cpu, c));
        add(&mut mem, mm);
    }
    let (mut c, mut m) = (Series::new(SPARK_LEN), Series::new(SPARK_LEN));
    for k in SPARK_LEN - len..SPARK_LEN {
        c.push(cpu[k]);
        m.push(mem[k]);
    }
    (c, m)
}

/// Extends the trends by sample `seq` of `hist`, once per sample: a value for each live row in
/// `rows`, NaN for each exited row still `shown`, and one stamp for all of them in `times`, so
/// every trend ends at the newest stamp. Rows no longer shown are dropped. False when `seq` was
/// taken already.
fn update_trends(spark: &mut HashMap<(u32, i64), (Series, Series)>, times: &mut SampleStamps, hist: &History, seq: u64, rows: &[ProcessRow], shown: &[ProcessRow]) -> bool {
    if !times.take(hist, seq, SPARK_LEN) {
        return false;
    }
    for r in rows {
        let e = spark.entry((r.pid, r.create_time)).or_insert_with(|| (Series::new(SPARK_LEN), Series::new(SPARK_LEN)));
        // No reading is a gap in the trend, never 0 (rule 46).
        e.0.push(r.cpu().graph());
        e.1.push(r.memory().graph());
    }
    // `shown` lists the live rows first, then the exited ones.
    for r in shown.get(rows.len()..).unwrap_or_default() {
        if let Some(e) = spark.get_mut(&(r.pid, r.create_time)) {
            e.0.push(f32::NAN);
            e.1.push(f32::NAN);
        }
    }
    let keep: HashSet<(u32, i64)> = shown.iter().map(|r| (r.pid, r.create_time)).collect();
    spark.retain(|k, _| keep.contains(k));
    true
}

/// Samples of the selected process the details view keeps.
const SEL_LEN: usize = 240;

/// Extends the history of the selected process `r` (`None`: none selected, or it is gone) by
/// sample `seq` of `hist`, once per sample, with one stamp for all four rings (#210). This runs
/// on every frame of the Processes page, details view open or not. Another process starts with
/// empty rings and no stamps; a stretch it was not followed in (another page was open, the
/// window was hidden) is a gap by the rule of [`SampleStamps::take`]. False when nothing was
/// added.
fn follow_selection(proc: &mut ProcState, hist: &History, seq: u64, r: Option<&ProcessRow>) -> bool {
    let Some(r) = r else {
        proc.sel_key = None;
        return false;
    };
    let key = (r.pid, r.create_time);
    if proc.sel_key != Some(key) {
        proc.sel_key = Some(key);
        proc.sel_cpu = Some(Series::new(SEL_LEN));
        proc.sel_mem = Some(Series::new(SEL_LEN));
        proc.sel_disk = Some(Series::new(SEL_LEN));
        proc.sel_gpu = Some(Series::new(SEL_LEN));
        proc.sel_times = SampleStamps::new(SEL_LEN);
    }
    if !proc.sel_times.take(hist, seq, SEL_LEN) {
        return false;
    }
    // No reading is a gap in its trend, never 0 (#243, rule 46).
    let values = [r.cpu().graph(), r.memory().graph(), r.disk().graph(), r.gpu().graph()];
    for (s, v) in [&mut proc.sel_cpu, &mut proc.sel_mem, &mut proc.sel_disk, &mut proc.sel_gpu].into_iter().zip(values) {
        if let Some(s) = s.as_mut() {
            s.push(v);
        }
    }
    true
}

/// Filter tab `view` (3 Windows / System, 4 Services, 5 Suspended) accepts `r`.
fn in_view(view: usize, r: &ProcessRow) -> bool {
    match view {
        3 => process::is_os_process(r),
        4 => process::is_service(r),
        5 => r.status == Status::Suspended,
        _ => true,
    }
}

/// The search text `f` (lower case; empty matches all) finds `r`: in its name, user or
/// description, or as its exact PID.
fn text_match(r: &ProcessRow, f: &str) -> bool {
    f.is_empty()
        || r.name.to_lowercase().contains(f)
        || r.pid.to_string() == f
        || r.user.as_deref().map(|u| u.to_lowercase().contains(f)).unwrap_or(false)
        || r.description.as_deref().map(|u| u.to_lowercase().contains(f)).unwrap_or(false)
}

/// Tree view: filter tab `view` makes `r` a match (Apps: windowed, Background: the rest, the
/// others as in [`in_view`]).
fn tree_tab(view: usize, r: &ProcessRow) -> bool {
    match view {
        1 => r.has_window,
        2 => !r.has_window,
        v => in_view(v, r),
    }
}

/// The table lines of the tree view, one per tree row. While filtering the tree stays open and has
/// no arrows (`kids` 0), so a click on that spot selects the row like anywhere else.
fn tree_entries(tree: &[TreeRow], filtering: bool) -> Vec<Entry> {
    tree.iter().map(|t| Entry::Row { idx: t.index, depth: t.depth, kids: usize::from(t.has_children && !filtering), open: t.expanded }).collect()
}

/// Everything the rows of the Processes table are built from, apart from the rows themselves
/// (#194). The table model is rebuilt only when this changes: a new sample (`seq`), an exited
/// process that appears or goes, the search, the sort, the view and tab, or a group or tree node
/// opened or closed.
#[derive(Clone, Debug, PartialEq)]
struct ModelKey {
    seq: u64,
    /// Rows below this index are live; the ones after are exited processes still listed.
    live_n: usize,
    exited: Vec<(u32, i64)>,
    /// The search text, lowercased.
    filter: String,
    show_self: bool,
    sort: (Column, bool),
    tree_on: bool,
    tree_view: bool,
    view: usize,
    expanded: HashSet<(u32, i64)>,
    show_all: HashSet<(u32, i64)>,
    collapsed: HashSet<(u32, i64)>,
}

/// The table model of one [`ModelKey`]: indices into the rows it was built from.
struct Model {
    visible: Vec<usize>,
    all: Groups,
    /// The grouping of a tab beyond the first three, which lists only its own processes.
    subset: Option<Groups>,
    live_apps: usize,
    live_bg: usize,
    counts: [Option<usize>; 6],
    tree_rows: Vec<TreeRow>,
    built: Built,
    filtering: bool,
}

impl Model {
    fn groups(&self) -> &Groups {
        self.subset.as_ref().unwrap_or(&self.all)
    }
}

/// The model of `key`, from `cache` while the key is the same, else built anew and kept.
fn cached_model(cache: &mut Option<(ModelKey, std::sync::Arc<Model>)>, key: ModelKey, build: impl FnOnce(&ModelKey) -> Model) -> std::sync::Arc<Model> {
    if let Some((k, m)) = cache.as_ref() {
        if *k == key {
            return m.clone();
        }
    }
    let m = std::sync::Arc::new(build(&key));
    *cache = Some((key, m.clone()));
    m
}

/// Filters, groups and sorts `rows` (live ones first, `k.live_n` of them) into the table model.
fn build_model(rows: &[ProcessRow], k: &ModelKey) -> Model {
    let f = k.filter.as_str();
    let (col, desc) = k.sort;
    let (live_n, view, tree_view) = (k.live_n, k.view, k.tree_view);
    let listed = |r: &ProcessRow| k.show_self || r.pid != std::process::id();
    let visible: Vec<usize> = (0..rows.len()).filter(|i| listed(&rows[*i]) && text_match(&rows[*i], f)).collect();
    let tree = k.tree_on && !tree_view && f.is_empty();
    let all = group_rows(OS, rows, &visible, tree, col, desc, live_n);
    // Processes one by one, not the entries the tree folds them into: All = Apps + Background.
    // Exited processes still listed are not counted.
    let live = |i: &&usize| **i < live_n;
    let (live_apps, live_bg) = all.live_procs(&visible, live_n);
    let counts: [Option<usize>; 6] = [
        Some(live_apps + live_bg),
        Some(live_apps),
        Some(live_bg),
        Some(visible.iter().filter(live).filter(|i| in_view(3, &rows[**i])).count()),
        Some(visible.iter().filter(live).filter(|i| in_view(4, &rows[**i])).count()),
        Some(visible.iter().filter(live).filter(|i| in_view(5, &rows[**i])).count()),
    ];
    // Tree view: every listed process takes part; the filter text and the tab pick the matches,
    // shown with their ancestors.
    let filtering = !f.is_empty() || view != 0;
    let tree_rows: Vec<TreeRow> = if tree_view {
        let members: Vec<usize> = (0..rows.len()).filter(|i| listed(&rows[*i])).collect();
        let pick = |r: &ProcessRow| tree_tab(view, r) && text_match(r, f);
        ptree::build(rows, &members, filtering.then_some(&pick as &dyn Fn(&ProcessRow) -> bool), (col, desc), &k.collapsed)
    } else {
        Vec::new()
    };
    let (subset, sub_roots) = if view >= 3 && !tree_view {
        let ids: Vec<usize> = visible.iter().copied().filter(|i| in_view(view, &rows[*i])).collect();
        let subset = group_rows(OS, rows, &ids, tree, col, desc, live_n);
        let mut roots = [subset.apps.as_slice(), subset.bg.as_slice()].concat();
        sort_entries(&mut roots, rows, &subset.aggs, col, desc);
        (Some(subset), roots)
    } else {
        (None, Vec::new())
    };
    let groups = subset.as_ref().unwrap_or(&all);
    let mut built = Built::default();
    let tctx = TreeCtx { rows, children: &groups.children, expanded: &k.expanded, show_all: &k.show_all, live: live_n };
    match view {
        _ if tree_view => built.entries = tree_entries(&tree_rows, filtering),
        // No process list yet (the placeholder before the first sample): no "Apps \u{b7} 0" headers,
        // the empty table says the processes are being read (#243, rule 51).
        0 if rows.is_empty() => {}
        0 => {
            built.entries.push(Entry::Group("Apps", live_apps));
            for i in &groups.apps {
                push_root(*i, &tctx, &mut built);
            }
            built.entries.push(Entry::Group("Background processes", live_bg));
            for i in &groups.bg {
                push_root(*i, &tctx, &mut built);
            }
        }
        1 => {
            for i in &groups.apps {
                push_root(*i, &tctx, &mut built);
            }
        }
        2 => {
            for i in &groups.bg {
                push_root(*i, &tctx, &mut built);
            }
        }
        _ => {
            for i in &sub_roots {
                push_root(*i, &tctx, &mut built);
            }
        }
    }
    Model { visible, all, subset, live_apps, live_bg, counts, tree_rows, built, filtering }
}

/// Whether the row of process `k` is among the lines `entries` the table lists now. The keyboard
/// shortcuts act on the selection only then: a selected process inside a closed group, or hidden by
/// the search or a tab, stays selected but is not one the user can see.
fn row_listed(entries: &[Entry], rows: &[ProcessRow], k: (u32, i64)) -> bool {
    entries.iter().any(|e| matches!(e, Entry::Row { idx, .. } if (rows[*idx].pid, rows[*idx].create_time) == k))
}

/// The process an action on `k` (the selection, a context-menu pick, a double click) goes to: a
/// live process of the snapshot `live` with that exact key. An exited process still listed is
/// never one, nor the new holder of its reused PID (another creation time, another key).
fn action_target(live: &[ProcessRow], k: Option<(u32, i64)>) -> Option<&ProcessRow> {
    let k = k?;
    live.iter().find(|r| (r.pid, r.create_time) == k)
}

/// What a key pressed on the selected row asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyPick {
    /// Delete: End task; Shift+Delete: End task tree.
    Do(Action),
    /// Enter: the details view.
    Details,
}

/// The keyboard shortcuts of the selection, pressed this frame: only on a live process (of the
/// snapshot `live`, by exact key) whose row is among the lines `entries` (indices into `rows`)
/// the table lists. An exited process still listed gets nothing, even when selected.
fn selection_key<'a>(ctx: &egui::Context, live: &'a [ProcessRow], entries: &[Entry], rows: &[ProcessRow], selected: Option<(u32, i64)>) -> Option<(KeyPick, &'a ProcessRow)> {
    let r = action_target(live, selected)?;
    if !row_listed(entries, rows, (r.pid, r.create_time)) {
        return None;
    }
    if key_once(ctx, egui::Key::Delete) {
        Some((KeyPick::Do(if ctx.input(|i| i.modifiers.shift) { Action::EndTree } else { Action::EndTask }), r))
    } else if key_once(ctx, egui::Key::Enter) {
        Some((KeyPick::Details, r))
    } else {
        None
    }
}

/// The row tint of a highlight: the palette's status green for a new process, its red for an
/// exited one, fading with the time left.
fn mark_tint(m: Mark, st: &theme::Status) -> Color32 {
    match m {
        Mark::New(left) => with_alpha(st.ok, 0.24 * left),
        Mark::Exited(left) => with_alpha(st.danger, 0.08 + 0.16 * left),
    }
}

/// Tree view: what Left or Right, pressed this frame, does on line `at` (the selection).
fn tree_key(ctx: &egui::Context, tree: &[TreeRow], at: Option<usize>, filtering: bool) -> Option<ptree::Step> {
    let at = at?;
    if key_once(ctx, egui::Key::ArrowLeft) {
        ptree::left(tree, at, filtering)
    } else if key_once(ctx, egui::Key::ArrowRight) {
        ptree::right(tree, at, filtering)
    } else {
        None
    }
}

/// Tree view: opens or closes the node `k` (its arrow, a double click, Left or Right). Closing a
/// node whose subtree holds the selection selects the node. While filtering every node stays
/// open and nothing changes.
fn tree_toggle(collapsed: &mut HashSet<(u32, i64)>, tree: &[TreeRow], rows: &[ProcessRow], k: (u32, i64), selected: &mut Option<(u32, i64)>, filtering: bool) {
    if filtering || collapsed.remove(&k) {
        return;
    }
    collapsed.insert(k);
    let line = |key: (u32, i64)| tree.iter().position(|t| (rows[t.index].pid, rows[t.index].create_time) == key);
    if let (Some(at), Some(sel)) = (line(k), selected.and_then(line)) {
        if ptree::in_subtree(tree, at, sel) {
            *selected = Some(k);
        }
    }
}

/// How an app is called in dialogs and breadcrumbs: the image description when it is short.
pub(super) fn app_label(r: &ProcessRow) -> String {
    match r.description.as_deref().map(str::trim) {
        Some(d) if !d.is_empty() && d.chars().count() <= 40 => d.to_string(),
        _ => r.name.clone(),
    }
}

/// `true` on the frame `key` went down (key repeat does not count).
pub(super) fn key_once(ctx: &egui::Context, key: egui::Key) -> bool {
    ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: k, pressed: true, repeat: false, .. } if *k == key)))
}

/// "1 s", "0.5 s" or "paused".
fn interval_text(iv: Option<Duration>) -> String {
    match iv {
        Some(d) => format!("{} s", d.as_secs_f32()),
        None => "paused".into(),
    }
}

/// "15s", "60s", "2m".
fn span_text(secs: f32) -> String {
    if secs >= 120.0 {
        format!("{:.0}m", secs / 60.0)
    } else if (secs - secs.round()).abs() < 0.05 {
        format!("{secs:.0}s")
    } else {
        format!("{secs:.1}s")
    }
}

/// Length of `n` samples as text; without a sampling interval (paused) the sample count.
fn samples_text(n: usize, iv: Option<Duration>) -> String {
    match iv {
        Some(d) => span_text(n as f32 * d.as_secs_f32()),
        None => format!("{n} samples"),
    }
}

/// The time the trend columns show (#208): [`SPARK_LEN`] updates of the step their samples are
/// placed by. That is the sampling interval while the samples are evenly spaced; paused, the
/// interval sampled at before, as the history strip counts it. Without either, the sample count.
fn trend_span(clock: Option<Clock<'_>>, iv: Option<Duration>) -> String {
    samples_text(SPARK_LEN, clock.map(|c| Duration::from_secs_f32(c.step())).or(iv))
}

/// The time the detail sparklines of the selected process show ("Resources · last 1m", #210):
/// the samples of `s` a sparkline `width` px wide shows, each counted as one update as before,
/// so from the oldest of them to the newest plus one update. By the sample times where `clock`
/// places them, else in updates of `iv` (a sample count while paused).
fn sel_span(width: f32, s: Option<&Series>, clock: Option<Clock<'_>>, iv: Option<Duration>) -> String {
    let n = s.map_or(0, |s| s.values.len());
    match (s, clock.filter(|c| n > 0 && c.covers(n))) {
        (Some(s), Some(c)) => span_text(widgets::spark_secs(width, s, Some(c), None).unwrap_or(0.0) + c.step()),
        _ => samples_text(s.map_or(0, |s| widgets::spark_visible(width, s.values.len(), s.capacity)).max(1), iv),
    }
}

fn split_unit(s: &str) -> (&str, &str) {
    s.split_once(' ').unwrap_or((s, ""))
}

fn tail(s: &Series, n: usize) -> Series {
    let mut out = Series::new(n);
    for v in s.values.iter().skip(s.values.len().saturating_sub(n)) {
        out.push(*v);
    }
    out
}

fn sum_tail(a: &Series, b: &Series, n: usize) -> Series {
    let (a, b) = (tail(a, n), tail(b, n));
    let mut out = Series::new(n);
    for (x, y) in a.values.iter().zip(&b.values) {
        out.push(x + y);
    }
    out
}

/// Value range of `s` with room around it, at least `min_span` wide, so small moves show.
fn auto_range(s: &Series, min_span: f32) -> (f32, f32) {
    graph_map::auto_range(&s.values, min_span)
}

/// A checkbox in a 36 px chip; true when clicked.
fn check_chip(ui: &mut egui::Ui, label: &str, on: bool, pal: &Palette) -> bool {
    let font = theme::ui(13.0);
    let tw = widgets::text_width(ui.painter(), label, font.clone());
    let (rect, resp) = ui.allocate_exact_size(vec2(tw + 12.0 + 16.0 + 10.0 + 14.0, 36.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 6.0, if resp.hovered() { pal.raise(0.09) } else { pal.control });
    p.rect_stroke(rect, 6.0, Stroke::new(1.0_f32, pal.control_stroke), egui::StrokeKind::Outside);
    let boxr = Rect::from_center_size(pos2(rect.left() + 12.0 + 8.0, rect.center().y), vec2(16.0, 16.0));
    if on {
        p.rect_filled(boxr, 4.0, pal.accent);
        widgets::draw_icon(p, boxr.shrink(2.5), Icon::Check, pal.body);
    } else {
        p.rect_stroke(boxr, 4.0, Stroke::new(1.2_f32, pal.raise(0.35)), egui::StrokeKind::Outside);
    }
    p.text(pos2(boxr.right() + 10.0, rect.center().y), Align2::LEFT_CENTER, label, font, pal.text_table());
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// One tile of the history strip: label, current value and unit, and the lines to draw
/// (series, colour, value range).
struct StripTile<'a> {
    label: &'static str,
    value: &'a str,
    unit: String,
    lines: Vec<(&'a Series, Color32, (f32, f32))>,
    /// Network: the second line is dashed and the middle axis label names the two.
    net: bool,
}

/// The CPU tile's value and unit: "23" "%", or "\u{2014}" and no unit for a sample without a
/// share (#243), never "\u{2014}%".
fn cpu_strip_value(snap: &crate::metrics::Snapshot) -> (String, String) {
    snap.cpu.total().text_unit(|v| format!("{v:.0}"), "%")
}

/// The four history tiles: the newest minute of CPU, memory, disk and network.
fn history_strip(p: &egui::Painter, rect: Rect, fd: &FrameData<'_>, pal: &Palette, iv: Option<Duration>) {
    let tiles = kit::tile_strip(p, rect, pal, 4);
    let h = fd.hist;
    let cpu = tail(&h.cpu, SPARK_LEN);
    let mem = tail(&h.memory_bytes, SPARK_LEN);
    let disk = sum_tail(&h.disk_read, &h.disk_write, SPARK_LEN);
    let rx = tail(&h.net_rx, SPARK_LEN);
    let tx = tail(&h.net_tx, SPARK_LEN);
    let net_hi = rx.max().max(tx.max()).max(100.0 * 1024.0);
    // A sample without a rate shows a dash and no unit (#243, rule 39).
    let disk_rate = fd.snap.disk.io().text(format_rate);
    let net_rate = fd.snap.network.total().text(format_rate);
    let spaced = |u: &str| if u.is_empty() { String::new() } else { format!(" {u}") };
    let (first, first_unit) = cpu_strip_value(fd.snap);
    // No memory reading (the placeholder, a failed read): a dash and no unit (#243, rule 51).
    let (second, second_unit) = fd.snap.memory.in_use().text_unit(|u| format!("{:.1}", u as f64 / (1u64 << 30) as f64), " GB");
    let (disk_v, disk_u) = split_unit(&disk_rate);
    let (net_v, net_u) = split_unit(&net_rate);
    let n = SPARK_LEN;
    // The tails end at the newest sample, so the history's clock places them by time (#201); the
    // axis then counts updates of the clock's step.
    let clock = h.sample_clock();
    let (left, mid) = match clock.map(|c| Duration::from_secs_f32(c.step())).or(iv) {
        Some(d) => (span_text(n as f32 * d.as_secs_f32()), span_text(n as f32 * d.as_secs_f32() / 2.0)),
        None => (format!("{n}"), format!("{}", n / 2)),
    };
    let cells = [
        StripTile { label: "CPU", value: &first, unit: first_unit, lines: vec![(&cpu, fd.metric("cpu"), (0.0, 100.0))], net: false },
        StripTile { label: "Memory", value: &second, unit: second_unit, lines: vec![(&mem, fd.metric("memory"), auto_range(&mem, fd.snap.memory.total as f32 * 0.02))], net: false },
        StripTile { label: "Disk", value: disk_v, unit: spaced(disk_u), lines: vec![(&disk, fd.metric("disk"), (0.0, disk.max().max(1024.0 * 1024.0)))], net: false },
        StripTile { label: "Network", value: net_v, unit: spaced(net_u), lines: vec![(&rx, fd.metric("network"), (0.0, net_hi)), (&tx, fd.metric("network"), (0.0, net_hi))], net: true },
    ];
    for (t, StripTile { label, value, unit, lines, net }) in tiles.iter().zip(cells) {
        widgets::tracked_text(p, pos2(t.left() + 14.0, t.top() + 12.0), Align2::LEFT_TOP, &label.to_uppercase(), theme::ui(11.0), pal.text_faint, 0.14);
        let ur = p.text(pos2(t.right() - 14.0, t.top() + 10.0), Align2::RIGHT_TOP, &unit, theme::mono(13.0), pal.text_faint);
        p.text(pos2(ur.left(), t.top() + 10.0), Align2::RIGHT_TOP, value, theme::mono(13.0), pal.text);
        let graph = Rect::from_min_max(pos2(t.left() + 14.0, t.top() + 34.0), pos2(t.right() - 14.0, t.top() + 82.0));
        let line = Stroke::new(1.0_f32, with_alpha(pal.text, 0.05));
        p.line_segment([pos2(graph.left(), graph.center().y), pos2(graph.right(), graph.center().y)], Stroke::new(1.0_f32, pal.row_rule()));
        for k in 1..4 {
            let x = graph.left() + graph.width() * k as f32 / 4.0;
            p.line_segment([pos2(x, graph.top()), pos2(x, graph.bottom())], line);
        }
        widgets::sparkline_timed(p, graph, &lines, 0.15, net, clock);
        let ay = graph.bottom() + 6.0;
        p.text(pos2(graph.left(), ay), Align2::LEFT_TOP, &left, theme::mono(10.0), pal.text_faint);
        p.text(pos2(graph.center().x, ay), Align2::CENTER_TOP, if net { "\u{2193} solid \u{b7} \u{2191} dashed" } else { mid.as_str() }, theme::mono(10.0), pal.text_faint);
        p.text(pos2(graph.right(), ay), Align2::RIGHT_TOP, "now", theme::mono(10.0), pal.text_faint);
    }
}

impl App {
    fn tree_enabled(&self) -> bool {
        self.settings.window.process_tree
    }

    /// The parent/child tree replaces the list ("Tree view").
    fn tree_view(&self) -> bool {
        self.settings.window.process_tree_view
    }

    /// CPU % as displayed: share of the whole machine, or of one core with "Per Core CPU
    /// Statistics" (TMOP's reading of that setting).
    pub fn shown_cpu(&self, pct: f32, logical: usize) -> f32 {
        if self.settings.general.per_core_cpu_statistics {
            pct * logical.max(1) as f32
        } else {
            pct
        }
    }

    /// One trend sample per process and snapshot; processes no longer `shown` (live, or exited
    /// and still listed) are dropped.
    fn update_spark(&mut self, fd: &FrameData<'_>, shown: &[ProcessRow]) {
        if update_trends(&mut self.proc.spark, &mut self.proc.spark_times, fd.hist, fd.snap.seq, fd.rows, shown) {
            ptree::prune(&mut self.proc.collapsed, shown);
        }
    }

    /// Feeds the snapshot to the highlights (or clears them when off) and returns the highlight
    /// time. While updates are paused the next snapshot is a baseline, so resuming (or Refresh
    /// while paused) flashes nothing.
    fn update_highlights(&mut self, fd: &FrameData<'_>, now: Instant) -> Option<Duration> {
        let g = &self.settings.general;
        let Some(hold) = highlight::hold(g.highlight_processes, g.highlight_seconds) else {
            self.proc.highlights.clear();
            return None;
        };
        if self.interval().is_none() {
            self.proc.highlights.rebase();
        }
        self.proc.highlights.observe(fd.snap.seq, fd.rows, now, hold);
        Some(hold)
    }

    /// History of the selected process for the details view.
    fn track_selection(&mut self, fd: &FrameData<'_>) {
        let r = self.selected.and_then(|k| fd.rows.iter().find(|r| (r.pid, r.create_time) == k));
        follow_selection(&mut self.proc, fd.hist, fd.snap.seq, r);
    }

    pub fn processes_page(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>) {
        let pal = fd.pal;
        // The clock of the highlights: one reading per frame.
        let now = Instant::now();
        let hold = self.update_highlights(fd, now);
        // The rows listed: the live ones (indices below `live_n`), then the exited ones still shown.
        // Every action looks its target up in `fd.rows` only (`action_target`).
        let shown_rows = self.proc.highlights.shown_rows(fd.rows);
        let live_n = fd.rows.len();
        // The "Power (est.)" column is offered once the CPU package power was read (#226).
        if !self.proc.power_known {
            self.proc.power_known = fd.hist.has_cpu_power();
        }
        self.update_spark(fd, &shown_rows);
        self.track_selection(fd);
        if self.proc.filter_seen != self.filter {
            self.proc.filter_seen.clone_from(&self.filter);
            self.proc.details = false;
        }
        let mut requested: Option<(Action, ProcessRow)> = None;
        let sel_row = action_target(fd.rows, self.selected).cloned();
        if self.proc.details {
            match &sel_row {
                Some(r) => {
                    self.details_view(ui, fd, r, &mut requested);
                    if let Some((a, r)) = requested {
                        self.request(a, r);
                    }
                    return;
                }
                None => self.proc.details = false,
            }
        }

        let iv = self.interval();
        let tree_on = self.tree_enabled();
        let tree_view = self.tree_view();

        // ---- model: rebuilt only when a new sample or the view state asks for it (#194)
        let f = self.filter.to_lowercase();
        let rows: &[ProcessRow] = &shown_rows;
        let (col, desc) = self.sort;
        let view = self.proc.view.min(VIEWS.len() - 1);
        let key = ModelKey {
            seq: fd.snap.seq,
            live_n,
            exited: rows[live_n..].iter().map(|r| (r.pid, r.create_time)).collect(),
            filter: f.clone(),
            show_self: self.settings.general.show_self_in_reports,
            sort: self.sort,
            tree_on,
            tree_view,
            view,
            expanded: self.proc.expanded.clone(),
            show_all: self.proc.show_all.clone(),
            collapsed: self.proc.collapsed.clone(),
        };
        let model = cached_model(&mut self.proc.model, key, |k| build_model(rows, k));
        let Model { visible, live_apps, live_bg, counts, tree_rows, built, filtering, .. } = &*model;
        let (live_apps, live_bg, counts, filtering) = (*live_apps, *live_bg, *counts, *filtering);
        let groups = model.groups();
        let all = &model.all;
        let live = |i: &&usize| **i < live_n;
        let sel_info = sel_row.as_ref().and_then(|r| rows.iter().position(|x| (x.pid, x.create_time) == (r.pid, r.create_time))).map(|i| {
            let mut members = Vec::new();
            members_of(i, &groups.children, &mut members, 0);
            (agg_of(i, rows, live_n, &groups.children, 0), members.len())
        });

        // ---- header
        let title_area = ui.max_rect();
        // The placeholder before the first sample has no process list yet: it says so, never
        // "0 apps \u{b7} 0 processes" (#243, rule 51).
        let heading = if fd.snap.seq == 0 { FIRST_LIST.to_string() } else { format!("{} apps \u{b7} {} processes", all.apps.iter().filter(live).count(), live_apps + live_bg) };
        let subtitle = format!("  {} \u{b7} {heading} \u{b7} sorted by {}", if iv.is_some() { format!("live \u{b7} {}", interval_text(iv)) } else { "paused".to_string() }, col.title());
        let body = self.page_title(ui, &pal, "Processes", &subtitle);
        let st = theme::status(&pal);
        {
            let c = pos2(title_area.left() + 12.0 + 1.0 + 4.0, title_area.top() + 44.0 + 8.0);
            let color = if iv.is_some() { st.ok } else { pal.text_faint };
            if iv.is_some() && fd.bloom > 0.0 {
                ui.painter().circle_filled(c, 6.0, with_alpha(color, 0.25));
            }
            ui.painter().circle_filled(c, 3.0, color);
        }
        let mut refresh = false;
        let mut toggle_tree = false;
        let mut toggle_view = false;
        let mut run_task = false;
        let mut file_in_use = false;
        let mut end_task = false;
        let (tools, area) = page_layout(body, (if self.caps.run_task { 610.0 } else { 490.0 }) + if crate::pro::inuse::AVAILABLE { 210.0 } else { 0.0 });
        toolbar(ui, tools, |ui| {
            ui.add_enabled_ui(sel_row.is_some(), |ui| {
                end_task = Button::primary("End task").show(ui, &pal).clicked();
            });
            if self.caps.run_task {
                run_task = widgets::button(ui, "Run new task", &pal, Some(Icon::Play)).clicked();
            }
            if crate::pro::inuse::AVAILABLE {
                file_in_use = widgets::button(ui, "Find what's using a file\u{2026}", &pal, Some(Icon::Search)).clicked();
            }
            refresh = widgets::button(ui, "Refresh", &pal, Some(Icon::Refresh)).clicked();
            // Three views, one at a time: the list, grouped by app, or the tree.
            toggle_tree = check_chip(ui, "Group by app", tree_on && !tree_view, &pal);
            toggle_view = check_chip(ui, "Tree view", tree_view, &pal);
        });
        if toggle_tree {
            // From the tree view "Group by app" switches to the grouped list.
            self.settings.window.process_tree = tree_view || !tree_on;
            self.settings.window.process_tree_view = false;
            self.settings_dirty = true;
        }
        if toggle_view {
            self.settings.window.process_tree_view = !tree_view;
            self.settings_dirty = true;
        }
        if refresh {
            self.sampler.refresh();
        }
        if run_task {
            self.open_run_task();
        }
        if file_in_use {
            self.open_file_in_use();
        }
        if end_task {
            if let Some(r) = &sel_row {
                requested = Some((Action::EndTask, r.clone()));
            }
        }

        // ---- layout: history strip, filter tabs, table
        let strip_h = strip_height(area.height());
        let strip = Rect::from_min_size(area.min, vec2(area.width(), strip_h));
        if strip_h > 0.0 {
            history_strip(ui.painter(), strip, fd, &pal, iv);
        }
        let tabs_rect = Rect::from_min_size(pos2(area.left(), strip.bottom() + if strip_h > 0.0 { 14.0 } else { 0.0 }), vec2(area.width(), 36.0));
        let tab_items: Vec<(&str, Option<usize>)> = VIEWS.iter().zip(counts).map(|(l, c)| (*l, c.filter(|_| fd.snap.seq > 0))).collect();
        // The tabs stop short of the Columns button; the hairline carries on under it.
        let tabs_only = Rect::from_min_max(tabs_rect.min, pos2(tabs_rect.right() - COLUMNS_W - 8.0, tabs_rect.bottom()));
        ui.painter().line_segment([pos2(tabs_only.right(), tabs_rect.bottom() - 0.5), pos2(tabs_rect.right(), tabs_rect.bottom() - 0.5)], Stroke::new(1.0_f32, pal.sidebar_rule));
        if let Some(v) = widgets::tab_bar(ui, tabs_only, &pal, &tab_items, view, None) {
            self.proc.view = v;
        }
        kit::row_ui(ui, Rect::from_min_max(pos2(tabs_rect.right() - COLUMNS_W, tabs_rect.top()), pos2(tabs_rect.right(), tabs_rect.bottom() - 2.0)), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = Button::ghost("Columns").icon(Icon::ChevronDown).size(ButtonSize::Compact).show(ui, &pal);
                let id = ui.make_persistent_id("proc-columns");
                if resp.clicked() {
                    egui::Popup::toggle_id(ui.ctx(), id);
                }
                kit::popup_below_widget(ui, id, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
                    ui.set_min_width(170.0);
                    let (caps, power_known) = (self.caps.proc, self.proc.power_known);
                    for c in ORDER.into_iter().filter(|c| *c != Column::Name && column_offered(*c, &caps, power_known)) {
                        let mut shown = self.column_visible(c);
                        let mut resp = ui.checkbox(&mut shown, theme::button_text(c.title()));
                        if c == Column::Power {
                            resp = resp.on_hover_text(process::power::ABOUT);
                        }
                        if c == Column::Network {
                            let state = if crate::platform::is_elevated() { process::netio::state() } else { process::netio::State::NeedsAdmin };
                            // Off: the column is hidden, nothing to tell.
                            if let Some(why) = (state != process::netio::State::Off).then(|| state.reason()).flatten() {
                                resp = resp.on_hover_text(why);
                            }
                        }
                        if resp.changed() {
                            self.set_column_visible(c, shown);
                        }
                    }
                    // Columns are moved by dragging their header, or from its context menu.
                    if !self.settings.window.process_table_column_order.is_empty() {
                        ui.separator();
                        if kit::menu_item(ui, "Reset column order", None, false) {
                            self.set_column_order(ui.ctx(), Vec::new());
                        }
                    }
                });
            });
        });
        let bar_room = if sel_row.is_some() { 64.0 } else { 0.0 };
        let table_rect = Rect::from_min_max(pos2(area.left(), tabs_rect.bottom() + 12.0), pos2(area.right(), (area.bottom() - bar_room).max(tabs_rect.bottom() + 80.0)));

        let max_mem = visible.iter().filter_map(|i| rows[*i].private_working_set).max().unwrap_or(1).max(1) as f32;
        let max_io = visible.iter().flat_map(|i| [rows[*i].read_bps, rows[*i].write_bps]).flatten().fold(0.0f64, f64::max).max(1.0) as f32;
        let span = trend_span(self.proc.spark_times.clock(), iv);
        let proc_caps = self.caps.proc;
        // The pids that host a service, for "Go to services": unknown until the list is read (it is
        // started when a menu opens).
        let svc_pids: Option<Vec<u32>> = if self.caps.inventory {
            self.pro.inv.services.poll();
            self.pro.inv.services.ok().map(|l| l.iter().map(|s| s.pid).collect())
        } else {
            None
        };
        let svc_page = self.caps.inventory;
        let mut want_services = false;
        // Why the Network column has no figures, while it has none.
        let net_reason = process::netio::state().reason();
        let net_off = net_reason.is_some();
        // While it has: whether the session dropped events.
        let net_note = net_reason.or_else(|| process::netio::events_lost().note());
        // What the "Power (est.)" column is, and the package power no process was given (#226).
        let package_w = fd.snap.cpu.power.as_ref().map(|p| p.watts);
        let power_note = process::power::header_note(package_w, process::power::unattributed(fd.rows, package_w), fd.snap.cpu.power_idle_w);
        // The columns in the order the user chose (Name stays first, it carries the tree); hidden
        // ones keep their place for when they return. `shown[place]` indexes `ORDER`, and each
        // trend column travels with its data column (`places`).
        let order_ids = ORDER.map(Column::id);
        let saved_order = self.settings.window.process_table_column_order.clone();
        let shown: Vec<usize> = table::column_order(&order_ids, &saved_order, 1).into_iter().filter(|i| self.column_visible(ORDER[*i])).collect();
        let mut cols: Vec<PCol> = Vec::new();
        let mut places: Vec<usize> = Vec::new();
        for (place, c) in shown.iter().map(|i| ORDER[*i]).enumerate() {
            cols.push(PCol::Data(c));
            places.push(place);
            if c == Column::Cpu {
                cols.push(PCol::CpuTrend);
                places.push(place);
            } else if c == Column::Memory {
                cols.push(PCol::MemTrend);
                places.push(place);
            }
        }
        let mut reorder = table::HeaderReorder::new(shown.len(), 1, !saved_order.is_empty()).with_csv();
        let relayout = table::take_relayout(ui.ctx(), proc_table_id()).is_some();
        let titles: Vec<String> = cols.iter().map(|c| c.title(&span)).collect();
        let widths: Vec<f32> = cols.iter().map(|c| c.width(&self.settings.window.process_table_column_widths)).collect();
        let heights: Vec<f32> = built
            .entries
            .iter()
            .map(|e| match e {
                // Tree rows are all full rows; the depth shows as indentation.
                _ if tree_view => ROW_H,
                Entry::Row { depth: 0, .. } | Entry::Group(..) => ROW_H,
                _ => CHILD_H,
            })
            .collect();
        let mut clicked: Option<(u32, i64)> = None;
        let mut toggle: Option<(u32, i64)> = None;
        let mut open_details: Option<(u32, i64)> = None;
        let mut more: Option<(u32, i64)> = None;
        let mut menu_pick: Option<(MenuPick, ProcessRow)> = None;
        let mut sort_click: Option<Column> = None;
        let mut resized: Vec<(String, f32)> = Vec::new();
        // Keys: Up, Down, Page Up, Page Down, Home and End move the selection through the rows
        // shown and scroll it into view; Right opens the selected group and Left closes it. In the
        // tree, Left on a leaf or a closed node goes to the parent and Right on an open one to
        // its first child.
        let mut scroll_to = None;
        if self.pending.is_none() && table::keys_free(ui.ctx()) {
            let row_key = |e: &Entry| match e {
                Entry::Row { idx, .. } => Some((rows[*idx].pid, rows[*idx].create_time)),
                _ => None,
            };
            let at = self.selected.and_then(|s| built.entries.iter().position(|e| row_key(e) == Some(s)));
            if let Some(nav) = table::nav_key(ui.ctx()) {
                let shown: Vec<usize> = (0..built.entries.len()).filter(|i| row_key(&built.entries[*i]).is_some()).collect();
                let current = at.and_then(|a| shown.iter().position(|i| *i == a));
                let page = ((table_rect.height() - table::HEADER_H) / ROW_H) as usize;
                if let Some(n) = table::nav_target(current, shown.len(), nav, page.saturating_sub(1)) {
                    self.selected = row_key(&built.entries[shown[n]]);
                    scroll_to = Some(shown[n]);
                }
            } else if tree_view {
                match tree_key(ui.ctx(), tree_rows, at, filtering) {
                    Some(ptree::Step::Toggle(n)) => toggle = row_key(&built.entries[n]),
                    Some(ptree::Step::Select(n)) => {
                        self.selected = row_key(&built.entries[n]);
                        scroll_to = Some(n);
                    }
                    None => {}
                }
            } else if let Some(Entry::Row { kids, open, .. }) = at.map(|a| &built.entries[a]) {
                let fold = if *open { egui::Key::ArrowLeft } else { egui::Key::ArrowRight };
                if *kids > 0 && key_once(ui.ctx(), fold) {
                    toggle = self.selected;
                }
            }
        }
        let selected = self.selected;
        let logical = fd.snap.cpu.logical_count;
        let per_core = self.settings.general.per_core_cpu_statistics;
        let mem_color = fd.metric("memory");
        let icons = &mut self.icons;
        let spark = &self.proc.spark;
        let trend_clock = self.proc.spark_times.clock();
        let highlights = &self.proc.highlights;
        let entries = &built.entries;
        let p = ui.painter().clone();
        p.rect_filled(table_rect, 8.0, with_alpha(pal.text, 0.03));
        let table_inner = table_rect.shrink(1.0);
        ui.scope_builder(egui::UiBuilder::new().max_rect(table_inner).id_salt("proc-table-box"), |ui| {
            // Columns wider than the window must not paint past the table's box.
            ui.set_clip_rect(table_inner.intersect(ui.clip_rect()));
            ui.style_mut().spacing.item_spacing = vec2(0.0, 0.0);
            // Columns that do not fit are reached by scrolling sideways.
            egui::ScrollArea::horizontal().id_salt("proc-table-h").auto_shrink([false, false]).show_029(ui, [true, false], |ui| {
                let mut table = egui_extras::TableBuilder::new(ui)
                    .id_salt("proc-table")
                    // Mouse drags scroll the rows, as in egui 0.29 (since 0.35 only on touch screens).
                    .drag_to_scroll(egui::scroll_area::DragScroll::Always)
                    .striped(false)
                    // Right after a move egui would keep the widths by place: once, it takes the
                    // saved widths instead.
                    .resizable(!relayout)
                    .sense(Sense::click())
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, false]);
                for (c, w) in cols.iter().zip(&widths) {
                    table = table.column(if c.is_trend() { egui_extras::Column::exact(*w) } else { egui_extras::Column::initial(*w).at_least(36.0).clip(true) });
                }
                table = table.column(egui_extras::Column::remainder().at_least(10.0));
                if let Some(row) = scroll_to {
                    table = table.scroll_to_row(row, None);
                }
                // Where the header and the rows drawn end, and the lines between the columns (see
                // `table::column_lines_below`).
                let drawn_bottom = std::cell::Cell::new(f32::NEG_INFINITY);
                let mut right_edges = Vec::with_capacity(cols.len());
                table
                    .header(table::HEADER_H, |mut header| {
                        for (k, c) in cols.iter().enumerate() {
                            header.col(|ui| {
                                let r = ui.max_rect();
                                drawn_bottom.set(drawn_bottom.get().max(r.bottom()));
                                right_edges.push(r.right());
                                if !c.is_trend() && (r.width() - widths[k]).abs() > 1.0 {
                                    resized.push((c.id().to_string(), r.width()));
                                }
                                let p = ui.painter();
                                let rounding = egui::CornerRadius { nw: if k == 0 { 7 } else { 0 }, ..Default::default() };
                                p.rect_filled(r, rounding, pal.panel);
                                p.line_segment([pos2(r.left(), r.bottom() - 0.5), pos2(r.right(), r.bottom() - 0.5)], Stroke::new(1.0_f32, pal.panel_stroke));
                                let sorted = col == c.base() && !c.is_trend();
                                let arrow = if !sorted { "" } else if desc { " \u{2193}" } else { " \u{2191}" };
                                let label = format!("{}{arrow}", titles[k].to_uppercase());
                                let (font, color) = if sorted { (theme::semibold(11.0), pal.accent) } else { (theme::ui(11.0), pal.text_faint) };
                                let clip = p.with_clip_rect(r);
                                if c.right() {
                                    widgets::tracked_text(&clip, pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, &label, font, color, 0.08);
                                } else {
                                    widgets::tracked_text(&clip, pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, &label, font, color, 0.08);
                                }
                                let mut resp = ui.interact(r, ui.scope_id().with(("hdr", c.id())), reorder.sense(places[k]));
                                if let (PCol::Data(Column::Network), Some(why)) = (c, &net_note) {
                                    resp = resp.on_hover_text(why.as_str());
                                }
                                if *c == PCol::Data(Column::Power) {
                                    resp = resp.on_hover_text(power_note.as_str());
                                }
                                if resp.hovered() {
                                    ui.painter().rect_filled(r, rounding, pal.raise(0.04));
                                }
                                if resp.clicked() {
                                    sort_click = Some(c.base());
                                }
                                reorder.cell(ui, &pal, &resp, places[k], r);
                            });
                        }
                        header.col(|ui| {
                            let r = ui.max_rect();
                            let rounding = egui::CornerRadius { ne: 7, ..Default::default() };
                            ui.painter().rect_filled(r, rounding, pal.panel);
                            ui.painter().line_segment([pos2(r.left(), r.bottom() - 0.5), pos2(r.right(), r.bottom() - 0.5)], Stroke::new(1.0_f32, pal.panel_stroke));
                        });
                    })
                    .body(|body| {
                        body.heterogeneous_rows(heights.iter().copied(), |mut row| match &entries[row.index()] {
                            Entry::Group(name, n) => {
                                for ci in 0..=cols.len() {
                                    row.col(|ui| {
                                        let r = ui.max_rect();
                                        drawn_bottom.set(drawn_bottom.get().max(r.bottom()));
                                        let p = ui.painter();
                                        p.rect_filled(r, 0.0, with_alpha(pal.text, 0.02));
                                        p.line_segment([pos2(r.left(), r.top() + 0.5), pos2(r.right(), r.top() + 0.5)], Stroke::new(1.0_f32, pal.row_rule()));
                                        if ci == 0 {
                                            let clip = p.with_clip_rect(r.expand2(vec2(600.0, 0.0)));
                                            widgets::tracked_text(&clip, pos2(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, &format!("{} \u{b7} {n}", name.to_uppercase()), theme::semibold(11.0), pal.text_faint, 0.12);
                                        }
                                    });
                                }
                            }
                            Entry::More { key, n } => {
                                for ci in 0..=cols.len() {
                                    row.col(|ui| {
                                        let r = ui.max_rect();
                                        drawn_bottom.set(drawn_bottom.get().max(r.bottom()));
                                        ui.painter().rect_filled(r, 0.0, with_alpha(pal.text, 0.025));
                                        if ci == 0 {
                                            ui.painter().text(pos2(r.left() + 56.0, r.center().y), Align2::LEFT_CENTER, format!("+ {n} more processes"), theme::ui(13.0), pal.text_faint);
                                        }
                                    });
                                }
                                let resp = row.response();
                                if resp.clicked() {
                                    more = Some(*key);
                                }
                                resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                            }
                            Entry::Row { idx, depth, kids, open } => {
                                let r = &rows[*idx];
                                let key = (r.pid, r.create_time);
                                let is_sel = selected == Some(key);
                                let agg = built.agg.get(idx).copied();
                                let group_spark;
                                let trend: Option<(&Series, &Series)> = if agg.is_some() {
                                    let mut members = Vec::new();
                                    members_of(*idx, &groups.children, &mut members, 0);
                                    group_spark = summed_spark(rows, &members, spark);
                                    Some((&group_spark.0, &group_spark.1))
                                } else {
                                    spark.get(&key).map(|s| (&s.0, &s.1))
                                };
                                // Tree view: an ancestor listed only for a match below it is dimmed.
                                let dim = tree_view && tree_rows.get(row.index()).is_some_and(|t| !t.matched);
                                // An exited process still listed: drawn in red, no action reaches it.
                                let ghost = *idx >= live_n;
                                let mark = hold.and_then(|h| highlights.mark(key, now, h)).filter(|m| ghost == matches!(m, Mark::Exited(_)));
                                let cx = CellCtx { max_mem, max_io, selected: is_sel, depth: *depth, kids: *kids, open: *open, size: built.size.get(idx).copied().unwrap_or(1), agg, logical, per_core, trend, clock: trend_clock, mem_color, st, net_off, tree: tree_view, dim, mark, exited: ghost };
                                for (ci, c) in cols.iter().enumerate() {
                                    row.col(|ui| {
                                        if cell_ui(ui, r, *c, &pal, cx, icons, ci == 0, false) {
                                            toggle = Some(key);
                                        }
                                    });
                                }
                                row.col(|ui| {
                                    drawn_bottom.set(drawn_bottom.get().max(ui.max_rect().bottom()));
                                    cell_ui(ui, r, PCol::Data(Column::Name), &pal, CellCtx { kids: 0, ..cx }, icons, false, true);
                                });
                                let resp = row.response();
                                if resp.clicked() || resp.secondary_clicked() {
                                    clicked = Some(key);
                                }
                                if resp.double_clicked() {
                                    // While filtering the tree stays open: a double click opens the details
                                    // (an exited process has none).
                                    if *kids > 0 && !(tree_view && filtering) {
                                        toggle = Some(key);
                                    } else if !ghost {
                                        open_details = Some(key);
                                    }
                                }
                                kit::context_menu(&resp, |ui| {
                                    if ghost {
                                        exited_menu(ui, r);
                                        return;
                                    }
                                    let svc = match (svc_page, &svc_pids) {
                                        (false, _) => Svc::Off,
                                        (true, None) => Svc::Unknown,
                                        (true, Some(p)) => Svc::Pids(p),
                                    };
                                    want_services = svc_page;
                                    if let Some(a) = action_menu(ui, r, &proc_caps, svc) {
                                        menu_pick = Some((a, r.clone()));
                                    }
                                });
                            }
                        });
                    });
                // Only resizable columns have a line (none for the frame after a move).
                if relayout {
                    right_edges.clear();
                }
                table::column_lines_below(ui, &right_edges, drawn_bottom.get(), table_inner.bottom());
            });
        });
        if built.entries.is_empty() {
            kit::empty_state(&p, table_rect.shrink2(vec2(0.0, 40.0)), &pal, if fd.snap.seq == 0 { FIRST_LIST } else { "No matching processes" });
        }
        p.rect_stroke(table_rect, 8.0, Stroke::new(1.0_f32, pal.grid), egui::StrokeKind::Outside);
        if let Some(export) = reorder.csv_request() {
            let text = csv_of(rows, live_n, entries, &built.agg, &cols, per_core, logical, net_off, &span);
            super::csv::deliver(ui.ctx(), export, text, "processes");
        }
        if let Some(order) = reorder.finish(ui, table_inner, &pal).and_then(|change| table::reordered(&order_ids, &saved_order, &shown, change)) {
            self.set_column_order(ui.ctx(), order);
        }
        for (id, w) in resized {
            self.settings.window.process_table_column_widths.insert(id, w.round() as u32);
            self.settings_dirty = true;
        }
        if let Some(c) = sort_click {
            self.sort = if col == c { (c, !desc) } else { (c, c.numeric()) };
        }
        if let Some(k) = more {
            self.proc.show_all.insert(k);
        }
        if let Some(k) = toggle {
            if tree_view {
                tree_toggle(&mut self.proc.collapsed, tree_rows, rows, k, &mut self.selected, filtering);
            } else if !self.proc.expanded.remove(&k) {
                self.proc.expanded.insert(k);
            } else {
                self.proc.show_all.remove(&k);
            }
        } else if let Some(k) = clicked {
            self.selected = Some(k);
        }
        if let Some(k) = open_details.filter(|k| action_target(fd.rows, Some(*k)).is_some()) {
            self.selected = Some(k);
            self.proc.details = true;
            self.proc.details_tab = 0;
        }
        // The tints fade in steps: one redraw at the next step boundary or end, none in between
        // (and none at all while another page is shown, as this runs only here).
        if let Some(d) = hold.and_then(|h| self.proc.highlights.next_change(now, h)) {
            ui.ctx().request_repaint_after(d);
        }
        if want_services && self.pro.inv.services.stale(Duration::from_secs(15)) {
            self.pro.inv.services.start(crate::pro::inventory::services);
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        // A pick acts on the live process with the row's exact key, never on an exited row.
        if let Some((pick, r)) = menu_pick.and_then(|(pick, r)| action_target(fd.rows, Some((r.pid, r.create_time))).map(|live| (pick, live.clone()))) {
            self.selected = Some((r.pid, r.create_time));
            match pick {
                MenuPick::Do(a) => requested = Some((a, r)),
                MenuPick::Search => ui.ctx().open_url(egui::OpenUrl::new_tab(process::search_url(&r.name))),
                MenuPick::Services => {
                    self.pro.inv.services_pid = Some(r.pid);
                    self.pro.inv.services_table.filter.clear();
                    self.page = super::Page::Services;
                }
                MenuPick::Dump => self.start_dump(ui.ctx(), &r),
                MenuPick::Affinity => self.open_affinity(r),
                MenuPick::Details => {
                    self.proc.details = true;
                    self.proc.details_tab = 0;
                }
            }
        }

        // ---- selection bar and keys
        if let (Some(r), Some((agg, n))) = (&sel_row, sel_info) {
            kit::floating_bar(ui, area, "proc-selection", |ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.label(RichText::new(format!("{} selected", r.name)).font(theme::semibold(13.0)).color(pal.text));
                // A dash after its name for no reading, "≥" for a lower bound (rules 46, 47).
                let cpu = if agg.cpu.value().is_some() { agg.cpu.text(|c| format!("{:.1}% CPU", self.shown_cpu(c as f32, logical))) } else { format!("CPU {NONE_TEXT}") };
                let mem = if agg.mem.value().is_some() { agg.mem.text(format_bytes) } else { format!("memory {NONE_TEXT}") };
                let mut info = format!("{n} process{} \u{b7} {cpu} \u{b7} {mem}", if n == 1 { "" } else { "es" });
                if self.column_visible(Column::Power) {
                    info.push_str(&format!(" \u{b7} {} (est.)", agg.power.text(|w| process::power::format_watts(Some(w as f32)))));
                }
                ui.label(RichText::new(info).font(theme::mono(12.0)).color(pal.text_dim));
                let (label, action) = if r.status == Status::Suspended { ("Resume", Action::Resume) } else { ("Suspend", Action::Suspend) };
                if proc_caps.suspend && Button::new(label).size(ButtonSize::Medium).show(ui, &pal).clicked() {
                    requested = Some((action, r.clone()));
                }
                if Button::primary("End task").size(ButtonSize::Medium).show(ui, &pal).clicked() {
                    requested = Some((Action::EndTask, r.clone()));
                }
            });
        }
        let ctx = ui.ctx();
        if self.pending.is_none() && !kit::dialog_open(ctx) && !ctx.egui_wants_keyboard_input() {
            match selection_key(ctx, fd.rows, &built.entries, rows, self.selected) {
                Some((KeyPick::Do(action), r)) => requested = Some((action, r.clone())),
                Some((KeyPick::Details, _)) => {
                    self.proc.details = true;
                    self.proc.details_tab = 0;
                }
                None => {}
            }
        }
        // Last check before an action runs: its target is live, with this exact key.
        if let Some((a, r)) = requested.filter(|(_, r)| action_target(fd.rows, Some((r.pid, r.create_time))).is_some()) {
            self.request(a, r);
        }
    }

    // ------------------------------------------------------------------ details view

    /// The process details view: header with the actions, then the Summary or Network tab.
    fn details_view(&mut self, ui: &mut egui::Ui, fd: &FrameData<'_>, r: &ProcessRow, requested: &mut Option<(Action, ProcessRow)>) {
        let pal = fd.pal;
        let st = theme::status(&pal);
        let ctx = ui.ctx().clone();
        if self.pending.is_none() && !ctx.egui_wants_keyboard_input() && key_once(&ctx, egui::Key::Escape) {
            self.proc.details = false;
            return;
        }
        // Connections of this process, refreshed while the view is open.
        self.pro.conns.poll();
        if self.pro.conns.stale(Duration::from_secs(3)) {
            self.pro.conns.start(crate::pro::connections::read);
        }
        let mut conns: Vec<Conn> = self.pro.conns.ok().map(|v| v.iter().filter(|c| c.pid == r.pid).cloned().collect()).unwrap_or_default();
        conns.sort_by_key(|c| (!c.is_established(), !c.is_listen(), c.proto));
        let loading_conns = self.pro.conns.ok().is_none();

        let rows = fd.rows;
        let by_pid: HashMap<u32, usize> = rows.iter().enumerate().map(|(i, x)| (x.pid, i)).collect();
        let me = by_pid.get(&r.pid).copied().filter(|i| rows[*i].create_time == r.create_time);
        let (group_name, group_n) = match me {
            Some(i) => app_group(rows, &by_pid, i),
            None => (r.name.clone(), 1),
        };
        let parent = me.and_then(|i| parent_in(rows, &by_pid, i)).map(|p| (rows[p].name.clone(), (rows[p].pid, rows[p].create_time)));

        let full = ui.max_rect();
        let p = ui.painter().clone();
        let x0 = full.left() + 12.0;
        let mut y = full.top() + 6.0;

        // Breadcrumb.
        let crumb_font = theme::ui(13.0);
        let back = Rect::from_min_size(pos2(x0, y), vec2(widgets::text_width(&p, "\u{2039} Processes", crumb_font.clone()), 20.0));
        let back_resp = ui.interact(back, ui.scope_id().with("proc-back"), Sense::click());
        p.text(back.left_center(), Align2::LEFT_CENTER, "\u{2039} Processes", crumb_font.clone(), if back_resp.hovered() { pal.text } else { pal.text_faint });
        let rest = p.text(pos2(back.right() + 8.0, y + 10.0), Align2::LEFT_CENTER, format!("/ {group_name} /"), crumb_font.clone(), pal.text_faint);
        p.text(pos2(rest.right() + 8.0, y + 10.0), Align2::LEFT_CENTER, &r.name, crumb_font, pal.text);
        if back_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.proc.details = false;
        }
        y += 34.0;

        // Title block.
        let tex = self.icons.for_process(r.pid, r.path.as_deref());
        let icon = Rect::from_min_size(pos2(x0, y), vec2(64.0, 64.0));
        widgets::icon_box(&p, icon, &pal, tex, r.name.chars().next().unwrap_or('?'));
        let tx = icon.right() + 22.0;
        let caps = self.caps.proc;
        let eff_off = format!("{}: off", process::efficiency_word());
        let buttons = [
            (r.path.is_some().then_some("Open file location"), ButtonKind::Secondary, Some(Icon::Folder), Action::OpenFileLocation),
            (caps.efficiency.then_some(if r.efficiency { eff_off.as_str() } else { process::efficiency_word() }), ButtonKind::Secondary, None, Action::Efficiency(!r.efficiency)),
            (caps.suspend.then_some(if r.status == Status::Suspended { "Resume" } else { "Suspend" }), ButtonKind::Secondary, None, if r.status == Status::Suspended { Action::Resume } else { Action::Suspend }),
            (Some("End task"), ButtonKind::Primary, None, Action::EndTask),
            (Some("End task tree\u{2026}"), ButtonKind::Danger, None, Action::EndTree),
        ];
        let btn_w: f32 = buttons.iter().filter_map(|b| b.0).map(|l| widgets::text_width(&p, l, theme::semibold(13.0)) + 28.0 + 8.0).sum::<f32>() + if r.path.is_some() { 22.0 } else { 0.0 };
        let inline = full.width() - (tx - full.left()) - btn_w > 380.0;
        let title_w = if inline { full.right() - btn_w - tx - 16.0 } else { full.right() - tx };
        let name_r = widgets::text_fit(&p, pos2(tx, y - 4.0), Align2::LEFT_TOP, &r.name, theme::light(36.0), pal.text, title_w - 120.0);
        p.text(pos2(name_r.right() + 12.0, name_r.bottom() - 8.0), Align2::LEFT_BOTTOM, format!("PID {}", r.pid), theme::mono(16.0), pal.text_faint);
        widgets::text_fit(&p, pos2(tx, y + 42.0), Align2::LEFT_TOP, r.description.as_deref().unwrap_or("No description"), theme::ui(15.0), pal.text_dim, title_w);
        let (btn_rect, header_bottom) = if inline {
            (Rect::from_min_max(pos2(full.right() - btn_w - 4.0, y + 14.0), pos2(full.right(), y + 50.0)), y + 64.0)
        } else {
            (Rect::from_min_max(pos2(x0, y + 76.0), pos2(full.right(), y + 112.0)), y + 112.0)
        };
        ui.scope_builder(egui::UiBuilder::new().max_rect(btn_rect).layout(if inline { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) }), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let shown = buttons.iter().filter(|b| b.0.is_some());
            let mut add = |ui: &mut egui::Ui, b: &(Option<&str>, ButtonKind, Option<Icon>, Action)| {
                if Button::new(b.0.unwrap_or("")).kind(b.1).icon(b.2).show(ui, &pal).clicked() {
                    *requested = Some((b.3, r.clone()));
                }
            };
            if inline {
                for b in shown.rev() {
                    add(ui, b);
                }
            } else {
                for b in shown {
                    add(ui, b);
                }
            }
        });
        y = header_bottom + 18.0;

        // Tabs.
        let tabs_rect = Rect::from_min_size(pos2(x0, y), vec2(full.right() - x0, 36.0));
        let items: [(&str, Option<usize>); 2] = [("Summary", None), ("Network", Some(conns.len()))];
        if let Some(t) = widgets::tab_bar(ui, tabs_rect, &pal, &items, self.proc.details_tab, None) {
            self.proc.details_tab = t;
        }
        let area = Rect::from_min_max(pos2(x0, tabs_rect.bottom() + 16.0), full.max);

        if self.proc.details_tab == 1 {
            self.network_tab(ui, &pal, area, r, &conns, loading_conns);
            return;
        }

        // Summary: resources and connections at the left, facts at the right.
        let interval = self.interval();
        let logical = fd.snap.cpu.logical_count;
        let mut go_parent: Option<(u32, i64)> = None;
        let mut go_network = false;
        let mut facts = self.facts(r, &group_name, group_n, parent.as_ref().map(|p| p.0.as_str()), logical, &st);
        if self.proc.power_known {
            // After the CPU line (#226).
            let at = facts.iter().position(|f| f.0 == "CPU").map_or(facts.len(), |i| i + 1);
            facts.insert(at, ("Power (est.)", power_fact(r.power_w, fd.snap.cpu.power.as_ref().map(|p| p.watts)), true, None));
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
            egui::ScrollArea::vertical().id_salt("proc-details-scroll").auto_shrink([false, false]).show_029(ui, [false, true], |ui| {
                let w = ui.available_width();
                let p = ui.painter().clone();
                let two_col = w >= 860.0;
                let aside_w = if two_col { ((w - 16.0) * 0.4).floor() } else { w };
                let main_w = if two_col { w - 16.0 - aside_w } else { w };
                // Heights.
                let res_h = 156.0;
                let shown_conns = conns.len().min(6);
                let net_h = 18.0 + 22.0 + 30.0 + shown_conns.max(1) as f32 * 34.0 + 16.0;
                let path_text = r.path.clone().unwrap_or_else(|| if r.pid <= 4 { NONE_TEXT.into() } else { "Access denied".into() });
                let cmd_text = r.command_line.clone().unwrap_or_else(|| if r.pid <= 4 { NONE_TEXT.into() } else { "Access denied".into() });
                let code_h = |t: &str| 20.0 + (p.layout(t.to_string(), theme::mono(12.0), pal.text_code(), (aside_w - 44.0 - 52.0).max(20.0)).size().y + 20.0).clamp(40.0, 150.0);
                let (path_h, cmd_h) = (code_h(&path_text), code_h(&cmd_text));
                let kv_h = facts.len() as f32 * 28.0;
                let aside_h = 18.0 + 22.0 + kv_h + 16.0 + path_h + 14.0 + cmd_h + 18.0;
                let main_h = res_h + 16.0 + net_h;
                let total = if two_col { main_h.max(aside_h) } else { main_h + 16.0 + aside_h };
                let (c, _) = ui.allocate_exact_size(vec2(w, total + 8.0), Sense::hover());
                let main = Rect::from_min_size(c.min, vec2(main_w, main_h));
                let aside = if two_col { Rect::from_min_size(pos2(main.right() + 16.0, c.top()), vec2(aside_w, aside_h)) } else { Rect::from_min_size(pos2(c.left(), main.bottom() + 16.0), vec2(aside_w, aside_h)) };

                // Resources.
                let res = Rect::from_min_size(main.min, vec2(main_w, res_h));
                // What a column's sparkline (a quarter of the card's inner width) shows of the history.
                let spark_w = (main_w - 44.0 - 3.0 * 20.0) / 4.0;
                // Placed by the time of each sample (#210), as is the span in the title.
                let sel_clock = self.proc.sel_times.clock();
                let inner = kit::section_card(&p, res, &pal, &format!("Resources \u{b7} last {}", sel_span(spark_w, self.proc.sel_cpu.as_ref(), sel_clock, interval)), unread_note(r));
                // GPU only where the system has per-process GPU figures (#243): not on macOS.
                let gpu_col = self.caps.proc.gpu_details;
                let cols = kit::hsplit(inner, if gpu_col { &[1.0; 4] } else { &[1.0; 3] }, 20.0);
                // A figure TMOP could not read is a dash with no unit after it, never 0 (rule 46).
                let (cpu_txt, cpu_unit) = r.cpu().text_unit(|c| format!("{:.1}", self.shown_cpu(c, logical)), "%");
                let mem_txt = r.memory().text(|m| format_bytes(m as f64));
                let disk_txt = r.disk().text(format_rate);
                // A process without a GPU reading (Linux: one TMOP could not read) is a dash, never 0.
                let (gpu_txt, gpu_unit) = r.gpu().text_unit(|g| format!("{g:.0}"), "%");
                let mem_range = self.proc.sel_mem.as_ref().map(|s| auto_range(s, s.max() * 0.02)).unwrap_or((0.0, 1.0));
                let cpu_hi = self.proc.sel_cpu.as_ref().map(|s| (s.max() * 1.25).max(2.0)).unwrap_or(2.0);
                let disk_hi = self.proc.sel_disk.as_ref().map(|s| s.max().max(64.0 * 1024.0)).unwrap_or(1.0);
                let gpu_hi = self.proc.sel_gpu.as_ref().map(|s| (s.max() * 1.25).max(5.0)).unwrap_or(5.0);
                let mut cells = vec![
                    ResColumn { label: "CPU", value: &cpu_txt, unit: &cpu_unit, series: self.proc.sel_cpu.as_ref(), color: fd.metric("cpu"), range: (0.0, cpu_hi) },
                    ResColumn { label: "Memory", value: split_unit(&mem_txt).0, unit: split_unit(&mem_txt).1, series: self.proc.sel_mem.as_ref(), color: fd.metric("memory"), range: mem_range },
                    ResColumn { label: "Disk", value: split_unit(&disk_txt).0, unit: split_unit(&disk_txt).1, series: self.proc.sel_disk.as_ref(), color: fd.metric("disk"), range: (0.0, disk_hi) },
                ];
                if gpu_col {
                    cells.push(ResColumn { label: "GPU", value: &gpu_txt, unit: &gpu_unit, series: self.proc.sel_gpu.as_ref(), color: fd.metric("gpu"), range: (0.0, gpu_hi) });
                }
                for (rc, ResColumn { label, value, unit, series, color, range }) in cols.iter().zip(cells) {
                    widgets::tracked_text(&p, rc.left_top(), Align2::LEFT_TOP, &label.to_uppercase(), theme::ui(11.0), pal.text_faint, 0.14);
                    let vr = p.text(pos2(rc.left(), rc.top() + 20.0), Align2::LEFT_TOP, value, theme::light(26.0), pal.text);
                    p.text(pos2(vr.right() + 3.0, vr.bottom() - 5.0), Align2::LEFT_BOTTOM, if unit.is_empty() { "" } else { unit }, theme::ui(14.0), pal.text_faint);
                    if let Some(s) = series {
                        widgets::sparkline_timed(&p, Rect::from_min_size(pos2(rc.left(), rc.top() + 58.0), vec2(rc.width(), 36.0)), &[(s, color, range)], 0.12, false, sel_clock);
                    }
                }

                // Connections.
                let net = Rect::from_min_size(pos2(main.left(), res.bottom() + 16.0), vec2(main_w, net_h));
                let inner = kit::section_card(&p, net, &pal, "Network connections", "");
                let link = p.text(pos2(net.right() - 22.0, net.top() + 14.0), Align2::RIGHT_TOP, "Network tab \u{2192}", theme::ui(13.0), st.info);
                let link_resp = ui.interact(link.expand(4.0), ui.scope_id().with("proc-net-link"), Sense::click());
                if link_resp.hovered() {
                    p.text(link.right_top(), Align2::RIGHT_TOP, "Network tab \u{2192}", theme::ui(13.0), theme::lighten(st.info, 0.25));
                }
                if link_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    go_network = true;
                }
                let xs = [inner.left(), inner.left() + inner.width() * 0.44, inner.left() + inner.width() * 0.58, inner.left() + inner.width() * 0.76];
                for (x, h) in xs.iter().zip(["Remote", "Port", "Protocol", "State"]) {
                    widgets::tracked_text(&p, pos2(*x, inner.top() + 2.0), Align2::LEFT_TOP, &h.to_uppercase(), theme::ui(11.0), pal.text_faint, 0.08);
                }
                if conns.is_empty() {
                    let text = if loading_conns { "Reading connection tables\u{2026}" } else { "No network connections" };
                    p.text(pos2(inner.left(), inner.top() + 30.0 + 17.0), Align2::LEFT_CENTER, text, theme::ui(13.0), pal.text_faint);
                }
                for (k, cn) in conns.iter().take(6).enumerate() {
                    let ry = inner.top() + 30.0 + k as f32 * 34.0;
                    p.line_segment([pos2(inner.left(), ry), pos2(inner.right(), ry)], Stroke::new(1.0_f32, pal.row_rule()));
                    let cy = ry + 17.0;
                    let (ip, port) = match cn.remote {
                        Some(a) if !a.is_unspecified() => (a, cn.remote_port),
                        _ => (cn.local, cn.local_port),
                    };
                    let clip = p.with_clip_rect(Rect::from_min_max(pos2(xs[0], ry), pos2(xs[1] - 8.0, ry + 34.0)));
                    clip.text(pos2(xs[0], cy), Align2::LEFT_CENTER, ip.to_string(), theme::mono(12.0), pal.text_table());
                    p.text(pos2(xs[1], cy), Align2::LEFT_CENTER, port.to_string(), theme::mono(12.0), pal.text_table());
                    p.text(pos2(xs[2], cy), Align2::LEFT_CENTER, proto_text(cn), theme::mono(12.0), pal.text_table());
                    let (color, dot) = if cn.is_established() {
                        (st.ok, Dot::Full)
                    } else if cn.is_listen() || cn.proto == Proto::Udp {
                        (pal.text_faint, Dot::Hollow)
                    } else {
                        (st.warn, Dot::Half)
                    };
                    widgets::status_text(&p, pos2(xs[3], cy), cn.state_name(), color, dot);
                }

                // Facts.
                let inner = kit::section_card(&p, aside, &pal, "About this process", "");
                let items: Vec<(String, String, bool, Option<Color32>)> = facts.iter().map(|f| (f.0.to_string(), f.1.clone(), f.2, f.3)).collect();
                let bottom = kit::kv_grid(&p, Rect::from_min_size(inner.min, vec2(inner.width(), kv_h + 1.0)), &pal, &items, 104.0, 28.0);
                if let (Some((name, key)), Some(row)) = (&parent, facts.iter().position(|f| f.0 == "Parent")) {
                    let label_w = widgets::text_width(&p, &format!("{name} ({})", r.parent_pid), theme::mono(12.0));
                    let hit = Rect::from_min_size(pos2(inner.left() + 104.0, inner.top() + row as f32 * 28.0), vec2(label_w, 28.0));
                    let resp = ui.interact(hit, ui.scope_id().with("proc-parent"), Sense::click());
                    if resp.hovered() {
                        let y = hit.center().y + 8.0;
                        p.line_segment([pos2(hit.left(), y), pos2(hit.right(), y)], Stroke::new(1.0_f32, st.info));
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        go_parent = Some(*key);
                    }
                }
                let top = bottom + 16.0;
                let _ = kit::code_box(ui, Rect::from_min_size(pos2(inner.left(), top), vec2(inner.width(), path_h)), &pal, "Path", &path_text);
                let _ = kit::code_box(ui, Rect::from_min_size(pos2(inner.left(), top + path_h + 14.0), vec2(inner.width(), cmd_h)), &pal, "Command line", &cmd_text);
            });
        });
        if go_network {
            self.proc.details_tab = 1;
        }
        if let Some(k) = go_parent {
            self.selected = Some(k);
        }
    }

    /// Rows of "About this process": label, text, mono, colour.
    fn facts(&self, r: &ProcessRow, group: &str, group_n: usize, parent: Option<&str>, logical: usize, st: &theme::Status) -> Vec<(&'static str, String, bool, Option<Color32>)> {
        let dash = || NONE_TEXT.to_string();
        let started = started_text(r.create_time, SystemTime::now());
        let kind = if r.has_window { "App" } else { "Background" };
        let ty = match r.user.as_deref() {
            Some(u) if !u.is_empty() => format!("{kind} \u{b7} runs as {u}"),
            _ => kind.to_string(),
        };
        let parent_text = match (r.parent_pid, parent) {
            (0, _) => dash(),
            (pid, Some(name)) => format!("{name} ({pid})"),
            (pid, None) => format!("({pid})"),
        };
        let caps = self.caps.proc;
        // Each figure a dash where TMOP could not read it (rule 46).
        let num = |v: Option<u32>| v.map_or_else(dash, |v| v.to_string());
        let threads = if caps.handles { format!("{} \u{b7} {} {}", num(r.threads), num(r.handles), process::handles_word()) } else { num(r.threads) };
        let mut facts = vec![
            ("App", format!("{group} \u{b7} {group_n} process{}", if group_n == 1 { "" } else { "es" }), false, None),
            ("Parent", parent_text, true, parent.map(|_| st.info)),
            ("Started", started, true, None),
            ("Type", ty, false, None),
            ("Priority", priority_text(r), false, None),
            ("Threads", threads, true, None),
            ("Status", r.status.label().to_string(), false, None),
            ("Architecture", if r.arch.is_empty() { dash() } else { r.arch.to_string() }, false, None),
            ("CPU", format!("{} \u{b7} {}", r.cpu().text(|c| format!("{:.1}%", self.shown_cpu(c, logical))), r.cpu_total().text(format_cpu_time)), true, None),
            ("Working set", format!("{} (peak {})", r.working().text(|v| format_bytes(v as f64)), r.peak_memory().text(|v| format_bytes(v as f64))), true, None),
            ("Commit", r.commit_size().text(|v| format_bytes(v as f64)), true, None),
            ("Page faults", r.faults().text(|v| v.to_string()), true, None),
            ("Session", r.session_id.to_string(), true, None),
        ];
        facts.retain(|f| (f.0 != "Architecture" || caps.arch) && (f.0 != "Session" || caps.session));
        facts
    }

    /// The Network tab: the process's connections in a table.
    fn network_tab(&mut self, ui: &mut egui::Ui, pal: &Palette, area: Rect, r: &ProcessRow, conns: &[Conn], loading: bool) {
        if conns.is_empty() {
            kit::empty_state(ui.painter(), area.shrink2(vec2(0.0, 40.0)), pal, if loading { "Reading connection tables\u{2026}" } else { "No network connections for this process" });
            return;
        }
        let st = theme::status(pal);
        let cols = [Col::text("Protocol", 100.0), Col::text("Local address", 250.0), Col::text("Remote address", 270.0), Col::text("State", 140.0), Col::text("Scope", 120.0)];
        let mut order: Vec<usize> = (0..conns.len()).collect();
        self.proc.conns_table.sort(conns, &mut order, |a, b, col| match col {
            0 => a.proto.cmp(&b.proto),
            1 => a.local.cmp(&b.local).then(a.local_port.cmp(&b.local_port)),
            2 => a.remote.cmp(&b.remote).then(a.remote_port.cmp(&b.remote_port)),
            3 => a.state_name().cmp(b.state_name()),
            _ => a.scope().cmp(b.scope()),
        });
        let key = |i: usize| format!("{:?}{}{}{}", conns[i].proto, conns[i].local_text(), conns[i].remote_text(), r.pid);
        let cell = |i: usize, col: usize| -> TableCell {
            let c = &conns[i];
            match col {
                0 => TableCell::new(proto_text(c)).dim(pal),
                1 => TableCell::new(c.local_text()).mono(),
                2 => TableCell::new(c.remote_text()).mono(),
                3 => {
                    let color = if c.is_established() {
                        st.ok
                    } else if c.is_listen() {
                        st.info
                    } else if c.proto == Proto::Udp {
                        theme::PURPLE
                    } else {
                        st.warn
                    };
                    TableCell::new(c.state_name()).dot(color)
                }
                _ => {
                    let s = c.scope();
                    TableCell::new(s).color(if s == "Internet" { st.info } else { pal.text_dim })
                }
            }
        };
        let icons = &mut self.icons;
        table::show(ui, area, "proc-conn-table", pal, &cols, &order, &mut self.proc.conns_table, &key, &cell, icons);
    }

    /// Whether the column is offered at all: the backend fills it, and for "Power (est.)" the CPU
    /// package power has been read (#226; no column of dashes where there is none).
    pub fn column_offered(&self, c: Column) -> bool {
        column_offered(c, &self.caps.proc, self.proc.power_known)
    }

    pub fn column_visible(&self, c: Column) -> bool {
        if c == Column::Name {
            return true;
        }
        if !self.column_offered(c) {
            return false;
        }
        let hidden = &self.settings.window.process_table_hidden_columns;
        if default_hidden(c) {
            hidden.contains(&format!("+{}", c.id()))
        } else {
            !hidden.iter().any(|h| h == c.id())
        }
    }

    /// Keeps `order` as the column order of the table (empty: the default order).
    fn set_column_order(&mut self, ctx: &egui::Context, order: Vec<String>) {
        self.settings.window.process_table_column_order = order;
        self.settings_dirty = true;
        table::request_relayout(ctx, proc_table_id(), Vec::new());
    }

    /// Default-hidden columns are enabled with a `+id` entry (design choice).
    pub fn set_column_visible(&mut self, c: Column, visible: bool) {
        let hidden = &mut self.settings.window.process_table_hidden_columns;
        let id = c.id().to_string();
        let plus = format!("+{id}");
        hidden.retain(|h| *h != id && *h != plus);
        if default_hidden(c) && visible {
            hidden.push(plus);
        } else if !default_hidden(c) && !visible {
            hidden.push(id);
        }
        self.settings_dirty = true;
    }
}

/// One column of the Resources card in the details view.
struct ResColumn<'a> {
    label: &'static str,
    value: &'a str,
    unit: &'a str,
    series: Option<&'a Series>,
    color: Color32,
    range: (f32, f32),
}

/// "TCP", "UDPv6", ...
fn proto_text(c: &Conn) -> &'static str {
    match (c.proto, c.local.is_ipv6()) {
        (Proto::Tcp, false) => "TCP",
        (Proto::Tcp, true) => "TCPv6",
        (Proto::Udp, false) => "UDP",
        (Proto::Udp, true) => "UDPv6",
    }
}

/// The app a process belongs to (its group in *Group by app*: the windowed ancestor, or the top of
/// its group) and how many processes it has.
fn app_group(rows: &[ProcessRow], by_pid: &HashMap<u32, usize>, i: usize) -> (String, usize) {
    let mut root = i;
    for _ in 0..32 {
        match pgroup::group_parent(OS, rows, by_pid, root) {
            Some(p) => root = p,
            None => break,
        }
    }
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    for k in 0..rows.len() {
        if let Some(p) = pgroup::group_parent(OS, rows, by_pid, k) {
            children.entry(p).or_default().push(k);
        }
    }
    let mut members = Vec::new();
    members_of(root, &children, &mut members, 0);
    (app_label(&rows[root]), members.len())
}

/// Priority class of a process, else its number.
fn priority_text(r: &ProcessRow) -> String {
    Priority::from_row(r).map(|p| p.label().to_string()).unwrap_or_else(|| r.base_priority.to_string())
}

const FILETIME_UNIX: i64 = 116_444_736_000_000_000;

/// "5 min ago", "5 h 02 m ago", "3 d 4 h ago".
fn ago_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s ago"),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h {:02} m ago", secs / 3600, secs % 3600 / 60),
        _ => format!("{} d {} h ago", secs / 86_400, secs % 86_400 / 3600),
    }
}

/// "Today 09:14 \u{b7} 5 h 02 m ago" from a creation FILETIME (a dash when unknown).
fn started_text(create_time: i64, now: SystemTime) -> String {
    let dash = || NONE_TEXT.to_string();
    let Some(ticks) = create_time.checked_sub(FILETIME_UNIX).filter(|t| *t > 0) else { return dash() };
    let Some(started) = UNIX_EPOCH.checked_add(Duration::from_nanos((ticks as u64).saturating_mul(100))) else { return dash() };
    let stamp = crate::pro::diskspace::local_stamp(started);
    if stamp.len() < 16 || !stamp.is_char_boundary(10) {
        return dash();
    }
    let (date, time) = stamp.split_at(10);
    let day_of = |t: SystemTime| crate::pro::diskspace::local_stamp(t).get(..10).map(str::to_string);
    let day = if day_of(now).as_deref() == Some(date) {
        "Today".to_string()
    } else if now.checked_sub(Duration::from_secs(86_400)).and_then(day_of).as_deref() == Some(date) {
        "Yesterday".to_string()
    } else {
        date.to_string()
    };
    match now.duration_since(started) {
        Ok(d) => format!("{day} {} \u{b7} {}", time.trim(), ago_text(d.as_secs())),
        Err(_) => format!("{day} {}", time.trim()),
    }
}

/// A column of the process table: a data column or a trend column next to CPU / Memory.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PCol {
    Data(Column),
    CpuTrend,
    MemTrend,
}

impl PCol {
    fn id(self) -> &'static str {
        match self {
            PCol::Data(c) => c.id(),
            PCol::CpuTrend => "cpuTrend",
            PCol::MemTrend => "memoryTrend",
        }
    }
    /// The data column a click on the header sorts by.
    fn base(self) -> Column {
        match self {
            PCol::Data(c) => c,
            PCol::CpuTrend => Column::Cpu,
            PCol::MemTrend => Column::Memory,
        }
    }
    fn is_trend(self) -> bool {
        !matches!(self, PCol::Data(_))
    }
    fn right(self) -> bool {
        matches!(self, PCol::Data(c) if c.numeric() && c != Column::Pid)
    }
    fn title(self, span: &str) -> String {
        match self {
            PCol::Data(c) => c.title().to_string(),
            PCol::CpuTrend => format!("CPU \u{b7} {span}"),
            PCol::MemTrend => format!("Mem \u{b7} {span}"),
        }
    }
    fn width(self, saved: &std::collections::BTreeMap<String, u32>) -> f32 {
        match self {
            PCol::CpuTrend | PCol::MemTrend => SPARK_W + 20.0,
            PCol::Data(c) => saved.get(c.id()).map(|w| *w as f32).unwrap_or(match c {
                Column::Name => 300.0,
                Column::Pid => 64.0,
                Column::Status => 140.0,
                Column::User => 130.0,
                Column::Cpu | Column::Gpu => 80.0,
                Column::Memory | Column::Disk | Column::DiskRead | Column::DiskWrite => 100.0,
                Column::Description => 260.0,
                Column::Path | Column::CommandLine => 320.0,
                _ => c.default_width().max(80.0),
            }),
        }
    }
}

#[derive(Clone, Copy)]
struct CellCtx<'a> {
    max_mem: f32,
    max_io: f32,
    selected: bool,
    depth: usize,
    kids: usize,
    open: bool,
    /// Processes in the group (1 for a plain row).
    size: usize,
    agg: Option<Agg>,
    logical: usize,
    per_core: bool,
    trend: Option<(&'a Series, &'a Series)>,
    /// When the trend samples were taken ([`ProcState::spark_times`]).
    clock: Option<Clock<'a>>,
    mem_color: Color32,
    st: theme::Status,
    /// The network counters do not run ([`process::netio::state`]): the Network column shows no figure.
    net_off: bool,
    /// A row of the tree view: indented by `depth`, drawn as a full row at every depth.
    tree: bool,
    /// Tree view while filtering: an ancestor that does not match itself, drawn faint.
    dim: bool,
    /// A new or exited process: the row is tinted ([`mark_tint`]).
    mark: Option<Mark>,
    /// An exited process still listed: its Status reads "Exited".
    exited: bool,
}

/// Draws one cell. Returns true when the tree chevron was clicked. `first` / `filler` tell the
/// selection frame which edges to close.
#[allow(clippy::too_many_arguments)]
fn cell_ui(ui: &mut egui::Ui, r: &ProcessRow, pc: PCol, pal: &Palette, cx: CellCtx<'_>, icons: &mut IconCache, first: bool, filler: bool) -> bool {
    let rect = ui.max_rect();
    let a = cx.agg.unwrap_or_else(|| Agg::own(r));
    let c = pc.base();
    // Heat-map intensity for the activity columns.
    let heat = if filler || pc.is_trend() {
        0.0
    } else {
        match c {
            // From the known part; no reading is no heat (rule 46).
            Column::Cpu => (a.cpu.bar() / 8.0).clamp(0.0, 1.0),
            Column::Memory => (a.mem.bar() / cx.max_mem).clamp(0.0, 1.0).sqrt() * 0.8,
            Column::DiskRead => (a.read.bar() / cx.max_io).clamp(0.0, 1.0).sqrt(),
            Column::DiskWrite => (a.write.bar() / cx.max_io).clamp(0.0, 1.0).sqrt(),
            Column::Disk => (a.disk().bar() / (2.0 * cx.max_io)).clamp(0.0, 1.0).sqrt(),
            Column::Network if !cx.net_off => (a.net.bar() / NET_HOT).clamp(0.0, 1.0).sqrt(),
            Column::Gpu => (a.gpu.bar() / 15.0).clamp(0.0, 1.0),
            Column::Power => (a.power.bar() / POWER_HOT).clamp(0.0, 1.0).sqrt(),
            _ => 0.0,
        }
    };
    {
        let p = ui.painter();
        if cx.selected {
            p.rect_filled(rect, 0.0, pal.selected_row());
            let s = Stroke::new(1.0_f32, pal.accent);
            p.line_segment([pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5)], s);
            p.line_segment([pos2(rect.left(), rect.bottom() - 0.5), pos2(rect.right(), rect.bottom() - 0.5)], s);
            if first {
                p.line_segment([pos2(rect.left() + 0.5, rect.top()), pos2(rect.left() + 0.5, rect.bottom())], s);
            }
            if filler {
                p.line_segment([pos2(rect.right() - 0.5, rect.top()), pos2(rect.right() - 0.5, rect.bottom())], s);
            }
        } else {
            if cx.depth > 0 && !cx.tree {
                p.rect_filled(rect, 0.0, with_alpha(pal.text, 0.025));
            } else {
                p.line_segment([pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5)], Stroke::new(1.0_f32, pal.row_rule()));
            }
            if heat > 0.03 {
                p.rect_filled(rect, 0.0, with_alpha(pal.accent, heat * 0.18));
            }
        }
        if let Some(m) = cx.mark {
            p.rect_filled(rect, 0.0, mark_tint(m, &cx.st));
        }
    }
    if filler {
        return false;
    }
    // A nested row of an app group (tree rows are full rows at every depth).
    let child = cx.depth > 0 && !cx.tree;
    let mono = c.numeric() && !pc.is_trend();
    let font = if mono { theme::mono(12.0) } else { theme::ui(13.0) };
    let dimmed = matches!(c, Column::User | Column::Priority | Column::Architecture | Column::CommandLine | Column::Path | Column::Description);
    let base = if c == Column::Pid {
        pal.text_faint
    } else if dimmed {
        if child {
            pal.text_faint
        } else {
            pal.text_dim
        }
    } else if mono {
        pal.text_table()
    } else {
        pal.text
    };
    let hot = match c {
        Column::Cpu => a.cpu.bar() >= 10.0,
        Column::Memory => a.mem.bar() >= (1u64 << 30) as f32,
        Column::DiskRead => a.read.bar() >= 10.0 * 1048576.0,
        Column::DiskWrite => a.write.bar() >= 10.0 * 1048576.0,
        Column::Disk => a.disk().bar() >= 10.0 * 1048576.0,
        Column::Network => !cx.net_off && a.net.bar() >= NET_HOT,
        Column::Gpu => a.gpu.bar() >= 20.0,
        Column::Power => a.power.bar() >= POWER_HOT,
        _ => false,
    };
    let color = if cx.dim {
        pal.text_faint
    } else if hot {
        cx.st.yellow
    } else {
        base
    };
    let cy = rect.center().y;
    let mut toggled = false;
    match pc {
        PCol::CpuTrend | PCol::MemTrend => {
            let area = Rect::from_min_size(pos2(rect.left() + 10.0, cy - SPARK_H / 2.0), vec2(SPARK_W, SPARK_H));
            let p = ui.painter().with_clip_rect(rect);
            if r.status == Status::Suspended {
                p.extend(egui::Shape::dashed_line(&[pos2(area.left(), cy), pos2(area.right(), cy)], Stroke::new(1.2_f32, pal.raise(0.3)), 3.0, 3.0));
            } else if let Some((cpu_s, mem_s)) = cx.trend {
                let fill = if child { 0.0 } else { 0.16 };
                if pc == PCol::CpuTrend {
                    let color = if r.status == Status::NotResponding { cx.st.danger } else { pal.accent };
                    widgets::sparkline_timed(&p, area, &[(cpu_s, color, (0.0, (cpu_s.max() * 1.2).max(2.0)))], fill, false, cx.clock);
                } else {
                    widgets::sparkline_timed(&p, area, &[(mem_s, cx.mem_color, auto_range(mem_s, mem_s.max() * 0.02))], fill, false, cx.clock);
                }
            }
        }
        PCol::Data(Column::Name) => {
            let (icon_x, name_x);
            if cx.tree {
                // Chevron, icon and name move right by a step per level, up to a cap.
                let x0 = rect.left() + cx.depth.min(TREE_MAX_INDENT) as f32 * TREE_STEP;
                if cx.kids > 0 {
                    toggled = chevron(ui, r, pal, pos2(x0 + 16.0, cy), cx.open);
                }
                icon_x = Some(x0 + 28.0);
                name_x = x0 + 60.0;
            } else if child {
                let x = rect.left() + 56.0 + (cx.depth - 1) as f32 * 16.0;
                if cx.kids > 0 {
                    toggled = chevron(ui, r, pal, pos2(x + 2.0, cy), cx.open);
                    name_x = x + 18.0;
                } else {
                    name_x = x;
                }
                icon_x = None;
            } else {
                if cx.kids > 0 {
                    toggled = chevron(ui, r, pal, pos2(rect.left() + 16.0, cy), cx.open);
                }
                icon_x = Some(rect.left() + 28.0);
                name_x = rect.left() + 60.0;
            }
            let p = ui.painter().clone();
            if let Some(ix) = icon_x {
                let tex = icons.for_process(r.pid, r.path.as_deref());
                widgets::icon_box(&p, Rect::from_min_size(pos2(ix, cy - 12.0), vec2(24.0, 24.0)), pal, tex, r.name.chars().next().unwrap_or('?'));
            }
            let windows = !child && process::is_os_process(r);
            let count = (cx.size > 1).then(|| cx.size.to_string());
            let eco = r.efficiency;
            let tail_w = count.as_ref().map(|c| widgets::text_width(&p, c, theme::mono(11.0)) + 8.0).unwrap_or(0.0) + if windows { widgets::badge_width(&p, process::os_badge()) + 8.0 } else { 0.0 } + if eco { 30.0 } else { 0.0 };
            let (nf, nc) = if child {
                (theme::ui(13.0), pal.text_dim)
            } else if cx.dim {
                (theme::ui(13.0), pal.text_faint)
            } else if cx.tree && cx.depth > 0 {
                (theme::ui(13.0), pal.text)
            } else {
                (theme::semibold(13.0), pal.text)
            };
            let nr = widgets::text_fit(&p, pos2(name_x, cy), Align2::LEFT_CENTER, &r.name, nf, nc, rect.right() - name_x - 10.0 - tail_w);
            let mut x = nr.right() + 8.0;
            if let Some(c) = count {
                let tr = p.text(pos2(x, cy), Align2::LEFT_CENTER, &c, theme::mono(11.0), pal.text_faint);
                x = tr.right() + 8.0;
            }
            if windows {
                let br = widgets::badge(&p.with_clip_rect(rect), pos2(x, cy), process::os_badge(), pal);
                x = br.right() + 8.0;
            }
            if eco {
                p.with_clip_rect(rect).text(pos2(x, cy), Align2::LEFT_CENTER, "eco", theme::ui(11.0), pal.text_faint);
            }
        }
        PCol::Data(Column::Pid) => {
            let text = cell_text(r, Column::Pid, &cx);
            ui.painter().text(pos2(rect.left() + 10.0, cy), Align2::LEFT_CENTER, text, font, color);
        }
        PCol::Data(Column::Status) if cx.exited => {
            ui.painter().with_clip_rect(rect).text(pos2(rect.left() + 10.0, cy), Align2::LEFT_CENTER, "Exited", theme::ui(13.0), cx.st.danger_text);
        }
        PCol::Data(Column::Status) => {
            let p = ui.painter().with_clip_rect(rect);
            match r.status {
                Status::Running => {
                    p.text(pos2(rect.left() + 10.0, cy), Align2::LEFT_CENTER, r.status.label(), theme::ui(13.0), if child { pal.text_faint } else { pal.text_dim });
                }
                Status::NotResponding => {
                    widgets::chip(&p, pos2(rect.left() + 8.0, cy), r.status.label(), cx.st.danger_text, Some(Icon::Octagon));
                }
                Status::Suspended => {
                    widgets::draw_icon(&p, Rect::from_center_size(pos2(rect.left() + 17.0, cy), vec2(12.0, 12.0)), Icon::Pause, pal.text_faint);
                    p.text(pos2(rect.left() + 29.0, cy), Align2::LEFT_CENTER, r.status.label(), theme::ui(13.0), pal.text_faint);
                }
            }
        }
        PCol::Data(c) => {
            let text = cell_text(r, c, &cx);
            // A dash is quieter than a figure: the table reads no noisier for it.
            let color = if text == NONE_TEXT && !cx.selected { pal.text_faint } else { color };
            let p = ui.painter();
            if pc.right() {
                p.with_clip_rect(rect).text(pos2(rect.right() - 10.0, cy), Align2::RIGHT_CENTER, &text, font, color);
            } else {
                widgets::text_fit(p, pos2(rect.left() + 10.0, cy), Align2::LEFT_CENTER, &text, font, color, rect.width() - 16.0);
            }
        }
    }
    toggled
}

/// The text of the cell of `r` in the column `c`, as the table shows it: the totals of a
/// collapsed group in the activity columns (after "≥ " when some member has no reading, rule 47),
/// "\u{2014}" for a figure without a reading (rule 46), for the PID of a collapsed group and for
/// the network figure while the counters do not run. A collapsed node of the tree view has no
/// totals and shows its own figures and PID.
fn cell_text(r: &ProcessRow, c: Column, cx: &CellCtx<'_>) -> String {
    let a = cx.agg.unwrap_or_else(|| Agg::own(r));
    let per_core = if cx.per_core { cx.logical.max(1) as f64 } else { 1.0 };
    match c {
        Column::Pid if cx.agg.is_some() && cx.kids > 0 && !cx.open => NONE_TEXT.to_string(),
        Column::Cpu => a.cpu.text(|v| format!("{:.1}%", v * per_core)),
        Column::Memory => a.mem.text(format_bytes),
        Column::DiskRead => a.read.text(format_rate),
        Column::DiskWrite => a.write.text(format_rate),
        Column::Disk => a.disk().text(format_rate),
        // No figure while the counters do not run (not elevated); the header says why.
        Column::Network if cx.net_off => NONE_TEXT.to_string(),
        Column::Network => a.net.text(format_rate),
        Column::Gpu => a.gpu.text(|g| format!("{g:.1}%")),
        Column::Power => a.power.text(|w| process::power::format_watts(Some(w as f32))),
        _ => cell(r, c),
    }
}

/// The table as CSV text: the data columns in `cols` (the trend columns only draw), a line per
/// process row as listed in `entries` (group headings and "+ n more" lines are not data, and
/// children of a collapsed group or tree node are not listed in the first place). Names carry no
/// indentation. Only live processes are exported: the rows from index `live` on (exited processes
/// still listed for a moment) are left out.
#[allow(clippy::too_many_arguments)]
fn csv_of(rows: &[ProcessRow], live: usize, entries: &[Entry], agg: &HashMap<usize, Agg>, cols: &[PCol], per_core: bool, logical: usize, net_off: bool, span: &str) -> String {
    let data: Vec<Column> = cols.iter().filter_map(|c| if let PCol::Data(c) = c { Some(*c) } else { None }).collect();
    let header: Vec<String> = cols.iter().filter(|c| !c.is_trend()).map(|c| c.title(span)).collect();
    let mut lines = Vec::new();
    for e in entries {
        if let Entry::Row { idx, depth, kids, open } = e {
            if *idx >= live {
                continue;
            }
            let cx = CellCtx { max_mem: 1.0, max_io: 1.0, selected: false, depth: *depth, kids: *kids, open: *open, size: 1, agg: agg.get(idx).copied(), logical, per_core, trend: None, clock: None, mem_color: Color32::TRANSPARENT, st: theme::status(&theme::DARK), net_off, tree: false, dim: false, mark: None, exited: false };
            // No reading is an empty cell (rule 46), as the PID of a collapsed group.
            lines.push(data.iter().map(|c| Some(cell_text(&rows[*idx], *c, &cx)).filter(|t| t != NONE_TEXT).unwrap_or_default()).collect());
        }
    }
    super::csv::document(&header, &lines)
}

/// Expand / collapse arrow of a group row; true when clicked.
fn chevron(ui: &mut egui::Ui, r: &ProcessRow, pal: &Palette, center: egui::Pos2, open: bool) -> bool {
    let hit = Rect::from_center_size(center, vec2(22.0, 26.0));
    let resp = ui.interact(hit, ui.scope_id().with(("chev", r.pid, r.create_time)), Sense::click());
    let color = if resp.hovered() { pal.text } else { pal.text_faint };
    widgets::draw_icon(ui.painter(), Rect::from_center_size(center, vec2(12.0, 12.0)), if open { Icon::ChevronDown } else { Icon::ChevronRight }, color);
    resp.clicked()
}

/// Why a process's figures are dashes, said once in its details (#243, rule 46): another
/// account's process TMOP may not read all of without root. Empty for a process read in full; a
/// rate of the first sample is not a reason (the counters it checks are no rates).
fn unread_note(r: &ProcessRow) -> &'static str {
    let unread = r.cpu_total().value().is_none() || r.memory().value().is_none() || r.handle_count().value().is_none();
    match (unread, OS) {
        (false, _) => "",
        (true, Os::Windows) => "Some figures need administrator rights",
        (true, _) => "Some figures need root to read",
    }
}

pub fn cell(r: &ProcessRow, c: Column) -> String {
    let denied = || if r.pid <= 4 { String::new() } else { "Access denied".to_string() };
    match c {
        Column::Name => r.name.clone(),
        Column::Pid => r.pid.to_string(),
        Column::Status => r.status.label().into(),
        Column::User => r.user.clone().unwrap_or_else(denied),
        // A figure TMOP could not read is a dash (rule 46).
        Column::Cpu => r.cpu().text(|v| format!("{v:.1}%")),
        Column::Memory => r.memory().text(|v| format_bytes(v as f64)),
        Column::DiskRead => r.disk_read().text(format_rate),
        Column::DiskWrite => r.disk_write().text(format_rate),
        Column::Disk => r.disk().text(format_rate),
        Column::Network => r.net().text(format_rate),
        Column::Gpu => r.gpu().text(|g| format!("{g:.1}%")),
        Column::Power => process::power::format_watts(r.power_w),
        Column::PeakMemory => r.peak_memory().text(|v| format_bytes(v as f64)),
        Column::PageFaults => r.faults().text(|v| v.to_string()),
        Column::Architecture => r.arch.to_string(),
        Column::CommandLine => r.command_line.clone().unwrap_or_else(denied),
        Column::Description => r.description.clone().unwrap_or_default(),
        Column::Threads => r.thread_count().text(|v| v.to_string()),
        Column::Handles => r.handle_count().text(|v| v.to_string()),
        Column::Session => r.session_id.to_string(),
        Column::Priority => r.base_priority.to_string(),
        Column::ParentPid => r.parent_pid.to_string(),
        Column::CpuTime => r.cpu_total().text(format_cpu_time),
        Column::Commit => r.commit_size().text(|v| format_bytes(v as f64)),
        Column::Path => r.path.clone().unwrap_or_else(denied),
    }
}

/// What a context-menu entry asks for.
enum MenuPick {
    Do(Action),
    Details,
    /// The "Set affinity" dialog for this process.
    Affinity,
    /// A web search for the process name.
    Search,
    /// The Services page, showing the services of this process.
    Services,
    /// A memory dump of this process.
    Dump,
}

/// What the context menu knows about the services of the system.
#[derive(Clone, Copy)]
enum Svc<'a> {
    /// No Services page here: no "Go to services".
    Off,
    /// The list of services is not read yet: the entry is shown disabled.
    Unknown,
    /// The pids that host a service.
    Pids(&'a [u32]),
}

/// The context menu of an exited process still listed: what it was, and nothing to pick (no
/// action, no details). Returns nothing by design.
fn exited_menu(ui: &mut egui::Ui, r: &ProcessRow) {
    kit::menu_header(ui, &format!("{} \u{b7} PID {}", r.name, r.pid));
    ui.add_enabled_ui(false, |ui| {
        kit::menu_item(ui, "Exited \u{b7} no actions", None, false);
    });
}

/// The context menu of a process; `caps` leaves out what the backend cannot do.
fn action_menu(ui: &mut egui::Ui, r: &ProcessRow, caps: &process::ProcCaps, svc: Svc<'_>) -> Option<MenuPick> {
    let mut out = None;
    kit::menu_header(ui, &format!("{} \u{b7} PID {}", r.name, r.pid));
    if kit::menu_item(ui, "End task", Some("Del"), false) {
        out = Some(MenuPick::Do(Action::EndTask));
    }
    if kit::menu_item(ui, "End task tree\u{2026}", Some("\u{21e7} Del"), true) {
        out = Some(MenuPick::Do(Action::EndTree));
    }
    if caps.suspend {
        let (label, action) = if r.status == Status::Suspended { ("Resume", Action::Resume) } else { ("Suspend", Action::Suspend) };
        if kit::menu_item(ui, label, None, false) {
            out = Some(MenuPick::Do(action));
        }
    }
    let eff_off = format!("{}: turn off", process::efficiency_word());
    if caps.efficiency && kit::menu_item(ui, if r.efficiency { &eff_off } else { process::efficiency_word() }, None, false) {
        out = Some(MenuPick::Do(Action::Efficiency(!r.efficiency)));
    }
    ui.separator();
    ui.menu_button(RichText::new("Set priority").font(theme::ui(13.0)), |ui| {
        for p in Priority::ALL.into_iter().filter(|p| Action::SetPriority(*p).supported(caps)) {
            if kit::menu_item(ui, p.label(), None, false) {
                out = Some(MenuPick::Do(Action::SetPriority(p)));
            }
        }
    });
    if caps.affinity && kit::menu_item(ui, "Set affinity\u{2026}", None, false) {
        out = Some(MenuPick::Affinity);
    }
    if caps.signals {
        ui.menu_button(RichText::new("Send signal").font(theme::ui(13.0)), |ui| {
            for s in process::Signal::ALL {
                if kit::menu_item(ui, &s.label(), None, false) {
                    out = Some(MenuPick::Do(Action::Signal(s)));
                }
            }
        });
    }
    ui.separator();
    if kit::menu_item(ui, "View details", Some("Enter"), false) {
        out = Some(MenuPick::Details);
    }
    if ui.add_enabled_ui(r.path.is_some(), |ui| kit::menu_item(ui, "Open file location", None, false)).inner {
        out = Some(MenuPick::Do(Action::OpenFileLocation));
    }
    if caps.properties && ui.add_enabled_ui(r.path.is_some(), |ui| kit::menu_item(ui, "Properties", None, false)).inner {
        out = Some(MenuPick::Do(Action::Properties));
    }
    if kit::menu_item(ui, "Search online", None, false) {
        out = Some(MenuPick::Search);
    }
    let hosts = match svc {
        Svc::Off => None,
        Svc::Unknown => Some(false),
        Svc::Pids(p) => process::hosts_services(p.iter().copied(), r.pid).then_some(true),
    };
    if let Some(hosts) = hosts {
        if ui.add_enabled_ui(hosts, |ui| kit::menu_item(ui, "Go to services", None, false)).inner {
            out = Some(MenuPick::Services);
        }
    }
    if caps.dump && ui.add_enabled_ui(r.pid != 0 && r.pid != std::process::id(), |ui| kit::menu_item(ui, "Create dump file", None, false)).inner {
        out = Some(MenuPick::Dump);
    }
    ui.menu_button(RichText::new("Copy").font(theme::ui(13.0)), |ui| {
        let copy = |ui: &mut egui::Ui, label: &str, text: String| {
            if kit::menu_item(ui, label, None, false) {
                ui.ctx().copy_text(text);
            }
        };
        copy(ui, "PID", r.pid.to_string());
        if let Some(p) = &r.path {
            copy(ui, "Path", p.clone());
        }
        if let Some(c) = &r.command_line {
            copy(ui, "Command line", c.clone());
        }
        copy(ui, "Name", r.name.clone());
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, ppid: u32, ct: i64, name: &str) -> ProcessRow {
        // A process read in full that uses nothing (the figures 0, not "no reading").
        ProcessRow { pid, parent_pid: ppid, create_time: ct, name: name.into(), cpu_pct: Some(0.0), private_working_set: Some(0), read_bps: Some(0.0), write_bps: Some(0.0), io_bps: Some(0.0), ..Default::default() }
    }

    /// The details say once why another account's process shows dashes; a process read in full,
    /// the first sample's missing rates and the System Idle Process's missing share say nothing.
    #[test]
    fn the_details_say_why_figures_are_missing() {
        let full = ProcessRow { cpu_time: Some(1), handles: Some(3), ..row(10, 1, 1, "a") };
        assert_eq!(unread_note(&full), "");
        assert_eq!(unread_note(&ProcessRow { cpu_pct: None, io_bps: None, read_bps: None, ..full.clone() }), "");
        let other = ProcessRow { handles: None, ..full.clone() };
        assert!(unread_note(&other).starts_with("Some figures need"));
        assert!(unread_note(&ProcessRow { pid: 50, name: "launchd".into(), ..Default::default() }).starts_with("Some figures need"));
    }

    /// The CSV of the Processes table lists the data columns in the order shown (no trends), a
    /// line per listed process (no group headings), with the totals of a collapsed group.
    #[test]
    fn csv_lists_the_rows_as_shown() {
        let mut a = row(10, 1, 1, "=evil.exe");
        a.cpu_pct = Some(12.3);
        let b = row(11, 10, 2, "child, one");
        let rows = vec![a, b];
        let entries = vec![Entry::Group("Apps", 1), Entry::Row { idx: 0, depth: 0, kids: 1, open: false }, Entry::More { key: (10, 1), n: 3 }];
        let agg: HashMap<usize, Agg> = HashMap::from([(0, Agg { cpu: Total::of(Some(20.0)), mem: Total::of(Some((3 << 20) as f64)), ..Default::default() })]);
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Cpu), PCol::CpuTrend, PCol::Data(Column::Pid), PCol::Data(Column::Memory)];
        // The PID of a collapsed group is not a figure: an empty cell, as no reading is.
        assert_eq!(csv_of(&rows, rows.len(), &entries, &agg, &cols, false, 4, false, "60 s"), format!("Name,CPU,PID,Memory\r\n'=evil.exe,20.0%,,{}\r\n", format_bytes((3 << 20) as f64)));
        // An open group lists its own figures and PID, and a child its name quoted.
        let entries = vec![Entry::Row { idx: 1, depth: 1, kids: 0, open: false }];
        assert_eq!(csv_of(&rows, rows.len(), &entries, &HashMap::new(), &cols[..2], true, 4, false, ""), "Name,CPU\r\n\"child, one\",0.0%\r\n");
    }

    /// A small tree: init > shell > (cargo > rustc, vim), and a lone root.
    fn tree_sample() -> Vec<ProcessRow> {
        let mut rows = vec![row(1, 0, 1, "init"), row(2, 1, 2, "shell"), row(3, 2, 3, "cargo"), row(4, 3, 4, "rustc"), row(5, 2, 5, "vim"), row(9, 0, 1, "lone")];
        rows[2].cpu_pct = Some(2.5);
        rows[3].cpu_pct = Some(40.0);
        rows
    }

    /// The table model's key for [`tree_sample`]: grouped by app, by CPU, nothing open.
    fn model_key() -> ModelKey {
        ModelKey { seq: 7, live_n: 6, exited: Vec::new(), filter: String::new(), show_self: false, sort: (Column::Cpu, true), tree_on: true, tree_view: false, view: 0, expanded: HashSet::new(), show_all: HashSet::new(), collapsed: HashSet::new() }
    }

    type KeyChange = (&'static str, fn(&mut ModelKey));

    /// One change of each input of the table model (#194).
    const KEY_CHANGES: [KeyChange; 13] = [
        ("new sample", |k| k.seq += 1),
        ("a live row less", |k| k.live_n -= 1),
        ("an exited process still listed", |k| k.exited.push((4, 4))),
        ("search text", |k| k.filter = "vim".into()),
        ("show TMOP itself", |k| k.show_self = true),
        ("sort column", |k| k.sort.0 = Column::Name),
        ("sort direction", |k| k.sort.1 = false),
        ("group by app off", |k| k.tree_on = false),
        ("tree view", |k| k.tree_view = true),
        ("tab", |k| k.view = 2),
        ("a group opened", |k| {
            k.expanded.insert((2, 2));
        }),
        ("all members of a group shown", |k| {
            k.show_all.insert((2, 2));
        }),
        ("a tree node closed", |k| {
            k.collapsed.insert((3, 3));
        }),
    ];

    /// Every input of the table model is part of its key, so a change of any of them rebuilds it.
    #[test]
    fn the_model_key_changes_with_each_input() {
        let base = model_key();
        assert_eq!(base.clone(), base);
        for (what, change) in KEY_CHANGES {
            let mut k = base.clone();
            change(&mut k);
            assert_ne!(k, base, "{what}");
        }
    }

    /// The model is built once per key: the same key returns the kept one, any change of the key
    /// builds a new one, and that equals a model built from scratch.
    #[test]
    fn the_model_is_rebuilt_exactly_when_its_key_changes() {
        let rows = tree_sample();
        let builds = std::cell::Cell::new(0);
        let get = |cache: &mut Option<(ModelKey, std::sync::Arc<Model>)>, k: ModelKey| {
            cached_model(cache, k, |k| {
                builds.set(builds.get() + 1);
                build_model(&rows, k)
            })
        };
        let mut cache = None;
        let first = get(&mut cache, model_key());
        let again = get(&mut cache, model_key());
        assert!(std::sync::Arc::ptr_eq(&first, &again));
        assert_eq!(builds.get(), 1);
        for (n, (what, change)) in KEY_CHANGES.into_iter().enumerate() {
            let mut k = model_key();
            change(&mut k);
            let m = get(&mut cache, k.clone());
            assert_eq!(builds.get(), n + 2, "{what}");
            assert_eq!(m.built.entries, build_model(&rows, &k).built.entries, "{what}");
            assert_eq!(m.counts, build_model(&rows, &k).counts, "{what}");
        }
    }

    /// What the key's inputs do to the rows: the search keeps only the matches, the sort
    /// direction reverses the order, and an exited row is listed but not counted.
    #[test]
    fn the_model_follows_search_sort_and_exited_rows() {
        let mut rows = tree_sample();
        let k = ModelKey { tree_on: false, ..model_key() };
        let names = |m: &Model, rows: &[ProcessRow]| -> Vec<String> {
            m.built.entries.iter().filter_map(|e| if let Entry::Row { idx, .. } = e { Some(rows[*idx].name.clone()) } else { None }).collect()
        };
        let m = build_model(&rows, &ModelKey { filter: "vim".into(), ..k.clone() });
        assert_eq!(names(&m, &rows), ["vim"]);
        let down = names(&build_model(&rows, &k), &rows);
        let up = names(&build_model(&rows, &ModelKey { sort: (Column::Cpu, false), ..k.clone() }), &rows);
        assert_eq!(down.first().map(String::as_str), Some("rustc"));
        assert_eq!(up.last().map(String::as_str), Some("rustc"));
        rows.push(row(42, 0, 42, "gone"));
        let with_ghost = build_model(&rows, &ModelKey { exited: vec![(42, 42)], ..k.clone() });
        assert!(names(&with_ghost, &rows).contains(&"gone".to_string()));
        assert_eq!(with_ghost.counts[0], build_model(&rows[..6], &k).counts[0]);
    }

    fn tree_of_sample(rows: &[ProcessRow], collapsed: &HashSet<(u32, i64)>) -> Vec<TreeRow> {
        ptree::build(rows, &(0..rows.len()).collect::<Vec<_>>(), None, (Column::Pid, false), collapsed)
    }

    /// In the tree view the CSV lists the rows as shown, in tree order, names without indentation,
    /// children of a collapsed node left out, and the collapsed node with its own PID and figures.
    #[test]
    fn csv_of_the_tree_view_follows_the_tree() {
        let rows = tree_sample();
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Pid), PCol::Data(Column::Cpu)];
        let tree = tree_of_sample(&rows, &HashSet::new());
        let csv = csv_of(&rows, rows.len(), &tree_entries(&tree, false), &HashMap::new(), &cols, false, 4, false, "");
        assert_eq!(csv, "Name,PID,CPU\r\ninit,1,0.0%\r\nshell,2,0.0%\r\ncargo,3,2.5%\r\nrustc,4,40.0%\r\nvim,5,0.0%\r\nlone,9,0.0%\r\n");
        let collapsed: HashSet<(u32, i64)> = [(3, 3)].into_iter().collect();
        let tree = tree_of_sample(&rows, &collapsed);
        let csv = csv_of(&rows, rows.len(), &tree_entries(&tree, false), &HashMap::new(), &cols, false, 4, false, "");
        assert_eq!(csv, "Name,PID,CPU\r\ninit,1,0.0%\r\nshell,2,0.0%\r\ncargo,3,2.5%\r\nvim,5,0.0%\r\nlone,9,0.0%\r\n");
    }

    /// Closing a node hides its children and moves a selection inside it up to the node; opening
    /// it shows them again; while filtering nothing changes.
    #[test]
    fn toggling_a_tree_node_hides_its_children() {
        let rows = tree_sample();
        let mut collapsed = HashSet::new();
        let tree = tree_of_sample(&rows, &collapsed);
        let mut selected = Some((4, 4));
        tree_toggle(&mut collapsed, &tree, &rows, (2, 2), &mut selected, true);
        assert!(collapsed.is_empty() && selected == Some((4, 4)), "no change while filtering");
        tree_toggle(&mut collapsed, &tree, &rows, (2, 2), &mut selected, false);
        assert_eq!(selected, Some((2, 2)), "the selection was inside");
        let tree = tree_of_sample(&rows, &collapsed);
        assert_eq!(tree.iter().map(|t| rows[t.index].pid).collect::<Vec<_>>(), [1, 2, 9]);
        // A selection elsewhere stays.
        let mut other = Some((9, 1));
        tree_toggle(&mut collapsed, &tree, &rows, (2, 2), &mut other, false);
        assert!(collapsed.is_empty() && other == Some((9, 1)));
        assert_eq!(tree_of_sample(&rows, &collapsed).len(), rows.len());
    }

    /// Left and Right pressed in a headless frame: collapse, go to the parent, expand, go to the
    /// first child.
    #[test]
    fn tree_keys_left_and_right() {
        let rows = tree_sample();
        let tree = tree_of_sample(&rows, &HashSet::new());
        // Lines: 0 init, 1 shell, 2 cargo, 3 rustc, 4 vim, 5 lone.
        let ctx = egui::Context::default();
        // A key going down and up in one frame (held down, the next press would be a repeat).
        let tap = |key: egui::Key| {
            let ev = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
            egui::RawInput { events: vec![ev(true), ev(false)], ..Default::default() }
        };
        let press = |key: egui::Key, at: Option<usize>, filtering: bool| {
            let mut out = None;
            ctx.run_ui(tap(key), |_| out = tree_key(&ctx, &tree, at, filtering)).drop_without_applying_deltas();
            out
        };
        assert_eq!(press(egui::Key::ArrowLeft, Some(2), false), Some(ptree::Step::Toggle(2)));
        assert_eq!(press(egui::Key::ArrowLeft, Some(3), false), Some(ptree::Step::Select(2)));
        assert_eq!(press(egui::Key::ArrowLeft, Some(2), true), Some(ptree::Step::Select(1)));
        assert_eq!(press(egui::Key::ArrowRight, Some(1), false), Some(ptree::Step::Select(2)));
        assert_eq!(press(egui::Key::ArrowRight, Some(4), false), None);
        assert_eq!(press(egui::Key::ArrowLeft, None, false), None);
        assert_eq!(press(egui::Key::ArrowUp, Some(2), false), None);
        let collapsed: HashSet<(u32, i64)> = [(3, 3)].into_iter().collect();
        let tree = tree_of_sample(&rows, &collapsed);
        let mut out = None;
        ctx.run_ui(tap(egui::Key::ArrowRight), |_| out = tree_key(&ctx, &tree, Some(2), false)).drop_without_applying_deltas();
        assert_eq!(out, Some(ptree::Step::Toggle(2)));
    }

    /// Tree rows draw at every depth (deep chains capped), dimmed ancestors included, and a click
    /// on a node's arrow reports the toggle.
    #[test]
    fn tree_rows_draw_and_the_arrow_toggles() {
        let ctx = egui::Context::default();
        let pal = theme::DARK;
        pal.apply(&ctx);
        theme::install_fonts(&ctx, None);
        let mut icons = IconCache::new(&ctx);
        let st = theme::status(&pal);
        let mut rows = tree_sample();
        // A chain deeper than the indentation cap below "lone".
        for k in 0..30u32 {
            rows.push(row(100 + k, if k == 0 { 9 } else { 99 + k }, 10 + k as i64, "deep"));
        }
        let members: Vec<usize> = (0..rows.len()).collect();
        let pick = |r: &ProcessRow| r.name == "rustc" || r.pid == 129;
        let filtered = ptree::build(&rows, &members, Some(&pick), (Column::Cpu, true), &HashSet::new());
        assert!(filtered.iter().any(|t| !t.matched) && filtered.iter().map(|t| t.depth).max() == Some(30));
        let full = ptree::build(&rows, &members, None, (Column::Cpu, true), &HashSet::new());
        let cx_of = |t: &TreeRow| CellCtx { max_mem: 1.0, max_io: 1.0, selected: t.index == 2, depth: t.depth, kids: usize::from(t.has_children), open: t.expanded, size: 1, agg: None, logical: 8, per_core: false, trend: None, clock: None, mem_color: pal.accent, st, net_off: false, tree: true, dim: !t.matched, mark: None, exited: false };
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Pid), PCol::Data(Column::Status), PCol::Data(Column::Cpu), PCol::CpuTrend, PCol::MemTrend];
        for tree in [&filtered, &full] {
            ctx.run_ui(egui::RawInput::default(), |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    for t in tree.iter() {
                        let (rect, _) = ui.allocate_exact_size(vec2(400.0, ROW_H), Sense::hover());
                        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                            for (k, pc) in cols.iter().enumerate() {
                                cell_ui(ui, &rows[t.index], *pc, &pal, cx_of(t), &mut icons, k == 0, false);
                            }
                        });
                    }
                });
            })
            .drop_without_applying_deltas();
        }
        // One node at depth 2 with children: its arrow sits at 2 steps + 16 px from the cell's left.
        let node = TreeRow { index: 2, depth: 2, has_children: true, expanded: true, matched: true };
        let cell = Rect::from_min_size(pos2(20.0, 40.0), vec2(300.0, ROW_H));
        let arrow = pos2(cell.left() + 2.0 * TREE_STEP + 16.0, cell.center().y);
        let mut frame = |events: Vec<egui::Event>| {
            let mut toggled = false;
            ctx.run_ui(egui::RawInput { events, screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), ..Default::default() }, |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    ui.scope_builder(egui::UiBuilder::new().max_rect(cell), |ui| {
                        toggled = cell_ui(ui, &rows[2], PCol::Data(Column::Name), &pal, cx_of(&node), &mut icons, true, false);
                    });
                });
            })
            .drop_without_applying_deltas();
            toggled
        };
        assert!(!frame(Vec::new()));
        assert!(!frame(vec![egui::Event::PointerMoved(arrow)]));
        assert!(!frame(vec![egui::Event::PointerButton { pos: arrow, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]));
        assert!(frame(vec![egui::Event::PointerButton { pos: arrow, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]), "the arrow was clicked");
        // A click on the name is no toggle.
        let name = pos2(cell.left() + 2.0 * TREE_STEP + 90.0, cell.center().y);
        assert!(!frame(vec![egui::Event::PointerMoved(name)]));
        assert!(!frame(vec![egui::Event::PointerButton { pos: name, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]));
        assert!(!frame(vec![egui::Event::PointerButton { pos: name, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]));
        // Deeper than the cap the arrow stops moving right: depth 20 sits where depth 8 does.
        let deep = TreeRow { index: 2, depth: 20, has_children: true, expanded: true, matched: true };
        let capped = pos2(cell.left() + TREE_MAX_INDENT as f32 * TREE_STEP + 16.0, cell.center().y);
        let mut deep_frame = |events: Vec<egui::Event>, kids: usize| {
            let mut toggled = false;
            ctx.run_ui(egui::RawInput { events, screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), ..Default::default() }, |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    ui.scope_builder(egui::UiBuilder::new().max_rect(cell), |ui| {
                        toggled = cell_ui(ui, &rows[2], PCol::Data(Column::Name), &pal, CellCtx { kids, ..cx_of(&deep) }, &mut icons, true, false);
                    });
                });
            })
            .drop_without_applying_deltas();
            toggled
        };
        let click = |pos| vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }];
        assert!(!deep_frame(vec![egui::Event::PointerMoved(capped)], 1));
        assert!(!deep_frame(vec![egui::Event::PointerButton { pos: capped, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }], 1));
        assert!(deep_frame(click(capped), 1), "the arrow of a deep row sits at the cap");
        // Without an arrow (filtering) the same click toggles nothing.
        assert!(!deep_frame(click(capped), 0));
    }

    /// The tabs pick the matches of the tree view: Apps the windowed processes, Background the rest.
    #[test]
    fn tree_tabs_pick_matches() {
        let mut r = row(10, 1, 1, "app");
        assert!(tree_tab(0, &r) && !tree_tab(1, &r) && tree_tab(2, &r));
        r.has_window = true;
        assert!(tree_tab(1, &r) && !tree_tab(2, &r));
        r.status = Status::Suspended;
        assert!(tree_tab(5, &r));
        assert!(text_match(&r, "") && text_match(&r, "ap") && text_match(&r, "10") && !text_match(&r, "1"));
    }

    #[test]
    fn column_order_lists_every_column_once() {
        let set: HashSet<Column> = ORDER.into_iter().collect();
        assert_eq!(set.len(), ORDER.len());
        assert!(Column::ALL.into_iter().all(|c| set.contains(&c)));
        // The saved column order names columns by id: one per column, and Name (with the tree) first.
        let ids: HashSet<&str> = ORDER.into_iter().map(Column::id).collect();
        assert_eq!(ids.len(), ORDER.len());
        assert_eq!(ORDER[0], Column::Name);
        assert!(!default_hidden(Column::Cpu) && !default_hidden(Column::Description) && default_hidden(Column::Threads));
    }

    #[test]
    fn views_filter_rows() {
        // A service of this OS: SYSTEM on Windows, a root daemon started by init elsewhere.
        let mut r = if cfg!(windows) { row(10, 4, 1, "svchost.exe") } else { row(10, 1, 1, "sshd") };
        r.user = Some(if cfg!(windows) { "SYSTEM" } else { "root" }.into());
        assert!(in_view(4, &r) && !in_view(5, &r));
        r.has_window = true;
        assert!(!in_view(4, &r));
        r.status = Status::Suspended;
        assert!(in_view(5, &r));
    }

    #[test]
    fn groups_apps_and_children() {
        let mut a = row(10, 1, 5, "chrome.exe");
        a.has_window = true;
        let rows = vec![row(1, 0, 1, "explorer.exe"), a, row(11, 10, 6, "chrome.exe"), row(12, 11, 7, "chrome.exe"), row(20, 1, 8, "svc.exe")];
        let visible: Vec<usize> = (0..rows.len()).collect();
        let g = group_rows(Os::Windows, &rows, &visible, true, Column::Pid, false, rows.len());
        assert_eq!(g.apps, vec![1]);
        assert_eq!(g.children[&1], vec![2]);
        assert_eq!(g.bg, vec![0]);
        assert_eq!(g.children[&0], vec![4]);
        // One app entry with three processes, one background entry with two.
        assert_eq!(g.live_procs(&visible, rows.len()), (3, 2));
        let mut members = Vec::new();
        members_of(1, &g.children, &mut members, 0);
        assert_eq!(members, vec![1, 2, 3]);
        let flat = group_rows(Os::Windows, &rows, &visible, false, Column::Pid, false, rows.len());
        assert_eq!(flat.apps, vec![1]);
        assert_eq!(flat.bg.len(), 4);
        assert_eq!(flat.live_procs(&visible, rows.len()), (1, 4));
    }

    /// Linux: the processes started by init or the user manager head groups of their own, and what
    /// a group row totals is what End task tree on that row would end (its real process tree).
    #[test]
    fn linux_groups_start_below_init_and_match_end_task_tree() {
        let busy = |mut r: ProcessRow, cpu: f32| {
            r.cpu_pct = Some(cpu);
            r.private_working_set = Some(1000);
            r
        };
        let rows = vec![
            row(1, 0, 1, "systemd"),
            row(2, 0, 1, "kthreadd"),
            row(4, 2, 1, "kworker/R-rcu_gp"),
            row(5, 2, 1, "kworker/0:0"),
            busy(row(500, 1, 20, "sshd"), 0.5),
            busy(row(900, 500, 90, "sshd"), 1.0),
            busy(row(906, 900, 92, "bash"), 2.0),
            busy(row(700, 1, 40, "containerd-shim-runc-v2"), 0.1),
            busy(row(710, 700, 41, "nginx"), 3.0),
            row(1500, 1, 50, "systemd"),
            busy(row(1510, 1500, 51, "pipewire"), 4.0),
        ];
        let visible: Vec<usize> = (0..rows.len()).collect();
        let g = group_rows(Os::Linux, &rows, &visible, true, Column::Pid, false, rows.len());
        let heads: Vec<&str> = g.bg.iter().map(|i| rows[*i].name.as_str()).collect();
        assert_eq!(heads, ["systemd", "kthreadd", "sshd", "containerd-shim-runc-v2", "systemd", "pipewire"]);
        assert!(g.apps.is_empty());
        for &head in &g.bg {
            let mut members = Vec::new();
            members_of(head, &g.children, &mut members, 0);
            let mut pids: Vec<u32> = members.iter().map(|i| rows[*i].pid).collect();
            let a = agg_of(head, &rows, rows.len(), &g.children, 0);
            assert_eq!(a.cpu.value(), Some(members.iter().filter_map(|i| rows[*i].cpu_pct).map(f64::from).sum::<f64>()));
            // The launchers are rows of their own; End task tree on them reaches further (its
            // dialog names the count), so the comparison holds for the other groups.
            if pgroup::is_launcher(Os::Linux, &rows[head]) {
                assert_eq!(members.len(), 1);
                continue;
            }
            let mut tree = process::tree_of(&rows, rows[head].pid);
            pids.sort();
            tree.sort();
            assert_eq!(pids, tree, "{}", rows[head].name);
        }
        // The same table grouped as on Windows: init takes everything but the kernel threads.
        let w = group_rows(Os::Windows, &rows, &visible, true, Column::Pid, false, rows.len());
        assert_eq!(w.bg.iter().map(|i| rows[*i].pid).collect::<Vec<_>>(), [1, 2, 4]);
    }

    #[test]
    fn groups_sort_by_the_totals_they_show() {
        // A host process idling itself but with a busy child, beside a lone busier process.
        let mut host = row(10, 1, 5, "svchost.exe");
        host.cpu_pct = Some(0.1);
        let mut child = row(11, 10, 6, "worker.exe");
        child.cpu_pct = Some(9.0);
        child.read_bps = Some(5e6);
        let mut lone = row(20, 1, 7, "busy.exe");
        lone.cpu_pct = Some(5.0);
        lone.read_bps = Some(1e6);
        let rows = vec![host, child, lone];
        let visible = vec![0, 1, 2];
        for col in [Column::Cpu, Column::Disk, Column::DiskRead] {
            let g = group_rows(Os::Windows, &rows, &visible, true, col, true, rows.len());
            assert_eq!(g.bg, vec![0, 2], "{col:?} descending");
            let g = group_rows(Os::Windows, &rows, &visible, true, col, false, rows.len());
            assert_eq!(g.bg, vec![2, 0], "{col:?} ascending");
        }
        // Without grouping each process sorts by its own value.
        let flat = group_rows(Os::Windows, &rows, &visible, false, Column::Cpu, true, rows.len());
        assert_eq!(flat.bg, vec![1, 2, 0]);
    }

    /// Network per process (#243): on Windows the column is offered whether or not TMOP runs
    /// elevated, so a chosen column is never hidden; without elevation every cell is "—" and the
    /// header's hover says why once. Where the system has no per-process network it is not offered.
    #[test]
    fn the_network_column_stays_and_says_why() {
        assert!(column_offered(Column::Network, &crate::platform::Caps::WINDOWS.proc, false));
        assert!(!column_offered(Column::Network, &crate::platform::Caps::LINUX.proc, false));
        assert_eq!(process::netio::State::NeedsAdmin.reason().as_deref(), Some("Network use per process needs TMOP running as administrator"));
        let r = row(10, 1, 5, "app.exe");
        let cx = CellCtx { max_mem: 1.0, max_io: 1.0, selected: false, depth: 0, kids: 0, open: false, size: 1, agg: None, logical: 4, per_core: false, trend: None, clock: None, mem_color: Color32::TRANSPARENT, st: theme::status(&theme::DARK), net_off: true, tree: false, dim: false, mark: None, exited: false };
        assert_eq!(cell_text(&r, Column::Network, &cx), NONE_TEXT);
    }

    /// "Power (est.)" (#226): offered only once the CPU package power was read, off by default, its
    /// group rows add up their members, a missing reading is a dash (never 0), and the CSV follows.
    #[test]
    fn the_power_column() {
        let caps = crate::platform::Caps::WINDOWS.proc;
        assert!(!column_offered(Column::Power, &caps, false), "no package power: not offered at all");
        assert!(column_offered(Column::Power, &caps, true) && default_hidden(Column::Power));
        assert!(column_offered(Column::Cpu, &caps, false));
        assert_eq!(Column::Power.title(), "Power (est.)");

        // A host with a busy child, beside a lone process; the split of a 44 W sample.
        let mut host = row(10, 1, 5, "svchost.exe");
        host.cpu_pct = Some(0.1);
        let mut child = row(11, 10, 6, "worker.exe");
        child.cpu_pct = Some(9.0);
        let mut lone = row(20, 1, 7, "busy.exe");
        lone.cpu_pct = Some(5.0);
        let mut rows = vec![host, child, lone];
        process::power::split(&mut rows, Some(44.0), Some(29.0), 0.0);
        let visible = vec![0, 1, 2];
        let g = group_rows(Os::Windows, &rows, &visible, true, Column::Power, true, rows.len());
        assert_eq!(g.bg, vec![0, 2], "the group ranks by its total");
        let total = g.aggs[&0].power.value().unwrap() as f32;
        assert!((total - rows[0].power_w.unwrap() - rows[1].power_w.unwrap()).abs() < 1e-4, "{total}");
        let all: f32 = rows.iter().filter_map(|r| r.power_w).sum();
        assert!((all - 15.0).abs() < 1e-3, "the 15 W above idle, all of it: {all}");
        let entries = vec![Entry::Row { idx: 0, depth: 0, kids: 1, open: false }, Entry::Row { idx: 2, depth: 0, kids: 0, open: false }];
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Power)];
        let csv = csv_of(&rows, rows.len(), &entries, &g.aggs, &cols, false, 16, false, "");
        assert_eq!(csv, format!("Name,Power (est.)\r\nsvchost.exe,{}\r\nbusy.exe,{}\r\n", process::power::format_watts(Some(total)), process::power::format_watts(rows[2].power_w)));
        assert_eq!(power_fact(rows[2].power_w, Some(44.0)), format!("{} of 44 W CPU package", process::power::format_watts(rows[2].power_w)));

        // An exited member still listed adds nothing; a sample without a reading shows dashes.
        let shown = vec![rows[0].clone(), rows[2].clone(), rows[1].clone()];
        let g = group_rows(Os::Windows, &shown, &visible, true, Column::Power, true, 2);
        assert_eq!(g.aggs[&0].power.value(), shown[0].power_w.map(f64::from));
        process::power::split(&mut rows, None, Some(29.0), 0.0);
        let g = group_rows(Os::Windows, &rows, &visible, true, Column::Power, true, rows.len());
        assert_eq!(g.aggs[&0].power.value(), None);
        let csv = csv_of(&rows, rows.len(), &entries, &g.aggs, &cols, false, 16, false, "");
        // No reading is an empty CSV cell (rule 46).
        assert_eq!(csv, "Name,Power (est.)\r\nsvchost.exe,\r\nbusy.exe,\r\n");
        assert_eq!(power_fact(None, None), "\u{2014}");
        // Sorting rows with and without a figure (an exited row keeps its last one) is a total order.
        let mut mixed: Vec<ProcessRow> = (0..50u32).map(|k| ProcessRow { power_w: (k % 3 != 0).then_some(k as f32), ..row(100 + k, 1, k as i64, "p") }).collect();
        mixed.sort_by(|a, b| process::compare(a, b, Column::Power));
        assert!(mixed[..17].iter().all(|r| r.power_w.is_none()) && mixed[49].power_w == Some(49.0));
    }

    /// The "Power (est.)" header, sorted (semibold, with the arrow), fits its default width with the
    /// header's 10 px insets: at the first width (80 px) it was clipped to "ER (EST.) ↓".
    #[test]
    fn the_power_header_fits_its_default_width() {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, None);
        let mut text_w = 0.0;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let label = format!("{} \u{2193}", PCol::Data(Column::Power).title("").to_uppercase());
            text_w = widgets::tracked_width(ui.painter(), &label, theme::semibold(11.0), 0.08);
        })
        .drop_without_applying_deltas();
        let col_w = PCol::Data(Column::Power).width(&Default::default());
        assert!(text_w > 60.0 && text_w + 20.0 <= col_w, "title {text_w} px in a {col_w} px column");
    }

    /// Delete, Shift+Delete and Enter act on the selection only when its row is listed: in the flat
    /// list, in an open group (not behind "+ n more" or in a closed group), and in the tree.
    #[test]
    fn shortcuts_need_the_selected_row_to_be_listed() {
        let mut root = row(10, 1, 5, "app.exe");
        root.has_window = true;
        let mut rows = vec![root];
        for k in 0..5u32 {
            rows.push(row(11 + k, 10, 6 + k as i64, "child.exe"));
        }
        let visible: Vec<usize> = (0..rows.len()).collect();
        let key = |i: usize| (rows[i].pid, rows[i].create_time);
        let listed = |b: &Built, i: usize| row_listed(&b.entries, &rows, key(i));
        let build = |tree: bool, expanded: &HashSet<(u32, i64)>| {
            let g = group_rows(Os::Windows, &rows, &visible, tree, Column::Pid, false, rows.len());
            let show_all = HashSet::new();
            let t = TreeCtx { rows: &rows, children: &g.children, expanded, show_all: &show_all, live: rows.len() };
            let mut b = Built::default();
            for i in g.apps.iter().chain(&g.bg) {
                push_root(*i, &t, &mut b);
            }
            b
        };
        // Flat: every process is a line.
        let flat = build(false, &HashSet::new());
        assert!((0..rows.len()).all(|i| listed(&flat, i)));
        // Grouped and closed: only the app; its children are hidden.
        let closed = build(true, &HashSet::new());
        assert!(listed(&closed, 0) && !(1..rows.len()).any(|i| listed(&closed, i)));
        // Open: the first members are lines, the rest sit behind "+ n more".
        let open = build(true, &[key(0)].into_iter().collect());
        assert!((0..=SHOWN_MEMBERS).all(|i| listed(&open, i)) && !listed(&open, SHOWN_MEMBERS + 1));
        // Tree view: all lines, but a filter hides what does not match and has no match below.
        let all: Vec<usize> = (0..rows.len()).collect();
        let tree = ptree::build(&rows, &all, None, (Column::Pid, false), &HashSet::new());
        let entries = tree_entries(&tree, false);
        assert!((0..rows.len()).all(|i| row_listed(&entries, &rows, key(i))));
        let pick = |r: &ProcessRow| r.pid == 12;
        let tree = ptree::build(&rows, &all, Some(&pick), (Column::Pid, false), &HashSet::new());
        let entries = tree_entries(&tree, true);
        assert!(row_listed(&entries, &rows, key(0)) && row_listed(&entries, &rows, key(2)) && !row_listed(&entries, &rows, key(3)));
        // Nothing is listed for a process that is gone.
        assert!(!row_listed(&entries, &rows, (999, 1)));
    }

    /// A snapshot where app 10 (with children 11 and 12) and lone 20 run, then one where child 12
    /// and lone 20 have exited and PID 20 went to a new process: the live rows and the highlights.
    fn exit_sample() -> (Vec<ProcessRow>, Highlights) {
        let t0 = Instant::now();
        let hold = Duration::from_secs(2);
        let mut app = row(10, 1, 5, "app.exe");
        app.has_window = true;
        let first = vec![row(1, 0, 1, "init"), app.clone(), row(11, 10, 6, "child.exe"), row(12, 10, 7, "dying.exe"), row(20, 1, 8, "lone.exe")];
        let mut h = Highlights::default();
        h.observe(1, &first, t0, hold);
        let live = vec![row(1, 0, 1, "init"), app, row(11, 10, 6, "child.exe"), row(20, 1, 90, "new holder of 20")];
        h.observe(2, &live, t0 + Duration::from_millis(500), hold);
        assert!(h.is_ghost((12, 7)) && h.is_ghost((20, 8)));
        (live, h)
    }

    /// No action reaches an exited row: not by its key (the context menu, a double click, the End
    /// task buttons all look the target up with `action_target`), not by Delete, Shift+Delete or
    /// Enter while it is selected, and the new holder of its reused PID is a target of its own.
    #[test]
    fn exited_rows_are_never_action_targets() {
        let (live, h) = exit_sample();
        let shown = h.shown_rows(&live);
        assert_eq!(shown.len(), live.len() + 2);
        assert!(action_target(&live, Some((20, 8))).is_none(), "the ghost of 20");
        assert!(action_target(&live, Some((12, 7))).is_none());
        assert_eq!(action_target(&live, Some((20, 90))).map(|r| r.name.as_str()), Some("new holder of 20"));
        assert!(action_target(&live, None).is_none());
        // Shortcuts, in the flat list where every row (ghosts included) is a line.
        let visible: Vec<usize> = (0..shown.len()).collect();
        let g = group_rows(Os::Windows, &shown, &visible, false, Column::Pid, false, live.len());
        let (show_all, expanded) = (HashSet::new(), HashSet::new());
        let t = TreeCtx { rows: &shown, children: &g.children, expanded: &expanded, show_all: &show_all, live: live.len() };
        let mut b = Built::default();
        for i in g.apps.iter().chain(&g.bg) {
            push_root(*i, &t, &mut b);
        }
        assert!(row_listed(&b.entries, &shown, (20, 8)), "the ghost is listed");
        let ctx = egui::Context::default();
        let press = |key: egui::Key, shift: bool, sel: (u32, i64)| {
            let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
            let ev = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            let mut out = None;
            ctx.run_ui(egui::RawInput { events: vec![egui::Event::ModifiersChanged(modifiers), ev(true), ev(false)], ..Default::default() }, |_| out = selection_key(&ctx, &live, &b.entries, &shown, Some(sel)).map(|(k, r)| (k, (r.pid, r.create_time))))
                .drop_without_applying_deltas();
            out
        };
        for ghost in [(20, 8), (12, 7)] {
            assert_eq!(press(egui::Key::Delete, false, ghost), None);
            assert_eq!(press(egui::Key::Delete, true, ghost), None);
            assert_eq!(press(egui::Key::Enter, false, ghost), None);
        }
        assert_eq!(press(egui::Key::Delete, false, (20, 90)), Some((KeyPick::Do(Action::EndTask), (20, 90))));
        assert_eq!(press(egui::Key::Delete, true, (20, 90)), Some((KeyPick::Do(Action::EndTree), (20, 90))));
        assert_eq!(press(egui::Key::Enter, false, (11, 6)), Some((KeyPick::Details, (11, 6))));
    }

    /// Group by app over the shown rows: an exited child keeps its place in its app, the new holder
    /// of a reused PID is its own entry, and the counts leave exited processes out.
    #[test]
    fn exited_rows_keep_their_place_in_the_groups() {
        let (live, h) = exit_sample();
        let shown = h.shown_rows(&live);
        let at = |k: (u32, i64)| shown.iter().position(|r| (r.pid, r.create_time) == k).unwrap();
        let visible: Vec<usize> = (0..shown.len()).collect();
        let g = group_rows(Os::Windows, &shown, &visible, true, Column::Pid, false, live.len());
        assert_eq!(g.apps, vec![at((10, 5))]);
        assert_eq!(g.children[&at((10, 5))], vec![at((11, 6)), at((12, 7))], "the exited child stays in its app");
        let under_init = &g.children[&at((1, 1))];
        assert!(under_init.contains(&at((20, 8))) && under_init.contains(&at((20, 90))), "both 20s are listed");
        assert_eq!(g.live_procs(&visible, shown.len()), (3, 3), "all listed rows");
        assert_eq!(g.live_procs(&visible, live.len()), (2, 2), "app + child; init + the new 20");
        // A live process whose parent exited still nests under it while it is listed.
        let t0 = Instant::now();
        let hold = Duration::from_secs(2);
        let mut h = Highlights::default();
        h.observe(1, &[row(1, 0, 1, "init"), row(30, 1, 3, "host"), row(31, 30, 4, "worker")], t0, hold);
        let live = vec![row(1, 0, 1, "init"), row(31, 30, 4, "worker")];
        h.observe(2, &live, t0, hold);
        let shown = h.shown_rows(&live);
        let g = group_rows(Os::Windows, &shown, &(0..shown.len()).collect::<Vec<_>>(), true, Column::Pid, false, live.len());
        assert_eq!(g.children.get(&2), Some(&vec![1]), "worker under its exited host");
    }

    /// An exited process adds nothing to a group's totals (a dead process uses no CPU or memory),
    /// neither on screen nor in the CSV of a collapsed group, nor where groups sort by those
    /// totals; its own row keeps its last values.
    #[test]
    fn exited_members_add_nothing_to_group_totals() {
        let t0 = Instant::now();
        let hold = Duration::from_secs(2);
        let busy = |mut r: ProcessRow, cpu: f32, mem: u64| {
            r.cpu_pct = Some(cpu);
            r.private_working_set = Some(mem);
            r.read_bps = Some(1e6);
            r
        };
        let mut app = busy(row(10, 1, 5, "app.exe"), 1.0, 100);
        app.has_window = true;
        let first = vec![row(1, 0, 1, "init"), app.clone(), busy(row(11, 10, 6, "child.exe"), 2.0, 200), busy(row(12, 10, 7, "dying.exe"), 50.0, 5000), busy(row(30, 1, 8, "host.exe"), 0.0, 0), busy(row(31, 30, 9, "worker.exe"), 4.0, 40)];
        let mut h = Highlights::default();
        h.observe(1, &first, t0, hold);
        // dying.exe (in the app) and host.exe (a parent with a live worker) exit.
        let live = vec![row(1, 0, 1, "init"), app, busy(row(11, 10, 6, "child.exe"), 2.0, 200), busy(row(31, 30, 9, "worker.exe"), 4.0, 40)];
        h.observe(2, &live, t0, hold);
        let shown = h.shown_rows(&live);
        let at = |k: (u32, i64)| shown.iter().position(|r| (r.pid, r.create_time) == k).unwrap();
        let visible: Vec<usize> = (0..shown.len()).collect();
        let g = group_rows(Os::Windows, &shown, &visible, true, Column::Cpu, true, live.len());
        let a = g.aggs[&at((10, 5))];
        assert_eq!((a.cpu.value(), a.mem.value(), a.read.value()), (Some(3.0), Some(300.0), Some(2e6)), "app + child, not the exited 50 %");
        let host = g.aggs[&at((30, 8))];
        assert_eq!((host.cpu.value(), host.mem.value()), (Some(4.0), Some(40.0)), "an exited parent totals its live worker only");
        // A plain row sorts by the figure it shows: the exited leaf keeps its place by its last 50 %.
        assert_eq!(g.children[&at((10, 5))], vec![at((12, 7)), at((11, 6))]);
        // Groups sort by their live totals: the app (3 %) ranks below worker.exe (4 %), which it
        // would not with the exited member's 50 %.
        let mut order = vec![at((10, 5)), at((31, 9))];
        sort_entries(&mut order, &shown, &g.aggs, Column::Cpu, true);
        assert_eq!(order, [at((31, 9)), at((10, 5))]);
        // The exited row alone still shows its last values.
        assert_eq!(shown[at((12, 7))].cpu_pct, Some(50.0));
        // Collapsed app in the list and in the CSV.
        let (expanded, show_all) = (HashSet::new(), HashSet::new());
        let t = TreeCtx { rows: &shown, children: &g.children, expanded: &expanded, show_all: &show_all, live: live.len() };
        let mut b = Built::default();
        push_root(at((10, 5)), &t, &mut b);
        assert_eq!(b.agg[&at((10, 5))].cpu.value(), Some(3.0));
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Cpu), PCol::Data(Column::Memory)];
        let csv = csv_of(&shown, live.len(), &b.entries, &b.agg, &cols, false, 4, false, "");
        assert_eq!(csv, format!("Name,CPU,Memory\r\napp.exe,3.0%,{}\r\n", format_bytes(300.0)));
        // With every row live the same group totals everything.
        let g = group_rows(Os::Windows, &shown, &visible, true, Column::Cpu, true, shown.len());
        assert_eq!(g.aggs[&at((10, 5))].cpu.value(), Some(53.0));
    }

    /// CSV export lists live processes only: exited rows still shown are left out.
    #[test]
    fn csv_leaves_exited_rows_out() {
        let (live, h) = exit_sample();
        let shown = h.shown_rows(&live);
        let entries: Vec<Entry> = (0..shown.len()).map(|idx| Entry::Row { idx, depth: 0, kids: 0, open: false }).collect();
        let cols = [PCol::Data(Column::Name), PCol::Data(Column::Pid)];
        let csv = csv_of(&shown, live.len(), &entries, &HashMap::new(), &cols, false, 4, false, "");
        assert_eq!(csv, "Name,PID\r\ninit,1\r\napp.exe,10\r\nchild.exe,11\r\nnew holder of 20,20\r\n");
    }

    /// The tints are the palette's status green and red, faded by the time left, on every
    /// built-in palette.
    #[test]
    fn mark_tints_follow_the_palette() {
        for pal in [theme::DARK, theme::LIGHT, theme::CLASSIC_DARK, theme::CLASSIC_LIGHT, theme::HIGH_CONTRAST, theme::NORD, theme::SOLARIZED_LIGHT] {
            let st = theme::status(&pal);
            let (new, gone) = (mark_tint(Mark::New(1.0), &st), mark_tint(Mark::Exited(1.0), &st));
            assert!(new.a() > 0 && gone.a() > 0);
            let same_hue = |a: Color32, b: Color32| {
                let (a, b) = (egui::ecolor::Rgba::from(with_alpha(a, 1.0)), egui::ecolor::Rgba::from(with_alpha(b, 1.0)));
                (a.r() - b.r()).abs() < 0.02 && (a.g() - b.g()).abs() < 0.02 && (a.b() - b.b()).abs() < 0.02
            };
            assert!(same_hue(new, st.ok) && same_hue(gone, st.danger));
            assert_eq!(mark_tint(Mark::New(0.0), &st).a(), 0, "a new mark fades out");
            assert!(mark_tint(Mark::Exited(0.0), &st).a() > 0, "an exited row stays red until it goes");
            assert!(mark_tint(Mark::New(0.5), &st).a() < new.a());
        }
    }

    /// While filtering the tree has no arrows: a click where the arrow would be is no toggle.
    #[test]
    fn filtered_tree_lines_have_no_arrow() {
        let rows = tree_sample();
        let all: Vec<usize> = (0..rows.len()).collect();
        let pick = |r: &ProcessRow| r.name == "rustc";
        let tree = ptree::build(&rows, &all, Some(&pick), (Column::Pid, false), &HashSet::new());
        assert!(tree.iter().any(|t| t.has_children));
        assert!(tree_entries(&tree, true).iter().all(|e| matches!(e, Entry::Row { kids: 0, .. })));
        assert!(tree_entries(&tree, false).iter().any(|e| matches!(e, Entry::Row { kids, .. } if *kids > 0)));
    }

    #[test]
    fn open_group_lists_a_few_members_and_a_more_line() {
        let mut root = row(10, 1, 5, "app.exe");
        root.has_window = true;
        let mut rows = vec![root];
        for k in 0..8u32 {
            rows.push(row(11 + k, 10, 6 + k as i64, "child.exe"));
        }
        let visible: Vec<usize> = (0..rows.len()).collect();
        let g = group_rows(Os::Windows, &rows, &visible, true, Column::Pid, false, rows.len());
        let mut expanded = HashSet::new();
        expanded.insert((10, 5));
        let mut show_all = HashSet::new();
        let t = TreeCtx { rows: &rows, children: &g.children, expanded: &expanded, show_all: &show_all, live: rows.len() };
        let mut b = Built::default();
        push_root(0, &t, &mut b);
        assert_eq!(b.entries.len(), 1 + SHOWN_MEMBERS + 1);
        assert!(matches!(b.entries.last(), Some(Entry::More { n: 5, .. })));
        assert_eq!(b.size[&0], 9);
        show_all.insert((10, 5));
        let t = TreeCtx { rows: &rows, children: &g.children, expanded: &expanded, show_all: &show_all, live: rows.len() };
        let mut b = Built::default();
        push_root(0, &t, &mut b);
        assert_eq!(b.entries.len(), 9);
    }

    #[test]
    fn group_trend_adds_member_samples() {
        let rows = vec![row(1, 0, 1, "a"), row(2, 1, 2, "b")];
        let mut spark = HashMap::new();
        let mut a = (Series::new(SPARK_LEN), Series::new(SPARK_LEN));
        let mut b = (Series::new(SPARK_LEN), Series::new(SPARK_LEN));
        for v in [1.0, 2.0, 3.0] {
            a.0.push(v);
            a.1.push(10.0);
        }
        for v in [5.0, 5.0] {
            b.0.push(v);
            b.1.push(1.0);
        }
        spark.insert((1, 1), a);
        spark.insert((2, 2), b);
        let (cpu, mem) = summed_spark(&rows, &[0, 1], &spark);
        assert_eq!(cpu.values.iter().copied().collect::<Vec<_>>(), vec![1.0, 7.0, 8.0]);
        assert_eq!(mem.values.iter().copied().collect::<Vec<_>>(), vec![10.0, 11.0, 11.0]);
    }

    /// The trends of all processes share one ring of stamps (#208): each sample extends every
    /// live process and gives an exited one still listed NaN, so all of them end at the newest
    /// stamp; a process that started later has a shorter trend; mixed intervals and a stretch
    /// the page was not drawn are placed by time. The group sum leaves the exited member out.
    #[test]
    fn trends_share_one_ring_of_stamps() {
        use crate::metrics::{History, Snapshot};
        let (one, two) = (Some(Duration::from_secs(1)), Some(Duration::from_secs(2)));
        let mut hist = History::new(64);
        let mut spark: HashMap<(u32, i64), (Series, Series)> = HashMap::new();
        let mut times = SampleStamps::default();
        let (a, b, c) = (row(1, 0, 1, "a"), row(2, 1, 2, "b"), row(3, 1, 3, "c"));
        let mut seq = 0;
        let mut sample = |t: f64, iv: Option<Duration>, live: &[ProcessRow], shown: &[ProcessRow], drawn: bool, spark: &mut HashMap<(u32, i64), (Series, Series)>, times: &mut SampleStamps| {
            seq += 1;
            hist.push_at(&Snapshot::default(), t, iv);
            if drawn {
                assert!(update_trends(spark, times, &hist, seq, live, shown));
                assert!(!update_trends(spark, times, &hist, seq, live, shown), "once per sample");
            }
        };
        let ab = [a.clone(), b.clone()];
        let abc = [a.clone(), b.clone(), c.clone()];
        sample(0.0, one, &ab, &ab, true, &mut spark, &mut times);
        sample(1.0, one, &ab, &ab, true, &mut spark, &mut times);
        sample(3.0, two, &abc, &abc, true, &mut spark, &mut times);
        // Two samples while another page was open.
        sample(5.0, two, &abc, &abc, false, &mut spark, &mut times);
        sample(7.0, two, &abc, &abc, false, &mut spark, &mut times);
        sample(9.0, two, &abc, &abc, true, &mut spark, &mut times);
        // `b` exits and stays listed for a while.
        let ac = [a.clone(), c.clone()];
        sample(11.0, two, &ac, &[a.clone(), c.clone(), b.clone()], true, &mut spark, &mut times);
        let clock = times.clock().expect("a clock");
        let ages: Vec<_> = clock.ages().collect();
        assert_eq!(ages, vec![(0.0, false), (1.0, true), (4.0, false), (5.0, false), (5.5, false)]);
        let len = |spark: &HashMap<(u32, i64), (Series, Series)>, k: (u32, i64)| spark.get(&k).map(|s| s.0.values.len());
        assert_eq!((len(&spark, (1, 1)), len(&spark, (2, 2)), len(&spark, (3, 3))), (Some(5), Some(5), Some(3)));
        assert!(spark[&(2, 2)].0.last().is_nan() && spark[&(2, 2)].1.last().is_nan(), "no data after the exit");
        assert!(clock.covers(5));
        let rows = vec![a.clone(), b.clone(), c.clone()];
        let (cpu, _) = summed_spark(&rows, &[0, 1, 2], &spark);
        assert!(cpu.values.iter().all(|v| !v.is_nan()), "{:?}", cpu.values);
        // Once it is no longer listed, its trend goes.
        sample(13.0, two, &ac, &ac, true, &mut spark, &mut times);
        assert_eq!(len(&spark, (2, 2)), None);
        assert_eq!(len(&spark, (1, 1)), Some(6));
    }

    /// The trend columns' "CPU · 60s": 60 updates of the step the samples are placed by; paused,
    /// of the interval sampled at before; without any sample at an interval, a sample count.
    #[test]
    fn trend_spans_follow_the_sample_step() {
        use crate::metrics::{History, Snapshot};
        let mut hist = History::new(8);
        let mut times = SampleStamps::default();
        let mut spark = HashMap::new();
        assert_eq!(trend_span(times.clock(), Some(Duration::from_secs(1))), "60s");
        assert_eq!(trend_span(times.clock(), None), "60 samples");
        for (k, (t, iv)) in [(0.0, Duration::from_secs(1)), (2.0, Duration::from_secs(2)), (2.5, Duration::from_millis(500))].into_iter().enumerate() {
            hist.push_at(&Snapshot::default(), t, Some(iv));
            update_trends(&mut spark, &mut times, &hist, k as u64 + 1, &[], &[]);
        }
        assert_eq!(trend_span(times.clock(), Some(Duration::from_millis(500))), "30s");
        // Paused: a refresh keeps the step it was sampled at.
        hist.push_at(&Snapshot::default(), 9.0, None);
        update_trends(&mut spark, &mut times, &hist, 4, &[], &[]);
        assert_eq!(trend_span(times.clock(), None), "30s");
        // The clock wins over an interval just changed in the settings (the next sample is not in).
        assert_eq!(trend_span(times.clock(), Some(Duration::from_secs(2))), "30s");
    }

    #[test]
    fn spans_and_ages() {
        assert_eq!(span_text(15.0), "15s");
        assert_eq!(span_text(7.5), "7.5s");
        assert_eq!(span_text(120.0), "2m");
        assert_eq!(samples_text(60, Some(Duration::from_millis(500))), "30s");
        assert_eq!(samples_text(60, None), "60 samples");
        assert_eq!(interval_text(Some(Duration::from_millis(500))), "0.5 s");
        assert_eq!(ago_text(30), "30 s ago");
        assert_eq!(ago_text(5 * 3600 + 2 * 60), "5 h 02 m ago");
        assert_eq!(ago_text(3 * 86_400 + 4 * 3600), "3 d 4 h ago");
    }

    /// Follows the selected process `r` (none: `None`) at a new sample of `hist` taken at `t`
    /// with interval `iv`, snapshot generation `*seq`, when `drawn` (the Processes page was
    /// shown); twice, as two frames can see one generation.
    fn sel_sample(proc: &mut ProcState, hist: &mut crate::metrics::History, seq: &mut u64, t: f64, iv: Option<Duration>, r: Option<&ProcessRow>, drawn: bool) {
        *seq += 1;
        hist.push_at(&crate::metrics::Snapshot::default(), t, iv);
        if drawn {
            let first = follow_selection(proc, hist, *seq, r);
            assert!(!follow_selection(proc, hist, *seq, r), "once per sample");
            assert_eq!(first, r.is_some());
        }
    }

    fn sel_values(s: &Option<Series>) -> Vec<f32> {
        s.as_ref().map(|s| s.values.iter().copied().collect()).unwrap_or_default()
    }

    /// Evenly spaced samples of the selected process (#210) are drawn exactly as before the
    /// stamps: the detail sparklines paint the same shapes with the clock as the old untimed
    /// sparkline, at several widths and intervals, after the rings wrapped too, and the
    /// "Resources · last …" title reads as it did.
    #[test]
    fn selected_process_graphs_draw_as_before_when_evenly_spaced() {
        let ctx = egui::Context::default();
        for (step, count) in [(1.0_f64, 30usize), (1.0, 300), (0.5, 120), (0.25, 400), (2.0, 75)] {
            let iv = Some(Duration::from_secs_f64(step));
            let mut hist = crate::metrics::History::new(64);
            let mut proc = ProcState::default();
            let mut seq = 0;
            let mut r = row(7, 1, 70, "app.exe");
            for k in 0..count {
                r.cpu_pct = Some(((k * 37) % 23) as f32);
                r.private_working_set = Some(1_000_000 + ((k * 13) % 7) as u64 * 4096);
                r.read_bps = Some(((k * 11) % 5) as f64 * 1e5);
                r.gpu_pct = Some((k % 3) as f32);
                sel_sample(&mut proc, &mut hist, &mut seq, 100.0 + k as f64 * step, iv, Some(&r), true);
            }
            let clock = proc.sel_times.clock();
            let cpu = proc.sel_cpu.as_ref().expect("followed");
            assert_eq!(cpu.values.len(), count.min(SEL_LEN));
            assert!(clock.is_some_and(|c| c.covers(cpu.values.len()) && c.step() == step as f32));
            for width in [60.0, 149.0, 300.0] {
                let old_title = samples_text(widgets::spark_visible(width, cpu.values.len(), cpu.capacity).max(1), iv);
                assert_eq!(sel_span(width, Some(cpu), clock, iv), old_title, "step {step}, {count} samples, {width} px");
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(width, 36.0));
                for (s, range) in [(&proc.sel_cpu, (0.0, 30.0)), (&proc.sel_mem, auto_range(proc.sel_mem.as_ref().unwrap(), 1.0)), (&proc.sel_disk, (0.0, 5e5)), (&proc.sel_gpu, (0.0, 5.0))] {
                    let s = s.as_ref().unwrap();
                    // The glide, smooth, plain and neutral flags the sparklines read are global, but
                    // only a frame of the real app (`App::update_inner`) sets them and no test runs
                    // one, so both draws see the same flags even with tests running in parallel.
                    let draw = |timed: bool| {
                        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
                            let p = egui::Painter::new(root.ctx().clone(), egui::LayerId::background(), rect.expand(4.0));
                            if timed {
                                widgets::sparkline_timed(&p, rect, &[(s, Color32::WHITE, range)], 0.12, false, clock);
                            } else {
                                widgets::sparkline(&p, rect, &[(s, Color32::WHITE, range)], 0.12, false);
                            }
                        });
                        out.textures_delta.clear();
                        out.shapes
                    };
                    let old = draw(false);
                    assert!(!old.is_empty());
                    assert!(old == draw(true), "step {step}, {count} samples, {width} px");
                }
            }
        }
    }

    /// Mixed intervals, a stretch the selected process was not followed in (another page was
    /// open) and a pause: the samples sit by their time, the trace breaks at the gaps, and the
    /// title counts the time they cover instead of samples times the current interval.
    #[test]
    fn selected_process_rings_place_mixed_intervals_and_gaps_by_time() {
        let (one, two) = (Some(Duration::from_secs(1)), Some(Duration::from_secs(2)));
        let mut hist = crate::metrics::History::new(64);
        let mut proc = ProcState::default();
        let mut seq = 0;
        let mut r = row(7, 1, 70, "app.exe");
        // 1 s sampling, then 2 s (low-power mode).
        for (k, (t, iv)) in [(0.0, one), (1.0, one), (2.0, one), (4.0, two), (6.0, two)].into_iter().enumerate() {
            r.cpu_pct = Some(k as f32);
            sel_sample(&mut proc, &mut hist, &mut seq, t, iv, Some(&r), true);
        }
        let ages: Vec<_> = proc.sel_times.clock().expect("a clock").ages().collect();
        assert_eq!(ages, vec![(0.0, false), (1.0, false), (2.0, false), (2.5, false), (3.0, false)]);
        // From 0 s to 6 s plus one update of 2 s; five samples at 2 s would say 10 s.
        assert_eq!(sel_span(300.0, proc.sel_cpu.as_ref(), proc.sel_times.clock(), two), "8s");
        // Five samples while another page was open, then the Processes page again.
        for t in [8.0, 10.0, 12.0, 14.0, 16.0] {
            sel_sample(&mut proc, &mut hist, &mut seq, t, two, Some(&r), false);
        }
        r.cpu_pct = Some(9.0);
        sel_sample(&mut proc, &mut hist, &mut seq, 18.0, two, Some(&r), true);
        assert_eq!(sel_values(&proc.sel_cpu), vec![0.0, 1.0, 2.0, 3.0, 4.0, 9.0]);
        for s in [&proc.sel_mem, &proc.sel_disk, &proc.sel_gpu] {
            assert_eq!(sel_values(s).len(), 6, "all four rings line up with the stamps");
        }
        let ages: Vec<_> = proc.sel_times.clock().expect("a clock").ages().collect();
        assert_eq!(ages[..2], [(0.0, true), (6.0, false)], "a gap, not a line across the 12 s");
        assert_eq!(sel_span(300.0, proc.sel_cpu.as_ref(), proc.sel_times.clock(), two), "20s");
        // A pause of the history itself (a refresh while paused) is a gap too; the title keeps
        // the step sampled at before instead of falling back to a sample count.
        sel_sample(&mut proc, &mut hist, &mut seq, 30.0, None, Some(&r), true);
        let ages: Vec<_> = proc.sel_times.clock().expect("a clock").ages().collect();
        assert_eq!(ages[0], (0.0, true));
        assert_eq!(sel_span(300.0, proc.sel_cpu.as_ref(), proc.sel_times.clock(), None), "32s");
        // A narrow sparkline shows only the newest samples, and so does its title.
        assert_eq!(sel_span(1.0, proc.sel_cpu.as_ref(), proc.sel_times.clock(), None), "2s");
    }

    /// Another selected process starts with empty rings and no stamps, so nothing of the one
    /// before is drawn against its times; neither is anything from before it was deselected.
    #[test]
    fn a_new_selection_starts_empty_rings() {
        let one = Some(Duration::from_secs(1));
        let mut hist = crate::metrics::History::new(64);
        let mut proc = ProcState::default();
        let mut seq = 0;
        let (mut a, mut b) = (row(7, 1, 70, "a.exe"), row(8, 1, 80, "b.exe"));
        a.cpu_pct = Some(1.0);
        b.cpu_pct = Some(2.0);
        assert_eq!(sel_span(149.0, None, proc.sel_times.clock(), one), "1s");
        for t in 0..5 {
            sel_sample(&mut proc, &mut hist, &mut seq, t as f64, one, Some(&a), true);
        }
        assert_eq!(sel_values(&proc.sel_cpu), vec![1.0; 5]);
        // Selecting `b` while another page is open, then showing the Processes page.
        sel_sample(&mut proc, &mut hist, &mut seq, 5.0, one, Some(&b), false);
        sel_sample(&mut proc, &mut hist, &mut seq, 6.0, one, Some(&b), true);
        assert_eq!(proc.sel_key, Some((8, 80)));
        assert_eq!(sel_values(&proc.sel_cpu), vec![2.0]);
        for s in [&proc.sel_mem, &proc.sel_disk, &proc.sel_gpu] {
            assert_eq!(sel_values(s).len(), 1);
        }
        let ages: Vec<_> = proc.sel_times.clock().expect("a clock").ages().collect();
        assert_eq!(ages, vec![(0.0, false)], "no stamps of `a`, and no gap before the first");
        sel_sample(&mut proc, &mut hist, &mut seq, 7.0, one, Some(&b), true);
        assert_eq!(proc.sel_times.clock().expect("a clock").ages().collect::<Vec<_>>(), vec![(0.0, false), (1.0, false)]);
        assert_eq!(sel_span(149.0, proc.sel_cpu.as_ref(), proc.sel_times.clock(), one), "2s");
        // Deselected (or gone) for a while, then selected again: a fresh start, not a gap.
        sel_sample(&mut proc, &mut hist, &mut seq, 8.0, one, None, true);
        assert_eq!(proc.sel_key, None);
        sel_sample(&mut proc, &mut hist, &mut seq, 9.0, one, Some(&b), true);
        assert_eq!(sel_values(&proc.sel_cpu), vec![2.0]);
        assert_eq!(proc.sel_times.clock().expect("a clock").ages().collect::<Vec<_>>(), vec![(0.0, false)]);
    }

    #[test]
    fn start_time_from_a_filetime() {
        let now = SystemTime::now();
        assert_eq!(started_text(0, now), "\u{2014}");
        let ft = FILETIME_UNIX + (now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 600) * 10_000_000;
        let s = started_text(ft, now);
        assert!(s.ends_with("10 min ago"), "{s}");
    }

    #[test]
    fn the_history_strip_yields_to_the_table() {
        assert_eq!(strip_height(500.0), STRIP_H);
        assert_eq!(strip_height(300.0), 0.0);
    }

    /// The CPU tile of the strip: a share with its unit; without one a dash and no unit (#243),
    /// as the first sample after start has.
    #[test]
    fn the_strip_shows_no_unit_without_a_cpu_share() {
        let mut s = crate::metrics::Snapshot::default();
        assert_eq!(cpu_strip_value(&s), ("\u{2014}".to_string(), String::new()));
        s.cpu.total_pct = Some(23.4);
        assert_eq!(cpu_strip_value(&s), ("23".to_string(), "%".to_string()));
    }

    /// The history strip, every kind of cell and the context menu draw without panicking.
    #[test]
    fn page_pieces_draw() {
        use crate::metrics::{History, Snapshot};
        let ctx = egui::Context::default();
        let pal = theme::DARK;
        pal.apply(&ctx);
        theme::install_fonts(&ctx, None);
        let mut icons = IconCache::new(&ctx);
        let snap = Snapshot::default();
        let mut hist = History::new(64);
        for _ in 0..5 {
            hist.push(&snap);
        }
        let smooth = crate::ui::Smooth::default();
        let st = theme::status(&pal);
        let mut series = (Series::new(SPARK_LEN), Series::new(SPARK_LEN));
        for k in 0..10 {
            series.0.push(k as f32);
            series.1.push(1000.0 + k as f32);
        }
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let fd = FrameData { snap: &snap, hist: &hist, rows: &[], smooth: &smooth, pal, metric_colors: theme::MetricColors::default(), bloom: 0.0, phase: 0.0, glide: false, time: 0.0, show_self: true, lasting: Default::default(), gpus_separated: false, disks_separated: false };
                    history_strip(ui.painter(), Rect::from_min_size(pos2(10.0, 10.0), vec2(900.0, STRIP_H)), &fd, &pal, Some(Duration::from_secs(1)));
                    history_strip(ui.painter(), Rect::from_min_size(pos2(10.0, 130.0), vec2(900.0, STRIP_H)), &fd, &pal, None);
                    let mut r = row(10, 4, 1, "chrome.exe");
                    r.path = None;
                    let marks = [None, Some(Mark::New(1.0)), Some(Mark::Exited(0.5)), Some(Mark::New(0.0))];
                    for ((status, depth, kids, selected), mark) in [(Status::Running, 0, 3, false), (Status::NotResponding, 0, 0, true), (Status::Suspended, 1, 0, false), (Status::Running, 2, 1, false)].into_iter().zip(marks) {
                        r.status = status;
                        let cx = CellCtx {
                            max_mem: 1.0,
                            max_io: 1.0,
                            selected,
                            depth,
                            kids,
                            open: depth == 2,
                            size: kids + 1,
                            agg: (kids > 0).then(Agg::default),
                            logical: 8,
                            per_core: false,
                            trend: Some((&series.0, &series.1)),
                            clock: None,
                            mem_color: pal.accent,
                            st,
                            net_off: true,
                            tree: false,
                            dim: false,
                            mark,
                            exited: matches!(mark, Some(Mark::Exited(_))),
                        };
                        let (rect, _) = ui.allocate_exact_size(vec2(300.0, ROW_H), Sense::hover());
                        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                            for pc in [PCol::Data(Column::Name), PCol::Data(Column::Pid), PCol::Data(Column::Status), PCol::Data(Column::Cpu), PCol::CpuTrend, PCol::MemTrend, PCol::Data(Column::Description)] {
                                cell_ui(ui, &r, pc, &pal, cx, &mut icons, true, false);
                            }
                            cell_ui(ui, &r, PCol::Data(Column::Name), &pal, cx, &mut icons, false, true);
                        });
                    }
                    let mut out = None;
                    egui::Area::new(egui::Id::unique("menu-smoke")).show(&ctx, |ui| out = action_menu(ui, &r, &crate::platform::Caps::WINDOWS.proc, Svc::Pids(&[1, 2])));
                    assert!(out.is_none());
                    egui::Area::new(egui::Id::unique("exited-menu-smoke")).show(&ctx, |ui| exited_menu(ui, &r));
                });
            }).drop_without_applying_deltas();
        }
    }

    #[test]
    fn base_priority_names() {
        let at = |v| ProcessRow { base_priority: v, ..Default::default() };
        let (normal, high) = if cfg!(windows) { (8, 13) } else { (0, -10) };
        assert_eq!(priority_text(&at(normal)), "Normal");
        assert_eq!(priority_text(&at(high)), "High");
        assert_eq!(priority_text(&at(7)), "7");
    }

    #[test]
    fn apps_are_named_by_a_short_description() {
        let mut r = row(1, 0, 1, "chrome.exe");
        assert_eq!(app_label(&r), "chrome.exe");
        r.description = Some("Google Chrome".into());
        assert_eq!(app_label(&r), "Google Chrome");
        r.description = Some("x".repeat(60));
        assert_eq!(app_label(&r), "chrome.exe");
    }
}

/// Sorting with figures TMOP could not read (#243, rule 48) and group figures from members some
/// of which have none (rule 47), for any mix of readings.
#[cfg(test)]
mod props {
    use super::*;
    use proptest::prelude::*;

    /// A figure: no reading, 0, or a value (ties are likely, so the fallback order is exercised).
    fn figure() -> impl Strategy<Value = Option<f32>> {
        prop_oneof![2 => Just(None), 1 => Just(Some(0.0f32)), 4 => (0u8..6).prop_map(|v| Some(f32::from(v) * 5.0))]
    }

    fn rows() -> impl Strategy<Value = Vec<ProcessRow>> {
        proptest::collection::vec((figure(), figure(), 0u8..4), 1..30).prop_map(|v| {
            v.into_iter()
                .enumerate()
                .map(|(i, (cpu, mem, name))| ProcessRow { pid: 100 + i as u32, create_time: 1, name: format!("p{name}.exe"), cpu_pct: cpu, private_working_set: mem.map(|m| m as u64 * 1024), ..Default::default() })
                .collect()
        })
    }

    proptest! {
        #![proptest_config(crate::metrics::props::config(256))]

        /// The order is total: any starting order gives the same list, no reading comes after
        /// every figure in both directions, and the figures are in order. Groups (the first rows
        /// with the next ones as members) sort by their totals.
        #[test]
        fn sorting_with_missing_figures_is_a_total_order(rows in rows(), groups in 0usize..4, desc in any::<bool>(), by_mem in any::<bool>()) {
            let col = if by_mem { Column::Memory } else { Column::Cpu };
            let n = rows.len();
            // Row g (g < groups) heads a group of itself and rows n-1-g.. (a few members each).
            let mut aggs = HashMap::new();
            for g in 0..groups.min(n / 2) {
                let members = [g, n - 1 - g];
                let a = members.iter().map(|i| Agg::own(&rows[*i])).fold(Agg::default(), Agg::add);
                aggs.insert(g, a);
            }
            let key = |i: usize| aggs.get(&i).and_then(|a: &Agg| a.of(col)).map_or_else(|| process::sort_key(&rows[i], col), Total::key);
            let mut a: Vec<usize> = (0..n).collect();
            let mut b: Vec<usize> = (0..n).rev().collect();
            sort_entries(&mut a, &rows, &aggs, col, desc);
            sort_entries(&mut b, &rows, &aggs, col, desc);
            prop_assert_eq!(&a, &b, "the same order from any start");
            // No reading after every figure, whichever the direction; the figures in order.
            let missing: Vec<bool> = a.iter().map(|i| key(*i) == f64::NEG_INFINITY).collect();
            let known = missing.iter().filter(|m| !**m).count();
            prop_assert!(missing[..known].iter().all(|m| !m) && missing[known..].iter().all(|m| *m), "{:?}", missing);
            for w in a[..known].windows(2) {
                let (x, y) = (key(w[0]), key(w[1]));
                prop_assert!(if desc { x >= y } else { x <= y }, "{} then {}", x, y);
            }
        }

        /// Rule 47 for GPU use: a group row (Processes) and an app (Summary, "What is my PC
        /// doing?") give the same figure: the busiest member's, a lower bound when one has no
        /// reading or the others together used enough to raise it (`BUSIEST_SLACK`), never for
        /// traces (a Chromium app's renderers beside its GPU process).
        #[test]
        fn a_group_gpu_figure_is_the_same_everywhere(gpus in proptest::collection::vec(prop_oneof![1 => Just(None), 2 => Just(Some(0.0f32)), 2 => (0.0..0.02f32).prop_map(Some), 3 => (0.0..100.0f32).prop_map(Some)], 1..8)) {
            let rows: Vec<ProcessRow> = gpus.iter().enumerate().map(|(i, g)| ProcessRow { pid: 100 + i as u32, parent_pid: if i == 0 { 1 } else { 100 }, name: "app.exe".into(), gpu_pct: *g, cpu_pct: Some(1.0), ..Default::default() }).collect();
            let row = rows.iter().map(Agg::own).fold(Agg::default(), Agg::add).gpu;
            let groups = crate::ui::health::app_groups(&rows, true);
            prop_assert_eq!(groups.len(), 1);
            let app = groups[0].gpu;
            prop_assert_eq!(row.value(), app.value());
            prop_assert_eq!(row.partial(), app.partial());
            let known: Vec<f32> = gpus.iter().flatten().copied().collect();
            let top = known.iter().map(|g| *g as f64).fold(0.0, f64::max);
            let others = known.iter().map(|g| *g as f64).sum::<f64>() - top;
            let raised = (top + others).min(100.0) - top >= crate::metrics::reading::BUSIEST_SLACK;
            if let Some(v) = row.value() {
                prop_assert_eq!(v as f32, known.iter().copied().fold(0.0, f32::max), "the busiest member's");
                prop_assert_eq!(row.partial(), raised || known.len() < gpus.len());
            }
        }

        /// A group's figure never exceeds what its known members give, is marked when some member
        /// has none, and is no reading only when no member has one; its text never shows 0 for
        /// members without a reading.
        #[test]
        fn a_group_figure_is_what_its_known_members_justify(rows in rows()) {
            let a = rows.iter().map(Agg::own).fold(Agg::default(), Agg::add);
            let known: Vec<f64> = rows.iter().filter_map(|r| r.cpu_pct).map(f64::from).collect();
            let any_missing = rows.iter().any(|r| r.cpu_pct.is_none());
            match a.cpu.value() {
                None => prop_assert!(known.is_empty()),
                Some(v) => {
                    prop_assert!((v - known.iter().sum::<f64>()).abs() < 1e-6);
                    prop_assert_eq!(a.cpu.partial(), any_missing);
                }
            }
            let cx = CellCtx { max_mem: 1.0, max_io: 1.0, selected: false, depth: 0, kids: rows.len(), open: false, size: rows.len(), agg: Some(a), logical: 4, per_core: false, trend: None, clock: None, mem_color: Color32::TRANSPARENT, st: theme::status(&theme::DARK), net_off: false, tree: false, dim: false, mark: None, exited: false };
            let text = cell_text(&rows[0], Column::Cpu, &cx);
            if known.is_empty() {
                prop_assert_eq!(text, NONE_TEXT);
            } else if any_missing {
                prop_assert!(text.starts_with('\u{2265}'), "{}", text);
            } else {
                prop_assert!(text.chars().next().is_some_and(|c| c.is_ascii_digit()), "{}", text);
            }
        }
    }
}
